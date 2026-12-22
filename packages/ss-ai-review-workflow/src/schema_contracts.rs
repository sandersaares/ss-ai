//! Rust-owned schema contracts for workflow records not represented by domain values.

use std::collections::BTreeMap;

use schemars::transform::Transform;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::file_inventory::{FileGroup, InventoryEntry};
use crate::workflow_plan::{Cluster, Decision, Merge, Removal, Update};

/// Generates schemas for workflow documents represented by strict wire contracts.
pub(crate) fn generated_contract_schemas() -> BTreeMap<&'static str, Value> {
    [
        (
            "inventory",
            schemars::schema_for!(InventoryRecords).to_value(),
        ),
        (
            "fileGroups",
            schemars::schema_for!(FileGroupRecords).to_value(),
        ),
        (
            "mergeCandidates",
            schemars::schema_for!(MergeCandidates).to_value(),
        ),
        ("mergePlan", schemars::schema_for!(MergePlan).to_value()),
        ("updates", schemars::schema_for!(Updates).to_value()),
        ("removals", schemars::schema_for!(Removals).to_value()),
        ("decisions", schemars::schema_for!(Decisions).to_value()),
        (
            "findingIndex",
            schemars::schema_for!(FindingIndex).to_value(),
        ),
        (
            "reviewAssignment",
            schemars::schema_for!(ReviewAssignment).to_value(),
        ),
        ("reviewWork", schemars::schema_for!(ReviewWork).to_value()),
        (
            "auditFeedback",
            schemars::schema_for!(AuditFeedback).to_value(),
        ),
        (
            "mergeApproval",
            schemars::schema_for!(MergeApproval).to_value(),
        ),
    ]
    .into_iter()
    .collect()
}

/// Defines the nonempty inventory document consumed by review preparation.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
struct InventoryRecords(#[schemars(length(min = 1))] Vec<InventoryEntry>);

/// Defines the nonempty grouped-inventory document.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
struct FileGroupRecords(#[schemars(length(min = 1))] Vec<FileGroup>);

/// Defines a complete merge-candidate plan.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MergeCandidates {
    #[schemars(extend("const" = 1))]
    schema_version: u32,
    clusters: Vec<Cluster>,
}

/// Defines a complete native merge plan.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MergePlan {
    #[schemars(extend("const" = 3))]
    schema_version: u32,
    merges: Vec<Merge>,
}

/// Defines a complete finding-replacement plan.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Updates {
    #[schemars(extend("const" = 1))]
    schema_version: u32,
    updates: Vec<Update>,
}

/// Defines a complete finding-removal plan.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Removals {
    #[schemars(extend("const" = 1))]
    schema_version: u32,
    removals: Vec<Removal>,
}

/// Defines a complete audit-decision plan.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Decisions {
    #[schemars(extend("const" = 1))]
    schema_version: u32,
    decisions: Vec<Decision>,
}

/// Defines the compact native finding index consumed by candidate preparation.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FindingIndex {
    #[schemars(extend("const" = 1))]
    schema_version: u32,
    findings: Vec<FindingIndexEntry>,
}

/// Defines one reviewer finding projection in the compact index.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FindingIndexEntry {
    #[schemars(length(min = 1), pattern(r"\S"))]
    id: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    reviewer_id: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    focus_area: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    title: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    description: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    recommended_action: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    anchor_path: String,
    #[schemars(inner(length(min = 1), pattern(r"\S")))]
    impacted_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    follow_up_thread_id: Option<String>,
}

/// Selects whether a review assignment has in-scope work.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
enum ReviewAssignmentDispatch {
    Review,
    Excluded,
}

/// Defines one reviewer shard retained in the review-work manifest.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
// Align nested $defs key with the top-level `reviewAssignment` selector
// to prevent PowerShell `ConvertFrom-Json` case-insensitive key collisions.
#[schemars(rename = "reviewAssignment")]
struct ReviewAssignment {
    #[schemars(length(min = 1), pattern(r"\S"))]
    reviewer_id: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    focus_area_id: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    focus_area: String,
    #[schemars(range(min = 1))]
    shard_index: usize,
    #[schemars(range(min = 1))]
    shard_count: usize,
    #[schemars(
        length(min = 1),
        extend("uniqueItems" = true),
        inner(length(min = 1), pattern(r"\S"))
    )]
    assigned_group_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1), pattern(r"\S"))]
    artifact_path: Option<String>,
    #[schemars(length(min = 1), pattern(r"\S"))]
    input_path: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    output_directory: String,
    dispatch: ReviewAssignmentDispatch,
}

/// Defines the authority manifest for immutable Phase 2 review work.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = ReviewWorkSchema)]
struct ReviewWork {
    #[schemars(extend("const" = 5))]
    schema_version: u32,
    #[schemars(length(min = 1), pattern(r"\S"))]
    repository_root: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    source_root: String,
    #[schemars(range(min = 1))]
    source_generation: u64,
    pinned_commit: Option<String>,
    #[schemars(length(min = 1), pattern(r"\S"))]
    upstream_artifact_digest: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    inventory_path: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    file_groups_path: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    filter_manifest_path: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    filter_decisions_path: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    scope_path: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    overview_path: String,
    include_pre_existing: bool,
    repository_instructions: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    historical_pull_request: Option<CatalogPullRequestIdentity>,
    #[schemars(length(min = 1))]
    reviewers: Vec<ReviewAssignment>,
    #[schemars(length(min = 1), pattern(r"\S"))]
    review_detection_path: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    writeup_manifest_path: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    findings_index_path: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    inputs_directory: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    outputs_directory: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    writeup_outputs_directory: String,
}

/// Keeps the provider identity used by filter and review manifests exact.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CatalogPullRequestIdentity {
    provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    #[schemars(length(min = 2))]
    repository: Vec<String>,
    #[schemars(range(min = 1))]
    pull_request_id: u64,
}

/// Marks nullable `pinnedCommit` as present in persisted review-work records.
#[derive(Clone, Copy, Debug)]
struct ReviewWorkSchema;

impl Transform for ReviewWorkSchema {
    fn transform(&mut self, schema: &mut Schema) {
        let required = schema
            .ensure_object()
            .entry("required".to_owned())
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .expect("Schemars emits an array for required properties");
        required.push(serde_json::json!("pinnedCommit"));
    }
}

/// Defines one immutable user-feedback response.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AuditFeedbackEntry {
    #[schemars(length(min = 1), pattern(r"\S"))]
    response_id: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    finding_id: String,
    #[schemars(length(min = 1), pattern(r"\S"))]
    text: String,
}

/// Defines the append-only audit-feedback journal.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AuditFeedback {
    #[schemars(extend("const" = 1))]
    schema_version: u32,
    feedback: Vec<AuditFeedbackEntry>,
}

/// Defines the source-bound pull-request merge approval.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MergeApproval {
    #[schemars(extend("const" = 1))]
    schema_version: u32,
    #[schemars(length(min = 1), pattern(r"\S"))]
    pull_request_url: String,
    approve_merge: bool,
    #[schemars(pattern("^[0-9a-fA-F]{40,64}$"))]
    approved_source_commit: String,
}
