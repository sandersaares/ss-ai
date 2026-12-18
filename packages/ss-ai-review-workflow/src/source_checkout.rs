//! Durable source-root ownership for coordinator-bound review work.

use std::fs;
use std::io::ErrorKind;
use std::ops::Deref;
use std::path::{Path, PathBuf, absolute};

use jiff::Timestamp;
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
use uuid::Uuid;

/// Stable filename that binds all review source consumers to one coordinator record.
pub(crate) const SOURCE_RECORD_NAME: &str = "review-source.json";

/// Prefix reserved for coordinator-owned external worktree identities.
const MANAGED_WORKTREE_PREFIX: &str = "w-";
/// Marks the current version of the durable external owner binding.
const OWNER_SCHEMA_VERSION: u32 = 1;
/// Marks the current version of the review source authority record.
const SOURCE_SCHEMA_VERSION: u32 = 2;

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

/// Complete schema-v2 authority record for review source selection.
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
    /// Stable external managed-worktree identifier.
    pub worktree_id: Option<String>,
    /// Canonical root containing the managed worktree and owner marker.
    pub worktree_root: Option<String>,
    /// Canonical session directory that owns the managed worktree.
    pub owner_session_state: Option<String>,
    /// Source revision ordinal; refreshes increment it after verification.
    pub generation: u64,
    /// Durable lifecycle stage.
    pub state: SourceCheckoutState,
    /// Whether cleanup has permanently retired this record for the session.
    pub cleaned_up: bool,
}

/// Identifies the single session permitted to remove an external worktree.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorktreeOwner {
    /// Persisted schema version accepted by the current implementation.
    schema_version: u32,
    /// UTC instant at which this owner binding was allocated.
    created_at: String,
    /// Stable name of the owned worktree directory and marker.
    worktree_id: String,
    /// Canonical path at which Git materialized the worktree.
    worktree_path: String,
    /// Canonical session that owns this external worktree.
    owner_session_state: String,
    /// Canonical repository whose Git metadata owns the registration.
    origin_repository_root: String,
    /// Commits that current durable state authorizes for cleanup.
    authorized_commits: Vec<String>,
}

/// Summarizes external worktree pruning without hiding uncertain cleanup.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PruneWorktreesReceipt {
    /// Worktree and marker paths removed under verified Git authority.
    pub removed: Vec<String>,
    /// Live owner bindings that pruning must preserve.
    pub skipped_live: Vec<String>,
    /// Marker paths that require human or tooling investigation.
    pub manual_cleanup_required: Vec<String>,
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
#[expect(
    clippy::module_name_repetitions,
    reason = "The public name describes the checkout-specific option set"
)]
pub struct SourceCheckoutOptions<'a> {
    /// Existing session directory that owns the transaction and managed worktree.
    pub session_state: &'a Path,
    /// Explicit external root used by in-process callers instead of process environment.
    pub worktree_root_override: Option<&'a Path>,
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

/// Backward-compatible name for callers of the source preparation operation.
pub type PrepareSourceOptions<'a> = SourceCheckoutOptions<'a>;

