//! Durable records for one deterministic documentation audit.

use std::any::type_name;
use std::fmt;
use std::num::NonZeroUsize;

use serde::{Deserialize, Deserializer, Serialize};

/// Identifies the only audit state grammar accepted by this utility version.
pub const STATE_VERSION: u32 = 3;

/// Contains the immutable source snapshot and mutable semantic audit decisions.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct AuditState {
    /// Selects the persisted schema grammar without permitting migrations.
    pub state_version: u32,
    /// Describes the selected immutable comparison.
    pub comparison: Comparison,
    /// Holds complete audited documents and their structurally affected scopes.
    pub reading_units: Vec<ReadingUnit>,
    /// Holds revision-bound snapshots used only by supporting evidence.
    pub supporting_sources: Vec<SupportingSource>,
    /// Distinguishes an unrun review from completed zero-finding review.
    pub semantic_review_status: SemanticReviewStatus,
    /// Records the checks executed by the validated semantic review producer.
    pub checks_run: Vec<CheckId>,
    /// Holds validated actionable and informational findings.
    pub findings: Vec<Finding>,
    /// Holds explicit human dispositions applied after validation.
    pub feedback: Vec<FeedbackRecord>,
    /// Summarizes the derived understandability decision.
    pub verdict: Verdict,
    /// Records non-fatal execution limitations for self-contained reports.
    pub diagnostics: Vec<String>,
}

impl fmt::Debug for AuditState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let type_name = type_name::<Self>()
            .rsplit("::")
            .next()
            .expect("Rust type names include a final identifier");
        f.debug_struct(type_name)
            .field("state_version", &self.state_version)
            .field("comparison", &self.comparison)
            .field("reading_unit_count", &self.reading_units.len())
            .field("supporting_source_count", &self.supporting_sources.len())
            .field("semantic_review_status", &self.semantic_review_status)
            .field("checks_run", &self.checks_run)
            .field("finding_count", &self.findings.len())
            .field("feedback_count", &self.feedback.len())
            .field("verdict", &self.verdict)
            .finish_non_exhaustive()
    }
}

/// Identifies the endpoint pair and attribution rule for a source snapshot.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Comparison {
    /// Selects how the audit determines its baseline.
    pub kind: ComparisonKind,
    /// Names the resolved old-side commit when the comparison has a Git base.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub base_revision: Option<String>,
    /// Names the resolved head commit.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub head_revision: Option<String>,
    /// Names the original Git base ref when one was supplied.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub base_ref: Option<String>,
    /// Names the original Git head ref when one was supplied.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub head_ref: Option<String>,
    /// Names the repository for Git comparisons.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub repository: Option<String>,
    /// Preserves the resolved merge base independently of the base ref endpoint.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub merge_base: Option<String>,
}

/// Preserves explicit null while rejecting omitted persisted optional fields.
fn deserialize_required_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

/// Selects the full comparison used to attribute introduced changes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum ComparisonKind {
    /// Compares the resolved merge base with head.
    MergeBase,
    /// Compares the named endpoints directly.
    Exact,
    /// Audits complete explicitly selected files.
    Files,
}

/// Binds old and new complete document bytes to one logical source path.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ReadingUnit {
    /// Identifies the logical path used by evidence and reports.
    pub source_path: String,
    /// Classifies the document's expected review grammar.
    pub genre: Genre,
    /// Retains complete audited bytes so reports do not depend on the checkout.
    pub content: String,
    /// Identifies the content snapshot for stale-evidence detection.
    pub content_sha256: String,
    /// Records changed line numbers on the audited side.
    pub changed_head_lines: Vec<usize>,
    /// Delimits the documentation structures affected by the selected diff.
    pub touched_scopes: Vec<LineRange>,
}

/// Identifies one inclusive, one-based scope in a source document.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct LineRange {
    /// Selects the first line owned by the scope.
    pub start_line: NonZeroUsize,
    /// Selects the last line owned by the scope.
    pub end_line: NonZeroUsize,
}

/// Binds one revision-local supporting document to its exact snapshot bytes.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct SupportingSource {
    /// Identifies the logical repository path used by supporting evidence.
    pub source_path: String,
    /// Retains the complete revision-bound source bytes.
    pub content: String,
    /// Identifies the retained content snapshot.
    pub content_sha256: String,
}

