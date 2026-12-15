//! Snapshot explicitly configured instruction roots for focus-area preparation.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf, is_separator};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, NativeProcess, ResourceLock, caused_by, fail, read_bytes,
    require_existing_directory,
};
use uuid::Uuid;

use crate::focus_area_generation;

/// Explicit inputs for an instruction source snapshot.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "This application-internal operation is constructed directly"
)]
pub struct InstructionSourceOptions<'a> {
    /// Session directory that owns the snapshot and cache-operation lock.
    pub session_state: &'a Path,
    /// Installed skill directory containing `focus-areas.md`.
    pub skill_root: &'a Path,
    /// Whether the snapshot excludes built-in and repository instructions.
    pub user_instructions_only: bool,
    /// Value of `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`, if set.
    pub directory_list: Option<&'a str>,
    /// Absolute working directory used to resolve relative configured roots.
    pub base_directory: &'a Path,
    /// Explicitly selected repository files, if any.
    pub repository_sources: Option<RepositoryInstructionSources<'a>>,
}

/// Caller-selected files to include from one repository.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "This application-internal operation is constructed directly"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The name identifies caller-selected sources at the CLI integration boundary"
)]
pub struct RepositoryInstructionSources<'a> {
    /// Absolute repository directory containing the selected files.
    pub root: &'a Path,
    /// Repository-relative paths of the selected files.
    pub paths: &'a [PathBuf],
}

/// Snapshot provenance in the format consumed by focus-area preparation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "This application-internal record has a fixed schema"
)]
pub struct InstructionSourceSnapshot {
    /// Version of the snapshot result record.
    pub schema_version: u32,
    /// Absolute path of the published source directory.
    pub source_directory: String,
    /// Configured roots in their first-occurrence order.
    pub roots: Vec<InstructionSourceRoot>,
    /// Origin and snapshot namespace for selected repository instructions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_root: Option<InstructionSourceRoot>,
    /// Number of copied files from configured roots.
    pub external_file_count: usize,
    /// Number of copied files from the installed review skill.
    pub skill_file_count: usize,
    /// Number of copied caller-selected repository files.
    pub repository_file_count: usize,
    /// Whether built-in and repository instructions were excluded.
    pub user_instructions_only: bool,
    /// Opaque identity binding this mapping to the published source tree.
    pub snapshot_identity: String,
}

/// Maps one configured root to its namespace in the snapshot.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "This application-internal record has a fixed schema"
)]
pub struct InstructionSourceRoot {
    /// Absolute configured path, retaining its spelling rather than resolving links.
    pub path: String,
    /// Snapshot-relative namespace derived from the configured path.
    pub prefix: String,
    /// Number of copied instruction files in this root.
    pub file_count: usize,
}

/// Name of the durable mapping bound to the active source snapshot.
pub(crate) const PERSISTED_SNAPSHOT: &str = "instruction-source-snapshot.json";

