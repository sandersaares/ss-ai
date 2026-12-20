//! Deterministic inventory construction and review-context grouping.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_git::{GitFileChangeStatus, diff_name_status_with_sizes};
use ss_ai_runtime::{Clock, FileTransaction, Process, fail, read_bytes};

use crate::source_checkout::{SourceCheckoutKind, verify_source};

/// Review-context ceiling selected to preserve space for worker instructions.
pub const MAX_GROUP_FILES: usize = 20;
/// Review-context byte ceiling selected to preserve room for assistant guidance.
pub const MAX_GROUP_BYTES: u64 = 100_000;

/// Identifies how one inventory entry changed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum FileChangeKind {
    /// The path exists only at the new endpoint.
    New,
    /// The path exists at the new endpoint with changed content.
    Modified,
    /// The path exists only at the old endpoint.
    Deleted,
}

/// Describes one exact path and its size at the review endpoint.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct InventoryEntry {
    /// Canonical absolute path or deleted path beneath the source root.
    pub path: String,
    /// Exact endpoint blob or file size.
    pub size_bytes: u64,
    /// Endpoint change represented by this inventory item.
    pub change: FileChangeKind,
}

/// Assigns one deterministic review work group.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct FileGroup {
    /// Stable sequential identifier.
    pub group_id: String,
    /// Exact one-to-one inventory members.
    pub files: Vec<InventoryEntry>,
}

/// Selects committed-change or existing-state inventory construction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InventoryBuildMode {
    /// Compare immutable old and new commits.
    Change,
    /// Walk one materialized source directory.
    ExistingState,
}

/// Supplies complete source and publication authority for an inventory.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "All inventory authority and output selectors are independent CLI inputs"
)]
pub struct BuildFileInventoryOptions<'a> {
    /// Session that owns the verified source record.
    pub session_state: &'a Path,
    /// Inventory construction mode.
    pub mode: InventoryBuildMode,
    /// Old committed endpoint, required for change inventories.
    pub base_commit: Option<&'a str>,
    /// New committed endpoint, defaulting to the pinned source commit.
    pub head_commit: Option<&'a str>,
    /// Relative files or directories that bound inventory construction.
    pub include_paths: &'a [PathBuf],
    /// Destination JSON file.
    pub output_path: &'a Path,
    /// Optional exact source commit expected by the caller.
    pub expected_commit: Option<&'a str>,
    /// Optional exact source generation expected by the caller.
    pub expected_generation: Option<u64>,
    /// Whether an existing destination may be replaced.
    pub replace: bool,
}

/// Supplies grouping bounds and atomic publication paths.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "Grouping selectors are all independently required by the native command"
)]
pub struct GroupFileInventoryOptions<'a> {
    /// Typed inventory consumed by grouping.
    pub inventory_path: &'a Path,
    /// Group destination JSON file.
    pub output_path: &'a Path,
    /// Maximum files allowed in a multi-file group.
    pub max_files: usize,
    /// Maximum bytes allowed in a multi-file group.
    pub max_bytes: u64,
    /// Whether an existing destination may be replaced.
    pub replace: bool,
}

/// Builds and atomically publishes a source-bound inventory.
///
/// # Errors
///
/// Returns an error for source drift, invalid path scope, empty inventory,
/// conflicting output, or Git and filesystem failures.
#[expect(
    clippy::module_name_repetitions,
    reason = "The public command name is part of the requested workflow contract"
)]
pub fn build_file_inventory(
    options: &BuildFileInventoryOptions<'_>,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let source = verify_source(
        options.session_state,
        options.expected_commit,
        options.expected_generation,
        process,
        clock,
    )?;
    let root = fs::canonicalize(Path::new(&source.record().source_root))?;
    let include_paths = validate_include_paths(options.include_paths)?;
    let entries = match options.mode {
        InventoryBuildMode::Change => build_change_inventory(
            options,
            source.record().kind,
            &root,
            &include_paths,
            source.record().pinned_commit.as_deref(),
            process,
        )?,
        InventoryBuildMode::ExistingState => build_existing_inventory(&root, &include_paths)?,
    };
    let mut entries = validate_inventory_entries(entries)?;
    entries.sort_by(compare_entries);
    publish_records(options.output_path, &entries, options.replace, clock)?;
    Ok(json!({
        "status": "Recorded",
        "path": path_text(options.output_path)?,
        "count": entries.len(),
        "totalBytes": entries.iter().try_fold(0_u64, |total, entry| {
            total.checked_add(entry.size_bytes).ok_or_else(|| invalid("Inventory size overflow"))
        })?,
        "sourceRoot": path_text(&root)?,
        "generation": source.record().generation
    }))
}

