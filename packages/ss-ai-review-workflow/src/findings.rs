//! Validated finding records and atomic artifact mutations.

use std::any::type_name;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroUsize;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use ss_ai_review_context::{bytes_hash, complete_diagnostic, powershell_json};
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, ResourceLock, caused_by, fail, read_bytes,
    require_existing_directory,
};

use crate::review_work::{same_focus_area_identity, validate_assessment};
use crate::worker_input;
use crate::workflow_input::{
    MergeClusterOutcomeFile, validate_merge_cluster_outcome,
    validate_reconciled_merge_cluster_outcome,
};
use crate::workflow_plan::{
    Cluster, MAX_COMPONENT_FINDINGS, Merge, MergeOutcome, Plan, PlanItem, PlanKind, parse_json,
};

/// Canonical kind for the artifact consumed by consolidation-wide operations.
pub(crate) const CONSOLIDATED_ARTIFACT_KIND: &str = "consolidated";

/// Describes the artifact created or resumed under its lock.
#[non_exhaustive]
pub struct InitializationResult {
    /// Validated artifact after initialization.
    pub artifact: Value,
    /// Whether resume found an existing artifact.
    pub resumed_existing: bool,
}

impl fmt::Debug for InitializationResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("resumed_existing", &self.resumed_existing)
            .finish_non_exhaustive()
    }
}

/// Describes an index using the reviewer artifacts read for its creation.
#[non_exhaustive]
pub struct IndexResult {
    /// Published index document.
    pub artifact: Value,
    /// Number of reviewer artifacts, including empty ones.
    pub artifact_count: usize,
    /// Number of indexed findings.
    pub finding_count: usize,
    /// Destination supplied by the caller.
    pub output_path: PathBuf,
}

impl fmt::Debug for IndexResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("artifact_count", &self.artifact_count)
            .field("finding_count", &self.finding_count)
            .field("output_path", &self.output_path)
            .finish_non_exhaustive()
    }
}

/// Describes the published consolidation without rereading its inputs.
#[non_exhaustive]
pub struct ConsolidationResult {
    /// Published consolidated artifact.
    pub artifact: Value,
    /// Number of consolidated findings.
    pub finding_count: usize,
    /// Number of candidate clusters supplied for Phase 3 adjudication.
    pub candidate_cluster_count: usize,
    /// Number of keep-separate outcomes recorded in the merge plan.
    pub kept_separate_count: usize,
    /// Number of findings that merge multiple sources.
    pub merged_count: usize,
    /// Number of findings carried over from one source.
    pub carried_over_count: usize,
    /// Destination supplied by the caller.
    pub output_path: PathBuf,
}

impl fmt::Debug for ConsolidationResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("finding_count", &self.finding_count)
            .field("candidate_cluster_count", &self.candidate_cluster_count)
            .field("kept_separate_count", &self.kept_separate_count)
            .field("merged_count", &self.merged_count)
            .field("carried_over_count", &self.carried_over_count)
            .field("output_path", &self.output_path)
            .finish_non_exhaustive()
    }
}

/// Keeps authored content distinct from unchecked JSON and stored provenance.
struct ValidatedContent(Value);

/// Identifies where a finding publishes a review concern.
///
/// Merge and synthesis operations use this key to keep new concerns separate
/// from replies to existing captured discussions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PublicationDestination<'a> {
    NewComment,
    ExistingThread {
        thread_id: &'a str,
        comment_id: &'a str,
    },
}

/// Owns persisted JSON after validation and limits changes to finding operations.
struct ValidatedArtifact(Value);

/// Preserves one coordinator-reconciled component's completed authorization.
///
/// Pending draft records authorize the first reconciliation. Once native
/// ingestion commits its outcomes, this metadata authorizes only an exact retry
/// without keeping the component in the pending workload.
struct ReconciledComponent {
    /// Validated authority reconstructed from the immutable assignments.
    authority: worker_input::AdjudicationOutcomeAuthority,
    /// Stable identity shared by every assignment in the component.
    component_id: String,
    /// Canonical assignments authorized to carry this component's draft.
    assignment_paths: BTreeSet<String>,
    /// Complete authoritative cluster set for the component.
    cluster_indices: BTreeSet<usize>,
    /// Digest of the canonical outcomes committed to the merge plan.
    outcomes_sha256: String,
    /// Whether this request replays an already committed component.
    replayed: bool,
}

/// Owns the pending and completed portions of the reconciliation manifest.
///
/// The two collections represent different workflow states, so counts and
/// subsequent buffering operations consider only `buffered_drafts`.
struct PendingReconciliation {
    /// Draft assignments that still require coordinator reconciliation.
    buffered_drafts: Vec<BufferedDraftEntry>,
    /// Digest-bound receipts for components removed from pending work.
    reconciled_components: Vec<ReconciledComponentReceipt>,
}

/// Identifies the closed pending-reconciliation record kind.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum PendingReconciliationKind {
    /// One pending adjudicator reconciliation manifest.
    #[serde(rename = "adjudicatorDraftReconciliation")]
    AdjudicatorDraftReconciliation,
}

/// Encodes the complete persisted adjudicator reconciliation manifest.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PendingReconciliationFile {
    /// Closed reconciliation schema version.
    schema_version: u64,
    /// Closed reconciliation record discriminator.
    kind: PendingReconciliationKind,
    /// Canonical candidate plan bound to every buffered draft.
    merge_candidates_path: String,
    /// Drafts that still require coordinator reconciliation.
    buffered_drafts: Vec<BufferedDraftEntry>,
    /// Digest-bound receipts for completed components.
    #[serde(default)]
    reconciled_components: Vec<ReconciledComponentReceipt>,
}

/// Encodes one draft that requires coordinator reconciliation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BufferedDraftEntry {
    /// Canonical assignment that owns the draft.
    assignment_path: String,
    /// Canonical draft outcome path.
    draft_path: String,
    /// Stable connected-component identity.
    component_id: String,
    /// Complete component cluster authorization carried by the draft.
    cluster_indices: Vec<usize>,
    /// Findings that may overlap another pending draft.
    finding_ids: Vec<String>,
    /// Whether the component requires coordinator reconciliation.
    requires_coordinator_reconciliation: bool,
    /// Whether ingestion detected overlap with another draft in the batch.
    cross_draft_finding_overlap: bool,
}

/// Encodes the durable completion receipt for one reconciled component.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReconciledComponentReceipt {
    /// Stable connected-component identity.
    component_id: String,
    /// Canonical assignments that collectively authorized the component.
    assignment_paths: Vec<String>,
    /// Complete cluster set committed to the merge plan.
    cluster_indices: Vec<usize>,
    /// Digest of the canonical committed outcomes.
    outcomes_sha256: String,
}

/// Projects the authoritative reviewer artifact around its finding collection.
///
/// The artifact schema has a separate whole-document validator. The flattened
/// fields remain an opaque pass-through until that validator establishes their
/// contract, while this boundary strongly types the finding lookup.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReviewerArtifactFindingProjection {
    /// Findings available for immutable adjudication lookup.
    findings: Vec<ReviewerFindingProjection>,
    /// Complete producer-owned artifact fields retained for schema validation.
    #[serde(flatten)]
    fields: Map<String, Value>,
}

/// Projects one reviewer finding without changing its validated wire content.
///
/// Non-identity fields remain producer-owned and pass through `validate_merge`
/// only after the complete artifact validator accepts the reconstructed value.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReviewerFindingProjection {
    /// Stable finding identity selected by the adjudication assignment.
    id: String,
    /// Complete finding fields retained for merge validation.
    #[serde(flatten)]
    fields: Map<String, Value>,
}

impl ValidatedArtifact {
    /// Establishes the artifact invariant without changing its serialized form.
    fn new(value: Value) -> Result<Self, AppError> {
        validate_artifact(&value)?;
        Ok(Self(value))
    }

    /// Exposes the original wire value at consumer boundaries.
    fn into_value(self) -> Value {
        self.0
    }

    /// Checks reviewer identity without accepting a consolidated artifact.
    fn matches_reviewer(&self, reviewer: &str, focus_area: &str) -> bool {
        self.0.get("kind") == Some(&json!("reviewer"))
            && self.0.get("reviewerId") == Some(&json!(reviewer))
            && self
                .0
                .get("focusArea")
                .and_then(Value::as_str)
                .is_some_and(|actual| same_focus_area_identity(actual, focus_area))
    }

    /// Distinguishes reviewer artifacts for reviewer-only operations.
    fn is_reviewer(&self) -> bool {
        self.0.get("kind") == Some(&json!("reviewer"))
    }

    /// Reads validated active records without exposing mutable artifact data.
    fn findings(&self) -> Result<&Vec<Value>, AppError> {
        array(self.0.get("findings"), "findings")
    }

    /// Keeps discarded identifiers reserved when assigning the next ordinal.
    fn next_id(&self) -> Result<String, AppError> {
        let prefix = match text(self.0.get("kind"), "kind")? {
            "reviewer" => format!("{}-", text(self.0.get("reviewerId"), "reviewerId")?),
            CONSOLIDATED_ARTIFACT_KIND => "F".to_owned(),
            _ => return Err(invalid("Invalid artifact kind")),
        };
        let active = self.findings()?.iter();
        let removed = self
            .0
            .get("removed")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.get("finding"));
        let highest = active
            .chain(removed)
            .filter_map(|finding| finding.get("id").and_then(Value::as_str))
            .filter_map(|id| id.strip_prefix(&prefix))
            .filter_map(|suffix| suffix.parse::<i32>().ok())
            .max()
            .unwrap_or(0);
        let next = highest
            .checked_add(1)
            .ok_or_else(|| invalid("Finding identifier space exhausted"))?;
        Ok(format!("{prefix}{next}"))
    }

    /// Recovers the persisted result of an already-received writeup.
    fn writeup_receipt(&self, writeup_id: &str) -> Result<Option<Value>, AppError> {
        let receipts = self
            .0
            .get("writeupReceipts")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("Reviewer artifact is missing writeup receipts"))?;
        Ok(receipts
            .iter()
            .find(|receipt| receipt.get("writeupId").and_then(Value::as_str) == Some(writeup_id))
            .cloned())
    }

    /// Assigns an unused identifier and appends tool-owned provenance.
    fn append(
        &mut self,
        content: ValidatedContent,
        origin: &str,
        source_ids: &[String],
    ) -> Result<String, AppError> {
        let id = self.next_id()?;
        let record = make_record(content, &id, origin, source_ids)?;
        self.0
            .get_mut("findings")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("Missing findings"))?
            .push(record);
        Ok(id)
    }

    /// Appends a crash-recovery receipt for a materialized reviewer writeup.
    fn append_writeup_receipt(
        &mut self,
        writeup_id: &str,
        finding_id: &str,
        content_sha256: &str,
    ) -> Result<(), AppError> {
        let receipts = self
            .0
            .get_mut("writeupReceipts")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("Reviewer artifact is missing writeup receipts"))?;
        if receipts
            .iter()
            .any(|receipt| receipt.get("writeupId").and_then(Value::as_str) == Some(writeup_id))
        {
            return Err(invalid("Writeup receipt already exists"));
        }
        receipts.push(json!({
            "writeupId": writeup_id,
            "findingId": finding_id,
            "contentSha256": content_sha256
        }));
        Ok(())
    }

    /// Replaces content while preserving the original identity and provenance.
    fn update(&mut self, id: &str, content: ValidatedContent) -> Result<(), AppError> {
        let findings = self
            .0
            .get_mut("findings")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("Missing findings"))?;
        let finding = findings
            .iter_mut()
            .find(|finding| finding.get("id").and_then(Value::as_str) == Some(id))
            .ok_or_else(|| {
                UnknownUpdateTarget::caused_by(
                    invalid("Finding to update does not exist").into_std_error(),
                )
            })?;
        let origin = text(finding.get("origin"), "origin")?;
        let sources = array(finding.get("sourceFindingIds"), "sourceFindingIds")?
            .iter()
            .map(|value| text(Some(value), "sourceFindingIds").map(str::to_owned))
            .collect::<Result<Vec<_>, _>>()?;
        *finding = make_record(content, id, origin, &sources)?;
        Ok(())
    }

    /// Moves a record to history so its identifier remains reserved.
    fn remove(&mut self, id: &str, reason: &str, removed_utc: &str) -> Result<(), AppError> {
        text(Some(&json!(reason)), "reason")?;
        text(Some(&json!(removed_utc)), "removedUtc")?;
        let findings = self
            .0
            .get_mut("findings")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("Missing findings"))?;
        let index = findings
            .iter()
            .position(|finding| finding.get("id").and_then(Value::as_str) == Some(id))
            .ok_or_else(|| invalid("Finding to remove does not exist"))?;
        let finding = findings.remove(index);
        let object = self
            .0
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid artifact"))?;
        let removed = object.entry("removed").or_insert_with(|| json!([]));
        removed
            .as_array_mut()
            .ok_or_else(|| invalid("Invalid removal history"))?
            .push(json!({"finding": finding, "reason":reason, "removedUtc":removed_utc}));
        Ok(())
    }

    /// Exposes reviewer records for focused artifact mutation checks.
    #[cfg(test)]
    fn reviewer_sources(&self) -> Result<(Value, &Vec<Value>), AppError> {
        if !self.is_reviewer() {
            return Err(invalid("Expected reviewer artifact"));
        }
        let metadata = json!({
            "reviewerId": self.0.get("reviewerId"),
            "focusArea": self.0.get("focusArea"),
        });
        Ok((metadata, self.findings()?))
    }

    /// Transfers reviewer metadata and records into a source scan.
    fn into_reviewer_sources(mut self) -> Result<(Value, Vec<Value>), AppError> {
        if !self.is_reviewer() {
            return Err(invalid("Expected reviewer artifact"));
        }
        let metadata = json!({
            "reviewerId": self.0.get("reviewerId"),
            "focusArea": self.0.get("focusArea"),
        });
        let findings = self
            .0
            .as_object_mut()
            .and_then(|artifact| artifact.remove("findings"))
            .ok_or_else(|| invalid("Missing findings"))?;
        let Value::Array(findings) = findings else {
            return Err(invalid("Invalid findings"));
        };
        Ok((metadata, findings))
    }

    /// Revalidates before publishing to preserve the external boundary.
    fn publish(&self, transaction: &FileTransaction<'_>) -> Result<(), AppError> {
        publish(transaction, &self.0)
    }
}

/// Carries validated reviewer identity and record data through consolidation.
struct ReviewerSource {
    metadata: Value,
    finding: Value,
    id: String,
    artifact_path: PathBuf,
}

/// Identifies a merge reference absent from the source snapshot.
#[ohno::error]
struct UnknownMergeSource;

/// Identifies a source claimed by more than one merge.
#[ohno::error]
struct ConflictingMergeSource;

/// Identifies candidate clusters without a recorded Phase 3 outcome.
#[ohno::error]
struct IncompleteMergeAdjudication;

/// Tracks whether a candidate cluster has a compatible merge outcome.
#[derive(Clone, Copy, Eq, PartialEq)]
enum ClusterOutcome {
    Unadjudicated,
    Merged,
    KeptSeparate,
}

/// Identifies an update whose target is absent from the artifact.
#[ohno::error]
struct UnknownUpdateTarget;

/// Reads a strictly validated finding artifact.
///
/// # Errors
///
/// Returns an error when the artifact is missing or malformed.
pub fn read_artifact(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    Ok(read_validated_artifact(path, clock)?.into_value())
}