/// Creates and publishes the complete source snapshot under the shared cache lock.
///
/// # Errors
///
/// Returns an error if a path, source, lock, or publication operation fails.
#[expect(
    clippy::module_name_repetitions,
    reason = "The operation name identifies its output at the CLI integration boundary"
)]
pub fn snapshot_instruction_sources(
    options: &InstructionSourceOptions<'_>,
    clock: &dyn Clock,
) -> Result<InstructionSourceSnapshot, AppError> {
    if !options.session_state.is_absolute() {
        return Err(invalid("Session directory must be absolute"));
    }
    let session = normalize(options.session_state);
    let _lock = ResourceLock::open(
        &session.join(focus_area_generation::OPERATION_LOCK),
        LockMode::Exclusive,
        clock,
    )?;
    focus_area_generation::validate_session_records_locked(&session, clock)?;
    // Every refresh attempt retires active preparation before input discovery so
    // callers cannot continue relying on a stale snapshot after an input failure.
    let preparation = focus_area_generation::invalidate_locked(&session, clock);
    let snapshot = focus_area_generation::invalidate_snapshot_locked(&session, clock);
    match (preparation, snapshot) {
        (Ok(()), Ok(())) => {}
        (Err(error), Ok(())) | (Ok(()), Err(error)) => return Err(error),
        (Err(preparation), Err(snapshot)) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Io,
                format!(
                    "Preparation invalidation failed: {preparation}; snapshot invalidation failed: {snapshot}"
                ),
            ));
        }
    }
    if options.user_instructions_only && options.repository_sources.is_some() {
        return Err(invalid(
            "User-instructions-only snapshot cannot include repository instructions",
        ));
    }
    path_text(&session)?;
    let base = absolute_input(options.base_directory, "Base directory")?;
    let skill = absolute_input(options.skill_root, "Skill directory")?;
    require_existing_directory(&skill)?;
    let excluded = fs::canonicalize(&session)
        .map_err(|error| io_error("Cannot resolve session state", error))?;
    let roots = configured_roots(options.directory_list, &base)?;
    let repository_files = repository_files(
        options.repository_sources.as_ref(),
        &session,
        &excluded,
        clock,
    )?;

    // Discovery finishes before staging so a root containing the session cannot ingest it.
    let mut discovered = Vec::new();
    for root in roots {
        let resolved_root = resolve_allow_missing(&root)?;
        let files = discover(&resolved_root, &excluded)?;
        discovered.push(SourceFiles {
            root,
            resolved_root,
            files,
            _source_authority: None,
        });
    }

    let destination = session.join("instruction-set-source");
    let staging = create_staging(&session)?;
    let published = stage_and_publish(
        &discovered,
        repository_files.as_ref(),
        &skill,
        options.user_instructions_only,
        &staging,
        &destination,
        clock,
    )?;
    complete_publication(published, &session, &destination, &staging, clock)
}

