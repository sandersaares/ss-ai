//! Versioned records exchanged by the native test-audit workflow.

use std::any::type_name;
use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroUsize;

use schemars::transform::Transform;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::Error as _;
use serde::ser::SerializeStruct as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// Identifies state including scanner inventory and batch evidence contracts.
pub(crate) const AUDIT_STATE_SCHEMA_VERSION: u32 = 16;
/// Identifies the semantic judgment rubric used by this utility build.
pub(crate) const RUBRIC_VERSION: &str = "5";
/// Identifies the persisted contract profile record grammar.
pub(crate) const CONTRACT_PROFILE_SCHEMA_VERSION: u32 = 3;
/// Identifies persisted classification journals and canonical classification batches.
pub(crate) const CLASSIFICATION_SCHEMA_VERSION: u32 = 4;
/// Identifies the machine-readable final-report format.
///
/// The current release advances the published report contract twice from its previous
/// version because it both adds caller-subject perspective counts and renames the
/// applicable-contract metric. These are distinct schema-incompatible changes, so the
/// intermediate report version was intentionally not published.
pub(crate) const REPORT_SCHEMA_VERSION: u32 = 11;
/// Identifies the machine-readable audit comparison format.
pub(crate) const COMPARISON_SCHEMA_VERSION: u32 = 7;

/// Marks a maintainer-actionable public-contract documentation clarification request.
/// Keep synchronized with `skills/ss-test-audit/schemas/` and `src/viewer.html`.
pub(crate) const DOCUMENTATION_CLARIFICATION_PREFIX: &str = "Documentation clarification:";
/// Marks an evidence-bound uncertainty that cannot be resolved from available inputs.
/// Keep synchronized with `skills/ss-test-audit/schemas/` and `src/viewer.html`.
pub(crate) const UNDECIDABLE_REVIEW_PREFIX: &str = "Undecidable with available evidence:";
/// Marks a post-answer documentation wording note excluded from open clarification queues.
/// Keep synchronized with `skills/ss-test-audit/schemas/` and `src/viewer.html`.
pub(crate) const DOCUMENTATION_ALIGNMENT_PREFIX: &str = "Documentation alignment:";

/// Returns whether a review reason uses one of the structured prefixes with nonblank detail.
pub(crate) fn is_valid_review_reason(reason: &str) -> bool {
    [
        DOCUMENTATION_CLARIFICATION_PREFIX,
        UNDECIDABLE_REVIEW_PREFIX,
        DOCUMENTATION_ALIGNMENT_PREFIX,
    ]
    .iter()
    .any(|prefix| {
        reason
            .strip_prefix(prefix)
            .is_some_and(|detail| !detail.trim().is_empty())
    })
}

/// Returns whether a review reason enters the open clarification queue in reports and the viewer.
pub(crate) fn is_clarification_request_reason(reason: &str) -> bool {
    reason.starts_with(DOCUMENTATION_CLARIFICATION_PREFIX)
        || reason.starts_with(UNDECIDABLE_REVIEW_PREFIX)
}

/// Returns whether a review reason records an evidence-bound undecidable review site.
pub(crate) fn is_undecidable_review_reason(reason: &str) -> bool {
    reason.starts_with(UNDECIDABLE_REVIEW_PREFIX)
}

/// Identifies the immutable inventory snapshot and its repository provenance.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AuditState {
    #[schemars(extend("const" = AUDIT_STATE_SCHEMA_VERSION))]
    pub(crate) schema_version: u32,
    pub(crate) audit_id: String,
    /// Identifies the exact persisted `inventory.json` bytes for byte-level freshness checks.
    pub(crate) snapshot_sha256: String,
    /// Identifies the exact persisted evidence-index bytes used to address citations.
    pub(crate) index_sha256: String,
    pub(crate) repository_root: String,
    pub(crate) repository_revision: String,
    pub(crate) revision_kind: RevisionKind,
    pub(crate) scope_paths: Vec<String>,
    pub(crate) tool_version: String,
    pub(crate) rubric_version: String,
    /// Identifies the contract-authority policy independently from source content.
    pub(crate) contract_profile_sha256: String,
    /// Identifies normalized audit content without checkout-specific absolute paths.
    pub(crate) content_sha256: String,
    pub(crate) scanned_at: String,
    pub(crate) test_count: usize,
    pub(crate) assertion_count: usize,
}

/// Explains whether the stored source revision is a Git object or local content.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum RevisionKind {
    Git,
    Unversioned,
}

