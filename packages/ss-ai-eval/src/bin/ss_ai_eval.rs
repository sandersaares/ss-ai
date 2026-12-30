//! Entry point for developer-only evaluation grading and fixture preparation.

use std::env;
use std::process::ExitCode;

use mimalloc::MiMalloc;

/// Uses the repository's application allocator policy.
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() -> ExitCode {
    match ss_ai_eval::run_cli(env::args_os()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("eval error: {error}");
            ExitCode::FAILURE
        }
    }
}