/// Builds the complete tree before moving it into the protected publication slot.
fn stage_and_publish(
    discovered: &[SourceFiles],
    repository_files: Option<&SourceFiles>,
    skill: &Path,
    user_instructions_only: bool,
    staging: &Path,
    destination: &Path,
    clock: &dyn Clock,
) -> Result<PublishedSnapshot, AppError> {
    let skill_file_count = if user_instructions_only {
        0
    } else {
        copy(
            &skill.join("focus-areas.md"),
            &staging.join("skill/focus-areas.md"),
            clock,
        )?;
        1
    };
    let repository_root = if let Some(repository) = repository_files {
        let path = path_text(&repository.root)?;
        let prefix = source_prefix("review-repository", repository)?;
        for file in &repository.files {
            copy(
                &file.path,
                &staging.join(&prefix).join(&file.relative),
                clock,
            )?;
        }
        Some(InstructionSourceRoot {
            path: path.to_owned(),
            prefix,
            file_count: repository.files.len(),
        })
    } else {
        None
    };
    let mut roots = Vec::new();
    let mut count = 0_usize;
    for source in discovered {
        let path = path_text(&source.root)?;
        let prefix = source_prefix("external", source)?;
        for file in &source.files {
            copy(
                &file.path,
                &staging.join(&prefix).join(&file.relative),
                clock,
            )?;
        }
        count = count
            .checked_add(source.files.len())
            .ok_or_else(|| invalid("Instruction file count exceeds the supported range"))?;
        roots.push(InstructionSourceRoot {
            path: path.to_owned(),
            prefix,
            file_count: source.files.len(),
        });
    }
    // Validate the record before replacing the previous snapshot.
    let record = InstructionSourceSnapshot {
        schema_version: 1,
        source_directory: path_text(destination)?.to_owned(),
        roots,
        repository_root,
        external_file_count: count,
        skill_file_count,
        repository_file_count: repository_files.map_or(0, |source| source.files.len()),
        user_instructions_only,
        snapshot_identity: String::new(),
    };
    validate_snapshot_record(&record, false)?;
    let backup = staging.with_extension("previous");
    let had_previous = match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => true,
        Ok(_) => {
            return Err(invalid(
                "Instruction snapshot must be an ordinary directory",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(io_error("Cannot inspect instruction snapshot", error)),
    };
    if had_previous {
        fs::rename(destination, &backup)
            .map_err(|error| io_error("Cannot retain previous instruction snapshot", error))?;
    }
    if let Err(error) = fs::rename(staging, destination) {
        if had_previous {
            fs::rename(&backup, destination).map_err(|rollback| {
                fail(
                    ss_ai_runtime::ErrorKind::Io,
                    format!("Snapshot publication failed: {error}; rollback failed: {rollback}"),
                )
            })?;
        }
        return Err(io_error("Cannot publish instruction snapshot", error));
    }
    Ok(PublishedSnapshot {
        record,
        backup: had_previous.then_some(backup),
    })
}

/// Keeps the old tree available until its replacement has a source identity.
struct PublishedSnapshot {
    record: InstructionSourceSnapshot,
    backup: Option<PathBuf>,
}

/// Binds the published tree or restores the previous tree after a binding failure.
fn complete_publication(
    mut published: PublishedSnapshot,
    session: &Path,
    destination: &Path,
    staging: &Path,
    clock: &dyn Clock,
) -> Result<InstructionSourceSnapshot, AppError> {
    match focus_area_generation::bind_snapshot_locked(
        session,
        &published.record.roots,
        published.record.repository_root.as_ref(),
        clock,
    ) {
        Ok(identity) => {
            published.record.snapshot_identity = identity;
            let publication = serde_json::to_vec(&published.record)
                .map_err(AppError::from)
                .and_then(|bytes| {
                    let transaction =
                        FileTransaction::open(&session.join(PERSISTED_SNAPSHOT), clock)?;
                    transaction.write_bytes(&bytes)
                });
            if let Err(error) = publication {
                let invalidation =
                    focus_area_generation::invalidate_snapshot_locked(session, clock);
                let rollback =
                    rollback_publication(destination, staging, published.backup.as_deref());
                return match (invalidation, rollback) {
                    (Ok(()), Ok(())) => Err(error),
                    (invalidation, rollback) => Err(fail(
                        ss_ai_runtime::ErrorKind::Io,
                        format!(
                            "Snapshot mapping publication failed: {error}; invalidation: {invalidation:?}; rollback: {rollback:?}"
                        ),
                    )),
                };
            }
        }
        Err(error) => {
            let invalidation = focus_area_generation::invalidate_snapshot_locked(session, clock);
            let rollback = rollback_publication(destination, staging, published.backup.as_deref());
            return match (invalidation, rollback) {
                (Ok(()), Ok(())) => Err(error),
                (invalidation, rollback) => Err(fail(
                    ss_ai_runtime::ErrorKind::Io,
                    format!(
                        "Snapshot binding failed: {error}; invalidation: {invalidation:?}; rollback: {rollback:?}"
                    ),
                )),
            };
        }
    }
    Ok(published.record)
}

/// Validates an existing durable source mapping without adopting it.
pub(crate) fn validate_persisted_snapshot(
    session: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    _ = read_persisted_snapshot_unlocked(session, clock)?;
    Ok(())
}

/// Reads the source mapping only when it still matches the active source tree.
pub(crate) fn read_persisted_snapshot(
    session: &Path,
    clock: &dyn Clock,
) -> Result<Option<InstructionSourceSnapshot>, AppError> {
    let lock = focus_area_generation::OperationLock::exclusive(session, clock)?;
    let snapshot = read_persisted_snapshot_unlocked(session, clock)?;
    let Some(snapshot) = snapshot else {
        return Ok(None);
    };
    if focus_area_generation::active_snapshot_identity_locked(&lock, clock)?
        != Some(snapshot.snapshot_identity.clone())
    {
        return Ok(None);
    }
    Ok(Some(snapshot))
}

/// Parses the persisted mapping while rejecting incompatible records.
fn read_persisted_snapshot_unlocked(
    session: &Path,
    clock: &dyn Clock,
) -> Result<Option<InstructionSourceSnapshot>, AppError> {
    let transaction = FileTransaction::open(&session.join(PERSISTED_SNAPSHOT), clock)?;
    let Some(bytes) = transaction.read_bytes()? else {
        return Ok(None);
    };
    let snapshot: InstructionSourceSnapshot = serde_json::from_slice(&bytes)?;
    if validate_snapshot_record(&snapshot, true).is_err() {
        return Err(invalid("Invalid instruction source snapshot"));
    }
    Ok(Some(snapshot))
}

/// Rejects malformed source mappings before callers can rely on their provenance.
fn validate_snapshot_record(
    snapshot: &InstructionSourceSnapshot,
    require_identity: bool,
) -> Result<(), AppError> {
    if snapshot.schema_version != 1
        || (require_identity && snapshot.snapshot_identity.is_empty())
        || !Path::new(&snapshot.source_directory).is_absolute()
    {
        return Err(invalid("Invalid instruction source snapshot"));
    }
    for (index, root) in snapshot
        .roots
        .iter()
        .chain(snapshot.repository_root.iter())
        .enumerate()
    {
        let prefix = Path::new(&root.prefix);
        if !Path::new(&root.path).is_absolute()
            || root.path.is_empty()
            || root.prefix.is_empty()
            || prefix.is_absolute()
            || prefix
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
            || (index < snapshot.roots.len() && !root.prefix.starts_with("external/"))
            || (index >= snapshot.roots.len() && !root.prefix.starts_with("review-repository/"))
        {
            return Err(invalid("Invalid instruction source root"));
        }
    }
    Ok(())
}

/// Removes the durable mapping while the session operation lock is held.
pub(crate) fn invalidate_persisted_snapshot_locked(session: &Path) -> Result<(), AppError> {
    match fs::remove_file(session.join(PERSISTED_SNAPSHOT)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Restores the old snapshot without discarding it when a move fails.
fn rollback_publication(
    destination: &Path,
    staging: &Path,
    backup: Option<&Path>,
) -> Result<(), AppError> {
    fs::rename(destination, staging)
        .map_err(|error| io_error("Cannot retain unbound instruction snapshot", error))?;
    if let Some(backup) = backup {
        fs::rename(backup, destination)
            .map_err(|error| io_error("Cannot restore previous instruction snapshot", error))?;
    }
    Ok(())
}

/// Source location and snapshot-relative spelling, including traversed link names.
#[derive(Debug)]
struct SourceFile {
    path: PathBuf,
    relative: PathBuf,
    parent: PathBuf,
}

/// Preserves source spelling and resolved locations for snapshot provenance.
struct SourceFiles {
    root: PathBuf,
    resolved_root: PathBuf,
    files: Vec<SourceFile>,
    /// Shared source authority retained while files are copied into the snapshot.
    _source_authority: Option<crate::source_checkout::VerifiedReviewSource>,
}

/// Resolves only caller-selected repository files and rejects paths outside the root.
fn repository_files(
    selection: Option<&RepositoryInstructionSources<'_>>,
    session_state: &Path,
    excluded: &Path,
    clock: &dyn Clock,
) -> Result<Option<SourceFiles>, AppError> {
    let Some(selection) = selection else {
        return Ok(None);
    };
    if selection.paths.is_empty() {
        return Err(invalid(
            "Repository instruction selection must not be empty",
        ));
    }
    let root = absolute_input(selection.root, "Repository root")?;
    let resolved_root = fs::canonicalize(&root)
        .map_err(|error| io_error("Cannot resolve repository root", error))?;
    if !fs::metadata(&resolved_root)
        .map_err(|error| io_error("Cannot inspect repository root", error))?
        .is_dir()
    {
        return Err(invalid("Repository root must be a directory"));
    }
    let canonical_session = fs::canonicalize(session_state)
        .map_err(|error| io_error("Cannot resolve session state", error))?;
    if canonical_session != excluded {
        return Err(invalid(
            "Session state changed while collecting repository instructions",
        ));
    }
    let source_record = canonical_session.join(crate::source_checkout::SOURCE_RECORD_NAME);
    let source_authority = match fs::symlink_metadata(&source_record) {
        Ok(_) => Some(crate::source_checkout::verify_source_locked(
            &canonical_session,
            None,
            None,
            &NativeProcess::new(&canonical_session),
            clock,
        )?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(io_error("Cannot inspect review source record", error));
        }
    };
    let verified_source_root = source_authority.as_ref().map_or_else(
        || Ok(None),
        |verified| {
            let source_root = fs::canonicalize(Path::new(&verified.record().source_root))
                .map_err(|error| io_error("Cannot resolve verified review source root", error))?;
            // A source record is repository authority for this snapshot. A caller must
            // not pair it with files selected from another checkout or source revision.
            if resolved_root != source_root {
                return Err(invalid(
                    "Selected repository root does not match the verified review source root",
                ));
            }
            Ok(Some(source_root))
        },
    )?;

    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for relative in selection.paths {
        let text = path_text(relative)?;
        if text.is_empty()
            || text
                .split(is_separator)
                .any(|part| part.is_empty() || part == "." || part == "..")
            || relative.components().any(|component| {
                !matches!(component, Component::Normal(_))
                    || component.as_os_str().to_string_lossy().contains('\\')
            })
        {
            return Err(invalid(
                "Repository instruction path must be a relative file path",
            ));
        }
        if !seen.insert(relative.clone()) {
            return Err(invalid("Repository instruction path is duplicated"));
        }
        let source = resolved_root.join(relative);
        let parent = fs::canonicalize(
            source
                .parent()
                .ok_or_else(|| invalid("Repository instruction has no parent"))?,
        )
        .map_err(|error| io_error("Cannot resolve repository instruction parent", error))?;
        let path = fs::canonicalize(source)
            .map_err(|error| io_error("Cannot resolve repository instruction", error))?;
        // Only allow the session-tree exception when the verified source root
        // is a strict descendant of the session directory so a snapshot rooted
        // at or above session_state cannot expose sibling session artifacts.
        let inside_verified_source = verified_source_root.as_ref().is_some_and(|source_root| {
            source_root != &canonical_session
                && source_root.starts_with(&canonical_session)
                && path.starts_with(source_root)
        });
        if path == source_record
            || !path.starts_with(&resolved_root)
            || (path.starts_with(&canonical_session) && !inside_verified_source)
        {
            return Err(invalid(
                "Repository instruction resolves outside its permitted tree",
            ));
        }
        if !fs::metadata(&path)
            .map_err(|error| io_error("Cannot inspect repository instruction", error))?
            .is_file()
        {
            return Err(invalid("Repository instruction must be an ordinary file"));
        }
        files.push(SourceFile {
            path,
            relative: relative.clone(),
            parent,
        });
    }
    Ok(Some(SourceFiles {
        root,
        resolved_root,
        files,
        _source_authority: source_authority,
    }))
}

/// One traversal state; ancestry is local so distinct aliases can both contribute.
struct PendingDirectory {
    path: PathBuf,
    relative: PathBuf,
    ancestors: HashSet<PathBuf>,
}

/// Finds all eligible files and detects directory-link cycles.
fn discover(root: &Path, excluded: &Path) -> Result<Vec<SourceFile>, AppError> {
    let mut pending = vec![PendingDirectory {
        path: root.to_owned(),
        relative: PathBuf::new(),
        ancestors: HashSet::new(),
    }];
    let mut files = Vec::new();
    while let Some(mut current) = pending.pop() {
        let identity = resolve_allow_missing(&current.path)?;
        if identity.starts_with(excluded) {
            continue;
        }
        let metadata = fs::metadata(&identity)
            .map_err(|error| io_error("Cannot inspect instruction directory", error))?;
        if !metadata.is_dir() {
            return Err(invalid(format!(
                "Instruction root is not a directory: {}",
                current.path.display()
            )));
        }
        if !current.ancestors.insert(identity.clone()) {
            return Err(invalid(format!(
                "Instruction directory contains a link cycle: {}",
                current.path.display()
            )));
        }
        let entries = fs::read_dir(&identity)
            .map_err(|error| io_error("Cannot enumerate instruction directory", error))?;
        let mut entries = entries
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| io_error("Cannot enumerate instruction directory", error))?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let relative = current.relative.join(entry.file_name());
            path_text(&relative)?;
            let link = entry
                .file_type()
                .map_err(|error| io_error("Cannot inspect instruction entry", error))?;
            if link.is_symlink() {
                let target = resolve_allow_missing(&path)?;
                if target.starts_with(excluded) {
                    continue;
                }
            }
            let metadata = fs::metadata(&path).map_err(|error| {
                io_error("Cannot inspect instruction entry or link target", error)
            })?;
            if metadata.is_dir() {
                pending.push(PendingDirectory {
                    path,
                    relative,
                    ancestors: current.ancestors.clone(),
                });
            } else if instruction_name(&entry.file_name()) {
                if !metadata.is_file() {
                    return Err(invalid(format!(
                        "Instruction source is not an ordinary file: {}",
                        path.display()
                    )));
                }
                let path = fs::canonicalize(path)
                    .map_err(|error| io_error("Cannot resolve instruction source", error))?;
                files.push(SourceFile {
                    path,
                    relative,
                    parent: identity.clone(),
                });
            }
        }
    }
    Ok(files)
}

/// Binds source origins without changing their relative snapshot paths.
fn source_prefix(namespace: &str, source: &SourceFiles) -> Result<String, AppError> {
    // Both the original spelling and resolved locations affect local references.
    // Sort by relative path so caller selection order does not affect cache reuse.
    let mut files = source
        .files
        .iter()
        .map(|file| {
            Ok((
                path_text(&file.relative)?,
                file.parent.as_os_str().as_encoded_bytes(),
                file.path.as_os_str().as_encoded_bytes(),
            ))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    files.sort_unstable();
    let origin = serde_json::to_vec(&(
        path_text(&source.root)?,
        source.resolved_root.as_os_str().as_encoded_bytes(),
        files,
    ))?;
    Ok(format!(
        "{namespace}/{}",
        bytes_hash(&origin).to_ascii_lowercase()
    ))
}

/// Selects only the instruction names used by the existing snapshot producer.
fn instruction_name(name: &OsString) -> bool {
    name.to_str()
        .is_some_and(|name| name == "AGENTS.md" || name.ends_with(".instructions.md"))
}

/// Splits configured roots without normalizing away their path identity.
fn configured_roots(list: Option<&str>, base: &Path) -> Result<Vec<PathBuf>, AppError> {
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    for entry in list
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        let path = Path::new(entry);
        let root = if path.is_absolute() {
            path.to_owned()
        } else {
            base.join(path)
        };
        let root = normalize(&root);
        path_text(&root)?;
        if seen.insert(root.clone()) {
            let metadata = fs::metadata(&root)
                .map_err(|error| io_error("Cannot inspect configured instruction root", error))?;
            if !metadata.is_dir() {
                return Err(invalid(format!(
                    "Configured instruction root is not a directory: {}",
                    root.display()
                )));
            }
            roots.push(root);
        }
    }
    Ok(roots)
}

/// Resolves links in every component, retaining missing suffixes for session exclusion.
fn resolve_allow_missing(path: &Path) -> Result<PathBuf, AppError> {
    resolve_components(path, &mut HashSet::new())
}

/// Resolves each link target before continuing through its remaining components.
fn resolve_components(path: &Path, links: &mut HashSet<PathBuf>) -> Result<PathBuf, AppError> {
    let mut remaining = path.components();
    let mut resolved = PathBuf::new();
    while let Some(part) = remaining.next() {
        if part == Component::ParentDir {
            resolved.pop();
            continue;
        }
        resolved.push(part.as_os_str());
        // Prefixes and roots anchor traversal; neither is a directory entry to
        // inspect. In particular, a verbatim Windows drive prefix can appear
        // absolute before its root separator has been appended.
        if matches!(part, Component::Prefix(_) | Component::RootDir) || !resolved.is_absolute() {
            continue;
        }
        match fs::symlink_metadata(&resolved) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                if !links.insert(resolved.clone()) {
                    return Err(invalid(format!(
                        "Instruction link cycle: {}",
                        resolved.display()
                    )));
                }
                // Bound stack use for exceptionally deep but otherwise acyclic link chains.
                if links.len() > 256 {
                    return Err(invalid(
                        "Instruction link cycle or excessive link expansions",
                    ));
                }
                let target = fs::read_link(&resolved)
                    .map_err(|error| io_error("Cannot read instruction link", error))?;
                let target = if target.is_absolute() {
                    target
                } else {
                    resolved
                        .parent()
                        .ok_or_else(|| invalid("Link has no parent"))?
                        .join(target)
                };
                let target = resolve_components(&target, links);
                links.remove(&resolved);
                resolved = target?;
                // Root-only targets were already checked by canonicalize. Asking
                // for link metadata on a volume root is not supported everywhere.
                if resolved
                    .components()
                    .all(|part| matches!(part, Component::Prefix(_) | Component::RootDir))
                {
                    continue;
                }
                match fs::symlink_metadata(&resolved) {
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        for part in remaining {
                            resolved.push(part.as_os_str());
                        }
                        return Ok(resolved);
                    }
                    Err(error) => {
                        return Err(io_error("Cannot inspect instruction link target", error));
                    }
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let missing = resolved
                    .file_name()
                    .ok_or_else(|| invalid("Missing path has no name"))?
                    .to_owned();
                let parent = resolved
                    .parent()
                    .ok_or_else(|| invalid("Missing path has no parent"))?;
                resolved = fs::canonicalize(parent)
                    .map_err(|error| io_error("Cannot resolve instruction path parent", error))?
                    .join(missing);
                for part in remaining {
                    resolved.push(part.as_os_str());
                }
                return Ok(resolved);
            }
            Err(error) => return Err(io_error("Cannot resolve instruction path", error)),
        }
    }
    fs::canonicalize(resolved).map_err(|error| io_error("Cannot resolve instruction path", error))
}

/// Lexically removes dot components without resolving links or changing case.
fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// Rejects paths whose interpretation would depend on process working directory.
fn absolute_input(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(invalid(format!("{label} must be absolute")));
    }
    let path = normalize(path);
    path_text(&path)?;
    Ok(path)
}