/// Reads selected findings after validating every reviewer artifact in a directory.
///
/// # Errors
///
/// Returns an error for invalid artifacts, selection modes, or unknown IDs.
pub fn read_cluster(
    reviewer_directory: &Path,
    candidates_path: Option<&Path>,
    cluster_indices: &[usize],
    finding_ids: &[String],
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let requested: Vec<String> = match (
        candidates_path,
        cluster_indices.is_empty(),
        finding_ids.is_empty(),
    ) {
        (Some(path), false, true) => {
            let plan = crate::workflow_plan::read(PlanKind::MergeCandidates, path, clock)?;
            let mut requested = BTreeSet::new();
            for index in cluster_indices {
                let Some(PlanItem::Cluster(cluster)) = plan.items().get(*index) else {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!(
                            "clusterIndex {index} is outside the candidate cluster count {}",
                            plan.items().len()
                        ),
                    ));
                };
                requested.extend(cluster.finding_ids.iter().cloned());
            }
            requested.into_iter().collect()
        }
        (None, true, false) => finding_ids
            .iter()
            .map(|id| {
                (!id.trim().is_empty())
                    .then(|| id.clone())
                    .ok_or_else(|| invalid("Finding ID must not be blank"))
            })
            .collect::<Result<_, _>>()?,
        _ => {
            return Err(invalid(
                "Supply candidates path with one or more cluster indices, or one or more finding IDs",
            ));
        }
    };
    let requested: Vec<_> = requested
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let requested_ids: HashSet<_> = requested.iter().cloned().collect();
    let (sources, _) = reviewer_sources_filtered(reviewer_directory, Some(&requested_ids), clock)?;
    let by_id: HashMap<_, _> = sources
        .iter()
        .map(|source| (source.id.as_str(), source))
        .collect();
    let missing: Vec<_> = requested
        .iter()
        .filter(|id| !by_id.contains_key(id.as_str()))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(invalid(&format!(
            "Unknown or missing finding IDs: {}",
            missing.join(", ")
        )));
    }
    let findings = requested
        .iter()
        .map(|id| {
            let source = by_id
                .get(id.as_str())
                .ok_or_else(|| invalid("Finding disappeared from validated source index"))?;
            let reviewer_id = source
                .metadata
                .get("reviewerId")
                .ok_or_else(|| invalid("Reviewer source lacks reviewerId"))?;
            let focus_area = source
                .metadata
                .get("focusArea")
                .ok_or_else(|| invalid("Reviewer source lacks focusArea"))?;
            Ok(json!({
                "reviewerId": reviewer_id,
                "focusArea": focus_area,
                "artifactPath": source.artifact_path.to_str().ok_or_else(|| invalid("Artifact path is not Unicode"))?,
                "finding": source.finding
            }))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    let cluster_membership = if let Some(path) = candidates_path {
        let plan = crate::workflow_plan::read(PlanKind::MergeCandidates, path, clock)?;
        cluster_indices
            .iter()
            .map(|index| {
                let Some(PlanItem::Cluster(cluster)) = plan.items().get(*index) else {
                    return Err(invalid("Cluster disappeared from candidate plan"));
                };
                Ok(json!({
                    "clusterIndex": index,
                    "findingIds": cluster.finding_ids
                }))
            })
            .collect::<Result<Vec<_>, AppError>>()?
    } else {
        Vec::new()
    };
    Ok(json!({
        "schemaVersion": 2,
        "clusterIndices": cluster_indices,
        "clusterMembership": cluster_membership,
        "requestedFindingIds": requested,
        "findingCount": findings.len(),
        "findings": findings
    }))
}

/// Lists compact removal history with optional validated source provenance.
///
/// # Errors
///
/// Returns an error for invalid artifacts, indexes, or pagination inputs.
pub fn list_removed(
    artifact_path: &Path,
    index_path: Option<&Path>,
    after: usize,
    limit: NonZeroUsize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let artifact = read_artifact(artifact_path, clock)?;
    let index = match index_path {
        Some(path) => {
            let index = parse_json(
                &read_bytes(path, clock)?.ok_or_else(|| invalid("Finding index is missing"))?,
            )?;
            validate_index(&index)?;
            Some(
                array(index.get("findings"), "findings")?
                    .iter()
                    .filter_map(|entry| {
                        Some((
                            entry.get("id")?.as_str()?.to_owned(),
                            json!({
                                "reviewerId": entry.get("reviewerId"),
                                "focusArea": entry.get("focusArea")
                            }),
                        ))
                    })
                    .collect::<HashMap<_, _>>(),
            )
        }
        None => None,
    };
    let removed = artifact
        .get("removed")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let total = removed.len();
    let selected = removed
        .iter()
        .skip(after)
        .take(limit.get())
        .map(|entry| {
            let finding = entry
                .get("finding")
                .ok_or_else(|| invalid("Removal record lacks finding"))?;
            let source_ids = array(finding.get("sourceFindingIds"), "sourceFindingIds")?;
            let mut item = json!({
                "findingId": finding.get("id"),
                "origin": finding.get("origin"),
                "title": finding.get("title"),
                "anchorPath": finding.get("anchor").and_then(|anchor| anchor.get("path")),
                "reason": entry.get("reason"),
                "removedUtc": entry.get("removedUtc"),
                "sourceFindingIds": source_ids
            });
            if let (Some(index), Some(object)) = (index.as_ref(), item.as_object_mut()) {
                let mut sources = Vec::new();
                let mut unresolved = Vec::new();
                for source_id in source_ids {
                    let source_id = text(Some(source_id), "sourceFindingIds")?;
                    if let Some(metadata) = index.get(source_id) {
                        sources.push(json!({
                            "sourceId": source_id,
                            "reviewerId": metadata["reviewerId"],
                            "focusArea": metadata["focusArea"]
                        }));
                    } else {
                        unresolved.push(json!(source_id));
                    }
                }
                object.insert("sources".to_owned(), Value::Array(sources));
                object.insert("unresolvedSourceIds".to_owned(), Value::Array(unresolved));
            }
            Ok(item)
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    let consumed = after.saturating_add(selected.len());
    let complete = consumed >= total;
    Ok(json!({
        "schemaVersion": 1,
        "artifactPath": artifact_path.to_str().ok_or_else(|| invalid("Artifact path is not Unicode"))?,
        "totalRemovedCount": total,
        "returnedCount": selected.len(),
        "after": after,
        "nextAfter": (!complete).then_some(consumed),
        "complete": complete,
        "items": selected
    }))
}

/// Keeps the validated representation within finding operations.
fn read_validated_artifact(path: &Path, clock: &dyn Clock) -> Result<ValidatedArtifact, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Finding artifact is missing",
        )
    })?;
    parse_artifact(&bytes, path)
}

/// Reports completeness and shape problems for a file or reviewer directory.
///
/// # Errors
///
/// Returns an error when the requested filesystem location cannot be inspected.
pub fn validate_artifacts(
    path: &Path,
    expected_reviewers: &[String],
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let path = std::path::absolute(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve artifact path",
            error,
        )
    })?;
    let mut files = Vec::new();
    let mut errors = Vec::new();
    if path.is_dir() {
        let entries = fs::read_dir(&path).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect artifacts",
                error,
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot inspect artifact entry",
                    error,
                )
            })?;
            let entry_path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if hidden_entry(&entry)? || auxiliary_artifact_entry(&entry)? {
                continue;
            }
            if !entry_path.is_file()
                || !entry_path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            {
                errors.push(format!(
                    "Unexpected artifact entry '{name}' in '{}'",
                    path.display()
                ));
            } else {
                files.push(entry_path);
            }
        }
        files.sort();
    } else if path.is_file() {
        files.push(path);
    } else {
        errors.push(format!("Artifact path does not exist: {}", path.display()));
    }
    let mut artifacts = Vec::new();
    let mut present = HashSet::new();
    let mut unexpected = Vec::new();
    let mut count = 0_usize;
    for file in files {
        let artifact = match read_bytes(&file, clock)
            .and_then(|bytes| bytes.ok_or_else(|| invalid("Finding artifact is missing")))
            .and_then(|bytes| parse_json(&bytes))
        {
            Ok(artifact)
                if matches!(
                    (
                        artifact.get("schemaVersion").and_then(Value::as_u64),
                        artifact.get("kind").and_then(Value::as_str)
                    ),
                    (Some(3), Some("reviewer")) | (Some(1), Some(CONSOLIDATED_ARTIFACT_KIND))
                ) =>
            {
                artifact
            }
            Ok(_) => {
                errors.push(format!("{}: invalid finding artifact", file.display()));
                continue;
            }
            Err(error) => {
                errors.push(format!("{}: {error}", file.display()));
                continue;
            }
        };
        // A report retains readable artifacts even when individual records are
        // malformed, so an invalid reviewer is not mistaken for a missing one.
        if let Err(error) = validate_artifact(&artifact) {
            errors.push(format!("{}: {error}", file.display()));
        }
        let kind = artifact
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let findings = artifact
            .get("findings")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        count = count
            .checked_add(findings.len())
            .ok_or_else(|| invalid("Finding count overflow"))?;
        if kind == "reviewer" {
            let reviewer = artifact
                .get("reviewerId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !present.insert(reviewer.to_owned()) {
                errors.push(format!("Duplicate reviewer: {reviewer}"));
            }
            if !expected_reviewers.is_empty() && !expected_reviewers.iter().any(|id| id == reviewer)
            {
                unexpected.push(reviewer.to_owned());
            }
        }
        for finding in findings {
            if let Err(error) = validate_stored_record(finding) {
                errors.push(format!("{}: {error}", file.display()));
            }
        }
        if let Some(removed) = artifact.get("removed").and_then(Value::as_array) {
            for entry in removed {
                let result =
                    object(entry, &["finding", "reason", "removedUtc"]).and_then(|entry| {
                        validate_stored_record(
                            entry
                                .get("finding")
                                .ok_or_else(|| invalid("Missing removed finding"))?,
                        )?;
                        text(entry.get("reason"), "reason")?;
                        text(entry.get("removedUtc"), "removedUtc")?;
                        Ok(())
                    });
                if let Err(error) = result {
                    errors.push(format!("{}: {error}", file.display()));
                }
            }
        }
        artifacts.push(json!({
            "path": file.to_string_lossy(), "kind": kind,
            "reviewerId": artifact.get("reviewerId"),
            "focusArea": artifact.get("focusArea"),
            "findingCount": findings.len()
        }));
    }
    let missing: Vec<_> = expected_reviewers
        .iter()
        .filter(|id| !present.contains(*id))
        .cloned()
        .collect();
    Ok(json!({
        "isValid": errors.is_empty() && unexpected.is_empty() && missing.is_empty(),
        "artifacts": artifacts, "findingCount": count, "errors": errors,
        "missingReviewers": missing, "incompleteReviewers": [], "unexpectedReviewers": unexpected
    }))
}

/// Validates a finding artifact at a consumer boundary.
///
/// # Errors
///
/// Returns an error for an invalid artifact or finding.
pub fn validate_artifact(value: &Value) -> Result<(), AppError> {
    let fields = object(
        value,
        &[
            "schemaVersion",
            "kind",
            "reviewerId",
            "focusArea",
            "findings",
            "removed",
            "writeupReceipts",
        ],
    )?;
    let kind = text(fields.get("kind"), "kind")?;
    match kind {
        "reviewer" => {
            if fields.get("schemaVersion") != Some(&json!(3)) {
                return Err(invalid("Invalid reviewer artifact version"));
            }
            let reviewer = text(fields.get("reviewerId"), "reviewerId")?;
            reviewer_id(reviewer)?;
            text(fields.get("focusArea"), "focusArea")?;
            let mut writeups = HashSet::new();
            let mut receipt_findings = HashSet::new();
            for receipt in array(fields.get("writeupReceipts"), "writeupReceipts")? {
                let receipt = object(receipt, &["writeupId", "findingId", "contentSha256"])?;
                let writeup_id = text(receipt.get("writeupId"), "writeupId")?;
                schema_id(writeup_id)?;
                let finding_id = text(receipt.get("findingId"), "findingId")?;
                uppercase_hash(text(receipt.get("contentSha256"), "contentSha256")?)?;
                if !writeups.insert(writeup_id.to_owned())
                    || !receipt_findings.insert(finding_id.to_owned())
                {
                    return Err(invalid("Duplicate writeup receipt"));
                }
            }
        }
        CONSOLIDATED_ARTIFACT_KIND => {
            if fields.get("schemaVersion") != Some(&json!(1)) {
                return Err(invalid("Invalid consolidated artifact version"));
            }
            if ["reviewerId", "focusArea", "writeupReceipts"]
                .iter()
                .any(|name| fields.contains_key(*name))
            {
                return Err(invalid(
                    "Consolidated artifact cannot carry reviewer fields",
                ));
            }
        }
        _ => return Err(invalid("Invalid artifact kind")),
    }
    let findings = array(fields.get("findings"), "findings")?;
    let mut ids = HashSet::new();
    for finding in findings {
        validate_stored_record(finding)?;
        let id = text(finding.get("id"), "id")?;
        if !ids.insert(id.to_owned()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Duplicate finding identifier '{id}'"),
            ));
        }
    }
    if let Some(removed) = fields.get("removed") {
        for (index, entry) in array(Some(removed), "removed")?.iter().enumerate() {
            let entry = object(entry, &["finding", "reason", "removedUtc"])?;
            let finding = entry
                .get("finding")
                .ok_or_else(|| invalid("Missing removed finding"))?;
            validate_stored_record(finding).map_err(|error| -> AppError {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!("Finding in removal record at position {index} has missing or invalid fields: {error}"),
                    error,
                ).into()
            })?;
            let id = text(finding.get("id"), "id")?;
            if !ids.insert(id.to_owned()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!("Duplicate finding identifier '{id}' in history"),
                ));
            }
            text(entry.get("reason"), "reason")?;
            text(entry.get("removedUtc"), "removedUtc")?;
        }
    }
    Ok(())
}

/// Requires a valid consolidated artifact at consolidation-wide consumers.
///
/// # Errors
///
/// Returns an error for malformed or nonconsolidated artifacts.
pub(crate) fn validate_consolidated_artifact(value: &Value) -> Result<(), AppError> {
    validate_artifact(value)?;
    if value.get("kind") != Some(&json!(CONSOLIDATED_ARTIFACT_KIND)) {
        return Err(invalid(
            "Expected a consolidated findings artifact, not a reviewer artifact",
        ));
    }
    Ok(())
}

/// Parses and validates a complete persisted artifact.
fn parse_artifact(bytes: &[u8], path: &Path) -> Result<ValidatedArtifact, AppError> {
    let context = |error: AppError| -> AppError {
        let message = format!("Finding artifact '{}': {error}", path.display());
        caused_by(ss_ai_runtime::ErrorKind::InvalidInput, message, error).into()
    };
    let value = parse_json(bytes).map_err(context)?;
    ValidatedArtifact::new(value).map_err(context)
}

/// Parses and validates artifact bytes already retained by the caller.
pub(crate) fn parse_artifact_bytes(bytes: &[u8], path: &Path) -> Result<Value, AppError> {
    Ok(parse_artifact(bytes, path)?.into_value())
}

/// Creates a reviewer artifact under its retained sibling lock.
///
/// `force` replaces an existing artifact.
///
/// # Errors
///
/// Returns an error for incompatible existing work or failed publication.
pub fn initialize(
    path: &Path,
    reviewer: &str,
    focus_area: &str,
    force: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    reviewer_id(reviewer)?;
    if focus_area.trim().is_empty() {
        return Err(invalid("Invalid reviewer initialization"));
    }
    let transaction = FileTransaction::open(path, clock)?;
    let existing = transaction.read_bytes()?;
    if existing.is_some() && !force {
        return Err(invalid(
            "Finding artifact already exists; use --resume to preserve it or --force for a new review",
        ));
    }
    let value = ValidatedArtifact::new(
        json!({"schemaVersion":3,"kind":"reviewer","reviewerId":reviewer,"focusArea":focus_area,"findings":[],"writeupReceipts":[]}),
    )?;
    value.publish(&transaction)?;
    Ok(value.into_value())
}

/// Creates or resumes a reviewer after checking its file-group journal.
///
/// # Errors
///
/// Returns an error when the journal and artifact disagree or publication fails.
pub fn initialize_with_queue(
    path: &Path,
    reviewer: &str,
    focus_area: &str,
    force: bool,
    resume: bool,
    queue_path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    Ok(
        initialize_with_queue_result(path, reviewer, focus_area, force, resume, queue_path, clock)?
            .artifact,
    )
}

