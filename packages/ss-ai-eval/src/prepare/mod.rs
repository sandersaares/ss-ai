//! Deterministic fixture preparation for Waza evaluations.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde_json::Value;
use ss_ai_runtime::{ErrorKind, fail};

#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::{symlink_dir, symlink_file};

pub mod review_deep;
pub mod review_hello_robots;
pub mod review_phase3;
pub mod review_proactor;

pub(crate) fn checkout_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the eval crate has a workspace parent")
        .to_path_buf()
}

pub(crate) fn output_root(requested: Option<&Path>, default: &Path) -> Result<PathBuf, AppError> {
    crate::paths::normalize_path(requested.unwrap_or(default))
}

pub(crate) fn find_on_path(executable: &str) -> Result<PathBuf, AppError> {
    let executable = if cfg!(windows) {
        format!("{executable}.exe")
    } else {
        executable.to_owned()
    };
    for directory in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        let candidate = directory.join(&executable);
        if candidate.is_file() {
            return crate::paths::canonicalize_path(&candidate);
        }
    }
    Err(fail(
        ErrorKind::InvalidState,
        format!("Cannot find {executable} on PATH"),
    ))
}

pub(crate) fn write_json(path: &Path, value: &Value) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_vec(value)?)?;
    Ok(())
}

pub(crate) fn copy_directory(source: &Path, destination: &Path) -> Result<(), AppError> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_directory(&entry.path(), &target)?;
        } else if kind.is_symlink() {
            copy_symlink(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(source: &Path, destination: &Path) -> Result<(), AppError> {
    symlink(fs::read_link(source)?, destination)?;
    Ok(())
}

#[cfg(windows)]
fn copy_symlink(source: &Path, destination: &Path) -> Result<(), AppError> {
    let target = fs::read_link(source)?;
    let metadata = fs::metadata(source)?;
    if metadata.is_dir() {
        symlink_dir(target, destination)?;
    } else {
        symlink_file(target, destination)?;
    }
    Ok(())
}

pub(crate) fn required_value_path(value: &Value, name: &str) -> Result<PathBuf, AppError> {
    value
        .get(name)
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| fail(ErrorKind::InvalidState, format!("Worker omitted {name}")))
}

pub(crate) fn file_name_text(path: &Path, fallback: &str) -> String {
    path.file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(fallback)
        .to_owned()
}
