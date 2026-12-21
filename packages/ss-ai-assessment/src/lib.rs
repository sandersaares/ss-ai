//! Source change coverage and judgments for approval assessment.
#![cfg_attr(docsrs, feature(doc_cfg))]
#![allow(
    clippy::exhaustive_enums,
    clippy::exhaustive_structs,
    clippy::partial_pub_fields,
    reason = "Internal record types define closed, validated workflow schemas"
)]

pub use assessment::{
    Assessment, AssessmentEvidence, AssessmentState, BatchJudgmentItem, BatchJudgmentRequest,
    BatchReadItem, BatchReadRequest, Disposition, Judgment, RESPONSE_BYTES,
};
pub use conclusions::{ConclusionGroup, FinalSynthesis, GroupedConclusions};
pub use error::AssessmentError;
pub use focus_areas::{
    FOCUS_AREA_BATCH_SIZE, FocusAreaBatchVerdict, FocusAreaBatchVerdictInput, FocusAreaBinding,
    FocusAreaRef, FocusAreaVerdict, FocusAreaVerdictInput, FocusAreaViolation,
    generated_focus_area_contract_schemas,
};
pub use objects::{
    Change, ChronologyExclusionDiagnostic, Content, Inventory,
    SELF_AUTHORED_REQUEST_SCHEMA_VERSION, SelfAuthoredExemption, SelfAuthoredRequest,
    SelfAuthoredRequestDocument, SelfAuthoredRequestKind, Side, TargetProjection, change_id,
    commit,
};
pub use source::{ContextRequest, SourceSide};

use serde::{Deserialize, Deserializer, de::Error as _};

/// Requires nullable record fields to be present in serialized evidence.
fn required_optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// Requires a record field to contain a value even though its construction state is optional.
fn required_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)?
        .map(Some)
        .ok_or_else(|| D::Error::custom("field must not be null"))
}

mod assessment;
mod checkpoint;
mod conclusions;
mod error;
mod focus_areas;
mod objects;
mod source;
mod units;
