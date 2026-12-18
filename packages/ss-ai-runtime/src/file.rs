//! Atomic file publication protected by retained sibling locks.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ohno::AppError;
use tempfile::Builder;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::ptr::null;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, ReplaceFileW};

use crate::{Clock, Failure, fail};

/// Bounds contention for a transaction that may wait behind provider work.
///
/// Approximately five minutes permits parallel inspections to queue without
/// treating a held file lock as a permanent conflict. Lock holders cannot extend this budget.
const CONTENTION_ATTEMPTS: NonZeroU32 = NonZeroU32::new(6_000).expect("retry budget is nonzero");
/// Avoids busy polling while concurrent operations wait for the same lock.
const CONTENTION_INTERVAL: Duration = Duration::from_millis(50);
/// Bounds retries for directory publication while watcher handles settle.
///
/// The window covers observed Windows indexer and watcher contention lasting
/// about ten seconds without delaying persistent handle conflicts for minutes.
const DIRECTORY_RENAME_ATTEMPTS: NonZeroU32 =
    NonZeroU32::new(300).expect("retry budget is nonzero");
/// Matches the shared workflow lock budget documented by the review skill.
const RESOURCE_CONTENTION_ATTEMPTS: NonZeroU32 =
    NonZeroU32::new(600).expect("retry budget is nonzero");

/// Selects whether a resource permits other readers while it is held.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum LockMode {
    /// Allows concurrent readers but excludes writers.
    Shared,
    /// Excludes all other owners.
    Exclusive,
}

/// Selects whether opening a lock may create its parent directory.
///
/// Creation supports commands that establish new state, while existing-parent
/// operations keep misspelled paths from silently creating unrelated state.
#[derive(Clone, Copy, Debug)]
enum ParentPolicy {
    CreateIfMissing,
    RequireExisting,
}

/// Coordinates a multi-file resource using the retained sibling lock.
///
/// The lock is released on drop; its file remains available to other owners.
#[derive(Debug)]
pub struct ResourceLock {
    _file: File,
}

impl ResourceLock {
    /// Acquires a resource lock, waiting only for bounded contention.
    ///
    /// # Errors
    ///
    /// Returns an error when the path is invalid or the lock cannot be acquired.
    pub fn open(path: &Path, mode: LockMode, clock: &dyn Clock) -> Result<Self, AppError> {
        Self::open_with_attempts(
            path,
            mode,
            clock,
            RESOURCE_CONTENTION_ATTEMPTS,
            ParentPolicy::CreateIfMissing,
        )
    }

    /// Acquires a resource lock after requiring its parent directory to exist.
    ///
    /// # Errors
    ///
    /// Returns an error when the path or parent is invalid or the lock cannot be acquired.
    pub fn open_existing_parent(
        path: &Path,
        mode: LockMode,
        clock: &dyn Clock,
    ) -> Result<Self, AppError> {
        Self::open_with_attempts(
            path,
            mode,
            clock,
            RESOURCE_CONTENTION_ATTEMPTS,
            ParentPolicy::RequireExisting,
        )
    }

    /// Retains the caller's existing contention budget for file transactions.
    fn open_with_attempts(
        path: &Path,
        mode: LockMode,
        clock: &dyn Clock,
        attempts: NonZeroU32,
        parent_policy: ParentPolicy,
    ) -> Result<Self, AppError> {
        let lock_path = lock_path(path, parent_policy)?;
        let file = retry_with_attempts(clock, attempts, || acquire(&lock_path, mode))?;
        Ok(Self { _file: file })
    }

    /// Attempts a resource lock without waiting for another owner.
    ///
    /// # Errors
    ///
    /// Returns an error for failures other than lock contention.
    pub fn try_open(path: &Path, mode: LockMode) -> Result<Option<Self>, AppError> {
        let lock_path = lock_path(path, ParentPolicy::CreateIfMissing)?;
        match acquire(&lock_path, mode) {
            Ok(file) => Ok(Some(Self { _file: file })),
            Err(error) if contention(&error) => Ok(None),
            Err(error) => Err(Failure::caused_by(
                crate::ErrorKind::Io,
                format!("Cannot acquire {}", lock_path.display()),
                error,
            )
            .into()),
        }
    }
}

