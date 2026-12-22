//! Durable audit decisions and approval gates.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::{Error as IoError, ErrorKind as IoErrorKind};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf, absolute};
use std::str::FromStr;

use ohno::AppError;
use same_file::is_same_file;
use serde::Deserialize;
use serde::de::value::{Error as DeserializeError, StrDeserializer};
use serde_json::{Value, json};
use ss_ai_review_context::{decode_file_text, read_capture, validate_capture_version};
use ss_ai_runtime::{
    Clock, ErrorKind, FileTransaction, NativeProcess, caused_by, fail, read_bytes,
};

use crate::classification_shards;
use crate::findings::read_artifact;
use crate::source_checkout::verify_source;
use crate::workflow_plan::{
    self, Decision, DecisionValue, PlanItem, PlanKind, ShardDecisionsInput, parse_json,
};

/// Keeps the validated document and its last verdict for each finding together.
pub(crate) struct DecisionJournal {
    /// Original validated JSON retained for readback compatibility.
    document: Value,
    /// Latest general decision for each finding.
    last: HashMap<String, DecisionValue>,
    /// Policy-only latest decisions or the human-verdict reason that excludes the view.
    policy_history: PolicyHistory,
}

/// Preserves the shared Phase 5 eligibility view for polling and preparation.
pub(crate) struct ClassificationEligibility {
    /// Findings that still require a policy decision.
    pub(crate) eligible_findings: Vec<Value>,
    /// Count of findings that still require policy classification.
    pub(crate) remaining_count: usize,
    /// Findings requiring policy classification or manual audit.
    pub(crate) audit_finding_ids: Vec<String>,
}

impl DecisionJournal {
    /// Replays validated verdicts without revisiting the JSON representation.
    pub(crate) fn last_decision(&self, id: &str) -> Option<DecisionValue> {
        self.last.get(id).copied()
    }

    /// Exposes the latest decisions only after every entry passes policy validation.
    fn policy_decisions(&self) -> Result<PolicyDecisionJournal<'_>, &HumanVerdictContext> {
        match &self.policy_history {
            PolicyHistory::PolicyOnly(last) => Ok(PolicyDecisionJournal { last }),
            PolicyHistory::ContainsHuman(human) => Err(human),
        }
    }
}

/// Represents whether the complete journal history satisfies self-review policy.
enum PolicyHistory {
    /// Every recorded decision uses the policy-only vocabulary.
    PolicyOnly(HashMap<String, PolicyDecision>),
    /// At least one entry records a human verdict.
    ContainsHuman(HumanVerdictContext),
}

/// Preserves the narrowed decision vocabulary used by self-review.
#[derive(Clone, Copy)]
enum PolicyDecision {
    /// Approves the finding under the self-review policy.
    AutoApproved,
    /// Delivers the finding without human audit.
    NeedsAudit,
}

/// Provides policy-only latest-decision lookup without widening the decision type.
struct PolicyDecisionJournal<'a> {
    /// Latest policy classification shared with the validated journal.
    last: &'a HashMap<String, PolicyDecision>,
}

impl PolicyDecisionJournal<'_> {
    /// Returns the latest policy classification for one finding.
    fn last_decision(&self, id: &str) -> Option<PolicyDecision> {
        self.last.get(id).copied()
    }
}

/// Retains the first human verdict that disqualifies a policy-only journal.
struct HumanVerdictContext {
    /// First finding whose history crossed the policy-only boundary.
    finding_id: String,
    /// Human verdict vocabulary value retained for diagnostics.
    decision: DecisionValue,
}

/// Identifies a self-review journal whose history contains a human verdict.
#[ohno::error]
#[display(
    "Self-review journal {} contains human verdict '{decision}' for finding '{finding_id}'",
    journal_path.display()
)]
struct SelfReviewHumanVerdictJournal {
    /// Policy journal that violated the self-review boundary.
    journal_path: PathBuf,
    /// Finding whose history contains the human verdict.
    finding_id: String,
    /// Canonical human verdict retained in the typed diagnostic.
    decision: &'static str,
}

/// Identifies a current artifact finding absent from a policy journal.
#[ohno::error]
#[display(
    "Self-review journal {} does not classify finding '{finding_id}'",
    journal_path.display()
)]
struct IncompleteSelfReviewClassification {
    /// Policy journal missing the current finding's classification.
    journal_path: PathBuf,
    /// Current artifact finding that still needs classification.
    finding_id: String,
}

/// Identifies a journal verdict outside the canonical decision vocabulary.
#[ohno::error]
struct UnknownJournalDecision;

/// Appends a validated batch to the decision journal under one transaction.
///
/// # Errors
///
/// Rejects invalid batches, malformed journals, and file failures.
pub fn add_decisions(
    path: &Path,
    plan_path: &Path,
    audit_feedback_path: Option<&Path>,
    policy_classification: bool,
    recorded_utc: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    reject_same_file(path, plan_path)?;
    if let Some(feedback_path) = audit_feedback_path {
        reject_same_file(path, feedback_path)?;
    }
    let plan = match workflow_plan::read(PlanKind::Decisions, plan_path, clock) {
        Ok(plan) => plan,
        Err(error) => {
            if let Some(message) = decision_plan_diagnostic(plan_path, clock) {
                return Err(invalid(message));
            }
            return Err(error);
        }
    };
    if plan.items().is_empty() {
        return Err(invalid("Decision plan must not be empty"));
    }
    let mut requests = Vec::new();
    for item in plan.items() {
        let PlanItem::Decision(decision) = item else {
            return Err(invalid("Expected a decision plan"));
        };
        requests.push(decision.clone());
    }
    append_decisions(
        path,
        requests,
        audit_feedback_path,
        policy_classification,
        recorded_utc,
        clock,
    )
}

/// Commits one validated Phase 5 shard under the journal transaction.
///
/// # Errors
///
/// Rejects stale passes, changed inputs, invalid plans, conflicts, and file failures.
pub fn add_shard_decisions(
    path: &Path,
    plan_path: &Path,
    shard_manifest_path: &Path,
    shard_id: &str,
    allow_partial_subset: bool,
    recorded_utc: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    add_shard_decisions_inner(
        path,
        plan_path,
        shard_manifest_path,
        shard_id,
        allow_partial_subset,
        recorded_utc,
        clock,
    )
}