/// Selects the expectations applied to a reading unit.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum Genre {
    /// Describes API, CLI, or configuration contract reference material.
    ApiReference,
    /// Describes architecture, design, and implementation decision material.
    DesignDoc,
}

/// Distinguishes completed semantic review from a review that never ran.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum SemanticReviewStatus {
    /// No semantic review producer supplied a result.
    NotRun,
    /// A review producer completed, including a valid zero-finding result.
    Completed,
}

/// Captures one evidence-backed finding from semantic review.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Finding {
    /// Gives the human feedback binding a stable identifier.
    pub finding_id: String,
    /// Selects the semantic rubric axis.
    pub axis: Axis,
    /// Identifies the independent check that produced this finding.
    pub check_id: CheckId,
    /// Describes why the evidence affects a reader task.
    pub summary: String,
    /// States the concrete reader consequence used by confirmation binding.
    pub reader_consequence: String,
    /// Identifies the exact primary prose evidence.
    pub evidence: EvidenceSpan,
    /// Provides shorter replacement text when the producer proposes a rewrite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_rewrite: Option<String>,
    /// Lists the claims that a concision rewrite must preserve.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preserved_claims: Vec<String>,
    /// Supplies the authoritative canonical term for terminology findings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_term: Option<String>,
    /// Supplies an inline provisional terminology anchor and competing usages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisional_concept: Option<ProvisionalConcept>,
    /// Retains additional cross-document or comparative evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supporting_evidence: Vec<EvidenceSpan>,
    /// Marks findings that should cause a targeted edit recommendation.
    #[serde(default = "default_true")]
    pub actionable: bool,
    /// Marks findings whose reader consequence warrants human rejection review.
    #[serde(default)]
    pub rejection_level: bool,
    /// Records the human confirmation bound to the finding and consequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_confirmed_rejection: Option<RejectionConfirmation>,
    /// Records whether current feedback removes the finding from active decisions.
    #[serde(default)]
    pub dismissed: bool,
}

/// Preserves producer omission semantics for the actionable finding default.
const fn default_true() -> bool {
    true
}

/// Selects the semantic review axis for one finding.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum Axis {
    /// Contract information and technical agreement.
    Accuracy,
    /// Lossless reduction without omitting claims.
    Concision,
    /// Consistent and defined terminology.
    Terminology,
    /// Reader actor, condition, ordering, or find-and-explain effort.
    ReaderEffort,
}

/// Identifies one independently executed semantic documentation check.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum CheckId {
    /// Detects incompatible factual claims.
    FactualContradiction,
    /// Detects competing names for the same concept.
    SynonymDrift,
    /// Detects one defined term used for a distinct concept.
    TermOverloading,
    /// Detects an ambiguous unqualified generic noun.
    UnqualifiedGenericTerm,
    /// Detects unnecessarily difficult wording.
    StiltedTerminology,
    /// Detects obligations that omit the responsible actor.
    HiddenActor,
    /// Detects omitted temporal or lifecycle boundaries.
    AmbiguousLifecycleBoundary,
    /// Detects distant qualifications that readers must reconcile.
    ScatteredReconciliation,
}

impl CheckId {
    /// Returns the semantic axis that owns this independent check.
    #[must_use]
    pub const fn axis(self) -> Axis {
        match self {
            Self::FactualContradiction => Axis::Accuracy,
            Self::SynonymDrift
            | Self::TermOverloading
            | Self::UnqualifiedGenericTerm
            | Self::StiltedTerminology => Axis::Terminology,
            Self::HiddenActor
            | Self::AmbiguousLifecycleBoundary
            | Self::ScatteredReconciliation => Axis::ReaderEffort,
        }
    }

    /// Returns the canonical kebab-case check identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FactualContradiction => "factual-contradiction",
            Self::SynonymDrift => "synonym-drift",
            Self::TermOverloading => "term-overloading",
            Self::UnqualifiedGenericTerm => "unqualified-generic-term",
            Self::StiltedTerminology => "stilted-terminology",
            Self::HiddenActor => "hidden-actor",
            Self::AmbiguousLifecycleBoundary => "ambiguous-lifecycle-boundary",
            Self::ScatteredReconciliation => "scattered-reconciliation",
        }
    }
}

