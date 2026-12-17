//! Strict typed inputs exchanged between local workflow phases.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::{bytes_hash, read_capture};
use ss_ai_runtime::{Clock, FileTransaction, caused_by, fail, read_bytes};
use url::Url;

use crate::findings;
use crate::workflow_plan::{MergeOutcome, PlanItem, PlanKind};

/// Selects a versioned workflow-input contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(
    clippy::exhaustive_enums,
    reason = "The variants are the supported P2 input contracts"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The public type identifies the file-backed input contract"
)]
pub enum WorkflowInputKind {
    /// One adjudication for a selected merge-candidate cluster.
    MergeClusterOutcome,
    /// One snapshot-bound batch of comment-authorship IDs.
    CommentAuthorshipBatch,
    /// One capture-bound selection of findings for freshness review.
    RevalidationSelection,
    /// One authorized handoff from the primary proactor session.
    ProactorHandoff,
    /// One digest-bound user decision request.
    ProactorUserPrompt,
    /// One answer to an exact pending user prompt.
    ProactorUserResponse,
    /// One ordered multi-repository invocation plan.
    RepositorySchedulePlan,
}

/// Binds one merge adjudication to an immutable candidate snapshot.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public document has a fixed P2 schema"
)]
pub struct MergeClusterOutcomeFile {
    /// Version of the merge-cluster outcome contract.
    pub schema_version: u32,
    /// Absolute path to the authoritative candidate plan.
    pub merge_candidates_path: String,
    /// SHA-256 digest of the exact candidate-plan bytes.
    pub merge_candidates_sha256: String,
    /// Zero-based clusters selected for this adjudication.
    pub cluster_indices: Vec<usize>,
    /// Disjoint outcomes selected for the candidate cluster.
    pub outcomes: Vec<MergeOutcome>,
}

/// Records the typed result of one validated merge-cluster outcome.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MergeClusterOutcomeReceipt {
    /// Constant successful-validation flag.
    valid: bool,
    /// Stable receipt discriminator.
    kind: &'static str,
    /// Candidate clusters authorized by the validated draft.
    pub(crate) cluster_indices: Vec<usize>,
    /// Number of validated outcomes in the draft.
    outcome_count: usize,
    /// Findings in the outcome order retained by the public receipt.
    finding_ids: Vec<String>,
    /// Distinct findings consumed by ingestion without re-parsing JSON.
    #[serde(skip)]
    pub(crate) finding_id_set: BTreeSet<String>,
}

/// Carries a nonoverlapping snapshot-bound comment classification batch.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public document has a fixed P2 schema"
)]
pub struct CommentAuthorshipBatch {
    /// Version of the partitioned authorship-batch contract.
    pub schema_version: u32,
    /// Absolute path to the immutable review capture.
    pub context_path: String,
    /// Effective capture identity after authored semantic sidecars.
    pub snapshot_id: String,
    /// Identifier that partitions this batch from concurrent batches.
    pub batch_id: String,
    /// Comment coordinates assigned to this batch.
    pub comments: Vec<CommentAuthorshipTarget>,
}

/// Identifies one comment by its thread and comment coordinates.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public record has a fixed P2 schema"
)]
pub struct CommentAuthorshipTarget {
    /// Discussion thread containing the comment.
    pub thread_id: String,
    /// Provider identifier of the comment within the thread.
    pub comment_id: String,
}

/// Selects findings for one freshness revalidation pass.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public document has a fixed P2 schema"
)]
pub struct RevalidationSelection {
    /// Version of the freshness-selection contract.
    pub schema_version: u32,
    /// Absolute path to a finding or approved-finding artifact.
    pub findings_path: String,
    /// SHA-256 digest of the exact persisted finding bytes.
    pub findings_sha256: String,
    /// Absolute path to the capture that scopes freshness evidence.
    pub context_path: String,
    /// Identifier of this delegated selection.
    pub selection_id: String,
    /// Distinct findings assigned to the delegated pass.
    pub finding_ids: Vec<String>,
}

/// Transfers an active review reservation to a delegated review owner.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public document has a fixed P2 schema"
)]
pub struct ProactorReviewHandoff {
    /// Version of the proactor handoff contract.
    pub schema_version: u32,
    /// Identifier of this primary-session review cycle.
    pub cycle_id: String,
    /// Selection journal holding the active reservation.
    pub journal_path: String,
    /// Temporary checkout prepared for the selected pull request.
    pub checkout_path: String,
    /// Directory owned by the delegated review.
    pub review_state_path: String,
    /// Exact repository browser URL persisted by selection.
    pub repository_url: String,
    /// Exact pull request browser URL selected by the primary session.
    pub target_web_url: String,
    /// Azure OAuth tenant, when selection resolved one.
    #[serde(deserialize_with = "required_optional")]
    pub tenant: Option<String>,
    /// Identifier of the primary user-facing session.
    pub session_id: String,
    /// Caller-approved reservation announcement.
    pub claim_message_path: String,
    /// Repository traversal order selected by the primary session.
    pub selection_mode: String,
    /// Whether this invocation continues after the cycle completes.
    pub loop_mode: String,
    /// Primary-session instruction that authorizes a repeated cycle.
    #[serde(deserialize_with = "required_optional")]
    pub loop_instruction_path: Option<String>,
}

/// Presents one exact user decision that a delegated review must relay.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public document has a fixed P2 schema"
)]
pub struct ProactorUserPrompt {
    /// Version of the decision-prompt contract.
    pub schema_version: u32,
    /// Review cycle that owns this prompt.
    pub cycle_id: String,
    /// Fresh identifier that distinguishes this decision from prior prompts.
    pub decision_id: String,
    /// Absolute path to the handoff authorizing the prompt.
    pub handoff_path: String,
    /// SHA-256 digest of the exact handoff bytes.
    pub handoff_sha256: String,
    /// Review stage that requires the decision.
    pub stage: String,
    /// Absolute path to the complete Markdown presentation.
    pub presentation_path: String,
    /// SHA-256 digest of the exact presentation bytes.
    pub presentation_sha256: String,
    /// Exact question shown to the user.
    pub question: String,
    /// Exact choices shown in presentation order.
    pub choices: Vec<String>,
    /// Whether the user may answer outside the enumerated choices.
    pub allow_freeform: bool,
}

