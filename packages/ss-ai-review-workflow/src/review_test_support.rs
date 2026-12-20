//! Test-only constructors for real sealed precursor matrices.

use std::fs;
use std::path::PathBuf;

use ohno::AppError;
use ss_ai_runtime::Clock;

use crate::completion::{VerifyCompleteOptions, verify_terminal_mode};
use crate::report_tools;

/// Verifies only terminal completion authority for integration fixtures.
///
/// The complete command validates precursor phases separately. This helper lets
/// terminal-record tests isolate publication authority without reproducing
/// unrelated worker journals.
pub fn verify_completion_terminal(
    options: &VerifyCompleteOptions<'_>,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let session = fs::canonicalize(options.session_state).map_err(|error| {
        ss_ai_runtime::fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot resolve session state: {error}"),
        )
    })?;
    let mut failures = Vec::new();
    verify_terminal_mode(options, &session, clock, &mut failures);
    if failures.is_empty() {
        Ok(())
    } else {
        Err(ss_ai_runtime::fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            failures.join("\n"),
        ))
    }
}

/// Returns the nvm directory selected from the current environment.
///
/// The review test feature exposes this selection boundary so integration
/// fixtures can verify XDG and home fallback precedence without requiring a
/// POSIX shell on every supported platform.
#[must_use]
pub fn nvm_directory() -> Option<PathBuf> {
    report_tools::nvm_directory()
}
