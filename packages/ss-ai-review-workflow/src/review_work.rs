//! Immutable review-work preparation and durable coverage journals.
#![allow(
    clippy::indexing_slicing,
    reason = "JSON mutations follow schema validation; dynamic-programming indexes stay within their allocated tables"
)]
#![allow(
    clippy::arithmetic_side_effects,
    reason = "Counters are bounded by allocated collection lengths and group sizes by validated integer inputs"
)]

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::mem;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use serde_json::{Map, Value, json};
use ss_ai_review_context::{bytes_hash, powershell_json};
use ss_ai_runtime::{
    Clock, DEFAULT_OUTPUT_BUDGET_BYTES, FileTransaction, LockMode, ResourceLock, caused_by, fail,
    read_bytes,
};
#[cfg(windows)]
use std::{fs::File, mem::MaybeUninit, os::windows::io::AsRawHandle};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};

use crate::findings::{self, same_lock};
use crate::focus_area_generation;
use crate::workflow_plan::parse_json;

/// Gives every reviewer focused ownership of at most one group before continuation.
pub const DEFAULT_MAX_GROUPS_PER_REVIEWER: NonZeroUsize =
    NonZeroUsize::new(1).expect("The reviewer group cap is nonzero");

/// Keeps manifest validation attached to data crossing workflow module boundaries.
pub(crate) struct ValidatedManifest(Value);

impl ValidatedManifest {
    /// Exposes the immutable record after its schema and assignments are checked.
    pub(crate) fn as_value(&self) -> &Value {
        &self.0
    }
}

/// Captures one manifest shard while cross-shard partition checks run.
struct ManifestShard<'a> {
    /// Exact source path shared by every shard of a focus area.
    focus_area: &'a str,
    /// One-based position of this shard in its focus area.
    index: usize,
    /// Number of shards expected for the focus area.
    count: usize,
    /// Inventory group identifiers owned by this shard.
    assigned_group_ids: Vec<&'a str>,
    /// Integrity digest of the shared focus-area source.
    focus_area_hash: &'a str,
}

/// Identifies an assigned path without retaining an open filesystem handle.
#[derive(Debug, Eq, Hash, PartialEq)]
enum ManifestPathIdentity {
    /// Uses a portable file identity captured while inspecting an existing target.
    Existing(ExistingManifestPathIdentity),
    /// Resolves every existing directory for a path not published yet.
    Missing(PathBuf),
}

/// Captures a comparable identity for an existing publication target.
#[cfg(unix)]
type ExistingManifestPathIdentity = (u64, u64);

/// Captures Windows file identity without retaining the opened handle.
#[cfg(windows)]
type ExistingManifestPathIdentity = (u32, u32, u32);

/// Captures the canonical path for an existing publication target.
#[cfg(not(any(unix, windows)))]
type ExistingManifestPathIdentity = PathBuf;

/// Resolves directory aliases without requiring the publication target to exist.
fn focus_path_for_lock(path: &Path) -> Result<PathBuf, AppError> {
    let mut path = path.to_path_buf();
    let mut links = HashSet::new();
    // Match the instruction-source resolver's bound on link expansion.
    for _ in 0..256 {
        let Some(name) = path.file_name() else {
            return fs::canonicalize(&path).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot resolve focus areas",
                    error,
                )
                .into()
            });
        };
        let parent = path
            .parent()
            .ok_or_else(|| invalid("Focus areas require a parent directory"))?;
        let parent = fs::canonicalize(parent).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot resolve focus-area parent",
                error,
            )
        })?;
        let resolved = parent.join(name);
        match fs::symlink_metadata(&resolved) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                if !links.insert(resolved.clone()) {
                    return Err(invalid("Focus-area directory link cycle"));
                }
                let target = fs::read_link(&resolved).map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::Io,
                        "Cannot read focus-area link",
                        error,
                    )
                })?;
                path = if target.is_absolute() {
                    target
                } else {
                    parent.join(target)
                };
            }
            Ok(_) => return Ok(resolved),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(resolved),
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot inspect focus areas",
                    error,
                )
                .into());
            }
        }
    }
    Err(invalid("Excessive focus-area directory links"))
}

/// Publishes a validated inventory without replacing existing input by default.
///
/// # Errors
///
/// Returns an error when input is invalid, publication conflicts, or I/O fails.
pub fn set_input_inventory(
    inventory: &Path,
    output: &Path,
    replace: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let output = full_path(output)?;
    let transaction = FileTransaction::open(&output, clock)?;
    let records = read_inventory(inventory, clock)?;
    publish_input(&transaction, &output, &records, replace)
}

/// Publishes groups only after checking their complete inventory coverage.
///
/// # Errors
///
/// Returns an error when input is invalid, publication conflicts, or I/O fails.
pub fn set_input_groups(
    inventory: &Path,
    groups: &Path,
    output: &Path,
    replace: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let output = full_path(output)?;
    let transaction = FileTransaction::open(&output, clock)?;
    let files = read_inventory(inventory, clock)?;
    let groups = read_groups(groups, &files, clock)?;
    publish_input(&transaction, &output, &groups, replace)
}

/// Creates the immutable authority and its private reviewer journals.
///
/// # Errors
///
/// Returns an error when preparation is invalid or any destination already exists.
pub fn create(
    inventory: &Path,
    groups: &Path,
    focus_areas: &Path,
    output: &Path,
    repository_root: Option<&Path>,
    artifact_directory: Option<&Path>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    create_with_max_groups_per_reviewer(
        inventory,
        groups,
        focus_areas,
        output,
        repository_root,
        artifact_directory,
        DEFAULT_MAX_GROUPS_PER_REVIEWER,
        clock,
    )
}

/// Creates review work with an explicit cap on pending groups per reviewer.
///
/// # Errors
///
/// Returns an error when preparation is invalid or any destination already exists.
#[expect(
    clippy::too_many_arguments,
    reason = "The explicit cap extends the complete review preparation operation"
)]
pub fn create_with_max_groups_per_reviewer(
    inventory: &Path,
    groups: &Path,
    focus_areas: &Path,
    output: &Path,
    repository_root: Option<&Path>,
    artifact_directory: Option<&Path>,
    max_groups_per_reviewer: NonZeroUsize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    create_internal(
        inventory,
        groups,
        focus_areas,
        output,
        repository_root,
        artifact_directory,
        max_groups_per_reviewer,
        None,
        clock,
    )
}

/// Binds review preparation to the validated source and artifact generation.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI supplies both required binding fields"
)]
pub struct PreparationBinding<'a> {
    /// Real review session that owns the preparation transaction.
    pub session: &'a Path,
    /// Identity returned by the caller's cache restore.
    pub identity: &'a str,
}

/// Creates review work from the caller's validated focus-area generation.
///
/// # Errors
///
/// Returns an error when the identity is stale, the artifacts changed, or
/// review-work preparation fails.
#[expect(
    clippy::too_many_arguments,
    reason = "The binding extends the existing complete review preparation operation"
)]
pub fn create_with_preparation(
    inventory: &Path,
    groups: &Path,
    focus_areas: &Path,
    output: &Path,
    repository_root: Option<&Path>,
    artifact_directory: Option<&Path>,
    preparation: &PreparationBinding<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    create_with_preparation_and_max_groups(
        inventory,
        groups,
        focus_areas,
        output,
        repository_root,
        artifact_directory,
        preparation,
        DEFAULT_MAX_GROUPS_PER_REVIEWER,
        clock,
    )
}

/// Creates preparation-bound review work with an explicit group cap.
///
/// # Errors
///
/// Returns an error when the identity is stale, the artifacts changed, or
/// review-work preparation fails.
#[expect(
    clippy::too_many_arguments,
    reason = "The binding and group cap extend the complete review preparation operation"
)]
pub fn create_with_preparation_and_max_groups(
    inventory: &Path,
    groups: &Path,
    focus_areas: &Path,
    output: &Path,
    repository_root: Option<&Path>,
    artifact_directory: Option<&Path>,
    preparation: &PreparationBinding<'_>,
    max_groups_per_reviewer: NonZeroUsize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    create_internal(
        inventory,
        groups,
        focus_areas,
        output,
        repository_root,
        artifact_directory,
        max_groups_per_reviewer,
        Some(preparation),
        clock,
    )
}

/// Keeps identity verification, artifact reads, and work publication in one transaction.
#[expect(
    clippy::too_many_arguments,
    reason = "Both entry points retain the same explicit preparation inputs"
)]
fn create_internal(
    inventory: &Path,
    groups: &Path,
    focus_areas: &Path,
    output: &Path,
    repository_root: Option<&Path>,
    artifact_directory: Option<&Path>,
    max_groups_per_reviewer: NonZeroUsize,
    preparation: Option<&PreparationBinding<'_>>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if repository_root.is_some() != artifact_directory.is_some() {
        return Err(invalid(
            "Applicability preparation requires repository and artifact directories",
        ));
    }
    let focus_path = full_path(focus_areas)?;
    let focus_lock_path = focus_path_for_lock(&focus_path)?;
    let session = if let Some(preparation) = preparation {
        fs::canonicalize(preparation.session).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot resolve review session",
                error,
            )
        })?
    } else {
        focus_lock_path
            .parent()
            .ok_or_else(|| invalid("Focus areas require a parent directory"))?
            .to_path_buf()
    };
    let _operation_lock = ResourceLock::open(
        &session.join("focus-area-cache-operation"),
        LockMode::Shared,
        clock,
    )?;
    if preparation.is_some() && focus_lock_path.parent() != Some(session.as_path()) {
        return Err(invalid("Focus areas do not belong to the review session"));
    }
    let _focus_lock = FileTransaction::open(&focus_lock_path, clock)?;
    let canonical_focus = fs::canonicalize(&focus_path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve focus areas",
            error,
        )
    })?;
    let locked_focus = fs::canonicalize(&focus_lock_path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve locked focus areas",
            error,
        )
    })?;
    if locked_focus != canonical_focus || fs::symlink_metadata(&focus_lock_path)?.is_symlink() {
        return Err(invalid("Focus-area directory changed"));
    }
    let is_session_focus = if preparation.is_some() {
        if canonical_focus.parent() != Some(session.as_path())
            || fs::canonicalize(session.join("focus-areas"))? != canonical_focus
        {
            return Err(invalid("Focus areas do not belong to the review session"));
        }
        true
    } else {
        match fs::canonicalize(session.join("focus-areas")) {
            Ok(path) => path == canonical_focus,
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot resolve session focus areas",
                    error,
                )
                .into());
            }
        }
    };
    if preparation.is_none()
        && is_session_focus
        && focus_area_generation::is_managed_locked(&session, clock)?
    {
        return Err(invalid(
            "Focus-area generation requires --session-state so the active preparation can be inferred",
        ));
    }
    if let Some(preparation) = preparation
        && !focus_area_generation::verify_ready_locked(&session, preparation.identity, clock)?
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Focus-area preparation is not ready",
        ));
    }
    let files = read_inventory(inventory, clock)?;
    let groups = read_groups(groups, &files, clock)?;
    let mut areas = Vec::new();
    for entry in fs::read_dir(&canonical_focus).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot read focus areas",
            error,
        )
    })? {
        let entry = entry.map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot read focus area entry",
                error,
            )
        })?;
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("md"))
        {
            let text = read_text(&path, clock)?;
            if text.trim().is_empty() {
                return Err(invalid("Focus area is empty"));
            }
            areas.push((path, text));
        }
    }
    areas.sort_by(|left, right| left.0.file_name().cmp(&right.0.file_name()));
    if areas.is_empty() {
        return Err(invalid("No focus areas found"));
    }
    let repository = repository_root.map(full_path).transpose()?;
    if let Some(repository) = &repository
        && !repository.is_dir()
    {
        return Err(invalid("Repository root must be a directory"));
    }
    let artifact_directory = artifact_directory.map(full_path).transpose()?;
    let maps = if repository.is_some() {
        areas
            .iter()
            .map(|(_, text)| read_applicability(text))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    let root = full_path(output)?;
    if let Some(parent) = root.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot create output parent",
                error,
            )
        })?;
    }
    #[expect(
        clippy::create_dir,
        reason = "Preparation must reject an existing output directory"
    )]
    fs::create_dir(&root).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create new review-work directory",
            error,
        )
    })?;
    if preparation.is_some() {
        let destination = root.join("focus-areas");
        #[expect(
            clippy::create_dir,
            reason = "A new review-work directory cannot already contain snapshots"
        )]
        fs::create_dir(&destination).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot create focus-area snapshots",
                error,
            )
        })?;
        for (area, text) in &mut areas {
            let name = area
                .file_name()
                .ok_or_else(|| invalid("Focus-area file has no name"))?;
            let snapshot = destination.join(name);
            let transaction = FileTransaction::open(&snapshot, clock)?;
            if transaction.read_bytes()?.is_some() {
                return Err(invalid("Focus-area snapshot already exists"));
            }
            transaction.write_bytes(text.as_bytes())?;
            *area = snapshot;
        }
    } else {
        for (area, _) in &mut areas {
            let name = area
                .file_name()
                .ok_or_else(|| invalid("Focus-area file has no name"))?;
            *area = focus_path.join(name);
        }
    }
    let inventory_path = root.join("file-inventory.json");
    let groups_path = root.join("file-inventory-grouped.json");
    let queue_path = root.join("focus-areas.json");
    let manifest_path = root.join("manifest.json");
    write_new(&inventory_path, &files, clock)?;
    write_new(&groups_path, &groups, clock)?;
    let inputs = read_inputs(&inventory_path, &groups_path, clock)?;
    let file_groups_directory = root.join("file-groups");
    #[expect(
        clippy::create_dir,
        reason = "The new review-work directory cannot already contain journals"
    )]
    fs::create_dir(&file_groups_directory).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create journal directory",
            error,
        )
    })?;
    let group_index = index_groups(&groups)?;
    let mut reviewers = Vec::new();
    let mut excluded_count = 0_usize;
    for (index, (area, text)) in areas.iter().enumerate() {
        let focus_area_id = format!("focus-{:03}", index + 1);
        let excluded = if let Some(repository) = &repository {
            scope_exclusions(
                maps.get(index).and_then(Option::as_ref),
                repository,
                &groups,
            )?
        } else {
            Vec::new()
        };
        let excluded_paths: HashSet<_> = excluded
            .iter()
            .filter_map(|entry| entry["path"].as_str())
            .collect();
        let excluded_by_group: HashMap<&str, Vec<&Value>> = {
            let mut result = HashMap::with_capacity(excluded.len());
            for assessment in &excluded {
                if let Some(group_id) = assessment["groupId"].as_str() {
                    result
                        .entry(group_id)
                        .or_insert_with(Vec::new)
                        .push(assessment);
                }
            }
            result
        };
        let inventory_groups = array(Some(&groups), "groups")?;
        let (pending_group_indices, wholly_excluded_indices) =
            classify_group_indices(inventory_groups, &excluded_paths);
        let pending_count = pending_group_indices.len();
        let shard_count = if pending_count == 0 {
            1
        } else {
            pending_count.div_ceil(max_groups_per_reviewer.get())
        };
        let shard_width = shard_count.to_string().len().max(2);
        let small_shard_size = pending_count.div_euclid(shard_count);
        let large_shard_count = pending_count % shard_count;
        let mut pending_offset = 0_usize;

        for shard_offset in 0..shard_count {
            let shard_index = shard_offset + 1;
            let reviewer_id = if shard_count == 1 {
                focus_area_id.clone()
            } else {
                format!("{focus_area_id}-p{shard_index:0shard_width$}")
            };
            let pending_in_shard = small_shard_size + usize::from(shard_offset < large_shard_count);
            let mut shard_group_indices =
                Vec::with_capacity(pending_in_shard + wholly_excluded_indices.len());
            let shard_pending_indices =
                &pending_group_indices[pending_offset..pending_offset + pending_in_shard];
            shard_group_indices.extend_from_slice(shard_pending_indices);
            pending_offset += pending_in_shard;
            if shard_offset == 0 {
                shard_group_indices.extend_from_slice(&wholly_excluded_indices);
            }
            shard_group_indices.sort_unstable();
            let shard_groups: Vec<_> = shard_group_indices
                .into_iter()
                .map(|group_index| (group_index, &inventory_groups[group_index]))
                .collect();
            let assigned_group_ids: Vec<_> = shard_groups
                .iter()
                .map(|(_, group)| group["groupId"].clone())
                .collect();
            let journal_path = file_groups_directory.join(format!("{reviewer_id}.json"));
            let mut reviewer = json!({
                "reviewerId": reviewer_id,
                "focusAreaId": focus_area_id,
                "focusArea": path_text(area)?,
                "focusAreaSha256": bytes_hash(text.as_bytes()),
                "shardIndex": shard_index,
                "shardCount": shard_count,
                "assignedGroupIds": assigned_group_ids,
                "fileGroupQueuePath": path_text(&journal_path)?,
                "dispatch": if pending_count == 0 { "excluded" } else { "review" }
            });
            let items: Vec<_> = shard_pending_indices
                .iter()
                .map(|&group_index| inventory_groups[group_index].clone())
                .collect();
            let completed =
                shard_completed_group_ids(shard_offset, &wholly_excluded_indices, inventory_groups);
            let mut shard_assessments = Vec::new();
            for group_id in assigned_group_ids.iter().filter_map(Value::as_str) {
                if let Some(assessments) = excluded_by_group.get(group_id) {
                    shard_assessments.extend(assessments.iter().copied().cloned());
                }
            }
            let journal = json!({
                "schemaVersion": 5,
                "kind": "fileGroups",
                "assignedGroupIds": assigned_group_ids,
                "items": items,
                "inProgress": null,
                "completedGroupIds": completed,
                "assessments": shard_assessments,
                "snapshot": inputs.snapshot,
                "failure": null,
                "batchReceipts": [],
                "pendingWriteups": [],
                "repairWriteupIds": []
            });
            findings::validate_queue(&journal, false, clock)?;
            validate_coverage_with_index(&journal, &group_index, false)?;
            write_new(&journal_path, &journal, clock)?;
            if let Some(artifact_directory) = &artifact_directory {
                let artifact_path = artifact_directory.join(format!("{reviewer_id}.json"));
                reviewer["artifactPath"] = json!(path_text(&artifact_path)?);
                findings::initialize(&artifact_path, &reviewer_id, path_text(area)?, false, clock)?;
            }
            if pending_count == 0
                && let Some(artifact_path) = reviewer.get("artifactPath").and_then(Value::as_str)
            {
                let artifact_path = Path::new(artifact_path);
                findings::complete(artifact_path, &journal_path, clock)?;
                excluded_count += 1;
            }
            reviewers.push(reviewer);
        }
    }
    let dispatch: Vec<_> = reviewers
        .iter()
        .filter(|reviewer| reviewer["dispatch"] != "excluded")
        .cloned()
        .collect();
    write_new(
        &queue_path,
        &json!({"schemaVersion":1,"kind":"focusAreas","items":dispatch}),
        clock,
    )?;
    let mut manifest = json!({"schemaVersion":2,"inventoryPath":path_text(&inventory_path)?,"fileGroupsPath":path_text(&groups_path)?,"focusAreaQueuePath":path_text(&queue_path)?,"reviewers":reviewers});
    if let Some(repository) = &repository {
        manifest["repositoryRoot"] = json!(path_text(repository)?);
        manifest["snapshot"] = inputs.snapshot;
    }
    validate_manifest(&manifest, &groups)?;
    // Publishing the authority last prevents workers from using partial preparation.
    write_new(&manifest_path, &manifest, clock)?;
    Ok(
        json!({"manifestPath":path_text(&manifest_path)?,"inventoryPath":path_text(&inventory_path)?,"fileGroupsPath":path_text(&groups_path)?,"focusAreaQueuePath":path_text(&queue_path)?,"reviewerCount":reviewers.len(),"dispatchCount":reviewers.iter().filter(|reviewer| reviewer["dispatch"] == "review").count(),"excludedReviewerCount":excluded_count,"fileCount":array(Some(&files), "files")?.len(),"groupCount":array(Some(&groups), "groups")?.len()}),
    )
}