/// Binds a user answer to one exact decision presentation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public document has a fixed P2 schema"
)]
pub struct ProactorUserResponse {
    /// Version of the decision-response contract.
    pub schema_version: u32,
    /// Review cycle named by the original prompt.
    pub cycle_id: String,
    /// Decision identifier named by the original prompt.
    pub decision_id: String,
    /// Absolute path to the immutable pending prompt.
    pub prompt_path: String,
    /// SHA-256 digest of the exact prompt bytes.
    pub prompt_sha256: String,
    /// SHA-256 digest of the presentation shown to the user.
    pub presentation_sha256: String,
    /// Verbatim answer supplied by the user.
    pub answer: String,
}

/// Tracks the one active and previously consumed proactor decisions for a cycle.
///
/// The state file serializes prompt presentation and response acceptance under
/// one sibling-file lock, preventing a replay from crossing an active decision.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProactorDecisionState {
    /// Version of the durable proactor-decision state contract.
    schema_version: u32,
    /// Review cycle that owns every registered decision.
    cycle_id: String,
    /// Exact handoff digest inherited by every registered prompt.
    handoff_sha256: String,
    /// Decision currently awaiting its one response.
    pending: Option<PendingProactorDecision>,
    /// Decisions whose responses have already been accepted.
    consumed: Vec<ConsumedProactorDecision>,
}

/// Binds immutable prompt and presentation files to one pending decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PendingProactorDecision {
    /// Fresh identifier allocated to this presentation.
    decision_id: String,
    /// Canonical immutable prompt path.
    prompt_path: String,
    /// Digest of the exact prompt bytes.
    prompt_sha256: String,
    /// Canonical immutable presentation path.
    presentation_path: String,
    /// Digest of the exact presentation bytes.
    presentation_sha256: String,
}

/// Records the immutable response identity that closed one decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConsumedProactorDecision {
    /// Identifier permanently consumed for this review cycle.
    decision_id: String,
    /// Digest of the prompt that established the decision.
    prompt_sha256: String,
    /// Digest of the accepted immutable response.
    response_sha256: String,
}

/// Supplies paths and hashes derived from a structurally valid prompt.
///
/// This validated view keeps state registration separate from the pure checks
/// needed while validating a response.
struct ValidatedProactorPrompt {
    /// Canonical review-state directory owning decision state.
    review_state_path: PathBuf,
    /// Canonical prompt path used in durable state.
    prompt_path: String,
    /// Digest of the exact prompt bytes supplied for validation.
    prompt_sha256: String,
    /// Canonical presentation path used in durable state.
    presentation_path: String,
}

/// Defines one fixed-order multi-repository invocation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public document has a fixed P2 schema"
)]
pub struct RepositorySchedulePlan {
    /// Version of the ordered schedule contract.
    pub schema_version: u32,
    /// Whether provider workflows must run without remote writes.
    pub dry_run: bool,
    /// Optional absolute policy file passed to every eligible repository.
    #[serde(deserialize_with = "required_optional")]
    pub policy_path: Option<String>,
    /// Repositories in the exact priority order of the invocation.
    pub repositories: Vec<ScheduledRepository>,
}

/// Identifies one repository and its invocation-local Azure tenant.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public record has a fixed P2 schema"
)]
pub struct ScheduledRepository {
    /// Supported HTTPS browser URL for the repository.
    pub repository_url: String,
    /// Azure OAuth tenant for this repository, when explicitly resolved.
    #[serde(deserialize_with = "required_optional")]
    pub tenant: Option<String>,
}

/// Validates one P2 workflow input and returns a compact validation receipt.
///
/// # Errors
///
/// Returns an error for incompatible schemas, malformed references, stale
/// digest bindings, or contract-specific identity and authority mismatches.
#[expect(
    clippy::module_name_repetitions,
    reason = "The cohesive validator is the public workflow-input entrypoint"
)]
pub fn validate_workflow_input(
    kind: WorkflowInputKind,
    path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let path = canonical_file(path, "Workflow input")?;
    let bytes = read_bytes(&path, clock)?
        .ok_or_else(|| invalid("Workflow input disappeared during validation"))?;
    validate_workflow_input_bytes(kind, &bytes, &path, clock)
}

/// Dispatches already-read bytes to the selected semantic contract.
fn validate_workflow_input_bytes(
    kind: WorkflowInputKind,
    bytes: &[u8],
    path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    match kind {
        WorkflowInputKind::MergeClusterOutcome => Ok(serde_json::to_value(
            validate_merge_cluster_outcome(&parse(bytes, "merge cluster outcome")?, path, clock)?,
        )?),
        WorkflowInputKind::CommentAuthorshipBatch => {
            validate_comment_authorship_batch(&parse(bytes, "comment authorship batch")?, clock)
        }
        WorkflowInputKind::RevalidationSelection => {
            validate_revalidation_selection(&parse(bytes, "revalidation selection")?, clock)
        }
        WorkflowInputKind::ProactorHandoff => {
            validate_proactor_handoff(&parse(bytes, "proactor handoff")?, path, clock)
        }
        WorkflowInputKind::ProactorUserPrompt => {
            validate_proactor_prompt(&parse(bytes, "proactor user prompt")?, path, bytes, clock)
        }
        WorkflowInputKind::ProactorUserResponse => {
            validate_proactor_response(&parse(bytes, "proactor user response")?, path, bytes, clock)
        }
        WorkflowInputKind::RepositorySchedulePlan => {
            validate_repository_schedule_plan(&parse(bytes, "repository schedule plan")?)
        }
    }
}

/// Checks one delegated merge outcome against the immutable candidate and index files.
pub(crate) fn validate_merge_cluster_outcome(
    document: &MergeClusterOutcomeFile,
    draft_path: &Path,
    clock: &dyn Clock,
) -> Result<MergeClusterOutcomeReceipt, AppError> {
    validate_merge_cluster_outcome_internal(document, draft_path, true, clock)
}

