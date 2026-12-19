//! Durable terminal-state verification for review workflows.

use std::fs;
use std::path::Path;

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ss_ai_runtime::{Clock, fail, read_bytes};

use crate::audit;
use crate::file_inventory;
use crate::findings;
use crate::review_filter;
use crate::review_work::{self, ValidationPhase};
use crate::source_checkout::{ReviewSourceRecord, SourceCheckoutState};
use crate::workflow_plan::parse_json;

const APPROVED_FINDINGS_SCHEMA_VERSION: u32 = 2;
const MERGE_DECISION_SCHEMA_VERSION: u32 = 1;
const PULL_REQUEST_PUBLICATION_SCHEMA_VERSION: u32 = 4;
const TRACKER_PUBLICATION_SCHEMA_VERSION: u32 = 2;

/// Projects the approved-finding authority needed by completion verification.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApprovedFindingsProjection {
    /// Approved-set wire version.
    schema_version: u32,
    /// Target captured when the approved set was produced.
    #[serde(deserialize_with = "required_optional")]
    target: Option<Value>,
    /// Source commit captured for pull-request publication.
    #[serde(deserialize_with = "required_optional")]
    reviewed_source_commit: Option<String>,
    /// Merge base captured for pull-request publication.
    #[serde(deserialize_with = "required_optional")]
    reviewed_merge_base_commit: Option<String>,
    /// Evidence digest captured for pull-request publication.
    #[serde(deserialize_with = "required_optional")]
    reviewed_context_hash: Option<String>,
    /// Approved findings emitted by the audit projection.
    findings: Vec<Value>,
}

/// Projects the independent merge authority needed by completion verification.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MergeDecisionProjection {
    /// Merge-decision wire version.
    schema_version: u32,
    /// Pull request bound to the decision.
    pull_request_url: String,
    /// Whether the review author approved merge.
    approve_merge: bool,
    /// Source commit bound to the merge decision.
    approved_source_commit: String,
}

/// Projects the terminal pull-request publication status.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequestPublicationProjection {
    /// Publication-journal wire version.
    schema_version: u32,
    /// Provider that accepted the publication operations.
    platform: String,
    /// Canonical publication target.
    target: Value,
    /// Current publication lifecycle state.
    status: PublicationStatus,
    /// UTC timestamp at which publication began.
    started_utc: String,
    /// Pull-request URL bound to the publication.
    pull_request_url: String,
    /// Source commit used at publication start.
    source_commit: String,
    /// Merge-base commit used at publication start.
    merge_base_commit: String,
    /// Reviewed source commit retained after recovery.
    reviewed_source_commit: String,
    /// Reviewed merge-base commit retained after recovery.
    reviewed_merge_base_commit: String,
    /// Digest of the approved publication intent.
    publication_intent_digest: String,
    /// Number of review batches in the journal.
    batch_count: u64,
    /// Number of batches that completed before the terminal state.
    completed_batch_count: u64,
    /// Flat compatibility projection of all operations.
    operations: Vec<Value>,
    /// Durable per-batch publication state.
    batches: Vec<Value>,
    /// Follow-up operations derived from published findings.
    follow_up_operations: Vec<Value>,
    /// Active ambiguous operation, or its required null projection.
    #[serde(deserialize_with = "required_optional")]
    in_flight: Option<Value>,
    /// Published review identifier.
    #[serde(deserialize_with = "required_optional")]
    review_id: Option<String>,
    /// Published review URL.
    #[serde(deserialize_with = "required_optional")]
    review_url: Option<String>,
    /// Whether the publisher discarded a provider draft.
    draft_discarded: bool,
    /// Classified cause of any draft discard.
    #[serde(deserialize_with = "required_optional")]
    draft_discard_kind: Option<String>,
    /// Diagnostic text for a draft discard.
    #[serde(deserialize_with = "required_optional")]
    draft_discard_message: Option<String>,
    /// Terminal or progress diagnostic.
    #[serde(deserialize_with = "required_optional")]
    message: Option<String>,
    /// Verification captured before completion.
    #[serde(deserialize_with = "required_optional")]
    pre_completion_verification: Option<Value>,
    /// Final publication verification.
    #[serde(deserialize_with = "required_optional")]
    verification: Option<Value>,
}