/// Partitions inventory indices once so shards do not repeatedly rescan all groups.
fn classify_group_indices(
    inventory_groups: &[Value],
    excluded_paths: &HashSet<&str>,
) -> (Vec<usize>, Vec<usize>) {
    let mut pending = Vec::new();
    let mut wholly_excluded = Vec::new();
    for (group_index, group) in inventory_groups.iter().enumerate() {
        let Ok(files) = array(group.get("files"), "files") else {
            continue;
        };
        let excluded = files.iter().all(|file| {
            file["path"]
                .as_str()
                .is_some_and(|path| excluded_paths.contains(path))
        });
        if excluded {
            wholly_excluded.push(group_index);
        } else {
            pending.push(group_index);
        }
    }
    (pending, wholly_excluded)
}

/// Returns preclassified exclusions owned by the first shard.
fn shard_completed_group_ids(
    shard_offset: usize,
    wholly_excluded_indices: &[usize],
    inventory_groups: &[Value],
) -> Vec<Value> {
    if shard_offset != 0 {
        return Vec::new();
    }
    wholly_excluded_indices
        .iter()
        .map(|&group_index| inventory_groups[group_index]["groupId"].clone())
        .collect()
}

/// Validates the manifest's finding and file-coverage completion gate.
///
/// # Errors
///
/// Returns an error when the authority or its immutable inputs cannot be read.
pub fn validate(
    manifest: &Path,
    artifact_directory: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let manifest = read_manifest(manifest, clock)?;
    let manifest = manifest.as_value();
    let inventory_path = Path::new(nonblank(manifest.get("inventoryPath"), "inventoryPath")?);
    let groups_path = Path::new(nonblank(manifest.get("fileGroupsPath"), "fileGroupsPath")?);
    let inputs = read_inputs(inventory_path, groups_path, clock)?;
    if manifest.get("snapshot").is_some() {
        assert_snapshot(manifest.get("snapshot"), &inputs.snapshot)?;
    }
    let reviewers = array(manifest.get("reviewers"), "reviewers")?;
    let reviewer_ids: Vec<_> = reviewers
        .iter()
        .map(|reviewer| {
            reviewer["reviewerId"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    let mut result = findings::validate_artifacts(artifact_directory, &reviewer_ids, clock)?;
    let mut errors: Vec<Value> = array(result.get("errors"), "errors")?.clone();
    let mut failed = Vec::new();
    let dispatch_path = Path::new(nonblank(
        manifest.get("focusAreaQueuePath"),
        "focusAreaQueuePath",
    )?);
    let dispatch_transaction = FileTransaction::open(dispatch_path, clock)?;
    let dispatch = read_queue(&dispatch_transaction, clock)?;
    if dispatch["kind"] != "focusAreas" || !array(dispatch.get("items"), "items")?.is_empty() {
        errors.push(json!(
            "The focus-area dispatch queue has not been exhausted."
        ));
    }
    drop(dispatch_transaction);
    let artifacts = array(result.get("artifacts"), "artifacts")?.clone();
    let group_index = index_groups(&inputs.groups)?;
    for reviewer in reviewers {
        let id = nonblank(reviewer.get("reviewerId"), "reviewerId")?;
        let found = artifacts
            .iter()
            .find(|artifact| artifact["reviewerId"] == id);
        let issue = validate_reviewer(reviewer, found, manifest, &inputs, &group_index, clock);
        match issue {
            Ok(Some(reason)) => {
                failed.push(json!(id));
                errors.push(json!(format!("Reviewer '{id}' failed: {reason}")));
            }
            Ok(None) => {}
            Err(error) => errors.push(json!(error.to_string())),
        }
    }
    result["isValid"] = json!(result["isValid"] == true && errors.is_empty());
    result["errors"] = Value::Array(errors);
    result["failedReviewers"] = Value::Array(failed);
    Ok(result)
}

/// Checks one manifest assignment while retaining its artifact-before-journal locks.
fn validate_reviewer(
    reviewer: &Value,
    artifact_summary: Option<&Value>,
    manifest: &Value,
    inputs: &Inputs,
    group_index: &HashMap<&str, &Value>,
    clock: &dyn Clock,
) -> Result<Option<String>, AppError> {
    let focus_path = nonblank(reviewer.get("focusArea"), "focusArea")?;
    let focus_text = if reviewer.get("focusAreaSha256").is_some() {
        let text = read_text(Path::new(focus_path), clock)?;
        if reviewer["focusAreaSha256"] != bytes_hash(text.as_bytes()) {
            return Err(invalid("Focus-area snapshot changed"));
        }
        Some(text)
    } else {
        None
    };
    let artifact_path = artifact_summary
        .and_then(|artifact| artifact.get("path"))
        .and_then(Value::as_str);
    let artifact_transaction = artifact_path
        .map(|path| FileTransaction::open(Path::new(path), clock))
        .transpose()?;
    let journal_path = Path::new(nonblank(
        reviewer.get("fileGroupQueuePath"),
        "fileGroupQueuePath",
    )?);
    if artifact_path.is_some_and(|path| same_lock(Path::new(path), journal_path)) {
        return Err(invalid("Artifact and journal paths must differ"));
    }
    let journal_transaction = FileTransaction::open(journal_path, clock)?;
    let journal = read_queue(&journal_transaction, clock)?;
    if journal.get("assignedGroupIds") != reviewer.get("assignedGroupIds") {
        return Err(invalid(
            "Journal assignments differ from the reviewer manifest",
        ));
    }
    let failure = journal
        .get("failure")
        .filter(|failure| !failure.is_null())
        .and_then(Value::as_str)
        .map(str::to_owned);
    if failure.is_some() {
        return Ok(failure);
    }
    let Some(artifact_summary) = artifact_summary else {
        return Ok(failure);
    };
    if artifact_summary.get("focusArea").and_then(Value::as_str) != Some(focus_path) {
        return Err(invalid("Finding artifact has a different focus area"));
    }
    if reviewer.get("artifactPath").is_some()
        && reviewer.get("artifactPath") != artifact_summary.get("path")
    {
        return Err(invalid("Finding artifact has a different assigned path"));
    }
    let bytes = artifact_transaction
        .as_ref()
        .ok_or_else(|| invalid("Finding artifact missing"))?
        .read_bytes()?
        .ok_or_else(|| invalid("Finding artifact missing"))?;
    let artifact = parse_json(decode_text(&bytes)?.as_bytes())?;
    findings::validate_artifact(&artifact)?;
    if artifact["reviewerId"] != reviewer["reviewerId"]
        || artifact["focusArea"] != reviewer["focusArea"]
    {
        return Err(invalid("Finding artifact changed during validation"));
    }
    if artifact["status"] != "complete" {
        return Err(invalid("Finding artifact is not complete"));
    }
    let artifact_path = artifact_path.ok_or_else(|| invalid("Finding artifact missing"))?;
    findings::validate_queue_with_artifact(
        &journal,
        true,
        Some((Path::new(artifact_path), &artifact)),
        clock,
    )?;
    findings::validate_queue_artifact(&journal, &artifact, Path::new(artifact_path))?;
    validate_coverage_with_index(&journal, group_index, false)?;
    if manifest.get("snapshot").is_some() || !journal.get("snapshot").is_none_or(Value::is_null) {
        assert_snapshot(journal.get("snapshot"), &inputs.snapshot)?;
    }
    if reviewer["dispatch"] == "excluded" {
        let map = read_applicability(
            focus_text
                .as_deref()
                .ok_or_else(|| invalid("Missing focus snapshot"))?,
        )?;
        let root = Path::new(nonblank(manifest.get("repositoryRoot"), "repositoryRoot")?);
        let expected = scope_exclusions(map.as_ref(), root, &inputs.groups)?;
        if expected.len() != array(Some(&inputs.files), "inventory")?.len()
            || !array(artifact.get("findings"), "findings")?.is_empty()
            || array(journal.get("assessments"), "assessments")?
                .iter()
                .any(|entry| entry["disposition"] != "excluded")
        {
            return Err(invalid("Invalid completed-empty exclusion"));
        }
        for entry in expected {
            let actual = array(journal.get("assessments"), "assessments")?
                .iter()
                .find(|item| item["path"] == entry["path"])
                .ok_or_else(|| invalid("Missing exclusion evidence"))?;
            if actual["scope"] != entry["scope"] || actual["reason"] != entry["reason"] {
                return Err(invalid("Exclusion evidence differs from scope metadata"));
            }
        }
    }
    Ok(failure)
}

/// Publishes a new record without allowing an existing one to be reset.
fn write_new(path: &Path, value: &Value, clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(path, clock)?;
    if transaction.read_bytes()?.is_some() {
        return Err(invalid("Review-work destination already exists"));
    }
    publish(&transaction, value)
}

/// Reads validated generated applicability metadata or retains unmarked work.
pub(crate) fn read_applicability(text: &str) -> Result<Option<Value>, AppError> {
    const PREFIX: &str = "<!-- ss-review applicability ";
    let text = text.replace("\r\n", "\n");
    if !text.starts_with("<!-- ss-review applicability") {
        return Ok(None);
    }
    let rest = text
        .strip_prefix(PREFIX)
        .ok_or_else(|| invalid("Malformed applicability metadata"))?;
    let (encoded, content) = rest
        .split_once(" -->\n")
        .ok_or_else(|| invalid("Malformed applicability metadata"))?;
    let bytes = decode_base64(encoded)?;
    let metadata = parse_json(&bytes)?;
    let metadata = object(&metadata, &["schemaVersion", "contentSha256", "map"])?;
    if metadata.len() != 3
        || metadata.get("schemaVersion") != Some(&json!(1))
        || metadata.get("contentSha256").and_then(Value::as_str)
            != Some(bytes_hash(content.as_bytes()).as_str())
    {
        return Err(invalid("Stale applicability metadata"));
    }
    let map = metadata
        .get("map")
        .ok_or_else(|| invalid("Missing applicability map"))?;
    validate_applicability_map(map)?;
    Ok(Some(map.clone()))
}

/// Checks the complete focus-area schema before treating its scope as proof.
pub(crate) fn validate_applicability_map(map: &Value) -> Result<(), AppError> {
    let map = object(map, &["schemaVersion", "categories", "chapters"])?;
    if map.get("schemaVersion") != Some(&json!(1)) {
        return Err(invalid("Invalid applicability schema"));
    }
    let categories = array(map.get("categories"), "categories")?;
    if categories.len() != 1 {
        return Err(invalid("Applicability requires one category"));
    }
    let category = object(&categories[0], &["id", "title"])?;
    let category_id = map_id(category.get("id"))?;
    let title = category
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.is_empty() && !title.contains(['\r', '\n']))
        .ok_or_else(|| invalid("Invalid category title"))?;
    let _ = title;
    let chapters = array(map.get("chapters"), "chapters")?;
    if chapters.is_empty() {
        return Err(invalid("Applicability requires chapters"));
    }
    let mut ids = HashSet::new();
    for chapter in chapters {
        let chapter = object(
            chapter,
            &["id", "categoryId", "content", "sources", "applicability"],
        )?;
        let id = map_id(chapter.get("id"))?;
        if !ids.insert(id) || map_id(chapter.get("categoryId"))? != category_id {
            return Err(invalid("Invalid applicability chapter"));
        }
        validate_span(chapter.get("content"))?;
        let sources = array(chapter.get("sources"), "sources")?;
        if sources.is_empty() {
            return Err(invalid("Chapter requires sources"));
        }
        for source in sources {
            validate_span(Some(source))?;
        }
        let contexts = array(chapter.get("applicability"), "applicability")?;
        if contexts.is_empty() {
            return Err(invalid("Chapter requires applicability"));
        }
        for context in contexts {
            let context = object(
                context,
                &[
                    "effectiveScope",
                    "pathScope",
                    "declarations",
                    "origins",
                    "uncertainties",
                ],
            )?;
            nonblank(context.get("effectiveScope"), "effectiveScope")?;
            if let Some(scope) = context.get("pathScope").filter(|scope| !scope.is_null()) {
                validate_path_scope(scope)?;
            }
            for declaration in array(context.get("declarations"), "declarations")? {
                validate_span(Some(declaration))?;
            }
            for origin in array(context.get("origins"), "origins")? {
                nonblank(Some(origin), "origin")?;
            }
            for uncertainty in array(context.get("uncertainties"), "uncertainties")? {
                let uncertainty = object(uncertainty, &["reason", "evidence"])?;
                nonblank(uncertainty.get("reason"), "reason")?;
                let evidence = array(uncertainty.get("evidence"), "evidence")?;
                if evidence.is_empty() {
                    return Err(invalid("Uncertainty requires evidence"));
                }
                for span in evidence {
                    validate_span(Some(span))?;
                }
            }
        }
    }
    Ok(())
}

/// Validates the path language used as applicability evidence.
fn validate_path_scope(scope: &Value) -> Result<(), AppError> {
    let scope = object(scope, &["base", "include"])?;
    let base = nonblank(scope.get("base"), "base")?;
    if base != "."
        && (base.split('/').any(|part| {
            part.is_empty()
                || !part.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b' ' | b'-')
                })
        }))
    {
        return Err(invalid("Invalid path-scope base"));
    }
    let include = array(scope.get("include"), "include")?;
    let mut unique = HashSet::new();
    if include.is_empty() {
        return Err(invalid("Missing path alternatives"));
    }
    for pattern in include {
        let pattern = pattern
            .as_str()
            .filter(|pattern| !pattern.is_empty())
            .ok_or_else(|| invalid("Invalid path alternative"))?;
        if !pattern.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'.' | b'*' | b'?' | b' ' | b'/' | b'-')
        }) || !unique.insert(pattern)
        {
            return Err(invalid("Invalid path alternative"));
        }
    }
    Ok(())
}

