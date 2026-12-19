//! Strict agent-authored inputs exchanged between workflow phases.
#![allow(
    clippy::exhaustive_enums,
    clippy::exhaustive_structs,
    reason = "Transient workflow records define closed versioned input schemas"
)]

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use ohno::AppError;
use serde::Deserialize;
use ss_ai_runtime::{Clock, caused_by, fail, read_bytes};

use crate::findings;
use crate::workflow_plan::{KeepSeparate, Merge, MergeOutcome, PlanItem, PlanKind};

/// Carries one agent-authored merge adjudication without deterministic bindings.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeClusterOutcomeFile {
    /// Outcomes whose cluster coverage must exactly match immutable authority.
    pub outcomes: Vec<MergeOutcomeDraft>,
}

/// Represents one transient adjudication decision before native derivation.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "decision", rename_all = "kebab-case")]
pub enum MergeOutcomeDraft {
    /// Replaces source findings with one authored finding.
    Merge(MergeDraft),
    /// Retains the assigned cluster's findings without merging them.
    KeepSeparate(KeepSeparateDraft),
}

/// Carries the agent-owned fields for a merge decision.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeDraft {
    /// Candidate clusters covered by this merge.
    pub cluster_indices: Vec<usize>,
    /// Identifiers replaced by the merged finding.
    pub source_finding_ids: Vec<String>,
    /// Path to authored finding content.
    pub finding_path: String,
}

/// Carries the agent-owned reason for retaining one cluster.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeepSeparateDraft {
    /// The single candidate cluster retained.
    pub cluster_indices: Vec<usize>,
    /// Explanation for retaining the cluster.
    pub reason: String,
}

/// Records normalized outcomes and deterministic authority-bound identifiers.
pub(crate) struct MergeClusterOutcomeReceipt {
    /// Outcomes ready for the persisted merge plan.
    pub(crate) outcomes: Vec<MergeOutcome>,
    /// Every finding consumed by the adjudication.
    pub(crate) finding_id_set: BTreeSet<String>,
}

