//! Canonical typed contracts exchanged by the native review workflow.
#![expect(
    clippy::exhaustive_enums,
    reason = "Every public enum is a closed persisted workflow vocabulary"
)]
#![expect(
    clippy::exhaustive_structs,
    reason = "Every public struct is an exact persisted workflow record"
)]

use std::collections::BTreeMap;

use schemars::transform::Transform;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::file_inventory::InventoryEntry;
use crate::focus_area_render::ApplicabilityAlternative;

/// Identifies the current filter-manifest and sealed-decision contract.
pub const REVIEW_FILTER_SCHEMA_VERSION: u32 = 3;

/// Describes one nonblank worker-authored focus-area applicability decision.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "This is an exact persisted filter-decision contract"
)]
pub struct FilterDecisionItem {
    /// Focus area receiving the worker decision.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub focus_area_id: String,
    /// Whether changed files fall within the focus area's applicability.
    pub relevant: bool,
    /// Evidence-backed reason for the applicability decision.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub reason: String,
}

/// Carries one worker's complete filter decisions for an assigned file group.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "This is an exact persisted filter-decision contract"
)]
pub struct FilterDecision {
    /// Current filter-decision schema.
    #[schemars(extend("const" = REVIEW_FILTER_SCHEMA_VERSION))]
    pub schema_version: u32,
    /// Group whose files the worker examined.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub group_id: String,
    /// Whether the worker inspected the complete bound file contents.
    pub inspected_file_contents: bool,
    /// One decision for every focus area in the filter manifest.
    #[schemars(length(min = 1))]
    pub decisions: Vec<FilterDecisionItem>,
}

/// Describes one focus area copied into a filter manifest.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FilterFocusArea {
    /// Stable focus-area identity.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub focus_area_id: String,
    /// User-visible title.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub title: String,
    /// Immutable focus-area filename.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub file_name: String,
    /// Absolute immutable focus-area path.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub focus_area_path: String,
    /// Applicability selectors copied from the prepared focus-area catalog.
    pub applicability: Vec<ApplicabilityAlternative>,
}

/// Describes one filter work group.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FilterGroup {
    /// Stable group identity.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub group_id: String,
    /// Number of inventory entries mirrored by `files`.
    #[schemars(range(min = 1))]
    pub file_count: usize,
    /// Inventory entries owned by the group.
    #[schemars(length(min = 1))]
    pub files: Vec<InventoryEntry>,
    /// Absolute private worker input path.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub input_path: String,
    /// Absolute private worker output directory.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub output_directory: String,
}

/// Binds optional preparation identity to the filter manifest.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FilterPreparation {
    /// Canonical session directory that owns preparation.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub session_state: String,
    /// Frozen preparation identity.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub identity: String,
}

/// Describes every input and destination in an active filter phase.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = ReviewFilterManifestSchema)]
pub struct ReviewFilterManifest {
    /// Current filter-manifest schema.
    #[schemars(extend("const" = REVIEW_FILTER_SCHEMA_VERSION))]
    pub schema_version: u32,
    /// Canonical repository root selected for review.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub repository_root: String,
    /// Canonical immutable source root.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub source_root: String,
    /// Pinned commit, when the source mode has one.
    #[serde(deserialize_with = "required_nullable")]
    pub pinned_commit: Option<String>,
    /// Monotonic source generation.
    #[schemars(range(min = 1))]
    pub source_generation: u64,
    /// Digest of the upstream rendered catalog.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub upstream_artifact_digest: String,
    /// Absolute operational scope path.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub scope_path: String,
    /// Absolute overview path.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub overview_path: String,
    /// Whether pre-existing findings are authorized.
    pub include_pre_existing: bool,
    /// Whether repository instructions are authorized.
    pub repository_instructions: bool,
    /// Absolute inventory path.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub inventory_path: String,
    /// Absolute grouped-inventory path.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub file_groups_path: String,
    /// Absolute directory containing immutable focus-area files.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub focus_area_directory: String,
    /// Absolute rendered focus-area catalog path.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub catalog_path: String,
    /// Absolute worker input directory.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub inputs_directory: String,
    /// Absolute worker output directory.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub outputs_directory: String,
    /// Absolute write-once sealed decision path.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub sealed_decisions_path: String,
    /// Optional provider capture identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub historical_pull_request: Option<Value>,
    /// Optional operation-lock preparation identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preparation: Option<FilterPreparation>,
    /// Complete focus-area inventory.
    #[schemars(length(min = 1))]
    pub focus_areas: Vec<FilterFocusArea>,
    /// Complete file-group inventory.
    #[schemars(length(min = 1))]
    pub groups: Vec<FilterGroup>,
}