/// Contains deterministic source inventory and all observed coverage diagnostics.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Inventory {
    #[schemars(extend("const" = AUDIT_STATE_SCHEMA_VERSION))]
    pub(crate) schema_version: u32,
    pub(crate) audit_id: String,
    pub(crate) repository_root: String,
    pub(crate) repository_revision: String,
    pub(crate) revision_kind: RevisionKind,
    pub(crate) scope_paths: Vec<String>,
    pub(crate) tool_version: String,
    pub(crate) rubric_version: String,
    pub(crate) content_sha256: String,
    pub(crate) contract_profile: Option<ContractProfile>,
    pub(crate) files: Vec<IndexedFile>,
    pub(crate) tests: Vec<TestCase>,
    pub(crate) assertions: Vec<AssertionSite>,
    pub(crate) diagnostics: Vec<ScanDiagnostic>,
    pub(crate) corrections: Vec<InventoryCorrection>,
    #[serde(default)]
    pub(crate) selection: Option<DiffSelection>,
}

impl Inventory {
    /// Returns the number of tests that define this inventory's active denominator.
    ///
    /// Diff-scoped inventories retain broader caller context, but only selected tests
    /// participate in report and validation counts; full inventories count every test.
    pub(crate) fn denominator_test_count(&self) -> usize {
        self.selection
            .as_ref()
            .map_or(self.tests.len(), |selection| selection.selected_tests.len())
    }
}

/// Binds one readable file to its snapshot identity and scan outcome.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct IndexedFile {
    pub(crate) path: String,
    pub(crate) language: String,
    pub(crate) kind: String,
    pub(crate) sha256: String,
    pub(crate) line_count: usize,
    pub(crate) byte_count: usize,
    /// Retains complete immutable Git-commit bytes without depending on the checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<String>,
}

/// Represents one executable test or test-owned compile-time assertion owner.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TestCase {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) language: String,
    pub(crate) path: String,
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: usize,
    pub(crate) direct_assertion_ids: Vec<String>,
    pub(crate) shared_assertion_ids: Vec<String>,
}

/// Binds a Git-diff audit to exact endpoints and its authoritative live inventory.
#[derive(Clone, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DiffSelection {
    pub(crate) base_ref: Option<String>,
    pub(crate) head_ref: Option<String>,
    pub(crate) comparison: String,
    pub(crate) base_revision: String,
    pub(crate) head_revision: String,
    pub(crate) changed_files: Vec<ChangedFileSelection>,
    pub(crate) selected_tests: Vec<SelectedTest>,
    /// Preserves deleted test declarations without treating them as live tests.
    pub(crate) deleted_tests: Vec<DeletedTest>,
}

/// Carries resolved Git endpoints into the one native inventory transaction.
#[derive(Clone, Copy)]
pub(crate) struct DiffEndpoints<'a> {
    pub(crate) base_revision: &'a str,
    pub(crate) head_revision: &'a str,
    pub(crate) base_ref: Option<&'a str>,
    pub(crate) head_ref: Option<&'a str>,
    pub(crate) comparison: &'a str,
}

/// Records exact edited lines for one file in the pinned comparison.
#[derive(Clone, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ChangedFileSelection {
    pub(crate) path: String,
    pub(crate) previous_path: Option<String>,
    pub(crate) old_changed_lines: Vec<u32>,
    pub(crate) new_changed_lines: Vec<u32>,
}

/// Identifies one live head test admitted into a diff-scoped denominator.
#[derive(Clone, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SelectedTest {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: usize,
    pub(crate) reason: String,
}

/// Identifies one test that existed only on the old side of the comparison.
#[derive(Clone, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DeletedTest {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: usize,
    pub(crate) reason: String,
}

/// Records one source predicate rather than a runtime iteration of that predicate.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AssertionSite {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) language: String,
    pub(crate) path: String,
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: usize,
    pub(crate) column: NonZeroUsize,
    pub(crate) expression: String,
    pub(crate) file_sha256: String,
    pub(crate) owner_line: NonZeroUsize,
    pub(crate) owner_end_line: usize,
    /// Transient ownership marker used before serializing the immutable inventory.
    #[serde(skip)]
    pub(crate) test_code: bool,
    /// Represents a proven fixture exclusion while preserving source-site IDs.
    #[serde(skip)]
    pub(crate) fixture_exclusion_reason: Option<String>,
    pub(crate) containing_test_id: Option<String>,
    pub(crate) helper_name: Option<String>,
    #[serde(default)]
    pub(crate) test_trait_callback: bool,
    /// Lists test IDs accepted as effective native callers.
    pub(crate) calling_test_ids: Vec<String>,
    /// Retains syntax accepted as evidence for the effective native callers.
    pub(crate) caller_evidence: Vec<CallerEvidence>,
    /// Retains ambiguous possible caller syntax for reviewer judgment.
    pub(crate) unresolved_caller_candidates: Vec<CallerEvidence>,
}

