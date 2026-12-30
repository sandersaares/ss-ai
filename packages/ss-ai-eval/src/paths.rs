//! Cross-platform path normalization and deterministic file identity helpers.

use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use sha2::{Digest, Sha256};
use ss_ai_runtime::{ErrorKind, fail};
use url::Url;

/// Removes a Windows extended-length `\\?\` prefix for portable comparisons.
#[must_use]
pub fn strip_windows_extended_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(stripped) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{stripped}"))
    } else if let Some(stripped) = text.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

/// Decodes an absolute `file://` URI into a platform path.
pub fn path_from_file_uri(uri: &str) -> Result<PathBuf, AppError> {
    let url = Url::parse(uri)?;
    if url.scheme() != "file" {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!("Expected a file URI, got scheme '{}'", url.scheme()),
        ));
    }
    url.to_file_path()
        .map_err(|()| fail(ErrorKind::InvalidInput, "File URI does not identify a path"))
}

/// Canonicalizes an existing path and removes a Windows extended-length prefix.
pub fn canonicalize_path(path: &Path) -> Result<PathBuf, AppError> {
    Ok(strip_windows_extended_prefix(&path.canonicalize()?))
}

/// Produces a lexical absolute path without requiring the path to exist.
pub fn normalize_path(path: &Path) -> Result<PathBuf, AppError> {
    let absolute = std::path::absolute(path)?;
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(strip_windows_extended_prefix(&normalized))
}

/// Compares existing paths by filesystem identity rather than spelling.
pub fn same_file(left: &Path, right: &Path) -> Result<bool, AppError> {
    Ok(same_file::is_same_file(left, right)?)
}

/// Returns whether `child` is lexically contained by `parent`.
pub fn is_within(child: &Path, parent: &Path) -> Result<bool, AppError> {
    Ok(normalize_path(child)?.starts_with(normalize_path(parent)?))
}

/// Computes a lowercase hexadecimal SHA-256 digest for one existing file.
pub fn sha256_file(path: &Path) -> Result<String, AppError> {
    let mut reader = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let bytes = buffer
            .get(..count)
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Read count exceeded hash buffer"))?;
        digest.update(bytes);
    }
    Ok(format!("{:x}", digest.finalize()))
}