/// Atomically commits every selected shard in one classification pass.
///
/// The journal lock remains exclusive while all worker results, immutable
/// bindings, and human history are rechecked. The journal and pass commit are
/// restored to their original state if final publication fails.
pub(crate) fn add_classification_pass_decisions(
    path: &Path,
    shard_manifest_path: &Path,
    accepted: &[(String, PathBuf)],
    pass_commit_path: &Path,
    recorded_utc: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    text(recorded_utc, "recordedUtc")?;
    validate_timestamp(clock.now(), recorded_utc)?;
    let (manifest, _) = classification_shards::read_manifest_bytes(shard_manifest_path, clock)?;
    let source = verify_source(
        Path::new(&manifest.session_state),
        manifest.source.pinned_commit.as_deref(),
        Some(manifest.source.source_generation),
        &NativeProcess::new(Path::new(&manifest.session_state)),
        clock,
    )?;
    let active_path =
        classification_shards::expected_active_pass_path(&manifest, shard_manifest_path)?;
    let active_transaction = FileTransaction::open(&resolve_write_path(&active_path)?, clock)?;
    let journal_path = resolve_write_path(path)?;
    let journal_transaction = FileTransaction::open(&journal_path, clock)?;
    if let Some(bytes) = read_bytes(pass_commit_path, clock)? {
        let persisted = parse(&bytes)?;
        return Ok(persisted);
    }
    let (manifest, manifest_bytes) =
        classification_shards::read_manifest_bytes(shard_manifest_path, clock)?;
    let expected: HashSet<_> = manifest
        .shards
        .iter()
        .map(|shard| shard.shard_id.as_str())
        .collect();
    let actual: HashSet<_> = accepted
        .iter()
        .map(|(shard_id, _)| shard_id.as_str())
        .collect();
    if accepted.len() != expected.len() || actual != expected {
        return Err(invalid(
            "Classification pass does not provide every shard exactly once",
        ));
    }
    let document_bytes = journal_transaction.read_bytes()?;
    let mut document = match document_bytes.as_deref() {
        Some(bytes) => validate_decisions(parse(bytes)?, clock)?.document,
        None => json!({"schemaVersion":1,"decisions":[]}),
    };
    let history = array(&document, "decisions")?.clone();
    let mut additions = Vec::new();
    let mut shard_commits = Vec::new();
    for (shard_id, plan_path) in accepted {
        let shard = classification_shards::select_shard(&manifest, shard_id)?;
        classification_shards::verify_commit_bindings(
            &manifest,
            &manifest_bytes,
            shard_manifest_path,
            &journal_path,
            &shard,
            source.record(),
            clock,
        )?;
        let output_directory =
            classification_shards::normalized_path(Path::new(&shard.output_directory))?;
        if classification_shards::normalized_path(plan_path)?.parent()
            != Some(output_directory.as_path())
        {
            return Err(invalid(
                "Decision plan is outside its manifest-owned shard output directory",
            ));
        }
        let input: ShardDecisionsInput = serde_json::from_value(parse_json(
            &read_bytes(plan_path, clock)?
                .ok_or_else(|| invalid("Shard decision input is missing"))?,
        )?)
        .map_err(|error| {
            caused_by(
                ErrorKind::InvalidInput,
                "Invalid shard decision input",
                error,
            )
        })?;
        let requests = input
            .decisions
            .into_iter()
            .map(|decision| Decision {
                finding_id: decision.finding_id,
                decision: decision.decision,
                reason: Some(decision.reason),
                feedback: None,
            })
            .collect::<Vec<_>>();
        classification_shards::validate_plan_items(&requests, &shard, false)?;
        let mut recorded = Vec::new();
        let mut replayed = Vec::new();
        for request in requests {
            let prior = history
                .iter()
                .filter(|record| {
                    record.get("findingId").and_then(Value::as_str)
                        == Some(request.finding_id.as_str())
                })
                .collect::<Vec<_>>();
            if prior.is_empty() {
                recorded.push(request.finding_id.clone());
                additions.push(request);
                continue;
            }
            let exact = prior.iter().all(|record| {
                record.get("decision").and_then(Value::as_str)
                    == Some(decision_wire_value(request.decision))
                    && record.get("reason").and_then(Value::as_str) == request.reason.as_deref()
                    && record
                        .get("feedback")
                        .and_then(Value::as_str)
                        .is_none_or(str::is_empty)
            });
            if !exact {
                return Err(invalid(format!(
                    "Shard decision conflicts with journal history for '{}'",
                    request.finding_id
                )));
            }
            replayed.push(request.finding_id);
        }
        shard_commits.push(json!({
            "shardId":shard_id,
            "recorded":recorded,
            "replayed":replayed
        }));
    }
    if let Some(array) = document.get_mut("decisions").and_then(Value::as_array_mut) {
        for request in additions {
            let mut record = serde_json::to_value(request)?;
            record
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid decision"))?
                .insert("recordedUtc".to_owned(), json!(recorded_utc));
            array.push(record);
        }
    } else {
        return Err(invalid("Invalid decision journal"));
    }
    let commit = json!({
        "schemaVersion":1,
        "passId":manifest.pass_id,
        "manifestSha256":ss_ai_review_context::bytes_hash(&manifest_bytes),
        "shardCommits":shard_commits
    });
    let journal_result = (|| -> Result<(), AppError> {
        write(&journal_transaction, &document)?;
        if !crate::private_outputs::publish_once(pass_commit_path, &commit, clock)? {
            let persisted = parse(
                &read_bytes(pass_commit_path, clock)?
                    .ok_or_else(|| invalid("Classification pass commit disappeared"))?,
            )?;
            if persisted != commit {
                return Err(invalid(
                    "Classification pass commit changed during publication",
                ));
            }
        }
        Ok(())
    })();
    if let Err(error) = journal_result {
        match document_bytes {
            Some(bytes) => journal_transaction.write_bytes(&bytes)?,
            None if journal_path.exists() => fs::remove_file(&journal_path).map_err(|error| {
                caused_by(
                    ErrorKind::Io,
                    "Cannot restore absent classification journal",
                    error,
                )
            })?,
            None => {}
        }
        return Err(error);
    }
    drop(active_transaction);
    Ok(commit)
}