/// Names the native ambiguity signal that requires candidate review.
pub(crate) enum CandidateKind {
    /// A test-local trait callback can inject failure or observe callback behavior.
    TraitCallback,
    /// A fallible access can extract fixture state or observe an API result.
    FallibleValue,
    /// A control-flow branch can inject failure or reject production state.
    UnexpectedBranch,
}

impl AssertionSite {
    /// Applies one candidate precedence rule across discovery and classification.
    pub(crate) fn candidate_kind(&self) -> Option<CandidateKind> {
        if self.test_trait_callback {
            Some(CandidateKind::TraitCallback)
        } else if self.kind == "fallibleValueCheck" {
            Some(CandidateKind::FallibleValue)
        } else if self.kind == "unexpectedBranch" {
            Some(CandidateKind::UnexpectedBranch)
        } else {
            None
        }
    }
}

/// Synchronizes clarification identity across native inputs and the report schema.
pub(crate) const MAX_CLARIFICATION_GROUP_ID_BYTES: usize = 64;

/// Applies the shared stable-identity grammar used at every report boundary.
///
/// Keep this synchronized with `skills/ss-test-audit/schemas/details.schema.json`.
pub(crate) fn valid_clarification_group_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.len() <= MAX_CLARIFICATION_GROUP_ID_BYTES
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Records syntax supporting a possible caller relationship.
///
/// The containing field determines whether that relationship is accepted
/// attribution or an unresolved candidate.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CallerEvidence {
    pub(crate) kind: String,
    pub(crate) test_id: String,
    pub(crate) path: String,
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: usize,
    pub(crate) column: NonZeroUsize,
    pub(crate) expression: String,
}

/// Preserves unsupported syntax and completeness observations for the reviewer.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ScanDiagnostic {
    pub(crate) kind: String,
    pub(crate) path: String,
    pub(crate) line: Option<usize>,
    pub(crate) detail: String,
}

/// Supplies one exact source-site exclusion when AST detection is ambiguous.
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InventoryCorrectionRequest {
    pub(crate) corrections: Vec<InventoryCorrectionDraft>,
}

/// Names the immutable source predicate removed from one initialized audit.
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InventoryCorrectionDraft {
    pub(crate) path: String,
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: usize,
    pub(crate) expression: String,
    /// Explains whether the excluded source site arranges, injects, or cleans up.
    pub(crate) candidate_role: InventoryCorrectionRole,
    pub(crate) reason: String,
}

/// Retains exact provenance for one agent-supplied inventory correction.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InventoryCorrection {
    /// Preserves the scanner's source-local ID even when the site is omitted.
    pub(crate) assertion_id: String,
    pub(crate) path: String,
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: usize,
    pub(crate) column: NonZeroUsize,
    pub(crate) expression: String,
    /// Binds the correction to the exact audited source bytes.
    pub(crate) file_sha256: String,
    /// Identifies why the candidate is a denominator correction.
    pub(crate) candidate_role: CandidateRole,
    /// Preserves the eligibility result independently from the semantic label.
    pub(crate) candidate_disposition: CandidateDisposition,
    pub(crate) reason: String,
}

/// Distinguishes a counted observation from candidate stimulus and setup sites.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CandidateRole {
    Observation,
    FixtureSetup,
    FaultInjection,
    Cleanup,
    Unresolved,
}

/// Names the source roles that may exclude a candidate from the inventory.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum InventoryCorrectionRole {
    FixtureSetup,
    FaultInjection,
    Cleanup,
}

impl From<InventoryCorrectionRole> for CandidateRole {
    fn from(role: InventoryCorrectionRole) -> Self {
        match role {
            InventoryCorrectionRole::FixtureSetup => Self::FixtureSetup,
            InventoryCorrectionRole::FaultInjection => Self::FaultInjection,
            InventoryCorrectionRole::Cleanup => Self::Cleanup,
        }
    }
}

/// Records whether a candidate entered or left the active assertion denominator.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CandidateDisposition {
    Included,
    Excluded,
}

/// Establishes one interface's audience and admissible promise sources.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ContractProfile {
    /// Identifies the profile record grammar independently from the audit schema.
    #[schemars(extend("const" = CONTRACT_PROFILE_SCHEMA_VERSION))]
    pub(crate) schema_version: u32,
    /// Names the policy so comparison receipts remain interpretable.
    pub(crate) name: String,
    /// Identifies the product-facing interface governed by the profile.
    pub(crate) interface: String,
    /// Identifies the users to whom the interface promises behavior.
    pub(crate) audience: String,
    /// Lists supported public invocation or construction surfaces.
    pub(crate) entry_points: Vec<String>,
    /// Lists explicitly internal surfaces that must not create public promises.
    pub(crate) internal_surfaces: Vec<String>,
    /// Defines the governed project or package subjects and their hierarchy.
    pub(crate) subject_scopes: Vec<ContractSubjectScope>,
    /// Resolves indexed source provenance to admitted or contextual authority.
    pub(crate) authorities: Vec<ContractAuthority>,
    /// Supplies snapshot-bound CLI help evidence without executing audited code.
    pub(crate) cli_help: Option<CliHelpEvidence>,
    /// Retains unresolved source-policy questions for reviewer follow-up.
    pub(crate) unresolved: Vec<String>,
}