/// Creates or resumes a reviewer and reports whether an artifact was resumed.
///
/// # Errors
///
/// Returns an error when the journal and artifact disagree or publication fails.
pub fn initialize_with_queue_result(
    path: &Path,
    reviewer: &str,
    focus_area: &str,
    force: bool,
    resume: bool,
    queue_path: &Path,
    clock: &dyn Clock,
) -> Result<InitializationResult, AppError> {
    reviewer_id(reviewer)?;
    if focus_area.trim().is_empty() || (force && resume) || same_lock(path, queue_path) {
        return Err(invalid("Invalid reviewer initialization"));
    }
    let queue_directory = queue_path
        .parent()
        .ok_or_else(|| invalid("Journal path requires a parent directory"))?;
    require_existing_directory(queue_directory)?;
    let artifact_transaction = if resume {
        let artifact_directory = path
            .parent()
            .ok_or_else(|| invalid("Artifact path requires a parent directory"))?;
        match fs::metadata(artifact_directory) {
            Ok(metadata) if metadata.is_dir() => {
                // Existing artifact parents never need creation during resume.
                FileTransaction::open_existing_parent(path, clock)?
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                // Inspect journaled progress before creating a misspelled artifact directory.
                if let Some(bytes) = read_bytes(queue_path, clock)? {
                    let queue = parse_json(&bytes)?;
                    validate_queue(&queue, false, clock)?;
                    if queue.get("inProgress") != Some(&Value::Null)
                        || !array(queue.get("completedGroupIds"), "completedGroupIds")?.is_empty()
                    {
                        require_existing_directory(artifact_directory)?;
                    }
                }
                FileTransaction::open(path, clock)?
            }
            Ok(_) | Err(_) => {
                require_existing_directory(artifact_directory)?;
                FileTransaction::open_existing_parent(path, clock)?
            }
        }
    } else {
        FileTransaction::open(path, clock)?
    };
    let existing = artifact_transaction.read_bytes()?;
    let resumed_existing = resume && existing.is_some();
    let queue_transaction = FileTransaction::open_existing_parent(queue_path, clock)?;
    let queue = queue_transaction
        .read_bytes()?
        .map(|bytes| parse_json(&bytes))
        .transpose()?;
    if let Some(queue) = &queue {
        validate_queue(queue, false, clock)?;
        if existing.is_none()
            && (queue.get("inProgress") != Some(&Value::Null)
                || !array(queue.get("completedGroupIds"), "completedGroupIds")?.is_empty())
        {
            return Err(invalid("Artifact is missing despite journaled work"));
        }
    } else if let Some(bytes) = &existing {
        let artifact = parse_artifact(bytes, path)?;
        if !artifact.findings()?.is_empty() {
            return Err(invalid("Journal is missing despite recorded findings"));
        }
    }
    let value = if resume {
        if let Some(bytes) = existing {
            let artifact = parse_artifact(&bytes, path)?;
            if !artifact.matches_reviewer(reviewer, focus_area) {
                let actual_reviewer = artifact
                    .0
                    .get("reviewerId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let actual_focus = artifact
                    .0
                    .get("focusArea")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if actual_reviewer != reviewer {
                    return Err(invalid(&format!(
                        "Reviewer field 'reviewerId' mismatched: expected '{reviewer}', actual '{actual_reviewer}'"
                    )));
                }
                return Err(invalid(&format!(
                    "Reviewer field 'focusArea' mismatched: expected '{focus_area}', actual '{actual_focus}'"
                )));
            }
            artifact
        } else {
            ValidatedArtifact::new(
                json!({"schemaVersion":3,"kind":"reviewer","reviewerId":reviewer,"focusArea":focus_area,"findings":[],"writeupReceipts":[]}),
            )?
        }
    } else {
        if existing.is_some() && !force {
            return Err(invalid(
                "Finding artifact already exists; use --resume to preserve it or --force for a new review",
            ));
        }
        ValidatedArtifact::new(
            json!({"schemaVersion":3,"kind":"reviewer","reviewerId":reviewer,"focusArea":focus_area,"findings":[],"writeupReceipts":[]}),
        )?
    };
    value.publish(&artifact_transaction)?;
    Ok(InitializationResult {
        artifact: value.into_value(),
        resumed_existing,
    })
}

/// Appends authored content and assigns an identifier without reusing history.
///
/// # Errors
///
/// Returns an error for invalid content, completed work, or file failures.
pub fn add(
    path: &Path,
    finding_path: &Path,
    origin: &str,
    source_ids: &[String],
    clock: &dyn Clock,
) -> Result<String, AppError> {
    add_with_context(path, finding_path, None, origin, source_ids, clock)
}

/// Appends a finding and validates its follow-up against a captured discussion.
///
/// # Errors
///
/// Returns an error when the finding or capture is invalid, or publication fails.
pub fn add_with_context(
    path: &Path,
    finding_path: &Path,
    context_path: Option<&Path>,
    origin: &str,
    source_ids: &[String],
    clock: &dyn Clock,
) -> Result<String, AppError> {
    if !matches!(origin, "reviewer" | "synthesis") || source_ids.iter().any(|s| s.trim().is_empty())
    {
        return Err(invalid("Invalid finding provenance"));
    }
    let mut content = read_content(finding_path, clock)?;
    let transaction = FileTransaction::open_existing_parent(path, clock)?;
    let bytes = transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Finding artifact is missing"))?;
    let mut artifact = parse_artifact(&bytes, path)?;
    if artifact.is_reviewer() {
        return Err(invalid(
            "Reviewer artifacts require --queue-path and --writeup-id",
        ));
    }
    if origin == "synthesis" && !source_ids.is_empty() {
        let source_findings = source_ids
            .iter()
            .map(|id| {
                artifact
                    .findings()?
                    .iter()
                    .find(|finding| finding.get("id").and_then(Value::as_str) == Some(id))
                    .ok_or_else(|| invalid(&format!("Synthesis references unknown finding '{id}'")))
            })
            .collect::<Result<Vec<_>, AppError>>()?;
        validate_publication_destination(&mut content, &source_findings, "Synthesis finding")?;
    }
    if let Some(context_path) = context_path {
        let context = ss_ai_review_context::read_capture(context_path, clock)?;
        validate_follow_up(&content.0, &context)?;
    }
    let id = artifact.append(content, origin, source_ids)?;
    artifact.publish(&transaction)?;
    Ok(id)
}

/// Materializes one durable pending writeup with crash-safe replay.
///
/// The artifact lock precedes the journal lock. The artifact receipt is
/// published before the journal entry, so interruption at either publication
/// can recover the original finding identifier without allocating another one.
///
/// # Errors
///
/// Returns an error for invalid content, mismatched writeup state, conflicting
/// retries, completed work without a prior receipt, or publication failures.
#[expect(
    clippy::too_many_arguments,
    reason = "The paired artifact/journal operation carries the existing finding command's complete provenance inputs"
)]
pub fn add_writeup(
    path: &Path,
    queue_path: &Path,
    writeup_id: &str,
    finding_path: &Path,
    context_path: Option<&Path>,
    origin: &str,
    source_ids: &[String],
    clock: &dyn Clock,
) -> Result<String, AppError> {
    add_writeup_inner(
        path,
        queue_path,
        writeup_id,
        finding_path,
        context_path,
        origin,
        source_ids,
        None,
        clock,
    )
    .map(|(finding_id, _)| finding_id)
}

/// Materializes one writeup and completes its explicitly supplied attempt record.
///
/// # Errors
///
/// Returns an error for invalid content, stale writeup state, conflicting
/// retries, or primary publication failures. The second receipt field reports
/// an optional non-fatal diagnostics failure.
#[expect(
    clippy::too_many_arguments,
    reason = "The paired operation carries provenance, writeup identity, and the explicitly bound attempt diagnostics"
)]
pub fn add_writeup_with_diagnostics(
    path: &Path,
    queue_path: &Path,
    writeup_id: &str,
    finding_path: &Path,
    context_path: Option<&Path>,
    origin: &str,
    source_ids: &[String],
    diagnostics_path: &Path,
    clock: &dyn Clock,
) -> Result<(String, Option<String>), AppError> {
    worker_input::validate_attempt_diagnostics_path(
        diagnostics_path,
        worker_input::AttemptDiagnosticsOwnership::Writeup {
            queue: queue_path,
            artifact: path,
            writeup_id,
        },
        clock,
    )?;
    add_writeup_inner(
        path,
        queue_path,
        writeup_id,
        finding_path,
        context_path,
        origin,
        source_ids,
        Some(diagnostics_path),
        clock,
    )
}

/// Implements writeup materialization with optional attempt completion.
#[expect(
    clippy::too_many_arguments,
    reason = "The paired operation carries provenance, writeup identity, and optional attempt diagnostics"
)]
fn add_writeup_inner(
    path: &Path,
    queue_path: &Path,
    writeup_id: &str,
    finding_path: &Path,
    context_path: Option<&Path>,
    origin: &str,
    source_ids: &[String],
    diagnostics_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<(String, Option<String>), AppError> {
    if same_lock(path, queue_path) {
        return Err(invalid("Artifact and journal paths must differ"));
    }
    if !matches!(origin, "reviewer" | "synthesis")
        || source_ids.iter().any(|source| source.trim().is_empty())
    {
        return Err(invalid("Invalid finding provenance"));
    }
    let content = read_content(finding_path, clock)?;
    if let Some(context_path) = context_path {
        let context = ss_ai_review_context::read_capture(context_path, clock)?;
        validate_follow_up(&content.0, &context)?;
    }
    let content_sha256 = bytes_hash(&canonical_json_bytes(&content.0)?);

    // Artifact-before-journal ordering is shared by every paired mutation and
    // prevents sibling parallel writeup materializations from deadlocking.
    let artifact_transaction = FileTransaction::open_existing_parent(path, clock)?;
    let artifact_bytes = artifact_transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Finding artifact is missing"))?;
    let mut artifact = parse_artifact(&artifact_bytes, path)?;
    let queue_transaction = FileTransaction::open_existing_parent(queue_path, clock)?;
    let queue_bytes = queue_transaction
        .read_bytes()?
        .ok_or_else(|| invalid("File-group journal is missing"))?;
    let mut queue = parse_json(&queue_bytes)?;
    validate_queue_with_artifact(&queue, false, Some((path, &artifact.0)), clock)?;
    validate_queue_artifact(&queue, &artifact.0, path)?;
    require_detection_complete(&queue)?;

    let receipt = artifact.writeup_receipt(writeup_id)?;
    let finding_id = if let Some(receipt) = receipt {
        if receipt.get("contentSha256").and_then(Value::as_str) != Some(&content_sha256) {
            return Err(invalid("Writeup retry content does not match its receipt"));
        }
        let finding_id = text(receipt.get("findingId"), "findingId")?.to_owned();
        materialize_writeup(&mut queue, writeup_id, &finding_id)?;
        publish_queue_value(&queue_transaction, &queue)?;
        finding_id
    } else {
        let pending = pending_writeup_mut(&mut queue, writeup_id)?;
        if pending.get("status").and_then(Value::as_str) != Some("pending") {
            return Err(invalid("Writeup is not pending"));
        }
        let finding_id = artifact.append(content, origin, source_ids)?;
        artifact.append_writeup_receipt(writeup_id, &finding_id, &content_sha256)?;
        artifact.publish(&artifact_transaction)?;
        materialize_writeup(&mut queue, writeup_id, &finding_id)?;
        publish_queue_value(&queue_transaction, &queue)?;
        finding_id
    };
    let diagnostics_error = diagnostics_path.and_then(|path| {
        complete_diagnostic(path, clock)
            .err()
            .map(|error| error.to_string())
    });
    Ok((finding_id, diagnostics_error))
}

/// Updates a durable pending entry while preserving a matching replay.
fn materialize_writeup(
    queue: &mut Value,
    writeup_id: &str,
    finding_id: &str,
) -> Result<(), AppError> {
    let pending = pending_writeup_mut(queue, writeup_id)?;
    match pending.get("status").and_then(Value::as_str) {
        Some("pending") => {
            pending["status"] = json!("materialized");
            pending["findingId"] = json!(finding_id);
        }
        Some("materialized")
            if pending.get("findingId").and_then(Value::as_str) == Some(finding_id) => {}
        Some("materialized") => return Err(invalid("Writeup has a different finding")),
        _ => return Err(invalid("Invalid pending writeup status")),
    }
    Ok(())
}

/// Selects a mutable writeup record only after the journal has validated.
fn pending_writeup_mut<'a>(
    queue: &'a mut Value,
    writeup_id: &str,
) -> Result<&'a mut Value, AppError> {
    queue
        .get_mut("pendingWriteups")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("Missing pending writeups"))?
        .iter_mut()
        .find(|entry| entry.get("writeupId").and_then(Value::as_str) == Some(writeup_id))
        .ok_or_else(|| invalid("Writeup is absent from the journal"))
}

/// Confirms a follow-up names a replyable captured thread and its opening comment.
fn validate_follow_up(finding: &Value, context: &Value) -> Result<(), AppError> {
    let Some(follow_up) = finding.get("followUp") else {
        return Ok(());
    };
    let thread_id = text(follow_up.get("threadId"), "threadId")?;
    let comment_id = text(follow_up.get("commentId"), "commentId")?;
    // The capture reader accepts a single object as well as an array.
    let threads = match context.get("threads") {
        Some(Value::Array(threads)) => threads.as_slice(),
        Some(thread @ Value::Object(_)) => std::slice::from_ref(thread),
        _ => return Err(invalid("Invalid capture threads")),
    };
    let thread = threads
        .iter()
        .find(|thread| matches_capture_id(thread.get("id"), thread_id))
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Follow-up thread '{thread_id}' is absent from capture"),
            )
        })?;
    if !matches_capture_id(thread.get("openingCommentId"), comment_id)
        || thread.get("kind").and_then(Value::as_str) != Some("text")
    {
        return Err(invalid(
            "Follow-up must target the opening comment of a discussion thread",
        ));
    }
    match context.get("platform").and_then(Value::as_str) {
        Some("gitHub") if !thread.get("context").is_some_and(|value| !value.is_null()) => {
            Err(invalid("GitHub follow-up must target a review thread"))
        }
        Some("gitHub" | "azureDevOps") => Ok(()),
        _ => Err(invalid("Unsupported capture platform")),
    }
}

/// Matches authored string identifiers against the capture's provider identifiers.
fn matches_capture_id(value: Option<&Value>, expected: &str) -> bool {
    match value {
        Some(Value::String(value)) => value == expected,
        Some(Value::Number(value)) => value.to_string() == expected,
        _ => false,
    }
}

/// Builds an index from the reviewer artifacts in a directory.
///
/// # Errors
///
/// Returns an error for missing, incompatible, or ambiguous reviewer artifacts.
pub fn build_index(directory: &Path, output: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    Ok(build_index_result(directory, output, clock)?.artifact)
}

/// Builds an index and reports counts from the same input snapshot.
///
/// # Errors
///
/// Returns an error for missing, incompatible, or ambiguous reviewer artifacts.
pub fn build_index_result(
    directory: &Path,
    output: &Path,
    clock: &dyn Clock,
) -> Result<IndexResult, AppError> {
    build_index_result_with_manifest(directory, output, None, clock)
}

/// Builds an index after an optional whole-manifest Phase 3 gate.
pub fn build_index_result_with_manifest(
    directory: &Path,
    output: &Path,
    manifest_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<IndexResult, AppError> {
    if let Some(manifest_path) = manifest_path {
        let validation = crate::review_work::validate_phase(
            manifest_path,
            directory,
            crate::review_work::ValidationPhase::Writeups,
            clock,
        )?;
        if validation.get("isValid").and_then(Value::as_bool) != Some(true) {
            return Err(invalid("Review writeups are not signed off"));
        }
    }
    let (sources, artifact_count) = reviewer_sources(directory, clock)?;
    let mut records = Vec::new();
    for source in &sources {
        let metadata = &source.metadata;
        let finding = &source.finding;
        let anchor = finding
            .get("anchor")
            .ok_or_else(|| invalid("Missing anchor"))?;
        let mut paths = Vec::new();
        if let Some(locations) = finding.get("impactedLocations") {
            for location in array(Some(locations), "impactedLocations")? {
                let path = text(location.get("path"), "path")?;
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
        let mut record = json!({
            "id": finding["id"], "reviewerId": metadata["reviewerId"],
            "focusArea": metadata["focusArea"], "title": finding["title"],
            "description": finding["description"], "recommendedAction": finding["recommendedAction"],
            "anchorPath": anchor["path"], "impactedPaths": paths,
        });
        if let Some(follow_up) = finding.get("followUp") {
            record
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid index entry"))?
                .insert(
                    "followUpThreadId".to_owned(),
                    follow_up
                        .get("threadId")
                        .ok_or_else(|| invalid("Missing threadId"))?
                        .clone(),
                );
        }
        records.push(record);
    }
    let document = json!({"schemaVersion": 1, "findings": records});
    validate_index(&document)?;
    let transaction = FileTransaction::open(output, clock)?;
    transaction.write_bytes(powershell_json(&document)?.as_bytes())?;
    Ok(IndexResult {
        artifact: document,
        artifact_count,
        finding_count: sources.len(),
        output_path: output.to_path_buf(),
    })
}

/// Validates candidate identifiers against a strictly shaped finding index.
///
/// # Errors
///
/// Returns an error when a plan or index is malformed or names unknown findings.
pub fn validate_candidates(
    candidates: &Path,
    index: &Path,
    clock: &dyn Clock,
) -> Result<usize, AppError> {
    let plan = crate::workflow_plan::read(PlanKind::MergeCandidates, candidates, clock)?;
    let bytes = read_bytes(index, clock)?.ok_or_else(|| invalid("Finding index is missing"))?;
    let index = parse_json(&bytes)?;
    let destinations = validate_index(&index)?;
    let ids = destinations.keys().cloned().collect();
    validate_candidate_items(&plan, &ids)?;
    validate_candidate_destinations(&plan, &destinations)?;
    Ok(plan.items().len())
}

/// Applies the canonical candidate-to-finding identity check to one validated plan.
pub(crate) fn validate_candidate_items(plan: &Plan, ids: &HashSet<String>) -> Result<(), AppError> {
    for (cluster_index, item) in plan.items().iter().enumerate() {
        let PlanItem::Cluster(cluster) = item else {
            return Err(invalid("Invalid candidate plan"));
        };
        let unique_finding_count = cluster.finding_ids.iter().collect::<HashSet<_>>().len();
        if unique_finding_count > MAX_COMPONENT_FINDINGS {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Candidate cluster {cluster_index} contains {unique_finding_count} unique findings; candidate generation must partition oversized clusters before adjudication"
                ),
            ));
        }
        if let Some(id) = cluster.finding_ids.iter().find(|id| !ids.contains(*id)) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Candidate names unknown finding {id:?}"),
            ));
        }
    }
    Ok(())
}