/// Validates a coordinator-reconciled outcome against pending component authority.
pub(crate) fn validate_reconciled_merge_cluster_outcome(
    document: &MergeClusterOutcomeFile,
    draft_path: &Path,
    clock: &dyn Clock,
) -> Result<MergeClusterOutcomeReceipt, AppError> {
    validate_merge_cluster_outcome_internal(document, draft_path, false, clock)
}

fn validate_merge_cluster_outcome_internal(
    document: &MergeClusterOutcomeFile,
    draft_path: &Path,
    validate_assignment: bool,
    clock: &dyn Clock,
) -> Result<MergeClusterOutcomeReceipt, AppError> {
    require_version(document.schema_version, "merge cluster outcome")?;
    valid_hash(&document.merge_candidates_sha256, "mergeCandidatesSha256")?;
    let candidates_path = canonical_file(
        Path::new(&document.merge_candidates_path),
        "Merge candidates",
    )?;
    let candidates = read_bytes(&candidates_path, clock)?
        .ok_or_else(|| invalid("Merge candidates are missing"))?;
    if !document
        .merge_candidates_sha256
        .eq_ignore_ascii_case(&bytes_hash(&candidates))
    {
        return Err(invalid(
            "mergeCandidatesSha256 does not match the candidate-plan bytes",
        ));
    }
    let index_path = candidates_path
        .parent()
        .ok_or_else(|| invalid("Merge candidates require a parent directory"))?
        .join("finding-index.json");
    findings::validate_candidates(&candidates_path, &index_path, clock)?;
    let plan = crate::workflow_plan::read(PlanKind::MergeCandidates, &candidates_path, clock)?;
    let assignment_path = draft_path
        .parent()
        .ok_or_else(|| invalid("Merge cluster outcome requires a parent directory"))?
        .join("assignment.json");
    if validate_assignment {
        crate::worker_input::validate_adjudication_outcome_assignment(
            &assignment_path,
            &candidates_path,
            &document.cluster_indices,
            clock,
        )?;
    }
    if document.cluster_indices.is_empty()
        || document
            .cluster_indices
            .iter()
            .collect::<HashSet<_>>()
            .len()
            != document.cluster_indices.len()
    {
        return Err(invalid(
            "Merge cluster outcome requires unique clusterIndices",
        ));
    }
    let mut selected_clusters = Vec::new();
    let mut candidate_clusters = Vec::new();
    for item in plan.items() {
        let PlanItem::Cluster(cluster) = item else {
            return Err(invalid("Invalid merge candidate plan"));
        };
        candidate_clusters.push(cluster);
    }
    for cluster_index in &document.cluster_indices {
        let cluster = plan
            .items()
            .get(*cluster_index)
            .and_then(|item| match item {
                PlanItem::Cluster(cluster) => Some(cluster),
                _ => None,
            })
            .ok_or_else(|| {
                invalid(format!(
                    "clusterIndex {cluster_index} is outside the candidate plan",
                ))
            })?;
        selected_clusters.push((*cluster_index, cluster));
    }
    if document.outcomes.is_empty() {
        return Err(invalid(
            "Merge cluster outcome requires at least one outcome",
        ));
    }
    let selected_indices = document.cluster_indices.iter().collect::<HashSet<_>>();
    let mut claimed_clusters = HashSet::new();
    let mut claimed = HashSet::new();
    let mut finding_ids = Vec::new();
    let mut kept_separate_clusters = HashSet::new();
    let mut merged_clusters = HashSet::new();
    let mut kept_separate_findings = Vec::new();
    let mut merged_findings = Vec::new();
    for outcome in &document.outcomes {
        let outcome_value = serde_json::to_value(outcome).map_err(|error| {
            caused_invalid("Cannot serialize merge cluster outcome", Box::new(error))
        })?;
        let outcome = crate::workflow_plan::parse_item(PlanKind::MergePlan, outcome_value)?;
        let PlanItem::MergeOutcome(outcome) = outcome else {
            return Err(invalid("Invalid merge cluster outcome"));
        };
        let outcome_clusters = match &outcome {
            MergeOutcome::KeepSeparate(outcome) => outcome.cluster_indices.clone(),
            MergeOutcome::Merge(outcome) => outcome.cluster_indices.clone(),
        };
        if outcome_clusters
            .iter()
            .any(|cluster_index| !selected_indices.contains(cluster_index))
        {
            return Err(invalid(
                "Outcome clusterIndices must be a subset of the selected clusters",
            ));
        }
        let outcome_findings = selected_clusters
            .iter()
            .filter(|(cluster_index, _)| outcome_clusters.contains(cluster_index))
            .flat_map(|(_, cluster)| cluster.finding_ids.iter())
            .collect::<HashSet<_>>();
        match outcome {
            MergeOutcome::KeepSeparate(outcome) => {
                let cluster_index = outcome
                    .cluster_indices
                    .first()
                    .copied()
                    .ok_or_else(|| invalid("Keep-separate outcome requires one cluster"))?;
                if outcome.cluster_indices.len() != 1
                    || outcome.finding_ids.iter().collect::<HashSet<_>>() != outcome_findings
                    || outcome
                        .cluster_indices
                        .first()
                        .is_none_or(|index| !kept_separate_clusters.insert(*index))
                    || outcome
                        .cluster_indices
                        .iter()
                        .any(|index| merged_clusters.contains(index))
                {
                    return Err(invalid(
                        "Keep-separate outcome must claim the selected cluster and its exact finding IDs",
                    ));
                }
                kept_separate_findings.push((
                    cluster_index,
                    outcome.finding_ids.iter().cloned().collect::<HashSet<_>>(),
                ));
                finding_ids.extend(outcome.finding_ids);
            }
            MergeOutcome::Merge(outcome) => {
                if outcome
                    .cluster_indices
                    .iter()
                    .any(|index| kept_separate_clusters.contains(index))
                    || outcome.source_finding_ids.len() < 2
                    || outcome
                        .source_finding_ids
                        .iter()
                        .any(|id| !outcome_findings.contains(id))
                {
                    return Err(invalid(
                        "Merge outcome must claim a subset of its contributing clusters",
                    ));
                }
                findings::validate_merge_candidate_sources(&outcome, &candidate_clusters)?;
                for id in &outcome.source_finding_ids {
                    if !claimed.insert(id.clone()) {
                        return Err(invalid(
                            "Merge outcomes must not claim the same finding more than once",
                        ));
                    }
                }
                merged_findings.push(
                    outcome
                        .source_finding_ids
                        .iter()
                        .cloned()
                        .collect::<HashSet<_>>(),
                );
                merged_clusters.extend(outcome.cluster_indices);
                finding_ids.extend(outcome.source_finding_ids);
            }
        }
        claimed_clusters.extend(outcome_clusters);
    }
    if claimed_clusters.len() != document.cluster_indices.len() {
        return Err(invalid(
            "Merge cluster outcome must claim every selected cluster",
        ));
    }
    for (cluster_index, separate_findings) in kept_separate_findings {
        for merge_findings in &merged_findings {
            let overlaps = separate_findings
                .intersection(merge_findings)
                .cloned()
                .collect::<Vec<_>>();
            if overlaps.len() >= 2 {
                return Err(invalid(format!(
                    "Keep-separate candidate cluster [{cluster_index}] conflicts with merge overlapping finding IDs: {}",
                    overlaps.join(", ")
                )));
            }
        }
    }
    let finding_id_set = finding_ids.iter().cloned().collect();
    Ok(MergeClusterOutcomeReceipt {
        valid: true,
        kind: "merge-cluster-outcome",
        cluster_indices: document.cluster_indices.clone(),
        outcome_count: document.outcomes.len(),
        finding_ids,
        finding_id_set,
    })
}