/// Defines one governed subject independently from the path of its evidence.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ContractSubjectScope {
    /// Identifies the subject in classifications and authority bindings.
    pub(crate) id: String,
    /// Governs this repository-relative root and its descendants.
    pub(crate) path_prefix: String,
}

/// Names one admitted or rejected evidence source for a contract profile.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ContractAuthority {
    /// Binds citations to one stable authority rule.
    pub(crate) id: String,
    /// Matches repository-relative evidence paths; longer prefixes take priority.
    pub(crate) path_prefix: String,
    /// Names the public interface to which this authority applies.
    pub(crate) interface: String,
    /// Separates public behavior from implementation and CLI help evidence.
    pub(crate) purpose: String,
    /// Identifies whether the documentation serves external or internal consumers.
    pub(crate) documentation_scope: DocumentationScope,
    /// Binds this evidence authority to the subjects that it can govern.
    pub(crate) subject_scope_ids: Vec<String>,
    /// Restricts the rule to structural source roles, or all roles when empty.
    pub(crate) source_roles: Vec<String>,
    /// Distinguishes promise support from non-authoritative context.
    pub(crate) admissible: bool,
    /// Explains the rule's role in the selected public-interface policy.
    pub(crate) authority: String,
    /// Defines the behavioral scope in which the source is applicable.
    pub(crate) scope: String,
}

/// Describes reviewed CLI help evidence captured outside the audited process.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CliHelpEvidence {
    /// Names the indexed snapshot file containing the help text.
    pub(crate) evidence_path: String,
    /// Records the exact command that produced the captured help.
    pub(crate) command: String,
    /// Records the build or declaration provenance that binds the help to source.
    pub(crate) build_provenance: String,
    /// Distinguishes executed snapshots from checked-in declarations.
    pub(crate) capture: String,
    /// States what runtime behavior this help evidence cannot establish.
    pub(crate) limitations: Vec<String>,
}

/// Carries one searchable line with immutable source provenance.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct IndexEntry {
    pub(crate) path: String,
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: NonZeroUsize,
    pub(crate) language: String,
    pub(crate) kind: String,
    pub(crate) owner: String,
    pub(crate) source_role: String,
    pub(crate) text: String,
    pub(crate) excerpt: String,
    pub(crate) preview_truncated: bool,
    pub(crate) repository_revision: String,
    pub(crate) file_sha256: String,
}

/// Holds one bounded group of assertions exported for agent judgment.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Batch {
    #[schemars(extend("const" = AUDIT_STATE_SCHEMA_VERSION))]
    pub(crate) schema_version: u32,
    pub(crate) audit_id: String,
    pub(crate) snapshot_sha256: String,
    pub(crate) content_sha256: String,
    pub(crate) index_sha256: String,
    pub(crate) tool_version: String,
    pub(crate) rubric_version: String,
    pub(crate) contract_profile_sha256: String,
    /// Exposes the complete authority policy used to judge the exported sites.
    pub(crate) contract_profile: Option<ContractProfile>,
    pub(crate) assertions: Vec<BatchAssertion>,
    pub(crate) completed: usize,
    pub(crate) remaining: usize,
}

/// Adds local test and source context to an assertion selected for judgment.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BatchAssertion {
    #[serde(flatten)]
    pub(crate) assertion: AssertionSite,
    pub(crate) test_name: Option<String>,
    pub(crate) test_path: Option<String>,
    pub(crate) test_line: Option<NonZeroUsize>,
    pub(crate) context: Vec<BatchContextEntry>,
    pub(crate) diagnostics: Vec<ScanDiagnostic>,
    /// Prompts explicit eligibility review for ambiguous value and branch candidates.
    pub(crate) candidate_role: Option<CandidateRole>,
    /// Describes the batch hint without committing the semantic denominator decision.
    pub(crate) candidate_disposition: Option<String>,
    /// Names the deterministic evidence that leaves the candidate ambiguous.
    pub(crate) candidate_witness: Option<String>,
    /// Supplies either conservative hints or a record of their bounded omission.
    #[serde(flatten, deserialize_with = "deserialize_perspective_hints")]
    pub(crate) perspective_hints: TestPerspectiveHints,
    /// Names preceding rejection extraction lines already established in this owner.
    pub(crate) preceding_rejection_observations: Vec<PrecedingRejectionObservation>,
}