/// Groups and atomically publishes one validated inventory.
///
/// # Errors
///
/// Returns an error for invalid bounds or inventory, empty input, conflicting
/// output, or atomic publication failure.
#[expect(
    clippy::module_name_repetitions,
    reason = "The public command name is part of the requested workflow contract"
)]
#[expect(
    clippy::indexing_slicing,
    reason = "Validated nonempty input and computed directory boundaries keep every indexed range in bounds"
)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "Directory offsets are derived only by bounded positions within the inventory"
)]
pub fn group_file_inventory(
    options: &GroupFileInventoryOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if options.max_files == 0
        || options.max_files > MAX_GROUP_FILES
        || options.max_bytes == 0
        || options.max_bytes > MAX_GROUP_BYTES
    {
        return Err(invalid("Group limits exceed the review-context bounds"));
    }
    let mut entries = read_inventory(options.inventory_path, clock)?;
    entries.sort_by(compare_entries);
    let mut chunks = Vec::<Vec<InventoryEntry>>::new();
    let mut index = 0;
    while index < entries.len() {
        let parent = parent_key(Path::new(&entries[index].path));
        let end = entries[index..]
            .iter()
            .position(|entry| parent_key(Path::new(&entry.path)) != parent)
            .map_or(entries.len(), |offset| index + offset);
        let mut chunk = Vec::new();
        let mut bytes = 0_u64;
        for entry in &entries[index..end] {
            if chunk.is_empty() && entry.size_bytes > options.max_bytes {
                chunks.push(vec![entry.clone()]);
                continue;
            }
            if !chunk.is_empty()
                && (chunk.len() == options.max_files
                    || bytes.saturating_add(entry.size_bytes) > options.max_bytes)
            {
                chunks.push(std::mem::take(&mut chunk));
                bytes = 0;
            }
            bytes = bytes.saturating_add(entry.size_bytes);
            chunk.push(entry.clone());
        }
        if !chunk.is_empty() {
            chunks.push(chunk);
        }
        index = end;
    }
    let chunks = merge_chunks(chunks, options.max_files, options.max_bytes);
    let groups = chunks
        .into_iter()
        .enumerate()
        .map(|(index, files)| FileGroup {
            group_id: format!("group-{:03}", index.saturating_add(1)),
            files,
        })
        .collect::<Vec<_>>();
    publish_records(options.output_path, &groups, options.replace, clock)?;
    Ok(json!({
        "status": "Recorded",
        "path": path_text(options.output_path)?,
        "groupCount": groups.len(),
        "fileCount": entries.len(),
        "totalBytes": entries.iter().map(|entry| entry.size_bytes).sum::<u64>()
    }))
}

/// Reads a deterministic inventory as its typed persisted contract.
pub(crate) fn read_inventory(
    path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<InventoryEntry>, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("File inventory is missing"))?;
    Ok(serde_json::from_slice(&bytes).map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid file inventory",
            error,
        )
    })?)
}

/// Reads deterministic file groups as their typed persisted contract.
pub(crate) fn read_groups(path: &Path, clock: &dyn Clock) -> Result<Vec<FileGroup>, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("File groups are missing"))?;
    Ok(serde_json::from_slice(&bytes).map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid file groups",
            error,
        )
    })?)
}

/// Checks exact group coverage and metadata against one typed inventory.
pub(crate) fn validate_group_coverage(
    inventory: &[InventoryEntry],
    groups: &[FileGroup],
) -> Result<(), AppError> {
    let inventory = inventory
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect::<HashMap<&str, &InventoryEntry>>();
    let mut covered = HashSet::new();
    for group in groups {
        for entry in &group.files {
            if !covered.insert(entry.path.as_str())
                || inventory.get(entry.path.as_str()).copied() != Some(entry)
            {
                return Err(invalid(
                    "File groups do not exactly partition the inventory",
                ));
            }
        }
    }
    if covered.len() != inventory.len() {
        return Err(invalid("File groups omit inventory entries"));
    }
    Ok(())
}