fn add_shard_decisions_inner(
    path: &Path,
    plan_path: &Path,
    shard_manifest_path: &Path,
    shard_id: &str,
    allow_partial_subset: bool,
    recorded_utc: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    reject_same_file(path, plan_path)?;
    text(recorded_utc, "recordedUtc")?;
    validate_timestamp(clock.now(), recorded_utc)?;
    let (manifest, _) = classification_shards::read_manifest_bytes(shard_manifest_path, clock)?;
    // Source authority is acquired before pass and journal transactions and is
    // retained through commit, matching preparation's strict lock order.
    let source = verify_source(
        Path::new(&manifest.session_state),
        manifest.source.pinned_commit.as_deref(),
        Some(manifest.source.source_generation),
        &NativeProcess::new(Path::new(&manifest.session_state)),
        clock,
    )?;
    let active_path =
        classification_shards::expected_active_pass_path(&manifest, shard_manifest_path)?;
    // The source and active-pass transactions are retained through the journal
    // transaction so a late pass cannot publish against retired authority.
    let active_path = resolve_write_path(&active_path)?;
    let path = resolve_write_path(path)?;
    let active_transaction = FileTransaction::open(&active_path, clock)?;
    let transaction = FileTransaction::open(&path, clock)?;
    // Re-read the manifest only after both locks are held so every bound path and
    // digest participates in the commit transaction.
    let (manifest, manifest_bytes) =
        classification_shards::read_manifest_bytes(shard_manifest_path, clock)?;
    let shard = classification_shards::select_shard(&manifest, shard_id)?;
    let locked_active_path =
        classification_shards::expected_active_pass_path(&manifest, shard_manifest_path)?;
    if classification_shards::normalized_path(&locked_active_path)?
        != classification_shards::normalized_path(&active_path)?
    {
        return Err(invalid("Shard manifest changed active-pass binding"));
    }
    classification_shards::verify_commit_bindings(
        &manifest,
        &manifest_bytes,
        shard_manifest_path,
        &path,
        &shard,
        source.record(),
        clock,
    )?;
    let output_directory =
        classification_shards::normalized_path(Path::new(&shard.output_directory))?;
    let plan_path_normalized = classification_shards::normalized_path(plan_path)?;
    if plan_path_normalized.parent() != Some(output_directory.as_path()) {
        return Err(invalid(
            "Decision plan is outside the manifest-selected shard output directory",
        ));
    }
    let plan_bytes =
        read_bytes(plan_path, clock)?.ok_or_else(|| invalid("Shard decision input is missing"))?;
    let input: ShardDecisionsInput =
        serde_json::from_value(parse_json(&plan_bytes)?).map_err(|error| {
            caused_by(
                ErrorKind::InvalidInput,
                "Invalid shard decision input",
                error,
            )
        })?;
    let requests = input
        .decisions
        .into_iter()
        .map(|decision| Decision {
            finding_id: decision.finding_id,
            decision: decision.decision,
            reason: Some(decision.reason),
            feedback: None,
        })
        .collect::<Vec<_>>();
    classification_shards::validate_plan_items(&requests, &shard, allow_partial_subset)?;

    let mut document = match transaction.read_bytes()? {
        Some(bytes) => parse(&bytes)?,
        None => json!({"schemaVersion": 1, "decisions": []}),
    };
    document = validate_decisions(document, clock)?.document;
    let history = array(&document, "decisions")?;
    let mut additions = Vec::new();
    let mut recorded = Vec::new();
    let mut replayed = Vec::new();
    for mut request in requests {
        if request
            .feedback
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            request.feedback = None;
        }
        let prior: Vec<_> = history
            .iter()
            .filter(|record| {
                record.get("findingId").and_then(Value::as_str) == Some(&request.finding_id)
            })
            .collect();
        if prior.is_empty() {
            recorded.push(request.finding_id.clone());
            additions.push(request);
            continue;
        }
        let request_reason = request.reason.as_deref();
        let exact = prior.iter().all(|record| {
            record.get("decision").and_then(Value::as_str)
                == Some(decision_wire_value(request.decision))
                && record.get("reason").and_then(Value::as_str) == request_reason
                && record
                    .get("feedback")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
        });
        if !exact {
            return Err(invalid(format!(
                "Shard decision conflicts with journal history for '{}'",
                request.finding_id
            )));
        }
        replayed.push(request.finding_id);
    }
    if !additions.is_empty() {
        let decisions = document
            .get_mut("decisions")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("Invalid journal"))?;
        for request in additions {
            let mut record = serde_json::to_value(request)?;
            let object = record
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid decision"))?;
            object.insert("recordedUtc".to_owned(), json!(recorded_utc));
            decisions.push(record);
        }
        write(&transaction, &document)?;
    }
    // Retain the active-pass transaction through journal publication. The prior
    // pass cannot be replaced between its final identity check and this commit.
    drop(active_transaction);
    Ok(json!({
        "decisionsPath": path,
        "recorded": recorded,
        "replayed": replayed,
        "shardId": shard_id,
        "partialSubset": allow_partial_subset
    }))
}

