//! Declarative, scenario-independent evaluation checks.

mod engine;
mod spec;
mod vars;

pub use engine::{execute_file, execute_spec, execute_spec_with_context};
#[expect(
    clippy::module_name_repetitions,
    reason = "CheckSpec is the canonical public name of the wire document"
)]
pub use spec::{
    Check, CheckSpec, CollectionFieldSet, JsonAssertion, JsonItemPredicate,
    JsonTranscriptPathSource, JsonTranscriptValueSource, KeyValueAssertion,
    ManifestAssignmentSource, ReceiptOccurrence, ReceiptPredicateSpec, ReceiptRequirement,
    VarBinding, VarSource,
};