/// Validates one externally supplied inventory and its grouping.
pub(crate) fn validate_external_inventory(
    inventory: Vec<InventoryEntry>,
    groups: &[FileGroup],
) -> Result<Vec<InventoryEntry>, AppError> {
    let inventory = validate_inventory_entries(inventory)?;
    validate_groups(groups)?;
    validate_group_coverage(&inventory, groups)?;
    Ok(inventory)
}

fn validate_groups(groups: &[FileGroup]) -> Result<(), AppError> {
    if groups.is_empty() {
        return Err(invalid("File groups must not be empty"));
    }
    let mut ids = HashSet::new();
    for group in groups {
        if !ids.insert(group.group_id.as_str()) || group.group_id.trim().is_empty() {
            return Err(invalid("File group IDs must be nonempty and unique"));
        }
        if group.files.is_empty() || group.files.len() > MAX_GROUP_FILES {
            return Err(invalid("Invalid file-group file count"));
        }
        let bytes = group
            .files
            .iter()
            .try_fold(0_u64, |total, file| total.checked_add(file.size_bytes))
            .ok_or_else(|| invalid("File-group size overflow"))?;
        if group.files.len() > 1 && bytes > MAX_GROUP_BYTES {
            return Err(invalid("File group exceeds the byte limit"));
        }
    }
    Ok(())
}

fn build_change_inventory(
    options: &BuildFileInventoryOptions<'_>,
    kind: SourceCheckoutKind,
    root: &Path,
    includes: &[PathBuf],
    pinned_commit: Option<&str>,
    process: &dyn Process,
) -> Result<Vec<InventoryEntry>, AppError> {
    if matches!(
        kind,
        SourceCheckoutKind::WorkingTreeSnapshot | SourceCheckoutKind::DirectorySnapshot
    ) {
        return Err(invalid(
            "Snapshot sources cannot build a Git change inventory; use set-review-input --kind inventory to supply the captured working-tree diff",
        ));
    }
    let head = options
        .head_commit
        .map(str::to_owned)
        .or_else(|| pinned_commit.map(str::to_owned))
        .ok_or_else(|| invalid("Change inventory requires --head-commit for this source"))?;
    if pinned_commit.is_some_and(|pinned| !pinned.eq_ignore_ascii_case(&head)) {
        return Err(invalid(
            "Inventory head commit does not match the pinned source",
        ));
    }
    let base = options.base_commit.ok_or_else(|| {
        invalid("Change inventory requires --base-commit; use --kind inventory only for a pre-captured non-Git diff")
    })?;
    diff_name_status_with_sizes(process, root, base, &head, includes)?
        .into_iter()
        .flat_map(|entry| {
            let mut expanded = Vec::new();
            let pre = entry.old_path.as_deref().unwrap_or(entry.path.as_str());
            if matches!(
                entry.status,
                GitFileChangeStatus::Deleted | GitFileChangeStatus::Renamed
            ) && let Some(size) = entry.pre_size_bytes
            {
                expanded.push(InventoryEntry {
                    path: path_text(&root.join(pre)).unwrap_or_default().to_owned(),
                    size_bytes: size,
                    change: FileChangeKind::Deleted,
                });
            }
            if entry.status != GitFileChangeStatus::Deleted {
                let change = if matches!(
                    entry.status,
                    GitFileChangeStatus::Added
                        | GitFileChangeStatus::Renamed
                        | GitFileChangeStatus::Copied
                ) {
                    FileChangeKind::New
                } else {
                    FileChangeKind::Modified
                };
                if let Some(size) = entry.post_size_bytes {
                    expanded.push(InventoryEntry {
                        path: path_text(&root.join(&entry.path))
                            .unwrap_or_default()
                            .to_owned(),
                        size_bytes: size,
                        change,
                    });
                }
            }
            expanded
        })
        .try_fold(Vec::new(), |mut entries, entry| {
            if entry.path.is_empty() {
                Err(invalid("Git returned a non-Unicode inventory path"))
            } else {
                entries.push(entry);
                Ok(entries)
            }
        })
}