/// Identifies one focus area in the sealed filter matrix.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SealedFilterFocusArea {
    /// Stable focus-area identity.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub focus_area_id: String,
    /// Filename included in worker evidence.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub file_name: String,
}

/// Records one complete group decision in the sealed filter matrix.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SealedFilterGroup {
    /// Stable group identity.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub group_id: String,
    /// Complete inventory examined by the worker.
    #[schemars(length(min = 1))]
    pub files: Vec<InventoryEntry>,
    /// Whether complete file contents were inspected.
    pub inspected_file_contents: bool,
    /// One applicability decision for every focus area.
    #[schemars(length(min = 1))]
    pub decisions: Vec<FilterDecisionItem>,
}

/// Carries the write-once applicability matrix produced by filter completion.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SealedFilterDecisions {
    /// Current sealed-filter schema.
    #[schemars(extend("const" = REVIEW_FILTER_SCHEMA_VERSION))]
    pub schema_version: u32,
    /// Focus areas represented in matrix columns.
    #[schemars(length(min = 1))]
    pub focus_areas: Vec<SealedFilterFocusArea>,
    /// File groups represented in matrix rows.
    #[schemars(length(min = 1))]
    pub groups: Vec<SealedFilterGroup>,
}

/// Identifies whether a worker reviewed or excluded one file group.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ReviewDisposition {
    /// The worker reviewed every authorized focus-area pair.
    Reviewed,
    /// The worker excluded the group from focused review.
    Excluded,
}

/// Records one reviewer assessment for an assigned group.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = ReviewAssessmentSchema)]
pub struct ReviewAssessment {
    /// Stable group identity.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub group_id: String,
    /// Reviewer-authored artifact path or a stable excluded marker.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub path: String,
    /// Reviewer disposition for the group.
    pub disposition: ReviewDisposition,
    /// Scope rationale, nonblank for excluded groups.
    pub scope: String,
    /// Disposition rationale, nonblank for excluded groups.
    pub reason: String,
}

/// Carries one reviewer's complete Phase 2B attempt.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewerAttempt {
    /// Current reviewer-attempt schema.
    #[schemars(extend("const" = 1))]
    pub schema_version: u32,
    /// Stable reviewer identity.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub reviewer_id: String,
    /// Excluded file paths retained for complete coverage.
    pub excluded_files: Vec<String>,
    /// Assessment for every assigned group.
    pub assessments: Vec<ReviewAssessment>,
}

/// Identifies the side of a diff used by a finding location.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum FindingDiffSide {
    /// The location belongs to the changed revision.
    Right,
    /// The location belongs to the base revision.
    Left,
}

/// Identifies the persisted kind derived from one finding anchor's range.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum FindingAnchorKind {
    /// The anchor identifies one file without a line range.
    File,
    /// The anchor identifies a bounded line range.
    Line,
}

/// Identifies the actor that assigned a persisted finding's provenance.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum FindingOrigin {
    /// A reviewer authored the finding.
    Reviewer,
    /// The consolidation operation authored the finding.
    Synthesis,
}

/// Describes one source reference attached to finding prose.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FindingReference {
    /// Human-readable reason the reference supports the finding.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub text: String,
    /// Optional external URL retained with the reference.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "String", length(min = 1), pattern(r"\S"))]
    pub url: Option<String>,
}

/// Carries a provider follow-up thread and comment identity.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FindingFollowUp {
    /// Provider thread identity receiving the follow-up.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub thread_id: String,
    /// Provider comment identity receiving the follow-up.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub comment_id: String,
}

/// Locates a file or bounded range impacted by a finding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FindingLocation {
    /// Repository-relative affected path.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub path: String,
    /// First affected line, when the location identifies a range.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "i64", range(min = 1, max = 2_147_483_647))]
    pub start_line: Option<i64>,
    /// Last affected line, when the location identifies a range.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "i64", range(min = 1, max = 2_147_483_647))]
    pub end_line: Option<i64>,
    /// Diff side, when the affected range belongs to one side.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "FindingDiffSide")]
    pub side: Option<FindingDiffSide>,
}

