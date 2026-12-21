//! Canonical wire contract for immutable review worker assignments.

use std::collections::BTreeMap;

use schemars::transform::Transform;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};

/// Identifies the only compatible persisted worker-assignment format.
pub const WORKER_ASSIGNMENT_SCHEMA_VERSION: u32 = 6;

/// Identifies the workflow phase authorized by one immutable assignment.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[expect(
    clippy::exhaustive_enums,
    reason = "All accepted worker phases form a closed persisted wire contract"
)]
pub enum WorkerPhase {
    /// Prepares immutable reference documents.
    #[serde(rename = "references")]
    References,
    /// Groups applicability into focus areas.
    #[serde(rename = "focusAreas")]
    FocusAreas,
    /// Prepares a review context overview.
    #[serde(rename = "overview")]
    Overview,
    /// Filters focus areas against changed files.
    #[serde(rename = "filter")]
    Filter,
    /// Reviews one authorized source scope.
    #[serde(rename = "review")]
    Review,
    /// Classifies findings for automatic approval.
    #[serde(rename = "autoApprove")]
    AutoApprove,
    /// Authors a complete finding from one reviewer assessment.
    #[serde(rename = "writeup")]
    Writeup,
    /// Adjudicates one connected candidate-finding component.
    #[serde(rename = "adjudicate")]
    Adjudicate,
}

impl WorkerPhase {
    /// Returns the persisted phase spelling used by prompts and workflow logic.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::References => "references",
            Self::FocusAreas => "focusAreas",
            Self::Overview => "overview",
            Self::Filter => "filter",
            Self::Review => "review",
            Self::AutoApprove => "autoApprove",
            Self::Writeup => "writeup",
            Self::Adjudicate => "adjudicate",
        }
    }
}

impl TryFrom<&str> for WorkerPhase {
    type Error = &'static str;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        [
            Self::References,
            Self::FocusAreas,
            Self::Overview,
            Self::Filter,
            Self::Review,
            Self::AutoApprove,
            Self::Writeup,
            Self::Adjudicate,
        ]
        .into_iter()
        .find(|phase| phase.as_str().eq_ignore_ascii_case(value))
        .ok_or("unknown worker phase")
    }
}

/// Describes one immutable Markdown input bound to a worker assignment.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The document projection is an exact persisted wire contract"
)]
pub struct WorkerDocument {
    /// Stable role used by worker document pagination.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub id: String,
    /// Absolute immutable input path.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub path: String,
    /// Uppercase SHA-256 digest of the exact document bytes.
    #[schemars(pattern("^[A-F0-9]{64}$"))]
    pub sha256: String,
    /// Number of bytes in the immutable document.
    pub size_bytes: usize,
    /// Number of lines in the immutable document.
    pub line_count: usize,
}

