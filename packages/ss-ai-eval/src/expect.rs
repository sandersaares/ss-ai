//! Strict JSON expectation loading shared by eval graders.

use std::fs;
use std::path::Path;

use ohno::AppError;
use serde::de::DeserializeOwned;

/// Loads one typed expectation document.
///
/// Callers should annotate their expectation type with
/// `#[serde(deny_unknown_fields)]` so schema drift fails closed.
pub fn load_expectation<T: DeserializeOwned>(path: &Path) -> Result<T, AppError> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