/// Records one authored decision without relaxing persisted plan schemas.
///
/// # Errors
///
/// Rejects invalid input, unauthorized policy decisions, malformed journals, and file failures.
pub fn add_decision(
    path: &Path,
    item_path: &Path,
    audit_feedback_path: Option<&Path>,
    policy_classification: bool,
    recorded_utc: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    reject_same_file(path, item_path)?;
    if let Some(feedback_path) = audit_feedback_path {
        reject_same_file(path, feedback_path)?;
    }
    let bytes =
        read_bytes(item_path, clock)?.ok_or_else(|| invalid("Decision input is missing"))?;
    let mut value = parse_json(&bytes)?;
    // The authored boundary accepts case and surrounding whitespace; plan and
    // journal readers retain their strict canonical vocabulary.
    if let Some(text) = value.get("decision").and_then(Value::as_str) {
        let canonical = text.trim().to_lowercase();
        if serde_json::from_value::<DecisionValue>(json!(canonical)).is_err()
            && let Some(id) = value.get("findingId").and_then(Value::as_str)
        {
            return Err(invalid(format!(
                "Unknown decision '{text}' for finding '{id}'"
            )));
        }
        if let Some(decision) = value.get_mut("decision") {
            *decision = json!(canonical);
        }
    }
    let PlanItem::Decision(decision) = workflow_plan::parse_item(PlanKind::Decisions, value)?
    else {
        return Err(invalid("Expected a decision"));
    };
    append_decisions(
        path,
        vec![decision],
        audit_feedback_path,
        policy_classification,
        recorded_utc,
        clock,
    )
}

/// Commits a fully validated decision request through the common authority gate.
fn append_decisions(
    path: &Path,
    mut requests: Vec<Decision>,
    audit_feedback_path: Option<&Path>,
    policy_classification: bool,
    recorded_utc: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if let Some(feedback_path) = audit_feedback_path {
        let [request] = requests.as_mut_slice() else {
            return Err(invalid(
                "--audit-feedback-path requires exactly one decision via --item-path or a single-item --plan-path, with no inline feedback or --policy-classification",
            ));
        };
        if policy_classification || request.feedback.is_some() {
            return Err(invalid(
                "--audit-feedback-path requires exactly one decision via --item-path or a single-item --plan-path, with no inline feedback or --policy-classification",
            ));
        }
        let feedback = get_feedback(feedback_path, &request.finding_id, clock)?;
        if !feedback.trim().is_empty() {
            request.feedback = Some(feedback);
        }
    }
    text(recorded_utc, "recordedUtc")?;
    validate_timestamp(clock.now(), recorded_utc)?;
    let mut ids = HashSet::new();
    for request in &requests {
        if !ids.insert(&request.finding_id) {
            return Err(invalid("A decision batch repeats a finding"));
        }
        if policy_classification
            && (!matches!(
                request.decision,
                DecisionValue::AutoApproved | DecisionValue::NeedsAudit
            ) || request
                .feedback
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()))
        {
            return Err(invalid(
                "Policy classification cannot record user decisions or feedback",
            ));
        }
    }
    let path = resolve_write_path(path)?;
    let transaction = FileTransaction::open(&path, clock)?;
    let mut document = match transaction.read_bytes()? {
        Some(bytes) => parse(&bytes)?,
        None => json!({"schemaVersion": 1, "decisions": []}),
    };
    document = validate_decisions(document, clock)?.document;
    let decisions = document
        .get_mut("decisions")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("Invalid journal"))?;
    let mut recorded = Vec::new();
    for mut request in requests {
        // Check feedback presence before omitting blank optional text.
        if request
            .reason
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            request.reason = None;
        }
        if request
            .feedback
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            request.feedback = None;
        }
        recorded.push(request.finding_id.clone());
        let mut record = serde_json::to_value(request)?;
        let object = record
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid decision"))?;
        object.insert("recordedUtc".to_owned(), json!(recorded_utc));
        decisions.push(record);
    }
    write(&transaction, &document)?;
    Ok(json!({"decisionsPath": path, "recorded": recorded}))
}

/// Returns the next unclassified finding without consuming it.
///
/// # Errors
///
/// Rejects invalid artifacts or decision journals.
pub fn poll_classification(
    artifact_path: &Path,
    decisions_path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let artifact = read_artifact(artifact_path, clock)?;
    consolidated(&artifact)?;
    let decisions = read_journal(decisions_path, clock)?;
    let eligibility = classification_eligibility(&artifact, &decisions)?;
    Ok(json!({
        "isComplete": eligibility.remaining_count == 0,
        "remainingCount": eligibility.remaining_count,
        "finding": eligibility.eligible_findings.first().cloned().unwrap_or(Value::Null),
        "auditFindingIds": eligibility.audit_finding_ids
    }))
}

/// Prepares immutable bounded Phase 5 classification work.
///
/// # Errors
///
/// Rejects malformed inputs, path aliases, and publication failures.
#[expect(
    clippy::too_many_arguments,
    reason = "Each Phase 5 input and output participates in independent freshness binding"
)]
pub fn prepare_classification_shards(
    session_state: &Path,
    artifact_path: &Path,
    decisions_path: &Path,
    manifest_path: &Path,
    scope_path: &Path,
    context_path: Option<&Path>,
    output_directory: &Path,
    max_items: NonZeroUsize,
    max_bytes: NonZeroUsize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    classification_shards::prepare(
        session_state,
        artifact_path,
        decisions_path,
        manifest_path,
        scope_path,
        context_path,
        output_directory,
        max_items,
        max_bytes,
        clock,
    )
}

/// Selects findings using the single eligibility contract shared by Phase 5.
pub(crate) fn classification_eligibility(
    artifact: &Value,
    decisions: &DecisionJournal,
) -> Result<ClassificationEligibility, AppError> {
    consolidated(artifact)?;
    let mut eligible_findings = Vec::new();
    let mut audit_finding_ids = Vec::new();
    for finding in array(artifact, "findings")? {
        let id = required_text(finding, "id")?;
        match decisions.last_decision(id) {
            None => {
                eligible_findings.push(finding.clone());
                audit_finding_ids.push(id.to_owned());
            }
            Some(DecisionValue::NeedsAudit) => audit_finding_ids.push(id.to_owned()),
            Some(_) => {}
        }
    }
    Ok(ClassificationEligibility {
        remaining_count: eligible_findings.len(),
        eligible_findings,
        audit_finding_ids,
    })
}

