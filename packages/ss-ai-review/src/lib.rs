//! Provider-backed review and reapproval operations for skills.
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

mod ado_approval;
mod ado_capture;
mod ado_publication;
mod api;
mod approval;
mod assessment {
    pub(crate) use ss_ai_assessment::Assessment;
}
mod assessment_budget;
mod capture;
mod clock;
mod command;
mod discovery;
mod discussion;
mod final_review;
mod final_review_ado;
mod final_review_github;
mod final_review_transaction;
mod focus_areas;
mod github_approval;
mod github_capture;
mod identity;
mod journal;
mod json;
mod objects;
mod overview;
mod overview_ado;
mod overview_github;
mod overview_snapshot;
mod overview_transaction;
mod publication;
mod readers;
mod renewal;
mod review_notice;
mod selection;
mod target;
mod tracker_ado;
mod tracker_body;
mod tracker_github;
mod tracker_publication;
mod tracker_target;
mod tracker_transaction;
mod transport;

mod error {
    pub(crate) use ss_ai_runtime::{ErrorKind, caused_by, classification, fail};
}

pub use capture::{capture_target, collect_capture};
#[doc(hidden)]
pub use command::help as command_help;
#[doc(hidden)]
pub use command::parse_command_args;
pub use command::{run, run_in};
pub use final_review::{FinalReviewInput, final_review_check_prior, publish_final_review};
pub use focus_areas::generated_focus_area_batch_assignment_schema;
#[cfg(any(test, feature = "private-fuzz"))]
#[doc(hidden)]
pub const MAX_GITHUB_COMMENTS_PER_REVIEW: usize =
    final_review_transaction::MAX_GITHUB_COMMENTS_PER_REVIEW;
pub use overview::{OverviewInput, publish_overview};
#[doc(hidden)]
pub use overview_snapshot::overview_text_is_publishable;
pub use readers::{
    SelectionCycleClaimRead, SelectionCycleDiagnosticRead, SelectionCycleRead,
    SelectionCycleTargetRead, read_confirmed_cycle,
};
pub use ss_ai_review_workflow::{
    anchors::{AnchorSide, ResolvedAnchor},
    review_publication_plan::{PublicationOperation, PublicationPlan, PublicationPlanItem},
    tracker_publication_plan::{TrackerPublicationItem, TrackerPublicationPlan},
};
pub use ss_ai_runtime::{
    Clock, ErrorKind, NativeProcess, Process, ProcessOutput, SystemClock, classification,
};
#[cfg(any(test, feature = "private-fuzz"))]
#[doc(hidden)]
pub use tracker_body::fuzz_tracker_body;
pub use tracker_publication::{
    TrackerAcceptance, TrackerPublicationInput, publish_tracker_items,
    tracker_publication_check_prior,
};
pub use tracker_target::{resolve_tracker_target, validate_tracker_arguments};
#[cfg(any(test, feature = "private-fuzz"))]
#[doc(hidden)]
pub use tracker_transaction::fuzz_tracker_transaction;
pub use transport::{Http, HttpError, HttpResponse, NativeHttp};

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod transport_migration_tests;
