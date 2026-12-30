//! Developer-only deterministic support for Waza evaluation checks.

pub mod cargo_tidy;
pub mod check;
pub mod expect;
pub mod mutant_test;
pub mod paths;
pub mod waza;

pub use cli::run_cli;

mod cli;
