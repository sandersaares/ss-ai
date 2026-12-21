//! Command composition for the internal skills utility; not a supported SDK.
#![cfg_attr(docsrs, feature(doc_cfg))]

mod cargo;
mod command;
mod context;
mod final_review;
mod overview;
mod read_spill;
mod schemas;
mod test_audit;
mod tracker;
mod validation;
mod workflow;

pub use cargo::run as run_cargo;
pub use command::{parse_command_args, run, run_in};
pub use context::run as run_context;
pub use read_spill::run as run_read_spill;
pub use schemas::{
    SchemaArtifact, generated_schema_artifacts, render_schema, write_generated_schemas,
};
pub use ss_ai_review::{
    Clock, ErrorKind, Http, HttpError, HttpResponse, NativeHttp, NativeProcess, Process,
    ProcessOutput, SystemClock, classification,
};
pub use test_audit::run as run_test_audit;
pub use workflow::run as run_workflow;
