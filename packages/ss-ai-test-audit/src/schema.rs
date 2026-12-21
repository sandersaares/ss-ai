//! In-memory Draft 2020-12 schemas owned by the native test-audit workflow.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use schemars::transform::Transform;
use schemars::{Schema, schema_for};
use serde::Serialize;
use serde_json::Value;

use crate::inventory::RawContractProfile;
use crate::model::{
    AssertionSite, AuditSummary, Batch, COMPARISON_SCHEMA_VERSION, ClarificationGroupOverlayInput,
    Classification, ClassificationBatch, CompactSubmission, ContractProfile, DiffSelection,
    InventoryCorrection, InventoryCorrectionRequest, REPORT_SCHEMA_VERSION, ScanDiagnostic,
};

/// Generates every top-level test-audit contract without writing generated files.
#[must_use]
pub fn generated_contract_schemas() -> BTreeMap<&'static str, Value> {
    [
        (
            "contract-profile",
            schema_for!(RawContractProfile).to_value(),
        ),
        ("candidate-review", schema_for!(Batch).to_value()),
        (
            "inventory-corrections",
            schema_for!(InventoryCorrectionRequest).to_value(),
        ),
        ("summary", schema_for!(AuditSummary).to_value()),
        (
            "compact-submission",
            schema_for!(CompactSubmission).to_value(),
        ),
        (
            "classification-batch",
            schema_for!(ClassificationBatch).to_value(),
        ),
        (
            "clarification-group-overlay",
            schema_for!(ClarificationGroupOverlayInput).to_value(),
        ),
        ("details", schema_for!(AuditDetails).to_value()),
        ("comparison", schema_for!(AuditComparison).to_value()),
    ]
    .into_iter()
    .collect()
}

/// Defines the complete machine-readable trace published at audit completion.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = AuditDetailsSchema)]
struct AuditDetails {
    #[schemars(extend("const" = REPORT_SCHEMA_VERSION))]
    schema_version: u32,
    #[schemars(length(min = 1))]
    audit_id: String,
    #[schemars(pattern("^[0-9a-f]{64}$"))]
    snapshot_sha256: String,
    #[schemars(pattern("^[0-9a-f]{64}$"))]
    content_sha256: String,
    #[schemars(pattern("^[0-9a-f]{64}$"))]
    index_sha256: String,
    #[schemars(length(min = 1))]
    tool_version: String,
    #[schemars(length(min = 1))]
    rubric_version: String,
    #[schemars(pattern("^[0-9a-f]{64}$"))]
    contract_profile_sha256: String,
    #[schemars(pattern("^[0-9a-f]{64}$"))]
    judgment_journal_sha256: String,
    contract_profile: Option<ContractProfile>,
    #[schemars(length(min = 1))]
    repository_revision: String,
    #[schemars(length(min = 1))]
    repository_root: String,
    scope_paths: Vec<String>,
    selection: Option<DiffSelection>,
    assertion_trace: Vec<DetailsTraceRow>,
    test_inventory: Vec<DetailsTestRow>,
    diagnostics: Vec<ScanDiagnostic>,
    corrections: Vec<InventoryCorrection>,
    consistency_diagnostics: Vec<DetailsConsistencyDiagnostic>,
}

/// Joins one assertion site with its accepted semantic classification.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DetailsTraceRow {
    assertion: AssertionSite,
    classification: Classification,
}

/// Defines the report-local test identity and coverage counters.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DetailsTestRow {
    #[schemars(pattern("^T[0-9]{6}$"))]
    id: String,
    #[schemars(length(min = 1))]
    name: String,
    #[schemars(length(min = 1))]
    kind: String,
    #[schemars(length(min = 1))]
    language: String,
    #[schemars(length(min = 1))]
    path: String,
    #[schemars(range(min = 1))]
    line: usize,
    #[schemars(range(min = 1))]
    end_line: usize,
    #[schemars(length(min = 1))]
    repository_revision: String,
    #[schemars(inner(pattern("^A[0-9]{6}$")))]
    direct_assertion_ids: Vec<String>,
    #[schemars(inner(pattern("^A[0-9]{6}$")))]
    shared_assertion_ids: Vec<String>,
    assertion_count: usize,
    incidental_only: bool,
}

/// Defines report diagnostics without changing their persisted priority semantics.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DetailsConsistencyDiagnostic {
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<ComparisonPriority>,
    #[schemars(length(min = 1))]
    kind: String,
    #[schemars(inner(pattern("^A[0-9]{6}$")))]
    assertion_ids: Vec<String>,
    #[schemars(length(min = 1))]
    detail: String,
}

/// Preserves nullable detail fields as required persisted properties.
#[derive(Clone, Copy, Debug)]
struct AuditDetailsSchema;

impl Transform for AuditDetailsSchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_schema_fields(schema, &["contractProfile", "selection"]);
    }
}

