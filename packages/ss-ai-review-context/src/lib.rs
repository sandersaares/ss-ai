//! Local capture and fingerprint operations for review workflows.
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

mod authorship;
mod capture;
mod diagnostics;
mod error;
mod json;
mod producer;
mod query;
mod request;

pub use authorship::{write_comment_authorship, write_comment_authorship_current};
pub use capture::{
    decode_file_text, evidence_hash, parse_capture_bytes, read_capture, snapshot_id,
    validate_capture_version,
};
pub use diagnostics::{
    DiagnosticsSummary, committed_diagnostics_paths, complete_diagnostic, decode_workflow_text,
    increment_diagnostic, increment_diagnostic_with_activity, parse_json as parse_workflow_json,
    read_diagnostics, read_diagnostics_summary,
};
pub use json::{bytes_hash, document_hash, parse_text, powershell_json};
pub use producer::{CapturePreparation, canonical_capture_from_evidence, prepare_capture};
pub use query::{normalize_options, query};
pub use request::{SavedRequestAction, prepare, prepare_failure, read_saved};