/// Projects the terminal tracker publication status.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrackerPublicationProjection {
    /// Tracker-journal wire version.
    schema_version: u32,
    /// Provider that accepted the tracker operations.
    platform: String,
    /// Canonical tracker target.
    target: Value,
    /// Current publication lifecycle state.
    status: PublicationStatus,
    /// UTC timestamp at which tracker publication began.
    started_utc: String,
    /// Tracker URL bound to the target.
    tracker_url: String,
    /// Optional tracker work-item type.
    #[serde(deserialize_with = "required_optional")]
    work_item_type: Option<String>,
    /// Optional Azure area path.
    #[serde(deserialize_with = "required_optional")]
    area_path: Option<String>,
    /// Optional Azure description field.
    #[serde(deserialize_with = "required_optional")]
    description_field: Option<String>,
    /// Optional parent work-item identifier.
    #[serde(deserialize_with = "required_optional")]
    parent_item_id: Option<String>,
    /// Digest of the prepared publication plan.
    plan_hash: String,
    /// Durable tracker operations.
    operations: Vec<Value>,
    /// Final verification records.
    #[serde(deserialize_with = "required_optional")]
    verification: Option<Value>,
    /// Human adjudication decision.
    #[serde(deserialize_with = "required_optional")]
    adjudication: Option<Value>,
    /// Terminal or progress diagnostic.
    #[serde(deserialize_with = "required_optional")]
    message: Option<String>,
}

/// Names every terminal or in-flight status accepted by publication records.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
enum PublicationStatus {
    InProgress,
    Failed,
    Succeeded,
    PublishedWithFollowUpFailure,
    NeedsAdjudication,
    ResumeReady,
}

/// Selects the terminal workflow authority shape.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum ReviewCompletionMode {
    /// One externally published or explicitly unpublished review.
    Ordinary,
    /// One policy-only review completed without remote publication.
    SelfReview,
}

/// Selects the durable workflow state the caller expects.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum ExpectedCompletionState {
    /// Every terminal artifact must exist.
    Completed,
    /// The workflow may stop at a documented user gate.
    Paused,
    /// The workflow stopped after an explicit technical escalation.
    Escalated,
}

/// Selects the ordinary-review terminal destination.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
#[expect(
    clippy::module_name_repetitions,
    reason = "The public destination name identifies the completion contract"
)]
pub enum CompletionDestination {
    /// Findings were published to the reviewed pull request.
    PullRequest,
    /// Findings were published to a tracker.
    Tracker,
    /// Findings were rendered to a local combined Markdown report.
    Markdown,
    /// The review selected no publishable findings.
    NothingToPublish,
}

/// Supplies expected terminal authority for workflow completion.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "Completion verification receives the complete mode and destination contract"
)]
pub struct VerifyCompleteOptions<'a> {
    /// Session-state directory containing durable phase artifacts.
    pub session_state: &'a Path,
    /// Review mode whose terminal invariants apply.
    pub mode: ReviewCompletionMode,
    /// Durable state the caller expects.
    pub expected_state: ExpectedCompletionState,
    /// Ordinary-review destination, when terminal publication occurred.
    pub destination: Option<CompletionDestination>,
    /// Combined local report required by Markdown and self-review modes.
    pub combined_report_path: Option<&'a Path>,
    /// Non-empty reason required for pause and escalation reports.
    pub pause_reason: Option<&'a str>,
}

