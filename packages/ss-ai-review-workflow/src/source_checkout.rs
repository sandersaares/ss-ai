//! Durable source-root ownership for coordinator-bound review work.

use std::fs;
use std::io::ErrorKind;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use ss_ai_git::{
    WorktreeInfo, commit_has_gitlinks, is_working_tree_clean, is_working_tree_clean_for_removal,
    list_worktrees, rev_parse_head, verify_commit_exists, verify_linked_worktree_belongs_to_origin,
    worktree_add_detached, worktree_checkout_detached, worktree_remove,
    worktree_remove_stale_registration,
};
use ss_ai_runtime::{Clock, FileTransaction, LockMode, Process, ResourceLock, caused_by, fail};

/// Stable filename that binds all review source consumers to one coordinator record.
pub(crate) const SOURCE_RECORD_NAME: &str = "review-source.json";

/// Stable directory name used only for coordinator-managed Git worktrees.
const MANAGED_WORKTREE_NAME: &str = "source-worktree";

/// Selects how the review coordinator acquired its immutable source root.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
#[expect(
    clippy::module_name_repetitions,
    reason = "The public name is part of the requested source-checkout contract"
)]
pub enum SourceCheckoutKind {
    /// One exact commit materialized or reused as a detached checkout.
    PinnedCommit,
    /// An externally captured working tree and optional captured diff.
    WorkingTreeSnapshot,
    /// An externally captured directory with no Git identity.
    DirectorySnapshot,
}

/// Records the durable lifecycle of a coordinator-owned source root.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
#[expect(
    clippy::module_name_repetitions,
    reason = "The public name is part of the requested source-checkout contract"
)]
pub enum SourceCheckoutState {
    /// Initial source materialization has been durably announced.
    Preparing,
    /// The source passed all required verification.
    Ready,
    /// A source refresh has been durably announced.
    Refreshing,
    /// Managed source cleanup has been durably announced.
    Cleaning,
    /// The source can no longer authorize review reads.
    Cleaned,
}

/// Complete schema-v1 authority record for review source selection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted review-source contract intentionally exposes every schema field"
)]
pub struct ReviewSourceRecord {
    /// Schema version; callers reject every version except the current value.
    pub schema_version: u32,
    /// Acquisition mode that determines which Git and filesystem checks apply.
    pub kind: SourceCheckoutKind,
    /// Canonical absolute directory supplied to every source consumer.
    pub source_root: String,
    /// Canonical repository origin required by Git-backed source modes.
    pub origin_repository_root: Option<String>,
    /// Current immutable commit for a pinned source.
    pub pinned_commit: Option<String>,
    /// Commit announced by an interrupted refresh before its effects complete.
    pub pending_commit: Option<String>,
    /// Working-tree snapshot's captured HEAD identity.
    pub head_commit: Option<String>,
    /// Canonical externally captured diff for a working-tree snapshot.
    pub diff_capture_path: Option<String>,
    /// Whether cleanup owns the source root as a Git worktree.
    pub managed_worktree: bool,
    /// Source revision ordinal; refreshes increment it after verification.
    pub generation: u64,
    /// Durable lifecycle stage.
    pub state: SourceCheckoutState,
    /// Whether cleanup has permanently retired this record for the session.
    pub cleaned_up: bool,
}

/// Retains source authority while verified source bytes authorize one operation.
///
/// Source-dependent callers acquire this shared guard before queue or manifest
/// transaction locks and retain it through publication, so cleanup and refresh
/// cannot replace the verified authority record during the dependent operation.
#[derive(Debug)]
pub struct VerifiedReviewSource {
    /// Record that passed source-mode and filesystem verification.
    record: ReviewSourceRecord,
    /// Shared authority lock retained for the lifetime of the verified record.
    _lock: ResourceLock,
}

impl VerifiedReviewSource {
    /// Returns the verified authority record protected by the retained lock.
    #[must_use]
    pub fn record(&self) -> &ReviewSourceRecord {
        &self.record
    }
}

impl Deref for VerifiedReviewSource {
    type Target = ReviewSourceRecord;

    fn deref(&self) -> &Self::Target {
        self.record()
    }
}

impl Serialize for VerifiedReviewSource {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.record.serialize(serializer)
    }
}

/// Keeps a parsed optional source record locked until dependent work finishes.
///
/// Separating acquisition from verification lets callers reject incompatible
/// records before invalidating dependent state while still detecting a source
/// checkout that disappears or becomes unusable after invalidation.
#[derive(Debug)]
pub(crate) struct OptionalReviewSourceLock {
    /// Canonical session directory used to verify the locked source binding.
    session: PathBuf,
    /// Parsed authority record, or the absence observed while holding `_lock`.
    record: Option<ReviewSourceRecord>,
    /// Shared authority lock retained for the lifetime of the optional record.
    _lock: ResourceLock,
}

impl OptionalReviewSourceLock {
    /// Verifies the parsed record while retaining the acquired shared lock.
    pub(crate) fn verify_record(
        &self,
        process: &dyn Process,
    ) -> Result<Option<ReviewSourceRecord>, AppError> {
        self.verify_record_with_expectations(None, None, process)
    }