/// Prepares one durable source selection or continues an interrupted transition.
pub fn prepare_source(
    options: &PrepareSourceOptions<'_>,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<ReviewSourceRecord, AppError> {
    let session = canonical_existing_directory(options.session_state, "Session state")?;
    let worktree_root = (options.kind == SourceCheckoutKind::PinnedCommit)
        .then(|| resolve_worktree_root(options.worktree_root_override, Some(&session)))
        .transpose()?;
    let record_path = session.join(SOURCE_RECORD_NAME);
    let transaction = FileTransaction::open_existing_parent(&record_path, clock)?;
    let existing = read_record_bytes(transaction.read_bytes()?)?;
    match options.kind {
        SourceCheckoutKind::PinnedCommit => prepare_pinned(
            options,
            &session,
            &worktree_root
                .ok_or_else(|| invalid("Pinned source lacks its external worktree root"))?,
            &transaction,
            existing,
            process,
            clock,
        ),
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
    if !record.managed_worktree {
        record.pending_commit = None;
        record.state = SourceCheckoutState::Cleaned;
        record.cleaned_up = true;
        write_record(&transaction, &record)?;
        return Ok(record);
    }

    let expected = managed_path(&record)?;
    let origin = required_origin(&record)?.to_path_buf();
    validate_managed_identity(&record, &session, &expected, &origin)?;
    let owner_path = owner_marker_path(&record)?;
    let owner_transaction = if owner_path.try_exists()? {
        Some(FileTransaction::open_existing_parent(&owner_path, clock)?)
    } else {
        None
    };
    let owner = if let Some(owner_transaction) = &owner_transaction {
        Some(read_and_validate_owner(
            owner_transaction,
            &record,
            &session,
            &origin,
            &owner_path,
        )?)
    } else {
        None
    };

    if record.cleaned_up {
        if let Some(owner) = &owner {
            remove_owner_marker(&owner_path, owner)?;
        }
        return Ok(record);
    }

    let source_exists = expected.try_exists()?;
    let registered = list_worktrees(process, &origin)?;
    let matching = matching_worktree(&registered, &expected);
    if (source_exists || matching.is_some()) && owner.is_none() {
        return Err(invalid(
            "Managed source cleanup lacks its durable owner marker",
        ));
    }
    validate_worktree_for_removal(
        &record,
        process,
        &origin,
        &expected,
        source_exists,
        matching,
        false,
    )?;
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
    if let Some(owner) = &owner {
        remove_owner_marker(&owner_path, owner)?;
    }
    Ok(record)
}

/// Materializes or resumes one immutable pinned source transaction.
fn prepare_pinned(
    options: &PrepareSourceOptions<'_>,
    session: &Path,
    worktree_root: &Path,
    transaction: &FileTransaction<'_>,
    existing: Option<ReviewSourceRecord>,
    process: &dyn Process,
    clock: &dyn Clock,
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
            worktree_root,
            clock,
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
                    worktree_root,
                    clock,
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
            schema_version: SOURCE_SCHEMA_VERSION,
            kind: SourceCheckoutKind::PinnedCommit,
            source_root: origin_text.to_owned(),
            origin_repository_root: Some(origin_text.to_owned()),
            pinned_commit: Some(commit),
            pending_commit: None,
            head_commit: None,
            diff_capture_path: None,
            managed_worktree: false,
            worktree_id: None,
            worktree_root: None,
            owner_session_state: None,
            generation: 1,
            state: SourceCheckoutState::Ready,
            cleaned_up: false,
        };
        write_record(transaction, &record)?;
        return Ok(record);
    }

    reject_gitlink_commit(process, &origin, &commit)?;
    ensure_worktree_root(worktree_root)?;
    let (owner, owner_transaction) = allocate_managed_worktree(
        worktree_root,
        session,
        &origin,
        &[commit.as_str()],
        process,
        clock,
    )?;
    let worktree = PathBuf::from(&owner.worktree_path);
    let mut record = ReviewSourceRecord {
        schema_version: SOURCE_SCHEMA_VERSION,
        kind: SourceCheckoutKind::PinnedCommit,
        source_root: path_text(&worktree)?.to_owned(),
        origin_repository_root: Some(origin_text.to_owned()),
        pinned_commit: Some(commit.clone()),
        pending_commit: None,
        head_commit: None,
        diff_capture_path: None,
        managed_worktree: true,
        worktree_id: Some(owner.worktree_id),
        worktree_root: Some(path_text(worktree_root)?.to_owned()),
        owner_session_state: Some(path_text(session)?.to_owned()),
        generation: 1,
        state: SourceCheckoutState::Preparing,
        cleaned_up: false,
    };
    write_record(transaction, &record)?;
    worktree_add_if_missing(&worktree, &origin, &commit, process)?;
    verify_checkout(&worktree, &commit, process)?;
    record.state = SourceCheckoutState::Ready;
    write_record(transaction, &record)?;
    drop(owner_transaction);
    Ok(record)
}

/// Announces and completes one generation-incrementing pinned refresh.
#[expect(
    clippy::too_many_arguments,
    reason = "All operands are distinct authority, lock, Git, and injected-environment boundaries"
)]
fn refresh_pinned(
    reuse_existing: bool,
    session: &Path,
    transaction: &FileTransaction<'_>,
    existing: Option<ReviewSourceRecord>,
    origin: &Path,
    new_commit: &str,
    process: &dyn Process,
    worktree_root: &Path,
    clock: &dyn Clock,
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
        let expected = managed_path(&record)?;
        validate_managed_identity(&record, session, &expected, origin)?;
        if record.state == SourceCheckoutState::Ready {
            {
                let owner_path = owner_marker_path(&record)?;
                let owner_transaction = FileTransaction::open_existing_parent(&owner_path, clock)?;
                // Validate before announcing Refreshing so failure leaves the ready
                // record authoritative. The source lock is already held, preserving
                // source-before-owner order; scope the owner lock for completion.
                read_and_validate_owner(&owner_transaction, &record, session, origin, &owner_path)?;
            }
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
        worktree_root,
        clock,
    )?;
    Ok(record)
}