/// Rejects candidate groups that cannot share one coarse publication thread.
fn validate_candidate_destinations(
    plan: &Plan,
    destinations: &HashMap<String, Option<String>>,
) -> Result<(), AppError> {
    for (cluster_index, item) in plan.items().iter().enumerate() {
        let PlanItem::Cluster(cluster) = item else {
            return Err(invalid("Invalid candidate plan"));
        };
        let Some(first_id) = cluster.finding_ids.first() else {
            return Err(invalid("Invalid empty candidate cluster"));
        };
        let expected = destinations
            .get(first_id)
            .ok_or_else(|| invalid("Candidate destination is missing"))?;
        for finding_id in cluster.finding_ids.iter().skip(1) {
            let actual = destinations
                .get(finding_id)
                .ok_or_else(|| invalid("Candidate destination is missing"))?;
            if actual != expected {
                // This is a coarse early filter over thread IDs. The merge
                // boundary validates the authoritative (threadId, commentId).
                let expected_destination = expected.as_deref().map_or_else(
                    || "a new comment".to_owned(),
                    |thread_id| format!("thread '{thread_id}'"),
                );
                let actual_destination = actual.as_deref().map_or_else(
                    || "a new comment".to_owned(),
                    |thread_id| format!("thread '{thread_id}'"),
                );
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Candidate cluster {cluster_index} mixes publication destinations: finding '{first_id}' targets {expected_destination}, while finding '{finding_id}' targets {actual_destination}"
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Checks the index envelope and entries before reading or publishing them.
fn validate_index(index: &Value) -> Result<HashMap<String, Option<String>>, AppError> {
    let fields = object(index, &["schemaVersion", "findings"])?;
    if fields.get("schemaVersion") != Some(&json!(1)) {
        return Err(invalid("Invalid index version"));
    }
    let mut destinations = HashMap::new();
    for entry in array(fields.get("findings"), "findings")? {
        let fields = object(
            entry,
            &[
                "id",
                "reviewerId",
                "focusArea",
                "title",
                "description",
                "recommendedAction",
                "anchorPath",
                "impactedPaths",
                "followUpThreadId",
            ],
        )?;
        for field in [
            "id",
            "reviewerId",
            "focusArea",
            "title",
            "description",
            "recommendedAction",
            "anchorPath",
        ] {
            text(fields.get(field), field)?;
        }
        let reviewer = text(fields.get("reviewerId"), "reviewerId")?;
        if !reviewer
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        {
            return Err(invalid("Invalid index reviewer identifier"));
        }
        if let Some(thread) = fields.get("followUpThreadId") {
            text(Some(thread), "followUpThreadId")?;
        }
        for path in array(fields.get("impactedPaths"), "impactedPaths")? {
            text(Some(path), "impactedPaths")?;
        }
        let id = text(fields.get("id"), "id")?.to_owned();
        let thread_id = fields
            .get("followUpThreadId")
            .map(|thread| text(Some(thread), "followUpThreadId").map(str::to_owned))
            .transpose()?;
        if destinations.insert(id, thread_id).is_some() {
            return Err(invalid("Duplicate finding identifier in index"));
        }
    }
    Ok(destinations)
}

/// Ignores known writer files using the directory entry observed during enumeration.
fn auxiliary_artifact_entry(entry: &fs::DirEntry) -> Result<bool, AppError> {
    let name = entry.file_name();
    let name = name.to_string_lossy();
    if !name
        .get(name.len().saturating_sub(".json.lock".len())..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".json.lock"))
        && !powershell_staging_name(&name)
        && !native_staging_name(&name)
    {
        return Ok(false);
    }
    let file_type = entry.file_type().map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot inspect artifact entry",
            error,
        )
    })?;
    // On Windows this uses the enumerated entry even if publication moved the file.
    // Preserve the existing treatment of links to regular files.
    Ok(file_type.is_file() || (file_type.is_symlink() && entry.path().is_file()))
}

/// Recognizes the sibling names used by the PowerShell atomic file writer.
fn powershell_staging_name(name: &str) -> bool {
    let Some((destination, suffix)) = name.rsplit_once('.') else {
        return false;
    };
    if !suffix.eq_ignore_ascii_case("tmp") {
        return false;
    }
    let Some((destination, guid)) = destination.rsplit_once('.') else {
        return false;
    };
    let Some(destination) = destination.strip_prefix('.') else {
        return false;
    };
    let Some((stem, extension)) = destination.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && extension.eq_ignore_ascii_case("json")
        && guid.len() == 32
        && guid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Matches the exact staging convention of the native file transaction writer.
fn native_staging_name(name: &str) -> bool {
    let Some(random) = name
        .strip_prefix(".ss-ai-transaction-")
        .and_then(|name| name.strip_suffix(".tmp"))
    else {
        return false;
    };
    random.len() == 24 && random.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Matches the filesystem provider's hidden-file filtering for directory reads.
#[cfg(windows)]
fn hidden_entry(entry: &fs::DirEntry) -> Result<bool, AppError> {
    // Windows marks hidden entries with FILE_ATTRIBUTE_HIDDEN.
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    let metadata = entry.metadata().map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot inspect directory entry",
            error,
        )
    })?;
    Ok(metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

/// Matches the filesystem provider's hidden-file filtering for directory reads.
#[cfg(not(windows))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "The Windows implementation can fail when reading file attributes"
)]
fn hidden_entry(entry: &fs::DirEntry) -> Result<bool, AppError> {
    Ok(entry.file_name().to_string_lossy().starts_with('.'))
}

/// Reads reviewer records in filename order without allowing ambiguous identities.
fn reviewer_sources(
    directory: &Path,
    clock: &dyn Clock,
) -> Result<(Vec<ReviewerSource>, usize), AppError> {
    reviewer_sources_filtered(directory, None, clock)
}

/// Reads selected reviewer records after validating every artifact and ID.
fn reviewer_sources_filtered(
    directory: &Path,
    selected_ids: Option<&HashSet<String>>,
    clock: &dyn Clock,
) -> Result<(Vec<ReviewerSource>, usize), AppError> {
    let entries = fs::read_dir(directory).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot read reviewer directory",
            error,
        )
    })?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot read reviewer directory entry",
                error,
            )
        })?;
        if hidden_entry(&entry)? {
            continue;
        }
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
            && path.is_file()
        {
            paths.push(path);
        }
    }
    paths.sort();
    if paths.is_empty() {
        return Err(invalid("No reviewer artifacts"));
    }
    let artifact_count = paths.len();
    let mut result = Vec::new();
    let mut ids = HashSet::new();
    for path in paths {
        let artifact = read_validated_artifact(&path, clock).map_err(|error| {
            fail(
                ss_ai_runtime::classification(&error),
                format!("{}: {error}", path.display()),
            )
        })?;
        let (metadata, findings) = artifact.into_reviewer_sources()?;
        for finding in findings {
            let id = text(finding.get("id"), "id")?.to_owned();
            if !ids.insert(id.clone()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!("Duplicate finding identifier '{id}' across artifacts"),
                ));
            }
            // Selection happens only after reserving the ID in the directory-wide
            // uniqueness check, so unselected bodies can be discarded without
            // weakening validation of later artifacts.
            if selected_ids.is_none_or(|selected_ids| selected_ids.contains(&id)) {
                result.push(ReviewerSource {
                    metadata: metadata.clone(),
                    finding,
                    id,
                    artifact_path: path.clone(),
                });
            }
        }
    }
    Ok((result, artifact_count))
}

/// Consolidates reviewer artifacts and their validated merge adjudication.
///
/// Unmentioned findings are carried forward. Merged findings must cover all
/// source locations and preserve any follow-up destination.
///
/// # Errors
///
/// Returns an error when input is invalid, ambiguous, or cannot be published.
pub fn consolidate(
    directory: &Path,
    candidates_path: &Path,
    plan_path: &Path,
    output: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    consolidate_with_context(directory, candidates_path, plan_path, output, None, clock)
}

/// Consolidates findings and validates follow-ups against optional capture context.
///
/// # Errors
///
/// Returns an error when input or capture context is invalid, adjudication is
/// ambiguous, or publication fails.
pub fn consolidate_with_context(
    directory: &Path,
    candidates_path: &Path,
    plan_path: &Path,
    output: &Path,
    context_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    Ok(consolidate_result_with_context(
        directory,
        candidates_path,
        plan_path,
        output,
        context_path,
        clock,
    )?
    .artifact)
}

/// Consolidates findings and reports the result from the published document.
///
/// # Errors
///
/// Returns an error when input is invalid, ambiguous, or cannot be published.
pub fn consolidate_result(
    directory: &Path,
    candidates_path: &Path,
    plan_path: &Path,
    output: &Path,
    clock: &dyn Clock,
) -> Result<ConsolidationResult, AppError> {
    consolidate_result_with_context(directory, candidates_path, plan_path, output, None, clock)
}

/// Consolidates findings with optional capture validation and reports the result.
///
/// # Errors
///
/// Returns an error when input or capture context is invalid, adjudication is
/// ambiguous, or publication fails.
pub fn consolidate_result_with_context(
    directory: &Path,
    candidates_path: &Path,
    plan_path: &Path,
    output: &Path,
    context_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<ConsolidationResult, AppError> {
    consolidate_result_with_manifest_and_context(
        directory,
        candidates_path,
        plan_path,
        output,
        None,
        context_path,
        clock,
    )
}

/// Consolidates findings after an optional whole-manifest Phase 3 gate.
pub fn consolidate_result_with_manifest(
    directory: &Path,
    candidates_path: &Path,
    plan_path: &Path,
    output: &Path,
    manifest_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<ConsolidationResult, AppError> {
    consolidate_result_with_manifest_and_context(
        directory,
        candidates_path,
        plan_path,
        output,
        manifest_path,
        None,
        clock,
    )
}

/// Consolidates findings after optional manifest and capture validation.
///
/// # Errors
///
/// Returns an error when the manifest, capture, input, or publication is invalid.
pub fn consolidate_result_with_manifest_and_context(
    directory: &Path,
    candidates_path: &Path,
    plan_path: &Path,
    output: &Path,
    manifest_path: Option<&Path>,
    context_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<ConsolidationResult, AppError> {
    if let Some(manifest_path) = manifest_path {
        let validation = crate::review_work::validate_phase(
            manifest_path,
            directory,
            crate::review_work::ValidationPhase::Writeups,
            clock,
        )?;
        if validation.get("isValid").and_then(Value::as_bool) != Some(true) {
            return Err(invalid("Review writeups are not signed off"));
        }
    }
    let transaction = FileTransaction::open(output, clock)?;
    let _plan_locks = lock_consolidation_inputs(output, candidates_path, plan_path, clock)?;
    let (sources, _) = reviewer_sources(directory, clock)?;
    let mut positions = HashMap::new();
    for (index, source) in sources.iter().enumerate() {
        positions.insert(source.id.clone(), index);
    }

    let candidates = crate::workflow_plan::read(PlanKind::MergeCandidates, candidates_path, clock)?;
    let clusters = candidates
        .items()
        .iter()
        .map(|item| {
            let PlanItem::Cluster(cluster) = item else {
                return Err(invalid("Invalid merge candidates"));
            };
            Ok(cluster)
        })
        .collect::<Result<Vec<_>, _>>()?;
    for (cluster_index, cluster) in clusters.iter().enumerate() {
        for finding_id in &cluster.finding_ids {
            if !positions.contains_key(finding_id) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Candidate cluster [{cluster_index}] names unknown finding '{finding_id}'"
                    ),
                ));
            }
        }
    }

    let plan = crate::workflow_plan::read(PlanKind::MergePlan, plan_path, clock)?;
    let mut cluster_outcomes = vec![ClusterOutcome::Unadjudicated; clusters.len()];
    let mut groups = HashMap::new();
    let mut claimed = HashSet::new();
    let mut merge_sources = Vec::new();
    let mut kept_separate_count = 0_usize;
    for item in plan.items() {
        let PlanItem::MergeOutcome(outcome) = item else {
            return Err(invalid("Invalid merge plan"));
        };
        match outcome {
            MergeOutcome::KeepSeparate(outcome) => {
                let mut candidate_ids = HashSet::new();
                for cluster_index in &outcome.cluster_indices {
                    let cluster_outcome =
                        cluster_outcomes.get(*cluster_index).ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidInput,
                                format!(
                                    "clusterIndex {cluster_index} is outside the candidate cluster count {}",
                                    clusters.len()
                                ),
                            )
                        })?;
                    if *cluster_outcome != ClusterOutcome::Unadjudicated {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            format!("Candidate cluster [{cluster_index}] has conflicting outcomes"),
                        ));
                    }
                    candidate_ids.extend(
                        clusters
                            .get(*cluster_index)
                            .ok_or_else(|| invalid("Invalid candidate cluster"))?
                            .finding_ids
                            .iter()
                            .map(String::as_str),
                    );
                }
                let outcome_ids = outcome
                    .finding_ids
                    .iter()
                    .map(String::as_str)
                    .collect::<HashSet<_>>();
                let missing = candidate_ids
                    .difference(&outcome_ids)
                    .copied()
                    .collect::<Vec<_>>();
                let extra = outcome_ids
                    .difference(&candidate_ids)
                    .copied()
                    .collect::<Vec<_>>();
                if !missing.is_empty() || !extra.is_empty() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!(
                            "Keep-separate findingIds do not match claimed clusterIndices {:?}: missing finding IDs {missing:?}, extra finding IDs {extra:?}",
                            outcome.cluster_indices
                        ),
                    ));
                }
                for cluster_index in &outcome.cluster_indices {
                    let cluster_outcome = cluster_outcomes
                        .get_mut(*cluster_index)
                        .ok_or_else(|| invalid("Invalid cluster outcome state"))?;
                    *cluster_outcome = ClusterOutcome::KeptSeparate;
                }
                kept_separate_count = kept_separate_count
                    .checked_add(1)
                    .ok_or_else(|| invalid("Keep-separate count overflow"))?;
            }
            MergeOutcome::Merge(merge) => {
                validate_merge_candidate_support(merge, &clusters, &cluster_outcomes)?;
                let mut first = usize::MAX;
                let mut replacements = Vec::new();
                for id in &merge.source_finding_ids {
                    let position = resolve_merge_source(id, &positions, &mut claimed)?;
                    first = first.min(position);
                    replacements.push(
                        &sources
                            .get(position)
                            .ok_or_else(|| invalid("Missing merge source"))?
                            .finding,
                    );
                }
                let path = Path::new(&merge.finding_path);
                let path = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    plan_path
                        .parent()
                        .ok_or_else(|| invalid("Merge plan requires a parent"))?
                        .join(path)
                };
                let mut content = read_content(&path, clock)?;
                validate_merge(&mut content, &replacements)?;
                let origin = if replacements
                    .iter()
                    .any(|finding| finding.get("origin") == Some(&json!("synthesis")))
                {
                    "synthesis"
                } else {
                    "reviewer"
                };
                for cluster_index in &merge.cluster_indices {
                    let outcome = cluster_outcomes
                        .get_mut(*cluster_index)
                        .ok_or_else(|| invalid("Invalid cluster outcome state"))?;
                    *outcome = ClusterOutcome::Merged;
                }
                groups.insert(first, (content, origin, merge.source_finding_ids.clone()));
                merge_sources.push(merge.source_finding_ids.clone());
            }
        }
    }

    for (cluster_index, cluster) in clusters.iter().enumerate() {
        if cluster_outcomes.get(cluster_index) != Some(&ClusterOutcome::KeptSeparate) {
            continue;
        }
        for source_finding_ids in &merge_sources {
            let overlaps: Vec<_> = cluster
                .finding_ids
                .iter()
                .filter(|finding_id| source_finding_ids.contains(finding_id))
                .collect();
            if overlaps.len() > 1 {
                let overlaps = overlaps
                    .into_iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Keep-separate candidate cluster [{cluster_index}] conflicts with merge overlapping finding IDs: {overlaps}"
                    ),
                ));
            }
        }
    }

    let missing: Vec<_> = cluster_outcomes
        .iter()
        .enumerate()
        .filter_map(|(index, outcome)| (*outcome == ClusterOutcome::Unadjudicated).then_some(index))
        .collect();
    if !missing.is_empty() {
        let details = missing
            .iter()
            .filter_map(|index| {
                clusters
                    .get(*index)
                    .map(|cluster| format!("[{index}] ({})", cluster.finding_ids.join(", ")))
            })
            .collect::<Vec<_>>()
            .join("; ");
        let message = format!(
            "Phase 3 merge adjudication is incomplete: {} of {} candidate cluster(s) have no recorded outcome in merge-plan.json. Unadjudicated clusters: {details}. For an independent outcome, including a compatible keep-separate decision whose cluster shares only one finding with an existing merge, append it with ss-ai workflow plan-append --kind mergePlan. For a new merge extending one existing merge, update that entry with --replace-index. For a new merge bridging multiple existing merges, initialize a fresh merge plan with ss-ai workflow plan-initialize --kind mergePlan at a new path, append the reconciled outcomes, and re-run ss-ai workflow consolidate-findings with --plan-path pointing to the fresh plan. Otherwise, re-run ss-ai workflow consolidate-findings with the completed current plan.",
            missing.len(),
            clusters.len()
        );
        return Err(IncompleteMergeAdjudication::caused_by(
            fail(ss_ai_runtime::ErrorKind::InvalidInput, message).into_std_error(),
        )
        .into());
    }
    let mut artifact = ValidatedArtifact::new(
        json!({"schemaVersion":1,"kind":"consolidated","findings":[],"removed":[]}),
    )?;
    for (position, source) in sources.iter().enumerate() {
        let finding = &source.finding;
        let source_id = &source.id;
        let record = if let Some((content, origin, ids)) = groups.remove(&position) {
            Some((content, origin.to_owned(), ids))
        } else if !claimed.contains(source_id) {
            let mut content = finding.clone();
            let fields = content
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid finding"))?;
            for name in ["schemaVersion", "id", "origin", "sourceFindingIds"] {
                fields.remove(name);
            }
            Some((
                validated_content(content)?,
                text(finding.get("origin"), "origin")?.to_owned(),
                vec![source_id.to_owned()],
            ))
        } else {
            None
        };
        if let Some((mut content, origin, ids)) = record {
            normalize_content(&mut content.0)?;
            artifact.append(content, &origin, &ids)?;
        }
    }
    let findings = artifact.findings()?;
    if let Some(context_path) = context_path {
        let context = ss_ai_review_context::read_capture(context_path, clock)?;
        for finding in findings {
            validate_follow_up(finding, &context)?;
        }
    }
    let finding_count = findings.len();
    let merged_count = findings
        .iter()
        .filter(|finding| {
            finding
                .get("sourceFindingIds")
                .and_then(Value::as_array)
                .is_some_and(|ids| ids.len() > 1)
        })
        .count();
    artifact.publish(&transaction)?;
    Ok(ConsolidationResult {
        artifact: artifact.into_value(),
        finding_count,
        candidate_cluster_count: clusters.len(),
        kept_separate_count,
        merged_count,
        carried_over_count: finding_count
            .checked_sub(merged_count)
            .ok_or_else(|| invalid("Invalid consolidation count"))?,
        output_path: output.to_path_buf(),
    })
}