    /// Verifies the optional record against caller-supplied source identity.
    pub(crate) fn verify_record_with_expectations(
        &self,
        expected_commit: Option<&str>,
        expected_generation: Option<u64>,
        process: &dyn Process,
    ) -> Result<Option<ReviewSourceRecord>, AppError> {
        let expected_commit = normalize_optional_commit(expected_commit)?;
        if let Some(record) = &self.record {
            return verify_record_for_session(
                &self.session,
                record,
                expected_commit.as_deref(),
                expected_generation,
                process,
            )
            .map(Some);
        }
        if expected_commit.is_some() || expected_generation.is_some() {
            return Err(invalid("Review source record is missing"));
        }
        Ok(None)
    }
}

/// Complete input needed to prepare or refresh one source record.
#[derive(Clone, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "CLI and coordinator callers select every source-mode field explicitly"
)]
pub struct PrepareSourceOptions<'a> {
    /// Existing session directory that owns the transaction and managed worktree.
    pub session_state: &'a Path,
    /// Requested source acquisition mode.
    pub kind: SourceCheckoutKind,
    /// Origin required by Git-backed modes.
    pub origin_repository_root: Option<&'a Path>,
    /// Existing externally captured source root for snapshot modes.
    pub source_root: Option<&'a Path>,
    /// Immutable pinned commit for commit mode.
    pub pinned_commit: Option<&'a str>,
    /// Captured working-tree HEAD for snapshot mode.
    pub head_commit: Option<&'a str>,
    /// Optional external diff capture for snapshot mode.
    pub diff_capture_path: Option<&'a Path>,
    /// Prefer a clean matching origin checkout before creating a managed worktree.
    pub reuse_existing: bool,
    /// Refresh an existing pinned source instead of performing initial preparation.
    pub refresh: bool,
}

/// Prepares one durable source selection or continues an interrupted transition.
pub fn prepare_source(
    options: &PrepareSourceOptions<'_>,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<ReviewSourceRecord, AppError> {
    let session = canonical_existing_directory(options.session_state, "Session state")?;
    let record_path = session.join(SOURCE_RECORD_NAME);
    let transaction = FileTransaction::open_existing_parent(&record_path, clock)?;
    let existing = read_record_bytes(transaction.read_bytes()?)?;
    match options.kind {
        SourceCheckoutKind::PinnedCommit => {
            prepare_pinned(options, &session, &transaction, existing, process)
        }
        SourceCheckoutKind::WorkingTreeSnapshot => {
            prepare_working_tree_snapshot(options, &transaction, existing)
        }
        SourceCheckoutKind::DirectorySnapshot => {
            prepare_directory_snapshot(options, &transaction, existing)
        }
    }
}