/// Applies a previously announced refresh without changing source ownership.
#[expect(
    clippy::too_many_arguments,
    reason = "The completion step must retain the existing authority transaction and injected effects"
)]
fn complete_refresh(
    reuse_existing: bool,
    session: &Path,
    transaction: &FileTransaction<'_>,
    record: &mut ReviewSourceRecord,
    origin: &Path,
    commit: &str,
    process: &dyn Process,
    worktree_root: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    if record.pending_commit.as_deref() != Some(commit) {
        return Err(invalid(
            "Refresh completion requires the announced pending commit",
        ));
    }
    if record.managed_worktree {
        reject_gitlink_commit(process, origin, commit)?;
        let source = managed_path(record)?;
        validate_managed_identity(record, session, &source, origin)?;
        let owner_path = owner_marker_path(record)?;
        let owner_transaction = FileTransaction::open_existing_parent(&owner_path, clock)?;
        let mut owner =
            read_and_validate_owner(&owner_transaction, record, session, origin, &owner_path)?;
        owner.authorized_commits = authorized_commits(record)
            .into_iter()
            .map(str::to_owned)
            .collect();
        write_owner(&owner_transaction, &owner)?;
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
        owner.authorized_commits = vec![commit.to_owned()];
        write_owner(&owner_transaction, &owner)?;
    } else {
        let origin_clean_at_commit =
            is_working_tree_clean(process, origin)? && rev_parse_head(process, origin)? == commit;
        if reuse_existing && origin_clean_at_commit {
            path_text(origin)?.clone_into(&mut record.source_root);
            record.pinned_commit = Some(commit.to_owned());
        } else {
            reject_gitlink_commit(process, origin, commit)?;
            ensure_worktree_root(worktree_root)?;
            let (owner, owner_transaction) = allocate_managed_worktree(
                worktree_root,
                session,
                origin,
                &authorized_commits(record),
                process,
                clock,
            )?;
            let worktree = PathBuf::from(&owner.worktree_path);
            bind_managed_record(record, session, worktree_root, &owner)?;
            // This durable ownership transfer authorizes retry and cleanup before
            // Git creates either filesystem or registration state.
            write_record(transaction, record)?;
            worktree_add_if_missing(&worktree, origin, commit, process)?;
            verify_checkout(&worktree, commit, process)?;
            record.pinned_commit = Some(commit.to_owned());
            let mut owner = owner;
            owner.authorized_commits = vec![commit.to_owned()];
            write_owner(&owner_transaction, &owner)?;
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
#[expect(
    clippy::too_many_arguments,
    reason = "Recovery must retain the authority transaction, source identity, and injected effects"
)]
fn reconcile_preparing(
    session: &Path,
    transaction: &FileTransaction<'_>,
    record: &mut ReviewSourceRecord,
    origin: &Path,
    commit: &str,
    reuse_existing: bool,
    process: &dyn Process,
    worktree_root: &Path,
    clock: &dyn Clock,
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
    validate_record(record)?;
    let owner_transaction;
    let worktree;
    if record.managed_worktree {
        worktree = managed_path(record)?;
        validate_managed_identity(record, session, &worktree, origin)?;
        let owner_path = owner_marker_path(record)?;
        owner_transaction = Some(FileTransaction::open_existing_parent(&owner_path, clock)?);
        let owner = read_and_validate_owner(
            owner_transaction
                .as_ref()
                .expect("owner transaction was opened"),
            record,
            session,
            origin,
            &owner_path,
        )?;
        debug_assert_eq!(owner.worktree_path, path_text(&worktree)?);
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
            worktree_remove_stale_registration(
                process,
                origin,
                &worktree,
                &authorized_commits(record),
            )?;
        }
    } else {
        ensure_worktree_root(worktree_root)?;
        let allocation =
            allocate_managed_worktree(worktree_root, session, origin, &[commit], process, clock)?;
        worktree = PathBuf::from(&allocation.0.worktree_path);
        bind_managed_record(record, session, worktree_root, &allocation.0)?;
        owner_transaction = Some(allocation.1);
        write_record(transaction, record)?;
    }
    worktree_add_if_missing(&worktree, origin, commit, process)?;
    verify_checkout(&worktree, commit, process)?;
    path_text(&worktree)?.clone_into(&mut record.source_root);
    record.managed_worktree = true;
    record.state = SourceCheckoutState::Ready;
    write_record(transaction, record)?;
    drop(owner_transaction);
    Ok(())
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
        schema_version: SOURCE_SCHEMA_VERSION,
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
        worktree_id: None,
        worktree_root: None,
        owner_session_state: None,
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
        schema_version: SOURCE_SCHEMA_VERSION,
        kind: SourceCheckoutKind::DirectorySnapshot,
        source_root: path_text(&source)?.to_owned(),
        origin_repository_root: None,
        pinned_commit: None,
        pending_commit: None,
        head_commit: None,
        diff_capture_path: None,
        managed_worktree: false,
        worktree_id: None,
        worktree_root: None,
        owner_session_state: None,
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
        let expected = managed_path(record)?;
        let origin = required_origin(record)?;
        validate_managed_identity(record, session, &expected, origin)?;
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
        "worktreeId",
        "worktreeRoot",
        "ownerSessionState",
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
    if record.schema_version != SOURCE_SCHEMA_VERSION {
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
    if record.managed_worktree {
        let worktree_id = record
            .worktree_id
            .as_deref()
            .ok_or_else(|| invalid("Managed source lacks a worktree identifier"))?;
        if !valid_worktree_id(worktree_id) {
            return Err(invalid("Managed source has an invalid worktree identifier"));
        }
        let root = record
            .worktree_root
            .as_deref()
            .ok_or_else(|| invalid("Managed source lacks its external worktree root"))?;
        let owner_session = record
            .owner_session_state
            .as_deref()
            .ok_or_else(|| invalid("Managed source lacks its owner session state"))?;
        if !Path::new(root).is_absolute()
            || !Path::new(owner_session).is_absolute()
            || Path::new(&record.source_root) != Path::new(root).join(worktree_id)
        {
            return Err(invalid("Managed source worktree paths are invalid"));
        }
    } else if record.worktree_id.is_some()
        || record.worktree_root.is_some()
        || record.owner_session_state.is_some()
    {
        return Err(invalid(
            "Unmanaged source unexpectedly has managed worktree identity",
        ));
    }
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
    session: &Path,
    expected: &Path,
    origin: &Path,
) -> Result<(), AppError> {
    reject_session_local_origin(session, origin)?;
    let recorded_root = record
        .worktree_root
        .as_deref()
        .map(Path::new)
        .ok_or_else(|| invalid("Managed source record lacks its worktree root"))?;
    let canonical_root = canonicalize_future_path(recorded_root)?;
    if canonical_root != recorded_root {
        return Err(invalid(
            "Managed worktree root is not its canonical external path",
        ));
    }
    if canonical_root.starts_with(session) {
        return Err(invalid(
            "Managed worktree root cannot equal or reside inside session state",
        ));
    }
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
    if record.owner_session_state.as_deref() != path_text(session).ok() {
        return Err(invalid(
            "Managed source owner differs from the current session state",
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

/// Resolves the canonical external worktree root without creating it.
pub fn resolve_worktree_root(
    override_path: Option<&Path>,
    session: Option<&Path>,
) -> Result<PathBuf, AppError> {
    let configured = if let Some(path) = override_path {
        path.to_path_buf()
    } else if let Some(path) = nonempty_env_path("SS_AI_WORKTREE_ROOT") {
        path
    } else {
        #[cfg(windows)]
        if let Some(local_app_data) = nonempty_env_path("LOCALAPPDATA") {
            local_app_data.join("ss-ai").join("wt")
        } else {
            unix_worktree_root()?
        }
        #[cfg(not(windows))]
        {
            unix_worktree_root()?
        }
    };
    if configured
        .components()
        .any(|component| component == std::path::Component::ParentDir)
    {
        return Err(invalid(
            "External managed worktree root cannot contain parent components",
        ));
    }
    let configured = absolute(configured)
        .map_err(|error| map_io("Cannot resolve the external managed worktree root", error))?;
    let root = canonicalize_future_path(&configured)?;
    if let Some(session) = session {
        let session = fs::canonicalize(session)
            .map_err(|error| map_io("Cannot resolve session state", error))?;
        if root.starts_with(&session) {
            return Err(invalid(
                "External managed worktree root cannot equal or reside inside session state",
            ));
        }
    }
    Ok(root)
}

/// Resolves the Unix data-home convention used when no Windows local app data exists.
#[cfg(any(not(windows), test))]
fn unix_worktree_root() -> Result<PathBuf, AppError> {
    if let Some(data_home) = nonempty_env_path("XDG_DATA_HOME") {
        return Ok(data_home.join("ss-ai").join("wt"));
    }
    let home = nonempty_env_path("HOME").ok_or_else(|| {
        invalid("Cannot resolve external worktree root without XDG_DATA_HOME or HOME")
    })?;
    Ok(home.join(".local").join("share").join("ss-ai").join("wt"))
}

/// Resolves the Unix data-home convention on Windows only as a final fallback.
#[cfg(all(windows, not(test)))]
fn unix_worktree_root() -> Result<PathBuf, AppError> {
    if let Some(data_home) = nonempty_env_path("XDG_DATA_HOME") {
        return Ok(data_home.join("ss-ai").join("wt"));
    }
    let home = nonempty_env_path("HOME").ok_or_else(|| {
        invalid(
            "Cannot resolve external worktree root without LOCALAPPDATA, XDG_DATA_HOME, or HOME",
        )
    })?;
    Ok(home.join(".local").join("share").join("ss-ai").join("wt"))
}

/// Returns a nonempty process environment path for default root resolution.
fn nonempty_env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Resolves symlinks in the nearest existing ancestor of a future path.
fn canonicalize_future_path(path: &Path) -> Result<PathBuf, AppError> {
    if path
        .components()
        .any(|component| component == std::path::Component::ParentDir)
    {
        return Err(invalid(
            "External managed worktree root cannot contain parent components",
        ));
    }
    let mut ancestor = path;
    let mut suffix = Vec::new();
    loop {
        match fs::canonicalize(ancestor) {
            Ok(canonical) => {
                let mut resolved = canonical;
                for component in suffix.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let Some(name) = ancestor.file_name() else {
                    return Err(map_io(
                        "Cannot find a canonical ancestor for external worktree root",
                        error,
                    ));
                };
                suffix.push(name.to_owned());
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| invalid("External worktree root lacks a parent"))?;
            }
            Err(error) => {
                return Err(map_io(
                    "Cannot resolve external managed worktree root",
                    error,
                ));
            }
        }
    }
}

/// Creates the external root only after its session boundary has been checked.
fn ensure_worktree_root(root: &Path) -> Result<(), AppError> {
    fs::create_dir_all(root)
        .map_err(|error| map_io("Cannot create external managed worktree root", error))
}

/// Allocates a unique durable owner marker and retained sibling lock.
fn allocate_managed_worktree<'a>(
    root: &Path,
    session: &Path,
    origin: &Path,
    authorized_commits: &[&str],
    process: &dyn Process,
    clock: &'a dyn Clock,
) -> Result<(WorktreeOwner, FileTransaction<'a>), AppError> {
    reject_session_local_origin(session, origin)?;
    loop {
        let random = Uuid::new_v4().simple().to_string();
        let random = random.bytes().take(16).map(char::from).collect::<String>();
        let worktree_id = format!("{MANAGED_WORKTREE_PREFIX}{random}");
        let worktree_path = root.join(&worktree_id);
        if worktree_path.try_exists()? {
            continue;
        }
        let owner_path = worktree_path
            .parent()
            .ok_or_else(|| invalid("Managed worktree path lacks a parent"))?
            .join(format!("{worktree_id}.owner.json"));
        if owner_path.try_exists()? {
            continue;
        }
        let transaction = FileTransaction::open_existing_parent(&owner_path, clock)?;
        if owner_path.try_exists()? || transaction.read_bytes()?.is_some() {
            continue;
        }
        ensure_managed_path_unused(&worktree_path, origin, process)?;
        let owner = WorktreeOwner {
            schema_version: OWNER_SCHEMA_VERSION,
            created_at: clock.now().to_string(),
            worktree_id,
            worktree_path: path_text(&worktree_path)?.to_owned(),
            owner_session_state: path_text(session)?.to_owned(),
            origin_repository_root: path_text(origin)?.to_owned(),
            authorized_commits: authorized_commits
                .iter()
                .map(|commit| (*commit).to_ascii_lowercase())
                .collect(),
        };
        write_owner(&transaction, &owner)?;
        return Ok((owner, transaction));
    }
}

/// Binds an unmanaged record to a newly allocated managed worktree.
fn bind_managed_record(
    record: &mut ReviewSourceRecord,
    session: &Path,
    root: &Path,
    owner: &WorktreeOwner,
) -> Result<(), AppError> {
    record.managed_worktree = true;
    record.worktree_id = Some(owner.worktree_id.clone());
    record.worktree_root = Some(path_text(root)?.to_owned());
    record.owner_session_state = Some(path_text(session)?.to_owned());
    owner.worktree_path.clone_into(&mut record.source_root);
    Ok(())
}

/// Returns the exact managed path represented by a validated v2 record.
fn managed_path(record: &ReviewSourceRecord) -> Result<PathBuf, AppError> {
    let root = record
        .worktree_root
        .as_deref()
        .ok_or_else(|| invalid("Managed source record lacks its worktree root"))?;
    let id = record
        .worktree_id
        .as_deref()
        .ok_or_else(|| invalid("Managed source record lacks its worktree identifier"))?;
    Ok(Path::new(root).join(id))
}

/// Returns the owner marker selected by a managed source record.
fn owner_marker_path(record: &ReviewSourceRecord) -> Result<PathBuf, AppError> {
    let root = record
        .worktree_root
        .as_deref()
        .ok_or_else(|| invalid("Managed source record lacks its worktree root"))?;
    let id = record
        .worktree_id
        .as_deref()
        .ok_or_else(|| invalid("Managed source record lacks its worktree identifier"))?;
    Ok(Path::new(root).join(format!("{id}.owner.json")))
}

/// Parses and validates the owner binding while its transaction lock is held.
fn read_and_validate_owner(
    transaction: &FileTransaction<'_>,
    record: &ReviewSourceRecord,
    session: &Path,
    origin: &Path,
    marker_path: &Path,
) -> Result<WorktreeOwner, AppError> {
    let bytes = transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Managed source owner marker is missing"))?;
    let mut owner: WorktreeOwner = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("Invalid worktree owner marker: {error}")))?;
    for commit in &mut owner.authorized_commits {
        commit.make_ascii_lowercase();
    }
    validate_owner(&owner)?;
    validate_owner_marker_path(marker_path, &owner)?;
    if owner.worktree_id.as_str() != record.worktree_id.as_deref().unwrap_or_default()
        || owner.worktree_path != record.source_root
        || owner.owner_session_state.as_str() != path_text(session)?
        || owner.origin_repository_root.as_str() != path_text(origin)?
        || owner_marker_path_from(&owner) != owner_marker_path(record)?
    {
        return Err(invalid(
            "Worktree owner marker disagrees with review source authority",
        ));
    }
    Ok(owner)
}

/// Validates owner marker schema and bounded identity fields.
fn validate_owner(owner: &WorktreeOwner) -> Result<(), AppError> {
    if owner.schema_version != OWNER_SCHEMA_VERSION {
        return Err(invalid(format!(
            "Unsupported worktree owner schema version {}",
            owner.schema_version
        )));
    }
    if !valid_worktree_id(&owner.worktree_id)
        || !valid_utc_timestamp(&owner.created_at)
        || !Path::new(&owner.worktree_path).is_absolute()
        || Path::new(&owner.worktree_path)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(owner.worktree_id.as_str())
        || !Path::new(&owner.owner_session_state).is_absolute()
        || !Path::new(&owner.origin_repository_root).is_absolute()
        || owner.authorized_commits.is_empty()
        || owner
            .authorized_commits
            .iter()
            .any(|commit| !valid_commit(commit))
    {
        return Err(invalid("Worktree owner marker fields are invalid"));
    }
    Ok(())
}

/// Returns a marker path without requiring its worktree to exist.
fn owner_marker_path_from(owner: &WorktreeOwner) -> PathBuf {
    Path::new(&owner.worktree_path)
        .parent()
        .unwrap_or_else(|| Path::new(&owner.worktree_path))
        .join(format!("{}.owner.json", owner.worktree_id))
}

/// Publishes validated owner bytes through its retained transaction.
fn write_owner(transaction: &FileTransaction<'_>, owner: &WorktreeOwner) -> Result<(), AppError> {
    validate_owner(owner)?;
    transaction.write_bytes(&serde_json::to_vec(owner)?)
}

/// Removes a marker only after durable review authority retires it.
fn remove_owner_marker(path: &Path, owner: &WorktreeOwner) -> Result<(), AppError> {
    validate_owner(owner)?;
    validate_owner_marker_path(path, owner)?;
    fs::remove_file(path).map_err(|error| map_io("Cannot remove worktree owner marker", error))
}

/// Returns the commits recorded by the source lifecycle for cleanup authorization.
fn authorized_commits(record: &ReviewSourceRecord) -> Vec<&str> {
    [
        record.pinned_commit.as_deref(),
        record.pending_commit.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Checks a managed worktree using cleanup authority from the source record.
fn validate_worktree_for_removal(
    record: &ReviewSourceRecord,
    process: &dyn Process,
    origin: &Path,
    worktree: &Path,
    source_exists: bool,
    matching: Option<&WorktreeInfo>,
    check_cleanliness: bool,
) -> Result<(), AppError> {
    if source_exists {
        let canonical = fs::canonicalize(worktree)
            .map_err(|error| map_io("Cannot resolve managed source checkout for cleanup", error))?;
        if canonical != worktree {
            return Err(invalid(
                "Managed source checkout resolves outside its recorded path",
            ));
        }
        verify_linked_worktree_belongs_to_origin(process, origin, worktree)?;
        let head = rev_parse_head(process, worktree)?;
        if !recorded_commit_authorizes_head(record, &head) {
            return Err(invalid(
                "Managed source checkout HEAD differs from its recorded commits",
            ));
        }
    }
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
    if check_cleanliness && source_exists && !is_working_tree_clean_for_removal(process, worktree)?
    {
        return Err(invalid(
            "Managed source checkout is dirty and cannot be removed",
        ));
    }
    Ok(())
}

/// Tests the fixed `w-` plus 16 lowercase hexadecimal identity grammar.
fn valid_worktree_id(value: &str) -> bool {
    let Some(suffix) = value.strip_prefix(MANAGED_WORKTREE_PREFIX) else {
        return false;
    };
    suffix.len() == 16
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// Removes only provably abandoned external worktrees that pass Git authority checks.
pub fn prune_abandoned_worktrees(
    worktree_root: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<PruneWorktreesReceipt, AppError> {
    let root = resolve_worktree_root(Some(worktree_root), None)?;
    let mut receipt = PruneWorktreesReceipt {
        removed: Vec::new(),
        skipped_live: Vec::new(),
        manual_cleanup_required: Vec::new(),
    };
    if !root.try_exists()? {
        return Ok(receipt);
    }
    if !root.is_dir() {
        return Err(invalid("External worktree root is not a directory"));
    }
    let mut markers = fs::read_dir(&root)
        .map_err(|error| map_io("Cannot enumerate external worktree owner markers", error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| map_io("Cannot read external worktree owner marker entry", error))?;
    markers.sort_by_key(fs::DirEntry::file_name);
    for entry in markers {
        let marker_path = entry.path();
        let Some(file_name) = marker_path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !file_name.starts_with(MANAGED_WORKTREE_PREFIX) || !file_name.ends_with(".owner.json") {
            continue;
        }
        let marker_text = marker_path.to_string_lossy().into_owned();
        let Ok(initial) = read_owner_path(&marker_path, clock) else {
            receipt.manual_cleanup_required.push(marker_text);
            continue;
        };
        let session = Path::new(&initial.owner_session_state);
        match session.try_exists() {
            Ok(true) => {
                match prune_with_existing_session(&root, &marker_path, &initial, process, clock) {
                    Ok(PruneDecision::Removed(path)) => receipt.removed.push(path),
                    Ok(PruneDecision::Live(path)) => receipt.skipped_live.push(path),
                    Ok(PruneDecision::Uncertain) | Err(_) => {
                        receipt.manual_cleanup_required.push(marker_text);
                    }
                }
            }
            Ok(false) => match prune_with_missing_session(&marker_path, &initial, process, clock) {
                Ok(PruneDecision::Removed(path)) => receipt.removed.push(path),
                Ok(PruneDecision::Live(path)) => receipt.skipped_live.push(path),
                Ok(PruneDecision::Uncertain) | Err(_) => {
                    receipt.manual_cleanup_required.push(marker_text);
                }
            },
            Err(_) => receipt.manual_cleanup_required.push(marker_text),
        }
    }
    Ok(receipt)
}

/// Classifies one marker after lock-ordered abandonment analysis.
enum PruneDecision {
    /// The worktree and owner marker were removed.
    Removed(String),
    /// A current source record still owns the worktree.
    Live(String),
    /// The marker cannot be classified with sufficient authority.
    Uncertain,
}

/// Prunes after locking the live session authority before the owner marker.
fn prune_with_existing_session(
    root: &Path,
    marker_path: &Path,
    initial: &WorktreeOwner,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<PruneDecision, AppError> {
    let session = Path::new(&initial.owner_session_state);
    let review_path = session.join(SOURCE_RECORD_NAME);
    let review_transaction = FileTransaction::open_existing_parent(&review_path, clock)?;
    let owner_transaction = FileTransaction::open_existing_parent(marker_path, clock)?;
    let owner = read_and_validate_prune_owner(&owner_transaction, initial, marker_path, root)?;
    let Some(record_bytes) = review_transaction.read_bytes()? else {
        return Ok(PruneDecision::Uncertain);
    };
    let record = parse_record(&record_bytes)?;
    let cleaned = record.cleaned_up || record.state == SourceCheckoutState::Cleaned;
    let abandoned = cleaned
        || !record.managed_worktree
        || record.worktree_id.as_deref() != Some(owner.worktree_id.as_str());
    if !abandoned {
        if owner_binding_matches_record(&record, &owner, session).is_err() {
            return Ok(PruneDecision::Uncertain);
        }
        return Ok(PruneDecision::Live(owner.worktree_path));
    }
    remove_abandoned_worktree(&owner, marker_path, cleaned, process)?;
    Ok(PruneDecision::Removed(owner.worktree_path))
}

/// Prunes a marker whose owner session disappeared, rechecking under marker lock.
fn prune_with_missing_session(
    marker_path: &Path,
    initial: &WorktreeOwner,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<PruneDecision, AppError> {
    let owner_transaction = FileTransaction::open_existing_parent(marker_path, clock)?;
    let owner = read_and_validate_prune_owner(
        &owner_transaction,
        initial,
        marker_path,
        marker_path
            .parent()
            .ok_or_else(|| invalid("Worktree owner marker lacks a parent"))?,
    )?;
    if Path::new(&owner.owner_session_state).try_exists()? {
        return Ok(PruneDecision::Uncertain);
    }
    remove_abandoned_worktree(&owner, marker_path, false, process)?;
    Ok(PruneDecision::Removed(owner.worktree_path))
}

/// Parses an owner marker before lock acquisition so pruning can find its session.
fn read_owner_path(path: &Path, clock: &dyn Clock) -> Result<WorktreeOwner, AppError> {
    let transaction = FileTransaction::open_existing_parent(path, clock)?;
    let bytes = transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Worktree owner marker disappeared"))?;
    let mut owner: WorktreeOwner = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("Invalid worktree owner marker: {error}")))?;
    for commit in &mut owner.authorized_commits {
        commit.make_ascii_lowercase();
    }
    validate_owner(&owner)?;
    validate_owner_marker_path(path, &owner)?;
    Ok(owner)
}

/// Revalidates marker bytes after acquiring their retained sibling lock.
fn read_and_validate_prune_owner(
    transaction: &FileTransaction<'_>,
    initial: &WorktreeOwner,
    marker_path: &Path,
    root: &Path,
) -> Result<WorktreeOwner, AppError> {
    let bytes = transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Worktree owner marker disappeared"))?;
    let mut owner: WorktreeOwner = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("Invalid worktree owner marker: {error}")))?;
    for commit in &mut owner.authorized_commits {
        commit.make_ascii_lowercase();
    }
    validate_owner(&owner)?;
    validate_owner_marker_path(marker_path, &owner)?;
    if owner != *initial || Path::new(&owner.worktree_path).parent() != Some(root) {
        return Err(invalid(
            "Worktree owner marker changed while pruning acquired its lock",
        ));
    }
    Ok(owner)
}

/// Ensures a live record and marker describe the same source authority.
fn owner_binding_matches_record(
    record: &ReviewSourceRecord,
    owner: &WorktreeOwner,
    session: &Path,
) -> Result<(), AppError> {
    let origin = required_origin(record)?;
    validate_managed_identity(
        record,
        session,
        &PathBuf::from(&owner.worktree_path),
        origin,
    )?;
    read_and_validate_owner_binding(record, owner, session, origin)
}

/// Applies the shared owner-to-source comparison without reopening the marker.
fn read_and_validate_owner_binding(
    record: &ReviewSourceRecord,
    owner: &WorktreeOwner,
    session: &Path,
    origin: &Path,
) -> Result<(), AppError> {
    if owner.worktree_id.as_str() != record.worktree_id.as_deref().unwrap_or_default()
        || owner.worktree_path != record.source_root
        || owner.owner_session_state.as_str() != path_text(session)?
        || owner.origin_repository_root.as_str() != path_text(origin)?
        || owner_marker_path_from(owner) != owner_marker_path(record)?
    {
        return Err(invalid(
            "Worktree owner marker disagrees with review source authority",
        ));
    }
    Ok(())
}

/// Removes one abandoned worktree without any force or recursive fallback.
fn remove_abandoned_worktree(
    owner: &WorktreeOwner,
    marker_path: &Path,
    allow_cleaned_marker_only: bool,
    process: &dyn Process,
) -> Result<(), AppError> {
    let origin = canonical_existing_directory(
        Path::new(&owner.origin_repository_root),
        "Abandoned worktree origin",
    )?;
    let worktree = Path::new(&owner.worktree_path);
    let source_exists = worktree.try_exists()?;
    let registered = list_worktrees(process, &origin)?;
    let matching = matching_worktree(&registered, worktree);
    if source_exists {
        let canonical = fs::canonicalize(worktree)
            .map_err(|error| map_io("Cannot resolve abandoned worktree", error))?;
        if canonical != worktree {
            return Err(invalid(
                "Abandoned worktree path resolves outside its marker",
            ));
        }
        verify_linked_worktree_belongs_to_origin(process, &origin, worktree)?;
        let head = rev_parse_head(process, worktree)?;
        if !owner
            .authorized_commits
            .iter()
            .any(|commit| commit == &head)
        {
            return Err(invalid("Abandoned worktree HEAD is not authorized"));
        }
        let Some(registration) = matching else {
            return Err(invalid(
                "Abandoned worktree is not registered with its origin",
            ));
        };
        if !registration.detached {
            return Err(invalid("Abandoned worktree registration is not detached"));
        }
        if !is_working_tree_clean_for_removal(process, worktree)? {
            return Err(invalid("Abandoned worktree is dirty and cannot be removed"));
        }
        worktree_remove(process, &origin, worktree)?;
    } else if let Some(registration) = matching {
        if !registration.detached {
            return Err(invalid("Abandoned worktree registration is not detached"));
        }
        worktree_remove_stale_registration(
            process,
            &origin,
            worktree,
            &owner
                .authorized_commits
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        )?;
    } else if !allow_cleaned_marker_only {
        return Err(invalid(
            "Abandoned worktree is neither present nor registered",
        ));
    }
    fs::remove_file(marker_path).map_err(|error| map_io("Cannot remove owner marker", error))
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

/// Accepts only the UTC spelling emitted for owner allocation timestamps.
fn valid_utc_timestamp(value: &str) -> bool {
    value.ends_with('Z') && value.parse::<Timestamp>().is_ok()
}

/// Binds an owner marker read to the filename derived from its parsed identity.
fn validate_owner_marker_path(path: &Path, owner: &WorktreeOwner) -> Result<(), AppError> {
    let expected = format!("{}.owner.json", owner.worktree_id);
    if path.file_name().and_then(|name| name.to_str()) != Some(expected.as_str()) {
        return Err(invalid(
            "Worktree owner marker filename disagrees with its worktree identifier",
        ));
    }
    Ok(())
}

/// Rejects origins whose Git metadata can be invalidated with session state.
fn reject_session_local_origin(session: &Path, origin: &Path) -> Result<(), AppError> {
    let origin_git = canonicalize_future_path(&origin.join(".git"))?;
    if origin.starts_with(session) || session.starts_with(origin_git) {
        return Err(invalid(
            "Managed worktree origin cannot equal or reside inside session state, and session state cannot reside inside the origin Git metadata",
        ));
    }
    Ok(())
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
