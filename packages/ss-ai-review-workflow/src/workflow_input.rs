//! Strict typed inputs exchanged between local workflow phases.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::{bytes_hash, read_capture};
use ss_ai_runtime::{Clock, caused_by, fail, read_bytes};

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

/// Deserializes one strict top-level P2 contract without coercing its JSON shape.
fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8], label: &str) -> Result<T, AppError> {
    serde_json::from_slice(bytes)
        .map_err(|error| caused_invalid(format!("Invalid {label}"), Box::new(error)))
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

/// Creates a contract rejection in the shared invalid-input category.
fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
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