/// Reports the durable phases that support one terminal or paused state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The requested report type is specific to workflow completion"
)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The verification report is a fixed CLI response contract"
)]
pub struct CompletionVerificationReport {
    /// Whether all invariants for the expected state passed.
    pub verified: bool,
    /// Mode whose authority contract was checked.
    pub mode: ReviewCompletionMode,
    /// State verified by this report.
    pub state: ExpectedCompletionState,
    /// Ordinary-review destination when one was selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<CompletionDestination>,
    /// Stable phase identifiers whose artifacts passed.
    pub completed_phases: Vec<String>,
    /// Stable phase identifiers still lacking required artifacts.
    pub incomplete_phases: Vec<String>,
    /// Pause or escalation reason, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Verifies durable evidence for terminal completion or an explicit stop state.
///
/// # Errors
///
/// Returns an aggregated invalid-state error listing every failed completion
/// invariant, or an invalid-input error for conflicting CLI selectors.
pub fn verify_complete(
    options: &VerifyCompleteOptions<'_>,
    clock: &dyn Clock,
) -> Result<CompletionVerificationReport, AppError> {
    let session = fs::canonicalize(options.session_state).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot resolve session state: {error}"),
        )
    })?;
    validate_arguments(options)?;
    let checks = inspect_phases(&session, clock);
    if options.expected_state != ExpectedCompletionState::Completed {
        let completed = checks
            .iter()
            .filter(|(_, result)| result.is_ok())
            .map(|(phase, _)| (*phase).to_owned())
            .collect();
        let incomplete = checks
            .iter()
            .filter(|(_, result)| result.is_err())
            .map(|(phase, _)| (*phase).to_owned())
            .collect();
        return Ok(CompletionVerificationReport {
            verified: true,
            mode: options.mode,
            state: options.expected_state,
            destination: None,
            completed_phases: completed,
            incomplete_phases: incomplete,
            reason: options.pause_reason.map(str::to_owned),
        });
    }
    let mut failures = checks
        .iter()
        .filter_map(|(phase, result)| {
            result
                .as_ref()
                .err()
                .map(|error| format!("{phase}: {error}"))
        })
        .collect::<Vec<_>>();
    verify_terminal_mode(options, &session, clock, &mut failures);
    if !failures.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!(
                "Workflow completion verification failed:\n- {}",
                failures.join("\n- ")
            ),
        ));
    }
    let mut completed_phases = checks
        .iter()
        .map(|(phase, _)| (*phase).to_owned())
        .collect::<Vec<_>>();
    completed_phases.push("phase8".to_owned());
    Ok(CompletionVerificationReport {
        verified: true,
        mode: options.mode,
        state: ExpectedCompletionState::Completed,
        destination: options.destination,
        completed_phases,
        incomplete_phases: Vec::new(),
        reason: None,
    })
}

fn validate_arguments(options: &VerifyCompleteOptions<'_>) -> Result<(), AppError> {
    match options.expected_state {
        ExpectedCompletionState::Completed => {
            if options.pause_reason.is_some() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Completed verification cannot include --pause-reason",
                ));
            }
            match options.mode {
                ReviewCompletionMode::Ordinary if options.destination.is_none() => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Ordinary completion requires --destination",
                    ));
                }
                ReviewCompletionMode::SelfReview if options.destination.is_some() => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Self-review does not accept --destination",
                    ));
                }
                _ => {}
            }
        }
        ExpectedCompletionState::Paused | ExpectedCompletionState::Escalated => {
            if !options
                .pause_reason
                .is_some_and(|reason| !reason.trim().is_empty())
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Paused and escalated verification require a nonblank --pause-reason",
                ));
            }
        }
    }
    if options.expected_state == ExpectedCompletionState::Completed
        && (options.mode == ReviewCompletionMode::SelfReview
            || options.destination == Some(CompletionDestination::Markdown))
        && options.combined_report_path.is_none()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Markdown and self-review completion require --combined-report-path",
        ));
    }
    Ok(())
}

fn inspect_phases(session: &Path, clock: &dyn Clock) -> Vec<(&'static str, Result<(), AppError>)> {
    vec![
        ("phase1", verify_phase_one(session, clock)),
        ("phase2a", verify_phase_two_a(session, clock)),
        (
            "phase2b",
            verify_review_work(session, ValidationPhase::Detection, clock),
        ),
        (
            "phase2c",
            verify_review_work(session, ValidationPhase::Writeups, clock),
        ),
        ("phase3And4", verify_findings(session, clock)),
        ("phase5", verify_policy_classification(session, clock)),
        ("cleanup", verify_cleanup(session, clock)),
    ]
}

fn verify_phase_one(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    nonempty_file(&session.join("scope.md"))?;
    let inventory = file_inventory::read_inventory(&session.join("file-inventory.json"), clock)?;
    let groups = file_inventory::read_groups(&session.join("file-inventory-grouped.json"), clock)?;
    file_inventory::validate_group_coverage(&inventory, &groups)?;
    nonempty_file(&session.join("content-overview.md"))
}

fn verify_phase_two_a(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let manifest = session.join("review-filter/manifest.json");
    let validation = review_filter::validate(&manifest, false, clock)?;
    if validation.get("isValid").and_then(Value::as_bool) != Some(true) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Semantic filter is incomplete",
        ));
    }
    _ = review_filter::load_sealed_decisions(&manifest, clock)?;
    Ok(())
}