/// Returns findings that policy classification left for manual audit.
///
/// # Errors
///
/// Rejects incomplete or non-policy classification and malformed inputs.
pub(crate) fn self_review_unaudited_ids<'a>(
    artifact: &'a Value,
    decisions_path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<&'a str>, AppError> {
    consolidated(artifact)?;
    let decisions = read_journal(decisions_path, clock)?;
    let policy_decisions = decisions.policy_decisions().map_err(|human| -> AppError {
        caused_by(
            ErrorKind::InvalidInput,
            format!(
                "Self-review journal contains human verdict for finding '{}'",
                human.finding_id
            ),
            SelfReviewHumanVerdictJournal::new(
                decisions_path.to_path_buf(),
                human.finding_id.clone(),
                decision_name(human.decision),
            ),
        )
        .into()
    })?;
    let mut unaudited = Vec::new();
    for finding in array(artifact, "findings")? {
        let id = required_text(finding, "id")?;
        match policy_decisions.last_decision(id) {
            Some(PolicyDecision::AutoApproved) => {}
            Some(PolicyDecision::NeedsAudit) => unaudited.push(id),
            None => {
                return Err(caused_by(
                    ErrorKind::InvalidInput,
                    format!(
                        "Self-review classification is incomplete for finding '{id}'; classify every finding before rendering"
                    ),
                    IncompleteSelfReviewClassification::new(
                        decisions_path.to_path_buf(),
                        id.to_owned(),
                    ),
                )
                .into());
            }
        }
    }
    Ok(unaudited)
}

/// Saves an immutable user response for an existing finding.
///
/// # Errors
///
/// Rejects invalid responses, missing findings, conflicts, and file failures.
pub fn add_feedback(
    path: &Path,
    findings_path: &Path,
    response_id: &str,
    finding_id: &str,
    text_path: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    reject_same_file(path, findings_path)?;
    reject_same_file(path, text_path)?;
    let bytes =
        read_bytes(text_path, clock)?.ok_or_else(|| invalid("Feedback text file is missing"))?;
    let message = decode_file_text(&bytes);
    text(response_id, "responseId")?;
    if !response_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(invalid("Invalid responseId"));
    }
    text(finding_id, "findingId")?;
    text(&message, "text")?;
    let artifact = read_artifact(findings_path, clock)?;
    if !array(&artifact, "findings")?
        .iter()
        .any(|f| f.get("id").and_then(Value::as_str) == Some(finding_id))
    {
        return Err(invalid("Feedback names an unknown finding"));
    }
    let path = resolve_write_path(path)?;
    let transaction = FileTransaction::open(&path, clock)?;
    let mut document = match transaction.read_bytes()? {
        Some(bytes) => parse(&bytes)?,
        None => json!({"schemaVersion": 1, "feedback": []}),
    };
    validate_feedback(&document)?;
    let item = json!({"responseId": response_id, "findingId": finding_id, "text": message});
    let entries = document
        .get_mut("feedback")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("Invalid feedback"))?;
    for entry in entries.iter() {
        if entry.get("responseId").and_then(Value::as_str) == Some(response_id)
            && entry.get("findingId").and_then(Value::as_str) == Some(finding_id)
        {
            if entry == &item {
                return Ok(());
            }
            return Err(invalid("Feedback response is immutable"));
        }
    }
    entries.push(item);
    write(&transaction, &document)
}

/// Reads a finding's user responses in their original order.
///
/// # Errors
///
/// Rejects missing or malformed feedback records.
pub fn get_feedback(path: &Path, finding_id: &str, clock: &dyn Clock) -> Result<String, AppError> {
    let document = read_required(path, clock)?;
    validate_feedback(&document)?;
    let mut messages = Vec::new();
    for entry in array(&document, "feedback")? {
        if required_text(entry, "findingId")? == finding_id {
            messages.push(required_text(entry, "text")?);
        }
    }
    Ok(messages.join("\n\n"))
}

/// Reads a commit-bound merge decision without translating it into a finding decision.
///
/// # Errors
///
/// Rejects malformed decisions or approvals for another pull request or source commit.
pub fn test_merge_approval(
    path: &Path,
    pr_url: &str,
    source_commit: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let document = read_required(path, clock)?;
    validate_merge(&document)?;
    check_merge(&document, pr_url, source_commit)
}

/// Records a merge decision or carries an existing approval to a new capture.
///
/// # Errors
///
/// Rejects invalid captures, inconsistent decisions, and self-approval.
pub fn set_merge_approval(
    path: &Path,
    context_path: &Path,
    approve: bool,
    previous_context_path: Option<&Path>,
    carry_forward: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    reject_same_file(path, context_path)?;
    if let Some(previous) = previous_context_path {
        reject_same_file(path, previous)?;
    }
    let context = read_capture(context_path, clock)?;
    let previous = previous_context_path
        .map(|path| read_capture(path, clock))
        .transpose()?;
    set_merge_approval_from_context(
        path,
        &context,
        approve,
        previous.as_ref(),
        carry_forward,
        clock,
    )
}