/// Identifies exact bytes in the audited current snapshot of one reading unit.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct EvidenceSpan {
    /// Names the reading unit whose complete snapshot owns this evidence.
    pub source_path: String,
    /// Supplies the exact quote that must occur at the selected range.
    #[serde(alias = "quotedSpan")]
    pub quote: String,
    /// Gives the inclusive one-based starting line.
    pub start_line: NonZeroUsize,
    /// Gives the inclusive one-based ending line.
    pub end_line: NonZeroUsize,
    /// Gives the inclusive one-based starting character column.
    pub start_column: NonZeroUsize,
    /// Gives the inclusive one-based ending character column.
    pub end_column: NonZeroUsize,
}

/// Provides an inline definition and competing usages for an emerging concept.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ProvisionalConcept {
    /// Names the proposed concept anchor.
    pub name: String,
    /// Identifies the inline definition or decision anchor.
    pub definition: EvidenceSpan,
    /// Identifies competing labels around the same concept.
    pub competing_usages: Vec<EvidenceSpan>,
}

/// Records a human rejection decision with exact finding and consequence binding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct RejectionConfirmation {
    /// Identifies the finding approved for rejection.
    pub finding_id: String,
    /// Repeats the exact consequence approved by the human.
    pub reader_consequence: String,
    /// Explains the human's approval.
    pub rationale: String,
}

/// Records one explicit human disposition or follow-up edit.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct FeedbackRecord {
    /// Identifies the finding to which this disposition applies.
    pub finding_id: String,
    /// Selects the human decision.
    pub disposition: FeedbackDisposition,
    /// Carries replacement finding bytes when the author edits a finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<EditedFinding>,
    /// Supplies a validated missing finding when its disposition is `missed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed_finding: Option<Finding>,
    /// Carries an explicit rejection confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_rejection: Option<RejectionConfirmation>,
    /// Carries the exact reader consequence for a flat CLI confirmation record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_consequence: Option<String>,
    /// Records the human explanation for auditability.
    #[serde(default)]
    pub rationale: String,
}

/// Enumerates dispositions that a human can explicitly apply to a finding.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum FeedbackDisposition {
    /// Keeps the validated finding unchanged.
    Kept,
    /// Replaces validated finding content and invalidates stale confirmation.
    Edited,
    /// Removes the finding from active verdict participation.
    Dismissed,
    /// Records that the author expected to miss a finding.
    Missed,
    /// Confirms the exact reader consequence for an active finding.
    #[serde(alias = "confirmed-reject")]
    ConfirmedReject,
}

/// Contains the fields that an author may change without changing finding identity.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct EditedFinding {
    /// Replaces the concise finding summary.
    pub summary: String,
    /// Replaces the exact consequence used in the confirmation binding.
    pub reader_consequence: String,
    /// Replaces the suggested rewrite when supplied.
    #[serde(default)]
    pub proposed_rewrite: Option<String>,
}

/// States the current ordered Understandability Verdict result.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Verdict {
    /// Names the applicable state-machine outcome.
    pub value: VerdictValue,
    /// Recommends human rejection only while a rejection-level finding awaits review.
    pub rejection_recommended: bool,
    /// Identifies the mutually exclusive ordered rule that selected the result.
    pub rule: u8,
}

/// Enumerates mutually exclusive understandability outcomes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum VerdictValue {
    /// Semantic review has not completed.
    NotAssessed,
    /// The reader consequence is confirmed by a human as rejection-worthy.
    RejectNotUnderstandableEnough,
    /// One or more active findings require targeted changes.
    TargetedEditsNeeded,
    /// Completed review found no active material issue.
    NoMaterialIssueFound,
}

/// Supplies a zero-or-more semantic finding producer payload.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct FindingsInput {
    /// Identifies semantic producer grammar without imposing the audit-state version.
    pub schema_version: u32,
    /// Marks producer completion explicitly when supplied.
    #[serde(default)]
    pub semantic_review_completed: bool,
    /// Records the nonempty unique checks executed by a completed producer.
    pub checks_run: Vec<CheckId>,
    /// Supplies the proposed evidence-backed findings.
    pub findings: Vec<Finding>,
}

#[cfg(test)]
mod tests {
    use crate::LineRange;

    #[test]
    fn line_range_rejects_unknown_fields() {
        let error = serde_json::from_value::<LineRange>(serde_json::json!({
            "startLine": 1,
            "endLine": 2,
            "unexpected": true
        }))
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));
    }
}