/// Checks one comment partition against the capture's effective semantic snapshot.
fn validate_comment_authorship_batch(
    document: &CommentAuthorshipBatch,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    require_version(document.schema_version, "comment authorship batch")?;
    if document.snapshot_id.trim().is_empty() || document.batch_id.trim().is_empty() {
        return Err(invalid(
            "Comment authorship snapshotId and batchId must be nonempty",
        ));
    }
    if document.comments.is_empty() {
        return Err(invalid("Comment authorship batch must not be empty"));
    }
    let context_path = canonical_file(Path::new(&document.context_path), "Review context")?;
    let context = read_capture(&context_path, clock)?;
    if ss_ai_review_context::snapshot_id(&context)? != document.snapshot_id {
        return Err(invalid("Comment authorship snapshotId is stale"));
    }
    let mut seen = HashSet::new();
    for target in &document.comments {
        if target.thread_id.trim().is_empty() || target.comment_id.trim().is_empty() {
            return Err(invalid("Comment authorship coordinates must be nonempty"));
        }
        if !seen.insert((target.thread_id.as_str(), target.comment_id.as_str())) {
            return Err(invalid(
                "Comment authorship batch contains duplicate coordinates",
            ));
        }
        let comment = find_comment(&context, &target.thread_id, &target.comment_id)?;
        if comment.get("authorship").and_then(Value::as_str) != Some("indeterminate") {
            return Err(invalid(format!(
                "Comment '{}' in thread '{}' is not indeterminate",
                target.comment_id, target.thread_id
            )));
        }
    }
    Ok(json!({
        "valid": true,
        "kind": "comment-authorship-batch",
        "snapshotId": document.snapshot_id,
        "batchId": document.batch_id,
        "commentCount": document.comments.len()
    }))
}

/// Checks one delegated freshness set against persisted findings and capture evidence.
fn validate_revalidation_selection(
    document: &RevalidationSelection,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    require_version(document.schema_version, "revalidation selection")?;
    valid_hash(&document.findings_sha256, "findingsSha256")?;
    if document.selection_id.trim().is_empty() || document.finding_ids.is_empty() {
        return Err(invalid(
            "Freshness revalidation requires a selectionId and finding IDs",
        ));
    }
    let findings_path = canonical_file(Path::new(&document.findings_path), "Findings artifact")?;
    let findings_bytes = read_bytes(&findings_path, clock)?
        .ok_or_else(|| invalid("Findings artifact is missing"))?;
    if !document
        .findings_sha256
        .eq_ignore_ascii_case(&bytes_hash(&findings_bytes))
    {
        return Err(invalid(
            "findingsSha256 does not match the persisted finding bytes",
        ));
    }
    let context_path = canonical_file(Path::new(&document.context_path), "Review context")?;
    let capture = read_capture(&context_path, clock)?;
    let findings: Value = crate::workflow_plan::parse_json(&findings_bytes)?;
    if findings.get("kind").is_some() {
        findings::validate_artifact(&findings)?;
    } else {
        crate::approved::check_approved_for_revalidation(&findings, &capture)?;
    }
    let available_ids = findings
        .get("findings")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("Finding artifact has no findings array"))?
        .iter()
        .map(|finding| {
            finding
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| invalid("Finding artifact contains an invalid finding ID"))
        })
        .collect::<Result<HashSet<_>, _>>()?;
    let mut selected = HashSet::new();
    for finding_id in &document.finding_ids {
        if finding_id.trim().is_empty() || !selected.insert(finding_id.as_str()) {
            return Err(invalid("Freshness findingIds must be nonempty and unique"));
        }
        if !available_ids.contains(finding_id.as_str()) {
            return Err(invalid(format!(
                "Freshness selection references unknown finding '{finding_id}'"
            )));
        }
    }
    Ok(json!({
        "valid": true,
        "kind": "revalidation-selection",
        "selectionId": document.selection_id,
        "findingCount": document.finding_ids.len()
    }))
}