/// Deserializes the flattened optional-hint fields from a batch assertion.
fn deserialize_perspective_hints<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<TestPerspectiveHints, D::Error> {
    TestPerspectiveHints::deserialize(deserializer)
}

/// Encodes the mutually exclusive states of optional perspective-hint output.
#[derive(Clone)]
pub(crate) enum TestPerspectiveHints {
    /// Exposes the complete bounded hint list.
    Available { hints: Vec<TestPerspectiveHint> },
    /// Records that the optional list exceeded the native output bound.
    OmittedForLimit,
}

impl JsonSchema for TestPerspectiveHints {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "TestPerspectiveHints".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let hints = generator
            .subschema_for::<Vec<TestPerspectiveHint>>()
            .to_value();
        json_schema!({
            "type": "object",
            "additionalProperties": false,
            "required": [
                "testPerspectiveHints",
                "testPerspectiveHintsTruncated"
            ],
            "properties": {
                "testPerspectiveHints": hints,
                "testPerspectiveHintsTruncated": {
                    "type": "boolean"
                }
            },
            "allOf": [
                {
                    "if": {
                        "properties": {
                            "testPerspectiveHintsTruncated": { "const": true }
                        }
                    },
                    "then": {
                        "properties": {
                            "testPerspectiveHints": { "maxItems": 0 }
                        }
                    }
                }
            ]
        })
    }
}

impl TestPerspectiveHints {
    /// Returns hints only when native generation supplied them.
    pub(crate) fn available(&self) -> &[TestPerspectiveHint] {
        match self {
            Self::Available { hints } => hints,
            Self::OmittedForLimit => &[],
        }
    }

    /// States whether native generation omitted every optional hint.
    pub(crate) fn omitted(&self) -> bool {
        matches!(self, Self::OmittedForLimit)
    }
}

impl Serialize for TestPerspectiveHints {
    /// Preserves the native JSON shape from one internally valid state.
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("TestPerspectiveHints", 2)?;
        state.serialize_field("testPerspectiveHints", self.available())?;
        state.serialize_field("testPerspectiveHintsTruncated", &self.omitted())?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for TestPerspectiveHints {
    /// Rejects wire values that claim both available and omitted hints.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize, JsonSchema)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Wire {
            test_perspective_hints: Vec<TestPerspectiveHint>,
            test_perspective_hints_truncated: bool,
        }

        let wire = Wire::deserialize(deserializer)?;
        match (
            wire.test_perspective_hints_truncated,
            wire.test_perspective_hints.is_empty(),
        ) {
            (false, _) => Ok(Self::Available {
                hints: wire.test_perspective_hints,
            }),
            (true, true) => Ok(Self::OmittedForLimit),
            (true, false) => Err(D::Error::custom(
                "Truncated perspective hints cannot also contain available hints",
            )),
        }
    }
}

/// States the conservative native perspective hint for one caller-subject pair.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TestPerspectiveHint {
    pub(crate) test_id: String,
    pub(crate) subject_scope_id: String,
    pub(crate) perspective: TestPerspective,
    pub(crate) basis: String,
}

/// Supplies one bounded prior rejection fact so later labels start after it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PrecedingRejectionObservation {
    pub(crate) path: String,
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: NonZeroUsize,
    pub(crate) owner: String,
    pub(crate) excerpt: String,
}

/// Bounds exported context to presentation metadata while retaining its handle-capable identity.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BatchContextEntry {
    pub(crate) path: String,
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: NonZeroUsize,
    pub(crate) language: String,
    pub(crate) kind: String,
    pub(crate) owner: String,
    pub(crate) source_role: String,
    pub(crate) excerpt: String,
    pub(crate) preview_truncated: bool,
    pub(crate) repository_revision: String,
    pub(crate) file_sha256: String,
}

/// Validates the caller's batch envelope before recording semantic judgments.
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClassificationBatch {
    #[schemars(extend("const" = CLASSIFICATION_SCHEMA_VERSION))]
    pub(crate) schema_version: u32,
    pub(crate) audit_id: String,
    pub(crate) snapshot_sha256: String,
    pub(crate) assertions: Vec<Classification>,
}

/// Distinguishes one observed evidence relationship applied to an assertion.
#[derive(
    Debug, Clone, Copy, Deserialize, Serialize, Eq, Ord, PartialEq, PartialOrd, JsonSchema,
)]
pub(crate) enum ClassificationKind {
    Documented,
    Implicit,
    Incidental,
    IntentionalIncidental,
}

