//! Deterministic state, extraction, validation, and reporting for documentation audits.
//!
//! This private workspace crate owns source attribution and audit state while the
//! skill owns semantic judgment. Public items only connect sibling workspace
//! crates and their tests.
#![cfg_attr(docsrs, feature(doc_cfg))]

mod diff;
mod model;
mod pr;
mod prose;
mod report;
mod scopes;
mod state;
mod validate;

pub use diff::FileInput;
pub(crate) use diff::{from_files, from_git};
pub use model::{
    AuditState, Axis, CheckId, Comparison, ComparisonKind, EditedFinding, EvidenceSpan,
    FeedbackDisposition, FeedbackRecord, Finding, FindingsInput, Genre, LineRange,
    ProvisionalConcept, ReadingUnit, RejectionConfirmation, STATE_VERSION, SemanticReviewStatus,
    SupportingSource, Verdict, VerdictValue,
};
pub use pr::{
    PullRequestCoordinates, PullRequestProvider, ResolvedPullRequest,
    canonical_repository_identity, parse_pr_url, resolve_and_fetch_pr, resolve_provider_comparison,
    select_matching_remote,
};
pub use prose::extract_prose;
pub(crate) use report::render;
pub use scopes::{full_document_scope, markdown_touched_scopes, rust_touched_scopes};
pub use state::{
    initialize_files, initialize_git, initialize_pr, record_feedback_file, render as render_state,
    validate_findings_file,
};
pub(crate) use validate::{record_feedback, validate_findings};