/// Checks that a proactor handoff retains primary-session reservation authority.
fn validate_proactor_handoff(
    document: &ProactorReviewHandoff,
    handoff_path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    require_version(document.schema_version, "proactor handoff")?;
    if document.cycle_id.trim().is_empty() || document.session_id.trim().is_empty() {
        return Err(invalid("Proactor cycleId and sessionId must be nonempty"));
    }
    let journal_path = canonical_file(Path::new(&document.journal_path), "Proactor journal")?;
    canonical_directory(Path::new(&document.checkout_path), "Proactor checkout")?;
    canonical_directory(
        Path::new(&document.review_state_path),
        "Proactor review state",
    )?;
    canonical_file(
        Path::new(&document.claim_message_path),
        "Proactor claim message",
    )?;
    if let Some(path) = document.loop_instruction_path.as_deref() {
        canonical_file(Path::new(path), "Proactor loop instruction")?;
    }
    valid_https_url(&document.repository_url, "repositoryUrl")?;
    valid_https_url(&document.target_web_url, "targetWebUrl")?;
    validate_repository_url(&document.repository_url)?;
    validate_target_url(&document.target_web_url)?;
    if !matches!(document.selection_mode.as_str(), "fifo" | "lifo") {
        return Err(invalid(
            "Proactor handoff selectionMode must be 'fifo' or 'lifo'",
        ));
    }
    match document.loop_mode.as_str() {
        "repeat" | "oneShot" => {}
        _ => {
            return Err(invalid(
                "Proactor handoff loopMode must be 'repeat' or 'oneShot'",
            ));
        }
    }
    if let Some(tenant) = &document.tenant
        && tenant.trim().is_empty()
    {
        return Err(invalid("Proactor tenant must not be empty"));
    }
    validate_active_journal(&journal_path, document, handoff_path, clock)?;
    Ok(json!({
        "valid": true,
        "kind": "proactor-handoff",
        "cycleId": document.cycle_id,
        "sessionId": document.session_id
    }))
}

/// Validates and durably registers one decision-scoped proactor prompt.
fn validate_proactor_prompt(
    document: &ProactorUserPrompt,
    path: &Path,
    bytes: &[u8],
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let validated = validate_proactor_prompt_structure(document, path, bytes, clock)?;
    let state_path = validated
        .review_state_path
        .join("proactor-decisions/state.json");
    let transaction = FileTransaction::open(&state_path, clock)?;
    let mut state = match transaction.read_bytes()? {
        Some(bytes) => parse_proactor_decision_state(
            &bytes,
            &validated.review_state_path,
            &document.cycle_id,
            &document.handoff_sha256,
        )?,
        None => ProactorDecisionState {
            schema_version: 1,
            cycle_id: document.cycle_id.clone(),
            handoff_sha256: document.handoff_sha256.clone(),
            pending: None,
            consumed: Vec::new(),
        },
    };
    if state
        .consumed
        .iter()
        .any(|consumed| consumed.decision_id == document.decision_id)
    {
        return Err(invalid("Proactor decisionId has already been consumed"));
    }
    let pending = PendingProactorDecision {
        decision_id: document.decision_id.clone(),
        prompt_path: validated.prompt_path.clone(),
        prompt_sha256: validated.prompt_sha256.clone(),
        presentation_path: validated.presentation_path,
        presentation_sha256: document.presentation_sha256.clone(),
    };
    match &state.pending {
        Some(existing) if existing == &pending => {}
        Some(_) => {
            return Err(invalid("A different proactor decision is already pending"));
        }
        None => {
            state.pending = Some(pending);
            transaction.write_bytes(&serde_json::to_vec_pretty(&state)?)?;
        }
    }
    Ok(json!({
        "valid": true,
        "kind": "proactor-user-prompt",
        "cycleId": document.cycle_id,
        "decisionId": document.decision_id,
        "choiceCount": document.choices.len()
    }))
}

/// Checks prompt content and immutable references without registering state.
fn validate_proactor_prompt_structure(
    document: &ProactorUserPrompt,
    path: &Path,
    bytes: &[u8],
    clock: &dyn Clock,
) -> Result<ValidatedProactorPrompt, AppError> {
    require_version(document.schema_version, "proactor user prompt")?;
    for (value, field) in [
        (&document.cycle_id, "cycleId"),
        (&document.decision_id, "decisionId"),
        (&document.stage, "stage"),
        (&document.question, "question"),
    ] {
        if value.trim().is_empty() {
            return Err(invalid(format!("Proactor prompt {field} must be nonempty")));
        }
    }
    valid_proactor_decision_id(&document.decision_id)?;
    valid_hash(&document.handoff_sha256, "handoffSha256")?;
    valid_hash(&document.presentation_sha256, "presentationSha256")?;
    let handoff_path = canonical_file(Path::new(&document.handoff_path), "Proactor handoff")?;
    let handoff_bytes =
        read_bytes(&handoff_path, clock)?.ok_or_else(|| invalid("Proactor handoff is missing"))?;
    if !document
        .handoff_sha256
        .eq_ignore_ascii_case(&bytes_hash(&handoff_bytes))
    {
        return Err(invalid(
            "handoffSha256 does not match the persisted handoff bytes",
        ));
    }
    let handoff: ProactorReviewHandoff = parse(&handoff_bytes, "proactor handoff")?;
    validate_proactor_handoff(&handoff, &handoff_path, clock)?;
    if handoff.cycle_id != document.cycle_id {
        return Err(invalid("Proactor prompt is bound to a different cycle"));
    }
    let review_state_path = canonical_directory(
        Path::new(&handoff.review_state_path),
        "Proactor review state",
    )?;
    let prompt_path =
        expected_proactor_file(&review_state_path, &document.decision_id, "prompt.json")?;
    if path != prompt_path {
        return Err(invalid(
            "Proactor prompt path does not match its decisionId",
        ));
    }
    let presentation_path = canonical_file(
        Path::new(&document.presentation_path),
        "Proactor presentation",
    )?;
    let expected_presentation_path =
        expected_proactor_file(&review_state_path, &document.decision_id, "presentation.md")?;
    if presentation_path != expected_presentation_path {
        return Err(invalid(
            "Proactor presentation path does not match its decisionId",
        ));
    }
    let presentation = read_bytes(&presentation_path, clock)?
        .ok_or_else(|| invalid("Proactor presentation is missing"))?;
    if presentation.is_empty() {
        return Err(invalid("Proactor presentation must not be empty"));
    }
    let presentation_text = std::str::from_utf8(&presentation).map_err(|error| {
        caused_invalid(
            "Proactor presentation must be UTF-8 Markdown",
            Box::new(error),
        )
    })?;
    if presentation_text.trim().is_empty() {
        return Err(invalid("Proactor presentation must not be blank"));
    }
    if !document
        .presentation_sha256
        .eq_ignore_ascii_case(&bytes_hash(&presentation))
    {
        return Err(invalid(
            "presentationSha256 does not match the presentation bytes",
        ));
    }
    let mut choices = HashSet::new();
    if document
        .choices
        .iter()
        .any(|choice| choice.trim().is_empty())
        || document
            .choices
            .iter()
            .any(|choice| !choices.insert(choice.as_str()))
    {
        return Err(invalid(
            "Proactor prompt choices must be nonempty and unique",
        ));
    }
    if !document.allow_freeform && document.choices.is_empty() {
        return Err(invalid(
            "Proactor prompt requires choices when free-form answers are disabled",
        ));
    }
    Ok(ValidatedProactorPrompt {
        review_state_path,
        prompt_path: path_to_text(&prompt_path)?,
        prompt_sha256: bytes_hash(bytes),
        presentation_path: path_to_text(&presentation_path)?,
    })
}

