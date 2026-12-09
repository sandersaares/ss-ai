//! Shared runtime boundaries for internal skills operations.
#![cfg_attr(docsrs, feature(doc_cfg))]

mod clock;
mod error;
mod file;
mod output;
mod process;
mod text;

pub use clock::{Clock, SystemClock};
pub use error::{Failure, caused_by, classification, fail};
pub use file::{FileTransaction, LockMode, ResourceLock, read_bytes};
pub use output::{DEFAULT_OUTPUT_BUDGET_BYTES, emit_bounded_json};
pub use process::{NativeProcess, Process, ProcessOutput};
pub use text::decode_text_with_bom;