/// Requires lossless UTF-8 for paths serialized in the snapshot record.
fn path_text(path: &Path) -> Result<&str, AppError> {
    path.to_str()
        .ok_or_else(|| invalid("Instruction path is not valid UTF-8"))
}

/// Creates a unique sibling directory without replacing another operation's staging.
fn create_staging(session: &Path) -> Result<PathBuf, AppError> {
    loop {
        let path = session.join(format!("instruction-set-source.{}.tmp", Uuid::new_v4()));
        if path
            .with_extension("previous")
            .try_exists()
            .map_err(|error| io_error("Cannot inspect instruction staging backup", error))?
        {
            continue;
        }
        #[expect(
            clippy::create_dir,
            reason = "Staging must be created exclusively rather than reused"
        )]
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(io_error(
                    "Cannot create instruction staging directory",
                    error,
                ));
            }
        }
    }
}

/// Copies exact source bytes using the runtime's shared-reader policy.
fn copy(source: &Path, destination: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let bytes = read_bytes(source, clock)?.ok_or_else(|| {
        invalid(format!(
            "Instruction source is missing: {}",
            source.display()
        ))
    })?;
    let parent = destination
        .parent()
        .ok_or_else(|| invalid("Snapshot path has no parent"))?;
    fs::create_dir_all(parent)
        .map_err(|error| io_error("Cannot create snapshot directory", error))?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options
        .open(destination)
        .map_err(|error| io_error("Cannot create snapshot file", error))?;
    file.write_all(&bytes)
        .map_err(|error| io_error("Cannot write snapshot file", error))
}