/// Validates the focus-area map's lower-case identifier vocabulary.
fn map_id(value: Option<&Value>) -> Result<&str, AppError> {
    let id = nonblank(value, "map identifier")?;
    if id.split('-').any(|part| {
        part.is_empty()
            || !part
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    }) {
        return Err(invalid("Invalid map identifier"));
    }
    Ok(id)
}

/// Checks provenance span shape before trusting its scope declaration.
fn validate_span(value: Option<&Value>) -> Result<(), AppError> {
    let span = object(
        value.ok_or_else(|| invalid("Missing span"))?,
        &["root", "path", "startLine", "endLine"],
    )?;
    if !matches!(
        span.get("root").and_then(Value::as_str),
        Some("instruction-set-source" | "instruction-set-raw")
    ) || span
        .get("path")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
        || span
            .get("startLine")
            .and_then(Value::as_u64)
            .is_none_or(|line| line == 0)
        || span
            .get("endLine")
            .and_then(Value::as_u64)
            .is_none_or(|line| line == 0)
    {
        return Err(invalid("Invalid applicability span"));
    }
    Ok(())
}

/// Decodes the standard padded base64 used by the focus-area assembler.
fn decode_base64(text: &str) -> Result<Vec<u8>, AppError> {
    fn digit(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let (chunks, remainder) = text.as_bytes().as_chunks::<4>();
    if chunks.is_empty() || !remainder.is_empty() {
        return Err(invalid("Invalid applicability encoding"));
    }
    let mut output = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let [a, b, c, d] = *chunk;
        let a = digit(a).ok_or_else(|| invalid("Invalid applicability encoding"))?;
        let b = digit(b).ok_or_else(|| invalid("Invalid applicability encoding"))?;
        let c_value = if c == b'=' {
            0
        } else {
            digit(c).ok_or_else(|| invalid("Invalid applicability encoding"))?
        };
        let d_value = if d == b'=' {
            0
        } else {
            digit(d).ok_or_else(|| invalid("Invalid applicability encoding"))?
        };
        if (c == b'=' && d != b'=') || ((c == b'=' || d == b'=') && index + 1 != chunks.len()) {
            return Err(invalid("Invalid applicability encoding"));
        }
        output.push((a << 2) | (b >> 4));
        if c != b'=' {
            output.push((b << 4) | (c_value >> 2));
        }
        if d != b'=' {
            output.push((c_value << 6) | d_value);
        }
    }
    Ok(output)
}