/// Validates a response and atomically consumes its pending decision.
fn validate_proactor_response(
    document: &ProactorUserResponse,
    path: &Path,
    bytes: &[u8],
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    require_version(document.schema_version, "proactor user response")?;
    valid_proactor_decision_id(&document.decision_id)?;
    valid_hash(&document.prompt_sha256, "promptSha256")?;
    valid_hash(&document.presentation_sha256, "presentationSha256")?;
    if document.answer.trim().is_empty() {
        return Err(invalid("Proactor response answer must be nonempty"));
    }
    if document.answer.trim() == "[Skipped by user]" {
        return Err(invalid(
            "Proactor response cannot use the skipped-question sentinel",
        ));
    }
    let prompt_path = canonical_file(Path::new(&document.prompt_path), "Proactor prompt")?;
    let prompt_bytes =
        read_bytes(&prompt_path, clock)?.ok_or_else(|| invalid("Proactor prompt is missing"))?;
    if !document
        .prompt_sha256
        .eq_ignore_ascii_case(&bytes_hash(&prompt_bytes))
    {
        return Err(invalid(
            "promptSha256 does not match the pending prompt bytes",
        ));
    }
    let prompt: ProactorUserPrompt = parse(&prompt_bytes, "proactor user prompt")?;
    let validated =
        validate_proactor_prompt_structure(&prompt, &prompt_path, &prompt_bytes, clock)?;
    if document.cycle_id != prompt.cycle_id
        || document.decision_id != prompt.decision_id
        || !document
            .presentation_sha256
            .eq_ignore_ascii_case(&prompt.presentation_sha256)
    {
        return Err(invalid(
            "Proactor response does not match the pending decision presentation",
        ));
    }
    if !prompt.allow_freeform
        && !prompt
            .choices
            .iter()
            .any(|choice| choice == &document.answer)
    {
        return Err(invalid(
            "Proactor response must match an ordered prompt choice verbatim",
        ));
    }
    let response_path = expected_proactor_file(
        &validated.review_state_path,
        &document.decision_id,
        "response.json",
    )?;
    if path != response_path {
        return Err(invalid(
            "Proactor response path does not match its decisionId",
        ));
    }
    let response_sha256 = bytes_hash(bytes);
    let state_path = validated
        .review_state_path
        .join("proactor-decisions/state.json");
    let transaction = FileTransaction::open(&state_path, clock)?;
    let state_bytes = transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Proactor decision state is missing"))?;
    let mut state = parse_proactor_decision_state(
        &state_bytes,
        &validated.review_state_path,
        &document.cycle_id,
        &prompt.handoff_sha256,
    )?;
    if let Some(pending) = state.pending.as_ref() {
        if pending.decision_id != document.decision_id
            || pending.prompt_path != validated.prompt_path
            || !pending
                .prompt_sha256
                .eq_ignore_ascii_case(&validated.prompt_sha256)
            || !pending
                .presentation_sha256
                .eq_ignore_ascii_case(&prompt.presentation_sha256)
        {
            return Err(invalid(
                "Proactor response does not match the pending decision",
            ));
        }
        let consumed = ConsumedProactorDecision {
            decision_id: document.decision_id.clone(),
            prompt_sha256: validated.prompt_sha256,
            response_sha256,
        };
        state.pending = None;
        state.consumed.push(consumed);
        transaction.write_bytes(&serde_json::to_vec_pretty(&state)?)?;
    } else {
        let Some(consumed) = state.consumed.last() else {
            return Err(invalid(
                "Proactor decision has no pending or consumed state",
            ));
        };
        if consumed.decision_id != document.decision_id
            || !consumed
                .prompt_sha256
                .eq_ignore_ascii_case(&validated.prompt_sha256)
            || !consumed
                .response_sha256
                .eq_ignore_ascii_case(&response_sha256)
        {
            return Err(invalid(
                "Proactor response is not the last consumed decision",
            ));
        }
    }
    Ok(json!({
        "valid": true,
        "kind": "proactor-user-response",
        "cycleId": document.cycle_id,
        "decisionId": document.decision_id
    }))
}

/// Rejects decision identifiers that could escape their fixed layout.
fn valid_proactor_decision_id(value: &str) -> Result<(), AppError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(invalid(
            "decisionId must contain 1 through 128 ASCII letters, digits, underscores, or hyphens",
        ));
    }
    Ok(())
}

/// Resolves one existing file in the immutable decision layout.
fn expected_proactor_file(
    review_state_path: &Path,
    decision_id: &str,
    file_name: &str,
) -> Result<PathBuf, AppError> {
    canonical_file(
        &review_state_path
            .join("proactor-decisions")
            .join(format!("{decision_id}.{file_name}")),
        "Proactor decision file",
    )
}