/// Carries the closed v6 authority envelope shared by worker producers and readers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = WorkerAssignmentSchema)]
#[expect(
    clippy::exhaustive_structs,
    reason = "This is the canonical persisted worker-assignment contract"
)]
pub struct WorkerAssignment {
    /// Version of the worker-assignment wire contract.
    #[schemars(extend("const" = WORKER_ASSIGNMENT_SCHEMA_VERSION))]
    pub schema_version: u32,
    /// Phase authorized by this assignment.
    pub phase: WorkerPhase,
    /// Whether a replacement review worker resumes existing work.
    pub resume: bool,
    /// Absolute source checkout root, or `null` for a user-only source.
    #[serde(deserialize_with = "required_nullable")]
    #[schemars(pattern(r"\S"))]
    pub source_root: Option<String>,
    /// Generation of the source binding, or `null` for a user-only source.
    #[serde(deserialize_with = "required_nullable")]
    #[schemars(range(min = 1))]
    pub source_generation: Option<u64>,
    /// Pinned source commit, or `null` for an unpinned snapshot.
    #[serde(deserialize_with = "required_nullable")]
    #[schemars(pattern(r"\S"))]
    pub pinned_commit: Option<String>,
    /// Absolute path where a worker publishes its private result.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub output_path: String,
    /// Optional additional input file bound to this assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub input_path: Option<String>,
    /// Attempt-local path used for durable input diagnostics.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub diagnostics_path: String,
    /// Optional immutable provider-capture path; the field is always present.
    #[serde(deserialize_with = "required_nullable")]
    pub context_path: Option<String>,
    /// Filter group bound to a filter assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub group_id: Option<String>,
    /// Phase manifest bound to this assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub manifest_path: Option<String>,
    /// Classification shard manifest bound to an automatic-approval assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub shard_manifest_path: Option<String>,
    /// Classification shard bound to an automatic-approval assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(pattern("^shard-(?:00[1-9]|0[1-9][0-9]|[1-9][0-9]{2,})$"))]
    pub shard_id: Option<String>,
    /// Stable reviewer identity bound to review and writeup assignments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub reviewer_id: Option<String>,
    /// Review-progress path bound to a review assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub progress_path: Option<String>,
    /// Finding-writeup identity bound to a writeup assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub writeup_id: Option<String>,
    /// Immutable candidate plan bound to an adjudication assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub candidates_path: Option<String>,
    /// Complete candidate-cluster authorization for an adjudication assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), inner(range(min = 0, max = 4_294_967_295_u64)))]
    pub cluster_indices: Option<Vec<usize>>,
    /// Stable connected-component identity for adjudication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub component_id: Option<String>,
    /// Whether one assignment adjudicates multiple connected clusters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grouped: Option<bool>,
    /// Whether coordinator reconciliation owns the component's drafts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oversized_component: Option<bool>,
    /// Number of clusters in the assigned connected component.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub component_cluster_count: Option<usize>,
    /// Number of findings in the assigned connected component.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub component_finding_count: Option<usize>,
    /// Immutable artifact path for every finding authorized for adjudication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding_artifact_paths: Option<BTreeMap<String, String>>,
    /// Immutable instruction snapshot used by a user-only focus-area assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub source_snapshot_path: Option<String>,
    /// Immutable Markdown documents shared with the worker.
    #[schemars(length(min = 1))]
    pub documents: Vec<WorkerDocument>,
}

impl WorkerAssignment {
    /// Validates version and phase-specific field authority without path I/O.
    pub fn validate_contract(&self) -> Result<(), &'static str> {
        if self.schema_version != WORKER_ASSIGNMENT_SCHEMA_VERSION {
            return Err("worker assignment uses an incompatible schema version");
        }
        if self.output_path.trim().is_empty() || self.diagnostics_path.trim().is_empty() {
            return Err("worker assignment contains a blank required path");
        }
        if self.documents.is_empty() {
            return Err("worker assignment requires at least one document");
        }
        if self.documents.iter().any(|document| {
            document.id.trim().is_empty()
                || document.path.trim().is_empty()
                || document.sha256.len() != 64
                || !document
                    .sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
        }) {
            return Err("worker assignment contains an invalid document identity");
        }
        if self.source_root.is_none() != self.source_generation.is_none() {
            return Err("worker assignment source binding is incomplete");
        }
        if self
            .source_root
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
            || self
                .pinned_commit
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
            || self
                .context_path
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
        {
            return Err("worker assignment contains a blank source binding");
        }
        if self.source_root.is_none() && self.pinned_commit.is_some() {
            return Err("worker assignment cannot pin a user-only source");
        }
        if self.phase != WorkerPhase::Review && self.resume {
            return Err("only review assignments may resume");
        }
        if self.group_id.is_some() && self.phase != WorkerPhase::Filter {
            return Err("group identity is only valid for filter assignments");
        }
        if self.reviewer_id.is_some()
            && !matches!(self.phase, WorkerPhase::Review | WorkerPhase::Writeup)
        {
            return Err("reviewer identity is not valid for this worker phase");
        }
        if self.progress_path.is_some() && self.phase != WorkerPhase::Review {
            return Err("progress path is only valid for review assignments");
        }
        if self.writeup_id.is_some() && self.phase != WorkerPhase::Writeup {
            return Err("writeup identity is only valid for writeup assignments");
        }
        if self.manifest_path.is_some()
            && matches!(
                self.phase,
                WorkerPhase::References | WorkerPhase::FocusAreas | WorkerPhase::Overview
            )
        {
            return Err("manifest path is not valid for this worker phase");
        }
        if (self.shard_manifest_path.is_some() || self.shard_id.is_some())
            && self.phase != WorkerPhase::AutoApprove
        {
            return Err("classification shard authority is only valid for auto-approval");
        }
        let adjudication_authority = self.candidates_path.is_some()
            || self.cluster_indices.is_some()
            || self.component_id.is_some()
            || self.grouped.is_some()
            || self.oversized_component.is_some()
            || self.component_cluster_count.is_some()
            || self.component_finding_count.is_some()
            || self.finding_artifact_paths.is_some();
        if adjudication_authority && self.phase != WorkerPhase::Adjudicate {
            return Err("adjudication authority is not valid for this worker phase");
        }
        if self.source_snapshot_path.is_some() && self.phase != WorkerPhase::FocusAreas {
            return Err("source snapshots are only valid for focus-area assignments");
        }
        if self.phase == WorkerPhase::FocusAreas
            && self.source_root.is_none()
            && self.source_snapshot_path.is_none()
        {
            return Err("user-only focus-area assignments require a source snapshot");
        }

