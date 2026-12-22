//! Immutable manifest-scoped worker inputs and private attempt outputs.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde_json::Value;
use ss_ai_review_context::powershell_json;
use ss_ai_runtime::{Clock, FileTransaction, LockMode, ResourceLock};

/// Describes one private attempt discovered while aggregating a phase.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Attempt {
    /// Zero-based attempt identity encoded by the filename.
    pub number: u64,
    /// Exact immutable attempt path.
    pub path: PathBuf,
    /// Parsed attempt payload.
    pub value: Value,
}

/// Publishes one worker result without replacing an earlier retry.
///
/// The caller selects the unique attempt ordinal before publication. Exclusive
/// creation makes overlapping launches observe a collision instead of replacing
/// an accepted attempt.
///
/// # Errors
///
/// Returns an error when serialization or exclusive file creation fails.
pub fn publish_attempt(
    output_directory: &Path,
    item_id: &str,
    attempt_number: u64,
    value: &Value,
    _clock: &dyn Clock,
) -> Result<PathBuf, AppError> {
    let directory = output_directory.join(item_id);
    let path = directory.join(format!("attempt-{attempt_number}.json"));
    publish_reserved_attempt(&path, value, _clock)
}

/// Publishes validated bytes to one exact ordinal reserved by an assignment.
///
/// The hard link makes final publication exclusive, while syncing the completed
/// file and its directory entry makes the attempt durable before reporting it.
///
/// # Errors
///
/// Returns an error when serialization, exclusive publication, or durability
/// synchronization fails.
pub fn publish_reserved_attempt(
    path: &Path,
    value: &Value,
    _clock: &dyn Clock,
) -> Result<PathBuf, AppError> {
    let directory = path
        .parent()
        .ok_or_else(|| io_invalid_path("Attempt path requires a parent"))?;
    fs::create_dir_all(directory).map_err(io_error)?;
    let bytes = powershell_json(value)?;
    let temporary = directory.join(format!(
        ".{}-{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io_invalid_path("Attempt path requires a Unicode filename"))?,
        uuid::Uuid::new_v4()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(io_error)?;
    let publish = (|| -> Result<(), std::io::Error> {
        file.write_all(bytes.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&temporary, path)?;
        fs::remove_file(&temporary)?;
        #[cfg(unix)]
        fs::File::open(directory)?.sync_all()?;
        Ok(())
    })();
    if publish.is_err() {
        _ = fs::remove_file(&temporary);
        publish.map_err(io_error)?;
    }
    Ok(path.to_owned())
}

/// Allocates the next ordinal after every existing attempt filename.
///
/// Malformed and partially written files still reserve their ordinal. A retry
/// therefore never collides with or conceals interrupted work.
///
/// # Errors
///
/// Returns an error when the item directory cannot be enumerated.
pub fn next_attempt_number(output_directory: &Path, item_id: &str) -> Result<u64, AppError> {
    let directory = output_directory.join(item_id);
    if !directory.exists() {
        return Ok(1);
    }
    let maximum = fs::read_dir(&directory)
        .map_err(io_error)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            attempt_number(&entry.path()).or_else(|| {
                let name = entry.file_name();
                let name = name.to_str()?;
                name.strip_prefix(".attempt-")?
                    .strip_suffix("-assignment")?
                    .parse()
                    .ok()
            })
        })
        .max()
        .unwrap_or(0);
    maximum.checked_add(1).ok_or_else(|| {
        ss_ai_runtime::fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Attempt ordinal space is exhausted",
        )
    })
}

/// Atomically reserves the next assignment directory and attempt ordinal.
///
/// Exclusive directory creation closes the race where overlapping coordinators
/// observe the same maximum and prepare two assignments for one attempt path.
pub fn reserve_attempt(output_directory: &Path, item_id: &str) -> Result<(u64, PathBuf), AppError> {
    let directory = output_directory.join(item_id);
    fs::create_dir_all(&directory).map_err(io_error)?;
    let mut ordinal = next_attempt_number(output_directory, item_id)?;
    loop {
        let assignment_directory = directory.join(format!(".attempt-{ordinal}-assignment"));
        // `create_dir` must create one exclusive reservation rather than treating
        // an existing reservation as success.
        #[expect(clippy::create_dir, reason = "Reservation requires exclusive creation")]
        match fs::create_dir(&assignment_directory) {
            Ok(()) => return Ok((ordinal, assignment_directory)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                ordinal = ordinal.checked_add(1).ok_or_else(|| {
                    ss_ai_runtime::fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Attempt ordinal space is exhausted",
                    )
                })?;
            }
            Err(error) => return Err(io_error(error)),
        }
    }
}