/// Parses and verifies the durable state bound to one review cycle.
fn parse_proactor_decision_state(
    bytes: &[u8],
    review_state_path: &Path,
    cycle_id: &str,
    handoff_sha256: &str,
) -> Result<ProactorDecisionState, AppError> {
    let state: ProactorDecisionState = serde_json::from_slice(bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Proactor decision state is malformed",
            error,
        )
    })?;
    if state.schema_version != 1
        || state.cycle_id != cycle_id
        || !state.handoff_sha256.eq_ignore_ascii_case(handoff_sha256)
    {
        return Err(invalid_state(
            "Proactor decision state does not match the active handoff and cycle",
        ));
    }
    valid_hash(&state.handoff_sha256, "handoffSha256")?;
    let mut consumed_ids = HashSet::new();
    for consumed in &state.consumed {
        valid_proactor_decision_id(&consumed.decision_id)?;
        valid_hash(&consumed.prompt_sha256, "promptSha256")?;
        valid_hash(&consumed.response_sha256, "responseSha256")?;
        if !consumed_ids.insert(consumed.decision_id.as_str()) {
            return Err(invalid_state(
                "Proactor decision state contains a duplicate consumed decisionId",
            ));
        }
    }
    if let Some(pending) = &state.pending {
        valid_proactor_decision_id(&pending.decision_id)?;
        valid_hash(&pending.prompt_sha256, "promptSha256")?;
        valid_hash(&pending.presentation_sha256, "presentationSha256")?;
        let expected_prompt = review_state_path
            .join("proactor-decisions")
            .join(format!("{}.prompt.json", pending.decision_id));
        let expected_presentation = review_state_path
            .join("proactor-decisions")
            .join(format!("{}.presentation.md", pending.decision_id));
        if pending.prompt_path != path_to_text(&expected_prompt)?
            || pending.presentation_path != path_to_text(&expected_presentation)?
            || consumed_ids.contains(pending.decision_id.as_str())
        {
            return Err(invalid_state(
                "Proactor pending decision state is inconsistent with its immutable layout",
            ));
        }
    }
    Ok(state)
}

/// Converts an absolute validated path to its persisted textual identity.
fn path_to_text(path: &Path) -> Result<String, AppError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("Path is not valid Unicode"))
}

/// Checks priority ordering inputs without sorting or silently deduplicating them.
fn validate_repository_schedule_plan(document: &RepositorySchedulePlan) -> Result<Value, AppError> {
    require_version(document.schema_version, "repository schedule plan")?;
    if document.repositories.is_empty() {
        return Err(invalid(
            "Repository schedule plan must contain at least one repository",
        ));
    }
    if let Some(policy_path) = &document.policy_path {
        canonical_file(Path::new(policy_path), "Repository schedule policy")?;
    }
    let mut repositories = HashSet::new();
    for scheduled in &document.repositories {
        let normalized = normalize_repository_url(&scheduled.repository_url)?;
        if let Some(tenant) = &scheduled.tenant
            && tenant.trim().is_empty()
        {
            return Err(invalid("Scheduled repository tenant must not be empty"));
        }
        let tenant = scheduled
            .tenant
            .as_deref()
            .map(str::trim)
            .map(str::to_lowercase);
        if !repositories.insert((normalized, tenant)) {
            return Err(invalid(
                "Repository schedule contains a duplicate repository and tenant",
            ));
        }
    }
    Ok(json!({
        "valid": true,
        "kind": "repository-schedule-plan",
        "repositoryCount": document.repositories.len(),
        "dryRun": document.dry_run
    }))
}

/// Ensures the handoff's journal still identifies the active primary-session reservation.
fn validate_active_journal(
    journal_path: &Path,
    handoff: &ProactorReviewHandoff,
    handoff_path: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let bytes =
        read_bytes(journal_path, clock)?.ok_or_else(|| invalid("Proactor journal is missing"))?;
    let journal = crate::workflow_plan::parse_json(&bytes)?;
    let state_path = journal
        .get("statePath")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Proactor journal is missing statePath"))?;
    let canonical_state = canonical_file(Path::new(state_path), "Proactor journal state")?;
    if canonical_state != journal_path {
        return Err(invalid(
            "Proactor journal statePath does not name the handoff journal",
        ));
    }
    // Selection journal version 4 is the reservation contract owned by ss-ai-review.
    if journal.get("schemaVersion").and_then(Value::as_u64) != Some(4)
        || journal.get("status").and_then(Value::as_str) != Some("confirmed")
        || journal.get("sessionId").and_then(Value::as_str) != Some(handoff.session_id.as_str())
        || journal.get("repositoryUrl").and_then(Value::as_str)
            != Some(handoff.repository_url.as_str())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Proactor journal is not the active reservation for this session and repository",
        ));
    }
    if journal.pointer("/target/webUrl").and_then(Value::as_str)
        != Some(handoff.target_web_url.as_str())
    {
        return Err(invalid(
            "Proactor handoff target does not match the active reservation",
        ));
    }
    if journal.get("tenant").and_then(Value::as_str) != handoff.tenant.as_deref()
        && !(journal.get("tenant").is_some_and(Value::is_null) && handoff.tenant.is_none())
    {
        return Err(invalid(
            "Proactor handoff tenant does not match the active reservation",
        ));
    }
    if handoff_path == journal_path {
        return Err(invalid(
            "Proactor handoff and reservation journal must be different files",
        ));
    }
    Ok(())
}

/// Resolves one validated capture comment without accepting ambiguous coordinates.
fn find_comment<'a>(
    context: &'a Value,
    thread_id: &str,
    comment_id: &str,
) -> Result<&'a Value, AppError> {
    let threads = match context.get("threads") {
        Some(Value::Array(threads)) => threads.as_slice(),
        Some(thread @ Value::Object(_)) => std::slice::from_ref(thread),
        _ => return Err(invalid("Capture threads are missing")),
    };
    let thread = threads
        .iter()
        .find(|thread| thread.get("id").and_then(Value::as_str) == Some(thread_id))
        .ok_or_else(|| invalid(format!("Capture thread '{thread_id}' is missing")))?;
    let comments = match thread.get("comments") {
        Some(Value::Array(comments)) => comments.as_slice(),
        Some(comment @ Value::Object(_)) => std::slice::from_ref(comment),
        _ => {
            return Err(invalid(format!(
                "Capture thread '{thread_id}' has no comments"
            )));
        }
    };
    comments
        .iter()
        .find(|comment| comment.get("id").and_then(Value::as_str) == Some(comment_id))
        .ok_or_else(|| invalid(format!("Capture comment '{comment_id}' is missing")))
}