fn build_existing_inventory(
    root: &Path,
    includes: &[PathBuf],
) -> Result<Vec<InventoryEntry>, AppError> {
    let targets = if includes.is_empty() {
        vec![root.to_path_buf()]
    } else {
        includes.iter().map(|path| root.join(path)).collect()
    };
    let mut entries = Vec::new();
    for target in targets {
        walk_files(&target, root, &mut entries)?;
    }
    Ok(entries)
}

fn walk_files(path: &Path, root: &Path, entries: &mut Vec<InventoryEntry>) -> Result<(), AppError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    if metadata.is_file() {
        let canonical = fs::canonicalize(path)?;
        if !canonical.starts_with(root) {
            return Err(invalid("Inventory path escapes the source root"));
        }
        entries.push(InventoryEntry {
            path: path_text(&canonical)?.to_owned(),
            size_bytes: metadata.len(),
            change: FileChangeKind::Modified,
        });
        return Ok(());
    }
    if metadata.is_dir() {
        for child in fs::read_dir(path)? {
            let child = child?;
            if child.file_name() == ".git" {
                continue;
            }
            walk_files(&child.path(), root, entries)?;
        }
    }
    Ok(())
}

fn validate_include_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>, AppError> {
    for path in paths {
        if path.is_absolute()
            || path.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(invalid(
                "Inventory include paths must stay beneath source root",
            ));
        }
    }
    Ok(paths.to_vec())
}

pub(crate) fn validate_inventory_entries(
    entries: Vec<InventoryEntry>,
) -> Result<Vec<InventoryEntry>, AppError> {
    if entries.is_empty() {
        return Err(invalid("Inventory must not be empty"));
    }
    let mut paths = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let path = Path::new(&entry.path);
        if !path.is_absolute() {
            return Err(invalid(format!(
                "Inventory entry [{index}] field 'path' must be an absolute path, got '{}'",
                entry.path
            )));
        }
        let normalized = normalize_path(path);
        if !paths.insert(normalized) {
            return Err(invalid(format!(
                "Inventory entry [{index}] repeats path '{}'",
                entry.path
            )));
        }
    }
    Ok(entries)
}

fn compare_entries(left: &InventoryEntry, right: &InventoryEntry) -> std::cmp::Ordering {
    normalize_path(Path::new(&left.path)).cmp(&normalize_path(Path::new(&right.path)))
}

fn normalize_path(path: &Path) -> PathBuf {
    path.components().collect::<PathBuf>()
}

fn parent_key(path: &Path) -> String {
    path.parent()
        .unwrap_or_else(|| Path::new(""))
        .to_string_lossy()
        .to_lowercase()
}

#[expect(
    clippy::indexing_slicing,
    reason = "The adjacent-pair loop bounds every retained chunk access"
)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "Adjacent indices and lengths come from the same bounded chunk vector"
)]
fn merge_chunks(
    chunks: Vec<Vec<InventoryEntry>>,
    max_files: usize,
    max_bytes: u64,
) -> Vec<Vec<InventoryEntry>> {
    let mut chunks = chunks;
    let mut merged = true;
    while merged {
        merged = false;
        for index in 0..chunks.len().saturating_sub(1) {
            let left_bytes = chunks[index]
                .iter()
                .map(|entry| entry.size_bytes)
                .sum::<u64>();
            let right_bytes = chunks[index + 1]
                .iter()
                .map(|entry| entry.size_bytes)
                .sum::<u64>();
            let oversized = (chunks[index].len() == 1 && left_bytes > max_bytes)
                || (chunks[index + 1].len() == 1 && right_bytes > max_bytes);
            if !oversized
                && chunks[index].len() + chunks[index + 1].len() <= max_files
                && left_bytes.saturating_add(right_bytes) <= max_bytes
            {
                let right = chunks.remove(index + 1);
                chunks[index].extend(right);
                merged = true;
                break;
            }
        }
    }
    chunks
}

fn publish_records<T: Serialize>(
    path: &Path,
    records: &T,
    replace: bool,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let transaction = FileTransaction::open_existing_parent(path, clock)?;
    if transaction.read_bytes()?.is_some() && !replace {
        return Err(invalid(
            "Destination already exists; pass --replace to overwrite",
        ));
    }
    transaction.write_bytes(&serde_json::to_vec(records)?)
}

fn path_text(path: &Path) -> Result<&str, AppError> {
    path.to_str().ok_or_else(|| invalid("Path must be UTF-8"))
}

fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message)
}