/// Applies the same binding and authority checks to both context sources.
fn set_merge_approval_from_context(
    path: &Path,
    context: &Value,
    approve: bool,
    previous: Option<&Value>,
    carry_forward: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    validate_capture_version(context)?;
    if let Some(previous) = previous {
        validate_capture_version(previous)?;
    }
    let url = required_text(context, "pullRequestUrl")?;
    let pr = context
        .get("pullRequest")
        .ok_or_else(|| invalid("Missing pull request"))?;
    let commit = required_text(pr, "reviewedSourceCommit")?;
    validate_merge(&json!({"schemaVersion": 1, "pullRequestUrl": url,
        "approveMerge": false, "approvedSourceCommit": commit}))?;
    if carry_forward != previous.is_some() || (carry_forward && approve) {
        return Err(invalid("Invalid carry-forward arguments"));
    }
    if let Some(previous) = previous {
        let previous_pr = previous
            .get("pullRequest")
            .ok_or_else(|| invalid("Missing pull request"))?;
        validate_merge(&json!({"schemaVersion": 1,
            "pullRequestUrl": required_text(previous, "pullRequestUrl")?,
            "approveMerge": false,
            "approvedSourceCommit": required_text(previous_pr, "reviewedSourceCommit")?}))?;
    }
    let path = resolve_write_path(path)?;
    let transaction = FileTransaction::open(&path, clock)?;
    let existing = transaction
        .read_bytes()?
        .map(|bytes| parse(&bytes))
        .transpose()?;
    if let Some(record) = &existing {
        validate_merge(record)?;
        if required_text(record, "pullRequestUrl")? != url {
            return Err(invalid(
                "Merge decision belongs to a different pull request",
            ));
        }
    }
    let approve = if let Some(previous) = previous {
        if required_text(previous, "pullRequestUrl")? != url {
            return Err(invalid("Captures name different pull requests"));
        }
        let Some(record) = &existing else {
            return Ok(json!({"status": "NoApproval", "sourceCommit": commit}));
        };
        // A retry after a lost response may already have carried the approval to this commit.
        // Recognize that replay before checking the previous commit.
        if record.get("approveMerge").and_then(Value::as_bool) == Some(true)
            && record.get("approvedSourceCommit").and_then(Value::as_str) == Some(commit)
        {
            if pr.get("isAuthoredBySelf").and_then(Value::as_bool) != Some(false) {
                return Err(invalid(
                    "Cannot approve a self-authored pull request or unknown authorship",
                ));
            }
            return Ok(json!({"status": "Recorded", "sourceCommit": commit}));
        }
        let previous_pr = previous
            .get("pullRequest")
            .ok_or_else(|| invalid("Missing pull request"))?;
        let previous_commit = required_text(previous_pr, "reviewedSourceCommit")?;
        if !check_merge(record, url, previous_commit)? {
            return Ok(json!({"status": "NoApproval", "sourceCommit": commit}));
        }
        true
    } else {
        approve
    };
    if approve && pr.get("isAuthoredBySelf").and_then(Value::as_bool) != Some(false) {
        return Err(invalid(
            "Cannot approve a self-authored pull request or unknown authorship",
        ));
    }
    let record = json!({"schemaVersion": 1, "pullRequestUrl": url,
        "approveMerge": approve, "approvedSourceCommit": commit});
    validate_merge(&record)?;
    write(&transaction, &record)?;
    Ok(json!({"status": "Recorded", "sourceCommit": commit}))
}

/// Validates the journal once and builds the replay index in journal order.
fn validate_decisions(document: Value, clock: &dyn Clock) -> Result<DecisionJournal, AppError> {
    object_fields(&document, &["schemaVersion", "decisions"])?;
    version(&document)?;
    let mut last = HashMap::new();
    let mut policy_last = HashMap::new();
    let mut human_verdict = None;
    for record in array(&document, "decisions")? {
        let (finding_id, decision) = validate_decision(record)?;
        // Later lookup uses the latest decision for each finding, but self-review
        // must reject the journal if any entry crossed the no-human-audit boundary.
        // A superseded human verdict therefore disqualifies the complete history.
        match decision {
            DecisionValue::AutoApproved => {
                policy_last.insert(finding_id.to_owned(), PolicyDecision::AutoApproved);
            }
            DecisionValue::NeedsAudit => {
                policy_last.insert(finding_id.to_owned(), PolicyDecision::NeedsAudit);
            }
            human => {
                if human_verdict.is_none() {
                    human_verdict = Some(HumanVerdictContext {
                        finding_id: finding_id.to_owned(),
                        decision: human,
                    });
                }
            }
        }
        validate_timestamp(clock.now(), required_text(record, "recordedUtc")?)?;
        if let Some(previous) = last.get_mut(finding_id) {
            *previous = decision;
        } else {
            last.insert(finding_id.to_owned(), decision);
        }
    }
    Ok(DecisionJournal {
        document,
        last,
        policy_history: human_verdict.map_or_else(
            || PolicyHistory::PolicyOnly(policy_last),
            PolicyHistory::ContainsHuman,
        ),
    })
}

/// Provides stable context for a human verdict retained in journal history.
fn decision_name(decision: DecisionValue) -> &'static str {
    match decision {
        DecisionValue::Approved => "approved",
        DecisionValue::Rejected => "rejected",
        DecisionValue::Dropped => "dropped",
        DecisionValue::AutoApproved | DecisionValue::NeedsAudit => "policy classification",
    }
}

/// Converts a policy verdict to the canonical persisted spelling.
fn decision_wire_value(decision: DecisionValue) -> &'static str {
    match decision {
        DecisionValue::Approved => "approved",
        DecisionValue::Rejected => "rejected",
        DecisionValue::Dropped => "dropped",
        DecisionValue::AutoApproved => "auto-approved",
        DecisionValue::NeedsAudit => "needs-audit",
    }
}

/// Validates journal entries without coercing malformed JSON.
fn validate_decision(record: &Value) -> Result<(&str, DecisionValue), AppError> {
    object_fields(
        record,
        &["findingId", "decision", "reason", "feedback", "recordedUtc"],
    )?;
    let finding_id = required_text(record, "findingId")?;
    let decision = required_text(record, "decision")?;
    let decision = decision_value(decision, finding_id)?;
    for name in ["reason", "feedback"] {
        if record.get(name).is_some_and(|v| !v.is_string()) {
            return Err(invalid("Invalid decision text"));
        }
    }
    required_text(record, "recordedUtc")?;
    Ok((finding_id, decision))
}

/// Interprets a canonical journal verdict while preserving useful diagnostics.
fn decision_value(decision: &str, finding_id: &str) -> Result<DecisionValue, AppError> {
    DecisionValue::deserialize(StrDeserializer::<DeserializeError>::new(decision)).map_err(
        |_error| {
            UnknownJournalDecision::caused_by(
                invalid(format!(
                    "Unknown decision '{decision}' for finding '{finding_id}'"
                ))
                .into_std_error(),
            )
            .into()
        },
    )
}