/// Expands a complete scope proof into ordinary per-file exclusions.
fn scope_exclusions(
    map: Option<&Value>,
    root: &Path,
    groups: &Value,
) -> Result<Vec<Value>, AppError> {
    let Some(map) = map else {
        return Ok(Vec::new());
    };
    let mut contexts = Vec::new();
    for chapter in array(map.get("chapters"), "chapters")? {
        contexts.extend(array(chapter.get("applicability"), "applicability")?.iter());
    }
    if contexts.iter().any(|context| {
        context.get("pathScope").is_none_or(Value::is_null)
            || context["uncertainties"]
                .as_array()
                .is_none_or(|entries| !entries.is_empty())
            || context["declarations"].as_array().is_none_or(Vec::is_empty)
    }) {
        return Ok(Vec::new());
    }
    let scope = contexts
        .iter()
        .map(|context| context["effectiveScope"].as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    let root = normalize_path(root);
    let mut excluded = Vec::new();
    for group in array(Some(groups), "groups")? {
        for file in array(group.get("files"), "files")? {
            let path = nonblank(file.get("path"), "path")?;
            let full = normalize_path(Path::new(path));
            let Ok(relative) = full.strip_prefix(&root) else {
                continue;
            };
            if relative.as_os_str().is_empty() {
                continue;
            }
            let relative = path_text(relative)?.replace('\\', "/");
            // Case equivalence outside ASCII is not inferred from the filesystem.
            if !relative.is_ascii() {
                continue;
            }
            let mut included = false;
            for context in &contexts {
                if scope_matches(&context["pathScope"], &relative)? {
                    included = true;
                    break;
                }
            }
            if !included {
                excluded.push(json!({"groupId":group["groupId"],"path":path,"disposition":"excluded","scope":scope,"reason":format!("Repository-relative path '{relative}' matches no path alternative in any section of the validated focus-area metadata.")}));
            }
        }
    }
    Ok(excluded)
}

/// Matches the intentionally small path-scope glob language.
pub(crate) fn scope_matches(scope: &Value, path: &str) -> Result<bool, AppError> {
    let base = nonblank(scope.get("base"), "base")?;
    let path: Vec<_> = path.split('/').collect();
    for pattern in array(scope.get("include"), "include")? {
        let pattern = nonblank(Some(pattern), "pattern")?;
        let full = if base == "." {
            pattern.to_owned()
        } else {
            format!("{base}/{pattern}")
        };
        let segments: Vec<_> = full.split('/').collect();
        if segments.iter().any(|segment| {
            segment.is_empty()
                || *segment == "."
                || *segment == ".."
                || (segment.contains("**") && *segment != "**")
        }) {
            return Err(invalid("Unsupported path-scope pattern"));
        }
        if match_segments(&segments, &path) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Matches segments with a dynamic table so globstars always make progress.
///
/// Each row records which input prefixes match the processed pattern prefix.
/// A wildcard uses the preceding row to consume nothing and its current row
/// to consume another element; ordinary elements advance from the preceding row.
fn match_segments(pattern: &[&str], path: &[&str]) -> bool {
    let mut previous = vec![false; path.len() + 1];
    let mut next = vec![false; path.len() + 1];
    previous[0] = true;
    for segment in pattern {
        next.fill(false);
        if *segment == "**" {
            next[0] = previous[0];
            for index in 1..=path.len() {
                next[index] = previous[index] || next[index - 1];
            }
        } else {
            for index in 1..=path.len() {
                next[index] = previous[index - 1] && match_segment(segment, path[index - 1]);
            }
        }
        mem::swap(&mut previous, &mut next);
    }
    previous[path.len()]
}

/// Matches a single case-insensitive segment without crossing path separators.
///
/// The prefix rows follow the same recurrence as `match_segments`, over characters.
fn match_segment(pattern: &str, path: &str) -> bool {
    let chars: Vec<_> = path.chars().flat_map(char::to_lowercase).collect();
    let mut previous = vec![false; chars.len() + 1];
    let mut next = vec![false; chars.len() + 1];
    previous[0] = true;
    for token in pattern.chars().flat_map(char::to_lowercase) {
        next.fill(false);
        if token == '*' {
            next[0] = previous[0];
            for index in 1..=chars.len() {
                next[index] = previous[index] || next[index - 1];
            }
        } else {
            for index in 1..=chars.len() {
                next[index] = previous[index - 1] && (token == '?' || token == chars[index - 1]);
            }
        }
        mem::swap(&mut previous, &mut next);
    }
    previous[chars.len()]
}

/// Serializes a preparation input while holding its retained sibling lock.
fn publish_input(
    transaction: &FileTransaction<'_>,
    output: &Path,
    records: &Value,
    replace: bool,
) -> Result<Value, AppError> {
    if transaction.read_bytes()?.is_some() && !replace {
        return Err(invalid(
            "Input already exists; replacement requires explicit consent",
        ));
    }
    publish(transaction, records)?;
    Ok(
        json!({"status":"Recorded", "path":path_text(output)?, "count":records.as_array().map_or(0, Vec::len)}),
    )
}

/// Reads inventory and group inputs once, binding the journal to those texts.
struct Inputs {
    files: Value,
    groups: Value,
    snapshot: Value,
}

/// Loads and validates immutable input snapshots before a transaction.
fn read_inputs(inventory: &Path, groups: &Path, clock: &dyn Clock) -> Result<Inputs, AppError> {
    let inventory_text = read_text(inventory, clock)?;
    let groups_text = read_text(groups, clock)?;
    let files = parse_json(inventory_text.as_bytes())?;
    validate_inventory(&files)?;
    let groups = parse_json(groups_text.as_bytes())?;
    validate_groups(&groups, &files)?;
    Ok(Inputs {
        files,
        groups,
        snapshot: json!({"inventorySha256":bytes_hash(inventory_text.as_bytes()), "fileGroupsSha256":bytes_hash(groups_text.as_bytes())}),
    })
}

/// Reads one inventory with the same text decoding used for snapshot identity.
fn read_inventory(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let value = parse_json(read_text(path, clock)?.as_bytes())?;
    validate_inventory(&value)?;
    Ok(value)
}

/// Reads one grouped inventory against its validated inventory.
fn read_groups(path: &Path, files: &Value, clock: &dyn Clock) -> Result<Value, AppError> {
    let value = parse_json(read_text(path, clock)?.as_bytes())?;
    validate_groups(&value, files)?;
    Ok(value)
}

/// Enforces unique normalized paths while retaining their original spelling.
fn validate_inventory(files: &Value) -> Result<(), AppError> {
    let files = array(Some(files), "inventory")?;
    if files.is_empty() {
        return Err(invalid("Inventory must not be empty"));
    }
    let mut seen = HashSet::new();
    for file in files {
        let file = object(file, &["path", "sizeBytes", "change"])?;
        let path = absolute_path(file.get("path"), "path")?;
        if !seen.insert(normalize_path(Path::new(path))) {
            return Err(invalid("Inventory repeats a path"));
        }
        let size = file.get("sizeBytes").and_then(Value::as_i64);
        if !size.is_some_and(|size| size >= 0)
            || !matches!(
                file.get("change").and_then(Value::as_str),
                Some("new" | "modified" | "deleted")
            )
        {
            return Err(invalid("Invalid inventory metadata"));
        }
    }
    Ok(())
}

/// Enforces exact coverage and the documented review-context group limits.
fn validate_groups(groups: &Value, files: &Value) -> Result<(), AppError> {
    let groups = array(Some(groups), "groups")?;
    let files = array(Some(files), "inventory")?;
    if groups.is_empty() {
        return Err(invalid("Groups must not be empty"));
    }
    let inventory: HashMap<_, _> = files
        .iter()
        .map(|file| (file["path"].as_str().unwrap_or_default(), file))
        .collect();
    let mut group_ids = HashSet::new();
    let mut paths = HashSet::new();
    for group in groups {
        let group = object(group, &["groupId", "files"])?;
        let id = nonblank(group.get("groupId"), "groupId")?;
        if !valid_id(id) || !group_ids.insert(id) {
            return Err(invalid("Invalid or duplicate group identifier"));
        }
        let members = array(group.get("files"), "files")?;
        // These bounds preserve space for guidance during review compaction.
        // Ref: skills/ss-review/docs/design.md, "Review coverage".
        if members.is_empty() || members.len() > 20 {
            return Err(invalid("Invalid group file count"));
        }
        let mut bytes = 0_u128;
        for member in members {
            let member = object(member, &["path", "sizeBytes", "change"])?;
            let path = nonblank(member.get("path"), "path")?;
            let original = inventory
                .get(path)
                .ok_or_else(|| invalid("Group names a file outside inventory"))?;
            if !paths.insert(path)
                || member.get("sizeBytes") != original.get("sizeBytes")
                || member.get("change") != original.get("change")
            {
                return Err(invalid("Duplicate file or changed inventory metadata"));
            }
            bytes += u128::from(
                member
                    .get("sizeBytes")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| invalid("Invalid size"))?,
            );
        }
        // Oversized individual files remain reviewable as singleton groups.
        // Ref: skills/ss-review/docs/design.md, "Review coverage".
        if members.len() > 1 && bytes > 100_000 {
            return Err(invalid("Group exceeds byte limit"));
        }
    }
    if paths.len() != inventory.len() {
        let omitted: Vec<_> = files
            .iter()
            .filter_map(|file| file["path"].as_str())
            .filter(|path| !paths.contains(path))
            .collect();
        return Err(invalid(&format!(
            "Groups omit inventory files: {}",
            omitted.join(", ")
        )));
    }
    Ok(())
}

/// Opens a private journal or resumes it without discarding existing work.
///
/// # Errors
///
/// Returns an error for stale inputs, invalid state, or an unauthorized reset.
pub fn initialize_queue(
    inventory: &Path,
    groups: &Path,
    queue: &Path,
    resume: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let inputs = read_inputs(inventory, groups, clock)?;
    let path = full_path(queue)?;
    let transaction = FileTransaction::open(&path, clock)?;
    let mut queue = match transaction.read_bytes()? {
        Some(bytes) => {
            if !resume {
                return Err(invalid(
                    "Journal already exists; explicit resume is required",
                ));
            }
            let queue = parse_json(decode_text(&bytes)?.as_bytes())?;
            findings::validate_queue(&queue, false, clock)?;
            if !queue.get("snapshot").is_none_or(Value::is_null) {
                assert_snapshot(queue.get("snapshot"), &inputs.snapshot)?;
            }
            validate_coverage(&queue, &inputs.groups, false)?;
            queue
        }
        None => {
            if resume {
                return Err(invalid(
                    "Cannot resume review work because the journal is missing",
                ));
            }
            let assigned_group_ids = group_ids(&inputs.groups)?;
            json!({"schemaVersion":5, "kind":"fileGroups", "assignedGroupIds":assigned_group_ids, "items":inputs.groups, "inProgress":null, "completedGroupIds":[], "assessments":[], "snapshot":inputs.snapshot, "failure":null, "batchReceipts":[], "pendingWriteups":[], "repairWriteupIds":[]})
        }
    };
    let exists = transaction.read_bytes()?.is_some();
    if !exists
        || queue
            .get("failure")
            .is_some_and(|failure| !failure.is_null())
    {
        queue["failure"] = Value::Null;
        publish(&transaction, &queue)?;
    }
    Ok(json!({
        "queuePath":path_text(&path)?,
        "groupCount":array(queue.get("assignedGroupIds"), "assignedGroupIds")?.len(),
        "fileCount":assigned_file_count(&queue, &inputs.groups)?,
        "completedGroupCount":array(queue.get("completedGroupIds"), "completedGroupIds")?.len(),
        "inProgressGroupId":queue.get("inProgress").and_then(|group| group.get("groupId")),
        "remainingCount":array(queue.get("items"), "items")?.len(),
        "snapshot":inputs.snapshot
    }))
}

/// Initializes or resumes a reviewer and claims its current work item atomically.
///
/// # Errors
///
/// Returns an error for invalid identities, stale snapshots, conflicting work,
/// or a lock/publication failure.
#[expect(
    clippy::too_many_arguments,
    reason = "Startup atomically binds both immutable inputs, artifact identity, journal target, and resume authority"
)]
pub fn start_review(
    output_directory: &Path,
    reviewer_id: &str,
    focus_area: &str,
    inventory: &Path,
    groups: &Path,
    queue_path: &Path,
    resume: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if reviewer_id.trim().is_empty() || !valid_id(reviewer_id) || focus_area.trim().is_empty() {
        return Err(invalid("Invalid reviewer startup"));
    }
    let inputs = read_inputs(inventory, groups, clock)?;
    let output_directory = full_path(output_directory)?;
    let artifact_path = output_directory.join(format!("{reviewer_id}.json"));
    let queue_path = full_path(queue_path)?;
    if same_lock(&artifact_path, &queue_path) {
        return Err(invalid("Artifact and journal paths must differ"));
    }

    // Retain artifact-before-journal lock ordering across initialization,
    // recovery, and the first claim so a worker never observes split startup.
    let artifact_transaction = FileTransaction::open(&artifact_path, clock)?;
    let existing_artifact = artifact_transaction.read_bytes()?;
    let queue_transaction = FileTransaction::open(&queue_path, clock)?;
    let existing_queue = queue_transaction.read_bytes()?;
    let journal_was_missing = existing_queue.is_none();
    let mut queue = match existing_queue {
        Some(_bytes) if !resume => {
            return Err(invalid(
                "Journal already exists; explicit resume is required",
            ));
        }
        Some(bytes) => {
            let queue = parse_json(decode_text(&bytes)?.as_bytes())?;
            assert_snapshot(queue.get("snapshot"), &inputs.snapshot)?;
            validate_coverage(&queue, &inputs.groups, false)?;
            queue
        }
        None if resume => {
            return Err(invalid(
                "Cannot resume a reviewer because its journal is missing",
            ));
        }
        None => json!({
            "schemaVersion":5, "kind":"fileGroups", "assignedGroupIds":group_ids(&inputs.groups)?,
            "items":inputs.groups,
            "inProgress":null, "completedGroupIds":[], "assessments":[],
            "snapshot":inputs.snapshot, "failure":null, "batchReceipts":[],
            "pendingWriteups":[], "repairWriteupIds":[]
        }),
    };
    if existing_artifact.is_none()
        && (!array(queue.get("completedGroupIds"), "completedGroupIds")?.is_empty()
            || queue.get("inProgress") != Some(&Value::Null))
    {
        return Err(invalid("Artifact is missing despite journaled work"));
    }
    if !resume && existing_artifact.is_some() {
        return Err(invalid(
            "Finding artifact already exists; explicit resume is required",
        ));
    }
    let (mut artifact, resumed_existing) = if let Some(bytes) = existing_artifact {
        if !resume {
            return Err(invalid(
                "Finding artifact already exists; explicit resume is required",
            ));
        }
        let artifact = parse_json(decode_text(&bytes)?.as_bytes())?;
        findings::validate_artifact(&artifact)?;
        if artifact["kind"] != "reviewer"
            || artifact["reviewerId"] != reviewer_id
            || artifact["focusArea"] != focus_area
        {
            return Err(invalid("Reviewer identity does not match artifact"));
        }
        (artifact, true)
    } else {
        (
            json!({
                "schemaVersion":2, "kind":"reviewer", "reviewerId":reviewer_id,
                "focusArea":focus_area, "status":"open", "findings":[],
                "writeupReceipts":[]
            }),
            false,
        )
    };
    findings::validate_artifact(&artifact)?;
    let artifact_complete = artifact["status"] == "complete";
    if !journal_was_missing {
        findings::validate_queue_with_artifact(
            &queue,
            false,
            Some((&artifact_path, &artifact)),
            clock,
        )?;
        findings::validate_queue_artifact(&queue, &artifact, &artifact_path)?;
    }
    if queue
        .get("failure")
        .is_some_and(|failure| !failure.is_null())
    {
        queue["failure"] = Value::Null;
    }
    if artifact_complete && !journal_was_missing {
        findings::validate_queue_with_artifact(
            &queue,
            true,
            Some((&artifact_path, &artifact)),
            clock,
        )?;
    }
    let item = if artifact_complete {
        None
    } else if queue["inProgress"].is_object() {
        Some(queue["inProgress"].clone())
    } else if let Some(item) = queue
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .and_then(|items| (!items.is_empty()).then(|| items.remove(0)))
    {
        queue["inProgress"] = item.clone();
        Some(item)
    } else {
        None
    };
    if !resumed_existing || (!artifact_complete && artifact["status"] == "open") {
        artifact["status"] = json!("open");
        artifact_transaction.write_bytes(powershell_json(&artifact)?.as_bytes())?;
    }
    findings::validate_queue_with_artifact(
        &queue,
        false,
        Some((&artifact_path, &artifact)),
        clock,
    )?;
    publish(&queue_transaction, &queue)?;
    let pending_writeup_count = array(queue.get("pendingWriteups"), "pendingWriteups")?
        .iter()
        .filter(|entry| entry["status"] == "pending")
        .count();
    let exhausted = item.is_none()
        && array(queue.get("items"), "items")?.is_empty()
        && queue.get("inProgress").is_some_and(Value::is_null);
    Ok(json!({
        "artifactPath": path_text(&artifact_path)?,
        "artifactStatus": artifact["status"],
        "findingCount": array(artifact.get("findings"), "findings")?.len(),
        "resumedExisting": resumed_existing,
        "queuePath": path_text(&queue_path)?,
        "groupCount": array(queue.get("assignedGroupIds"), "assignedGroupIds")?.len(),
        "fileCount": assigned_file_count(&queue, &inputs.groups)?,
        "completedGroupCount": array(queue.get("completedGroupIds"), "completedGroupIds")?.len(),
        "remainingCount": array(queue.get("items"), "items")?.len(),
        "pendingWriteupCount": pending_writeup_count,
        "snapshot": inputs.snapshot,
        "exhausted": exhausted,
        "item": item
    }))
}

