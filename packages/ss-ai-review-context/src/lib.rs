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
mod schema_contracts;
mod worker_assignment;

pub use authorship::{
    CommentAuthorship, CommentAuthorshipDecision, CommentAuthorshipKind, CommentAuthorshipOrigin,
    write_comment_authorship_current,
};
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
pub use worker_assignment::{
    WORKER_ASSIGNMENT_SCHEMA_VERSION, WorkerAssignment, WorkerDocument, WorkerPhase,
};

/// Generates the review-context-owned Draft 2020-12 contract schemas in memory.
#[must_use]
pub fn generated_contract_schemas() -> std::collections::BTreeMap<&'static str, serde_json::Value> {
    use schema_contracts::{
        InputDiagnostics, PullRequestIdentity, QueryOptions, QueryPage, QueryRequest,
        SharedReadPackedPage, SharedReadPage,
    };

    [
        (
            "inputDiagnostics",
            schemars::schema_for!(InputDiagnostics).to_value(),
        ),
        (
            "pullRequestIdentity",
            schemars::schema_for!(PullRequestIdentity).to_value(),
        ),
        (
            "sharedReadPage",
            schemars::schema_for!(SharedReadPage).to_value(),
        ),
        (
            "sharedReadPackedPage",
            schemars::schema_for!(SharedReadPackedPage).to_value(),
        ),
        (
            "queryOptions",
            schemars::schema_for!(QueryOptions).to_value(),
        ),
        ("queryPage", schemars::schema_for!(QueryPage).to_value()),
        (
            "queryRequest",
            schemars::schema_for!(QueryRequest).to_value(),
        ),
        (
            "workerAssignment",
            schemars::schema_for!(WorkerAssignment).to_value(),
        ),
        (
            "commentAuthorship",
            schemars::schema_for!(CommentAuthorship).to_value(),
        ),
    ]
    .into_iter()
    .collect()
}