/// Adds a useful field path to a rejected typed decision plan.
fn decision_plan_diagnostic(path: &Path, clock: &dyn Clock) -> Option<String> {
    // The canonical plan reader decides validity; this inspection only improves its error.
    let bytes = read_bytes(path, clock).ok()??;
    let value = parse_json(&bytes).ok()?;
    for (index, item) in value.get("decisions")?.as_array()?.iter().enumerate() {
        if let Some(decision) = item.get("decision")
            && serde_json::from_value::<DecisionValue>(decision.clone()).is_err()
        {
            return Some(format!("Invalid decisions/{index}/decision"));
        }
    }
    None
}

/// Enforces feedback response identity and immutability on reads and writes.
pub(crate) fn validate_feedback(document: &Value) -> Result<(), AppError> {
    object_fields(document, &["schemaVersion", "feedback"])?;
    version(document)?;
    let mut seen = HashSet::new();
    for entry in array(document, "feedback")? {
        object_fields(entry, &["responseId", "findingId", "text"])?;
        let response = required_text(entry, "responseId")?;
        if !response
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(invalid("Invalid responseId"));
        }
        let finding = required_text(entry, "findingId")?;
        required_text(entry, "text")?;
        if !seen.insert((response, finding)) {
            return Err(invalid("Duplicate feedback response"));
        }
    }
    Ok(())
}

/// Validates the independent merge decision schema.
fn validate_merge(document: &Value) -> Result<(), AppError> {
    object_fields(
        document,
        &[
            "schemaVersion",
            "pullRequestUrl",
            "approveMerge",
            "approvedSourceCommit",
        ],
    )?;
    version(document)?;
    required_text(document, "pullRequestUrl")?;
    document
        .get("approveMerge")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("Invalid merge approval schema: approveMerge must be a boolean"))?;
    let commit = required_text(document, "approvedSourceCommit")?;
    if !(40..=64).contains(&commit.len()) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("Invalid approved source commit"));
    }
    Ok(())
}

/// Checks a merge record against the requested pull request and commit.
fn check_merge(document: &Value, url: &str, commit: &str) -> Result<bool, AppError> {
    if required_text(document, "pullRequestUrl")? != url {
        return Err(invalid(
            "Merge decision belongs to a different pull request",
        ));
    }
    let approved = document
        .get("approveMerge")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("Invalid merge decision"))?;
    if approved && required_text(document, "approvedSourceCommit")? != commit {
        return Err(invalid(
            "Merge approval belongs to a different source commit",
        ));
    }
    Ok(approved)
}

/// Reads a journal, treating absence as an empty journal rather than an approval.
///
/// # Errors
///
/// Rejects malformed journals and file errors.
pub fn read_decisions(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    Ok(read_journal(path, clock)?.document)
}

/// Reads and validates the journal for typed replay.
pub(crate) fn read_journal(path: &Path, clock: &dyn Clock) -> Result<DecisionJournal, AppError> {
    let document = match read_bytes(path, clock)? {
        Some(bytes) => parse(&bytes)?,
        None => json!({"schemaVersion": 1, "decisions": []}),
    };
    validate_decisions(document, clock)
}

/// Selects the last recorded decision without changing journal history.
///
/// # Errors
///
/// Rejects malformed decision entries.
pub fn last_decision(document: &Value, id: &str) -> Result<Option<DecisionValue>, AppError> {
    for record in array(document, "decisions")?.iter().rev() {
        if required_text(record, "findingId")? == id {
            return decision_value(required_text(record, "decision")?, id).map(Some);
        }
    }
    Ok(None)
}

/// Requires the consolidated artifact used by the audit.
fn consolidated(document: &Value) -> Result<(), AppError> {
    if document.get("kind").and_then(Value::as_str) != Some("consolidated") {
        return Err(invalid("Audit requires a consolidated artifact"));
    }
    Ok(())
}

/// Reads a required JSON file with concurrent-reader semantics.
fn read_required(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let bytes = read_bytes(path, clock)?
        .ok_or_else(|| invalid(format!("Missing file: {}", path.display())))?;
    parse(&bytes)
}

/// Parses an entire JSON record.
fn parse(bytes: &[u8]) -> Result<Value, AppError> {
    parse_json(bytes)
}

/// Prevents a record writer from replacing a source reached through an alias.
pub(crate) fn reject_same_file(output: &Path, input: &Path) -> Result<(), AppError> {
    let identity_for = |path: &Path| -> Option<PathBuf> {
        if let Ok(path) = fs::canonicalize(path) {
            return Some(path);
        }

        let path = absolute(path).ok()?;
        let mut ancestor = path.as_path();
        let mut missing = Vec::new();
        let mut resolved = loop {
            if let Ok(resolved) = fs::canonicalize(ancestor) {
                break resolved;
            }
            missing.push(ancestor.file_name()?.to_owned());
            ancestor = ancestor.parent()?;
        };
        let case_insensitive = crate::review_work::directory_case_insensitive(&resolved);
        for component in missing.into_iter().rev() {
            resolved.push(if case_insensitive {
                OsString::from(component.to_string_lossy().to_lowercase())
            } else {
                component
            });
        }
        Some(resolved)
    };
    let identity = |path: &Path| -> Option<PathBuf> {
        // Canonicalize the original spelling first so existing paths preserve
        // filesystem traversal order. Absolute fallback resolves bare relative
        // filenames without requiring their empty parent spelling to exist.
        identity_for(path).or_else(|| identity_for(&absolute(path).ok()?))
    };
    if output == input
        || identity(output)
            .zip(identity(input))
            .is_some_and(|(output, input)| output == input)
        || match (
            output.try_exists().map_err(|error| {
                io_error(
                    format!(
                        "Cannot inspect output path {} while checking input path {}",
                        output.display(),
                        input.display()
                    ),
                    error,
                )
            })?,
            input.try_exists().map_err(|error| {
                io_error(
                    format!(
                        "Cannot inspect input path {} while checking output path {}",
                        input.display(),
                        output.display()
                    ),
                    error,
                )
            })?,
        ) {
            (true, true) => is_same_file(output, input).map_err(|error| {
                io_error(
                    format!(
                        "Cannot compare output path {} with input path {}",
                        output.display(),
                        input.display()
                    ),
                    error,
                )
            })?,
            _ => false,
        }
    {
        return Err(invalid("Output must not overwrite an input"));
    }
    Ok(())
}