/// Locates the primary evidence for an authored finding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthoredFindingAnchor {
    /// Location represented by the anchor.
    #[serde(flatten)]
    pub location: FindingLocation,
    /// Optional redundant kind accepted at the authored boundary.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "FindingAnchorKind")]
    pub kind: Option<FindingAnchorKind>,
}

/// Carries complete worker-authored prose before tooling assigns provenance.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthoredFinding {
    /// Concise issue title.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub title: String,
    /// Description of the observed issue.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub description: String,
    /// Evidence-backed explanation of the issue.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub reasoning: String,
    /// Consequence of leaving the issue unchanged.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub consequence: String,
    /// Action that resolves the issue.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub recommended_action: String,
    /// Supporting source references, when present.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "Vec<FindingReference>")]
    pub references: Option<Vec<FindingReference>>,
    /// Additional affected locations, when present.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "Vec<FindingLocation>")]
    pub impacted_locations: Option<Vec<FindingLocation>>,
    /// Primary evidence location.
    pub anchor: AuthoredFindingAnchor,
    /// Provider follow-up identity, when retained from an earlier publication.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "FindingFollowUp")]
    pub follow_up: Option<FindingFollowUp>,
}

/// Locates the primary evidence of a persisted finding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersistedFindingAnchor {
    /// Location represented by the anchor.
    #[serde(flatten)]
    pub location: FindingLocation,
    /// Stable location kind assigned by normalization.
    pub kind: FindingAnchorKind,
}

/// Carries complete validated finding prose and tool-owned provenance.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersistedFinding {
    /// Current persisted finding schema.
    #[schemars(extend("const" = 1))]
    pub schema_version: u32,
    /// Stable tooling-assigned finding identity.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub id: String,
    /// Stable source identities retained for consolidation provenance.
    #[schemars(inner(length(min = 1), pattern(r"\S")))]
    pub source_finding_ids: Vec<String>,
    /// Actor that authored the persisted finding.
    pub origin: FindingOrigin,
    /// Concise issue title.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub title: String,
    /// Description of the observed issue.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub description: String,
    /// Evidence-backed explanation of the issue.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub reasoning: String,
    /// Consequence of leaving the issue unchanged.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub consequence: String,
    /// Action that resolves the issue.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub recommended_action: String,
    /// Supporting source references, when present.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "Vec<FindingReference>")]
    pub references: Option<Vec<FindingReference>>,
    /// Additional affected locations, when present.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "Vec<FindingLocation>")]
    pub impacted_locations: Option<Vec<FindingLocation>>,
    /// Primary evidence location with its normalized kind.
    pub anchor: PersistedFindingAnchor,
    /// Provider follow-up identity, when present.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "FindingFollowUp")]
    pub follow_up: Option<FindingFollowUp>,
}

/// Records one removed persisted finding and its immutable removal reason.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemovedFinding {
    /// Persisted finding retained in removal history.
    pub finding: PersistedFinding,
    /// Reason the tooling removed the finding from the active set.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub reason: String,
    /// UTC timestamp that records the removal.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub removed_utc: String,
}

/// Carries one Phase 2C writeup attempt.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteupAttempt {
    /// Current writeup-attempt schema.
    #[schemars(extend("const" = 1))]
    pub schema_version: u32,
    /// Complete authored reviewer finding.
    pub finding: AuthoredFinding,
}

/// Carries the final reviewer artifact used by adjudication and consolidation.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewerFindingArtifact {
    /// Current reviewer-finding schema.
    #[schemars(extend("const" = 4))]
    pub schema_version: u32,
    /// Fixed stage discriminator.
    #[schemars(extend("const" = "reviewer"))]
    pub kind: String,
    /// Stable reviewer identity.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub reviewer_id: String,
    /// Human-readable focus-area identity.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub focus_area: String,
    /// Complete authored reviewer findings.
    pub findings: Vec<PersistedFinding>,
    /// Findings removed from a prior aggregate, when applicable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_if_present"
    )]
    #[schemars(with = "Vec<RemovedFinding>")]
    pub removed: Option<Vec<RemovedFinding>>,
}