/// Validates one adjudication and supplies deterministic persisted outcomes.
pub(crate) fn validate_merge_cluster_outcome(
    document: &MergeClusterOutcomeFile,
    candidates_path: &Path,
    cluster_indices: &[usize],
    clock: &dyn Clock,
) -> Result<MergeClusterOutcomeReceipt, AppError> {
    let selected_indices = cluster_indices.iter().copied().collect::<HashSet<_>>();
    if selected_indices.is_empty() {
        return Err(invalid(
            "outcomes: adjudication requires at least one assigned clusterIndex",
        ));
    }
    if selected_indices.len() != cluster_indices.len() {
        return Err(invalid(
            "outcomes: assigned clusterIndices contain duplicates",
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
    let selected_clusters = cluster_indices
        .iter()
        .map(|cluster_index| {
            let cluster = plan
                .items()
                .get(*cluster_index)
                .and_then(|item| match item {
                    PlanItem::Cluster(cluster) => Some(cluster),
                    _ => None,
                })
                .ok_or_else(|| {
                    invalid(format!(
                        "outcomes.clusterIndices: assigned clusterIndex {cluster_index} is outside the candidate plan"
                    ))
                })?;
            Ok((*cluster_index, cluster))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    if document.outcomes.is_empty() {
        return Err(invalid("outcomes: at least one outcome is required"));
    }

    let mut claimed_clusters = HashSet::new();
    let mut normalized = Vec::new();
    let mut finding_ids = BTreeSet::new();
    let mut claimed_merge_findings = HashSet::new();
    let mut kept_separate_findings = Vec::new();
    let mut kept_separate_clusters = HashSet::new();
    let mut merged_clusters = HashSet::new();
    for (outcome_index, draft) in document.outcomes.iter().enumerate() {
        let (outcome, outcome_clusters) = match draft {
            MergeOutcomeDraft::KeepSeparate(draft) => {
                if draft.cluster_indices.len() != 1 {
                    return Err(invalid(format!(
                        "outcomes[{outcome_index}].clusterIndices: keep-separate requires exactly one clusterIndex"
                    )));
                }
                let cluster_index = *draft
                    .cluster_indices
                    .first()
                    .expect("keep-separate cluster count was validated above");
                let finding_ids = selected_clusters
                    .iter()
                    .find(|(index, _)| *index == cluster_index)
                    .map(|(_, cluster)| cluster.finding_ids.clone())
                    .ok_or_else(|| {
                        invalid(format!(
                            "outcomes[{outcome_index}].clusterIndices: clusterIndex {cluster_index} is not assigned"
                        ))
                    })?;
                if draft.reason.trim().is_empty() {
                    return Err(invalid(format!(
                        "outcomes[{outcome_index}].reason: keep-separate reason must be nonblank"
                    )));
                }
                if !kept_separate_clusters.insert(cluster_index)
                    || merged_clusters.contains(&cluster_index)
                {
                    return Err(invalid(format!(
                        "outcomes[{outcome_index}].clusterIndices: clusterIndex {cluster_index} is claimed more than once"
                    )));
                }
                let outcome = MergeOutcome::KeepSeparate(KeepSeparate {
                    cluster_indices: draft.cluster_indices.clone(),
                    finding_ids,
                    reason: draft.reason.clone(),
                });
                (outcome, draft.cluster_indices.as_slice())
            }
            MergeOutcomeDraft::Merge(draft) => {
                if draft.cluster_indices.is_empty() {
                    return Err(invalid(format!(
                        "outcomes[{outcome_index}].clusterIndices: merge requires at least one clusterIndex"
                    )));
                }
                if draft
                    .cluster_indices
                    .iter()
                    .any(|index| !selected_indices.contains(index))
                {
                    return Err(invalid(format!(
                        "outcomes[{outcome_index}].clusterIndices: merge references an unassigned clusterIndex"
                    )));
                }
                let outcome = MergeOutcome::Merge(Merge {
                    cluster_indices: draft.cluster_indices.clone(),
                    source_finding_ids: draft.source_finding_ids.clone(),
                    finding_path: draft.finding_path.clone(),
                });
                let unique_clusters = draft
                    .cluster_indices
                    .iter()
                    .copied()
                    .collect::<HashSet<_>>();
                if unique_clusters.len() != draft.cluster_indices.len() {
                    return Err(invalid(format!(
                        "outcomes[{outcome_index}].clusterIndices: merge clusterIndices must be distinct"
                    )));
                }
                for cluster_index in &draft.cluster_indices {
                    if kept_separate_clusters.contains(cluster_index) {
                        return Err(invalid(format!(
                            "outcomes[{outcome_index}].clusterIndices: clusterIndex {cluster_index} is claimed more than once"
                        )));
                    }
                    merged_clusters.insert(*cluster_index);
                }
                (outcome, draft.cluster_indices.as_slice())
            }
        };
        for cluster_index in outcome_clusters {
            if !selected_indices.contains(cluster_index) {
                return Err(invalid(format!(
                    "outcomes[{outcome_index}].clusterIndices: clusterIndex {cluster_index} is not assigned"
                )));
            }
            claimed_clusters.insert(*cluster_index);
        }
        let outcome_findings = selected_clusters
            .iter()
            .filter(|(index, _)| outcome_clusters.contains(index))
            .flat_map(|(_, cluster)| cluster.finding_ids.iter())
            .cloned()
            .collect::<HashSet<_>>();
        match &outcome {
            MergeOutcome::KeepSeparate(outcome) => {
                if outcome.finding_ids.is_empty() {
                    return Err(invalid(format!(
                        "outcomes[{outcome_index}].findingIds: selected cluster contains no findings"
                    )));
                }
                finding_ids.extend(outcome.finding_ids.iter().cloned());
                kept_separate_findings
                    .push(outcome.finding_ids.iter().cloned().collect::<HashSet<_>>());
            }
            MergeOutcome::Merge(outcome) => {
                if outcome.source_finding_ids.len() < 2 {
                    return Err(invalid(format!(
                        "outcomes[{outcome_index}].sourceFindingIds: merge requires at least two sources"
                    )));
                }
                if outcome
                    .source_finding_ids
                    .iter()
                    .any(|id| !outcome_findings.contains(id))
                {
                    return Err(invalid(format!(
                        "outcomes[{outcome_index}].sourceFindingIds: merge references a finding outside its claimed clusters"
                    )));
                }
                findings::validate_merge_candidate_sources(outcome, &candidate_clusters)?;
                for finding_id in &outcome.source_finding_ids {
                    if !claimed_merge_findings.insert(finding_id.clone()) {
                        return Err(invalid(format!(
                            "outcomes[{outcome_index}].sourceFindingIds: finding '{finding_id}' is claimed more than once"
                        )));
                    }
                    finding_ids.insert(finding_id.clone());
                }
            }
        }
        normalized.push(outcome);
    }

    let missing = selected_indices
        .difference(&claimed_clusters)
        .copied()
        .collect::<BTreeSet<_>>();
    if !missing.is_empty() {
        return Err(invalid(format!(
            "outcomes.clusterIndices: missing assigned clusterIndices: {}",
            missing
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    for outcome in &normalized {
        let MergeOutcome::Merge(merge) = outcome else {
            continue;
        };
        let merged = merge
            .source_finding_ids
            .iter()
            .cloned()
            .collect::<HashSet<_>>();
        for separate in &kept_separate_findings {
            if separate.intersection(&merged).count() >= 2 {
                return Err(invalid(
                    "outcomes: keep-separate findings conflict with a merge that claims multiple members",
                ));
            }
        }
    }
    Ok(MergeClusterOutcomeReceipt {
        outcomes: normalized,
        finding_id_set: finding_ids,
    })
}

/// Reads one strict adjudication input.
pub(crate) fn read_merge_cluster_outcome(
    path: &Path,
    clock: &dyn Clock,
) -> Result<MergeClusterOutcomeFile, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("Adjudicator draft is missing"))?;
    serde_json::from_value(crate::workflow_plan::parse_json(&bytes)?).map_err(|error| {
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