#[cfg(not(windows))]
impl Drop for ResourceLock {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "unlock errors are intentionally ignored during cleanup"
    )]
    fn drop(&mut self) {
        // A flock belongs to the open file description, so a subprocess can retain it
        // through a cloned descriptor until exec closes CLOEXEC handles. Unlocking
        // explicitly releases it immediately; cleanup must not panic if this fails.
        let _ = self._file.unlock();
    }
}

/// Resolves the shared lock name and prepares its parent without replacing it.
fn lock_path(path: &Path, parent_policy: ParentPolicy) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(fail(
            crate::ErrorKind::InvalidInput,
            "File path must be absolute",
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        fail(
            crate::ErrorKind::InvalidInput,
            "File path requires a parent directory",
        )
    })?;
    match parent_policy {
        ParentPolicy::CreateIfMissing => {
            fs::create_dir_all(parent).map_err(|error| {
                Failure::caused_by(
                    crate::ErrorKind::Io,
                    format!("Cannot create {}", parent.display()),
                    error,
                )
            })?;
        }
        ParentPolicy::RequireExisting => require_existing_directory(parent)?,
    }
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".lock");
    Ok(lock_path.into())
}

/// Requires a directory to already exist without changing the filesystem.
///
/// Read-oriented and continuation commands use this validation at path
/// boundaries so typographical errors cannot create persistent state.
pub fn require_existing_directory(path: &Path) -> Result<(), AppError> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(fail(
            crate::ErrorKind::InvalidInput,
            format!(
                "Expected directory '{}' is not a directory. Check the path for typos.",
                path.display()
            ),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(Failure::caused_by(
            crate::ErrorKind::InvalidInput,
            format!(
                "Directory '{}' does not exist. Check the path for typos (for example, a mistyped session-state directory or GUID).",
                path.display()
            ),
            error,
        )
        .into()),
        Err(error) if error.kind() == io::ErrorKind::NotADirectory => Err(Failure::caused_by(
            crate::ErrorKind::InvalidInput,
            format!(
                "Directory '{}' does not exist or has a non-directory path component. Check the path for typos.",
                path.display()
            ),
            error,
        )
        .into()),
        Err(error) => Err(Failure::caused_by(
            crate::ErrorKind::Io,
            format!("Cannot inspect directory '{}'", path.display()),
            error,
        )
        .into()),
    }
}

/// Uses the same sharing convention as PowerShell's retained sibling lock.
fn acquire(path: &Path, mode: LockMode) -> io::Result<File> {
    let mut options = OpenOptions::new();
    // Creating the lock requires write access on Unix. On Windows shared owners
    // must open read-only so FileShare.Read remains compatible with .NET readers.
    #[cfg(not(windows))]
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    match mode {
        LockMode::Shared => {
            options.read(true).share_mode(FILE_SHARE_READ);
            match options.open(path) {
                Ok(file) => return Ok(file),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // Competing creators leave the same retained lock in place.
                    match OpenOptions::new().write(true).create_new(true).open(path) {
                        Ok(file) => drop(file),
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error),
                    }
                }
                Err(error) => return Err(error),
            }
        }
        LockMode::Exclusive => {
            options
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0);
        }
    }
    let file = options.open(path)?;
    #[cfg(not(windows))]
    match mode {
        LockMode::Shared => file.try_lock_shared(),
        LockMode::Exclusive => file.try_lock(),
    }
    .map_err(|error| match error {
        fs::TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
        fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}

/// Holds a file transaction across an operation's complete read-modify-write.
///
/// Retain the transaction across its reads, effects, and writes.
/// Dropping the transaction releases exclusion without deleting the sibling lock.
#[allow(
    missing_debug_implementations,
    reason = "The injected clock need not implement Debug"
)]
pub struct FileTransaction<'a> {
    /// Publication destination; staging files stay beside it for atomic replacement.
    path: PathBuf,
    /// Retained handle makes exclusion last as long as this transaction owner.
    _lock: ResourceLock,
    /// Shares the invocation's wait policy for bounded filesystem contention.
    clock: &'a dyn Clock,
}

