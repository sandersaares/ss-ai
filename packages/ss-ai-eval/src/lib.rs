//! Developer-only deterministic support for Waza evaluation grading and preparation.

pub mod check;
pub mod expect;
pub mod grade;
pub mod paths;
pub mod prepare;
pub mod waza;

pub use cli::run_cli;

mod cli;