/// Claims the next work item, replaying an unfinished private claim.
///
/// # Errors
///
/// Returns an error for missing, failed, or malformed queue state.
pub fn next(queue: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let path = full_path(queue)?;
    let transaction = FileTransaction::open(&path, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
    ensure_not_failed(&queue)?;
    if queue["kind"] == "fileGroups" && !queue["inProgress"].is_null() {
        return Ok(
            json!({"exhausted":false,"item":queue["inProgress"],"remainingCount":array(queue.get("items"), "items")?.len(),"snapshot":queue.get("snapshot")}),
        );
    }
    let items = queue["items"]
        .as_array_mut()
        .ok_or_else(|| invalid("Missing queue items"))?;
    if items.is_empty() {
        return Ok(json!({"exhausted":true, "item":null, "remainingCount":0}));
    }
    let item = items.remove(0);
    if queue["kind"] == "fileGroups" {
        queue["inProgress"] = item.clone();
    }
    publish(&transaction, &queue)?;
    Ok(
        json!({"exhausted":false,"item":item,"remainingCount":array(queue.get("items"), "items")?.len(),"snapshot":queue.get("snapshot")}),
    )
}

/// Records a failure without modifying claims, assessments, or findings.
///
/// # Errors
///
/// Returns an error for invalid state or an empty reason.
pub fn set_failure(queue: &Path, reason: &str, clock: &dyn Clock) -> Result<Value, AppError> {
    if reason.trim().is_empty() {
        return Err(invalid("Failure requires a reason"));
    }
    let path = full_path(queue)?;
    let transaction = FileTransaction::open(&path, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
    if queue["kind"] != "fileGroups" {
        return Err(invalid("Failure requires a private journal"));
    }
    if queue["failure"] != reason {
        queue["failure"] = json!(reason);
        publish(&transaction, &queue)?;
    }
    Ok(json!({"status":"Failed","queuePath":path_text(&path)?,"reason":reason}))
}

/// Completes a claimed group after its individual assessments were recorded.
///
/// # Errors
///
/// Returns an error when the claim or its assessments are incomplete.
pub fn complete_group(queue: &Path, group_id: &str, clock: &dyn Clock) -> Result<Value, AppError> {
    let path = full_path(queue)?;
    let transaction = FileTransaction::open(&path, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
    if queue["kind"] != "fileGroups" {
        return Err(invalid("Expected a file-group journal"));
    }
    ensure_not_failed(&queue)?;
    let completed = array(queue.get("completedGroupIds"), "completedGroupIds")?;
    let already = completed.iter().any(|id| id.as_str() == Some(group_id));
    if !already {
        let group = queue
            .get("inProgress")
            .ok_or_else(|| invalid("Missing claim"))?;
        if group.get("groupId").and_then(Value::as_str) != Some(group_id) {
            return Err(invalid("Group is not the current claim"));
        }
        assert_assessments(&queue, group)?;
        queue["completedGroupIds"]
            .as_array_mut()
            .ok_or_else(|| invalid("Missing completed groups"))?
            .push(json!(group_id));
        queue["inProgress"] = Value::Null;
        publish(&transaction, &queue)?;
    }
    Ok(
        json!({"groupId":group_id,"alreadyComplete":already,"completedGroupCount":array(queue.get("completedGroupIds"), "completedGroupIds")?.len(),"remainingCount":array(queue.get("items"), "items")?.len()}),
    )
}

/// Reads a strict assessment draft before recording it in the journal.
///
/// # Errors
///
/// Returns an error when the draft is missing, malformed, or cannot be recorded.
pub fn set_assessment_from_file(
    queue: &Path,
    inventory: &Path,
    groups: &Path,
    assessment_path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let text = read_text(assessment_path, clock)?;
    let assessment = parse_json(text.as_bytes())?;
    set_assessment(queue, inventory, groups, &assessment, clock)?;
    Ok(json!({
        "status": "Recorded",
        "path": assessment["path"],
        "disposition": assessment["disposition"]
    }))
}

/// Records or repairs an assessment without discarding the rest of the journal.
///
/// # Errors
///
/// Returns an error when the assignment, snapshot, or journal is invalid.
pub fn set_assessment(
    queue: &Path,
    inventory: &Path,
    groups: &Path,
    assessment: &Value,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let path = validate_assessment(assessment)?;
    let inputs = read_inputs(inventory, groups, clock)?;
    let group_id = nonblank(assessment.get("groupId"), "groupId")?;
    let group = find_group(&inputs.groups, group_id)?;
    if !group_contains(group, path)? {
        return Err(invalid("Assessment does not belong to its group"));
    }
    let transaction = FileTransaction::open(&full_path(queue)?, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
    if !queue.get("snapshot").is_none_or(Value::is_null) {
        assert_snapshot(queue.get("snapshot"), &inputs.snapshot)?;
    }
    if !array(queue.get("completedGroupIds"), "completedGroupIds")?
        .iter()
        .any(|id| id.as_str() == Some(group_id))
        && queue
            .get("inProgress")
            .and_then(|value| value.get("groupId"))
            .and_then(Value::as_str)
            != Some(group_id)
    {
        return Err(invalid("Assessment requires a claimed or completed group"));
    }
    let assessments = queue["assessments"]
        .as_array_mut()
        .ok_or_else(|| invalid("Missing assessments"))?;
    assessments.retain(|entry| entry["path"].as_str() != Some(path));
    assessments.push(assessment.clone());
    validate_coverage(&queue, &inputs.groups, true)?;
    publish(&transaction, &queue)?;
    Ok(Value::Null)
}

/// Reads a strict batch draft before committing its assessments and receipt.
///
/// # Errors
///
/// Returns an error when the draft is missing, malformed, or cannot be committed.
pub fn complete_batch_from_file(
    queue: &Path,
    inventory: &Path,
    groups: &Path,
    artifact: &Path,
    batch_path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let text = read_text(batch_path, clock)?;
    let batch = parse_json(text.as_bytes())?;
    complete_batch_with_options(
        queue, inventory, groups, artifact, &batch, false, false, clock,
    )
}

/// Reads a batch and applies optional journal/artifact transition batching.
///
/// # Errors
///
/// Returns an error when the request, queue, batch, or resulting transition is
/// invalid.
#[expect(
    clippy::too_many_arguments,
    reason = "The file-based entry point forwards the immutable inputs, batch, and two transition switches as one command"
)]
pub fn complete_batch_from_file_with_options(
    queue: &Path,
    inventory: &Path,
    groups: &Path,
    artifact: &Path,
    batch_path: &Path,
    claim_next: bool,
    complete_when_exhausted: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let text = read_text(batch_path, clock)?;
    let batch = parse_json(text.as_bytes())?;
    complete_batch_with_options(
        queue,
        inventory,
        groups,
        artifact,
        &batch,
        claim_next,
        complete_when_exhausted,
        clock,
    )
}

/// Binds completion to all assessments and durable finding history.
///
/// # Errors
///
/// Returns an error for stale snapshots, partial work, or conflicting retries.
pub fn complete_batch(
    queue: &Path,
    inventory: &Path,
    groups: &Path,
    artifact: &Path,
    batch: &Value,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    complete_batch_with_options(
        queue, inventory, groups, artifact, batch, false, false, clock,
    )
}

/// Commits a batch and optionally advances and seals under retained locks.
///
/// # Errors
///
/// Returns an error for stale snapshots, partial work, conflicting retries, or
/// an invalid automatic completion.
#[expect(
    clippy::too_many_arguments,
    reason = "The operation binds immutable inputs, both mutable artifacts, and explicit transition options"
)]
pub fn complete_batch_with_options(
    queue: &Path,
    inventory: &Path,
    groups: &Path,
    artifact: &Path,
    batch: &Value,
    claim_next: bool,
    complete_when_exhausted: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if complete_when_exhausted && !claim_next {
        return Err(invalid("--complete-when-exhausted requires --claim-next"));
    }
    let batch = object(
        batch,
        &[
            "schemaVersion",
            "snapshot",
            "groupId",
            "assessments",
            "findingIds",
            "pendingFindings",
        ],
    )?;
    if batch.get("schemaVersion") != Some(&json!(2)) {
        return Err(invalid("Invalid batch schema"));
    }
    let group_id = nonblank(batch.get("groupId"), "groupId")?;
    if !valid_id(group_id) {
        return Err(invalid("Invalid group identifier"));
    }
    let batch_assessments = array(batch.get("assessments"), "assessments")?;
    let finding_ids = array(batch.get("findingIds"), "findingIds")?;
    let pending_findings = pending_assessments(batch.get("pendingFindings"))?;
    let mut unique_ids = HashSet::new();
    for id in finding_ids {
        let id = nonblank(Some(id), "findingId")?;
        if !unique_ids.insert(id) {
            return Err(invalid("Duplicate finding identifier"));
        }
    }
    let inputs = read_inputs(inventory, groups, clock)?;
    assert_snapshot(batch.get("snapshot"), &inputs.snapshot)?;
    let group = find_group(&inputs.groups, group_id)?;
    let artifact_path_buf = full_path(artifact)?;
    let queue_path = full_path(queue)?;
    if same_lock(&artifact_path_buf, &queue_path) {
        return Err(invalid("Artifact and journal paths must differ"));
    }
    // Finding writes take the same artifact-before-journal lock order.
    let artifact_transaction = FileTransaction::open(&artifact_path_buf, clock)?;
    let artifact_bytes = artifact_transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Finding artifact is missing"))?;
    let artifact_value = parse_json(decode_text(&artifact_bytes)?.as_bytes())?;
    findings::validate_artifact(&artifact_value)?;
    assert_findings(&artifact_value, finding_ids)?;
    let transaction = FileTransaction::open(&queue_path, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
    ensure_not_failed(&queue)?;
    assert_snapshot(queue.get("snapshot"), &inputs.snapshot)?;
    validate_coverage(&queue, &inputs.groups, false)?;
    let already = array(queue.get("completedGroupIds"), "completedGroupIds")?
        .iter()
        .any(|id| id.as_str() == Some(group_id));
    if !already
        && queue
            .get("inProgress")
            .and_then(|group| group.get("groupId"))
            .and_then(Value::as_str)
            != Some(group_id)
    {
        return Err(invalid("Batch requires the current claimed group"));
    }
    let mut records: HashMap<String, Value> = HashMap::new();
    for entry in array(queue.get("assessments"), "assessments")? {
        if entry["groupId"] == group_id {
            records.insert(
                nonblank(entry.get("path"), "path")?.to_owned(),
                entry.clone(),
            );
        }
    }
    let artifact_path = path_text(&artifact_path_buf)?;
    let previous = if already {
        Some(batch_hash(
            group,
            &records,
            artifact_path,
            finding_ids,
            &pending_findings,
        )?)
    } else {
        None
    };
    let mut seen = HashSet::new();
    for entry in batch_assessments {
        let path = validate_assessment(entry)?;
        if entry["groupId"] != group_id || !group_contains(group, path)? || !seen.insert(path) {
            return Err(invalid(
                "Batch assessments must name distinct files in the group",
            ));
        }
        if !already && records.contains_key(path) {
            return Err(invalid("Assessment already persisted; use per-file repair"));
        }
        records.insert(path.to_owned(), entry.clone());
    }
    let hash = batch_hash(
        group,
        &records,
        artifact_path,
        finding_ids,
        &pending_findings,
    )?;
    let writeup_ids = if already {
        let receipts = array(queue.get("batchReceipts"), "batchReceipts")?;
        let existing = receipts
            .iter()
            .find(|receipt| receipt["groupId"] == group_id)
            .ok_or_else(|| invalid("Completed group has no batch receipt"))?;
        if existing["sha256"] != hash
            || existing["artifactPath"] != artifact_path
            || previous.as_deref() != Some(hash.as_str())
        {
            return Err(invalid("Conflicting batch retry"));
        }
        array(existing.get("writeupIds"), "writeupIds")?
            .iter()
            .map(|id| nonblank(Some(id), "writeupId").map(str::to_owned))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        allocate_writeup_ids(&artifact_value, &queue, pending_findings.len())?
    };
    if already {
        let matching = array(queue.get("batchReceipts"), "batchReceipts")?
            .iter()
            .filter(|receipt| receipt["groupId"] == group_id)
            .count();
        if matching != 1 {
            return Err(invalid("Conflicting batch retry"));
        }
    } else {
        let assessments = queue["assessments"]
            .as_array_mut()
            .ok_or_else(|| invalid("Missing assessments"))?;
        assessments.retain(|assessment| assessment["groupId"] != group_id);
        for file in array(group.get("files"), "files")? {
            let path = nonblank(file.get("path"), "path")?;
            assessments.push(
                records
                    .get(path)
                    .ok_or_else(|| invalid("Partial assessment batch"))?
                    .clone(),
            );
        }
        queue["completedGroupIds"]
            .as_array_mut()
            .ok_or_else(|| invalid("Missing completed groups"))?
            .push(json!(group_id));
        queue["inProgress"] = Value::Null;
        queue
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid journal"))?
            .entry("batchReceipts")
            .or_insert_with(|| json!([]));
        queue["batchReceipts"].as_array_mut().ok_or_else(|| invalid("Missing receipts"))?.push(json!({"groupId":group_id,"sha256":hash,"artifactPath":artifact_path,"findingIds":finding_ids}));
        let receipt = queue["batchReceipts"]
            .as_array_mut()
            .ok_or_else(|| invalid("Missing receipts"))?
            .last_mut()
            .ok_or_else(|| invalid("Missing batch receipt"))?;
        receipt["writeupIds"] = json!(writeup_ids);
        let pending = queue
            .get_mut("pendingWriteups")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("Missing pending writeups"))?;
        for (assessment, writeup_id) in pending_findings.iter().zip(&writeup_ids) {
            pending.push(json!({
                "writeupId": writeup_id,
                "groupId": group_id,
                "assessment": assessment,
                "status": "pending",
                "findingId": null
            }));
        }
        findings::validate_queue_with_artifact(
            &queue,
            false,
            Some((&artifact_path_buf, &artifact_value)),
            clock,
        )?;
    }
    let next = if claim_next {
        Some(claim_next_locked(&mut queue)?)
    } else {
        None
    };
    if !already || claim_next {
        publish(&transaction, &queue)?;
    }
    let exhausted = array(queue.get("items"), "items")?.is_empty()
        && queue.get("inProgress").is_some_and(Value::is_null);
    let has_pending = array(queue.get("pendingWriteups"), "pendingWriteups")?
        .iter()
        .any(|entry| entry["status"] == "pending");
    let artifact_completed = if complete_when_exhausted && exhausted && !has_pending {
        findings::complete_locked(
            &artifact_path_buf,
            &artifact_transaction,
            artifact_value,
            &queue,
            clock,
        )?;
        true
    } else {
        artifact_value["status"] == "complete"
    };
    let mut result = json!({
        "groupId":group_id,
        "alreadyComplete":already,
        "assessmentCount":records.len(),
        "remainingCount":array(queue.get("items"), "items")?.len(),
        "writeupIds":writeup_ids,
        "artifactCompleted":artifact_completed
    });
    if let Some(next) = next {
        result["next"] = next;
    }
    Ok(result)
}

/// Lists compact metadata for all durable reviewer writeups.
///
/// # Errors
///
/// Returns an error for a missing or malformed queue.
pub fn list_pending_writeups(
    queue: &Path,
    after: usize,
    limit: usize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let path = full_path(queue)?;
    let transaction = FileTransaction::open(&path, clock)?;
    let queue = read_queue(&transaction, clock)?;
    let entries = array(queue.get("pendingWriteups"), "pendingWriteups")?;
    let pending_count = entries
        .iter()
        .filter(|entry| entry["status"] == "pending")
        .count();
    let materialized_count = entries
        .iter()
        .filter(|entry| entry["status"] == "materialized")
        .count();
    let mut items = Vec::new();
    let effective_limit = limit.max(1);
    for entry in entries.iter().skip(after).take(effective_limit) {
        let item = json!({
            "writeupId":entry["writeupId"],
            "groupId":entry["groupId"],
            "status":entry["status"],
            "findingId":entry["findingId"]
        });
        items.push(item);
        let complete = after.saturating_add(items.len()) >= entries.len();
        let page = json!({
            "queuePath":path_text(&path)?,
            "pendingCount":pending_count,
            "materializedCount":materialized_count,
            "items":&items,
            "nextAfter": if complete { None } else { Some(after.saturating_add(items.len())) },
            "complete": complete
        });
        if items.len() > 1
            && serde_json::to_vec(&page)?.len().saturating_add(1) > DEFAULT_OUTPUT_BUDGET_BYTES
        {
            items.pop();
            break;
        }
    }
    let next_after = after.saturating_add(items.len());
    let complete = next_after >= entries.len();
    Ok(json!({
        "queuePath":path_text(&path)?,
        "pendingCount":pending_count,
        "materializedCount":materialized_count,
        "items":items,
        "nextAfter": if complete { None } else { Some(next_after) },
        "complete":complete
    }))
}

/// Returns the complete immutable assessment for one pending writeup.
///
/// # Errors
///
/// Returns an error for a malformed journal or unknown writeup.
pub fn get_pending_writeup(
    queue: &Path,
    writeup_id: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let transaction = FileTransaction::open(&full_path(queue)?, clock)?;
    let queue = read_queue(&transaction, clock)?;
    let entry = array(queue.get("pendingWriteups"), "pendingWriteups")?
        .iter()
        .find(|entry| entry["writeupId"] == writeup_id)
        .ok_or_else(|| invalid("Pending writeup does not exist"))?;
    Ok(json!({
        "writeupId":entry["writeupId"],
        "groupId":entry["groupId"],
        "status":entry["status"],
        "findingId":entry["findingId"],
        "assessment":entry["assessment"]
    }))
}