/// Reports an input or snapshot contract violation.
fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}

/// Preserves the underlying filesystem failure for callers.
fn io_error(message: &str, error: io::Error) -> AppError {
    caused_by(ss_ai_runtime::ErrorKind::Io, message.to_owned(), error).into()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::{create_staging, instruction_name, normalize};

    #[test]
    fn selects_only_exact_instruction_names() {
        for name in ["AGENTS.md", "nested.instructions.md", ".instructions.md"] {
            assert!(instruction_name(&OsString::from(name)));
        }
        for name in [
            "agents.md",
            "AGENTS.MD",
            "x.instructions.MD",
            "instructions.md",
        ] {
            assert!(!instruction_name(&OsString::from(name)));
        }
    }

    #[test]
    fn normalization_keeps_spelling_and_eliminates_dot_components() {
        let path = Path::new("/base/One/../é/./source");
        assert_eq!(normalize(path), PathBuf::from("/base/é/source"));
    }

    #[test]
    fn staging_allocation_ignores_legacy_pid_slots() {
        let session = tempfile::tempdir().unwrap();
        let legacy = session.path().join(format!(
            "instruction-set-source.{}.0.tmp",
            std::process::id()
        ));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::create_dir_all(legacy.with_extension("previous")).unwrap();

        let staging = create_staging(session.path()).unwrap();

        assert_ne!(staging, legacy);
        assert!(staging.is_dir());
    }
}
