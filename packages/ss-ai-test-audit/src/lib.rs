//! Deterministic inventory and resumable classification support for test audits.
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod assignment;
mod batch;
mod compare;
mod coverage;
mod inventory;
mod model;
mod readers;
mod report;
mod scan;
mod schema;
mod state;
mod submission;
mod viewer;

pub use assignment::{
    AUDIT_ASSIGNMENT_SCHEMA_VERSION, AuditAssignment, AuditAssignmentAuthority,
    PrepareAssignmentOptions, prepare_assignment,
};
pub use batch::{DEFAULT_BATCH_SIZE, advance, next_batch, record_batch, submit};
pub use compare::compare;
pub use inventory::{
    initialize_from_diff_comparison, initialize_from_refs, initialize_with_profile, reinitialize,
    review_candidates,
};
pub use readers::{
    AuditCheckpointRead, AuditClassificationRead, AuditClassificationsRead, AuditReportLatestRead,
    AuditReportManifestRead, AuditReportSummaryRead, read_audit_checkpoint,
    read_audit_classifications, read_report_latest, read_report_manifest, read_report_summary,
};
pub use report::report;
pub use schema::generated_contract_schemas;
pub use state::{inspect_assertion, inspect_evidence, search_many};
pub use viewer::rerender_viewer;
