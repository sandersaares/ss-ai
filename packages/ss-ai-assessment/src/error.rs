//! Distinct assessment invariants with existing application recovery classifications.

/// A source inventory or judgment operation could not complete.
///
/// This aggregate is an internal workspace boundary, not a supported SDK.
#[ohno::error]
pub struct AssessmentError;

// The classification remains in the source chain so application callers retain
// their existing recovery categories without making error kinds a public API.
macro_rules! classified_error {
    ($name:ident, $kind:expr, $message:literal) => {
        #[ohno::error]
        pub(crate) struct $name;

        impl $name {
            pub(crate) fn classified() -> AssessmentError {
                Self::caused_by(ss_ai_runtime::fail($kind, $message).into_std_error()).into()
            }
        }

        impl From<$name> for AssessmentError {
            fn from(error: $name) -> Self {
                Self::caused_by(error)
            }
        }
    };
}

classified_error!(
    MissingCumulativeRationale,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Missing cumulative rationale"
);
classified_error!(
    MissingSignificantConclusion,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Partial completion requires a supported significant change judgment"
);
classified_error!(
    InvalidAssessmentBinding,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Assessment binding, context selection, or completion is invalid"
);
classified_error!(
    InvalidSourceEvidence,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Source evidence does not match the captured inventory"
);
classified_error!(
    InvalidContextRange,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Context range must contain complete existing captured-source lines"
);
classified_error!(
    InvalidContextBinding,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Source context binding changed"
);
classified_error!(
    InvalidUnitManifest,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Invalid exact evidence unit manifest"
);
classified_error!(
    UnknownUnit,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Unknown evidence unit"
);
classified_error!(
    MissingDiscussionObservation,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Record the discussion observation before cumulative assessment"
);
classified_error!(
    InvalidCheckpointNote,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Semantic records require nonempty observations and exact evidence; cumulative interactions belong in the final reasoning or unresolved concerns"
);
classified_error!(
    MissingExactEvidence,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Semantic work requires exact native evidence, not only summaries"
);
classified_error!(
    UnknownCheck,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Unknown or stale concern or interaction"
);
classified_error!(
    UnresolvedCheck,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Every concern and interaction requires an evidence-backed disposition"
);
classified_error!(
    NoCheckpointProgress,
    ss_ai_runtime::ErrorKind::InvalidState,
    "A planned checkpoint requires newly completed immutable work"
);
classified_error!(
    StaleAggregate,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Aggregate dependencies are missing or stale"
);
classified_error!(
    InvalidAggregateDependency,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Judgment contains a prohibited semantic dependency"
);

/// Reconstruction failures keep their parser diagnostic without becoming opaque evidence.
#[ohno::error]
pub(crate) struct InvalidSourcePatch;

impl InvalidSourcePatch {
    pub(crate) fn from_error(error: ss_ai_git::ExactPatchError) -> AssessmentError {
        AssessmentError::caused_by(Self::caused_by(ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Invalid exact source patch",
            error,
        )))
    }
}
classified_error!(
    ReadBeyondEvidence,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Evidence read exceeds captured content"
);
classified_error!(
    ChangedAssessmentDigest,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Completed assessment digest changed"
);
classified_error!(
    NoncontiguousRead,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Evidence reads require contiguous snapshot-bound offsets"
);
classified_error!(
    ReadOffsetOverflow,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Evidence offset overflow"
);
classified_error!(
    ImmutableAssessment,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Completed assessments are immutable"
);
classified_error!(
    StaleJudgment,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Judgment changed; refresh its previous digest before replacing it"
);
classified_error!(
    StaleAssessment,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Assessment changed; refresh its state token before submitting the batch"
);
classified_error!(
    StaleReadToken,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Required evidence changed; refresh the read token"
);
classified_error!(
    StaleReadContent,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Evidence content changed; restart the read from its first page"
);
classified_error!(
    MissingReadContentDigest,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Continuing a mutable evidence record requires its content digest"
);
classified_error!(
    MutableReadRequiresBatch,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Continue mutable evidence through a batch with its content digest"
);
classified_error!(
    DuplicateBatchItem,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Batch references and change identifiers must be distinct"
);
classified_error!(
    EmptyBatch,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Batch must contain at least one item"
);
classified_error!(
    ZeroReadLimit,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Evidence reads require a positive character limit"
);
classified_error!(
    InvalidBatchJudgment,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "A judgment batch cannot contain a cumulative judgment"
);
classified_error!(
    IncompleteEvidenceReads,
    ss_ai_runtime::ErrorKind::IncompleteState,
    "Required immutable evidence could not be materialized into the bounded response"
);
classified_error!(
    UnreadSelfAuthoredRequests,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Complete delivery of discussion or self-authored requests is required before refusing renewal"
);
classified_error!(
    InvalidSelfAuthoredExemption,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Self-authored exemption is not backed by eligible immutable request evidence"
);
classified_error!(
    OversizedResponse,
    ss_ai_runtime::ErrorKind::EvidenceDelivery,
    "Assessment metadata exceeds the bounded response budget; retain incomplete work without publishing a semantic refusal"
);
classified_error!(
    OversizedContextBatch,
    ss_ai_runtime::ErrorKind::BatchTooLarge,
    "Context registration response exceeds the bounded response budget; retry with smaller batches"
);
classified_error!(
    MissingJudgmentEvidence,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Judgment requires a rationale and evidence"
);
classified_error!(
    RepeatedJudgmentEvidence,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Repeated judgment evidence"
);
classified_error!(
    MissingCumulativeEvidence,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Cumulative judgment requires policy and discussion evidence"
);
classified_error!(
    UnknownChange,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Unknown change identifier"
);
classified_error!(
    UncitedChange,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Change judgment must cite its required patch reference"
);
classified_error!(
    UnavailableSource,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Unavailable source content cannot support reapproval"
);
classified_error!(
    IncompleteCoverage,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Assessment lacks exact change and cumulative coverage"
);
classified_error!(
    InvalidReference,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Invalid evidence reference"
);
classified_error!(
    UnknownEvidenceChange,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Unknown evidence change"
);
classified_error!(
    UnknownEvidenceSide,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Unknown evidence side"
);
classified_error!(
    UnreadableEvidence,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "This captured source side has no readable text"
);
classified_error!(
    IncompleteInventory,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Incomplete or contradictory source inventory"
);
classified_error!(
    InvalidChangeId,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Invalid or repeated change ID"
);
classified_error!(
    InvalidChangeShape,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Invalid changed-path shape"
);
classified_error!(
    ContradictoryChange,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Contradictory source change"
);
classified_error!(
    InvalidInventorySide,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Invalid inventory side"
);
classified_error!(
    InvalidCommit,
    ss_ai_runtime::ErrorKind::Service,
    "Invalid GitHub commit identifier"
);
classified_error!(
    InvalidFocusAreaBinding,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Invalid focus-area binding"
);
classified_error!(
    UnknownFocusArea,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Unknown focus-area identifier"
);
classified_error!(
    FocusAreaCheckNotPending,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Assessment is not awaiting focus-area verdicts"
);
classified_error!(
    IncompleteFocusAreaChecks,
    ss_ai_runtime::ErrorKind::InvalidState,
    "Bound focus areas have an incomplete verdict sequence"
);
classified_error!(
    OutOfOrderFocusArea,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Focus-area verdict does not match the next queued focus area"
);
classified_error!(
    InvalidFocusAreaVerdict,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "Invalid focus-area verdict"
);
classified_error!(
    MissingViolationEvidence,
    ss_ai_runtime::ErrorKind::InvalidInput,
    "A significant focus-area verdict requires violations and evidence"
);