/// Ingests independent adjudicator drafts and buffers unresolved components.
///
/// Every draft remains bound to its sibling immutable assignment. Validated
/// drafts from bounded components are published to the merge plan only when no
/// finding appears in another draft; oversized components and overlaps remain
/// in a structured reconciliation manifest for coordinator-only work.
///
/// # Errors
///
/// Returns an error for invalid authority, malformed drafts, plan conflicts,
/// or atomic publication failures.
pub fn ingest_adjudicator_drafts(
    candidates_path: &Path,
    plan_path: &Path,
    pending_reconciliation_path: &Path,
    draft_paths: &[PathBuf],
    allow_reconciled: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if draft_paths.is_empty() {
        return Err(invalid(
            "Adjudicator draft ingestion requires at least one draft",
        ));
    }
    let candidates_path = fs::canonicalize(candidates_path)?;
    let pending_transaction = FileTransaction::open(pending_reconciliation_path, clock)?;
    let mut pending = read_pending_reconciliation(&pending_transaction, &candidates_path)?;
    let mut unique_drafts = HashSet::new();
    let mut validated = Vec::new();
    let mut reconciled_components = HashSet::new();
    for draft_path in draft_paths {
        let draft_path = fs::canonicalize(draft_path)?;
        if !unique_drafts.insert(draft_path.clone()) {
            return Err(invalid("Adjudicator draft paths must be unique"));
        }
        let assignment_path = draft_path
            .parent()
            .ok_or_else(|| invalid("Adjudicator draft requires a parent directory"))?
            .join("assignment.json");
        let bytes = read_bytes(&draft_path, clock)?
            .ok_or_else(|| invalid("Adjudicator draft is missing"))?;
        let draft: MergeClusterOutcomeFile = serde_json::from_slice(&bytes)
            .map_err(|error| invalid(&format!("Invalid adjudicator draft: {error}")))?;
        let receipt = if allow_reconciled {
            validate_reconciled_merge_cluster_outcome(&draft, &draft_path, clock)?
        } else {
            validate_merge_cluster_outcome(&draft, &draft_path, clock)?
        };
        if fs::canonicalize(&draft.merge_candidates_path)? != candidates_path {
            return Err(invalid(
                "Adjudicator draft names a different candidate plan",
            ));
        }
        let plan_items =
            crate::workflow_plan::prepare_merge_outcomes(&draft.outcomes, &draft_path)?;
        let outcomes_sha256 = bytes_hash(&canonical_json_bytes(&serde_json::to_value(
            &draft.outcomes,
        )?)?);
        let reconciled = if allow_reconciled {
            let reconciled = reconciled_component_authority(
                &assignment_path,
                &draft.cluster_indices,
                &outcomes_sha256,
                &candidates_path,
                &pending,
                clock,
            )?;
            if !reconciled_components.insert(reconciled.component_id.clone()) {
                return Err(invalid("Only one reconciled draft may resolve a component"));
            }
            Some(reconciled)
        } else {
            None
        };
        let authority = if let Some(reconciled) = &reconciled {
            &reconciled.authority
        } else {
            &worker_input::adjudication_outcome_authority(
                &assignment_path,
                &candidates_path,
                &draft.cluster_indices,
                clock,
            )?
        };
        validate_adjudicator_merge_destinations(&draft, authority, &draft_path, clock)?;
        let finding_ids = receipt.finding_id_set;
        if reconciled
            .as_ref()
            .is_some_and(|reconciled| reconciled.replayed)
            && !merge_plan_contains_items(plan_path, &plan_items, clock)?
        {
            return Err(invalid(
                "Reconciled outcomes are not all present in the committed merge plan",
            ));
        }
        let (authority, reconciled) = if let Some(reconciled) = reconciled {
            (
                reconciled.authority,
                Some((
                    reconciled.component_id,
                    reconciled.assignment_paths,
                    reconciled.cluster_indices,
                    reconciled.outcomes_sha256,
                    reconciled.replayed,
                )),
            )
        } else {
            (
                worker_input::adjudication_outcome_authority(
                    &assignment_path,
                    &candidates_path,
                    &draft.cluster_indices,
                    clock,
                )?,
                None,
            )
        };
        validated.push((
            draft_path,
            assignment_path,
            draft,
            authority,
            finding_ids,
            plan_items,
            reconciled,
        ));
    }

    let mut finding_owners = HashMap::<String, Vec<usize>>::new();
    for (position, (_, _, _, _, finding_ids, _, _)) in validated.iter().enumerate() {
        for finding_id in finding_ids {
            finding_owners
                .entry(finding_id.clone())
                .or_default()
                .push(position);
        }
    }
    let overlap_positions: HashSet<_> = finding_owners
        .values()
        .filter(|owners| owners.len() > 1)
        .flatten()
        .copied()
        .collect();
    let mut auto_ingest = Vec::new();
    let mut newly_buffered = Vec::new();
    for (
        position,
        (draft_path, assignment_path, draft, authority, finding_ids, items, reconciled_receipt),
    ) in validated.iter().enumerate()
    {
        let replayed = reconciled_receipt
            .as_ref()
            .is_some_and(|(_, _, _, _, replayed)| *replayed);
        if replayed {
            continue;
        }
        if reconciled_receipt.is_some()
            || (!authority.requires_coordinator_reconciliation
                && !overlap_positions.contains(&position)
                && !buffered_finding_overlap(
                    assignment_path,
                    finding_ids,
                    &pending.buffered_drafts,
                )?)
        {
            auto_ingest.push(items.clone());
            continue;
        }
        newly_buffered.push(BufferedDraftEntry {
            assignment_path: assignment_path.to_string_lossy().into_owned(),
            draft_path: draft_path.to_string_lossy().into_owned(),
            component_id: authority.component_id.clone(),
            cluster_indices: draft.cluster_indices.clone(),
            finding_ids: finding_ids.iter().cloned().collect(),
            requires_coordinator_reconciliation: authority.requires_coordinator_reconciliation,
            cross_draft_finding_overlap: overlap_positions.contains(&position),
        });
    }
    let auto_ingested_count = crate::workflow_plan::append_many_items(
        PlanKind::MergePlan,
        plan_path,
        &auto_ingest,
        clock,
    )?;
    if !reconciled_components.is_empty() {
        pending
            .buffered_drafts
            .retain(|entry| !reconciled_components.contains(&entry.component_id));
    }
    for (_, _, _, _, _, _, reconciled) in &validated {
        let Some((component_id, assignment_paths, cluster_indices, outcomes_sha256, replayed)) =
            reconciled
        else {
            continue;
        };
        if *replayed {
            continue;
        }
        pending
            .reconciled_components
            .push(ReconciledComponentReceipt {
                component_id: component_id.clone(),
                assignment_paths: assignment_paths.iter().cloned().collect(),
                cluster_indices: cluster_indices.iter().copied().collect(),
                outcomes_sha256: outcomes_sha256.clone(),
            });
    }
    for entry in newly_buffered {
        if !pending
            .buffered_drafts
            .iter()
            .any(|existing| existing.assignment_path == entry.assignment_path)
        {
            pending.buffered_drafts.push(entry);
        }
    }
    let pending_count = pending.buffered_drafts.len();
    let pending_record = PendingReconciliationFile {
        schema_version: 1,
        kind: PendingReconciliationKind::AdjudicatorDraftReconciliation,
        merge_candidates_path: candidates_path.to_string_lossy().into_owned(),
        buffered_drafts: pending.buffered_drafts,
        reconciled_components: pending.reconciled_components,
    };
    pending_transaction.write_bytes(&serde_json::to_vec_pretty(&pending_record)?)?;
    Ok(json!({
        "autoIngestedCount": auto_ingested_count,
        "bufferedConflictCount": pending_count,
        "pendingCount": pending_count,
        "pendingReconciliationPath": std::path::absolute(
            pending_reconciliation_path
        )?.to_string_lossy()
    }))
}

/// Reads buffered drafts without replacing entries from previous batches.
fn read_pending_reconciliation(
    transaction: &FileTransaction<'_>,
    candidates_path: &Path,
) -> Result<PendingReconciliation, AppError> {
    let Some(bytes) = transaction.read_bytes()? else {
        return Ok(PendingReconciliation {
            buffered_drafts: Vec::new(),
            reconciled_components: Vec::new(),
        });
    };
    let file: PendingReconciliationFile = serde_json::from_slice(&bytes)?;
    if file.schema_version != 1
        || file.kind != PendingReconciliationKind::AdjudicatorDraftReconciliation
        || file.merge_candidates_path != candidates_path.to_string_lossy()
    {
        return Err(invalid(
            "Pending adjudicator reconciliation does not match the candidate plan",
        ));
    }
    Ok(PendingReconciliation {
        buffered_drafts: file.buffered_drafts,
        reconciled_components: file.reconciled_components,
    })
}

/// Expands one pending component's immutable assignments for coordinator reconciliation.
fn reconciled_component_authority(
    assignment_path: &Path,
    cluster_indices: &[usize],
    outcomes_sha256: &str,
    candidates_path: &Path,
    pending: &PendingReconciliation,
    clock: &dyn Clock,
) -> Result<ReconciledComponent, AppError> {
    let assignment_path = fs::canonicalize(assignment_path)?;
    let own = pending.buffered_drafts.iter().find(|entry| {
        fs::canonicalize(&entry.assignment_path).is_ok_and(|path| path == assignment_path)
    });
    let receipt = if own.is_none() {
        let mut matches = pending.reconciled_components.iter().filter(|receipt| {
            receipt
                .assignment_paths
                .iter()
                .any(|path| fs::canonicalize(path).is_ok_and(|path| path == assignment_path))
        });
        let receipt = matches
            .next()
            .ok_or_else(|| invalid("Reconciled draft is not present in pending reconciliation"))?;
        if matches.next().is_some() {
            return Err(invalid(
                "Reconciled assignment belongs to multiple completed receipts",
            ));
        }
        Some(receipt)
    } else {
        None
    };
    let component_id = own
        .map(|entry| entry.component_id.as_str())
        .or_else(|| receipt.map(|receipt| receipt.component_id.as_str()))
        .ok_or_else(|| invalid("Reconciled draft lacks a component identity"))?;
    let authoritative_clusters =
        worker_input::authoritative_component_clusters(candidates_path, component_id, clock)?;
    let supplied_clusters = cluster_indices.iter().copied().collect::<BTreeSet<_>>();
    if supplied_clusters != authoritative_clusters {
        return Err(invalid(
            "Reconciled draft must cover the complete candidate component",
        ));
    }
    if let Some(receipt) = receipt {
        let recorded_clusters = receipt
            .cluster_indices
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();
        if recorded_clusters != authoritative_clusters {
            return Err(invalid(
                "Completed reconciliation cluster set is inconsistent with the candidate plan",
            ));
        }
        if receipt.outcomes_sha256 != outcomes_sha256 {
            return Err(invalid(
                "Reconciled draft outcomes do not match the completed receipt",
            ));
        }
        let assignment_paths = receipt
            .assignment_paths
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        if !assignment_paths
            .iter()
            .any(|path| fs::canonicalize(path).is_ok_and(|path| path == assignment_path))
        {
            return Err(invalid(
                "Reconciled assignment is absent from the completed receipt",
            ));
        }
        let (authority, recorded_paths) = reconciled_component_from_assignments(
            &assignment_paths,
            &recorded_clusters,
            component_id,
            candidates_path,
            clock,
        )?;
        return Ok(ReconciledComponent {
            authority,
            component_id: component_id.to_owned(),
            assignment_paths: recorded_paths,
            cluster_indices: recorded_clusters,
            outcomes_sha256: outcomes_sha256.to_owned(),
            replayed: true,
        });
    }
    let own = own.ok_or_else(|| invalid("Pending draft authority is missing"))?;
    let component_id = own.component_id.clone();
    let assignment_paths = pending
        .buffered_drafts
        .iter()
        .filter(|entry| entry.component_id == component_id)
        .map(|entry| {
            fs::canonicalize(&entry.assignment_path)
                .ok()
                .map(|path| path.to_string_lossy().into_owned())
                .ok_or_else(|| invalid("Pending draft has an invalid assignment path"))
        })
        .collect::<Result<BTreeSet<_>, AppError>>()?;
    if pending
        .reconciled_components
        .iter()
        .any(|receipt| receipt.component_id == component_id)
    {
        return Err(invalid("Component is both pending and already reconciled"));
    }
    let (authority, recorded_paths) = reconciled_component_from_assignments(
        &assignment_paths,
        &supplied_clusters,
        &component_id,
        candidates_path,
        clock,
    )?;
    if !recorded_paths.contains(&assignment_path.to_string_lossy().into_owned()) {
        return Err(invalid(
            "Pending component assignment authority is inconsistent",
        ));
    }
    Ok(ReconciledComponent {
        authority,
        component_id,
        assignment_paths: recorded_paths,
        cluster_indices: authoritative_clusters,
        outcomes_sha256: outcomes_sha256.to_owned(),
        replayed: false,
    })
}

/// Reconstructs merged authority from every assignment recorded for a component.
fn reconciled_component_from_assignments(
    assignment_paths: &BTreeSet<String>,
    complete_clusters: &BTreeSet<usize>,
    component_id: &str,
    candidates_path: &Path,
    clock: &dyn Clock,
) -> Result<(worker_input::AdjudicationOutcomeAuthority, BTreeSet<String>), AppError> {
    let mut authorized_clusters = BTreeSet::new();
    let mut finding_artifact_paths = BTreeMap::new();
    let mut canonical_paths = BTreeSet::new();
    for assignment_path in assignment_paths {
        let assignment_path = fs::canonicalize(assignment_path)?;
        canonical_paths.insert(assignment_path.to_string_lossy().into_owned());
        let pending_clusters = assignment_cluster_indices(&assignment_path, clock)?;
        let authority = worker_input::adjudication_outcome_authority(
            &assignment_path,
            candidates_path,
            &pending_clusters,
            clock,
        )?;
        if authority.component_id != component_id {
            return Err(invalid(
                "Pending assignments disagree on component identity",
            ));
        }
        authorized_clusters.extend(pending_clusters);
        finding_artifact_paths.extend(authority.finding_artifact_paths);
    }
    if authorized_clusters != *complete_clusters {
        return Err(invalid(
            "Reconciled assignments do not cover the complete candidate component",
        ));
    }
    Ok((
        worker_input::AdjudicationOutcomeAuthority {
            component_id: component_id.to_owned(),
            requires_coordinator_reconciliation: true,
            finding_artifact_paths,
        },
        canonical_paths,
    ))
}

/// Reads the exact scalar cluster authorization from an immutable assignment.
fn assignment_cluster_indices(
    assignment_path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<usize>, AppError> {
    let bytes = read_bytes(assignment_path, clock)?
        .ok_or_else(|| invalid("Reconciled assignment is missing"))?;
    worker_input::assignment_cluster_indices(&bytes)
}

/// Checks that every canonical outcome from an exact retry is already committed.
fn merge_plan_contains_items(
    plan_path: &Path,
    expected: &[PlanItem],
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let plan = crate::workflow_plan::read(PlanKind::MergePlan, plan_path, clock)?;
    Ok(expected
        .iter()
        .all(|expected| plan.items().iter().any(|actual| actual == expected)))
}

fn buffered_finding_overlap(
    assignment_path: &Path,
    finding_ids: &BTreeSet<String>,
    buffered: &[BufferedDraftEntry],
) -> Result<bool, AppError> {
    let assignment_path = fs::canonicalize(assignment_path)?;
    for entry in buffered {
        if fs::canonicalize(&entry.assignment_path)? == assignment_path {
            continue;
        }
        let overlaps = entry.finding_ids.iter().any(|id| finding_ids.contains(id));
        if overlaps {
            return Ok(true);
        }
    }
    Ok(false)
}

fn validate_adjudicator_merge_destinations(
    draft: &MergeClusterOutcomeFile,
    authority: &worker_input::AdjudicationOutcomeAuthority,
    draft_path: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    for outcome in &draft.outcomes {
        let MergeOutcome::Merge(merge) = outcome else {
            continue;
        };
        let source_findings = merge
            .source_finding_ids
            .iter()
            .map(|finding_id| {
                let artifact_path = authority
                    .finding_artifact_paths
                    .get(finding_id)
                    .ok_or_else(|| {
                        invalid("Merge source is absent from the immutable assignment")
                    })?;
                let artifact: ReviewerArtifactFindingProjection = serde_json::from_slice(
                    &read_bytes(Path::new(artifact_path), clock)?
                        .ok_or_else(|| invalid("Authorized reviewer artifact is missing"))?,
                )?;
                validate_artifact(&serde_json::to_value(&artifact)?)?;
                artifact
                    .findings
                    .into_iter()
                    .find(|finding| finding.id == *finding_id)
                    .map(|finding| serde_json::to_value(finding).map_err(AppError::from))
                    .transpose()?
                    .ok_or_else(|| invalid("Authorized reviewer finding is missing"))
            })
            .collect::<Result<Vec<_>, AppError>>()?;
        let base = draft_path
            .parent()
            .ok_or_else(|| invalid("Adjudicator draft requires a parent"))?;
        let finding_path = Path::new(&merge.finding_path);
        let finding_path = if finding_path.is_absolute() {
            finding_path.to_path_buf()
        } else {
            base.join(finding_path)
        };
        let mut content = read_content(&finding_path, clock)?;
        let references = source_findings.iter().collect::<Vec<_>>();
        validate_merge(&mut content, &references)?;
    }
    Ok(())
}

/// Ensures one merge is supported by a connected set of claimed candidates.
fn validate_merge_candidate_support(
    merge: &Merge,
    clusters: &[&Cluster],
    cluster_outcomes: &[ClusterOutcome],
) -> Result<(), AppError> {
    for cluster_index in &merge.cluster_indices {
        if cluster_outcomes.get(*cluster_index) == Some(&ClusterOutcome::KeptSeparate) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Candidate cluster [{cluster_index}] has conflicting outcomes"),
            ));
        }
    }
    validate_merge_candidate_sources(merge, clusters)
}