impl<'a> FileTransaction<'a> {
    /// Acquires the transaction before testing for an existing file.
    pub fn open(path: &Path, clock: &'a dyn Clock) -> Result<Self, AppError> {
        Self::open_with_policy(path, clock, ParentPolicy::CreateIfMissing)
    }

    /// Acquires the transaction after requiring its parent directory to exist.
    pub fn open_existing_parent(path: &Path, clock: &'a dyn Clock) -> Result<Self, AppError> {
        Self::open_with_policy(path, clock, ParentPolicy::RequireExisting)
    }

    /// Acquires a transaction using the selected parent preparation policy.
    fn open_with_policy(
        path: &Path,
        clock: &'a dyn Clock,
        parent_policy: ParentPolicy,
    ) -> Result<Self, AppError> {
        let lock = ResourceLock::open_with_attempts(
            path,
            LockMode::Exclusive,
            clock,
            CONTENTION_ATTEMPTS,
            parent_policy,
        )?;
        Ok(Self {
            path: path.to_owned(),
            _lock: lock,
            clock,
        })
    }

    /// Reads one complete version while retaining this transaction's sibling lock.
    pub fn read_bytes(&self) -> Result<Option<Vec<u8>>, AppError> {
        read_bytes(&self.path, self.clock)
    }

    /// Atomically publishes bytes already validated by the owning record operation.
    pub fn write_bytes(&self, bytes: &[u8]) -> Result<(), AppError> {
        let parent = self.path.parent().ok_or_else(|| {
            fail(
                crate::ErrorKind::InvalidInput,
                "File path requires a parent",
            )
        })?;
        // The distinctive pattern is shared with finding-directory validators.
        // Random characters retain ample collision resistance for concurrent writers.
        let mut temporary = Builder::new()
            .prefix(".ss-ai-transaction-")
            .rand_bytes(24)
            .suffix(".tmp")
            .tempfile_in(parent)
            .map_err(|error| {
                Failure::caused_by(
                    crate::ErrorKind::Io,
                    "Cannot create staging file".to_owned(),
                    error,
                )
            })?;
        temporary.write_all(bytes).map_err(|error| {
            Failure::caused_by(
                crate::ErrorKind::Io,
                "Cannot write staging file".to_owned(),
                error,
            )
        })?;
        temporary.as_file().sync_all().map_err(|error| {
            Failure::caused_by(
                crate::ErrorKind::Io,
                "Cannot flush staging file".to_owned(),
                error,
            )
        })?;
        // ReplaceFile opens the replacement without write sharing. Close the staging
        // handle before publication while retaining automatic cleanup of its path.
        let temporary = temporary.into_temp_path();
        retry(self.clock, || replace(&temporary, &self.path))?;
        Ok(())
    }
}

/// Reads a shared complete file while allowing concurrent readers and atomic replacement.
pub fn read_bytes(path: &Path, clock: &dyn Clock) -> Result<Option<Vec<u8>>, AppError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    let file = retry(clock, || match options.open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    })?;
    let Some(mut file) = file else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|error| {
        Failure::caused_by(
            crate::ErrorKind::Io,
            format!("Cannot read {}", path.display()),
            error,
        )
    })?;
    Ok(Some(bytes))
}

/// Renames an external-root directory with bounded platform contention retries.
///
/// Existing destinations are never treated as contention because replacing a
/// directory can discard work owned by another publisher.
///
/// Callers may use this operation only for roots outside session state, such as
/// external cache directories or external tool and worktree roots. Callers must
/// never use it to rename a directory inside session state.
pub fn rename_directory(
    source: &Path,
    destination: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    rename_directory_with(
        source,
        destination,
        clock,
        || fs::rename(source, destination),
        || destination.try_exists(),
    )
}