/// Adds repair prose or clarifies an existing unmaterialized writeup.
///
/// # Errors
///
/// Returns an error for invalid assessment text, group ownership, sealed
/// materialization, or conflicting retry state.
pub fn enqueue_writeup(
    queue: &Path,
    artifact: &Path,
    group_id: &str,
    assessment_path: &Path,
    writeup_id: Option<&str>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if !valid_id(group_id) {
        return Err(invalid("Invalid group identifier"));
    }
    let assessment = read_text(assessment_path, clock)?;
    if assessment.trim().is_empty() {
        return Err(invalid("Writeup assessment cannot be blank"));
    }
    let artifact_path = full_path(artifact)?;
    let queue_path = full_path(queue)?;
    if same_lock(&artifact_path, &queue_path) {
        return Err(invalid("Artifact and journal paths must differ"));
    }
    // Repair transitions use the same artifact-before-journal lock order as
    // initialization, completion, and writeup materialization.
    let artifact_transaction = FileTransaction::open(&artifact_path, clock)?;
    let artifact_bytes = artifact_transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Finding artifact is missing"))?;
    let mut artifact_value = parse_json(decode_text(&artifact_bytes)?.as_bytes())?;
    findings::validate_artifact(&artifact_value)?;
    let queue_transaction = FileTransaction::open(&queue_path, clock)?;
    let mut queue = read_queue(&queue_transaction, clock)?;
    ensure_not_failed(&queue)?;
    if !array(queue.get("completedGroupIds"), "completedGroupIds")?
        .iter()
        .any(|id| id == group_id)
    {
        return Err(invalid("Repair requires a completed group"));
    }
    if let Some(receipt) = array(queue.get("batchReceipts"), "batchReceipts")?
        .iter()
        .find(|receipt| receipt["groupId"] == group_id)
        && receipt["artifactPath"] != path_text(&artifact_path)?
    {
        return Err(invalid("Group belongs to another finding artifact"));
    }

    let (selected, changed_artifact) = if let Some(writeup_id) = writeup_id {
        let entry = array(queue.get("pendingWriteups"), "pendingWriteups")?
            .iter()
            .find(|entry| entry["writeupId"] == writeup_id)
            .ok_or_else(|| invalid("Pending writeup does not exist"))?;
        if entry["groupId"] != group_id {
            return Err(invalid("Pending writeup belongs to another group"));
        }
        if entry["status"] != "pending" {
            return Err(invalid("Materialized writeup cannot be clarified"));
        }
        if let Some(receipt) = array(artifact_value.get("writeupReceipts"), "writeupReceipts")?
            .iter()
            .find(|receipt| receipt["writeupId"] == writeup_id)
        {
            let finding_id = nonblank(receipt.get("findingId"), "findingId")?;
            queue
                .get_mut("pendingWriteups")
                .and_then(Value::as_array_mut)
                .and_then(|entries| {
                    entries
                        .iter_mut()
                        .find(|entry| entry["writeupId"] == writeup_id)
                })
                .ok_or_else(|| invalid("Pending writeup does not exist"))?
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid pending writeup"))?
                .extend([
                    ("status".to_owned(), json!("materialized")),
                    ("findingId".to_owned(), json!(finding_id)),
                ]);
            findings::validate_queue_with_artifact(
                &queue,
                false,
                Some((&artifact_path, &artifact_value)),
                clock,
            )?;
            findings::validate_queue_artifact(&queue, &artifact_value, &artifact_path)?;
            publish(&queue_transaction, &queue)?;
            return Err(invalid(
                "Writeup is already committed and cannot be clarified",
            ));
        }
        let entry = queue
            .get_mut("pendingWriteups")
            .and_then(Value::as_array_mut)
            .and_then(|entries| {
                entries
                    .iter_mut()
                    .find(|entry| entry["writeupId"] == writeup_id)
            })
            .ok_or_else(|| invalid("Pending writeup does not exist"))?;
        if entry["assessment"] != assessment {
            entry["assessment"] = json!(assessment);
        }
        (entry.clone(), false)
    } else {
        let repair_ids = array(queue.get("repairWriteupIds"), "repairWriteupIds")?;
        let assessment_sha256 = bytes_hash(assessment.as_bytes());
        if let Some(existing) = array(queue.get("pendingWriteups"), "pendingWriteups")?
            .iter()
            .find(|entry| {
                repair_ids.iter().any(|id| id == &entry["writeupId"])
                    && entry["groupId"] == group_id
                    && entry["originalAssessmentSha256"] == assessment_sha256
            })
        {
            (existing.clone(), false)
        } else {
            let writeup_ids = allocate_writeup_ids(&artifact_value, &queue, 1)?;
            let [writeup_id] = writeup_ids.as_slice() else {
                return Err(invalid("Writeup allocation produced an invalid result"));
            };
            let entry = json!({
                "writeupId":writeup_id,
                "groupId":group_id,
                "assessment":assessment,
                "status":"pending",
                "findingId":null,
                "originalAssessmentSha256":assessment_sha256
            });
            queue
                .get_mut("pendingWriteups")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| invalid("Missing pending writeups"))?
                .push(entry.clone());
            queue
                .get_mut("repairWriteupIds")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| invalid("Missing repair writeup identifiers"))?
                .push(json!(writeup_id));
            let reopen = artifact_value["status"] == "complete";
            if reopen {
                artifact_value["status"] = json!("open");
            }

            (entry, reopen)
        }
    };
    if changed_artifact {
        artifact_transaction.write_bytes(powershell_json(&artifact_value)?.as_bytes())?;
    }
    findings::validate_queue_with_artifact(
        &queue,
        false,
        Some((&artifact_path, &artifact_value)),
        clock,
    )?;
    publish(&queue_transaction, &queue)?;
    Ok(json!({
        "writeupId":selected["writeupId"],
        "groupId":selected["groupId"],
        "status":selected["status"],
        "findingId":selected["findingId"]
    }))
}

/// Validates ordered free-form finding assessments without materialization data.
fn pending_assessments(value: Option<&Value>) -> Result<Vec<&str>, AppError> {
    array(value, "pendingFindings")?
        .iter()
        .map(|entry| {
            let entry = object(entry, &["assessment"])?;
            nonblank(entry.get("assessment"), "pending assessment")
        })
        .collect()
}

/// Allocates deterministic writeup ordinals only for a new batch receipt.
fn allocate_writeup_ids(
    artifact: &Value,
    queue: &Value,
    count: usize,
) -> Result<Vec<String>, AppError> {
    let reviewer = nonblank(artifact.get("reviewerId"), "reviewerId")?;
    let prefix = format!("{reviewer}-W");
    let highest = array(queue.get("pendingWriteups"), "pendingWriteups")?
        .iter()
        .filter_map(|entry| entry.get("writeupId").and_then(Value::as_str))
        .filter_map(|id| id.strip_prefix(&prefix))
        .filter_map(|ordinal| ordinal.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    (1..=count)
        .map(|offset| {
            let ordinal = highest
                .checked_add(offset as u64)
                .ok_or_else(|| invalid("Writeup identifier space exhausted"))?;
            Ok(format!("{prefix}{ordinal}"))
        })
        .collect()
}

/// Claims one live group inside a queue transaction without skipping a claim.
fn claim_next_locked(queue: &mut Value) -> Result<Value, AppError> {
    ensure_not_failed(queue)?;
    if queue["inProgress"].is_object() {
        return Ok(json!({
            "exhausted":false,
            "item":queue["inProgress"],
            "remainingCount":array(queue.get("items"), "items")?.len(),
            "snapshot":queue.get("snapshot")
        }));
    }
    let items = queue
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("Missing queue items"))?;
    if items.is_empty() {
        return Ok(json!({
            "exhausted":true,
            "item":null,
            "remainingCount":0,
            "snapshot":queue.get("snapshot")
        }));
    }
    let item = items.remove(0);
    let remaining_count = items.len();
    queue["inProgress"] = item.clone();
    Ok(json!({
        "exhausted":false,
        "item":item,
        "remainingCount":remaining_count,
        "snapshot":queue.get("snapshot")
    }))
}

/// Validates persisted active and removed finding identifiers for a receipt.
fn assert_findings(artifact: &Value, ids: &[Value]) -> Result<(), AppError> {
    if artifact["kind"] != "reviewer" {
        return Err(invalid("Batch requires a reviewer artifact"));
    }
    let mut persisted = HashSet::new();
    for finding in array(artifact.get("findings"), "findings")? {
        let id = nonblank(finding.get("id"), "finding id")?;
        if !persisted.insert(id) {
            return Err(invalid("Duplicate persisted finding identifier"));
        }
    }
    if let Some(removed) = artifact.get("removed") {
        for entry in array(Some(removed), "removed")? {
            let id = nonblank(
                entry.get("finding").and_then(|finding| finding.get("id")),
                "finding id",
            )?;
            if !persisted.insert(id) {
                return Err(invalid("Duplicate persisted finding identifier"));
            }
        }
    }
    for id in ids {
        if !persisted.contains(nonblank(Some(id), "findingId")?) {
            return Err(invalid("Receipt names an unpersisted finding"));
        }
    }
    Ok(())
}

/// Applies the assessment schema at both draft and journal boundaries.
pub(crate) fn validate_assessment(value: &Value) -> Result<&str, AppError> {
    let fields = value
        .as_object()
        .ok_or_else(|| invalid("Expected an assessment object"))?;
    if let Some(key) = fields
        .keys()
        .find(|key| !["groupId", "path", "disposition", "scope", "reason"].contains(&key.as_str()))
    {
        return Err(invalid(&format!("Unexpected assessment property '{key}'")));
    }
    if !valid_id(assessment_text(fields.get("groupId"), "groupId")?) {
        return Err(invalid("Invalid group identifier"));
    }
    let path = assessment_text(fields.get("path"), "path")?;
    if !Path::new(path).is_absolute() {
        return Err(invalid("Expected absolute path"));
    }
    let disposition = assessment_text(fields.get("disposition"), "disposition")?;
    let scope = fields
        .get("scope")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Invalid assessment scope"))?;
    let reason = fields
        .get("reason")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Invalid assessment reason"))?;
    match disposition {
        "reviewed" => Ok(path),
        "excluded" if !scope.trim().is_empty() && !reason.trim().is_empty() => Ok(path),
        "excluded" => Err(invalid("Excluded assessment requires scope and reason")),
        _ => Err(invalid("Invalid assessment disposition")),
    }
}

/// Names required assessment text when a field is missing or blank.
fn assessment_text<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a str, AppError> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| invalid(&format!("Expected non-empty string '{name}'")))
}

/// Confirms every original group remains represented without changed file metadata.
fn validate_coverage(
    queue: &Value,
    groups: &Value,
    allow_incomplete: bool,
) -> Result<(), AppError> {
    let group_index = index_groups(groups)?;
    validate_coverage_with_index(queue, &group_index, allow_incomplete)
}

/// Builds the stable identifier lookup shared across shard coverage checks.
fn index_groups(groups: &Value) -> Result<HashMap<&str, &Value>, AppError> {
    Ok(array(Some(groups), "groups")?
        .iter()
        .map(|group| (group["groupId"].as_str().unwrap_or_default(), group))
        .collect())
}

/// Validates journal coverage through a pre-built immutable group index.
fn validate_coverage_with_index(
    queue: &Value,
    all_groups: &HashMap<&str, &Value>,
    allow_incomplete: bool,
) -> Result<(), AppError> {
    if queue.get("kind") != Some(&json!("fileGroups")) {
        return Err(invalid("Expected file-group journal"));
    }
    let mut assigned = HashSet::new();
    for id in array(queue.get("assignedGroupIds"), "assignedGroupIds")? {
        let id = nonblank(Some(id), "assigned group")?;
        if !assigned.insert(id) || !all_groups.contains_key(id) {
            return Err(invalid("Invalid or duplicate assigned group"));
        }
    }
    if assigned.is_empty() {
        return Err(invalid("Journal requires assigned groups"));
    }
    let mut ids = HashSet::new();
    for id in array(queue.get("completedGroupIds"), "completedGroupIds")? {
        let id = nonblank(Some(id), "completed group")?;
        if !ids.insert(id) || !assigned.contains(id) {
            return Err(invalid("Invalid completed group"));
        }
    }
    for group in array(queue.get("items"), "items")?
        .iter()
        .chain(queue.get("inProgress").filter(|item| !item.is_null()))
    {
        let id = nonblank(group.get("groupId"), "groupId")?;
        if !ids.insert(id)
            || all_groups
                .get(id)
                .filter(|_| assigned.contains(id))
                .is_none_or(|original| original.get("files") != group.get("files"))
        {
            return Err(invalid("Journal changed or duplicated an assigned group"));
        }
    }
    if ids.len() != assigned.len() {
        return Err(invalid("Journal omits assigned groups"));
    }
    for assessment in array(queue.get("assessments"), "assessments")? {
        let id = nonblank(assessment.get("groupId"), "groupId")?;
        let path = nonblank(assessment.get("path"), "path")?;
        if !group_contains(
            all_groups
                .get(id)
                .filter(|_| assigned.contains(id))
                .ok_or_else(|| invalid("Assessment names unknown group"))?,
            path,
        )? {
            return Err(invalid("Assessment names a file outside its group"));
        }
    }
    if !allow_incomplete {
        for id in array(queue.get("completedGroupIds"), "completedGroupIds")? {
            let id = nonblank(Some(id), "completed group")?;
            assert_assessments(
                queue,
                all_groups
                    .get(id)
                    .filter(|_| assigned.contains(id))
                    .ok_or_else(|| invalid("Unknown group"))?,
            )?;
        }
    }
    Ok(())
}

/// Requires an assessment for every file before a group becomes complete.
fn assert_assessments(queue: &Value, group: &Value) -> Result<(), AppError> {
    let group_id = nonblank(group.get("groupId"), "groupId")?;
    let paths: HashSet<_> = array(queue.get("assessments"), "assessments")?
        .iter()
        .filter(|entry| entry["groupId"] == group_id)
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    for file in array(group.get("files"), "files")? {
        if !paths.contains(nonblank(file.get("path"), "path")?) {
            return Err(invalid("Group lacks an assessment"));
        }
    }
    Ok(())
}

/// Returns group identifiers in the immutable inventory's established order.
fn group_ids(groups: &Value) -> Result<Vec<Value>, AppError> {
    array(Some(groups), "groups")?
        .iter()
        .map(|group| {
            group
                .get("groupId")
                .cloned()
                .ok_or_else(|| invalid("Group lacks an identifier"))
        })
        .collect()
}

/// Counts files belonging to the journal's exact assigned-group subset.
fn assigned_file_count(queue: &Value, groups: &Value) -> Result<usize, AppError> {
    let assigned: HashSet<_> = array(queue.get("assignedGroupIds"), "assignedGroupIds")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    array(Some(groups), "groups")?
        .iter()
        .filter(|group| {
            group["groupId"]
                .as_str()
                .is_some_and(|id| assigned.contains(id))
        })
        .try_fold(0_usize, |count, group| {
            Ok(count + array(group.get("files"), "files")?.len())
        })
}

/// Selects an immutable group by identifier.
fn find_group<'a>(groups: &'a Value, id: &str) -> Result<&'a Value, AppError> {
    array(Some(groups), "groups")?
        .iter()
        .find(|group| group["groupId"] == id)
        .ok_or_else(|| invalid("Unknown group"))
}

/// Checks assignment using ordinal path spelling.
fn group_contains(group: &Value, path: &str) -> Result<bool, AppError> {
    Ok(array(group.get("files"), "files")?
        .iter()
        .any(|file| file["path"] == path))
}

/// Rejects stale snapshots rather than reinitializing a journal.
fn assert_snapshot(expected: Option<&Value>, actual: &Value) -> Result<(), AppError> {
    if expected != Some(actual) {
        return Err(invalid("Stale or missing review snapshot"));
    }
    Ok(())
}

/// Ensures a recorded failure blocks progress until explicit resume.
fn ensure_not_failed(queue: &Value) -> Result<(), AppError> {
    if queue
        .get("failure")
        .is_some_and(|failure| !failure.is_null())
    {
        return Err(invalid("Failed reviewer requires explicit resume"));
    }
    Ok(())
}

/// Reads and validates either supported queue without treating missing data as exhaustion.
fn read_queue(transaction: &FileTransaction<'_>, clock: &dyn Clock) -> Result<Value, AppError> {
    let bytes = transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Review queue is missing"))?;
    let queue = parse_json(decode_text(&bytes)?.as_bytes())?;
    match queue.get("kind").and_then(Value::as_str) {
        Some("fileGroups") => findings::validate_queue(&queue, false, clock)?,
        Some("focusAreas") if queue.get("schemaVersion") == Some(&json!(1)) => {
            for item in array(queue.get("items"), "items")? {
                if !item.is_object() {
                    return Err(invalid("Queue item must be an object"));
                }
            }
        }
        _ => return Err(invalid("Invalid review queue")),
    }
    Ok(queue)
}