/// Verifies the authoritative source record and every source-mode filesystem binding.
pub fn verify_source(
    session_state: &Path,
    expected_commit: Option<&str>,
    expected_generation: Option<u64>,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<VerifiedReviewSource, AppError> {
    let expected_commit = normalize_optional_commit(expected_commit)?;
    verify_source_locked(
        session_state,
        expected_commit.as_deref(),
        expected_generation,
        process,
        clock,
    )
}

/// Verifies a source while retaining its shared authority lock.
pub(crate) fn verify_source_locked(
    session_state: &Path,
    expected_commit: Option<&str>,
    expected_generation: Option<u64>,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<VerifiedReviewSource, AppError> {
    let expected_commit = normalize_optional_commit(expected_commit)?;
    let session = canonical_existing_directory(session_state, "Session state")?;
    let path = session.join(SOURCE_RECORD_NAME);
    let lock = ResourceLock::open_existing_parent(&path, LockMode::Shared, clock)?;
    let bytes = ss_ai_runtime::read_bytes(&path, clock)?
        .ok_or_else(|| invalid("Review source record is missing"))?;
    let record = parse_record(&bytes)?;
    let record = verify_record_for_session(
        &session,
        &record,
        expected_commit.as_deref(),
        expected_generation,
        process,
    )?;
    Ok(VerifiedReviewSource {
        record,
        _lock: lock,
    })
}

/// Locks and parses optional source authority without verifying its checkout.
pub(crate) fn lock_optional_source_record(
    session_state: &Path,
    clock: &dyn Clock,
) -> Result<OptionalReviewSourceLock, AppError> {
    let session = canonical_existing_directory(session_state, "Session state")?;
    let path = session.join(SOURCE_RECORD_NAME);
    let lock = ResourceLock::open_existing_parent(&path, LockMode::Shared, clock)?;
    let record = ss_ai_runtime::read_bytes(&path, clock)?
        .map(|bytes| parse_record(&bytes))
        .transpose()?;
    Ok(OptionalReviewSourceLock {
        session,
        record,
        _lock: lock,
    })
}

/// Retires a source record and removes only a verified coordinator-managed worktree.
pub fn cleanup_source(
    session_state: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<ReviewSourceRecord, AppError> {
    let session = canonical_existing_directory(session_state, "Session state")?;
    let path = session.join(SOURCE_RECORD_NAME);
    let transaction = FileTransaction::open_existing_parent(&path, clock)?;
    let mut record = parse_record(
        &transaction
            .read_bytes()?
            .ok_or_else(|| invalid("Review source record is missing"))?,
    )?;
    validate_record(&record)?;
    if record.cleaned_up {
        return Ok(record);
    }
    if !record.managed_worktree {
        record.pending_commit = None;
        record.state = SourceCheckoutState::Cleaned;
        record.cleaned_up = true;
        write_record(&transaction, &record)?;
        return Ok(record);
    }

    let expected = canonical_managed_path(&session);
    let origin = required_origin(&record)?.to_path_buf();
    validate_managed_identity(&record, &expected, &origin)?;
    let source_exists = expected.try_exists()?;
    if source_exists {
        let canonical = fs::canonicalize(&expected)
            .map_err(|error| map_io("Cannot resolve managed source checkout for cleanup", error))?;
        if canonical != expected {
            return Err(invalid(
                "Managed source checkout resolves outside its session-owned path",
            ));
        }
        verify_linked_worktree_belongs_to_origin(process, &origin, &expected)?;
        let head = rev_parse_head(process, &expected)?;
        if !recorded_commit_authorizes_head(&record, &head) {
            return Err(invalid(
                "Managed source checkout HEAD differs from its recorded commits",
            ));
        }
    }
    let registered = list_worktrees(process, &origin)?;
    let matching = matching_worktree(&registered, &expected);
    if let Some(matching) = matching
        && !matching.detached
    {
        return Err(invalid("Managed source registration is not detached"));
    }
    if source_exists && matching.is_none() {
        return Err(invalid(
            "Managed source root is not registered with its origin repository",
        ));
    }
    record.state = SourceCheckoutState::Cleaning;
    write_record(&transaction, &record)?;
    if source_exists {
        if !is_working_tree_clean_for_removal(process, &expected)? {
            return Err(invalid(
                "Managed source checkout is dirty and cannot be removed",
            ));
        }
        worktree_remove(process, &origin, &expected)?;
    } else if matching.is_some() {
        let authorized_commits = [
            record.pinned_commit.as_deref(),
            record.pending_commit.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        worktree_remove_stale_registration(process, &origin, &expected, &authorized_commits)?;
    }
    record.pending_commit = None;
    record.state = SourceCheckoutState::Cleaned;
    record.cleaned_up = true;
    write_record(&transaction, &record)?;
    Ok(record)
}

/// Materializes or resumes one immutable pinned source transaction.
fn prepare_pinned(
    options: &PrepareSourceOptions<'_>,
    session: &Path,
    transaction: &FileTransaction<'_>,
    existing: Option<ReviewSourceRecord>,
    process: &dyn Process,
) -> Result<ReviewSourceRecord, AppError> {
    let origin = canonical_existing_directory(
        options
            .origin_repository_root
            .ok_or_else(|| invalid("Pinned source requires an origin repository root"))?,
        "Origin repository",
    )?;
    let commit = options
        .pinned_commit
        .ok_or_else(|| invalid("Pinned source requires a commit"))?;
    validate_unexpected_snapshot_fields(options)?;
    verify_commit_exists(process, &origin, commit)?;
    let origin_text = path_text(&origin)?;
    let commit = commit.to_ascii_lowercase();

    if options.refresh {
        return refresh_pinned(
            options.reuse_existing,
            session,
            transaction,
            existing,
            &origin,
            &commit,
            process,
        );
    }

    if let Some(mut record) = existing {
        if record.cleaned_up {
            return Err(invalid(
                "A cleaned-up review source cannot be revived in the same session state",
            ));
        }
        if record.kind != SourceCheckoutKind::PinnedCommit
            || record.origin_repository_root.as_deref() != Some(origin_text)
            || record.pinned_commit.as_deref() != Some(commit.as_str())
        {
            return Err(invalid(
                "Existing review source targets a different kind, origin, or commit",
            ));
        }
        match record.state {
            SourceCheckoutState::Ready => {
                return verify_record_for_session(session, &record, None, None, process);
            }
            SourceCheckoutState::Preparing => {
                reconcile_preparing(
                    session,
                    transaction,
                    &mut record,
                    &origin,
                    &commit,
                    options.reuse_existing,
                    process,
                )?;
                return Ok(record);
            }
            SourceCheckoutState::Refreshing
            | SourceCheckoutState::Cleaning
            | SourceCheckoutState::Cleaned => {
                return Err(invalid(
                    "Existing pinned source is not in an initial preparation state",
                ));
            }
        }
    }

    if options.reuse_existing
        && rev_parse_head(process, &origin)? == commit
        && is_working_tree_clean(process, &origin)?
    {
        let record = ReviewSourceRecord {
            schema_version: 1,
            kind: SourceCheckoutKind::PinnedCommit,
            source_root: origin_text.to_owned(),
            origin_repository_root: Some(origin_text.to_owned()),
            pinned_commit: Some(commit),
            pending_commit: None,
            head_commit: None,
            diff_capture_path: None,
            managed_worktree: false,
            generation: 1,
            state: SourceCheckoutState::Ready,
            cleaned_up: false,
        };
        write_record(transaction, &record)?;
        return Ok(record);
    }

    reject_gitlink_commit(process, &origin, &commit)?;
    let worktree = canonical_managed_path(session);
    ensure_managed_path_unused(&worktree, &origin, process)?;
    let mut record = ReviewSourceRecord {
        schema_version: 1,
        kind: SourceCheckoutKind::PinnedCommit,
        source_root: path_text(&worktree)?.to_owned(),
        origin_repository_root: Some(origin_text.to_owned()),
        pinned_commit: Some(commit.clone()),
        pending_commit: None,
        head_commit: None,
        diff_capture_path: None,
        managed_worktree: true,
        generation: 1,
        state: SourceCheckoutState::Preparing,
        cleaned_up: false,
    };
    write_record(transaction, &record)?;
    worktree_add_if_missing(&worktree, &origin, &commit, process)?;
    verify_checkout(&worktree, &commit, process)?;
    record.state = SourceCheckoutState::Ready;
    write_record(transaction, &record)?;
    Ok(record)
}

/// Announces and completes one generation-incrementing pinned refresh.
fn refresh_pinned(
    reuse_existing: bool,
    session: &Path,
    transaction: &FileTransaction<'_>,
    existing: Option<ReviewSourceRecord>,
    origin: &Path,
    new_commit: &str,
    process: &dyn Process,
) -> Result<ReviewSourceRecord, AppError> {
    let mut record =
        existing.ok_or_else(|| invalid("Pinned refresh requires an existing source record"))?;
    if record.kind != SourceCheckoutKind::PinnedCommit
        || record.cleaned_up
        || !matches!(
            record.state,
            SourceCheckoutState::Ready | SourceCheckoutState::Refreshing
        )
    {
        return Err(invalid(
            "Pinned refresh requires an active ready or refreshing source",
        ));
    }
    if record.origin_repository_root.as_deref() != Some(path_text(origin)?) {
        return Err(invalid(
            "Pinned refresh origin differs from the existing source",
        ));
    }
    if record.managed_worktree {
        let expected = canonical_managed_path(session);
        validate_managed_identity(&record, &expected, origin)?;
        if record.state == SourceCheckoutState::Ready {
            let registered = list_worktrees(process, origin)?;
            let Some(worktree) = matching_worktree(&registered, &expected) else {
                return Err(invalid(
                    "Managed source is not registered with its origin repository",
                ));
            };
            if !worktree.detached || !expected.try_exists()? {
                return Err(invalid(
                    "Managed source refresh requires a present detached worktree",
                ));
            }
            verify_linked_worktree_belongs_to_origin(process, origin, &expected)?;
        }
    }
    if record.state == SourceCheckoutState::Ready
        && record.pinned_commit.as_deref() == Some(new_commit)
    {
        return verify_record_for_session(session, &record, Some(new_commit), None, process);
    }
    if record.state == SourceCheckoutState::Refreshing {
        if record.pending_commit.as_deref() != Some(new_commit) {
            return Err(invalid(
                "Interrupted refresh names a different pending commit",
            ));
        }
    } else {
        if !record.managed_worktree
            && reuse_existing
            && is_working_tree_clean(process, origin)?
            && rev_parse_head(process, origin)? == new_commit
        {
            // Reusing a clean origin at the target commit makes no filesystem
            // mutations, so publishing Ready atomically avoids an unnecessary
            // Refreshing intermediate state and any double-check race.
            path_text(origin)?.clone_into(&mut record.source_root);
            record.pinned_commit = Some(new_commit.to_owned());
            record.pending_commit = None;
            record.generation = record
                .generation
                .checked_add(1)
                .ok_or_else(|| invalid("Review source generation overflow"))?;
            record.state = SourceCheckoutState::Ready;
            write_record(transaction, &record)?;
            return Ok(record);
        }
        reject_gitlink_commit(process, origin, new_commit)?;
        record.state = SourceCheckoutState::Refreshing;
        record.pending_commit = Some(new_commit.to_owned());
        write_record(transaction, &record)?;
    }

    complete_refresh(
        reuse_existing,
        session,
        transaction,
        &mut record,
        origin,
        new_commit,
        process,
    )?;
    Ok(record)
}

/// Applies a previously announced refresh without changing source ownership.
fn complete_refresh(
    reuse_existing: bool,
    session: &Path,
    transaction: &FileTransaction<'_>,
    record: &mut ReviewSourceRecord,
    origin: &Path,
    commit: &str,
    process: &dyn Process,
) -> Result<(), AppError> {
    if record.pending_commit.as_deref() != Some(commit) {
        return Err(invalid(
            "Refresh completion requires the announced pending commit",
        ));
    }
    if record.managed_worktree {
        reject_gitlink_commit(process, origin, commit)?;
        let source = canonical_managed_path(session);
        validate_managed_identity(record, &source, origin)?;
        let registered = list_worktrees(process, origin)?;
        let matching = matching_worktree(&registered, &source);
        if source.try_exists()? {
            let Some(worktree) = matching else {
                return Err(invalid(
                    "Managed source is not registered with its origin repository",
                ));
            };
            if !worktree.detached {
                return Err(invalid("Managed source registration is not detached"));
            }
            verify_linked_worktree_belongs_to_origin(process, origin, &source)?;
        } else if matching.is_some() {
            let authorized_commits = [
                record.pinned_commit.as_deref(),
                record.pending_commit.as_deref(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
            worktree_remove_stale_registration(process, origin, &source, &authorized_commits)?;
        }
        if !source.try_exists()? {
            worktree_add_if_missing(&source, origin, commit, process)?;
        }
        if !is_working_tree_clean_for_removal(process, &source)? {
            return Err(invalid("Managed source checkout is dirty"));
        }
        let head = rev_parse_head(process, &source)?;
        // An unexpected third commit may contain user work. Do not switch away
        // from it because later cleanup could then discard its worktree reflog.
        if !recorded_commit_authorizes_head(record, &head) {
            return Err(invalid(
                "Managed source checkout HEAD differs from its recorded commits",
            ));
        }
        if head != commit {
            worktree_checkout_detached(process, &source, commit)?;
        }
        verify_checkout(&source, commit, process)?;
        record.pinned_commit = Some(commit.to_owned());
    } else {
        let origin_clean_at_commit =
            is_working_tree_clean(process, origin)? && rev_parse_head(process, origin)? == commit;
        if reuse_existing && origin_clean_at_commit {
            path_text(origin)?.clone_into(&mut record.source_root);
            record.pinned_commit = Some(commit.to_owned());
        } else {
            reject_gitlink_commit(process, origin, commit)?;
            let worktree = canonical_managed_path(session);
            ensure_managed_path_unused(&worktree, origin, process)?;
            path_text(&worktree)?.clone_into(&mut record.source_root);
            record.managed_worktree = true;
            // This durable ownership transfer authorizes retry and cleanup before
            // Git creates either filesystem or registration state.
            write_record(transaction, record)?;
            worktree_add_if_missing(&worktree, origin, commit, process)?;
            verify_checkout(&worktree, commit, process)?;
            record.pinned_commit = Some(commit.to_owned());
        }
    }
    record.pending_commit = None;
    record.generation = record
        .generation
        .checked_add(1)
        .ok_or_else(|| invalid("Review source generation overflow"))?;
    record.state = SourceCheckoutState::Ready;
    write_record(transaction, record)
}

/// Resumes initial preparation only under a matching durable Preparing record.
fn reconcile_preparing(
    session: &Path,
    transaction: &FileTransaction<'_>,
    record: &mut ReviewSourceRecord,
    origin: &Path,
    commit: &str,
    reuse_existing: bool,
    process: &dyn Process,
) -> Result<(), AppError> {
    let unmanaged_origin = !record.managed_worktree
        && fs::canonicalize(&record.source_root).is_ok_and(|path| path == origin);
    if unmanaged_origin
        && reuse_existing
        && rev_parse_head(process, origin)? == commit
        && is_working_tree_clean(process, origin)?
    {
        record.state = SourceCheckoutState::Ready;
        write_record(transaction, record)?;
        return Ok(());
    }
    reject_gitlink_commit(process, origin, commit)?;
    let worktree = canonical_managed_path(session);
    validate_record(record)?;
    if record.managed_worktree {
        validate_managed_identity(record, &worktree, origin)?;
        let registered = list_worktrees(process, origin)?;
        if worktree.try_exists()? {
            let Some(registration) = matching_worktree(&registered, &worktree) else {
                return Err(invalid(
                    "Preparing managed source is not registered with its origin repository",
                ));
            };
            if !registration.detached {
                return Err(invalid(
                    "Preparing managed source registration is not detached",
                ));
            }
            verify_linked_worktree_belongs_to_origin(process, origin, &worktree)?;
        } else if matching_worktree(&registered, &worktree).is_some() {
            worktree_remove_stale_registration(process, origin, &worktree, &[commit])?;
        }
    } else {
        ensure_managed_path_unused(&worktree, origin, process)?;
    }
    worktree_add_if_missing(&worktree, origin, commit, process)?;
    verify_checkout(&worktree, commit, process)?;
    path_text(&worktree)?.clone_into(&mut record.source_root);
    record.managed_worktree = true;
    record.state = SourceCheckoutState::Ready;
    write_record(transaction, record)
}

/// Binds an externally captured Git working tree without taking ownership.
fn prepare_working_tree_snapshot(
    options: &PrepareSourceOptions<'_>,
    transaction: &FileTransaction<'_>,
    existing: Option<ReviewSourceRecord>,
) -> Result<ReviewSourceRecord, AppError> {
    let source = canonical_existing_directory(
        options
            .source_root
            .ok_or_else(|| invalid("Working-tree snapshot requires a source root"))?,
        "Working-tree snapshot",
    )?;
    let origin = canonical_existing_directory(
        options
            .origin_repository_root
            .ok_or_else(|| invalid("Working-tree snapshot requires an origin repository root"))?,
        "Origin repository",
    )?;
    let head = options
        .head_commit
        .ok_or_else(|| invalid("Working-tree snapshot requires a HEAD commit"))?;
    validate_commit_text(head)?;
    let head = head.to_ascii_lowercase();
    if options.refresh {
        return Err(invalid("Refresh applies only to pinned commits"));
    }
    if options.pinned_commit.is_some() {
        return Err(invalid(
            "Working-tree snapshot cannot specify a pinned commit",
        ));
    }
    let diff = options
        .diff_capture_path
        .map(|path| canonical_existing_path(path, "Diff capture"))
        .transpose()?;
    let record = ReviewSourceRecord {
        schema_version: 1,
        kind: SourceCheckoutKind::WorkingTreeSnapshot,
        source_root: path_text(&source)?.to_owned(),
        origin_repository_root: Some(path_text(&origin)?.to_owned()),
        pinned_commit: None,
        pending_commit: None,
        head_commit: Some(head),
        diff_capture_path: diff
            .as_deref()
            .map(path_text)
            .transpose()?
            .map(str::to_owned),
        managed_worktree: false,
        generation: 1,
        state: SourceCheckoutState::Ready,
        cleaned_up: false,
    };
    accept_snapshot_record(&record, existing, transaction)
}

/// Binds an externally captured non-Git directory without taking ownership.
fn prepare_directory_snapshot(
    options: &PrepareSourceOptions<'_>,
    transaction: &FileTransaction<'_>,
    existing: Option<ReviewSourceRecord>,
) -> Result<ReviewSourceRecord, AppError> {
    let source = canonical_existing_directory(
        options
            .source_root
            .ok_or_else(|| invalid("Directory snapshot requires a source root"))?,
        "Directory snapshot",
    )?;
    if options.refresh {
        return Err(invalid("Refresh applies only to pinned commits"));
    }
    if options.origin_repository_root.is_some()
        || options.pinned_commit.is_some()
        || options.head_commit.is_some()
        || options.diff_capture_path.is_some()
    {
        return Err(invalid(
            "Directory snapshot accepts only a source root and lifecycle switches",
        ));
    }
    let record = ReviewSourceRecord {
        schema_version: 1,
        kind: SourceCheckoutKind::DirectorySnapshot,
        source_root: path_text(&source)?.to_owned(),
        origin_repository_root: None,
        pinned_commit: None,
        pending_commit: None,
        head_commit: None,
        diff_capture_path: None,
        managed_worktree: false,
        generation: 1,
        state: SourceCheckoutState::Ready,
        cleaned_up: false,
    };
    accept_snapshot_record(&record, existing, transaction)
}

/// Publishes a snapshot record once or verifies its idempotent replay.
fn accept_snapshot_record(
    record: &ReviewSourceRecord,
    existing: Option<ReviewSourceRecord>,
    transaction: &FileTransaction<'_>,
) -> Result<ReviewSourceRecord, AppError> {
    if let Some(existing) = existing {
        if existing.cleaned_up {
            return Err(invalid("A cleaned-up review source cannot be revived"));
        }
        if existing != *record {
            return Err(invalid("Existing review source does not match the request"));
        }
        return Ok(existing);
    }
    write_record(transaction, record)?;
    Ok(record.clone())
}

fn verify_record_for_session(
    session: &Path,
    record: &ReviewSourceRecord,
    expected_commit: Option<&str>,
    expected_generation: Option<u64>,
    process: &dyn Process,
) -> Result<ReviewSourceRecord, AppError> {
    let expected_commit = normalize_optional_commit(expected_commit)?;
    if record.managed_worktree {
        let expected = canonical_managed_path(session);
        let origin = required_origin(record)?;
        validate_managed_identity(record, &expected, origin)?;
        let worktrees = list_worktrees(process, origin)?;
        let Some(worktree) = matching_worktree(&worktrees, &expected) else {
            return Err(invalid(
                "Managed source is not registered with its origin repository",
            ));
        };
        if !worktree.detached {
            return Err(invalid("Managed source registration is not detached"));
        }
        verify_linked_worktree_belongs_to_origin(process, origin, &expected)?;
    }
    verify_record_unlocked(
        record,
        expected_commit.as_deref(),
        expected_generation,
        process,
    )
}

/// Verifies immutable source bytes after the caller protects the authority record.
fn verify_record_unlocked(
    record: &ReviewSourceRecord,
    expected_commit: Option<&str>,
    expected_generation: Option<u64>,
    process: &dyn Process,
) -> Result<ReviewSourceRecord, AppError> {
    validate_record(record)?;
    if record.cleaned_up || record.state != SourceCheckoutState::Ready {
        return Err(invalid(
            "Review source is not ready for source-dependent operations",
        ));
    }
    if let Some(expected) = expected_commit
        && (record.kind != SourceCheckoutKind::PinnedCommit
            || record.pinned_commit.as_deref() != Some(expected))
    {
        return Err(invalid("Review source does not match the expected commit"));
    }
    if expected_generation.is_some_and(|generation| generation != record.generation) {
        return Err(invalid(
            "Review source does not match the expected generation",
        ));
    }
    let source = canonical_existing_directory(Path::new(&record.source_root), "Review source")?;
    if source != Path::new(&record.source_root) {
        return Err(invalid("Review source path is not canonical"));
    }
    match record.kind {
        SourceCheckoutKind::PinnedCommit => {
            let commit = record
                .pinned_commit
                .as_deref()
                .ok_or_else(|| invalid("Pinned source lacks a commit"))?;
            verify_checkout(&source, commit, process)?;
        }
        SourceCheckoutKind::WorkingTreeSnapshot => {
            if let Some(diff) = &record.diff_capture_path {
                canonical_existing_path(Path::new(diff), "Diff capture")?;
            }
        }
        SourceCheckoutKind::DirectorySnapshot => {}
    }
    Ok(record.clone())
}

/// Confirms exact immutable HEAD and cleanliness for one checkout.
fn verify_checkout(path: &Path, commit: &str, process: &dyn Process) -> Result<(), AppError> {
    let commit = normalize_commit(commit)?;
    if rev_parse_head(process, path)? != commit {
        return Err(invalid("Review source HEAD differs from the pinned commit"));
    }
    if !is_working_tree_clean(process, path)? {
        return Err(invalid("Review source working tree is dirty"));
    }
    Ok(())
}

/// Finds the registered worktree for an existing or precisely absent path.
fn matching_worktree<'a>(worktrees: &'a [WorktreeInfo], path: &Path) -> Option<&'a WorktreeInfo> {
    for worktree in worktrees {
        match fs::canonicalize(&worktree.path) {
            Ok(candidate) if candidate == path => return Some(worktree),
            Err(error)
                if error.kind() == ErrorKind::NotFound
                    && equivalent_missing_path(&worktree.path, path).unwrap_or(false) =>
            {
                return Some(worktree);
            }
            Ok(_) | Err(_) => {}
        }
    }
    None
}

/// Identifies whether durable refresh metadata authorizes the current HEAD.
fn recorded_commit_authorizes_head(record: &ReviewSourceRecord, head: &str) -> bool {
    record.pinned_commit.as_deref() == Some(head) || record.pending_commit.as_deref() == Some(head)
}

/// Compares absent leaves through canonical existing parents.
fn equivalent_missing_path(left: &Path, right: &Path) -> Result<bool, AppError> {
    fn resolved(path: &Path) -> Result<PathBuf, AppError> {
        let parent = path
            .parent()
            .ok_or_else(|| invalid("Absent path lacks a parent"))?;
        let name = path
            .file_name()
            .ok_or_else(|| invalid("Absent path lacks a file name"))?;
        Ok(fs::canonicalize(parent)
            .map_err(|error| map_io("Cannot resolve parent of absent worktree path", error))?
            .join(name))
    }
    Ok(resolved(left)? == resolved(right)?)
}

/// Completes a recovery-authorized managed worktree at the requested commit.
fn worktree_add_if_missing(
    path: &Path,
    origin: &Path,
    commit: &str,
    process: &dyn Process,
) -> Result<(), AppError> {
    if !path.try_exists()? {
        worktree_add_detached(process, origin, path, commit)?;
    } else {
        let registered = list_worktrees(process, origin)?;
        let Some(worktree) = matching_worktree(&registered, path) else {
            return Err(invalid(
                "Source worktree path exists but is not registered with the origin repository",
            ));
        };
        if !worktree.detached {
            return Err(invalid(
                "Source worktree path is not registered as a detached worktree",
            ));
        }
        verify_linked_worktree_belongs_to_origin(process, origin, path)?;
        if !is_working_tree_clean(process, path)? {
            return Err(invalid("Registered source worktree is dirty"));
        }
        let head = rev_parse_head(process, path)?;
        // Initial preparation authorizes only its announced commit. Preserve a
        // differing HEAD instead of overwriting commit history not recorded here.
        if head != commit {
            return Err(invalid(
                "Source worktree HEAD differs from the announced preparation commit",
            ));
        }
    }
    Ok(())
}

/// Rejects commits that managed worktrees cannot initialize as usable sources.
fn reject_gitlink_commit(
    process: &dyn Process,
    origin: &Path,
    commit: &str,
) -> Result<(), AppError> {
    if commit_has_gitlinks(process, origin, commit)? {
        return Err(invalid(
            "Managed worktrees do not initialize Git submodules; prepare a clean checkout with initialized submodules and pass --reuse-existing",
        ));
    }
    Ok(())
}

/// Rejects unmanaged content or registrations before initial session adoption.
fn ensure_managed_path_unused(
    path: &Path,
    origin: &Path,
    process: &dyn Process,
) -> Result<(), AppError> {
    if !path.try_exists()? {
        if matching_worktree(&list_worktrees(process, origin)?, path).is_some() {
            return Err(invalid(
                "Source worktree path has an existing registration without recovery authority",
            ));
        }
        return Ok(());
    }
    if !path.is_dir() {
        return Err(invalid("Source worktree path is not a directory"));
    }
    Err(invalid(
        "Source worktree path already exists without matching recovery authority",
    ))
}

fn read_record_bytes(bytes: Option<Vec<u8>>) -> Result<Option<ReviewSourceRecord>, AppError> {
    bytes.map(|bytes| parse_record(&bytes)).transpose()
}

fn parse_record(bytes: &[u8]) -> Result<ReviewSourceRecord, AppError> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| invalid(format!("Invalid review source record: {error}")))?;
    let object = value
        .as_object()
        .ok_or_else(|| invalid("Invalid review source record: expected an object"))?;
    for field in [
        "originRepositoryRoot",
        "pinnedCommit",
        "pendingCommit",
        "headCommit",
        "diffCapturePath",
    ] {
        if !object.contains_key(field) {
            return Err(invalid(format!(
                "Invalid review source record: missing required {field}"
            )));
        }
    }
    let mut record: ReviewSourceRecord = serde_json::from_slice(bytes)
        .map_err(|error| invalid(format!("Invalid review source record: {error}")))?;
    validate_record(&record)?;
    for commit in [
        &mut record.pinned_commit,
        &mut record.pending_commit,
        &mut record.head_commit,
    ]
    .into_iter()
    .flatten()
    {
        commit.make_ascii_lowercase();
    }
    Ok(record)
}

fn validate_record(record: &ReviewSourceRecord) -> Result<(), AppError> {
    if record.schema_version != 1 {
        return Err(invalid(format!(
            "Unsupported review source schema version {}",
            record.schema_version
        )));
    }
    if record.generation == 0 {
        return Err(invalid("Review source generation must be positive"));
    }
    if !Path::new(&record.source_root).is_absolute() {
        return Err(invalid("Review source root must be absolute"));
    }
    if record.cleaned_up != (record.state == SourceCheckoutState::Cleaned) {
        return Err(invalid(
            "Review source cleanup flag disagrees with lifecycle state",
        ));
    }
    let commit_valid = |value: Option<&String>| value.is_some_and(|value| valid_commit(value));
    let commit_absent = |value: Option<&String>| value.is_none();
    match record.kind {
        SourceCheckoutKind::PinnedCommit => {
            if record.origin_repository_root.as_deref().is_none()
                || !Path::new(record.origin_repository_root.as_deref().unwrap_or_default())
                    .is_absolute()
                || !commit_valid(record.pinned_commit.as_ref())
                || record
                    .pending_commit
                    .as_ref()
                    .is_some_and(|commit| !valid_commit(commit))
                || record.head_commit.is_some()
                || record.diff_capture_path.is_some()
            {
                return Err(invalid("Pinned review source record fields are invalid"));
            }
            if record.state == SourceCheckoutState::Refreshing && record.pending_commit.is_none() {
                return Err(invalid("Refreshing pinned source lacks its pending commit"));
            }
            if !matches!(
                record.state,
                SourceCheckoutState::Refreshing | SourceCheckoutState::Cleaning
            ) && record.pending_commit.is_some()
            {
                return Err(invalid(
                    "Source outside refresh recovery unexpectedly has a pending commit",
                ));
            }
        }
        SourceCheckoutKind::WorkingTreeSnapshot => {
            if record.managed_worktree
                || record.origin_repository_root.is_none()
                || !commit_valid(record.head_commit.as_ref())
                || record.pinned_commit.is_some()
                || record.pending_commit.is_some()
                || record
                    .diff_capture_path
                    .as_deref()
                    .is_some_and(|path| !Path::new(path).is_absolute())
            {
                return Err(invalid(
                    "Working-tree snapshot review source record fields are invalid",
                ));
            }
        }
        SourceCheckoutKind::DirectorySnapshot => {
            if record.managed_worktree
                || record.origin_repository_root.is_some()
                || !commit_absent(record.pinned_commit.as_ref())
                || record.pending_commit.is_some()
                || record.head_commit.is_some()
                || record.diff_capture_path.is_some()
            {
                return Err(invalid(
                    "Directory snapshot review source record fields are invalid",
                ));
            }
        }
    }
    Ok(())
}

/// Enforces the path and origin authority of one session-managed checkout.
fn validate_managed_identity(
    record: &ReviewSourceRecord,
    expected: &Path,
    origin: &Path,
) -> Result<(), AppError> {
    if Path::new(&record.source_root) != expected {
        return Err(invalid(
            "Managed source root disagrees with the session worktree path",
        ));
    }
    if expected == origin {
        return Err(invalid(
            "Managed source root must differ from the origin repository",
        ));
    }
    Ok(())
}

fn required_origin(record: &ReviewSourceRecord) -> Result<&Path, AppError> {
    record
        .origin_repository_root
        .as_deref()
        .map(Path::new)
        .ok_or_else(|| invalid("Review source record lacks its origin repository"))
}

fn validate_unexpected_snapshot_fields(options: &PrepareSourceOptions<'_>) -> Result<(), AppError> {
    if options.source_root.is_some()
        || options.head_commit.is_some()
        || options.diff_capture_path.is_some()
    {
        return Err(invalid(
            "Pinned source does not accept snapshot-only fields",
        ));
    }
    Ok(())
}

fn validate_commit_text(commit: &str) -> Result<(), AppError> {
    if !valid_commit(commit) {
        return Err(invalid("Supply a full Git commit object ID"));
    }
    Ok(())
}

/// Produces the canonical identity retained by review source records.
fn normalize_commit(commit: &str) -> Result<String, AppError> {
    validate_commit_text(commit)?;
    Ok(commit.to_ascii_lowercase())
}

/// Normalizes an optional caller-supplied pinned commit before comparisons.
fn normalize_optional_commit(commit: Option<&str>) -> Result<Option<String>, AppError> {
    commit.map(normalize_commit).transpose()
}

fn valid_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn canonical_existing_directory(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    let canonical = canonical_existing_path(path, label)?;
    if !canonical.is_dir() {
        return Err(invalid(format!("{label} must be a directory")));
    }
    Ok(canonical)
}

fn canonical_existing_path(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    fs::canonicalize(path).map_err(|error| map_io(&format!("Cannot resolve {label}"), error))
}

fn canonical_managed_path(session: &Path) -> PathBuf {
    // The session path is canonical before this join, so this is the canonical
    // spelling when the worktree exists and the only allowed future spelling otherwise.
    session.join(MANAGED_WORKTREE_NAME)
}

fn write_record(
    transaction: &FileTransaction<'_>,
    record: &ReviewSourceRecord,
) -> Result<(), AppError> {
    validate_record(record)?;
    transaction.write_bytes(&serde_json::to_vec(record)?)
}

fn path_text(path: &Path) -> Result<&str, AppError> {
    path.to_str()
        .ok_or_else(|| invalid("Review source path is not valid Unicode"))
}

fn map_io(message: &str, error: std::io::Error) -> AppError {
    caused_by(
        if error.kind() == ErrorKind::NotFound {
            ss_ai_runtime::ErrorKind::InvalidInput
        } else {
            ss_ai_runtime::ErrorKind::Io
        },
        message.to_owned(),
        error,
    )
    .into()
}

fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}