fn verify_review_work(
    session: &Path,
    phase: ValidationPhase,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let manifest_path = session.join("review-work/manifest.json");
    let manifest = review_work::read_manifest(&manifest_path, clock)?;
    let artifacts = manifest
        .as_value()
        .get("reviewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|reviewer| reviewer.get("artifactPath").and_then(Value::as_str))
        .find_map(|artifact| Path::new(artifact).parent())
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Review-work manifest has no artifact authority",
            )
        })?;
    let result = review_work::validate_phase(&manifest_path, &artifacts, phase, clock)?;
    if result.get("isValid").and_then(Value::as_bool) != Some(true) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Review-work validation is incomplete",
        ));
    }
    Ok(())
}

fn verify_findings(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    _ = findings::read_artifact(&session.join("findings.json"), clock)?;
    Ok(())
}

fn verify_policy_classification(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let findings_path = session.join("findings.json");
    let artifact = findings::read_artifact(&findings_path, clock)?;
    let findings = artifact
        .get("findings")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Findings list is missing",
            )
        })?;
    if findings.is_empty() {
        return Ok(());
    }
    let result =
        audit::poll_classification(&findings_path, &session.join("audit-decisions.json"), clock)?;
    if result.get("isComplete").and_then(Value::as_bool) != Some(true) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Policy classification is incomplete",
        ));
    }
    Ok(())
}

fn verify_cleanup(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let bytes = read_bytes(&session.join("review-source.json"), clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Review source is missing",
        )
    })?;
    let record: ReviewSourceRecord = serde_json::from_slice(&bytes).map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid review source record",
            error,
        )
    })?;
    if record.schema_version != 2
        || record.state != SourceCheckoutState::Cleaned
        || !record.cleaned_up
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Review source cleanup has not completed",
        ));
    }
    Ok(())
}

pub(crate) fn verify_terminal_mode(
    options: &VerifyCompleteOptions<'_>,
    session: &Path,
    clock: &dyn Clock,
    failures: &mut Vec<String>,
) {
    match options.mode {
        ReviewCompletionMode::SelfReview => {
            if session.join("publication-result.json").exists()
                || session.join("tracker-publication-result.json").exists()
            {
                failures
                    .push("self-review must not contain remote publication artifacts".to_owned());
            }
            if let Err(error) = nonempty_file(
                options
                    .combined_report_path
                    .unwrap_or_else(|| Path::new("")),
            ) {
                failures.push(format!("combined report: {error}"));
            }
            if session.join("audit-decisions.json").exists()
                && let Ok(artifact) = findings::read_artifact(&session.join("findings.json"), clock)
                && let Err(error) = audit::self_review_unaudited_ids(
                    &artifact,
                    &session.join("audit-decisions.json"),
                    clock,
                )
            {
                failures.push(format!("self-review policy decisions: {error}"));
            }
        }
        ReviewCompletionMode::Ordinary => {
            match has_needs_audit(session, clock) {
                Ok(true) => {
                    failures
                        .push("ordinary review retains unresolved needs-audit findings".to_owned());
                }
                Ok(false) => {}
                Err(error) => failures.push(format!("ordinary audit decisions: {error}")),
            }
            let Some(destination) = options.destination else {
                failures.push("ordinary completion lacks destination".to_owned());
                return;
            };
            match destination {
                CompletionDestination::PullRequest => {
                    verify_status_file(
                        &session.join("publication-result.json"),
                        PULL_REQUEST_PUBLICATION_SCHEMA_VERSION,
                        true,
                        clock,
                        failures,
                    );
                }
                CompletionDestination::Tracker => {
                    verify_status_file(
                        &session.join("tracker-publication-result.json"),
                        TRACKER_PUBLICATION_SCHEMA_VERSION,
                        false,
                        clock,
                        failures,
                    );
                }
                CompletionDestination::Markdown => {
                    if let Err(error) = nonempty_file(
                        options
                            .combined_report_path
                            .unwrap_or_else(|| Path::new("")),
                    ) {
                        failures.push(format!("combined report: {error}"));
                    }
                }
                CompletionDestination::NothingToPublish => {
                    if let Err(error) = verify_nothing_to_publish(session, clock) {
                        failures.push(format!("nothing-to-publish: {error}"));
                    }
                }
            }
        }
    }
}