/// Classifies contextual filesystem failures at the alias-check boundary.
fn io_error(message: impl Into<String>, error: IoError) -> AppError {
    caused_by(ErrorKind::Io, message, error).into()
}

/// Resolves aliases before a transaction locks and atomically replaces a path.
///
/// Existing paths resolve completely. Missing paths retain their suffix while
/// resolving the nearest existing ancestor, so transactions can still create
/// their final parent directories.
pub(crate) fn resolve_write_path(path: &Path) -> Result<PathBuf, AppError> {
    match fs::canonicalize(path) {
        Ok(path) => return Ok(path),
        Err(error) if error.kind() != IoErrorKind::NotFound => {
            return Err(caused_by(ErrorKind::Io, "Cannot canonicalize output path", error).into());
        }
        Err(_) => {}
    }

    if path
        .components()
        .any(|component| component == std::path::Component::ParentDir)
    {
        return Err(invalid(
            "Output path cannot contain unresolved parent components",
        ));
    }
    let absolute = absolute(path)
        .map_err(|error| caused_by(ErrorKind::Io, "Cannot resolve output path", error))?;
    let mut ancestor = absolute.as_path();
    let mut missing = Vec::new();
    let mut resolved = loop {
        match fs::canonicalize(ancestor) {
            Ok(path) => break path,
            Err(error) if error.kind() == IoErrorKind::NotFound => {
                let component = ancestor
                    .file_name()
                    .ok_or_else(|| fail(ErrorKind::Io, "Output path has no existing ancestor"))?;
                missing.push(component.to_owned());
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| fail(ErrorKind::Io, "Output path has no existing ancestor"))?;
            }
            Err(error) => {
                return Err(caused_by(
                    ErrorKind::Io,
                    "Cannot canonicalize output path ancestor",
                    error,
                )
                .into());
            }
        }
    };
    for component in missing.into_iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

/// Publishes a complete JSON record while the caller retains its transaction.
fn write(transaction: &FileTransaction<'_>, value: &Value) -> Result<(), AppError> {
    transaction.write_bytes(&serde_json::to_vec_pretty(value)?)
}

/// Rejects missing or unsupported schema versions.
fn version(value: &Value) -> Result<(), AppError> {
    if value.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        return Err(invalid("Unsupported schema version"));
    }
    Ok(())
}

/// Rejects unknown properties on records with a closed schema.
fn object_fields(value: &Value, allowed: &[&str]) -> Result<(), AppError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("Expected an object"))?;
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid("Unknown record field"));
    }
    Ok(())
}

/// Requires a nonempty string without modifying its contents.
fn required_text<'a>(value: &'a Value, key: &str) -> Result<&'a str, AppError> {
    let value = value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("Missing or invalid {key}")))?;
    text(value, key)?;
    Ok(value)
}

/// Checks that a string carries content while preserving verbatim whitespace.
fn text(value: &str, name: &str) -> Result<(), AppError> {
    if value.trim().is_empty() {
        return Err(invalid(format!("Empty {name}")));
    }
    Ok(())
}

/// Uses the runtime clock's timestamp type to reject invalid journal timestamps.
fn validate_timestamp<T: FromStr>(_: T, value: &str) -> Result<(), AppError>
where
    T::Err: Error + Send + Sync + 'static,
{
    let _: T = value.parse().map_err(|error| {
        caused_by(
            ErrorKind::InvalidInput,
            "Invalid recordedUtc timestamp",
            error,
        )
    })?;
    Ok(())
}

/// Requires an array instead of treating absent data as empty.
fn array<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, AppError> {
    value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(format!("Missing or invalid {key} array")))
}

/// Classifies rejected records as invalid input at the operation boundary.
fn invalid(message: impl Into<String>) -> AppError {
    fail(ErrorKind::InvalidInput, message.into())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use jiff::Timestamp;
    use ohno::AppError;
    use serde_json::json;
    use ss_ai_runtime::{Clock, classification, fail};

    use super::validate_decisions;
    use crate::workflow_plan::DecisionValue;

    /// Supplies a deterministic clock for journal validation.
    struct FixedClock;

    impl Clock for FixedClock {
        fn now(&self) -> Timestamp {
            Timestamp::UNIX_EPOCH
        }

        fn wait(&self, _: Duration) -> Result<(), AppError> {
            Err(fail(
                ss_ai_runtime::ErrorKind::Contention,
                "Unexpected wait",
            ))
        }
    }

    #[test]
    fn replay_uses_last_validated_verdict_and_preserves_history() {
        let document = json!({"schemaVersion":1,"decisions":[
            {"findingId":"F-1","decision":"approved","recordedUtc":"2026-01-01T00:00:00Z"},
            {"findingId":"F-2","decision":"needs-audit","recordedUtc":"2026-01-01T00:00:00Z"},
            {"findingId":"F-1","decision":"rejected","recordedUtc":"2025-01-01T00:00:00Z"}
        ]});
        let journal = validate_decisions(document.clone(), &FixedClock).unwrap();
        assert_eq!(journal.last_decision("F-1"), Some(DecisionValue::Rejected));
        assert_eq!(
            journal.last_decision("F-2"),
            Some(DecisionValue::NeedsAudit)
        );
        assert_eq!(journal.last_decision("missing"), None);
        assert_eq!(journal.document, document);
    }

    #[test]
    fn overwritten_unknown_verdict_keeps_its_category_and_diagnostic() {
        let document = json!({"schemaVersion":1,"decisions":[
            {"findingId":"F-1","decision":"maybe","recordedUtc":"2026-01-01T00:00:00Z"},
            {"findingId":"F-1","decision":"approved","recordedUtc":"2026-01-01T00:00:00Z"}
        ]});
        let error = validate_decisions(document, &FixedClock).err().unwrap();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }
}