/// Distinguishes confirmed evidence from an intentionally ambiguous inference.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
pub(crate) enum EvidenceStatus {
    Confirmed,
    Ambiguous,
}

/// Records whether a judgment came from predicate evidence or a shortcut.
#[derive(
    Debug, Clone, Copy, Deserialize, Serialize, Eq, Ord, PartialEq, PartialOrd, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub(crate) enum JudgmentBasis {
    PredicateEvidence,
    PathPrediction,
    Template,
}

/// Records one agent-owned semantic judgment and its exact evidence.
#[derive(Clone, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Classification {
    pub(crate) assertion_id: String,
    pub(crate) actual_outcome: String,
    pub(crate) labels: Vec<ClassificationLabel>,
    /// Distinguishes predicate review from unsupported semantic shortcuts.
    pub(crate) judgment_basis: JudgmentBasis,
    pub(crate) calling_test_ids: Vec<String>,
    /// Binds each effective caller to its perspective for each applicable subject.
    pub(crate) test_perspectives: Vec<TestPerspectiveRecord>,
    #[serde(default)]
    pub(crate) unlinked_reason: Option<String>,
    #[serde(default)]
    pub(crate) unresolved_caller_reason: Option<String>,
    #[serde(default)]
    pub(crate) review_reason: Option<String>,
    #[serde(default)]
    /// Binds one maintained question to a stable decision group in this audit.
    pub(crate) clarification_group: Option<ClarificationGroup>,
    #[serde(default)]
    /// Records why an uncertain source candidate belongs in the denominator.
    pub(crate) candidate_role: Option<CandidateRole>,
    #[serde(default)]
    /// Records the eligibility decision separately from the semantic category.
    pub(crate) candidate_disposition: Option<CandidateDisposition>,
}

/// Identifies the relationship between a test caller and one governed subject.
#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, Eq, Ord, PartialEq, PartialOrd, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TestPerspective {
    Internal,
    External,
    Unresolved,
}

/// Records the reviewer's perspective decision for one caller-subject pair.
#[derive(Clone, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TestPerspectiveRecord {
    pub(crate) test_id: String,
    pub(crate) subject_scope_id: String,
    pub(crate) perspective: TestPerspective,
}

/// Distinguishes evidence intended for consumers from internal-maintainer evidence.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum DocumentationScope {
    External,
    Internal,
}

/// Identifies one agent-authored governing question shared by audited sites.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClarificationGroup {
    pub(crate) id: String,
    pub(crate) question: String,
    pub(crate) rationale: String,
}

/// Explains one independently observed relationship for a source predicate.
#[derive(Clone, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClassificationLabel {
    #[serde(rename = "classification")]
    pub(crate) kind: ClassificationKind,
    pub(crate) evidence_status: EvidenceStatus,
    pub(crate) observed_fact: String,
    pub(crate) rationale: String,
    pub(crate) citations: Vec<Citation>,
    /// Records profile authorities inspected before concluding no premise exists.
    #[serde(default)]
    pub(crate) inspected_authority_rule_ids: Vec<String>,
    /// Names the public premise missing from the inspected authority.
    #[serde(default)]
    pub(crate) missing_premise: Option<String>,
    #[serde(default)]
    pub(crate) incidental_reason: Option<String>,
    #[serde(default)]
    /// Quotes the admissible clause that requires this observed fact.
    pub(crate) decisive_clause: Option<String>,
    #[serde(default)]
    /// Supplies distinct verbatim clauses for citations when wording differs by source.
    pub(crate) citation_decisive_clauses: Vec<String>,
    #[serde(default)]
    /// Identifies the weakest fact the literal predicate can establish.
    pub(crate) observation_strength: Option<String>,
    #[serde(default)]
    /// Names a contract-relevant alternative that still satisfies this fact.
    pub(crate) passing_counterexample: Option<String>,
    /// Limits what a cited authority can contractually establish.
    #[serde(default)]
    pub(crate) claim_scope: Option<String>,
}

/// Anchors agent evidence to an exact indexed source range.
#[derive(Clone, Deserialize, Serialize, Eq, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Citation {
    pub(crate) path: String,
    #[serde(deserialize_with = "citation_line")]
    pub(crate) line: NonZeroUsize,
    pub(crate) end_line: NonZeroUsize,
    pub(crate) owner: String,
    pub(crate) source_role: String,
    pub(crate) excerpt: String,
    #[serde(default)]
    /// Binds this range to the exact contract-profile authority decision.
    pub(crate) authority_rule_id: Option<String>,
}

/// Names the citation field when a full input supplies a zero line.
fn citation_line<'de, D: Deserializer<'de>>(input: D) -> Result<NonZeroUsize, D::Error> {
    NonZeroUsize::new(usize::deserialize(input)?)
        .ok_or_else(|| D::Error::custom("Citation line must be positive"))
}