/// Hashes canonical assessment order using PowerShell's indented JSON form.
fn batch_hash(
    group: &Value,
    records: &HashMap<String, Value>,
    artifact: &str,
    ids: &[Value],
    pending_findings: &[&str],
) -> Result<String, AppError> {
    let mut assessments = Vec::new();
    for file in array(group.get("files"), "files")? {
        let path = nonblank(file.get("path"), "path")?;
        let record = records
            .get(path)
            .ok_or_else(|| invalid("Partial assessment batch"))?;
        assessments.push(json!({"groupId":record["groupId"],"path":record["path"],"disposition":record["disposition"],"scope":record["scope"],"reason":record["reason"]}));
    }
    let mut ids: Vec<_> = ids
        .iter()
        .map(|id| nonblank(Some(id), "findingId"))
        .collect::<Result<_, _>>()?;
    ids.sort_unstable_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    let value = json!({
        "assessments":assessments,
        "artifactPath":artifact,
        "findingIds":ids,
        "pendingFindings":pending_findings
    });
    let compact = powershell_json(&value)?;
    Ok(bytes_hash(pretty_json(&compact).as_bytes()))
}

/// Adds PowerShell indentation to already serialized JSON without changing its strings.
fn pretty_json(compact: &str) -> String {
    let mut output = String::new();
    let mut depth = 0_usize;
    let mut quoted = false;
    let mut escape = false;
    let mut chars = compact.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            output.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                quoted = false;
            }
            continue;
        }
        match ch {
            '"' => {
                quoted = true;
                output.push(ch);
            }
            '{' | '[' => {
                output.push(ch);
                depth += 1;
                if !matches!(chars.peek(), Some('}' | ']')) {
                    output.push('\n');
                    output.push_str(&"  ".repeat(depth));
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                if !matches!(output.chars().last(), Some('{' | '[')) {
                    output.push('\n');
                    output.push_str(&"  ".repeat(depth));
                }
                output.push(ch);
            }
            ',' => {
                output.push(ch);
                output.push('\n');
                output.push_str(&"  ".repeat(depth));
            }
            ':' => {
                output.push_str(": ");
            }
            _ => output.push(ch),
        }
    }
    output
}

/// Publishes complete JSON through the transaction's atomic replacement.
fn publish(transaction: &FileTransaction<'_>, value: &Value) -> Result<(), AppError> {
    transaction.write_bytes(powershell_json(value)?.as_bytes())
}

/// Reads complete workflow text using byte-order-mark-aware decoding.
fn read_text(path: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("Required input is missing"))?;
    decode_text(&bytes)
}

/// Requires an object and rejects properties outside its schema.
fn object<'a>(value: &'a Value, fields: &[&str]) -> Result<&'a Map<String, Value>, AppError> {
    let value = value
        .as_object()
        .ok_or_else(|| invalid("Expected an object"))?;
    allowed_fields(value, fields)?;
    Ok(value)
}

/// Requires an array instead of coercing missing data into an empty collection.
fn array<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a Vec<Value>, AppError> {
    value
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(&format!("Expected {name} array")))
}

/// Resolves a path without requiring the final entry to exist.
fn full_path(path: &Path) -> Result<PathBuf, AppError> {
    let path = std::path::absolute(path)
        .map_err(|error| caused_by(ss_ai_runtime::ErrorKind::Io, "Cannot resolve path", error))?;
    Ok(normalize_path(&path))
}

/// Normalizes dot components without changing filesystem case or resolving links.
fn normalize_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            _ => result.push(component.as_os_str()),
        }
    }
    result
}

/// Compares publication targets through filesystem identity without creating them.
fn manifest_path_identity(path: &Path) -> Result<ManifestPathIdentity, AppError> {
    match existing_manifest_path_identity(path) {
        Ok(identity) => return Ok(ManifestPathIdentity::Existing(identity)),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            return Err(caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect reviewer assignment path",
                error,
            )
            .into());
        }
    }

    let mut ancestor = path.to_path_buf();
    let mut missing = Vec::new();
    loop {
        let Some(name) = ancestor.file_name() else {
            return Err(invalid("Reviewer assignment path requires a filename"));
        };
        missing.push(name.to_owned());
        let Some(parent) = ancestor.parent() else {
            return Err(invalid("Reviewer assignment path has no existing ancestor"));
        };
        ancestor = parent.to_path_buf();
        if ancestor.try_exists().map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect reviewer assignment path ancestor",
                error,
            )
        })? {
            break;
        }
    }
    let mut resolved = fs::canonicalize(&ancestor).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve reviewer assignment path",
            error,
        )
    })?;
    let case_insensitive = directory_case_insensitive(&resolved);
    for component in missing.into_iter().rev() {
        let component = if case_insensitive {
            OsString::from(component.to_string_lossy().to_lowercase())
        } else {
            component
        };
        resolved.push(component);
    }
    Ok(ManifestPathIdentity::Missing(resolved))
}

/// Adds a publication identity only when it is distinct from prior assignments.
fn insert_manifest_path_identity(
    assigned: &mut HashSet<ManifestPathIdentity>,
    path: &Path,
) -> Result<bool, AppError> {
    let identity = manifest_path_identity(path)?;
    Ok(assigned.insert(identity))
}

/// Captures file identity and immediately releases every associated resource.
#[cfg(unix)]
fn existing_manifest_path_identity(
    path: &Path,
) -> Result<ExistingManifestPathIdentity, std::io::Error> {
    use std::os::unix::fs::MetadataExt;

    let metadata = fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

/// Captures the Windows volume and file index exposed by the opened handle.
#[cfg(windows)]
fn existing_manifest_path_identity(
    path: &Path,
) -> Result<ExistingManifestPathIdentity, std::io::Error> {
    let file = File::open(path)?;
    let mut information = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: The file remains open for the call, and the output pointer addresses
    // enough writable memory for the complete FILE_INFORMATION structure.
    let result =
        unsafe { GetFileInformationByHandle(file.as_raw_handle(), information.as_mut_ptr()) };
    if result == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Drop the filesystem handle before retaining only its comparable identity.
    drop(file);
    // SAFETY: A successful GetFileInformationByHandle call initializes the structure.
    let information = unsafe { information.assume_init() };
    Ok((
        information.dwVolumeSerialNumber,
        information.nFileIndexHigh,
        information.nFileIndexLow,
    ))
}

/// Canonicalizes an existing path into a comparable filesystem spelling.
#[cfg(not(any(unix, windows)))]
fn existing_manifest_path_identity(
    path: &Path,
) -> Result<ExistingManifestPathIdentity, std::io::Error> {
    fs::canonicalize(path)
}

/// Probes a directory only through entries inside it.
fn directory_case_insensitive(path: &Path) -> bool {
    if !path.is_dir() {
        return true;
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            if let Some(result) = probe_case_path(path, &entry.file_name()) {
                return result;
            }
        }
    }
    // Without a positive case-sensitivity probe, folding unpublished names prevents
    // case aliases from bypassing manifest assignment uniqueness.
    true
}

/// Returns `None` when a path cannot prove its directory's case behavior.
fn probe_case_path(parent: &Path, name: &OsStr) -> Option<bool> {
    let name = name.to_str()?;
    let (index, character) = name
        .char_indices()
        .find(|(_, character)| character.is_ascii_alphabetic())?;
    let alternate = if character.is_ascii_lowercase() {
        character.to_ascii_uppercase()
    } else {
        character.to_ascii_lowercase()
    };
    let mut alternate_name = name.to_owned();
    alternate_name.replace_range(index..=index, &alternate.to_string());
    let original = existing_manifest_path_identity(&parent.join(name)).ok()?;
    match existing_manifest_path_identity(&parent.join(alternate_name)) {
        Ok(alternate) => Some(original == alternate),
        Err(error) if error.kind() == ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// Keeps non-Unicode paths out of JSON records.
fn path_text(path: &Path) -> Result<&str, AppError> {
    path.to_str().ok_or_else(|| invalid("Path is not Unicode"))
}

/// Reads the complete manifest before another operation relies on its assignments.
pub(crate) fn read_manifest(path: &Path, clock: &dyn Clock) -> Result<ValidatedManifest, AppError> {
    let manifest = read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Review-work manifest is missing",
        )
    })?;
    let manifest = decode_text(&manifest)?;
    let manifest = parse_json(manifest.as_bytes())?;
    if manifest.get("schemaVersion") != Some(&json!(2)) {
        return Err(invalid("Invalid manifest schema version"));
    }
    let inputs = read_inputs(
        Path::new(nonblank(manifest.get("inventoryPath"), "inventoryPath")?),
        Path::new(nonblank(manifest.get("fileGroupsPath"), "fileGroupsPath")?),
        clock,
    )?;
    validate_manifest(&manifest, &inputs.groups)?;
    Ok(ValidatedManifest(manifest))
}

/// Applies the manifest schema and assignment uniqueness checks.
fn validate_manifest(manifest: &Value, groups: &Value) -> Result<(), AppError> {
    let object = manifest
        .as_object()
        .ok_or_else(|| invalid("Manifest must be an object"))?;
    allowed_fields(
        object,
        &[
            "schemaVersion",
            "inventoryPath",
            "fileGroupsPath",
            "focusAreaQueuePath",
            "reviewers",
            "repositoryRoot",
            "snapshot",
        ],
    )?;
    if object.get("schemaVersion") != Some(&json!(2)) {
        return Err(invalid("Invalid manifest schema version"));
    }
    for field in ["inventoryPath", "fileGroupsPath", "focusAreaQueuePath"] {
        absolute_path(object.get(field), field)?;
    }
    let has_snapshot = object.contains_key("snapshot");
    if has_snapshot != object.contains_key("repositoryRoot") {
        return Err(invalid("Manifest snapshot requires repositoryRoot"));
    }
    if has_snapshot {
        nonblank(object.get("repositoryRoot"), "repositoryRoot")?;
        validate_snapshot(object.get("snapshot"))?;
    }
    let reviewers = object
        .get("reviewers")
        .and_then(Value::as_array)
        .filter(|reviewers| !reviewers.is_empty())
        .ok_or_else(|| invalid("Manifest requires reviewers"))?;
    let mut ids = HashSet::new();
    let mut assigned_paths = HashSet::with_capacity(reviewers.len().saturating_mul(2));
    let expected_group_ids: HashSet<_> = array(Some(groups), "groups")?
        .iter()
        .filter_map(|group| group["groupId"].as_str())
        .collect();
    let mut shards_by_focus: HashMap<&str, Vec<ManifestShard<'_>>> = HashMap::new();
    for reviewer in reviewers {
        let reviewer = reviewer
            .as_object()
            .ok_or_else(|| invalid("Reviewer assignment must be an object"))?;
        allowed_fields(
            reviewer,
            &[
                "reviewerId",
                "focusAreaId",
                "focusArea",
                "focusAreaSha256",
                "shardIndex",
                "shardCount",
                "assignedGroupIds",
                "fileGroupQueuePath",
                "dispatch",
                "artifactPath",
            ],
        )?;
        let id = nonblank(reviewer.get("reviewerId"), "reviewerId")?;
        if !valid_id(id) || !ids.insert(id) {
            return Err(invalid("Invalid or duplicate reviewer identifier"));
        }
        let area = absolute_path(reviewer.get("focusArea"), "focusArea")?;
        let queue = full_path(Path::new(absolute_path(
            reviewer.get("fileGroupQueuePath"),
            "fileGroupQueuePath",
        )?))?;
        if !insert_manifest_path_identity(&mut assigned_paths, &queue)? {
            return Err(invalid("Reviewer assignments must use distinct paths"));
        }
        let focus_area_id = nonblank(reviewer.get("focusAreaId"), "focusAreaId")?;
        if !valid_id(focus_area_id) {
            return Err(invalid("Invalid focus-area identifier"));
        }
        let shard_index = reviewer
            .get("shardIndex")
            .and_then(Value::as_u64)
            .and_then(|index| usize::try_from(index).ok())
            .ok_or_else(|| invalid("Invalid shard index"))?;
        let shard_count = reviewer
            .get("shardCount")
            .and_then(Value::as_u64)
            .and_then(|count| usize::try_from(count).ok())
            .ok_or_else(|| invalid("Invalid shard count"))?;
        if shard_index == 0 || shard_count == 0 || shard_index > shard_count {
            return Err(invalid("Invalid shard range"));
        }
        let assigned_group_ids: Vec<_> =
            array(reviewer.get("assignedGroupIds"), "assignedGroupIds")?
                .iter()
                .map(|id| nonblank(Some(id), "assignedGroupIds"))
                .collect::<Result<_, _>>()?;
        if assigned_group_ids.is_empty() {
            return Err(invalid("Reviewer requires assigned groups"));
        }
        validate_hash(reviewer.get("focusAreaSha256"))?;
        let focus_area_hash = reviewer
            .get("focusAreaSha256")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Missing focus-area digest"))?;
        let has_dispatch = reviewer.contains_key("dispatch");
        let has_artifact = reviewer.contains_key("artifactPath");
        if (has_snapshot || has_artifact) && !has_dispatch {
            return Err(invalid("Incomplete applicability assignment"));
        }
        let dispatch = reviewer.get("dispatch").and_then(Value::as_str);
        if has_dispatch && !matches!(dispatch, Some("review" | "excluded")) {
            return Err(invalid("Invalid applicability dispatch"));
        }
        if let Some(artifact) = reviewer.get("artifactPath") {
            let artifact = full_path(Path::new(absolute_path(Some(artifact), "artifactPath")?))?;
            if !insert_manifest_path_identity(&mut assigned_paths, &artifact)? {
                return Err(invalid("Reviewer assignments must use distinct paths"));
            }
        } else {
            if has_snapshot {
                return Err(invalid(
                    "Applicability assignment requires an artifact path",
                ));
            }
        }
        shards_by_focus
            .entry(focus_area_id)
            .or_default()
            .push(ManifestShard {
                focus_area: area,
                index: shard_index,
                count: shard_count,
                assigned_group_ids,
                focus_area_hash,
            });
    }
    for shards in shards_by_focus.values() {
        let first = &shards[0];
        if shards.iter().any(|shard| {
            shard.focus_area != first.focus_area
                || shard.count != first.count
                || shard.focus_area_hash != first.focus_area_hash
        }) {
            return Err(invalid(
                "Focus-area shards disagree about their source assignment",
            ));
        }
        if first.count != shards.len() {
            return Err(invalid("Focus-area shard indices are not contiguous"));
        }
        let mut shard_indices: Vec<_> = shards.iter().map(|shard| shard.index).collect();
        shard_indices.sort_unstable();
        if !shard_indices
            .iter()
            .enumerate()
            .all(|(position, index)| *index == position + 1)
        {
            return Err(invalid("Focus-area shard indices are not contiguous"));
        }
        let mut assigned = HashSet::new();
        for shard in shards {
            for &id in &shard.assigned_group_ids {
                if !expected_group_ids.contains(id) || !assigned.insert(id) {
                    return Err(invalid(
                        "Focus-area group assignments are duplicated or unknown",
                    ));
                }
            }
        }
        if assigned != expected_group_ids {
            return Err(invalid("Focus-area group assignments omit groups"));
        }
    }
    Ok(())
}