/// Defines the stable comparison artifact used to compare completed audits.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AuditComparison {
    #[schemars(extend("const" = COMPARISON_SCHEMA_VERSION))]
    schema_version: u32,
    comparable_content: bool,
    same_contract_profile: bool,
    left: ComparisonRunIdentity,
    right: ComparisonRunIdentity,
    common_active_assertion_count: usize,
    matched_assertion_count: usize,
    exact_label_agreement_count: usize,
    #[schemars(range(min = 0.0, max = 1.0))]
    exact_label_agreement_rate: f64,
    observed_fact_difference_count: usize,
    changed_rationale_count: usize,
    changed_evidence_status_count: usize,
    changed_review_reason_count: usize,
    decisive_clause_difference_count: usize,
    observation_strength_difference_count: usize,
    passing_counterexample_difference_count: usize,
    candidate_role_difference_count: usize,
    caller_set_difference_count: usize,
    test_perspective_difference_count: usize,
    test_perspective_differences: Vec<String>,
    left_only_sites: Vec<String>,
    right_only_sites: Vec<String>,
    denominator_difference_count: usize,
    denominator_differences: Vec<DenominatorDifference>,
    transition_matrix: Vec<ClassificationTransition>,
    authority_rule_usage: ComparisonSides<BTreeMap<String, usize>>,
    authority_policy_difference_count: usize,
    authority_policy_differences: Vec<AuthorityPolicyDifference>,
    authority_rule_transitions: Vec<AuthorityRuleTransition>,
    no_counted_assertion_tests: GapMembership,
    incidental_only_tests: GapMembership,
    agreement_sample_assertion_keys: Vec<String>,
    review_queue: Vec<ComparisonReviewItem>,
}

/// Binds the immutable identities and counters for one comparison input.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = ComparisonRunIdentitySchema)]
struct ComparisonRunIdentity {
    #[schemars(length(min = 1))]
    audit_id: String,
    #[schemars(pattern("^[0-9a-f]{64}$"))]
    snapshot_sha256: String,
    #[schemars(pattern("^[0-9a-f]{64}$"))]
    content_sha256: String,
    #[schemars(pattern("^[0-9a-f]{64}$"))]
    index_sha256: String,
    #[schemars(length(min = 1))]
    tool_version: String,
    #[schemars(length(min = 1))]
    rubric_version: String,
    #[schemars(pattern("^[0-9a-f]{64}$"))]
    contract_profile_sha256: String,
    contract_profile_name: Option<String>,
    contract_profile_interface: Option<String>,
    #[schemars(length(min = 1))]
    repository_revision: String,
    test_count: usize,
    assertion_count: usize,
    correction_count: usize,
    candidate_count: usize,
}

/// Preserves nullable run identity fields as required persisted properties.
#[derive(Clone, Copy, Debug)]
struct ComparisonRunIdentitySchema;

impl Transform for ComparisonRunIdentitySchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_schema_fields(schema, &["contractProfileName", "contractProfileInterface"]);
    }
}

/// Carries one left-right comparison count or membership.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ComparisonSides<T> {
    left: T,
    right: T,
}

/// Records one assertion whose active denominator differs.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DenominatorDifference {
    assertion_key: String,
    left: BTreeMap<String, Value>,
    right: BTreeMap<String, Value>,
}

/// Records the number of transitions between two classification signatures.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClassificationTransition {
    left: String,
    right: String,
    count: usize,
}

/// Records one contract-policy assignment difference.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = AuthorityPolicyDifferenceSchema)]
struct AuthorityPolicyDifference {
    #[schemars(length(min = 1))]
    path_prefix: String,
    source_roles: Vec<String>,
    left: Option<BTreeMap<String, Value>>,
    right: Option<BTreeMap<String, Value>>,
}

/// Preserves nullable policy snapshots as required persisted properties.
#[derive(Clone, Copy, Debug)]
struct AuthorityPolicyDifferenceSchema;

impl Transform for AuthorityPolicyDifferenceSchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_schema_fields(schema, &["left", "right"]);
    }
}

/// Records one transition together with both sides' authority-rule sets.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AuthorityRuleTransition {
    left: String,
    right: String,
    left_authority_rules: Vec<String>,
    right_authority_rules: Vec<String>,
    assertion_keys: Vec<String>,
    count: usize,
}

/// Partitions a test gap by comparison-side membership.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GapMembership {
    left_only: Vec<String>,
    right_only: Vec<String>,
    both: Vec<String>,
}

/// Assigns an actionable priority to one comparison difference.
#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[expect(
    dead_code,
    reason = "Schema-only enum variants describe the persisted comparison vocabulary"
)]
enum ComparisonPriority {
    High,
    Medium,
    Low,
}

/// Defines one prioritized comparison review item.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ComparisonReviewItem {
    priority: ComparisonPriority,
    #[schemars(length(min = 1))]
    kind: String,
    #[schemars(length(min = 1))]
    detail: String,
    assertion_keys: Vec<String>,
    count: usize,
}

/// Adds required fields that Serde permits to be omitted when their type is nullable.
fn require_schema_fields(schema: &mut Schema, fields: &[&'static str]) {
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