/// Ensures a merge has the cluster contribution and connectivity consolidation requires.
pub(crate) fn validate_merge_candidate_sources(
    merge: &Merge,
    clusters: &[&Cluster],
) -> Result<(), AppError> {
    let source_indices = merge
        .source_finding_ids
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect::<HashMap<_, _>>();
    let mut found_sources = vec![false; merge.source_finding_ids.len()];
    let mut clusters_for_source = vec![Vec::new(); merge.source_finding_ids.len()];
    let mut sources_for_cluster = Vec::with_capacity(merge.cluster_indices.len());
    let mut contribution_counts = Vec::with_capacity(merge.cluster_indices.len());
    for cluster_index in &merge.cluster_indices {
        let cluster = clusters.get(*cluster_index).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "clusterIndex {cluster_index} is outside the candidate cluster count {}",
                    clusters.len()
                ),
            )
        })?;
        let mut cluster_sources = Vec::new();
        for finding_id in &cluster.finding_ids {
            if let Some(source_index) = source_indices.get(finding_id.as_str()) {
                let source_index = *source_index;
                *found_sources
                    .get_mut(source_index)
                    .ok_or_else(|| invalid("Invalid merge source index"))? = true;
                clusters_for_source
                    .get_mut(source_index)
                    .ok_or_else(|| invalid("Invalid merge source index"))?
                    .push(sources_for_cluster.len());
                cluster_sources.push(source_index);
            }
        }
        contribution_counts.push(cluster_sources.len());
        sources_for_cluster.push(cluster_sources);
    }
    if let Some((source_index, _)) = found_sources.iter().enumerate().find(|(_, found)| !**found) {
        let finding_id = merge
            .source_finding_ids
            .get(source_index)
            .ok_or_else(|| invalid("Invalid merge source index"))?;
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Merge source '{finding_id}' is not in claimed clusterIndices {:?}",
                merge.cluster_indices
            ),
        ));
    }
    for (cluster_position, cluster_index) in merge.cluster_indices.iter().enumerate() {
        let contribution_count = contribution_counts
            .get(cluster_position)
            .ok_or_else(|| invalid("Invalid claimed cluster contribution"))?;
        if *contribution_count < 2 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Candidate cluster [{cluster_index}] contributes {contribution_count} source findings to the merge; every claimed cluster must contribute at least 2 sourceFindingIds"
                ),
            ));
        }
    }

    let mut visited_sources = vec![false; merge.source_finding_ids.len()];
    let mut visited_clusters = vec![false; merge.cluster_indices.len()];
    *visited_sources
        .get_mut(0)
        .ok_or_else(|| invalid("Merge requires at least two source findings"))? = true;
    let mut pending = VecDeque::from([0_usize]);
    while let Some(source_index) = pending.pop_front() {
        for cluster_index in clusters_for_source
            .get(source_index)
            .ok_or_else(|| invalid("Invalid merge source index"))?
        {
            let cluster_index = *cluster_index;
            let visited = visited_clusters
                .get_mut(cluster_index)
                .ok_or_else(|| invalid("Invalid claimed cluster index"))?;
            if *visited {
                continue;
            }
            *visited = true;
            for candidate in sources_for_cluster
                .get(cluster_index)
                .ok_or_else(|| invalid("Invalid claimed cluster index"))?
            {
                let candidate = *candidate;
                let visited = visited_sources
                    .get_mut(candidate)
                    .ok_or_else(|| invalid("Invalid merge source index"))?;
                if !*visited {
                    *visited = true;
                    pending.push_back(candidate);
                }
            }
        }
    }
    if visited_sources.iter().any(|visited| !visited) {
        let disconnected = merge
            .source_finding_ids
            .iter()
            .zip(visited_sources)
            .filter_map(|(id, visited)| (!visited).then_some(id.as_str()))
            .collect::<Vec<_>>();
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Merge sourceFindingIds are disconnected across claimed clusterIndices {:?}; unreachable sourceFindingIds: {disconnected:?}",
                merge.cluster_indices
            ),
        ));
    }
    Ok(())
}

/// Acquires shared sibling locks on `merge-candidates.json` and `merge-plan.json`
/// in canonical path order and holds them through publication of `output`.
///
/// Writers updating either plan acquire that plan's exclusive sibling lock; holding
/// shared locks on both inputs prevents a concurrent plan update from interleaving
/// between reading `candidates_path` and reading `plan_path`, preserving the
/// invariant that completeness validation and publication observe one consistent
/// pair of plan versions.
fn lock_consolidation_inputs(
    output: &Path,
    candidates_path: &Path,
    plan_path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<ResourceLock>, AppError> {
    let mut paths = vec![candidates_path, plan_path];
    paths.sort();
    paths.dedup();
    let mut locks = Vec::with_capacity(paths.len());
    for path in paths {
        if path == output || !path.is_absolute() || !path.parent().is_some_and(Path::exists) {
            continue;
        }
        locks.push(ResourceLock::open_existing_parent(
            path,
            LockMode::Shared,
            clock,
        )?);
    }
    Ok(locks)
}

/// Resolves merge references against a single source snapshot.
fn resolve_merge_source(
    id: &str,
    positions: &HashMap<String, usize>,
    claimed: &mut HashSet<String>,
) -> Result<usize, AppError> {
    let position = *positions.get(id).ok_or_else(|| {
        UnknownMergeSource::caused_by(
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Merge references unknown finding '{id}'"),
            )
            .into_std_error(),
        )
    })?;
    if !claimed.insert(id.to_owned()) {
        return Err(ConflictingMergeSource::caused_by(
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Finding '{id}' appears in multiple merges"),
            )
            .into_std_error(),
        )
        .into());
    }
    Ok(position)
}

/// Prevents a merge from discarding positions or changing a reply destination.
fn validate_merge(content: &mut ValidatedContent, sources: &[&Value]) -> Result<(), AppError> {
    let covering = coverage(&content.0)?;
    for source in sources {
        for required in coverage(source)? {
            if !covering
                .iter()
                .any(|candidate| location_covers(candidate, &required))
            {
                let path = text(required.get("path"), "path")?;
                let location = match required.get("startLine").and_then(Value::as_i64) {
                    Some(start) => {
                        let end = required.get("endLine").and_then(Value::as_i64);
                        match end.filter(|end| *end != start) {
                            Some(end) => format!("{path}:{start}-{end}"),
                            None => format!("{path}:{start}"),
                        }
                    }
                    None => path.to_owned(),
                };
                let id = text(source.get("id"), "id")?;
                let side = required
                    .get("side")
                    .and_then(Value::as_str)
                    .map(|side| format!(" (side '{side}')"))
                    .unwrap_or_default();
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Merged finding does not cover location '{location}'{side} from finding '{id}'"
                    ),
                ));
            }
        }
    }
    validate_publication_destination(content, sources, "Merged finding")?;
    Ok(())
}

/// Resolves one finding's exact publication destination.
fn publication_destination(finding: &Value) -> Result<PublicationDestination<'_>, AppError> {
    let Some(follow_up) = finding.get("followUp") else {
        return Ok(PublicationDestination::NewComment);
    };
    Ok(PublicationDestination::ExistingThread {
        thread_id: text(follow_up.get("threadId"), "threadId")?,
        comment_id: text(follow_up.get("commentId"), "commentId")?,
    })
}

/// Enforces one exact publication destination and inherits a shared reply.
fn validate_publication_destination(
    content: &mut ValidatedContent,
    sources: &[&Value],
    subject: &str,
) -> Result<(), AppError> {
    let Some((first, remaining)) = sources.split_first() else {
        return Err(invalid("Publication destination requires a source finding"));
    };
    let expected = publication_destination(first)?;
    let first_id = text(first.get("id"), "id")?;
    for source in remaining {
        let actual = publication_destination(source)?;
        if actual == expected {
            continue;
        }
        let source_id = text(source.get("id"), "id")?;
        return Err(match (expected, actual) {
            (
                PublicationDestination::ExistingThread {
                    thread_id: expected_thread,
                    comment_id: expected_comment,
                },
                PublicationDestination::ExistingThread {
                    thread_id: actual_thread,
                    comment_id: actual_comment,
                },
            ) => fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Cannot combine findings with different follow-up destinations: finding '{first_id}' targets thread '{expected_thread}' (comment '{expected_comment}') while finding '{source_id}' targets thread '{actual_thread}' (comment '{actual_comment}')"
                ),
            ),
            _ => fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Cannot combine findings with different publication destinations: finding '{first_id}' targets {} while finding '{source_id}' targets {}",
                    publication_destination_description(expected),
                    publication_destination_description(actual)
                ),
            ),
        });
    }

    match expected {
        PublicationDestination::NewComment => {
            if content.0.get("followUp").is_some() {
                return Err(invalid(&format!(
                    "{subject} cannot add a follow-up destination when source findings target a new comment"
                )));
            }
        }
        PublicationDestination::ExistingThread { .. } => {
            if content.0.get("followUp").is_some()
                && publication_destination(&content.0)? != expected
            {
                return Err(invalid(&format!("{subject} changes follow-up destination")));
            }
            let follow_up = first
                .get("followUp")
                .ok_or_else(|| invalid("Missing homogeneous source follow-up"))?
                .clone();
            content
                .0
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid finding content"))?
                .insert("followUp".to_owned(), follow_up);
        }
    }
    Ok(())
}

/// Describes a destination in a validation diagnostic.
fn publication_destination_description(destination: PublicationDestination<'_>) -> String {
    match destination {
        PublicationDestination::NewComment => "a new comment".to_owned(),
        PublicationDestination::ExistingThread {
            thread_id,
            comment_id,
        } => format!("thread '{thread_id}' (comment '{comment_id}')"),
    }
}

/// Produces comparable canonical positions from a finding.
fn coverage(finding: &Value) -> Result<Vec<Value>, AppError> {
    let mut result = Vec::new();
    let mut anchor = finding
        .get("anchor")
        .ok_or_else(|| invalid("Missing anchor"))?
        .clone();
    normalize_location(&mut anchor)?;
    result.push(anchor);
    if let Some(locations) = finding.get("impactedLocations") {
        for location in array(Some(locations), "impactedLocations")? {
            let mut location = location.clone();
            normalize_location(&mut location)?;
            result.push(location);
        }
    }
    Ok(result)
}

/// Whole-file locations cover the file; line ranges must contain the same side.
fn location_covers(candidate: &Value, required: &Value) -> bool {
    if candidate.get("path") != required.get("path") {
        return false;
    }
    match (
        candidate.get("startLine").and_then(Value::as_i64),
        required.get("startLine").and_then(Value::as_i64),
    ) {
        (None, _) => true,
        (Some(start), Some(required_start)) => {
            candidate.get("side") == required.get("side")
                && start <= required_start
                && candidate.get("endLine").and_then(Value::as_i64)
                    >= required.get("endLine").and_then(Value::as_i64)
        }
        _ => false,
    }
}

/// Replaces authored content without changing identity or provenance.
///
/// # Errors
///
/// Returns an error if any request is invalid or a finding is missing.
pub fn update(
    path: &Path,
    updates: &[(String, PathBuf)],
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let mut seen = HashSet::new();
    let mut contents = Vec::new();
    for (id, source) in updates {
        if !seen.insert(id) {
            return Err(invalid("Duplicate update identifier"));
        }
        contents.push(read_content(source, clock)?);
    }
    let transaction = FileTransaction::open_existing_parent(path, clock)?;
    let bytes = transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Finding artifact is missing"))?;
    let mut artifact = parse_artifact(&bytes, path)?;
    for ((id, _), content) in updates.iter().zip(contents) {
        artifact.update(id, content)?;
    }
    artifact.publish(&transaction)
}

/// Moves findings into immutable removal history in one transaction.
///
/// # Errors
///
/// Returns an error if any request is invalid or a finding is missing.
pub fn remove(
    path: &Path,
    removals: &[(String, String)],
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let mut seen = HashSet::new();
    if removals
        .iter()
        .any(|(id, reason)| id.trim().is_empty() || reason.trim().is_empty() || !seen.insert(id))
    {
        return Err(invalid("Invalid or repeated removal"));
    }
    let transaction = FileTransaction::open_existing_parent(path, clock)?;
    let bytes = transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Finding artifact is missing"))?;
    let text = remove_from_bytes(&bytes, path, removals, clock)?;
    transaction.write_bytes(text.as_bytes())
}

/// Applies removals to a serialized artifact using the supplied clock and
/// returns the revalidated canonical JSON representation.
fn remove_from_bytes(
    bytes: &[u8],
    path: &Path,
    removals: &[(String, String)],
    clock: &dyn Clock,
) -> Result<String, AppError> {
    // Match .NET's round-trip UTC timestamp representation in removal history.
    let removed_utc = format!("{:.7}", clock.now());
    let mut artifact = parse_artifact(bytes, path)?;
    for (id, reason) in removals {
        artifact.remove(id, reason, &removed_utc)?;
    }
    serialize_artifact(&artifact.0)
}

/// Binds journal writeups to one already-validated reviewer artifact.
///
/// # Errors
///
/// Returns an error when artifact receipts, paths, or materialized findings do
/// not match the validated journal.
pub(crate) fn validate_queue_artifact(
    queue: &Value,
    artifact: &Value,
    artifact_path: &Path,
) -> Result<(), AppError> {
    if artifact.get("kind") != Some(&json!("reviewer")) {
        return Err(invalid("Writeups require a reviewer artifact"));
    }
    let reviewer = text(artifact.get("reviewerId"), "reviewerId")?;
    let writeup_prefix = format!("{reviewer}-W");
    let expected_path = artifact_path
        .to_str()
        .ok_or_else(|| invalid("Artifact path is not Unicode"))?;
    for receipt in array(queue.get("batchReceipts"), "batchReceipts")? {
        if receipt.get("artifactPath").and_then(Value::as_str) != Some(expected_path) {
            return Err(invalid("Journal batch receipt names another artifact"));
        }
    }
    let pending = array(queue.get("pendingWriteups"), "pendingWriteups")?;
    if pending.iter().any(|entry| {
        !entry
            .get("writeupId")
            .and_then(Value::as_str)
            .is_some_and(|id| id.starts_with(&writeup_prefix))
    }) {
        return Err(invalid(
            "Journal writeup belongs to another reviewer artifact",
        ));
    }
    let pending_by_id: HashMap<_, _> = pending
        .iter()
        .map(|entry| (entry.get("writeupId").and_then(Value::as_str), entry))
        .collect();
    let findings: HashSet<_> = array(artifact.get("findings"), "findings")?
        .iter()
        .chain(
            artifact
                .get("removed")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|entry| entry.get("finding")),
        )
        .filter_map(|finding| finding.get("id").and_then(Value::as_str))
        .collect();
    let receipts = array(artifact.get("writeupReceipts"), "writeupReceipts")?;
    let mut by_writeup = HashMap::new();
    for receipt in receipts {
        let writeup_id = text(receipt.get("writeupId"), "writeupId")?;
        if !pending_by_id.contains_key(&Some(writeup_id))
            || by_writeup
                .insert(writeup_id, text(receipt.get("findingId"), "findingId")?)
                .is_some()
        {
            return Err(invalid("Artifact receipt is not journal-owned"));
        }
    }
    for entry in pending {
        if entry["status"] == "materialized" {
            let writeup_id = text(entry.get("writeupId"), "writeupId")?;
            let finding_id = text(entry.get("findingId"), "findingId")?;
            if by_writeup.get(writeup_id).copied() != Some(finding_id)
                || !findings.contains(finding_id)
            {
                return Err(invalid("Materialized writeup is missing from the artifact"));
            }
        }
    }
    Ok(())
}

/// Avoids recursively acquiring a sibling lock through equivalent paths.
pub(crate) fn same_lock(path: &Path, queue_path: &Path) -> bool {
    let lock_identity = |path: &Path| {
        Some((
            fs::canonicalize(path.parent()?).ok()?,
            path.file_name()?.to_owned(),
        ))
    };
    path == queue_path
        || lock_identity(path)
            .zip(lock_identity(queue_path))
            .is_some_and(|(artifact, queue)| artifact == queue)
}

/// Reuses an operation's validated artifact and memoizes disk-loaded artifacts.
struct ArtifactValidationCache<'a> {
    /// Artifact already validated while the caller retains its transaction.
    locked: Option<(&'a Path, &'a Value)>,
    /// Distinct canonical paths loaded during one journal validation.
    loaded: HashMap<PathBuf, Value>,
}