/// Keeps unknown properties from silently changing the assignment contract.
fn allowed_fields(object: &Map<String, Value>, fields: &[&str]) -> Result<(), AppError> {
    if object.keys().any(|key| !fields.contains(&key.as_str())) {
        return Err(invalid("Unexpected manifest property"));
    }
    Ok(())
}

/// Checks the immutable inputs that bind a journal to its inventory.
fn validate_snapshot(snapshot: Option<&Value>) -> Result<(), AppError> {
    let snapshot = snapshot
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("Invalid manifest snapshot"))?;
    allowed_fields(snapshot, &["inventorySha256", "fileGroupsSha256"])?;
    validate_hash(snapshot.get("inventorySha256"))?;
    validate_hash(snapshot.get("fileGroupsSha256"))
}

/// Restricts stored digests to the uppercase SHA-256 representation.
fn validate_hash(hash: Option<&Value>) -> Result<(), AppError> {
    let hash = hash
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Missing SHA-256 digest"))?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
    {
        return Err(invalid("Invalid SHA-256 digest"));
    }
    Ok(())
}

/// Validates the shared identifier vocabulary without interpreting case.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Requires schema text rather than converting non-string JSON values.
fn nonblank<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a str, AppError> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| invalid(&format!("Invalid {name}")))
}

/// Preserves path spelling because reviewer ownership uses ordinal comparison.
fn absolute_path<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a str, AppError> {
    let value = nonblank(value, name)?;
    if !Path::new(value).is_absolute() {
        return Err(invalid(&format!("Expected absolute {name}")));
    }
    Ok(value)
}

/// Decodes BOM-detected text without repairing malformed workflow records.
fn decode_text(bytes: &[u8]) -> Result<String, AppError> {
    if let Some(bytes) = bytes.strip_prefix(&[0x00, 0x00, 0xfe, 0xff]) {
        decode_utf32(bytes, false)
    } else if let Some(bytes) = bytes.strip_prefix(&[0xff, 0xfe, 0x00, 0x00]) {
        decode_utf32(bytes, true)
    } else if let Some(bytes) = bytes.strip_prefix(&[0xff, 0xfe]) {
        decode_utf16(bytes, true)
    } else if let Some(bytes) = bytes.strip_prefix(&[0xfe, 0xff]) {
        decode_utf16(bytes, false)
    } else {
        String::from_utf8(
            bytes
                .strip_prefix(&[0xef, 0xbb, 0xbf])
                .unwrap_or(bytes)
                .to_vec(),
        )
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid UTF-8 workflow data",
                error,
            )
            .into()
        })
    }
}

/// Rejects invalid UTF-16 rather than substituting replacement characters.
fn decode_utf16(bytes: &[u8], little_endian: bool) -> Result<String, AppError> {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(invalid("Invalid UTF-16 workflow data"));
    }
    let words = chunks.iter().map(|&word| {
        if little_endian {
            u16::from_le_bytes(word)
        } else {
            u16::from_be_bytes(word)
        }
    });
    char::decode_utf16(words)
        .collect::<Result<String, _>>()
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid UTF-16 workflow data",
                error,
            )
            .into()
        })
}

/// Rejects incomplete and invalid UTF-32 code points.
fn decode_utf32(bytes: &[u8], little_endian: bool) -> Result<String, AppError> {
    let mut text = String::new();
    let (chunks, remainder) = bytes.as_chunks::<4>();
    for &word in chunks {
        let code = if little_endian {
            u32::from_le_bytes(word)
        } else {
            u32::from_be_bytes(word)
        };
        text.push(char::from_u32(code).ok_or_else(|| invalid("Invalid UTF-32 workflow data"))?);
    }
    if !remainder.is_empty() {
        return Err(invalid("Invalid UTF-32 workflow data"));
    }
    Ok(text)
}

/// Classifies invalid workflow data at the application boundary.
fn invalid(message: &str) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.to_owned())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::HashMap;

    use serde_json::{Value, json};

    use super::{
        batch_hash, decode_text, match_segment, match_segments, validate_manifest,
        validate_path_scope,
    };

    /// Supplies a manifest with no applicability assignment.
    fn manifest() -> Value {
        #[cfg(windows)]
        let path = r"C:\review";
        #[cfg(not(windows))]
        let path = "/review";
        json!({
            "schemaVersion": 2,
            "inventoryPath": path,
            "fileGroupsPath": path,
            "focusAreaQueuePath": path,
            "reviewers": [{
                "reviewerId": "focus-001",
                "focusAreaId": "focus-001",
                "focusArea": path,
                "focusAreaSha256": "C".repeat(64),
                "shardIndex": 1,
                "shardCount": 1,
                "assignedGroupIds": ["group-001"],
                "fileGroupQueuePath": path
            }]
        })
    }

    /// Supplies the inventory partition referenced by the manifest fixture.
    fn groups() -> Value {
        json!([{"groupId":"group-001","files":[]}])
    }

    #[test]
    fn validates_manifest_and_snapshot_assignments() {
        let mut value = manifest();
        validate_manifest(&value, &groups()).unwrap();
        value["schemaVersion"] = json!(1);
        assert!(validate_manifest(&value, &groups()).is_err());
        value["schemaVersion"] = json!(2);
        value["repositoryRoot"] = json!("root");
        value["snapshot"] =
            json!({"inventorySha256": "A".repeat(64), "fileGroupsSha256": "B".repeat(64)});
        value["reviewers"][0]["dispatch"] = json!("excluded");
        #[cfg(windows)]
        {
            value["reviewers"][0]["artifactPath"] = json!(r"C:\review-artifact");
        }
        #[cfg(not(windows))]
        {
            value["reviewers"][0]["artifactPath"] = json!("/review-artifact");
        }
        validate_manifest(&value, &groups()).unwrap();
        value["snapshot"]["inventorySha256"] = json!("a".repeat(64));
        assert!(validate_manifest(&value, &groups()).is_err());
    }

    #[test]
    fn rejects_incomplete_duplicate_and_unknown_assignments() {
        let mut value = manifest();
        value["reviewers"][0]["dispatch"] = json!("review");
        validate_manifest(&value, &groups()).unwrap();
        let mut value = manifest();
        let duplicate = value["reviewers"][0].clone();
        value["reviewers"].as_array_mut().unwrap().push(duplicate);
        assert!(validate_manifest(&value, &groups()).is_err());
        let mut value = manifest();
        value["extra"] = json!(true);
        assert!(validate_manifest(&value, &groups()).is_err());
    }

    #[test]
    fn validates_shard_partition_source_and_paths() {
        #[cfg(windows)]
        let root = r"C:\review";
        #[cfg(not(windows))]
        let root = "/review";
        #[cfg(windows)]
        let reviewer = |index: usize, group: &str| {
            json!({
                "reviewerId": format!("focus-001-p0{index}"),
                "focusAreaId": "focus-001",
                "focusArea": format!("{root}\\area.md"),
                "focusAreaSha256": "A".repeat(64),
                "shardIndex": index,
                "shardCount": 2,
                "assignedGroupIds": [group],
                "fileGroupQueuePath": format!("{root}\\queue-{index}.json"),
                "dispatch": "review",
                "artifactPath": format!("{root}\\artifact-{index}.json")
            })
        };
        #[cfg(not(windows))]
        let reviewer = |index: usize, group: &str| {
            json!({
                "reviewerId": format!("focus-001-p0{index}"),
                "focusAreaId": "focus-001",
                "focusArea": format!("{root}/area.md"),
                "focusAreaSha256": "A".repeat(64),
                "shardIndex": index,
                "shardCount": 2,
                "assignedGroupIds": [group],
                "fileGroupQueuePath": format!("{root}/queue-{index}.json"),
                "dispatch": "review",
                "artifactPath": format!("{root}/artifact-{index}.json")
            })
        };
        let manifest = || {
            json!({
                "schemaVersion": 2,
                "inventoryPath": root,
                "fileGroupsPath": root,
                "focusAreaQueuePath": root,
                "reviewers": [reviewer(1, "one"), reviewer(2, "two")]
            })
        };
        let groups = json!([
            {"groupId":"one","files":[]},
            {"groupId":"two","files":[]},
            {"groupId":"three","files":[]}
        ]);
        let mut value = manifest();
        value["reviewers"][1]["assignedGroupIds"] = json!(["two", "three"]);
        validate_manifest(&value, &groups).unwrap();

        for mutation in 0..7 {
            let mut value = manifest();
            value["reviewers"][1]["assignedGroupIds"] = json!(["two", "three"]);
            match mutation {
                0 => value["reviewers"][1]["assignedGroupIds"] = json!(["one"]),
                1 => value["reviewers"][1]["assignedGroupIds"] = json!(["two"]),
                2 => value["reviewers"][1]["shardIndex"] = json!(3),
                3 => {
                    value["reviewers"][1]["focusAreaSha256"] = json!("B".repeat(64));
                }
                4 => {
                    value["reviewers"][1]["focusArea"] = json!(format!("{root}-other-area.md"));
                }
                5 => {
                    value["reviewers"][1]["artifactPath"] =
                        value["reviewers"][0]["artifactPath"].clone();
                }
                _ => {
                    value["reviewers"][1]["fileGroupQueuePath"] =
                        value["reviewers"][0]["fileGroupQueuePath"].clone();
                }
            }
            assert!(validate_manifest(&value, &groups).is_err());
        }
    }

    #[test]
    fn rejects_impossible_shard_count_without_allocating_the_range() {
        let mut value = manifest();
        value["reviewers"][0]["shardCount"] = json!(1_000_000_000_u64);
        assert!(validate_manifest(&value, &groups()).is_err());
    }

    #[test]
    fn rejects_an_artifact_path_that_names_its_journal() {
        let mut value = manifest();
        value["reviewers"][0]["artifactPath"] = value["reviewers"][0]["fileGroupQueuePath"].clone();
        assert!(validate_manifest(&value, &groups()).is_err());
    }

    #[test]
    fn reads_bom_encodings_as_text() {
        assert_eq!(decode_text(&[0xef, 0xbb, 0xbf, b'a']).unwrap(), "a");
        assert_eq!(decode_text(&[0xff, 0xfe, b'a', 0]).unwrap(), "a");
        assert_eq!(
            decode_text(&[0, 0, 0xfe, 0xff, 0, 0, 0, b'a']).unwrap(),
            "a"
        );
        assert_eq!(
            decode_text(&[0xff, 0xfe, b'a', 0, 0x3d, 0xd8, 0x42, 0xde]).unwrap(),
            "a🙂"
        );
        assert_eq!(
            decode_text(&[0xfe, 0xff, 0, b'a', 0xd8, 0x3d, 0xde, 0x42]).unwrap(),
            "a🙂"
        );
    }

    #[test]
    fn rejects_invalid_unicode_in_each_supported_encoding() {
        for bytes in [
            &[0xff][..],
            &[0xef, 0xbb, 0xbf, 0xff],
            &[0xff, 0xfe, 0x00, 0xd8],
            &[0xfe, 0xff, 0xd8],
            &[0xff, 0xfe, 0x00, 0x00, 0x00, 0x00, 0x11, 0x00],
            &[0x00, 0x00, 0xfe, 0xff, 0x00],
        ] {
            decode_text(bytes).unwrap_err();
        }
    }

    #[test]
    fn receipt_hash_matches_powershell_indented_json() {
        let group = json!({"groupId":"g","files":[{"path":"/a"}]});
        let records = HashMap::from([(
            "/a".to_owned(),
            json!({"groupId":"g","path":"/a","disposition":"reviewed","scope":"","reason":""}),
        )]);
        let ids = vec![json!("b"), json!("a")];
        assert_eq!(
            batch_hash(&group, &records, "/x", &ids, &[]).unwrap(),
            "56A6F9D2653AD0A331E8D501EF198474A236E6271F4D15C8CBC4447CC2CD6B1C"
        );
    }

    #[test]
    fn scope_globs_retain_or_exclude_by_segments() {
        assert!(match_segments(
            &["src", "**", "*.rs"],
            &["src", "inner", "lib.rs"]
        ));
        assert!(match_segments(&["src", "**", "*.rs"], &["src", "LIB.RS"]));
        assert!(!match_segments(&["src", "**", "*.rs"], &["docs", "lib.rs"]));
    }

    #[test]
    fn reusable_match_rows_do_not_retain_prior_matches() {
        for (pattern, path, expected) in [
            ("", "", true),
            ("*", "", true),
            ("*a", "", false),
            ("*a*", "bbb", false),
            ("*a*b", "acb", true),
            ("*a*b", "ac", false),
            ("?*.RS", "A.rs", true),
            ("?", "", false),
            ("Ä?", "äX", true),
        ] {
            assert_eq!(
                match_segment(pattern, path),
                expected,
                "{pattern:?} {path:?}"
            );
        }

        for (pattern, path, expected) in [
            (&[][..], &[][..], true),
            (&["**"][..], &[][..], true),
            (&["**", "src"][..], &[][..], false),
            (&["**", "src", "**"][..], &["docs", "lib"][..], false),
            (&["**", "src", "**"][..], &["src"][..], true),
            (
                &["**", "src", "**", "*.rs"][..],
                &["root", "src", "inner", "file.rs"][..],
                true,
            ),
            (
                &["**", "src", "**", "*.rs"][..],
                &["root", "src", "inner", "file.txt"][..],
                false,
            ),
        ] {
            assert_eq!(
                match_segments(pattern, path),
                expected,
                "{pattern:?} {path:?}"
            );
        }
    }

    #[test]
    fn validates_path_scope_alternatives() {
        validate_path_scope(&json!({"base": ".", "include": ["src/**/*.rs", "*.md"]})).unwrap();
        for scope in [
            json!({"base": "src//lib", "include": ["*.rs"]}),
            json!({"base": "src", "include": []}),
            json!({"base": "src", "include": [""]}),
            json!({"base": "src", "include": ["*.rs", "*.rs"]}),
            json!({"base": "src", "include": ["[a].rs"]}),
            json!({"base": ".", "include": ["*.rs"], "unknown": true}),
        ] {
            assert!(validate_path_scope(&scope).is_err(), "{scope}");
        }
    }
}