/// Applies the directory-specific retry policy with injectable filesystem effects.
fn rename_directory_with(
    source: &Path,
    destination: &Path,
    clock: &dyn Clock,
    mut rename: impl FnMut() -> io::Result<()>,
    mut destination_exists: impl FnMut() -> io::Result<bool>,
) -> Result<(), AppError> {
    for attempt in 0..DIRECTORY_RENAME_ATTEMPTS.get() {
        match rename() {
            Ok(()) => return Ok(()),
            Err(error) if directory_contention(&error) => {
                let destination_present = match destination_exists() {
                    Ok(exists) => exists,
                    Err(probe_error) if probe_error.kind() == io::ErrorKind::NotFound => false,
                    Err(probe_error) => {
                        return Err(Failure::caused_by(
                            crate::ErrorKind::Io,
                            format!(
                                "Cannot inspect directory rename destination '{}'",
                                destination.display()
                            ),
                            probe_error,
                        )
                        .into());
                    }
                };
                if destination_present {
                    return Err(Failure::caused_by(
                        crate::ErrorKind::Io,
                        format!(
                            "Cannot rename directory '{}' to '{}'",
                            source.display(),
                            destination.display()
                        ),
                        error,
                    )
                    .into());
                }
                if attempt == DIRECTORY_RENAME_ATTEMPTS.get().saturating_sub(1) {
                    return Err(Failure::caused_by(
                        crate::ErrorKind::Contention,
                        format!(
                            "Cannot rename directory '{}' to '{}' after bounded contention retries",
                            source.display(),
                            destination.display()
                        ),
                        error,
                    )
                    .into());
                }
                clock.wait(CONTENTION_INTERVAL)?;
            }
            Err(error) => {
                return Err(Failure::caused_by(
                    crate::ErrorKind::Io,
                    format!(
                        "Cannot rename directory '{}' to '{}'",
                        source.display(),
                        destination.display()
                    ),
                    error,
                )
                .into());
            }
        }
    }
    unreachable!("the final directory rename attempt returns an error")
}

/// Retries only an uncommitted file operation, never the enclosing transaction.
fn retry<T>(clock: &dyn Clock, operation: impl FnMut() -> io::Result<T>) -> Result<T, AppError> {
    retry_with_attempts(clock, CONTENTION_ATTEMPTS, operation)
}

/// Keeps resource and provider transaction retry budgets independent.
fn retry_with_attempts<T>(
    clock: &dyn Clock,
    attempts: NonZeroU32,
    mut operation: impl FnMut() -> io::Result<T>,
) -> Result<T, AppError> {
    // Provider work retains the transaction lock, so retries must allow siblings to queue.
    for attempt in 0..attempts.get() {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) if contention(&error) => {
                if attempt == attempts.get().saturating_sub(1) {
                    return Err(Failure::caused_by(
                        crate::ErrorKind::Contention,
                        "Shared file remains busy after bounded contention retries".to_owned(),
                        error,
                    )
                    .into());
                }
                clock.wait(CONTENTION_INTERVAL)?;
            }
            Err(error) => {
                return Err(Failure::caused_by(
                    crate::ErrorKind::Io,
                    "File operation failed".to_owned(),
                    error,
                )
                .into());
            }
        }
    }
    unreachable!("the final contention attempt returns an error")
}

/// Limits retry eligibility to lock/sharing conflicts, not general I/O failures.
fn contention(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        error.raw_os_error() == Some(32) || error.raw_os_error() == Some(33)
    }
    #[cfg(not(windows))]
    {
        error.kind() == io::ErrorKind::WouldBlock
    }
}

/// Recognizes transient directory rename conflicts without broadening file retries.
fn directory_contention(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(not(windows))]
    {
        error.kind() == io::ErrorKind::WouldBlock
    }
}

/// Publishes beside the old record so readers retain their opened complete version.
#[cfg(not(windows))]
fn replace(source: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(source, destination)
}