impl<'a> ArtifactValidationCache<'a> {
    /// Creates a cache for the optional artifact owned by the current operation.
    fn new(locked: Option<(&'a Path, &'a Value)>) -> Self {
        Self {
            locked,
            loaded: HashMap::new(),
        }
    }

    /// Returns the locked artifact or one validated disk snapshot per path.
    fn artifact(&mut self, path: &Path, clock: &dyn Clock) -> Result<&Value, AppError> {
        let canonical = fs::canonicalize(path).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                format!("Cannot resolve finding artifact '{}'", path.display()),
                error,
            )
        })?;
        if let Some((locked_path, artifact)) = self.locked {
            let same_path = same_lock(path, locked_path)
                || fs::canonicalize(locked_path).map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::Io,
                        format!(
                            "Cannot resolve locked finding artifact '{}'",
                            locked_path.display()
                        ),
                        error,
                    )
                })? == canonical;
            if same_path {
                return Ok(artifact);
            }
        }

        match self.loaded.entry(canonical) {
            Entry::Occupied(entry) => Ok(entry.into_mut()),
            Entry::Vacant(entry) => Ok(entry.insert(read_artifact(path, clock)?)),
        }
    }
}

/// Validates the journal schema and every persisted batch receipt.
pub(crate) fn validate_queue(
    queue: &Value,
    require_complete: bool,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    validate_queue_with_artifact(queue, require_complete, None, clock)
}

/// Validates a journal while reusing an artifact held by the caller.
pub(crate) fn validate_queue_with_artifact(
    queue: &Value,
    require_complete: bool,
    locked_artifact: Option<(&Path, &Value)>,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let mut artifacts = ArtifactValidationCache::new(locked_artifact);
    validate_queue_cached(queue, require_complete, &mut artifacts, clock)
}

/// Enforces the per-shard Phase 2B signoff at Phase 2C entry.
pub(crate) fn require_detection_complete(queue: &Value) -> Result<(), AppError> {
    if queue.get("detectionStatus") != Some(&json!("complete")) {
        return Err(invalid("Reviewer detection is not complete"));
    }
    Ok(())
}

/// Checks journal invariants using the per-call artifact cache.
fn validate_queue_cached(
    queue: &Value,
    require_complete: bool,
    artifacts: &mut ArtifactValidationCache<'_>,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let fields = object(
        queue,
        &[
            "schemaVersion",
            "kind",
            "items",
            "inProgress",
            "completedGroupIds",
            "assignedGroupIds",
            "assessments",
            "failure",
            "batchReceipts",
            "pendingWriteups",
            "repairWriteupIds",
            "detectionStatus",
        ],
    )?;
    let items = array(fields.get("items"), "items")?;
    let in_progress = fields
        .get("inProgress")
        .ok_or_else(|| invalid("Missing in-progress group"))?;
    if fields.get("schemaVersion") != Some(&json!(7))
        || fields.get("kind") != Some(&json!("fileGroups"))
    {
        return Err(invalid("Invalid file-group journal"));
    }
    if let Some(failure) = fields.get("failure").filter(|value| !value.is_null()) {
        text(Some(failure), "failure")?;
    }
    if !matches!(
        fields.get("detectionStatus").and_then(Value::as_str),
        Some("open" | "complete")
    ) {
        return Err(invalid("Invalid detection status"));
    }
    if require_complete
        && (!items.is_empty()
            || !in_progress.is_null()
            || fields.get("failure").is_some_and(|value| !value.is_null()))
    {
        return Err(invalid("File-group journal is not complete"));
    }
    let mut completed = HashSet::new();
    let mut assigned = HashSet::new();
    for group in array(fields.get("assignedGroupIds"), "assignedGroupIds")? {
        let id = text(Some(group), "groupId")?;
        schema_id(id)?;
        if !assigned.insert(id.to_owned()) {
            return Err(invalid("Duplicate assigned group identifier"));
        }
    }
    if assigned.is_empty() {
        return Err(invalid("Journal requires assigned groups"));
    }
    for group in array(fields.get("completedGroupIds"), "completedGroupIds")? {
        let id = text(Some(group), "groupId")?;
        schema_id(id)?;
        if !assigned.contains(id) || !completed.insert(id.to_owned()) {
            return Err(invalid("Duplicate completed group identifier"));
        }
    }
    let mut all_groups = completed.clone();
    for group in items
        .iter()
        .chain((!in_progress.is_null()).then_some(in_progress))
    {
        let group = object(group, &["groupId", "files"])?;
        let id = text(group.get("groupId"), "groupId")?;
        schema_id(id)?;
        if !assigned.contains(id) || !all_groups.insert(id.to_owned()) {
            return Err(invalid("Duplicate journal group"));
        }
        let files = array(group.get("files"), "files")?;
        if files.is_empty() {
            return Err(invalid("Journal group has no files"));
        }
        for file in files {
            let file = object(file, &["path", "sizeBytes", "change"])?;
            text(file.get("path"), "path")?;
            if file.get("sizeBytes").and_then(Value::as_u64).is_none()
                || !matches!(
                    file.get("change").and_then(Value::as_str),
                    Some("new" | "modified" | "deleted")
                )
            {
                return Err(invalid("Invalid journal file"));
            }
        }
    }
    if assigned != all_groups {
        return Err(invalid("Journal groups differ from assigned groups"));
    }
    if fields.get("detectionStatus") == Some(&json!("complete"))
        && (completed != assigned
            || !items.is_empty()
            || !in_progress.is_null()
            || fields
                .get("failure")
                .is_some_and(|failure| !failure.is_null()))
    {
        return Err(invalid("Completed detection has unfinished journal work"));
    }
    let mut assessed = HashSet::new();
    for assessment in array(fields.get("assessments"), "assessments")? {
        let path = validate_assessment(assessment)?;
        if !assessed.insert(path) {
            return Err(invalid("Duplicate assessment path"));
        }
    }
    let receipts = array(fields.get("batchReceipts"), "batchReceipts")?;
    let receipt_writeups = validate_receipts(receipts, &completed, artifacts, clock)?;
    let pending = array(fields.get("pendingWriteups"), "pendingWriteups")?;
    if require_complete && fields.get("detectionStatus") != Some(&json!("complete")) {
        return Err(invalid("File-group journal detection is not complete"));
    }
    if require_complete
        && pending
            .iter()
            .any(|entry| entry.get("status").and_then(Value::as_str) == Some("pending"))
    {
        return Err(invalid("Completed artifact retains pending writeups"));
    }
    let repairs = array(fields.get("repairWriteupIds"), "repairWriteupIds")?;
    let mut repair_ids = HashSet::new();
    for id in repairs {
        let id = text(Some(id), "repair writeup ID")?;
        schema_id(id)?;
        if !repair_ids.insert(id.to_owned()) {
            return Err(invalid("Duplicate repair writeup identifier"));
        }
    }
    let mut pending_ids = HashSet::new();
    let mut materialized_findings = HashSet::new();
    let mut pending_by_id: HashMap<String, (&str, &str, Option<&str>)> = HashMap::new();
    for entry in pending {
        let entry = object(
            entry,
            &[
                "writeupId",
                "groupId",
                "assessment",
                "status",
                "findingId",
                "originalAssessmentSha256",
            ],
        )?;
        let id = text(entry.get("writeupId"), "writeupId")?;
        schema_id(id)?;
        let group = text(entry.get("groupId"), "groupId")?;
        schema_id(group)?;
        text(entry.get("assessment"), "assessment")?;
        if !completed.contains(group) || !pending_ids.insert(id.to_owned()) {
            return Err(invalid("Invalid pending writeup reference"));
        }
        let status = text(entry.get("status"), "status")?;
        let original_assessment_sha256 = entry.get("originalAssessmentSha256");
        if repair_ids.contains(id) {
            uppercase_hash(text(
                original_assessment_sha256,
                "originalAssessmentSha256",
            )?)?;
        } else if original_assessment_sha256.is_some() {
            return Err(invalid(
                "Batch writeups cannot name an original assessment hash",
            ));
        }
        let finding_id = match status {
            "pending" => {
                if !entry.get("findingId").is_some_and(Value::is_null) {
                    return Err(invalid("Pending writeup cannot name a finding"));
                }
                None
            }
            "materialized" => {
                let finding_id = text(entry.get("findingId"), "findingId")?;
                if !materialized_findings.insert(finding_id.to_owned()) {
                    return Err(invalid("Multiple writeups name the same finding"));
                }
                Some(finding_id)
            }
            _ => return Err(invalid("Invalid pending writeup status")),
        };
        pending_by_id.insert(id.to_owned(), (group, status, finding_id));
    }
    let expected_ids: HashSet<_> = receipt_writeups
        .iter()
        .flat_map(|(_, (_, ids))| ids.iter().cloned())
        .collect();
    if expected_ids.iter().any(|id| repair_ids.contains(id)) {
        return Err(invalid(
            "A writeup cannot be both batch-owned and repair-owned",
        ));
    }
    let expected_ids: HashSet<_> = expected_ids
        .into_iter()
        .chain(repair_ids.iter().cloned())
        .collect();
    if expected_ids != pending_ids {
        return Err(invalid(
            "Batch receipts and repairs must map one-to-one to pending writeups",
        ));
    }
    let mut writeup_groups = HashMap::new();
    for (receipt_group, (_, ids)) in &receipt_writeups {
        for id in ids {
            if writeup_groups
                .insert(id.clone(), receipt_group.clone())
                .is_some()
            {
                return Err(invalid("Writeup identifier has multiple batch receipts"));
            }
        }
    }
    if let Some((path, _)) = receipt_writeups.values().next() {
        let artifact = artifacts.artifact(Path::new(path), clock)?;
        if artifact.get("kind") != Some(&json!("reviewer")) {
            return Err(invalid("Pending writeups require a reviewer artifact"));
        }
        let artifacts: HashSet<_> = array(artifact.get("findings"), "findings")?
            .iter()
            .chain(
                artifact
                    .get("removed")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry.get("finding")),
            )
            .filter_map(|finding| finding.get("id").and_then(Value::as_str))
            .collect();
        let receipts = array(artifact.get("writeupReceipts"), "writeupReceipts")?;
        let mut receipt_findings = HashMap::new();
        for receipt in receipts {
            let writeup_id = text(receipt.get("writeupId"), "writeupId")?;
            let (pending_group, pending_status, pending_finding) = pending_by_id
                .get(writeup_id)
                .ok_or_else(|| invalid("Artifact receipt names an unknown writeup"))?;
            let receipt_finding = text(receipt.get("findingId"), "findingId")?;
            if *pending_status == "materialized" && pending_finding != &Some(receipt_finding) {
                return Err(invalid("Materialized writeup has a different receipt"));
            }
            if !artifacts.contains(receipt_finding) {
                return Err(invalid("Writeup receipt names a missing finding"));
            }
            if let Some(receipt_group) = writeup_groups.get(writeup_id)
                && receipt_group != pending_group
            {
                return Err(invalid("Writeup receipt has a different group"));
            }
            if !writeup_groups.contains_key(writeup_id)
                && !(repair_ids.contains(writeup_id) && completed.contains(*pending_group))
            {
                return Err(invalid("Artifact receipt is not journal-owned"));
            }
            receipt_findings.insert(writeup_id.to_owned(), receipt_finding.to_owned());
        }
        for (id, (_, status, finding_id)) in &pending_by_id {
            if *status == "materialized"
                && receipt_findings.get(id).map(String::as_str) != *finding_id
            {
                return Err(invalid(
                    "Materialized writeup is missing its artifact receipt",
                ));
            }
        }
    }
    if require_complete
        && pending_by_id
            .values()
            .any(|(_, status, _)| *status != "materialized")
    {
        return Err(invalid("File-group journal has pending writeups"));
    }
    Ok(())
}

/// Checks receipt references against completed groups and persisted findings.
fn validate_receipts(
    receipts: &[Value],
    completed: &HashSet<String>,
    artifacts: &mut ArtifactValidationCache<'_>,
    clock: &dyn Clock,
) -> Result<HashMap<String, (String, HashSet<String>)>, AppError> {
    let mut receipt_groups = HashSet::new();
    let mut writeups: HashMap<String, (String, HashSet<String>)> = HashMap::new();
    let mut expected_artifact_path: Option<String> = None;
    for receipt in receipts {
        let receipt = object(
            receipt,
            &[
                "groupId",
                "sha256",
                "artifactPath",
                "findingIds",
                "writeupIds",
            ],
        )?;
        let group = text(receipt.get("groupId"), "groupId")?;
        schema_id(group)?;
        uppercase_hash(text(receipt.get("sha256"), "sha256")?)?;
        if !completed.contains(group) || !receipt_groups.insert(group.to_owned()) {
            return Err(invalid("Invalid batch receipt group"));
        }
        let artifact_path = text(receipt.get("artifactPath"), "artifactPath")?;
        if !Path::new(artifact_path).is_absolute() {
            return Err(invalid("Batch receipt artifact path must be absolute"));
        }
        if expected_artifact_path
            .as_ref()
            .is_some_and(|path| path != artifact_path)
        {
            return Err(invalid("Batch receipts name different reviewer artifacts"));
        }
        expected_artifact_path = Some(artifact_path.to_owned());
        let artifact = artifacts.artifact(Path::new(artifact_path), clock)?;
        if artifact.get("kind") != Some(&json!("reviewer")) {
            return Err(invalid("Batch receipt requires a reviewer artifact"));
        }
        let mut persisted = HashSet::new();
        for finding in array(artifact.get("findings"), "findings")? {
            persisted.insert(text(finding.get("id"), "id")?.to_owned());
        }
        if let Some(removed) = artifact.get("removed") {
            for entry in array(Some(removed), "removed")? {
                persisted.insert(
                    text(
                        entry.get("finding").and_then(|finding| finding.get("id")),
                        "id",
                    )?
                    .to_owned(),
                );
            }
        }
        let mut receipt_ids = HashSet::new();
        for finding in array(receipt.get("findingIds"), "findingIds")? {
            let id = text(Some(finding), "findingId")?;
            if !receipt_ids.insert(id) || !persisted.contains(id) {
                return Err(invalid("Batch receipt names missing or duplicate finding"));
            }
        }
        let mut ids = HashSet::new();
        for id in array(receipt.get("writeupIds"), "writeupIds")? {
            let id = text(Some(id), "writeupId")?;
            schema_id(id)?;
            if !ids.insert(id.to_owned()) {
                return Err(invalid("Batch receipt repeats a writeup identifier"));
            }
        }
        writeups.insert(group.to_owned(), (artifact_path.to_owned(), ids));
    }
    Ok(writeups)
}

/// Validates a file-group schema identifier.
fn schema_id(id: &str) -> Result<(), AppError> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        return Err(invalid("Invalid journal identifier"));
    }
    Ok(())
}

/// Validates a journal's uppercase SHA-256 representation.
fn uppercase_hash(hash: &str) -> Result<(), AppError> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
    {
        return Err(invalid("Invalid journal hash"));
    }
    Ok(())
}

/// Validates an artifact and renders its canonical JSON form.
fn serialize_artifact(value: &Value) -> Result<String, AppError> {
    validate_artifact(value)?;
    powershell_json(value)
}

/// Ensures every published artifact is valid before atomic replacement.
fn publish(transaction: &FileTransaction<'_>, value: &Value) -> Result<(), AppError> {
    let text = serialize_artifact(value)?;
    transaction.write_bytes(text.as_bytes())
}

/// Publishes a journal only after its schema and receipt references validate.
fn publish_queue_value(transaction: &FileTransaction<'_>, value: &Value) -> Result<(), AppError> {
    transaction.write_bytes(powershell_json(value)?.as_bytes())
}

/// Reads authored finding content and applies its canonical stored form.
fn read_content(path: &Path, clock: &dyn Clock) -> Result<ValidatedContent, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Finding content '{}' is missing", path.display()),
        )
    })?;
    let context = |error: AppError| -> AppError {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Finding content '{}': {error}", path.display()),
            error,
        )
        .into()
    };
    let value = parse_json(&bytes).map_err(context)?;
    let mut value = validated_content(value).map_err(context)?;
    normalize_content(&mut value.0).map_err(context)?;
    Ok(value)
}

/// Establishes the authored-content boundary before adding tool-owned fields.
fn validated_content(value: Value) -> Result<ValidatedContent, AppError> {
    validate_content(&value, false)?;
    Ok(ValidatedContent(value))
}

/// Constructs the tool-owned portion without trusting author-supplied identity.
fn make_record(
    content: ValidatedContent,
    id: &str,
    origin: &str,
    source_ids: &[String],
) -> Result<Value, AppError> {
    let Value::Object(mut record) = content.0 else {
        return Err(invalid("Invalid finding content"));
    };
    record.insert("schemaVersion".into(), json!(1));
    record.insert("id".into(), json!(id));
    record.insert("sourceFindingIds".into(), json!(source_ids));
    record.insert("origin".into(), json!(origin));
    let record = Value::Object(record);
    validate_record(&record)?;
    Ok(record)
}

/// Adds a finding identifier to validation errors from persisted evidence.
fn validate_stored_record(value: &Value) -> Result<(), AppError> {
    validate_record(value).map_err(|error| {
        let subject = value
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map_or_else(
                || "Finding with missing or invalid identifier".to_owned(),
                |id| format!("Finding '{id}'"),
            );
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("{subject}: {error}"),
        )
    })
}