/// Deserializes an optional field as absent or present, never explicit null.
fn required_if_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Maps finding identity to its immutable reviewer artifact path.
pub type FindingArtifactPaths = BTreeMap<String, String>;

/// Generates the workflow-owned Draft 2020-12 contract schemas in memory.
#[must_use]
pub fn generated_contract_schemas() -> BTreeMap<&'static str, Value> {
    use schemars::schema_for;

    let mut schemas = [
        ("filterDecision", schema_for!(FilterDecision).to_value()),
        ("reviewFilter", schema_for!(ReviewFilterManifest).to_value()),
        (
            "sealedFilterDecisions",
            schema_for!(SealedFilterDecisions).to_value(),
        ),
        ("reviewerAttempt", schema_for!(ReviewerAttempt).to_value()),
        ("writeupAttempt", schema_for!(WriteupAttempt).to_value()),
        (
            "reviewSource",
            schema_for!(crate::source_checkout::ReviewSourceRecord).to_value(),
        ),
        (
            "findingArtifact",
            schema_for!(ReviewerFindingArtifact).to_value(),
        ),
        (
            "focusAreaGroups",
            schema_for!(crate::focus_area_groups::FocusAreaGroups).to_value(),
        ),
        (
            "mergeClusterOutcomeFile",
            schema_for!(crate::workflow_input::MergeClusterOutcomeFile).to_value(),
        ),
        (
            "shardDecisionsInput",
            schema_for!(crate::workflow_plan::ShardDecisionsInput).to_value(),
        ),
        (
            "classificationActivePass",
            schema_for!(crate::classification_shards::ClassificationActivePass).to_value(),
        ),
        (
            "classificationSourceBinding",
            schema_for!(crate::classification_shards::ClassificationSourceBinding).to_value(),
        ),
        (
            "classificationShard",
            schema_for!(crate::classification_shards::ClassificationShard).to_value(),
        ),
        (
            "classificationShardManifest",
            schema_for!(crate::classification_shards::ClassificationShardManifest).to_value(),
        ),
        (
            "classificationShardInput",
            schema_for!(crate::classification_shards::ClassificationShardInput).to_value(),
        ),
        (
            "learningProposals",
            schema_for!(crate::learning::LearningProposals).to_value(),
        ),
        (
            "approvedLearningPlan",
            schema_for!(crate::learning::ApprovedLearningPlan).to_value(),
        ),
    ]
    .into_iter()
    .collect::<BTreeMap<_, _>>();
    schemas.extend(crate::schema_contracts::generated_contract_schemas());
    schemas
}

/// Adds nonblank requirements for reviewer exclusions.
#[derive(Clone, Copy, Debug)]
struct ReviewAssessmentSchema;

/// Marks filter source identity as present while retaining its null variant.
#[derive(Clone, Copy, Debug)]
struct ReviewFilterManifestSchema;

impl Transform for ReviewAssessmentSchema {
    fn transform(&mut self, schema: &mut Schema) {
        schema.insert(
            "allOf".into(),
            serde_json::json!([{
                "if": {
                    "properties": { "disposition": { "const": "excluded" } }
                },
                "then": {
                    "properties": {
                        "scope": { "minLength": 1, "pattern": "\\S" },
                        "reason": { "minLength": 1, "pattern": "\\S" }
                    }
                }
            }]),
        );
    }
}

impl Transform for ReviewFilterManifestSchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_field(schema, "pinnedCommit");
    }
}

/// Deserializes a nullable field that the persisted contract requires to be present.
fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// Marks a nullable property as required without removing its null variant.
fn require_field(schema: &mut Schema, field: &'static str) {
    let required = schema
        .ensure_object()
        .entry("required".to_owned())
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .expect("Schemars emits an array for required properties");
    required.push(serde_json::json!(field));
}

#[cfg(test)]
mod tests {
    use jsonschema::draft202012;
    use serde_json::{Value, json};

    use super::{FilterDecision, ReviewerFindingArtifact, WriteupAttempt};
    use schemars::schema_for;