fn has_needs_audit(session: &Path, clock: &dyn Clock) -> Result<bool, AppError> {
    let findings = findings::read_artifact(&session.join("findings.json"), clock)?;
    if findings
        .get("findings")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        return Ok(false);
    }
    let path = session.join("audit-decisions.json");
    let bytes = read_bytes(&path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Audit decisions are missing",
        )
    })?;
    let journal = parse_json(&bytes)?;
    let decisions = journal
        .get("decisions")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Audit decisions list is missing",
            )
        })?;
    let mut latest = std::collections::HashMap::new();
    for decision in decisions {
        if let (Some(id), Some(value)) = (
            decision.get("findingId").and_then(Value::as_str),
            decision.get("decision").and_then(Value::as_str),
        ) {
            latest.insert(id, value);
        }
    }
    Ok(latest
        .values()
        .any(|decision| *decision == "needs-audit" || *decision == "needsAudit"))
}

fn verify_nothing_to_publish(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let findings = findings::read_artifact(&session.join("findings.json"), clock)?;
    let count = findings
        .get("findings")
        .and_then(Value::as_array)
        .map(Vec::len)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Findings list is missing",
            )
        })?;
    let approved_path = session.join("approved-findings.json");
    let approved = read_bytes(&approved_path, clock)?;
    if count != 0 && approved.is_none() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Approved findings are missing",
        ));
    }
    if let Some(bytes) = approved {
        let approved = decode_projection::<ApprovedFindingsProjection>(
            &bytes,
            "approved findings",
            APPROVED_FINDINGS_SCHEMA_VERSION,
            |projection| projection.schema_version,
        )?;
        validate_approved_projection(&approved)?;
        if !approved.findings.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Nothing-to-publish destination has approved findings",
            ));
        }
    }
    if let Some(bytes) = read_bytes(&session.join("merge-approval.json"), clock)? {
        let approval = decode_projection::<MergeDecisionProjection>(
            &bytes,
            "merge decision",
            MERGE_DECISION_SCHEMA_VERSION,
            |projection| projection.schema_version,
        )?;
        validate_merge_projection(&approval)?;
        if approval.approve_merge {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Nothing-to-publish destination has an active merge approval",
            ));
        }
    }
    Ok(())
}

fn validate_approved_projection(projection: &ApprovedFindingsProjection) -> Result<(), AppError> {
    let capture_fields_are_bound = projection.reviewed_source_commit.is_some()
        && projection.reviewed_merge_base_commit.is_some()
        && projection.reviewed_context_hash.is_some();
    let capture_fields_are_absent = projection.reviewed_source_commit.is_none()
        && projection.reviewed_merge_base_commit.is_none()
        && projection.reviewed_context_hash.is_none();
    if projection.target.is_some() != capture_fields_are_bound
        || projection.target.is_none() && !capture_fields_are_absent
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Approved findings projection has inconsistent capture fields",
        ));
    }
    if projection
        .reviewed_source_commit
        .as_deref()
        .is_some_and(|commit| !valid_commit(commit))
        || projection
            .reviewed_merge_base_commit
            .as_deref()
            .is_some_and(|commit| !valid_commit(commit))
        || projection
            .reviewed_context_hash
            .as_deref()
            .is_some_and(|hash| !valid_sha256(hash))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Approved findings projection has malformed capture fields",
        ));
    }
    Ok(())
}

fn validate_merge_projection(projection: &MergeDecisionProjection) -> Result<(), AppError> {
    if projection.pull_request_url.trim().is_empty()
        || !valid_commit(&projection.approved_source_commit)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Merge decision projection is malformed",
        ));
    }
    Ok(())
}

fn decode_projection<T>(
    bytes: &[u8],
    name: &str,
    expected_version: u32,
    version: impl FnOnce(&T) -> u32,
) -> Result<T, AppError>
where
    T: for<'de> Deserialize<'de>,
{
    let projection: T = serde_json::from_slice(bytes).map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Invalid {name}"),
            error,
        )
    })?;
    if version(&projection) != expected_version {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Incompatible {name} schema version"),
        ));
    }
    Ok(projection)
}

