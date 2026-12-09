//! Distinct assessment invariants with existing application recovery classifications.

/// A source inventory or judgment operation could not complete.
///
/// This aggregate is an internal workspace boundary, not a supported SDK.
#[ohno::error]
pub struct AssessmentError;

// The classification remains in the source chain so application callers retain
// their existing recovery categories without making error kinds a public API.
macro_rules! classified_error {
    ($name:ident, $kind:literal, $message:literal) => {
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
    "invalidState",
    "Missing cumulative rationale"
);
classified_error!(
    MissingSignificantConclusion,
    "invalidState",
    "Partial completion requires a supported significant change judgment"
);
classified_error!(
    InvalidAssessmentBinding,
    "invalidState",
    "Assessment binding, context selection, or completion is invalid"
);
classified_error!(
    InvalidSourceEvidence,
    "invalidState",
    "Source evidence does not match the captured inventory"
);
classified_error!(
    InvalidContextRange,
    "invalidInput",
    "Context range must contain complete existing captured-source lines"
);
classified_error!(
    InvalidContextBinding,
    "invalidState",
    "Source context binding changed"
);
classified_error!(
    InvalidUnitManifest,
    "invalidState",
    "Invalid exact evidence unit manifest"
);
classified_error!(UnknownUnit, "invalidInput", "Unknown evidence unit");
classified_error!(
    MissingDiscussionObservation,
    "invalidState",
    "Record the discussion observation before cumulative assessment"
);
classified_error!(
    InvalidCheckpointNote,
    "invalidInput",
    "Semantic records require nonempty observations and exact evidence; cumulative interactions belong in the final reasoning or unresolved concerns"
);
classified_error!(
    MissingExactEvidence,
    "invalidState",
    "Semantic work requires exact native evidence, not only summaries"
);
classified_error!(
    UnknownCheck,
    "invalidInput",
    "Unknown or stale concern or interaction"
);
classified_error!(
    UnresolvedCheck,
    "invalidState",
    "Every concern and interaction requires an evidence-backed disposition"
);
classified_error!(
    NoCheckpointProgress,
    "invalidState",
    "A planned checkpoint requires newly completed immutable work"
);
classified_error!(
    StaleAggregate,
    "invalidState",
    "Aggregate dependencies are missing or stale"
);
classified_error!(
    InvalidAggregateDependency,
    "invalidInput",
    "Judgment contains a prohibited semantic dependency"
);

/// Reconstruction failures keep their parser diagnostic without becoming opaque evidence.
#[ohno::error]
pub(crate) struct InvalidSourcePatch;

impl InvalidSourcePatch {
    pub(crate) fn from_error(error: ss_ai_git::ExactPatchError) -> AssessmentError {
        AssessmentError::caused_by(Self::caused_by(ss_ai_runtime::caused_by(
            "invalidState",
            "Invalid exact source patch",
            error,
        )))
    }
}
classified_error!(
    ReadBeyondEvidence,
    "invalidState",
    "Evidence read exceeds captured content"
);
classified_error!(
    ChangedAssessmentDigest,
    "invalidState",
    "Completed assessment digest changed"
);
classified_error!(
    NoncontiguousRead,
    "invalidInput",
    "Evidence reads require contiguous snapshot-bound offsets"
);
classified_error!(
    ReadOffsetOverflow,
    "invalidInput",
    "Evidence offset overflow"
);
classified_error!(
    ImmutableAssessment,
    "invalidState",
    "Completed assessments are immutable"
);
classified_error!(
    OnlyDiscussionObservation,
    "invalidInput",
    "Direct assessments accept only the discussion observation, not transport-unit notes"
);
classified_error!(
    StaleJudgment,
    "invalidState",
    "Judgment changed; refresh its previous digest before replacing it"
);
classified_error!(
    StaleAssessment,
    "invalidState",
    "Assessment changed; refresh its state token before submitting the batch"
);
classified_error!(
    StaleReadToken,
    "invalidState",
    "Required evidence changed; refresh the read token"
);
classified_error!(
    StaleReadContent,
    "invalidState",
    "Evidence content changed; restart the read from its first page"
);
classified_error!(
    MissingReadContentDigest,
    "invalidInput",
    "Continuing a mutable evidence record requires its content digest"
);
classified_error!(
    MutableReadRequiresBatch,
    "invalidInput",
    "Continue mutable evidence through a batch with its content digest"
);
classified_error!(
    DuplicateBatchItem,
    "invalidInput",
    "Batch references and change identifiers must be distinct"
);
classified_error!(
    EmptyBatch,
    "invalidInput",
    "Batch must contain at least one item"
);
classified_error!(
    ZeroReadLimit,
    "invalidInput",
    "Evidence reads require a positive character limit"
);
classified_error!(
    InvalidBatchJudgment,
    "invalidInput",
    "A judgment batch cannot contain a cumulative judgment"
);
classified_error!(
    IncompleteEvidenceReads,
    "invalidState",
    "Assessment requires complete policy, discussion, required patch, and requested context reads; inspect read progress and continue missing evidence, not semantic uncertainty"
);
classified_error!(
    OversizedResponse,
    "evidenceDelivery",
    "Assessment metadata exceeds the bounded response budget; retain incomplete work without publishing a semantic refusal"
);
classified_error!(
    OversizedContextBatch,
    "batchTooLarge",
    "Context registration response exceeds the bounded response budget; retry with smaller batches"
);
classified_error!(
    MissingJudgmentEvidence,
    "invalidState",
    "Judgment requires a rationale and evidence"
);
classified_error!(
    RepeatedJudgmentEvidence,
    "invalidState",
    "Repeated judgment evidence"
);
classified_error!(
    MissingCumulativeEvidence,
    "invalidState",
    "Cumulative judgment requires policy and discussion evidence"
);
classified_error!(UnknownChange, "invalidInput", "Unknown change identifier");
classified_error!(
    UncitedChange,
    "invalidState",
    "Change judgment must cite its required patch reference"
);
classified_error!(
    UnavailableSource,
    "invalidState",
    "Unavailable source content cannot support reapproval"
);
classified_error!(
    IncompleteCoverage,
    "invalidState",
    "Assessment lacks exact change and cumulative coverage"
);
classified_error!(
    InvalidReference,
    "invalidInput",
    "Invalid evidence reference"
);
classified_error!(
    UnknownEvidenceChange,
    "invalidInput",
    "Unknown evidence change"
);
classified_error!(UnknownEvidenceSide, "invalidInput", "Unknown evidence side");
classified_error!(
    UnreadableEvidence,
    "invalidInput",
    "This captured source side has no readable text"
);
classified_error!(
    IncompleteInventory,
    "invalidState",
    "Incomplete or contradictory source inventory"
);
classified_error!(
    InvalidChangeId,
    "invalidState",
    "Invalid or repeated change ID"
);
classified_error!(
    InvalidChangeShape,
    "invalidState",
    "Invalid changed-path shape"
);
classified_error!(
    ContradictoryChange,
    "invalidState",
    "Contradictory source change"
);
classified_error!(
    InvalidInventorySide,
    "invalidState",
    "Invalid inventory side"
);
classified_error!(InvalidCommit, "service", "Invalid GitHub commit identifier");
classified_error!(
    InvalidInstructionBatch,
    "invalidInput",
    "Invalid instruction batch binding or manifest input"
);
classified_error!(
    InstructionBatchDigestMismatch,
    "invalidInput",
    "Instruction batch verdict digest does not match the bound batch"
);
classified_error!(
    UnknownInstructionBatch,
    "invalidInput",
    "Unknown instruction batch identifier"
);
classified_error!(
    InstructionCheckNotPending,
    "invalidState",
    "Assessment is not awaiting instruction-guideline subtask verdicts"
);
classified_error!(
    IncompleteInstructionChecks,
    "invalidState",
    "All bound instruction batches must record verdicts before joining"
);
classified_error!(
    MissingPublicApiClassification,
    "invalidInput",
    "Final synthesis must explicitly declare publicApiChanges when instruction batches are bound"
);
classified_error!(
    ConflictingInstructionVerdict,
    "invalidState",
    "A different verdict is already recorded for this instruction batch"
);

// JSON serialization errors keep the same unclassified application fallback.
impl From<serde_json::Error> for AssessmentError {
    fn from(error: serde_json::Error) -> Self {
        Self::caused_by(error)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use ohno::AppError;
    use ss_ai_runtime::classification;

    use crate::{Assessment, Change, Inventory, change_id};

    use super::{
        AssessmentError, IncompleteCoverage, IncompleteInventory, InvalidChangeId,
        InvalidChangeShape, InvalidCommit, InvalidReference, InvalidSourcePatch, NoncontiguousRead,
    };

    /// Confirms both the owning invariant and the application's recovery category.
    fn assert_failure<T: Error + 'static>(error: AssessmentError, expected_kind: &str) {
        assert!(error.to_string().starts_with(&format!("{expected_kind}: ")));
        let error: AppError = error.into();
        assert!(error.find_source::<T>().is_some());
        assert_eq!(classification(&error), expected_kind);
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
        assert_failure::<IncompleteInventory>(inventory.validate().unwrap_err(), "invalidState");
        inventory.complete = true;
        inventory.old_commit = "bad".to_owned();
        assert_failure::<InvalidCommit>(inventory.validate().unwrap_err(), "service");
        inventory.old_commit = "a".repeat(40);
        inventory.new_tree = "d".repeat(40);
        inventory.changes.push(Change {
            id: "bad".to_owned(),
            kind: "M".to_owned(),
            old: None,
            new: None,
        });
        assert_failure::<InvalidChangeId>(inventory.validate().unwrap_err(), "invalidState");
        inventory.changes.first_mut().unwrap().id = change_id("M", None, None).unwrap();
        assert_failure::<InvalidChangeShape>(inventory.validate().unwrap_err(), "invalidState");
    }

    #[test]
    fn assessment_failures_keep_distinct_types_and_categories() {
        let mut assessment =
            Assessment::new_direct(inventory(), &[], "snapshot", "policy", "discussion").unwrap();
        assert_failure::<IncompleteCoverage>(
            assessment.finish("policy", "discussion").unwrap_err(),
            "invalidState",
        );
        assert_failure::<InvalidReference>(
            assessment
                .read("invalid", 0, 1, "policy", "discussion")
                .unwrap_err(),
            "invalidInput",
        );
        assert_failure::<NoncontiguousRead>(
            assessment
                .read("policy", 1, 1, "policy", "discussion")
                .unwrap_err(),
            "invalidInput",
        );
    }

    #[test]
    fn source_patch_failure_preserves_the_parser_error_and_classification() {
        let parser = ss_ai_git::validate_patch("", "old\n", "new\n").unwrap_err();
        let error = InvalidSourcePatch::from_error(parser);
        let error: AppError = error.into();
        assert!(error.find_source::<InvalidSourcePatch>().is_some());
        assert!(error.find_source::<ss_ai_git::ExactPatchError>().is_some());
        assert_eq!(classification(&error), "invalidState");
    }
}