        let required = match self.phase {
            WorkerPhase::Filter => [self.group_id.as_ref(), self.manifest_path.as_ref()]
                .iter()
                .all(Option::is_some),
            WorkerPhase::Review => [
                self.manifest_path.as_ref(),
                self.reviewer_id.as_ref(),
                self.progress_path.as_ref(),
            ]
            .iter()
            .all(Option::is_some),
            WorkerPhase::Writeup => [
                self.manifest_path.as_ref(),
                self.reviewer_id.as_ref(),
                self.writeup_id.as_ref(),
            ]
            .iter()
            .all(Option::is_some),
            WorkerPhase::AutoApprove => [
                self.manifest_path.as_ref(),
                self.shard_manifest_path.as_ref(),
                self.shard_id.as_ref(),
            ]
            .iter()
            .all(Option::is_some),
            WorkerPhase::Adjudicate => {
                self.candidates_path.is_some()
                    && self
                        .cluster_indices
                        .as_ref()
                        .is_some_and(|items| !items.is_empty())
                    && self.component_id.is_some()
                    && self.grouped.is_some()
                    && self.oversized_component.is_some()
                    && self.component_cluster_count.is_some()
                    && self.component_finding_count.is_some()
                    && self
                        .finding_artifact_paths
                        .as_ref()
                        .is_some_and(|paths| !paths.is_empty())
            }
            WorkerPhase::References | WorkerPhase::FocusAreas | WorkerPhase::Overview => true,
        };
        if !required {
            return Err("worker assignment lacks phase-specific authority");
        }
        Ok(())
    }
}

/// Preserves presence for nullable fields required by the persisted contract.
fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// Adds phase-dependent worker authority requirements to the derived schema.
#[derive(Clone, Copy, Debug)]
struct WorkerAssignmentSchema;