// JSON serialization errors keep the same unclassified application fallback.
impl From<serde_json::Error> for AssessmentError {
    fn from(error: serde_json::Error) -> Self {
        Self::caused_by(error)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ohno::AppError;
    use ss_ai_runtime::classification;

    use crate::{
        Assessment, Change, Inventory, SELF_AUTHORED_REQUEST_SCHEMA_VERSION,
        SelfAuthoredRequestDocument, change_id,
    };

    use super::{AssessmentError, InvalidSourcePatch};

    /// Confirms the application's recovery category at the public error boundary.
    fn assert_failure(error: AssessmentError, expected_kind: ss_ai_runtime::ErrorKind) {
        let error: AppError = error.into();
        assert_eq!(classification(&error), expected_kind);
    }

    /// Supplies the empty extraction used by direct protocol fixtures.
    fn empty_self_authored_requests(
        snapshot: &str,
        discussion: &str,
    ) -> SelfAuthoredRequestDocument {
        SelfAuthoredRequestDocument {
            schema_version: SELF_AUTHORED_REQUEST_SCHEMA_VERSION,
            snapshot_digest: snapshot.to_owned(),
            discussion_digest: crate::assessment::document_digest(discussion),
            authenticated_account_id: String::new(),
            approval_anchor_review_id: String::new(),
            approval_anchor_timestamp: String::new(),
            commit_timestamps: BTreeMap::new(),
            change_commits: BTreeMap::new(),
            requests: Vec::new(),
            excluded_chronology_diagnostics: Vec::new(),
        }
    }

    /// Supplies a complete empty comparison so each test can isolate one invariant.
    fn inventory() -> Inventory {
        Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "c".repeat(40),
            target_projection: None,
            changes: Vec::new(),
            complete: true,
        }
    }

    #[test]
    fn inventory_failures_keep_distinct_types_and_categories() {
        let mut inventory = inventory();
        inventory.complete = false;
        assert_failure(
            inventory.validate().unwrap_err(),
            ss_ai_runtime::ErrorKind::InvalidState,
        );
        inventory.complete = true;
        inventory.old_commit = "bad".to_owned();
        assert_failure(
            inventory.validate().unwrap_err(),
            ss_ai_runtime::ErrorKind::Service,
        );
        inventory.old_commit = "a".repeat(40);
        inventory.new_tree = "d".repeat(40);
        inventory.changes.push(Change {
            id: "bad".to_owned(),
            kind: "M".to_owned(),
            old: None,
            new: None,
        });
        assert_failure(
            inventory.validate().unwrap_err(),
            ss_ai_runtime::ErrorKind::InvalidState,
        );
        inventory.changes.first_mut().unwrap().id = change_id("M", None, None).unwrap();
        assert_failure(
            inventory.validate().unwrap_err(),
            ss_ai_runtime::ErrorKind::InvalidState,
        );
    }

    #[test]
    fn assessment_failures_keep_distinct_types_and_categories() {
        let mut assessment = Assessment::new_direct_with_self_requests(
            inventory(),
            &[],
            "snapshot",
            "policy",
            "discussion",
            empty_self_authored_requests("snapshot", "discussion"),
        )
        .unwrap();
        assert_failure(
            assessment.finish("policy", "discussion").unwrap_err(),
            ss_ai_runtime::ErrorKind::InvalidState,
        );
        assert_failure(
            assessment
                .read("invalid", 0, 1, "policy", "discussion")
                .unwrap_err(),
            ss_ai_runtime::ErrorKind::InvalidInput,
        );
    }

    #[test]
    fn source_patch_failure_preserves_the_classification() {
        let parser = ss_ai_git::validate_patch("", "old\n", "new\n").unwrap_err();
        let error = InvalidSourcePatch::from_error(parser);
        let error: AppError = error.into();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
    }
}
