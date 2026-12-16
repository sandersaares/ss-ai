//! Flag-aware validation for command-line filesystem inputs.

use std::path::Path;

use ohno::AppError;
use ss_ai_runtime::{caused_by, classification, require_existing_directory};

/// Validates an existing-directory argument while preserving the CLI flag in diagnostics.
pub(crate) fn require_directory_arg(flag: &str, path: &Path) -> Result<(), AppError> {
    require_existing_directory(path).map_err(|error| {
        caused_by(
            classification(&error),
            format!("{flag} must be an existing directory: '{}'", path.display()),
            error,
        )
        .into()
    })
}
