//! Deterministic inventory and resumable classification support for test audits.
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod assignment;
mod batch;
mod compare;
mod coverage;
mod inventory;
mod model;
mod report;
mod scan;
mod state;
mod submission;
mod viewer;

pub use assignment::{
    AUDIT_ASSIGNMENT_SCHEMA_VERSION, AuditAssignment, AuditAssignmentAuthority,
    PrepareAssignmentOptions, PrepareAssignmentResult, prepare_assignment,
};
pub use batch::{DEFAULT_BATCH_SIZE, advance, next_batch, record_batch, submit};
pub use compare::compare;
pub use inventory::{
    initialize, initialize_from_diff, initialize_from_diff_comparison, initialize_from_refs,
    initialize_with_corrections, initialize_with_profile, reinitialize, review_candidates,
};
pub use report::{report, report_with_review};
pub use state::{inspect_assertion, inspect_evidence, search, search_many};
pub use viewer::rerender_viewer;
