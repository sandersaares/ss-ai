//! Deterministic state, extraction, validation, and reporting for documentation audits.
//!
//! This private workspace crate owns source attribution and audit state while the
//! skill owns semantic judgment. Public items only connect sibling workspace
//! crates and their tests.
#![cfg_attr(docsrs, feature(doc_cfg))]

mod diff;
mod model;
mod prose;
mod report;
mod state;
mod triggers;
mod validate;

pub use diff::FileInput;
pub(crate) use diff::{from_files, from_git};
pub use model::{
    AuditState, Axis, CheckId, CheckOutcome, CheckResult, Comparison, ComparisonKind,
    EditedFinding, EvidenceSnapshot, EvidenceSpan, FeedbackDisposition, FeedbackRecord, Finding,
    FindingsInput, Genre, Glossary, MechanicalInput, MechanicalStatus, ProseMetrics,
    ProvisionalConcept, ReadingUnit, RejectionConfirmation, STATE_VERSION, SemanticReviewStatus,
    SupportingSource, Verdict, VerdictValue,
};
pub use prose::extract_prose;
pub(crate) use prose::{measure, word_count};
pub(crate) use report::render;
pub use state::{
    initialize_files, initialize_git, record_feedback_file, render as render_state,
    validate_findings_file,
};
pub(crate) use triggers::evaluate;
pub(crate) use validate::{mechanical_status, record_feedback, validate_findings};