/// Produces the stable identity used to reject duplicate repository entries.
fn normalize_repository_url(value: &str) -> Result<String, AppError> {
    let url = validate_repository_url(value)?;
    let path = url.path().trim_end_matches('/').to_lowercase();
    Ok(format!(
        "{}://{}{}",
        url.scheme().to_lowercase(),
        url.host_str().unwrap_or_default().to_lowercase(),
        path
    ))
}

/// Restricts schedules to supported provider repository browser URLs.
fn validate_repository_url(value: &str) -> Result<Url, AppError> {
    let url = valid_https_url(value, "repositoryUrl")?;
    let segments = url
        .path_segments()
        .ok_or_else(|| invalid("Repository URL must carry a path"))?
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let host = url
        .host_str()
        .ok_or_else(|| invalid("Repository URL requires a host"))?;
    let github = host.eq_ignore_ascii_case("github.com") && segments.len() == 2;
    let azure = if host.eq_ignore_ascii_case("dev.azure.com") {
        segments.len() == 4
            && segments
                .get(2)
                .is_some_and(|segment| segment.eq_ignore_ascii_case("_git"))
    } else if host
        .to_ascii_lowercase()
        .strip_suffix(".visualstudio.com")
        .is_some()
    {
        segments.len() == 3
            && segments
                .get(1)
                .is_some_and(|segment| segment.eq_ignore_ascii_case("_git"))
    } else {
        false
    };
    if !github && !azure {
        return Err(invalid(
            "Repository URL must identify a supported GitHub or Azure DevOps repository",
        ));
    }
    Ok(url)
}

/// Restricts proactor targets to supported provider pull request URLs.
fn validate_target_url(value: &str) -> Result<(), AppError> {
    let url = valid_https_url(value, "targetWebUrl")?;
    let segments = url
        .path_segments()
        .ok_or_else(|| invalid("Target URL must carry a path"))?
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let host = url.host_str().unwrap_or_default();
    let github = host.eq_ignore_ascii_case("github.com")
        && segments.len() == 4
        && segments
            .get(2)
            .is_some_and(|segment| segment.eq_ignore_ascii_case("pull"))
        && segments
            .get(3)
            .is_some_and(|segment| segment.parse::<u64>().is_ok());
    let azure = (host.eq_ignore_ascii_case("dev.azure.com")
        || host
            .to_ascii_lowercase()
            .strip_suffix(".visualstudio.com")
            .is_some())
        && segments.windows(2).any(|parts| {
            parts
                .first()
                .is_some_and(|part| part.eq_ignore_ascii_case("pullrequest"))
                && parts.get(1).is_some_and(|part| part.parse::<u64>().is_ok())
        });
    if !github && !azure {
        return Err(invalid("Target URL must identify a supported pull request"));
    }
    Ok(())
}

/// Parses a credential-free HTTPS browser URL shared by P2 contracts.
fn valid_https_url(value: &str, field: &str) -> Result<Url, AppError> {
    let url = Url::parse(value)
        .map_err(|error| caused_invalid(format!("Invalid {field} URL"), Box::new(error)))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(format!(
            "{field} must be an HTTPS browser URL without credentials, query, or fragment"
        )));
    }
    Ok(url)
}

/// Deserializes one strict top-level P2 contract without coercing its JSON shape.
fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8], label: &str) -> Result<T, AppError> {
    serde_json::from_slice(bytes)
        .map_err(|error| caused_invalid(format!("Invalid {label}"), Box::new(error)))
}

/// Requires an optional P2 property while allowing its explicit JSON null value.
fn required_optional<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)
}

/// Enforces the current P2 schema without a compatibility reader.
fn require_version(actual: u32, label: &str) -> Result<(), AppError> {
    if actual != 1 {
        return Err(invalid(format!("Invalid {label} schema version")));
    }
    Ok(())
}

/// Checks the portable spelling of a SHA-256 digest before binding it to bytes.
fn valid_hash(value: &str, field: &str) -> Result<(), AppError> {
    if value.len() != 64
        || !value.bytes().all(|byte| {
            byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte) || (b'a'..=b'f').contains(&byte)
        })
    {
        return Err(invalid(format!("{field} must be a SHA-256 digest")));
    }
    Ok(())
}

/// Resolves an absolute path that must identify one existing regular file.
fn canonical_file(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(invalid(format!("{label} path must be absolute")));
    }
    let path = fs::canonicalize(path)
        .map_err(|error| caused_invalid(format!("Cannot resolve {label}"), Box::new(error)))?;
    if !path.is_file() {
        return Err(invalid(format!("{label} must name a file")));
    }
    Ok(path)
}

/// Resolves an absolute path that must identify one existing directory.
fn canonical_directory(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(invalid(format!("{label} path must be absolute")));
    }
    let path = fs::canonicalize(path)
        .map_err(|error| caused_invalid(format!("Cannot resolve {label}"), Box::new(error)))?;
    if !path.is_dir() {
        return Err(invalid(format!("{label} must name a directory")));
    }
    Ok(path)
}

/// Creates a contract rejection in the shared invalid-input category.
fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}

/// Marks durable workflow state that contradicts the active operation.
fn invalid_state(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidState, message.into())
}

/// Retains a parser or filesystem cause while classifying the input as invalid.
fn caused_invalid(
    message: impl Into<String>,
    error: Box<dyn std::error::Error + Send + Sync>,
) -> AppError {
    caused_by(
        ss_ai_runtime::ErrorKind::InvalidInput,
        message.into(),
        error,
    )
    .into()
}