#[cfg(test)]
mod tests {
    use super::ClassificationLabel;
    use serde_json::json;

    #[test]
    fn classification_label_rejects_null_citation_decisive_clauses() {
        let result = serde_json::from_value::<ClassificationLabel>(json!({
            "classification": "Incidental",
            "evidenceStatus": "Confirmed",
            "observedFact": "The predicate observes a local fact.",
            "rationale": "The fact is test-local.",
            "citations": [],
            "citationDecisiveClauses": null
        }));
        assert!(result.is_err());
        _ = result.err().expect("null arrays must be rejected");
    }
}

/// Compact agent-authored rows bound to the exact exported batch bytes.
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CompactSubmission {
    pub(crate) rows: Vec<CompactSubmissionRow>,
}

/// Either supplies one complete judgment or explicitly reuses an accepted one.
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = CompactSubmissionRowSchema)]
pub(crate) struct CompactSubmissionRow {
    pub(crate) assertion_id: String,
    #[serde(default)]
    pub(crate) labels: Option<Vec<CompactClassificationLabel>>,
    #[serde(default)]
    pub(crate) actual_outcome: Option<String>,
    pub(crate) judgment_basis: JudgmentBasis,
    #[serde(default)]
    pub(crate) calling_test_ids: Option<Value>,
    #[serde(default)]
    pub(crate) test_perspectives: Option<Vec<TestPerspectiveRecord>>,
    #[serde(default)]
    pub(crate) unlinked_reason: Option<String>,
    #[serde(default)]
    pub(crate) unresolved_caller_reason: Option<String>,
    #[serde(default)]
    pub(crate) review_reason: Option<String>,
    #[serde(default)]
    pub(crate) clarification_group: Option<ClarificationGroup>,
    /// Records why an uncertain source candidate belongs in the denominator.
    pub(crate) candidate_role: Option<CandidateRole>,
    #[serde(default)]
    /// Records the eligibility decision separately from the semantic category.
    pub(crate) reuse_from: Option<String>,
}

/// Enforces fresh and reused compact-submission authorities in the generated schema.
#[derive(Clone, Copy, Debug)]
struct CompactSubmissionRowSchema;

impl Transform for CompactSubmissionRowSchema {
    fn transform(&mut self, schema: &mut Schema) {
        schema.insert(
            "allOf".into(),
            serde_json::json!([
                {
                    "if": {
                        "properties": { "reuseFrom": { "type": "string" } },
                        "required": ["reuseFrom"]
                    },
                    "then": {
                        "properties": {
                            "labels": { "type": "array" },
                            "testPerspectives": { "type": "array" }
                        },
                        "required": ["labels", "testPerspectives"],
                        "not": { "required": ["actualOutcome"] }
                    },
                    "else": {
                        "properties": {
                            "labels": { "type": "array" },
                            "actualOutcome": { "type": "string" },
                            "testPerspectives": { "type": "array" }
                        },
                        "required": ["labels", "actualOutcome", "testPerspectives"]
                    }
                }
            ]),
        );
    }
}

/// Supplies one label's semantic fields or exact replacement evidence handles.
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CompactClassificationLabel {
    pub(crate) classification: ClassificationKind,
    #[serde(default)]
    pub(crate) observed_fact: Option<String>,
    #[serde(default)]
    pub(crate) rationale: Option<String>,
    #[serde(default)]
    pub(crate) citation_handles: Option<Value>,
    #[serde(default)]
    pub(crate) inspected_authority_rule_ids: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) missing_premise: Option<String>,
    #[serde(default)]
    pub(crate) incidental_reason: Option<String>,
    #[serde(default)]
    pub(crate) decisive_clause: Option<String>,
    #[serde(default)]
    pub(crate) citation_decisive_clauses: Option<Value>,
    #[serde(default)]
    pub(crate) observation_strength: Option<String>,
    #[serde(default)]
    pub(crate) passing_counterexample: Option<String>,
    #[serde(default)]
    pub(crate) claim_scope: Option<String>,
}

/// Binds legacy viewer-only grouping to one exact completed audit snapshot.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClarificationGroupOverlay {
    #[schemars(extend("const" = 1))]
    pub(crate) schema_version: u32,
    pub(crate) audit_id: String,
    pub(crate) snapshot_sha256: String,
    pub(crate) groups: Vec<ClarificationGroupOverlayRow>,
}

/// Supplies agent-authored grouping decisions before audit identity is stamped.
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClarificationGroupOverlayInput {
    pub(crate) groups: Vec<ClarificationGroupOverlayRow>,
}