impl Transform for WorkerAssignmentSchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_fields(
            schema,
            &[
                "sourceRoot",
                "sourceGeneration",
                "pinnedCommit",
                "contextPath",
            ],
        );
        schema.insert(
            "allOf".into(),
            serde_json::json!([
                phase_requirement("filter", &["groupId", "manifestPath"]),
                phase_requirement("review", &["manifestPath", "reviewerId", "progressPath"]),
                phase_requirement("writeup", &["manifestPath", "reviewerId", "writeupId"]),
                phase_requirement(
                    "autoApprove",
                    &["manifestPath", "shardManifestPath", "shardId"]
                ),
                phase_requirement(
                    "adjudicate",
                    &[
                        "candidatesPath",
                        "clusterIndices",
                        "componentId",
                        "grouped",
                        "oversizedComponent",
                        "componentClusterCount",
                        "componentFindingCount",
                        "findingArtifactPaths"
                    ]
                ),
                phase_set_exclusion(&["filter"], &["groupId"]),
                phase_set_exclusion(&["review", "writeup"], &["reviewerId"]),
                phase_set_exclusion(&["review"], &["progressPath"]),
                phase_set_exclusion(&["writeup"], &["writeupId"]),
                phase_set_exclusion(
                    &["filter", "review", "autoApprove", "writeup", "adjudicate"],
                    &["manifestPath"]
                ),
                phase_set_exclusion(
                    &["autoApprove"],
                    &["shardManifestPath", "shardId"]
                ),
                phase_set_exclusion(
                    &["adjudicate"],
                    &[
                        "candidatesPath",
                        "clusterIndices",
                        "componentId",
                        "grouped",
                        "oversizedComponent",
                        "componentClusterCount",
                        "componentFindingCount",
                        "findingArtifactPaths"
                    ]
                ),
                phase_set_exclusion(&["focusAreas"], &["sourceSnapshotPath"]),
                {
                    "if": {
                        "properties": { "sourceRoot": { "type": "null" } },
                        "required": ["sourceRoot"]
                    },
                    "then": {
                        "properties": {
                            "sourceGeneration": { "type": "null" },
                            "pinnedCommit": { "type": "null" }
                        }
                    }
                },
                {
                    "if": {
                        "properties": { "sourceGeneration": { "type": "null" } },
                        "required": ["sourceGeneration"]
                    },
                    "then": {
                        "properties": { "sourceRoot": { "type": "null" } }
                    }
                },
                {
                    "if": {
                        "allOf": [
                            {
                                "properties": { "phase": { "const": "focusAreas" } },
                                "required": ["phase"]
                            },
                            {
                                "properties": { "sourceRoot": { "type": "null" } },
                                "required": ["sourceRoot"]
                            }
                        ]
                    },
                    "then": {
                        "properties": {
                            "sourceSnapshotPath": { "type": "string" }
                        },
                        "required": ["sourceSnapshotPath"]
                    }
                },
                {
                    "if": {
                        "properties": { "phase": { "const": "review" } },
                        "required": ["phase"]
                    },
                    "else": {
                        "properties": { "resume": { "const": false } }
                    }
                }
            ]),
        );
    }
}

/// Marks nullable properties as present without removing their null variant.
fn require_fields(schema: &mut Schema, fields: &[&'static str]) {
    let required = schema
        .ensure_object()
        .entry("required".to_owned())
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .expect("Schemars emits an array for required properties");
    for field in fields {
        required.push(serde_json::json!(field));
    }
}

/// Produces the conditional requirement for one persisted worker phase.
fn phase_requirement(phase: &'static str, required: &[&'static str]) -> serde_json::Value {
    serde_json::json!({
        "if": {
            "properties": { "phase": { "const": phase } },
            "required": ["phase"]
        },
        "then": {
            "properties": required.iter().map(|field| {
                let constraint = if matches!(
                    *field,
                    "groupId"
                        | "manifestPath"
                        | "reviewerId"
                        | "progressPath"
                        | "writeupId"
                        | "shardManifestPath"
                        | "shardId"
                        | "candidatesPath"
                        | "componentId"
                ) {
                    serde_json::json!({ "type": "string" })
                } else {
                    serde_json::json!({ "not": { "type": "null" } })
                };
                ((*field).to_owned(), constraint)
            }).collect::<serde_json::Map<_, _>>(),
            "required": required
        }
    })
}

/// Produces the conditional prohibition for fields owned by another phase set.
fn phase_set_exclusion(phases: &[&'static str], fields: &[&'static str]) -> serde_json::Value {
    serde_json::json!({
        "if": {
            "properties": { "phase": { "enum": phases } },
            "required": ["phase"]
        },
        "else": {
            "not": {
                "anyOf": fields.iter().map(|field| {
                    serde_json::json!({ "required": [field] })
                }).collect::<Vec<_>>()
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::WorkerAssignment;
    use schemars::schema_for;

    #[test]
    fn assignment_schema_preserves_v6_nullable_and_closed_contract() {
        let schema = schema_for!(WorkerAssignment).to_value();

        assert_eq!(
            schema.pointer("/properties/schemaVersion/const"),
            Some(&serde_json::json!(6))
        );
        assert_eq!(
            schema.pointer("/properties/sourceRoot/type"),
            Some(&serde_json::json!(["string", "null"]))
        );
        assert!(
            schema
                .pointer("/required")
                .and_then(serde_json::Value::as_array)
                .expect("required fields are an array")
                .contains(&serde_json::json!("sourceRoot"))
        );
        assert_eq!(
            schema.pointer("/additionalProperties"),
            Some(&serde_json::json!(false))
        );
        assert_eq!(
            schema.pointer("/$schema"),
            Some(&serde_json::json!(
                "https://json-schema.org/draft/2020-12/schema"
            ))
        );
    }
}