fn valid_commit(commit: &str) -> bool {
    (40..=64).contains(&commit.len()) && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn required_optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

fn verify_status_file(
    path: &Path,
    expected_schema: u32,
    allow_follow_up: bool,
    clock: &dyn Clock,
    failures: &mut Vec<String>,
) {
    let result = (|| -> Result<(), AppError> {
        let bytes = read_bytes(path, clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("'{}' is missing", path.display()),
            )
        })?;
        if bytes.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("'{}' is empty", path.display()),
            ));
        }
        let status = if expected_schema == PULL_REQUEST_PUBLICATION_SCHEMA_VERSION {
            let projection = decode_projection::<PullRequestPublicationProjection>(
                &bytes,
                "pull-request publication",
                expected_schema,
                |projection| projection.schema_version,
            )?;
            validate_pull_request_publication(&projection)?;
            projection.status
        } else {
            let projection = decode_projection::<TrackerPublicationProjection>(
                &bytes,
                "tracker publication",
                expected_schema,
                |projection| projection.schema_version,
            )?;
            validate_tracker_publication(&projection)?;
            projection.status
        };
        if status == PublicationStatus::Succeeded
            || allow_follow_up && status == PublicationStatus::PublishedWithFollowUpFailure
        {
            Ok(())
        } else {
            Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Publication status '{status:?}' is not terminal"),
            ))
        }
    })();
    if let Err(error) = result {
        failures.push(format!("publication result: {error}"));
    }
}

fn validate_pull_request_publication(
    projection: &PullRequestPublicationProjection,
) -> Result<(), AppError> {
    let text_fields = [
        projection.platform.as_str(),
        projection.started_utc.as_str(),
        projection.pull_request_url.as_str(),
        projection.source_commit.as_str(),
        projection.merge_base_commit.as_str(),
        projection.reviewed_source_commit.as_str(),
        projection.reviewed_merge_base_commit.as_str(),
        projection.publication_intent_digest.as_str(),
    ];
    if text_fields.iter().any(|field| field.trim().is_empty())
        || !projection.target.is_object()
        || projection.target.get("platform").and_then(Value::as_str)
            != Some(projection.platform.as_str())
        || projection.batch_count != projection.batches.len() as u64
        || projection.completed_batch_count > projection.batch_count
        || projection.batches.is_empty()
        || projection.operations.len() < projection.batches.len()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Pull-request publication projection is malformed",
        ));
    }
    if projection
        .review_id
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
        || projection
            .review_url
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        || projection
            .draft_discard_kind
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        || projection
            .draft_discard_message
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        || projection
            .message
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        || projection
            .pre_completion_verification
            .as_ref()
            .is_some_and(|value| !value.is_object())
        || projection
            .verification
            .as_ref()
            .is_some_and(|value| !value.is_object())
        || projection
            .in_flight
            .as_ref()
            .is_some_and(|value| !value.is_object())
        || !projection.follow_up_operations.iter().all(Value::is_object)
        || projection.draft_discarded
            && (projection.draft_discard_kind.is_some()
                || projection.draft_discard_message.is_some())
        || !projection.draft_discarded
            && (projection.draft_discard_kind.is_none()
                != projection.draft_discard_message.is_none())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Pull-request publication nullable fields are malformed",
        ));
    }
    Ok(())
}

fn validate_tracker_publication(projection: &TrackerPublicationProjection) -> Result<(), AppError> {
    let text_fields = [
        projection.platform.as_str(),
        projection.started_utc.as_str(),
        projection.tracker_url.as_str(),
        projection.plan_hash.as_str(),
    ];
    if text_fields.iter().any(|field| field.trim().is_empty())
        || !projection.target.is_object()
        || projection.target.get("platform").and_then(Value::as_str)
            != Some(projection.platform.as_str())
        || projection.operations.is_empty()
        || !projection.operations.iter().all(Value::is_object)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Tracker publication projection is malformed",
        ));
    }
    if [
        projection.work_item_type.as_deref(),
        projection.area_path.as_deref(),
        projection.description_field.as_deref(),
        projection.parent_item_id.as_deref(),
        projection.message.as_deref(),
    ]
    .iter()
    .any(|value| value.is_some_and(|text| text.trim().is_empty()))
        || projection
            .verification
            .as_ref()
            .is_some_and(|value| !value.is_array())
        || projection
            .adjudication
            .as_ref()
            .is_some_and(|value| !value.is_object())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Tracker publication nullable fields are malformed",
        ));
    }
    Ok(())
}

fn nonempty_file(path: &Path) -> Result<(), AppError> {
    let metadata = fs::metadata(path).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Cannot read '{}': {error}", path.display()),
        )
    })?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("'{}' must be a nonempty regular file", path.display()),
        ));
    }
    Ok(())
}
