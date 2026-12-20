//! Strict agent-authored inputs exchanged between workflow phases.
#![allow(
    clippy::exhaustive_enums,
    clippy::exhaustive_structs,
    reason = "Transient workflow records define closed versioned input schemas"
)]

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use ohno::AppError;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use ss_ai_runtime::{Clock, caused_by, fail, read_bytes};

use crate::findings;
use crate::workflow_plan::{Merge, PlanItem, PlanKind};

/// Carries one agent-authored merge adjudication without deterministic bindings.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeClusterOutcomeFile {
    /// Positive merges found in the assigned component unit.
    pub merges: Vec<MergeDraft>,
}

/// Carries the agent-owned fields for a merge decision.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeDraft {
    /// Candidate clusters covered by this merge.
    #[schemars(length(min = 1), extend("uniqueItems" = true))]
    pub cluster_indices: Vec<usize>,
    /// Identifiers replaced by the merged finding.
    #[schemars(length(min = 2), extend("uniqueItems" = true))]
    pub source_finding_ids: Vec<String>,
    /// Path to authored finding content.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub finding_path: String,
}

/// Records normalized merges and deterministic authority-bound identifiers.
pub(crate) struct MergeClusterOutcomeReceipt {
    /// Merges ready for the persisted merge plan.
    pub(crate) merges: Vec<Merge>,
    /// Whether the one output merge resolves conflict across split assignments.
    pub(crate) component_spanning: bool,
}

/// Validates one adjudication and supplies deterministic persisted merges.
pub(crate) fn validate_merge_cluster_outcome(
    document: &MergeClusterOutcomeFile,
    candidates_path: &Path,
    cluster_indices: &[usize],
    component_cluster_indices: Option<&BTreeSet<usize>>,
    clock: &dyn Clock,
) -> Result<MergeClusterOutcomeReceipt, AppError> {
    let selected_indices = cluster_indices.iter().copied().collect::<HashSet<_>>();
    if selected_indices.is_empty() {
        return Err(invalid(
            "merges: adjudication requires at least one assigned clusterIndex",
        ));
    }
    if selected_indices.len() != cluster_indices.len() {
        return Err(invalid(
            "merges: assigned clusterIndices contain duplicates",
        ));
    }
    let index_path = candidates_path
        .parent()
        .ok_or_else(|| invalid("mergeCandidates: candidate plan requires a parent directory"))?
        .join("finding-index.json");
    findings::validate_candidates(candidates_path, &index_path, clock)?;
    let plan = crate::workflow_plan::read(PlanKind::MergeCandidates, candidates_path, clock)?;
    let candidate_clusters = plan
        .items()
        .iter()
        .map(|item| match item {
            PlanItem::Cluster(cluster) => Ok(cluster),
            _ => Err(invalid("Invalid merge candidate plan")),
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    for cluster_index in cluster_indices {
        if plan.items().get(*cluster_index).is_none() {
            return Err(invalid(format!(
                "merges.clusterIndices: assigned clusterIndex {cluster_index} is outside the candidate plan"
            )));
        }
    }
    let authorized_component = match component_cluster_indices {
        Some(cluster_indices) => cluster_indices.clone(),
        None => selected_indices.iter().copied().collect(),
    };
    let mut normalized = Vec::new();
    let mut claimed_merge_findings = HashSet::new();
    let mut component_spanning = false;
    for (outcome_index, draft) in document.merges.iter().enumerate() {
        if draft.cluster_indices.is_empty() {
            return Err(invalid(format!(
                "merges[{outcome_index}].clusterIndices: merge requires at least one clusterIndex"
            )));
        }
        if draft
            .cluster_indices
            .iter()
            .any(|index| !authorized_component.contains(index))
        {
            return Err(invalid(format!(
                "merges[{outcome_index}].clusterIndices: merge references an unassigned clusterIndex"
            )));
        }
        let outcome = Merge {
            cluster_indices: draft.cluster_indices.clone(),
            source_finding_ids: draft.source_finding_ids.clone(),
            finding_path: draft.finding_path.clone(),
        };
        let unique_clusters = draft
            .cluster_indices
            .iter()
            .copied()
            .collect::<HashSet<_>>();
        if unique_clusters.len() != draft.cluster_indices.len() {
            return Err(invalid(format!(
                "merges[{outcome_index}].clusterIndices: merge clusterIndices must be distinct"
            )));
        }
        for cluster_index in &outcome.cluster_indices {
            if !authorized_component.contains(cluster_index) {
                return Err(invalid(format!(
                    "merges[{outcome_index}].clusterIndices: clusterIndex {cluster_index} is not assigned"
                )));
            }
        }
        let spans_assignments = draft
            .cluster_indices
            .iter()
            .any(|index| !selected_indices.contains(index));
        if spans_assignments && document.merges.len() != 1 {
            return Err(invalid(
                "merges: a component-spanning conflict resolution must contain exactly one merge",
            ));
        }
        component_spanning |= spans_assignments;
        let outcome_findings = outcome
            .cluster_indices
            .iter()
            .map(|index| {
                candidate_clusters
                    .get(*index)
                    .ok_or_else(|| invalid("Invalid component cluster index"))
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flat_map(|cluster| cluster.finding_ids.iter())
            .cloned()
            .collect::<HashSet<_>>();
        if outcome.source_finding_ids.len() < 2 {
            return Err(invalid(format!(
                "merges[{outcome_index}].sourceFindingIds: merge requires at least two sources"
            )));
        }
        if outcome
            .source_finding_ids
            .iter()
            .any(|id| !outcome_findings.contains(id))
        {
            return Err(invalid(format!(
                "merges[{outcome_index}].sourceFindingIds: merge references a finding outside its claimed clusters"
            )));
        }
        findings::validate_merge_candidate_sources(&outcome, &candidate_clusters)?;
        for finding_id in &outcome.source_finding_ids {
            if !claimed_merge_findings.insert(finding_id.clone()) {
                return Err(invalid(format!(
                    "merges[{outcome_index}].sourceFindingIds: finding '{finding_id}' is claimed more than once"
                )));
            }
        }
        normalized.push(outcome);
    }

    Ok(MergeClusterOutcomeReceipt {
        merges: normalized,
        component_spanning,
    })
}

/// Reads one strict adjudication input.
pub(crate) fn read_merge_cluster_outcome(
    path: &Path,
    clock: &dyn Clock,
) -> Result<MergeClusterOutcomeFile, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("Adjudicator draft is missing"))?;
    let value = crate::workflow_plan::parse_json(&bytes)?;
    if !value.is_object() {
        return Err(invalid("Adjudicator draft must be a JSON object"));
    }
    if value
        .get("merges")
        .and_then(Value::as_array)
        .is_some_and(|merges| merges.iter().any(|merge| !merge.is_object()))
    {
        return Err(invalid("Adjudicator merge entries must be JSON objects"));
    }
    serde_json::from_value(value).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid adjudicator draft",
            error,
        )
        .into()
    })
}

fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}