/// Runs one complete item-refill decision while excluding other coordinators.
///
/// The retained sibling lock protects attempt enumeration, open-assignment
/// detection, ordinal reservation, and assignment publication. Those operations
/// must not interleave for one item, otherwise overlapping coordinators can
/// reserve different ordinals after observing the same dispatch-ready state.
///
/// # Errors
///
/// Returns an error when the item lock cannot be acquired or the refill fails.
pub fn with_assignment_refill<T>(
    output_directory: &Path,
    clock: &dyn Clock,
    operation: impl FnOnce(&ResourceLock) -> Result<T, AppError>,
) -> Result<T, AppError> {
    let lock = ResourceLock::open(output_directory, LockMode::Exclusive, clock)?;
    operation(&lock)
}

/// Reports whether the latest reservation still owns unfinished worker input.
///
/// # Errors
///
/// Returns an error when the item directory cannot be enumerated or inspected.
pub fn has_open_assignment(item_output_directory: &Path) -> Result<bool, AppError> {
    if !item_output_directory.exists() {
        return Ok(false);
    }
    let mut reservations = fs::read_dir(item_output_directory)
        .map_err(io_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_error)?
        .into_iter()
        .filter_map(|entry| {
            let name = entry.file_name();
            let number = name
                .to_str()?
                .strip_prefix(".attempt-")?
                .strip_suffix("-assignment")?
                .parse::<u64>()
                .ok()?;
            Some((number, entry.path()))
        })
        .collect::<Vec<_>>();
    reservations.sort_by_key(|(number, _)| *number);
    let Some((number, directory)) = reservations.last() else {
        return Ok(false);
    };
    Ok(directory.join("assignment.json").is_file()
        && !item_output_directory
            .join(format!("attempt-{number}.json"))
            .try_exists()
            .map_err(io_error)?)
}

/// Returns every valid attempt in ordinal order and reports invalid files.
///
/// The caller validates phase-specific payloads after parsing.
///
/// # Errors
///
/// Returns an error for filesystem failures. Invalid JSON remains part of the
/// returned diagnostics so interrupted publication does not fail valid peers.
pub fn attempts(
    output_directory: &Path,
    item_id: &str,
    clock: &dyn Clock,
) -> Result<(Vec<Attempt>, Vec<String>), AppError> {
    let directory = output_directory.join(item_id);
    if !directory.exists() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut paths = fs::read_dir(directory)
        .map_err(io_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_error)?;
    paths.sort_by_key(fs::DirEntry::path);
    let mut attempts = Vec::new();
    let mut invalid = Vec::new();
    for entry in paths {
        let path = entry.path();
        let Some(number) = attempt_number(&path) else {
            continue;
        };
        let Some(bytes) = ss_ai_runtime::read_bytes(&path, clock)? else {
            continue;
        };
        match crate::workflow_plan::parse_json(&bytes) {
            Ok(value) => attempts.push(Attempt {
                number,
                path,
                value,
            }),
            Err(error) => invalid.push(format!("{}: {error}", path.display())),
        }
    }
    attempts.sort_by_key(|attempt| attempt.number);
    Ok((attempts, invalid))
}

/// Publishes a coordinator-owned aggregate only when it does not exist.
///
/// Existing bytes are authoritative on resume and are never compared to late
/// worker output by a retry.
///
/// # Errors
///
/// Returns an error when an existing aggregate cannot be read or the first
/// atomic publication fails.
pub fn publish_once(path: &Path, value: &Value, clock: &dyn Clock) -> Result<bool, AppError> {
    let transaction = FileTransaction::open(path, clock)?;
    if transaction.read_bytes()?.is_some() {
        return Ok(false);
    }

    transaction.write_bytes(powershell_json(value)?.as_bytes())?;
    Ok(true)
}

/// Publishes once and returns the persisted authoritative aggregate.
///
/// # Errors
///
/// Returns an error when either atomic publication or authoritative read fails.
pub fn publish_authoritative(
    path: &Path,
    value: &Value,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    _ = publish_once(path, value, clock)?;
    let bytes = ss_ai_runtime::read_bytes(path, clock)?.ok_or_else(|| {
        ss_ai_runtime::fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Write-once aggregate disappeared",
        )
    })?;
    crate::workflow_plan::parse_json(&bytes)
}

fn attempt_number(path: &Path) -> Option<u64> {
    let stem = path.file_stem()?.to_str()?;
    let number = stem.strip_prefix("attempt-")?;
    number.parse().ok()
}

fn io_error(error: std::io::Error) -> AppError {
    AppError::from(ss_ai_runtime::caused_by(
        ss_ai_runtime::ErrorKind::Io,
        "Cannot access private workflow output",
        error,
    ))
}

/// Converts invalid destination paths into an application input error.
fn io_invalid_path(message: &'static str) -> AppError {
    ss_ai_runtime::fail(ss_ai_runtime::ErrorKind::InvalidInput, message)
}