/// `ReplaceFile` preserves opened delete-sharing readers, unlike overwrite moves.
#[cfg(windows)]
fn replace(source: &Path, destination: &Path) -> io::Result<()> {
    if !destination.try_exists()? {
        return fs::rename(source, destination);
    }
    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing filename"))?;
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing parent"))?;
        Ok(parent
            .canonicalize()?
            .join(name)
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect())
    };
    let source = wide(source)?;
    let destination = wide(destination)?;
    // SAFETY: both buffers are NUL-terminated native paths and live through the call.
    // No backup or reserved argument is supplied; ownership remains with this transaction.
    if unsafe {
        ReplaceFileW(
            destination.as_ptr(),
            source.as_ptr(),
            null(),
            0,
            null(),
            null(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io;
    use std::path::Path;
    use std::time::Duration;

    use jiff::Timestamp;
    use ohno::AppError;

    use crate::Clock;

    #[cfg(windows)]
    use super::DIRECTORY_RENAME_ATTEMPTS;
    use super::{
        CONTENTION_ATTEMPTS, CONTENTION_INTERVAL, FileTransaction, LockMode,
        RESOURCE_CONTENTION_ATTEMPTS, ResourceLock, rename_directory_with,
        require_existing_directory, retry, retry_with_attempts,
    };

    /// Counts requested waits without sleeping or accessing the filesystem.
    #[derive(Default)]
    struct RetryClock {
        waits: Cell<u32>,
    }

    impl Clock for RetryClock {
        fn now(&self) -> Timestamp {
            panic!("File-operation retries must not depend on wall-clock time")
        }

        fn wait(&self, duration: Duration) -> Result<(), AppError> {
            assert_eq!(duration, CONTENTION_INTERVAL);
            self.waits.set(self.waits.get().checked_add(1).unwrap());
            Ok(())
        }
    }

    /// Models the platform-specific conflict recognized by the file boundary.
    fn busy() -> io::Error {
        #[cfg(windows)]
        {
            io::Error::from_raw_os_error(32)
        }
        #[cfg(not(windows))]
        {
            io::Error::from(io::ErrorKind::WouldBlock)
        }
    }

    /// Mirrors the runtime's retained sibling lock naming for absence assertions.
    fn sibling_lock(path: &Path) -> std::path::PathBuf {
        let mut lock = path.as_os_str().to_owned();
        lock.push(".lock");
        lock.into()
    }

    #[test]
    fn contention_can_recover_beyond_the_short_file_operation_budget() {
        let clock = RetryClock::default();
        let mut attempts = 0;
        // The earlier file-operation window exhausted after this many conflicts.
        let conflicts = 601;
        let value = retry(&clock, || {
            attempts += 1;
            if attempts <= conflicts {
                Err(busy())
            } else {
                Ok("complete")
            }
        })
        .unwrap();
        assert_eq!(value, "complete");
        assert_eq!(attempts, conflicts + 1);
        assert_eq!(clock.waits.get(), conflicts);
    }

    #[test]
    fn persistent_contention_exhausts_the_exact_bounded_budget() {
        let clock = RetryClock::default();
        let mut attempts = 0;
        let error = retry::<()>(&clock, || {
            attempts += 1;
            Err(busy())
        })
        .unwrap_err();
        assert_eq!(crate::classification(&error), crate::ErrorKind::Contention);
        assert_eq!(attempts, CONTENTION_ATTEMPTS.get());
        assert_eq!(clock.waits.get(), CONTENTION_ATTEMPTS.get() - 1);
        assert_eq!(
            CONTENTION_INTERVAL * clock.waits.get(),
            // The budget excludes a wait after the final failed attempt.
            Duration::from_mins(5)
                .checked_sub(CONTENTION_INTERVAL)
                .unwrap()
        );
    }

    #[test]
    fn resource_contention_uses_the_review_workflow_budget() {
        let clock = RetryClock::default();
        let mut attempts = 0;
        let error = retry_with_attempts::<()>(&clock, RESOURCE_CONTENTION_ATTEMPTS, || {
            attempts += 1;
            Err(busy())
        })
        .unwrap_err();
        assert_eq!(crate::classification(&error), crate::ErrorKind::Contention);
        assert_eq!(attempts, RESOURCE_CONTENTION_ATTEMPTS.get());
        assert_eq!(clock.waits.get(), RESOURCE_CONTENTION_ATTEMPTS.get() - 1);
    }

    #[cfg(not(windows))]
    #[test]
    fn resource_lock_unlocks_while_a_cloned_handle_remains_open() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("resource");
        // Cloning preserves the open file description, just as a pre-exec subprocess
        // temporarily does. The lock must remain held until the owner drops.
        let lock = ResourceLock::try_open(&path, LockMode::Shared)
            .unwrap()
            .unwrap();
        let cloned_file = lock._file.try_clone().unwrap();

        assert!(
            ResourceLock::try_open(&path, LockMode::Exclusive)
                .unwrap()
                .is_none()
        );

        drop(lock);

        // The cloned descriptor remains alive, so immediate acquisition proves that
        // ResourceLock released the flock itself rather than relying on last close.
        assert!(
            ResourceLock::try_open(&path, LockMode::Exclusive)
                .unwrap()
                .is_some()
        );
        drop(cloned_file);
    }

    #[test]
    fn unrelated_io_failures_are_not_retried() {
        let clock = RetryClock::default();
        let mut attempts = 0;
        let error = retry::<()>(&clock, || {
            attempts += 1;
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        })
        .unwrap_err();
        assert_eq!(crate::classification(&error), crate::ErrorKind::Io);

        assert_eq!(attempts, 1);
        assert_eq!(clock.waits.get(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn directory_rename_recovers_from_windows_contention_errors() {
        for raw_error in [5, 32, 33] {
            let clock = RetryClock::default();
            let mut attempts = 0;
            rename_directory_with(
                Path::new("source"),
                Path::new("destination"),
                &clock,
                || {
                    attempts += 1;
                    if attempts <= 2 {
                        Err(io::Error::from_raw_os_error(raw_error))
                    } else {
                        Ok(())
                    }
                },
                || Ok(false),
            )
            .unwrap();
            assert_eq!(attempts, 3);
            assert_eq!(clock.waits.get(), 2);
        }
    }

    #[cfg(windows)]
    #[test]
    fn directory_rename_budget_covers_ten_second_windows_contention() {
        let clock = RetryClock::default();
        let mut attempts = 0;
        // More than ten seconds elapses after the simulated interval waits.
        let conflicts = 201;
        rename_directory_with(
            Path::new("source"),
            Path::new("destination"),
            &clock,
            || {
                attempts += 1;
                if attempts <= conflicts {
                    Err(io::Error::from_raw_os_error(5))
                } else {
                    Ok(())
                }
            },
            || Ok(false),
        )
        .unwrap();
        assert_eq!(attempts, conflicts + 1);
        assert!(CONTENTION_INTERVAL * clock.waits.get() >= Duration::from_secs(10));
    }

    #[cfg(windows)]
    #[test]
    fn persistent_directory_access_denial_exhausts_bounded_retries() {
        let clock = RetryClock::default();
        let mut attempts = 0;
        let error = rename_directory_with(
            Path::new("source"),
            Path::new("destination"),
            &clock,
            || {
                attempts += 1;
                Err(io::Error::from_raw_os_error(5))
            },
            || Ok(false),
        )
        .unwrap_err();
        assert_eq!(crate::classification(&error), crate::ErrorKind::Contention);
        assert_eq!(attempts, DIRECTORY_RENAME_ATTEMPTS.get());
        assert_eq!(
            clock.waits.get(),
            DIRECTORY_RENAME_ATTEMPTS.get().saturating_sub(1)
        );
        assert_eq!(
            error.find_source::<io::Error>().unwrap().raw_os_error(),
            Some(5)
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn directory_rename_retries_would_block_once_destination_is_absent() {
        let clock = RetryClock::default();
        let mut attempts = 0;
        rename_directory_with(
            Path::new("source"),
            Path::new("destination"),
            &clock,
            || {
                attempts += 1;
                if attempts == 1 {
                    Err(io::Error::from(io::ErrorKind::WouldBlock))
                } else {
                    Ok(())
                }
            },
            || Ok(false),
        )
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(clock.waits.get(), 1);
    }

    #[test]
    fn directory_rename_does_not_retry_occupied_destination() {
        let clock = RetryClock::default();
        let mut attempts = 0;
        let error = rename_directory_with(
            Path::new("source"),
            Path::new("destination"),
            &clock,
            || {
                attempts += 1;
                #[cfg(windows)]
                {
                    Err(io::Error::from_raw_os_error(5))
                }
                #[cfg(not(windows))]
                {
                    Err(io::Error::from(io::ErrorKind::WouldBlock))
                }
            },
            || Ok(true),
        )
        .unwrap_err();
        assert_eq!(crate::classification(&error), crate::ErrorKind::Io);
        assert_eq!(attempts, 1);
        assert_eq!(clock.waits.get(), 0);
    }

    #[test]
    fn directory_rename_does_not_retry_unrelated_io_failure() {
        let clock = RetryClock::default();
        let mut attempts = 0;
        let error = rename_directory_with(
            Path::new("source"),
            Path::new("destination"),
            &clock,
            || {
                attempts += 1;
                Err(io::Error::from(io::ErrorKind::InvalidInput))
            },
            || Ok(false),
        )
        .unwrap_err();
        assert_eq!(crate::classification(&error), crate::ErrorKind::Io);
        assert_eq!(attempts, 1);
        assert_eq!(clock.waits.get(), 0);
    }

    #[test]
    fn directory_rename_probe_failure_stops_after_first_attempt() {
        let clock = RetryClock::default();
        let mut attempts = 0;
        let error = rename_directory_with(
            Path::new("source"),
            Path::new("destination"),
            &clock,
            || {
                attempts += 1;
                Err(busy())
            },
            || Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        )
        .unwrap_err();
        assert_eq!(crate::classification(&error), crate::ErrorKind::Io);
        assert_eq!(attempts, 1);
        assert_eq!(clock.waits.get(), 0);
        assert_eq!(
            error.find_source::<io::Error>().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn relative_destination_reports_file_input_error() {
        let error = FileTransaction::open(Path::new("relative"), &RetryClock::default())
            .err()
            .unwrap();
        assert_eq!(
            crate::classification(&error),
            crate::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn require_existing_directory_accepts_only_directories() {
        let root = tempfile::tempdir().unwrap();
        let existing = root.path().join("existing");
        std::fs::create_dir_all(&existing).unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, b"content").unwrap();

        require_existing_directory(&existing).unwrap();
        let error = require_existing_directory(&file).unwrap_err();

        assert_eq!(
            crate::classification(&error),
            crate::ErrorKind::InvalidInput
        );
        assert!(error.to_string().contains("not a directory"));
        assert!(error.to_string().contains("typos"));
    }

    #[test]
    fn require_existing_directory_reports_missing_path_without_creating_it() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("mistyped-session");

        let error = require_existing_directory(&missing).unwrap_err();

        assert_eq!(
            crate::classification(&error),
            crate::ErrorKind::InvalidInput
        );
        assert!(error.to_string().contains("does not exist"));
        assert!(
            error
                .to_string()
                .contains("mistyped session-state directory")
        );
        assert!(!missing.exists());
    }

    #[test]
    fn transaction_requires_existing_parent_without_creating_lock_or_directory() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("mistyped-session");
        let destination = missing.join("journal.json");
        let lock = sibling_lock(&destination);

        let error = FileTransaction::open_existing_parent(&destination, &RetryClock::default())
            .err()
            .unwrap();

        assert_eq!(
            crate::classification(&error),
            crate::ErrorKind::InvalidInput
        );
        assert!(error.to_string().contains("typos"));
        assert!(!missing.exists());
        assert!(!lock.exists());
    }

    #[test]
    fn resource_lock_requires_existing_parent_in_every_mode() {
        for mode in [LockMode::Shared, LockMode::Exclusive] {
            let root = tempfile::tempdir().unwrap();
            let missing = root.path().join("mistyped-session");
            let destination = missing.join("artifact.json");
            let lock = sibling_lock(&destination);

            let error =
                ResourceLock::open_existing_parent(&destination, mode, &RetryClock::default())
                    .unwrap_err();

            assert_eq!(
                crate::classification(&error),
                crate::ErrorKind::InvalidInput
            );
            assert!(error.to_string().contains("typos"));
            assert!(!missing.exists());
            assert!(!lock.exists());
        }
    }
}