/// Validates the tool-owned fields and authored content of a stored finding.
fn validate_record(value: &Value) -> Result<(), AppError> {
    validate_content(value, true)?;
    if value.get("schemaVersion") != Some(&json!(1)) {
        return Err(invalid("Invalid finding version"));
    }
    text(value.get("id"), "id")?;
    if !matches!(
        text(value.get("origin"), "origin")?,
        "reviewer" | "synthesis"
    ) {
        return Err(invalid("Invalid finding origin"));
    }
    for id in array(value.get("sourceFindingIds"), "sourceFindingIds")? {
        text(Some(id), "sourceFindingIds")?;
    }
    Ok(())
}

/// Checks known fields, prose, locations and follow-up identifiers.
fn validate_content(value: &Value, record: bool) -> Result<(), AppError> {
    // Tracker title limits motivate the bound; UTF-16 units match the
    // provider's string-length convention.
    const TITLE_LIMIT: usize = 255;
    let allowed = [
        "schemaVersion",
        "id",
        "sourceFindingIds",
        "origin",
        "title",
        "description",
        "reasoning",
        "consequence",
        "recommendedAction",
        "references",
        "impactedLocations",
        "anchor",
        "followUp",
    ];
    let fields = object(value, &allowed)?;
    if !record {
        // Provenance is assigned by the operation, not by authored finding data.
        if let Some(name) = ["schemaVersion", "id", "sourceFindingIds", "origin"]
            .iter()
            .find(|name| fields.contains_key(**name))
        {
            return Err(invalid(&format!(
                "Finding sets '{name}', which the tooling assigns"
            )));
        }
    }
    for name in [
        "title",
        "description",
        "reasoning",
        "consequence",
        "recommendedAction",
    ] {
        let prose = text(fields.get(name), name)?;
        if let Some(control) = prose
            .chars()
            .find(|c| (*c as u32) < 32 && (name == "title" || !matches!(c, '\t' | '\n')))
        {
            return Err(invalid(&format!(
                "Finding '{name}' contains C0 control character U+{:04X}",
                control as u32
            )));
        }
        let length = prose.encode_utf16().count();
        if name == "title" && length > TITLE_LIMIT {
            return Err(invalid(&format!(
                "The finding reports a title of {length} UTF-16 code units; a title holds at most {TITLE_LIMIT} UTF-16 code units"
            )));
        }
    }
    location(
        fields
            .get("anchor")
            .ok_or_else(|| invalid("Missing anchor"))?,
        true,
    )?;
    if let Some(references) = fields.get("references") {
        for reference in array(Some(references), "references")? {
            let reference = object(reference, &["text", "url"])?;
            text(reference.get("text"), "reference text")?;
            if let Some(url) = reference.get("url") {
                text(Some(url), "reference url")?;
            }
        }
    }
    if let Some(locations) = fields.get("impactedLocations") {
        for entry in array(Some(locations), "impactedLocations")? {
            location(entry, false)?;
        }
    }
    if let Some(follow_up) = fields.get("followUp") {
        let follow_up = object(follow_up, &["threadId", "commentId"])?;
        text(follow_up.get("threadId"), "threadId")?;
        text(follow_up.get("commentId"), "commentId")?;
    }
    Ok(())
}

/// Validates a repository-relative anchor or impacted location.
fn location(value: &Value, anchor: bool) -> Result<(), AppError> {
    let fields = object(
        value,
        if anchor {
            &["kind", "path", "startLine", "endLine", "side"]
        } else {
            &["path", "startLine", "endLine", "side"]
        },
    )?;
    canonical_path(text(fields.get("path"), "path")?)?;
    let kind = if anchor {
        text(fields.get("kind"), "kind")?
    } else {
        "location"
    };
    if anchor && !matches!(kind, "line" | "file") {
        return Err(invalid("Invalid anchor kind"));
    }
    let start = fields
        .get("startLine")
        .map(|v| {
            v.as_i64()
                .filter(|n| *n > 0 && *n <= i64::from(i32::MAX))
                .ok_or_else(|| invalid("Invalid start line"))
        })
        .transpose()?;
    let end = fields
        .get("endLine")
        .map(|v| {
            v.as_i64()
                .filter(|n| *n > 0 && *n <= i64::from(i32::MAX))
                .ok_or_else(|| invalid("Invalid end line"))
        })
        .transpose()?;
    if (kind == "line" && start.is_none())
        || (kind == "file" && (start.is_some() || end.is_some() || fields.contains_key("side")))
        || (start.is_none() && (end.is_some() || fields.contains_key("side")))
        || matches!((start, end), (Some(a), Some(b)) if b < a)
    {
        return Err(invalid("Invalid finding line range"));
    }
    if let Some(side) = fields.get("side")
        && !matches!(side.as_str(), Some("left" | "right"))
    {
        return Err(invalid("Invalid diff side"));
    }
    Ok(())
}

/// Normalizes repository paths and supplies the stored line defaults.
fn normalize_content(value: &mut Value) -> Result<(), AppError> {
    let value = value
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid finding"))?;
    for name in ["references", "impactedLocations"] {
        value.entry(name).or_insert_with(|| json!([]));
    }
    normalize_location(
        value
            .get_mut("anchor")
            .ok_or_else(|| invalid("Missing anchor"))?,
    )?;
    for location in value
        .get_mut("impactedLocations")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("Invalid locations"))?
    {
        normalize_location(location)?;
    }
    Ok(())
}

/// Normalizes a single location after validation.
fn normalize_location(value: &mut Value) -> Result<(), AppError> {
    let value = value
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid location"))?;
    let path = canonical_path(text(value.get("path"), "path")?)?;
    value.insert("path".into(), json!(path));
    if let Some(start) = value.get("startLine").cloned() {
        value.entry("endLine").or_insert(start);
        value.entry("side").or_insert_with(|| json!("right"));
    }
    Ok(())
}

/// Produces the path spelling shared by all finding consumers.
fn canonical_path(path: &str) -> Result<String, AppError> {
    if path.starts_with('/')
        || path.contains('\\')
        || path.as_bytes().get(1) == Some(&b':')
            && path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
    {
        return Err(invalid("Finding path must be repository-relative"));
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            ".." => return Err(invalid("Finding path escapes repository")),
            "" | "." => {}
            _ => parts.push(part),
        }
    }
    if parts.is_empty() {
        return Err(invalid("Finding path is empty"));
    }
    Ok(parts.join("/"))
}

/// Checks a reviewer's identifier before it can become a filename.
fn reviewer_id(id: &str) -> Result<(), AppError> {
    if id.trim().is_empty() || id.contains("..") || id.chars().any(|c| "\\/:*?\"<>|".contains(c)) {
        return Err(invalid("Invalid reviewer identifier"));
    }
    Ok(())
}

/// Checks object shape without silently ignoring unrecognized fields.
fn object<'a>(value: &'a Value, allowed: &[&str]) -> Result<&'a Map<String, Value>, AppError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("Expected object"))?;
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Unknown field '{key}'"),
        ));
    }
    Ok(object)
}

/// Serializes JSON with object keys sorted recursively.
fn canonical_json_bytes(value: &Value) -> Result<Vec<u8>, AppError> {
    serde_json::to_vec(&canonical_json(value)).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot serialize canonical JSON",
            error,
        )
        .into()
    })
}

/// Rebuilds JSON in deterministic key order while preserving array order.
fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.iter().map(canonical_json).collect()),
        Value::Object(object) => {
            let mut entries: Vec<_> = object.iter().collect();
            entries.sort_unstable_by_key(|(key, _)| *key);
            let mut sorted = Map::new();
            for (key, value) in entries {
                sorted.insert(key.clone(), canonical_json(value));
            }
            Value::Object(sorted)
        }
        value => value.clone(),
    }
}

/// Requires an explicit JSON array.
fn array<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a Vec<Value>, AppError> {
    value.and_then(Value::as_array).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Expected array '{name}'"),
        )
    })
}

/// Requires non-whitespace text without coercion.
fn text<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a str, AppError> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Expected non-empty string '{name}'"),
            )
        })
}

/// Classifies invalid input consistently with the runtime.
fn invalid(message: &str) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod artifact_tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "The tests use fixed JSON fixture shapes"
    )]

    use std::collections::{HashMap, HashSet};
    use std::path::Path;

    use serde_json::{Value, json, to_string, to_vec};
    use ss_ai_runtime::classification;

    use super::{
        ValidatedArtifact, make_record, parse_artifact, resolve_merge_source, validate_artifact,
        validated_content,
    };

    /// Supplies authored content without adding defaults to the persisted input.
    fn content(title: &str) -> Value {
        json!({
            "title": title, "description": "Details", "reasoning": "Why",
            "consequence": "Impact", "recommendedAction": "Fix",
            "anchor": {"kind":"line", "path":"src/./file.rs", "startLine":1}
        })
    }

    #[test]
    fn operations_preserve_provenance_history_and_wire_order() {
        let value = json!({
            "schemaVersion": 3, "kind": "reviewer", "reviewerId": "reviewer name",
            "focusArea": "focus", "findings": [],
            "writeupReceipts": []
        });
        let serialized = to_string(&value).unwrap();
        let mut artifact = parse_artifact(serialized.as_bytes(), Path::new("source.json")).unwrap();
        assert_eq!(to_string(&artifact.0).unwrap(), serialized);

        let original = validated_content(content("Original")).unwrap();
        let id = artifact
            .append(original, "synthesis", &["source".into()])
            .unwrap();
        assert!(!id.trim().is_empty());
        let replacement = validated_content(content("Replacement")).unwrap();
        artifact.update(&id, replacement).unwrap();
        let (_, records) = artifact.reviewer_sources().unwrap();
        assert_eq!(records[0]["id"], id);
        assert_eq!(records[0]["origin"], "synthesis");
        assert_eq!(records[0]["sourceFindingIds"], json!(["source"]));
        assert_eq!(records[0]["title"], "Replacement");
        let expected = json!({
            "schemaVersion":1, "id":id, "sourceFindingIds":["source"],
            "origin":"synthesis", "title":"Replacement", "description":"Details",
            "reasoning":"Why", "consequence":"Impact", "recommendedAction":"Fix",
            "anchor":{"kind":"line", "path":"src/./file.rs", "startLine":1}
        });
        assert_eq!(records[0], expected);
        artifact.remove(&id, "not applicable", "timestamp").unwrap();
        let second_id = artifact
            .append(
                validated_content(content("Original")).unwrap(),
                "reviewer",
                &[],
            )
            .unwrap();
        assert!(!second_id.trim().is_empty());
        assert_ne!(second_id, id);
        let third_id = artifact
            .append(
                validated_content(content("Original")).unwrap(),
                "reviewer",
                &[],
            )
            .unwrap();
        assert!(!third_id.trim().is_empty());
        let artifact = artifact.into_value();
        assert_eq!(artifact["removed"][0]["finding"]["id"], id);
        assert_eq!(artifact["findings"][0]["anchor"]["path"], "src/./file.rs");
        validate_artifact(&artifact).unwrap();
    }

    #[test]
    fn parsing_retains_the_original_json_error_and_classification() {
        let Err(error) = parse_artifact(b"{", Path::new("source.json")) else {
            panic!("malformed JSON was accepted");
        };
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn malformed_artifact_shape_keeps_its_classified_validation_cause() {
        let value = json!({"schemaVersion":2,"kind":"consolidated","findings":[]});
        let bytes = to_vec(&value).unwrap();
        let Err(error) = parse_artifact(&bytes, Path::new("source.json")) else {
            panic!("malformed artifact was accepted");
        };
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn merge_reference_failures_distinguish_missing_and_conflicting_sources() {
        let positions = HashMap::from([("g1-1".to_owned(), 0)]);
        let mut claimed = HashSet::new();
        let error = resolve_merge_source("missing", &positions, &mut claimed).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        assert!(claimed.is_empty());

        assert_eq!(
            resolve_merge_source("g1-1", &positions, &mut claimed).unwrap(),
            0
        );
        let error = resolve_merge_source("g1-1", &positions, &mut claimed).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn missing_update_target_is_typed_without_changing_the_artifact() {
        let value = json!({
            "schemaVersion":1, "kind":"consolidated", "findings":[]
        });
        let mut artifact = ValidatedArtifact::new(value.clone()).unwrap();
        let content = validated_content(content("Replacement")).unwrap();
        let error = artifact.update("F1", content).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        assert_eq!(artifact.into_value(), value);
    }

    #[test]
    fn removed_identifiers_can_exhaust_the_ordinal_space() {
        // This protects the internal ordinal overflow contract, not a public ID format.
        let content = validated_content(content("Original")).unwrap();
        let mut artifact = ValidatedArtifact::new(json!({
            "schemaVersion":1, "kind":"consolidated", "findings":[], "removed":[]
        }))
        .unwrap();
        let historical = make_record(content, "F2147483647", "reviewer", &[]).unwrap();
        artifact.0["removed"] = json!([{
            "finding":historical, "reason":"historical", "removedUtc":"timestamp"
        }]);
        let artifact = ValidatedArtifact::new(artifact.into_value()).unwrap();
        let error = artifact.next_id().unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn removal_history_preserves_clock_instant() {
        /// Supplies a fixed removal moment without reading wall-clock time.
        struct FixedClock;

        impl ss_ai_runtime::Clock for FixedClock {
            fn now(&self) -> jiff::Timestamp {
                "2024-05-06T07:08:09Z".parse().unwrap()
            }

            fn wait(&self, _duration: std::time::Duration) -> Result<(), ohno::AppError> {
                Err(ss_ai_runtime::fail(
                    ss_ai_runtime::ErrorKind::Contention,
                    "Unexpected wait",
                ))
            }
        }

        let mut artifact = ValidatedArtifact::new(json!({
            "schemaVersion": 3,
            "kind": "reviewer",
            "reviewerId": "g1",
            "focusArea": "correctness",
            "findings": [],
            "writeupReceipts": []
        }))
        .unwrap();
        let finding = validated_content(content("Problem")).unwrap();
        let id = artifact.append(finding, "reviewer", &[]).unwrap();
        let initial = super::serialize_artifact(&artifact.into_value()).unwrap();
        let clock = FixedClock;
        let updated = super::remove_from_bytes(
            initial.as_bytes(),
            Path::new("reviewer.json"),
            &[(id.clone(), "Not applicable".into())],
            &clock,
        )
        .unwrap();
        let round_tripped = parse_artifact(updated.as_bytes(), Path::new("reviewer.json"))
            .unwrap()
            .into_value();
        assert_eq!(round_tripped["removed"][0]["finding"]["id"], id);
        let removed_at: jiff::Timestamp = round_tripped["removed"][0]["removedUtc"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(removed_at, ss_ai_runtime::Clock::now(&clock));
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod staging_tests {
    use std::fs;

    use tempfile::Builder;

    use super::{auxiliary_artifact_entry, native_staging_name, powershell_staging_name};

    #[test]
    fn moved_staging_files_remain_ignored_after_enumeration() {
        let directory = Builder::new()
            .prefix("ss-ai-staging-entry-test-")
            .tempdir()
            .unwrap();
        for name in [
            ".reviewer.json.0123456789abcdef0123456789abcdef.tmp",
            ".ss-ai-transaction-aB1234567890abcdefgh1234.tmp",
        ] {
            let path = directory.path().join(name);
            fs::write(&path, "partial").unwrap();
            let entry = fs::read_dir(directory.path())
                .unwrap()
                .next()
                .unwrap()
                .unwrap();
            fs::remove_file(path).unwrap();
            assert!(auxiliary_artifact_entry(&entry).unwrap());
        }

        let path = directory
            .path()
            .join(".ss-ai-transaction-aB1234567890abcdefgh1234.tmp");
        #[expect(
            clippy::create_dir,
            reason = "A directory must not be treated as staging"
        )]
        fs::create_dir(&path).unwrap();
        let entry = fs::read_dir(directory.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert!(!auxiliary_artifact_entry(&entry).unwrap());
    }

    #[test]
    fn only_powershell_json_staging_names_match() {
        assert!(powershell_staging_name(
            ".reviewer.json.0123456789abcdef0123456789ABCDEF.tmp"
        ));
        assert!(powershell_staging_name(
            ".reviewer.JSON.0123456789abcdef0123456789abcdef.TMP"
        ));
        for name in [
            "reviewer.json.0123456789abcdef0123456789abcdef.tmp",
            ".json.0123456789abcdef0123456789abcdef.tmp",
            ".reviewer.txt.0123456789abcdef0123456789abcdef.tmp",
            ".reviewer.json.0123456789abcdef0123456789abcdeg.tmp",
            ".reviewer.json.0123456789abcdef0123456789abcde.tmp",
            ".reviewer.json.0123456789abcdef0123456789abcdef.tmp.bak",
            ".tmp123456",
        ] {
            assert!(!powershell_staging_name(name), "{name}");
        }
    }

    #[test]
    fn only_native_transaction_staging_names_match() {
        assert!(native_staging_name(
            ".ss-ai-transaction-aB1234567890abcdefgh1234.tmp"
        ));
        for name in [
            ".ss-ai-transaction-aB1234567890abcdefgh123.tmp",
            ".ss-ai-transaction-aB1234567890abcdefgh12345.tmp",
            ".ss-ai-transaction-aB1234567890abcdefghi-34.tmp",
            ".ss-ai-transaction-aB1234567890abcdefgh1234.tmp.bak",
            ".ss-ai-transaction-aB1234567890abcdefgh1234.TMP",
            ".tmp123456",
        ] {
            assert!(!native_staging_name(name), "{name}");
        }
    }
}
