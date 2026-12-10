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
    BatchReadItem, BatchReadRequest, Disposition, Judgment,
};
pub use checkpoint::Note;
pub use conclusions::{ConclusionGroup, FinalSynthesis, GroupedConclusions};
pub use error::AssessmentError;
pub use instructions::{InstructionBatchRef, InstructionBatchVerdict};
pub use objects::{Change, Content, Inventory, Side, TargetProjection, change_id, commit};
pub use source::{ContextRequest, SourceSide};

use serde::{Deserialize, Deserializer};

/// Requires nullable record fields to be present in serialized evidence.
fn required_optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

mod assessment;
mod checkpoint;
mod conclusions;
mod error;
mod instructions;
mod objects;
mod source;
mod units;