impl fmt::Debug for ClarificationGroupOverlay {
    /// Reports only identities and cardinality needed to distinguish a failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("schema_version", &self.schema_version)
            .field("audit_id", &self.audit_id)
            .field("snapshot_sha256", &self.snapshot_sha256)
            .field("group_count", &self.groups.len())
            .finish()
    }
}

/// Names the exact member set and governing decision for one legacy group.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClarificationGroupOverlayRow {
    pub(crate) id: String,
    pub(crate) question: String,
    pub(crate) rationale: String,
    #[schemars(length(min = 2), extend("uniqueItems" = true))]
    pub(crate) assertion_ids: Vec<String>,
}

/// Persists accepted classifications separately from the immutable inventory.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClassificationJournal {
    #[schemars(extend("const" = AUDIT_STATE_SCHEMA_VERSION))]
    pub(crate) schema_version: u32,
    pub(crate) audit_id: String,
    pub(crate) snapshot_sha256: String,
    pub(crate) content_sha256: String,
    pub(crate) index_sha256: String,
    pub(crate) tool_version: String,
    pub(crate) rubric_version: String,
    pub(crate) contract_profile_sha256: String,
    pub(crate) classifications: Vec<Classification>,
}

/// Joins inventory and semantic judgment for one final trace row.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TraceRow<'a> {
    pub(crate) assertion: &'a AssertionSite,
    pub(crate) classification: &'a Classification,
}

/// Summarizes one module without treating rates as a quality score.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ModuleSummary {
    pub(crate) module: String,
    pub(crate) assertion_count: usize,
    pub(crate) no_explicitly_documented_promise_count: usize,
    pub(crate) no_applicable_contract_check_count: usize,
    pub(crate) no_explicitly_documented_promise_rate: f64,
    pub(crate) no_applicable_contract_check_rate: f64,
}

/// Standard machine-readable final summary for one completed audit.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = AuditSummarySchema)]
pub(crate) struct AuditSummary {
    #[schemars(extend("const" = REPORT_SCHEMA_VERSION))]
    pub(crate) schema_version: u32,
    pub(crate) status: String,
    pub(crate) next_action: String,
    pub(crate) final_response_allowed: bool,
    pub(crate) audit_id: String,
    pub(crate) snapshot_sha256: String,
    pub(crate) content_sha256: String,
    pub(crate) index_sha256: String,
    pub(crate) tool_version: String,
    pub(crate) rubric_version: String,
    pub(crate) contract_profile_sha256: String,
    /// Binds report completion to the exact accepted classification rows.
    pub(crate) judgment_journal_sha256: String,
    pub(crate) repository_root: String,
    pub(crate) repository_revision: String,
    pub(crate) scope_paths: Vec<String>,
    pub(crate) indexed_file_count: usize,
    pub(crate) selection: Option<DiffSelection>,
    pub(crate) source_languages: BTreeMap<String, usize>,
    pub(crate) test_count: usize,
    pub(crate) assertion_count: usize,
    pub(crate) module_count: usize,
    pub(crate) classification_counts: BTreeMap<String, usize>,
    /// Counts submitted caller-subject perspective records per assertion row.
    pub(crate) test_perspective_counts: BTreeMap<TestPerspective, usize>,
    pub(crate) no_counted_assertion_count: usize,
    pub(crate) incidental_only_count: usize,
    pub(crate) unlinked_assertion_count: usize,
    pub(crate) fallible_value_check_count: usize,
    pub(crate) conditional_assertion_count: usize,
    pub(crate) diagnostic_count: usize,
    pub(crate) correction_count: usize,
    pub(crate) consistency_diagnostic_count: usize,
    pub(crate) counterexample_review_count: usize,
    /// Counts assertions whose `reviewReason` enters the open clarification queue.
    pub(crate) clarification_request_count: usize,
    /// Counts distinct `clarificationGroup.id` values registered across the audit.
    pub(crate) clarification_group_count: usize,
    /// Counts assertions marked `Undecidable with available evidence:`.
    pub(crate) undecidable_review_count: usize,
    pub(crate) modules: Vec<ModuleSummary>,
}

/// Explains a review warning without changing accepted classifications.
#[derive(Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ConsistencyDiagnostic {
    pub(crate) priority: String,
    pub(crate) kind: String,
    pub(crate) assertion_ids: Vec<String>,
    pub(crate) detail: String,
}

/// Marks report selection as present while retaining its nullable value.
#[derive(Clone, Copy, Debug)]
struct AuditSummarySchema;

impl Transform for AuditSummarySchema {
    fn transform(&mut self, schema: &mut Schema) {
        let required = schema
            .ensure_object()
            .entry("required".to_owned())
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .expect("Schemars emits an array for required properties");
        required.push(serde_json::json!("selection"));
    }
}