    #[test]
    fn filter_decision_schema_preserves_v3_and_closed_shape() {
        let schema = schema_for!(FilterDecision).to_value();

        assert_eq!(
            schema.pointer("/properties/schemaVersion/const"),
            Some(&serde_json::json!(3))
        );
        assert_eq!(
            schema.pointer("/additionalProperties"),
            Some(&serde_json::json!(false))
        );
    }

    #[test]
    fn writeup_schema_and_validator_reject_malformed_authored_findings() {
        let schema = schema_for!(WriteupAttempt).to_value();
        let validator =
            draft202012::new(&schema).expect("writeup-attempt schema is valid JSON Schema");
        let valid = json!({
            "schemaVersion": 1,
            "finding": {
                "title": "Fix the retry loop",
                "description": "The retry loop is unbounded.",
                "reasoning": "A failed request advances no state.",
                "consequence": "The request can run indefinitely.",
                "recommendedAction": "Bound retries by a fixed ceiling.",
                "anchor": { "path": "src/lib.rs", "startLine": 1, "endLine": 1 }
            }
        });
        assert!(validator.is_valid(&valid));
        crate::review_work::validate_writeup_attempt(&valid).unwrap();

        let invalid = [
            json!({
                "schemaVersion": 1,
                "finding": null
            }),
            remove_property(&valid, "/finding/title"),
            add_property(&valid, "/finding/unexpected", json!(true)),
            add_property(&valid, "/finding/references", Value::Null),
        ];
        for payload in invalid {
            assert!(
                !validator.is_valid(&payload),
                "JSON Schema unexpectedly accepted {payload}"
            );
            assert!(
                crate::review_work::validate_writeup_attempt(&payload).is_err(),
                "native validator unexpectedly accepted {payload}"
            );
        }
    }

    #[test]
    fn finding_artifact_schema_and_validator_reject_malformed_persisted_findings() {
        let schema = schema_for!(ReviewerFindingArtifact).to_value();
        let validator =
            draft202012::new(&schema).expect("finding-artifact schema is valid JSON Schema");
        let valid = json!({
            "schemaVersion": 4,
            "kind": "reviewer",
            "reviewerId": "reviewer-1",
            "focusArea": "focus.md",
            "findings": [{
                "schemaVersion": 1,
                "id": "finding-1",
                "sourceFindingIds": ["finding-1"],
                "origin": "reviewer",
                "title": "Fix the retry loop",
                "description": "The retry loop is unbounded.",
                "reasoning": "A failed request advances no state.",
                "consequence": "The request can run indefinitely.",
                "recommendedAction": "Bound retries by a fixed ceiling.",
                "anchor": {
                    "kind": "line",
                    "path": "src/lib.rs",
                    "startLine": 1,
                    "endLine": 1
                }
            }]
        });
        assert!(validator.is_valid(&valid));
        crate::findings::validate_artifact(&valid).unwrap();

        let invalid = [
            mutate_property(&valid, "/findings/0", Value::Null),
            remove_property(&valid, "/findings/0/reasoning"),
            add_property(&valid, "/findings/0/unexpected", json!(true)),
            add_property(&valid, "/findings/0/references", Value::Null),
        ];
        for payload in invalid {
            assert!(
                !validator.is_valid(&payload),
                "JSON Schema unexpectedly accepted {payload}"
            );
            assert!(
                crate::findings::validate_artifact(&payload).is_err(),
                "native validator unexpectedly accepted {payload}"
            );
        }
    }

    fn mutate_property(value: &Value, pointer: &str, replacement: Value) -> Value {
        let mut value = value.clone();
        *value
            .pointer_mut(pointer)
            .expect("mutation target exists in the test payload") = replacement;
        value
    }

    fn add_property(value: &Value, pointer: &str, property: Value) -> Value {
        let path = pointer
            .rsplit_once('/')
            .expect("property pointer has a parent and name");
        let mut value = value.clone();
        value
            .pointer_mut(path.0)
            .expect("property parent exists in the test payload")
            .as_object_mut()
            .expect("property parent is an object")
            .insert(path.1.to_owned(), property);
        value
    }

    fn remove_property(value: &Value, pointer: &str) -> Value {
        let path = pointer
            .rsplit_once('/')
            .expect("property pointer has a parent and name");
        let mut value = value.clone();
        value
            .pointer_mut(path.0)
            .expect("property parent exists in the test payload")
            .as_object_mut()
            .expect("property parent is an object")
            .remove(path.1);
        value
    }
}
