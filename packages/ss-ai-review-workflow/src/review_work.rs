//! Immutable review-work preparation and durable coverage journals.
#![allow(
    clippy::indexing_slicing,
    reason = "JSON mutations follow schema validation; dynamic-programming indexes stay within their allocated tables"
)]
#![allow(
    clippy::arithmetic_side_effects,
    reason = "Counters are bounded by allocated collection lengths and group sizes by validated integer inputs"
)]

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use jiff::Timestamp;
use ohno::AppError;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use ss_ai_review_context::{bytes_hash, complete_diagnostic, parse_workflow_json, powershell_json};
use ss_ai_runtime::{
    Clock, DEFAULT_OUTPUT_BUDGET_BYTES, FileTransaction, LockMode, ResourceLock, caused_by,
    classification, fail, read_bytes, require_existing_directory,
};
#[cfg(windows)]
use std::{fs::File, mem::MaybeUninit, os::windows::io::AsRawHandle};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};

use crate::dispatch_ledger::{self, DispatchPool};
use crate::findings::{self, same_lock};
use crate::focus_area_generation;
use crate::review_filter;
use crate::worker_input;
use crate::workflow_plan::parse_json;

/// Caps pending groups per reviewer shard when no override is supplied.
pub const DEFAULT_MAX_GROUPS_PER_REVIEWER: NonZeroUsize =
    NonZeroUsize::new(2).expect("The reviewer group cap is nonzero");

/// Retains one claimed attempt's timestamps for read-only dispatch projection.
struct DispatchObservation {
    /// Timestamp at which the coordinator published the claim.
    claimed_at: i128,
    /// Timestamp at which the worker first requested assignment input.
    started_at: Option<i128>,
    /// Timestamp at which the attempt's active window ended.
    ended_at: i128,
    /// Whether durable status records mark the attempt complete.
    completed: bool,
}

/// Captures optional timestamps read from one attempt-local diagnostics record.
struct DispatchDiagnostics {
    /// First assignment-reader activity within the attempt.
    started_at: Option<i128>,
    /// Explicit durable completion timestamp when a producer recorded one.
    completed_at: Option<i128>,
}

/// Smallest serialized focus-area page accepted by the paging command.
const MIN_FOCUS_AREA_PAGE_BYTES: usize = 4 * 1024;
/// Largest serialized focus-area page accepted by the paging command.
const MAX_FOCUS_AREA_PAGE_BYTES: usize = 64 * 1024;

/// Selects the signoff boundary checked by whole-manifest validation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ValidationPhase {
    /// Require all Phase 2B reviewer detection shards to be signed off.
    Detection,
    /// Require detection and every Phase 2C writeup to be materialized.
    Writeups,
}

/// Keeps manifest validation attached to data crossing workflow module boundaries.
pub(crate) struct ValidatedManifest {
    /// Validated review assignments and workflow paths.
    value: Value,
    /// Immutable filter matrix indexed for all reviewer validation passes.
    filter: FilterMatrixIndex,
}

/// Encodes the closed failure artifact written beside a reviewer journal.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReviewerFailureArtifact {
    /// Closed failure-artifact schema version.
    schema_version: u64,
    /// Attempt associated with the durable journal failure.
    #[serde(deserialize_with = "required_attempt_key")]
    attempt_key: Option<String>,
    /// Exact journal failure bound to the artifact.
    reason: String,
}

/// Encodes a failure reported after its attempt no longer owns the journal.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReviewerStaleFailureArtifact {
    /// Closed failure-artifact schema version.
    schema_version: u64,
    /// Superseded attempt that reported the failure.
    attempt_key: String,
    /// Attempt that retains authoritative journal ownership.
    active_attempt_key: String,
    /// Exact failure reported by the superseded attempt.
    reason: String,
}

/// Requires the key so omitted attempt authority cannot become an unscoped failure.
fn required_attempt_key<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)
}

impl ValidatedManifest {
    /// Exposes the immutable record after its schema and assignments are checked.
    pub(crate) fn as_value(&self) -> &Value {
        &self.value
    }

    /// Exposes indexed filter evidence after validating its copied snapshot.
    fn filter(&self) -> &FilterMatrixIndex {
        &self.filter
    }
}

/// Indexes one immutable filter matrix by group and focus area.
struct FilterMatrixIndex {
    /// Groups mapped by their stable inventory identifier.
    groups: HashMap<String, FilterGroupIndex>,
}

impl FilterMatrixIndex {
    /// Builds the lookup used repeatedly while validating reviewer assignments.
    fn new(sealed: &Value) -> Result<Self, AppError> {
        let mut groups = HashMap::new();
        for group in array(sealed.get("groups"), "groups")? {
            let group_id = nonblank(group.get("groupId"), "groupId")?;
            let mut decisions = HashMap::new();
            for decision in array(group.get("decisions"), "decisions")? {
                let focus_area_id = nonblank(decision.get("focusAreaId"), "focusAreaId")?;
                let indexed = FilterDecisionIndex {
                    relevant: decision
                        .get("relevant")
                        .and_then(Value::as_bool)
                        .ok_or_else(|| invalid("Filter relevance must be boolean"))?,
                    reason: decision
                        .get("reason")
                        .ok_or_else(|| invalid("Filter decision lacks reason"))?
                        .clone(),
                };
                if decisions
                    .insert(focus_area_id.to_owned(), indexed)
                    .is_some()
                {
                    return Err(invalid("Filter matrix repeats a focus-area pair"));
                }
            }
            let indexed = FilterGroupIndex {
                files: array(group.get("files"), "files")?.clone(),
                decisions,
            };
            if groups.insert(group_id.to_owned(), indexed).is_some() {
                return Err(invalid("Filter matrix repeats a group"));
            }
        }
        Ok(Self { groups })
    }
}

/// Carries one group's immutable files and focus-area decisions.
struct FilterGroupIndex {
    /// Inventory files covered by the group's exclusion evidence.
    files: Vec<Value>,
    /// Decisions mapped by stable focus-area identifier.
    decisions: HashMap<String, FilterDecisionIndex>,
}

/// Captures the filter facts consumed by validation.
struct FilterDecisionIndex {
    /// Whether reviewers must inspect the group for this focus area.
    relevant: bool,
    /// Sealed explanation for the group's decision.
    reason: Value,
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
pub(crate) fn focus_path_for_lock(path: &Path) -> Result<PathBuf, AppError> {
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

/// Holds the exact sealed matrix consumed by one review-work transaction.
struct FilterHandoff {
    manifest_path: PathBuf,
    decisions: Value,
    scope_path: PathBuf,
    overview_path: PathBuf,
    include_pre_existing: bool,
    repository_instructions: bool,
    /// Verified source generation persisted through the filter and review manifests.
    source_generation: u64,
    /// Exact initial PR identity retained independently of refreshed scope prose.
    historical_pull_request: Option<Value>,
    preparation_session: Option<PathBuf>,
    preparation_identity: Option<String>,
}

/// Creates review work exclusively from a validated sealed filter matrix.
pub fn create_from_filter(
    filter_manifest_path: &Path,
    artifact_directory: &Path,
    output: &Path,
    max_groups_per_reviewer: NonZeroUsize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let manifest_path = full_path(filter_manifest_path)?;
    let manifest = review_filter::read_manifest(&manifest_path, clock)?;
    let decisions = review_filter::load_sealed_decisions(&manifest_path, clock)?;
    let inventory = PathBuf::from(nonblank(manifest.get("inventoryPath"), "inventoryPath")?);
    let groups = PathBuf::from(nonblank(manifest.get("fileGroupsPath"), "fileGroupsPath")?);
    let focus_areas = PathBuf::from(nonblank(
        manifest.get("focusAreaDirectory"),
        "focusAreaDirectory",
    )?);
    let repository_root =
        PathBuf::from(nonblank(manifest.get("repositoryRoot"), "repositoryRoot")?);
    let source_generation = manifest
        .get("sourceGeneration")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("Filter manifest lacks source generation"))?;
    let scope_path = PathBuf::from(nonblank(manifest.get("scopePath"), "scopePath")?);
    let overview_path = PathBuf::from(nonblank(manifest.get("overviewPath"), "overviewPath")?);
    let include_pre_existing = manifest
        .get("includePreExisting")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("Filter manifest lacks pre-existing authorization"))?;
    let repository_instructions = manifest
        .get("repositoryInstructions")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("Filter manifest lacks repository-instruction authorization"))?;
    let preparation = manifest.get("preparation");
    let preparation_session = preparation
        .map(|preparation| {
            Ok::<_, AppError>(PathBuf::from(nonblank(
                preparation.get("sessionState"),
                "sessionState",
            )?))
        })
        .transpose()?;
    let preparation_identity = preparation
        .map(|preparation| nonblank(preparation.get("identity"), "identity").map(str::to_owned))
        .transpose()?;
    create_internal(
        &inventory,
        &groups,
        &focus_areas,
        output,
        Some(&repository_root),
        Some(artifact_directory),
        max_groups_per_reviewer,
        &FilterHandoff {
            manifest_path,
            decisions,
            scope_path,
            overview_path,
            include_pre_existing,
            repository_instructions,
            source_generation,
            historical_pull_request: manifest.get("historicalPullRequest").cloned(),
            preparation_session,
            preparation_identity,
        },
        clock,
    )
}

/// Keeps identity verification, artifact reads, and work publication in one transaction.
#[expect(
    clippy::too_many_arguments,
    reason = "The sealed handoff and all materialization destinations are explicit inputs"
)]
fn create_internal(
    inventory: &Path,
    groups: &Path,
    focus_areas: &Path,
    output: &Path,
    repository_root: Option<&Path>,
    artifact_directory: Option<&Path>,
    max_groups_per_reviewer: NonZeroUsize,
    handoff: &FilterHandoff,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let focus_path = full_path(focus_areas)?;
    let focus_lock_path = focus_path_for_lock(&focus_path)?;
    let focus_parent = focus_lock_path
        .parent()
        .ok_or_else(|| invalid("Focus areas require a parent directory"))?
        .to_path_buf();
    let managed_session = handoff.preparation_session.clone().or_else(|| {
        focus_parent
            .parent()
            .filter(|root| root.file_name().and_then(OsStr::to_str) == Some("fa"))
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    });
    let session = managed_session.clone().unwrap_or(focus_parent);
    let _operation_lock = ResourceLock::open_existing_parent(
        &session.join("focus-area-cache-operation"),
        LockMode::Shared,
        clock,
    )?;
    let _managed_focus_lock = if handoff.preparation_identity.is_some() {
        Some(ResourceLock::open_existing_parent(
            &session.join("focus-areas"),
            LockMode::Shared,
            clock,
        )?)
    } else {
        None
    };
    let _focus_lock = FileTransaction::open_existing_parent(&focus_lock_path, clock)?;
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
    if let (Some(session), Some(identity)) =
        (&managed_session, handoff.preparation_identity.as_deref())
    {
        if !focus_area_generation::verify_ready_locked(session, identity, clock)? {
            return Err(invalid("Managed focus-area preparation is not ready"));
        }
        _ = focus_area_generation::active_publication_directory_locked(session, clock)?;
    } else if let Some(session) = &managed_session
        && !focus_area_generation::verify_active_focus_area_directory_locked(
            session,
            &canonical_focus,
            clock,
        )?
    {
        return Err(invalid(
            "Focus-area directory does not match the active managed publication",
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
    drop(_managed_focus_lock);
    drop(_operation_lock);
    if areas.is_empty() {
        return Err(invalid("No focus areas found"));
    }
    review_filter::validate_sealed_copy(&handoff.decisions, clock)?;
    let sealed_focus_areas = array(handoff.decisions.get("focusAreas"), "focusAreas")?;
    if sealed_focus_areas.len() != areas.len() {
        return Err(invalid("Focus areas differ from the sealed filter matrix"));
    }
    // The seal binds each generated identifier to one filename, so replacing a
    // directory with an equal-sized but differently named set cannot reassign it.
    for (index, (area, _)) in areas.iter().enumerate() {
        let focus_area_id = format!("focus-{:03}", index + 1);
        let file_name = area
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| invalid("Focus-area filename is not Unicode"))?;
        if !sealed_focus_areas
            .iter()
            .any(|focus| focus["focusAreaId"] == focus_area_id && focus["fileName"] == file_name)
        {
            return Err(invalid("Focus areas differ from the sealed filter matrix"));
        }
    }
    let repository = repository_root.map(full_path).transpose()?;
    if let Some(repository) = &repository
        && !repository.is_dir()
    {
        return Err(invalid("Repository root must be a directory"));
    }
    let artifact_directory = artifact_directory.map(full_path).transpose()?;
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
    for (area, _) in &mut areas {
        let name = area
            .file_name()
            .ok_or_else(|| invalid("Focus-area file has no name"))?;
        *area = focus_path.join(name);
    }
    let inventory_path = root.join("file-inventory.json");
    let groups_path = root.join("file-inventory-grouped.json");
    let queue_path = root.join("focus-areas.json");
    let manifest_path = root.join("manifest.json");
    write_new(&inventory_path, &files, clock)?;
    write_new(&groups_path, &groups, clock)?;
    let _inputs = read_inputs(&inventory_path, &groups_path, clock)?;
    let filter_decisions_path = root.join("filter-decisions.json");
    let filter_decisions = handoff.decisions.clone();
    let source_filter_manifest_path = handoff.manifest_path.clone();
    write_new(&filter_decisions_path, &filter_decisions, clock)?;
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
        let inventory_groups = array(Some(&groups), "groups")?;
        let (pending_group_indices, wholly_excluded_indices, excluded_by_group) =
            classify_filter_groups(
                inventory_groups,
                &filter_decisions,
                &focus_area_id,
                focus_title(text),
            )?;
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
                    shard_assessments.extend(assessments.iter().cloned());
                }
            }
            let journal = json!({
                "schemaVersion": 7,
                "kind": "fileGroups",
                "detectionStatus": if pending_count == 0 { "complete" } else { "open" },
                "assignedGroupIds": assigned_group_ids,
                "items": items,
                "inProgress": null,
                "completedGroupIds": completed,
                "assessments": shard_assessments,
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
            if pending_count == 0 {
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
        &json!({"schemaVersion":2,"kind":"focusAreas","items":dispatch,"claimed":[]}),
        clock,
    )?;
    let mut manifest = json!({
        "schemaVersion":4,
        "inventoryPath":path_text(&inventory_path)?,
        "fileGroupsPath":path_text(&groups_path)?,
        "focusAreaQueuePath":path_text(&queue_path)?,
        "filterManifestPath":path_text(&source_filter_manifest_path)?,
        "filterDecisionsPath":path_text(&filter_decisions_path)?,
        "scopePath":path_text(&handoff.scope_path)?,
        "overviewPath":path_text(&handoff.overview_path)?,
        "includePreExisting":handoff.include_pre_existing,
        "repositoryInstructions":handoff.repository_instructions,
        "sourceGeneration":handoff.source_generation,
        "reviewers":reviewers
    });
    if let Some(repository) = &repository {
        manifest["repositoryRoot"] = json!(path_text(repository)?);
    }
    if let Some(identity) = &handoff.historical_pull_request {
        manifest["historicalPullRequest"] = identity.clone();
    }
    validate_manifest(&manifest, &groups)?;
    // Publishing the authority last prevents workers from using partial preparation.
    write_new(&manifest_path, &manifest, clock)?;
    dispatch_ledger::initialize(DispatchPool::Reviewers, &manifest_path, None, None, clock)?;
    drop(_focus_lock);
    Ok(
        json!({"manifestPath":path_text(&manifest_path)?,"inventoryPath":path_text(&inventory_path)?,"fileGroupsPath":path_text(&groups_path)?,"focusAreaQueuePath":path_text(&queue_path)?,"filterDecisionsPath":path_text(&filter_decisions_path)?,"reviewerCount":reviewers.len(),"dispatchCount":reviewers.iter().filter(|reviewer| reviewer["dispatch"] == "review").count(),"excludedReviewerCount":excluded_count,"fileCount":array(Some(&files), "files")?.len(),"focusAreaCount":areas.len(),"groupCount":array(Some(&groups), "groups")?.len(),"maxGroupsPerReviewer":max_groups_per_reviewer.get()}),
    )
}

/// Selected and pre-excluded group positions plus per-file exclusion evidence.
type FilterGroupClassification = (Vec<usize>, Vec<usize>, HashMap<String, Vec<Value>>);

/// Maps sealed whole-group decisions onto journal assignments.
fn classify_filter_groups(
    inventory_groups: &[Value],
    sealed: &Value,
    focus_area_id: &str,
    title: &str,
) -> Result<FilterGroupClassification, AppError> {
    let decisions: HashMap<_, _> = array(sealed.get("groups"), "groups")?
        .iter()
        .map(|group| Ok((nonblank(group.get("groupId"), "groupId")?, group)))
        .collect::<Result<HashMap<_, _>, AppError>>()?;
    let mut pending = Vec::new();
    let mut excluded = Vec::new();
    let mut assessments: HashMap<String, Vec<Value>> = HashMap::new();
    for (index, group) in inventory_groups.iter().enumerate() {
        let group_id = nonblank(group.get("groupId"), "groupId")?;
        let sealed_group = decisions
            .get(group_id)
            .copied()
            .ok_or_else(|| invalid("Filter matrix omits a group"))?;
        let decision = array(sealed_group.get("decisions"), "decisions")?
            .iter()
            .find(|decision| decision["focusAreaId"] == focus_area_id)
            .ok_or_else(|| invalid("Filter matrix omits a focus-area pair"))?;
        if decision["relevant"] == true {
            pending.push(index);
        } else if decision["relevant"] == false {
            excluded.push(index);
            let reason = nonblank(decision.get("reason"), "reason")?;
            let scope =
                format!("Semantic relevance filter (precursor matrix): {title} ({focus_area_id})");
            assessments.insert(
                group_id.to_owned(),
                array(group.get("files"), "files")?
                    .iter()
                    .map(|file| {
                        json!({
                            "groupId": group_id,
                            "path": file["path"],
                            "disposition": "excluded",
                            "scope": scope,
                            "reason": reason
                        })
                    })
                    .collect(),
            );
        } else {
            return Err(invalid("Filter relevance must be boolean"));
        }
    }
    Ok((pending, excluded, assessments))
}

/// Extracts a stable display title from assembled or hand-authored guidance.
fn focus_title(text: &str) -> &str {
    text.lines()
        .find_map(|line| line.strip_prefix("# "))
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or("Untitled focus area")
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
    validate_phase(
        manifest,
        artifact_directory,
        ValidationPhase::Writeups,
        clock,
    )
}

/// Validates one whole-manifest review signoff boundary.
///
/// Detection validation is the Phase 2B barrier. Writeups validation includes
/// that barrier and then verifies every durable Phase 2C publication receipt.
///
/// # Errors
///
/// Returns an error when immutable authority or its inputs cannot be read.
pub fn validate_phase(
    manifest: &Path,
    artifact_directory: &Path,
    phase: ValidationPhase,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let validated = read_manifest(manifest, clock)?;
    let manifest = validated.as_value();
    let inventory_path = Path::new(nonblank(manifest.get("inventoryPath"), "inventoryPath")?);
    let groups_path = Path::new(nonblank(manifest.get("fileGroupsPath"), "fileGroupsPath")?);
    let inputs = read_inputs(inventory_path, groups_path, clock)?;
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
    let mut incomplete = Vec::new();
    let mut pending_writeup_count = 0_usize;
    let dispatch_path = Path::new(nonblank(
        manifest.get("focusAreaQueuePath"),
        "focusAreaQueuePath",
    )?);
    let dispatch_transaction = FileTransaction::open_existing_parent(dispatch_path, clock)?;
    let dispatch = read_queue(&dispatch_transaction, clock)?;
    if dispatch["kind"] != "focusAreas" || !array(dispatch.get("items"), "items")?.is_empty() {
        errors.push(json!(
            "The focus-area dispatch queue has not been exhausted."
        ));
    }
    drop(dispatch_transaction);
    let artifacts = array(result.get("artifacts"), "artifacts")?.clone();
    let group_index = index_groups(&inputs.groups)?;
    let filter = validated.filter();
    for reviewer in reviewers {
        let id = nonblank(reviewer.get("reviewerId"), "reviewerId")?;
        let found = artifacts
            .iter()
            .find(|artifact| artifact["reviewerId"] == id);
        let issue = validate_reviewer(reviewer, found, &group_index, filter, clock);
        match issue {
            Ok((Some(reason), _, pending)) => {
                pending_writeup_count = pending_writeup_count.saturating_add(pending);
                failed.push(json!(id));
                errors.push(json!(format!("Reviewer '{id}' failed: {reason}")));
            }
            Ok((None, is_incomplete, pending)) => {
                pending_writeup_count = pending_writeup_count.saturating_add(pending);
                let writeups_incomplete = phase == ValidationPhase::Writeups && pending != 0;
                if is_incomplete || writeups_incomplete {
                    incomplete.push(json!(id));
                    let reason = if is_incomplete {
                        "detection is not complete"
                    } else {
                        "has unmaterialized writeups"
                    };
                    errors.push(json!(format!("Reviewer '{id}' {reason}")));
                }
            }
            Err(error) => errors.push(json!(error.to_string())),
        }
    }
    result["isValid"] = json!(result["isValid"] == true && errors.is_empty());
    result["errors"] = Value::Array(errors);
    result["failedReviewers"] = Value::Array(failed);
    result["incompleteReviewers"] = Value::Array(incomplete);
    result["phase"] = json!(match phase {
        ValidationPhase::Detection => "detection",
        ValidationPhase::Writeups => "writeups",
    });
    result["pendingWriteupCount"] = json!(pending_writeup_count);
    Ok(result)
}

/// Reports durable Phase 2B detection progress without changing review state.
pub fn detection_status(manifest_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let manifest_path = full_path(manifest_path)?;
    let validated = read_manifest(&manifest_path, clock)?;
    let manifest = validated.as_value();
    let inputs = read_inputs(
        Path::new(nonblank(manifest.get("inventoryPath"), "inventoryPath")?),
        Path::new(nonblank(manifest.get("fileGroupsPath"), "fileGroupsPath")?),
        clock,
    )?;
    let group_index = index_groups(&inputs.groups)?;
    let dispatch_path = Path::new(nonblank(
        manifest.get("focusAreaQueuePath"),
        "focusAreaQueuePath",
    )?);
    // The snapshot is sufficient after the read; release the dispatch lock before
    // acquiring reviewer artifact and journal locks so status waits cannot block
    // dispatch replacement while holding its prerequisite lock.
    let dispatch = {
        let dispatch_transaction = FileTransaction::open_existing_parent(dispatch_path, clock)?;
        read_queue(&dispatch_transaction, clock)?
    };
    if dispatch["kind"] != "focusAreas" {
        return Err(invalid("Review dispatch queue kind changed"));
    }
    let queued_ids: Vec<_> = array(dispatch.get("items"), "items")?
        .iter()
        .map(|item| nonblank(item.get("reviewerId"), "reviewerId").map(str::to_owned))
        .collect::<Result<_, _>>()?;
    let queued: HashSet<_> = queued_ids.iter().map(String::as_str).collect();
    let claims = array(dispatch.get("claimed"), "claimed")?;
    let mut reported_queued_ids = Vec::new();
    let mut completed_ids = Vec::new();
    let mut failed = Vec::new();
    let mut incomplete = Vec::new();
    let mut remaining = Vec::new();
    let mut excluded = 0_usize;
    let mut review_count = 0_usize;
    let mut pending_writeups = 0_usize;
    for reviewer in array(manifest.get("reviewers"), "reviewers")? {
        let reviewer_id = nonblank(reviewer.get("reviewerId"), "reviewerId")?;
        let is_excluded = reviewer["dispatch"] == "excluded";
        if is_excluded {
            excluded += 1;
        } else if reviewer["dispatch"] != "review" {
            return Err(invalid(
                "Review manifest has invalid applicability dispatch",
            ));
        } else {
            review_count += 1;
        }
        let claim = claims
            .iter()
            .find(|claim| claim["reviewerId"] == reviewer_id);
        let (attempt_name, claimed_at) = claim_metadata(claim);
        if queued.contains(reviewer_id) {
            reported_queued_ids.push(json!(reviewer_id));
            remaining.push(json!(reviewer_id));
            if is_excluded {
                let assigned_group_count =
                    array(reviewer.get("assignedGroupIds"), "assignedGroupIds")?.len();
                incomplete.push(json!({
                    "reviewerId": reviewer_id,
                    "attemptName": attempt_name,
                    "claimedAtUtc": claimed_at,
                    "state": "inProgress",
                    "completedGroupCount": 0,
                    "assignedGroupCount": assigned_group_count,
                    "remainingGroupCount": assigned_group_count,
                    "inProgressGroupId": null,
                    "error": "excluded reviewer remains queued"
                }));
            }
            continue;
        }
        let artifact_path = PathBuf::from(nonblank(reviewer.get("artifactPath"), "artifactPath")?);
        let journal_path = PathBuf::from(nonblank(
            reviewer.get("fileGroupQueuePath"),
            "fileGroupQueuePath",
        )?);
        // Drop the journal transaction before strict completion validation, which
        // reopens the artifact and journal as one ordered read pair.
        let journal = {
            let transaction = FileTransaction::open_existing_parent(&journal_path, clock);
            transaction.and_then(|transaction| read_queue(&transaction, clock))
        };
        let journal = match journal {
            Ok(journal) => journal,
            Err(error) => {
                let assigned_group_count =
                    array(reviewer.get("assignedGroupIds"), "assignedGroupIds")?.len();
                incomplete.push(json!({
                    "reviewerId": reviewer_id,
                    "attemptName": attempt_name,
                    "claimedAtUtc": claimed_at,
                    "state": "corruptJournal",
                    "completedGroupCount": 0,
                    "assignedGroupCount": assigned_group_count,
                    "remainingGroupCount": assigned_group_count,
                    "inProgressGroupId": null,
                    "error": error.to_string(),
                    "journalPath": path_text(&journal_path)?
                }));
                remaining.push(json!(reviewer_id));
                continue;
            }
        };
        let assigned = array(reviewer.get("assignedGroupIds"), "assignedGroupIds")?;
        if journal.get("kind").and_then(Value::as_str) != Some("fileGroups")
            || journal.get("assignedGroupIds") != reviewer.get("assignedGroupIds")
        {
            let completed_count = journal
                .get("completedGroupIds")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let error = if journal.get("kind").and_then(Value::as_str) != Some("fileGroups") {
                "journal kind is not fileGroups"
            } else {
                "journal assignments differ from the reviewer manifest"
            };
            incomplete.push(json!({
                "reviewerId": reviewer_id,
                "attemptName": attempt_name,
                "claimedAtUtc": claimed_at,
                "state": "corruptJournal",
                "completedGroupCount": completed_count,
                "assignedGroupCount": assigned.len(),
                "remainingGroupCount": assigned.len(),
                "inProgressGroupId": journal.get("inProgress").and_then(|v| v.get("groupId")),
                "error": error,
                "journalPath": path_text(&journal_path)?
            }));
            remaining.push(json!(reviewer_id));
            continue;
        }
        let completed_group_ids = array(journal.get("completedGroupIds"), "completedGroupIds")?;
        let item_count = array(journal.get("items"), "items")?.len();
        let pending = array(journal.get("pendingWriteups"), "pendingWriteups")?
            .iter()
            .filter(|entry| entry["status"] == "pending")
            .count();
        pending_writeups += pending;
        if let Some(failure) = journal
            .get("failure")
            .filter(|failure| !failure.is_null())
            .and_then(Value::as_str)
        {
            let failure_attempt = read_failure_attempt(&journal_path, failure, clock)?;
            if failure_attempt
                .as_deref()
                .zip(attempt_name.as_deref())
                .is_some_and(|(failure_attempt, current_attempt)| {
                    failure_attempt == current_attempt
                })
            {
                failed.push(json!({
                    "reviewerId": reviewer_id,
                    "attemptName": attempt_name,
                    "claimedAtUtc": claimed_at,
                    "error": failure,
                    "artifactPath": path_text(&journal_path)?
                }));
            } else {
                let assigned_group_count = assigned.len();
                incomplete.push(json!({
                    "reviewerId": reviewer_id,
                    "attemptName": attempt_name,
                    "claimedAtUtc": claimed_at,
                    "state": "inProgress",
                    "completedGroupCount": completed_group_ids.len(),
                    "assignedGroupCount": assigned_group_count,
                    "remainingGroupCount": item_count,
                    "inProgressGroupId": journal.get("inProgress").and_then(|v| v.get("groupId")),
                    "error": null,
                    "journalPath": path_text(&journal_path)?
                }));
            }
            remaining.push(json!(reviewer_id));
            continue;
        }
        let in_progress = journal
            .get("inProgress")
            .and_then(|value| value.get("groupId"));
        let complete = journal["detectionStatus"] == "complete";
        if complete {
            // Read the summary in its own scope so no artifact lock survives
            // into validate_reviewer's artifact-before-journal validation pair.
            let artifact_summary = (|| -> Result<Value, AppError> {
                let transaction = FileTransaction::open_existing_parent(&artifact_path, clock)?;
                let bytes = transaction
                    .read_bytes()?
                    .ok_or_else(|| invalid("Finding artifact is missing"))?;
                let artifact = parse_json(decode_text(&bytes)?.as_bytes())?;
                findings::validate_artifact(&artifact)?;
                Ok(json!({
                    "path": path_text(&artifact_path)?,
                    "focusArea": artifact.get("focusArea")
                }))
            })();
            let validation = artifact_summary.and_then(|artifact_summary| {
                validate_reviewer(
                    reviewer,
                    Some(&artifact_summary),
                    &group_index,
                    validated.filter(),
                    clock,
                )
            });
            match validation {
                Ok((None, false, _)) if item_count == 0 => {
                    if !is_excluded {
                        completed_ids.push(json!(reviewer_id));
                    }
                    continue;
                }
                Ok((Some(failure), _, _)) => {
                    failed.push(json!({
                        "reviewerId": reviewer_id,
                        "attemptName": attempt_name,
                        "claimedAtUtc": claimed_at,
                        "error": failure,
                        "artifactPath": path_text(&journal_path)?
                    }));
                    remaining.push(json!(reviewer_id));
                    continue;
                }
                Ok((None, _, _)) => {
                    let error =
                        "detection journal is signed complete but strict validation is incomplete";
                    incomplete.push(json!({
                        "reviewerId": reviewer_id,
                        "attemptName": attempt_name,
                        "claimedAtUtc": claimed_at,
                        "state": "inProgress",
                        "completedGroupCount": completed_group_ids.len(),
                        "assignedGroupCount": assigned.len(),
                        "remainingGroupCount": item_count,
                        "inProgressGroupId": in_progress,
                        "error": error,
                        "journalPath": path_text(&journal_path)?
                    }));
                    remaining.push(json!(reviewer_id));
                    continue;
                }
                Err(error) => {
                    incomplete.push(json!({
                        "reviewerId": reviewer_id,
                        "attemptName": attempt_name,
                        "claimedAtUtc": claimed_at,
                        "state": "inProgress",
                        "completedGroupCount": completed_group_ids.len(),
                        "assignedGroupCount": assigned.len(),
                        "remainingGroupCount": item_count,
                        "inProgressGroupId": in_progress,
                        "error": error.to_string(),
                        "journalPath": path_text(&journal_path)?
                    }));
                    remaining.push(json!(reviewer_id));
                    continue;
                }
            }
        }
        let completed_group_ids_text: Vec<_> = completed_group_ids
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let assessments = array(journal.get("assessments"), "assessments")?;
        let completed_only_exclusions = completed_group_ids_text.iter().all(|group_id| {
            assessments.iter().any(|assessment| {
                assessment["groupId"].as_str() == Some(*group_id)
                    && assessment["disposition"] == "excluded"
            }) && !assessments.iter().any(|assessment| {
                assessment["groupId"].as_str() == Some(*group_id)
                    && assessment["disposition"] != "excluded"
            })
        });
        let state = detection_incomplete_state(
            item_count,
            assigned.len(),
            completed_group_ids.len(),
            completed_only_exclusions,
            in_progress.is_some(),
        );
        incomplete.push(json!({
            "reviewerId": reviewer_id,
            "attemptName": attempt_name,
            "claimedAtUtc": claimed_at,
            "state": state,
            "completedGroupCount": completed_group_ids.len(),
            "assignedGroupCount": assigned.len(),
            "remainingGroupCount": item_count,
            "inProgressGroupId": in_progress,
            "error": null,
            "journalPath": path_text(&journal_path)?
        }));
        remaining.push(json!(reviewer_id));
    }
    for id in queued_ids {
        if !reported_queued_ids
            .iter()
            .any(|reported| reported == id.as_str())
        {
            reported_queued_ids.push(json!(id));
            remaining.push(json!(id));
        }
    }
    let completed: HashSet<_> = completed_ids
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    Ok(json!({
        "schemaVersion": 1,
        "phase": "detection",
        "manifestPath": path_text(&manifest_path)?,
        "counts": {
            "total": excluded + review_count,
            "excluded": excluded,
            "review": review_count,
            "queued": reported_queued_ids.len(),
            "completed": completed_ids.len(),
            "incomplete": incomplete.len(),
            "failed": failed.len(),
            "pendingWriteups": pending_writeups
        },
        "queuedReviewerIds": reported_queued_ids,
        "completedReviewerIds": completed_ids,
        "failedReviewers": failed,
        "incompleteReviewers": incomplete,
        "remainingIncompleteIds": remaining,
        "allComplete": reported_queued_ids.is_empty() && incomplete.is_empty() && failed.is_empty(),
        "dispatchTelemetry": dispatch_telemetry(
            claims,
            &["reviewerId"],
            &completed,
            clock,
        )?
    }))
}

/// Selects the replayable in-flight state without treating prior exclusions as work.
fn detection_incomplete_state(
    item_count: usize,
    assigned_count: usize,
    completed_count: usize,
    completed_only_exclusions: bool,
    has_in_progress: bool,
) -> &'static str {
    if !has_in_progress
        && item_count.saturating_add(completed_count) == assigned_count
        && completed_only_exclusions
    {
        "claimedUnstarted"
    } else if item_count == 0 && !has_in_progress && completed_count == assigned_count {
        "exhaustedUnsigned"
    } else {
        "inProgress"
    }
}

/// Reports Phase 2C materialization progress without changing review state.
pub fn writeup_status(manifest_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let manifest_path = full_path(manifest_path)?;
    let validated = read_manifest(&manifest_path, clock)?;
    let manifest = validated.as_value();
    let inputs = read_inputs(
        Path::new(nonblank(manifest.get("inventoryPath"), "inventoryPath")?),
        Path::new(nonblank(manifest.get("fileGroupsPath"), "fileGroupsPath")?),
        clock,
    )?;
    let group_index = index_groups(&inputs.groups)?;
    let dispatch_path = Path::new(nonblank(
        manifest.get("focusAreaQueuePath"),
        "focusAreaQueuePath",
    )?);
    // The snapshot is sufficient after the read; release the dispatch lock before
    // acquiring reviewer artifact and journal locks so status waits cannot block
    // dispatch replacement while holding its prerequisite lock.
    let dispatch = {
        let dispatch_transaction = FileTransaction::open_existing_parent(dispatch_path, clock)?;
        read_queue(&dispatch_transaction, clock)?
    };
    if dispatch["kind"] != "focusAreas" {
        return Err(invalid("Review dispatch queue kind changed"));
    }
    let queued_ids: Vec<_> = array(dispatch.get("items"), "items")?
        .iter()
        .map(|item| nonblank(item.get("reviewerId"), "reviewerId").map(str::to_owned))
        .collect::<Result<_, _>>()?;
    let queued: HashSet<_> = queued_ids.iter().map(String::as_str).collect();
    let mut pending_writeups = Vec::new();
    let mut incomplete_detection = Vec::new();
    let mut materialized_count = 0_usize;
    let mut completed = HashSet::new();
    let reviewers = array(manifest.get("reviewers"), "reviewers")?;
    let reviewer_ids: HashSet<_> = reviewers
        .iter()
        .filter_map(|reviewer| reviewer.get("reviewerId").and_then(Value::as_str))
        .collect();
    for id in &queued_ids {
        if !reviewer_ids.contains(id.as_str()) {
            incomplete_detection.push(json!(id));
        }
    }
    for reviewer in reviewers {
        let reviewer_id = nonblank(reviewer.get("reviewerId"), "reviewerId")?;
        let artifact_path = Path::new(nonblank(reviewer.get("artifactPath"), "artifactPath")?);
        let Ok(artifact_transaction) = FileTransaction::open_existing_parent(artifact_path, clock)
        else {
            incomplete_detection.push(json!(reviewer_id));
            continue;
        };
        let artifact = artifact_transaction
            .read_bytes()
            .and_then(|bytes| bytes.ok_or_else(|| invalid("Finding artifact is missing")))
            .and_then(|bytes| {
                let artifact = parse_json(decode_text(&bytes)?.as_bytes())?;
                findings::validate_artifact(&artifact)?;
                Ok(artifact)
            });
        let journal_path = Path::new(nonblank(
            reviewer.get("fileGroupQueuePath"),
            "fileGroupQueuePath",
        )?);
        let journal = {
            let transaction = FileTransaction::open_existing_parent(journal_path, clock);
            transaction.and_then(|transaction| read_queue(&transaction, clock))
        };
        let Ok(journal) = journal else {
            incomplete_detection.push(json!(reviewer_id));
            continue;
        };
        if journal.get("kind").and_then(Value::as_str) != Some("fileGroups") {
            incomplete_detection.push(json!(reviewer_id));
            continue;
        }
        let artifact_valid = match artifact {
            Ok(artifact) => {
                let expected_reviewer = nonblank(reviewer.get("reviewerId"), "reviewerId")?;
                let expected_focus = nonblank(reviewer.get("focusArea"), "focusArea")?;
                artifact.get("reviewerId").and_then(Value::as_str) == Some(expected_reviewer)
                    && artifact
                        .get("focusArea")
                        .and_then(Value::as_str)
                        .is_some_and(|actual| same_focus_area_identity(actual, expected_focus))
                    && validate_locked_reviewer_completion(
                        reviewer,
                        &journal,
                        &artifact,
                        artifact_path,
                        &group_index,
                        validated.filter(),
                        clock,
                    )
                    .is_ok()
            }
            Err(_) => false,
        };
        let detection_complete = journal["detectionStatus"] == "complete"
            && journal.get("failure").is_some_and(Value::is_null)
            && !queued.contains(reviewer_id)
            && artifact_valid;
        if !detection_complete {
            incomplete_detection.push(json!(reviewer_id));
        }
        for entry in array(journal.get("pendingWriteups"), "pendingWriteups")? {
            match entry.get("status").and_then(Value::as_str) {
                Some("materialized") => {
                    materialized_count += 1;
                    completed.insert(format!(
                        "{}\0{}",
                        reviewer_id,
                        nonblank(entry.get("writeupId"), "writeupId")?
                    ));
                }
                Some("pending") => pending_writeups.push(json!({
                    "reviewerId": reviewer_id,
                    "writeupId": entry["writeupId"],
                    "groupId": entry["groupId"]
                })),
                _ => return Err(invalid("Reviewer journal has invalid writeup status")),
            }
        }
    }
    let pending_count = pending_writeups.len();
    let claims = worker_input::read_writeup_dispatch_claims_for_telemetry(&manifest_path, clock)?;
    Ok(json!({
        "schemaVersion": 1,
        "phase": "writeups",
        "manifestPath": path_text(&manifest_path)?,
        "counts": {
            "totalWriteups": materialized_count + pending_count,
            "materialized": materialized_count,
            "pending": pending_count
        },
        "incompleteDetectionReviewerIds": incomplete_detection,
        "remainingPendingWriteups": pending_writeups,
        "allComplete": incomplete_detection.is_empty() && pending_writeups.is_empty(),
        "dispatchTelemetry": dispatch_telemetry(
            &claims,
            &["reviewerId", "writeupId"],
            &completed,
            clock,
        )?
    }))
}

/// Projects latest claims and attempt-local activity without changing dispatch state.
pub(crate) fn dispatch_telemetry(
    claims: &[Value],
    identity_fields: &[&str],
    completed: &HashSet<String>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let now = i128::from(clock.now().as_millisecond());
    let mut observations = Vec::with_capacity(claims.len());
    for claim in claims {
        let identity = identity_fields
            .iter()
            .map(|field_name| nonblank(claim.get(field_name), field_name))
            .collect::<Result<Vec<_>, AppError>>()?
            .join("\0");
        let claimed_at = timestamp_millis(nonblank(claim.get("claimedAtUtc"), "claimedAtUtc")?)?;
        let diagnostics = claim
            .get("attemptDirectory")
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
            .and_then(|path| read_dispatch_diagnostics(Path::new(path), clock))
            .and_then(Result::ok)
            .unwrap_or(DispatchDiagnostics {
                started_at: None,
                completed_at: None,
            });
        let completed_at = diagnostics.completed_at.or(claim
            .get("completedAtUtc")
            .and_then(Value::as_str)
            .map(timestamp_millis)
            .transpose()?);
        let completed = completed.contains(&identity);
        // A completed attempt without durable terminal telemetry has no
        // observable occupancy end. Keep its count and claim latency, but make
        // its occupancy interval empty rather than extending history to now.
        let ended_at = completed_at
            .unwrap_or(if completed { claimed_at } else { now })
            .max(claimed_at);
        observations.push(DispatchObservation {
            claimed_at,
            started_at: diagnostics.started_at,
            ended_at,
            completed,
        });
    }
    Ok(dispatch_telemetry_from_observations(&observations))
}

/// Reads optional attempt-local timestamps without changing diagnostics.
fn read_dispatch_diagnostics(
    attempt_directory: &Path,
    clock: &dyn Clock,
) -> Option<Result<DispatchDiagnostics, AppError>> {
    let path = attempt_directory.join("input-diagnostics.json");
    if path.try_exists().ok() != Some(true) {
        return None;
    }
    Some((|| {
        let bytes = read_bytes(&path, clock)?
            .ok_or_else(|| invalid("Input diagnostics disappeared during status projection"))?;
        let value = parse_workflow_json(&bytes)?;
        let started = value
            .get("firstActivityAtUtc")
            .and_then(Value::as_str)
            .map(timestamp_millis)
            .transpose()?;
        let completed = value
            .get("completedAtUtc")
            .and_then(Value::as_str)
            .map(timestamp_millis)
            .transpose()?;
        Ok(DispatchDiagnostics {
            started_at: started,
            completed_at: completed,
        })
    })())
}

/// Parses one persisted UTC timestamp into millisecond units.
fn timestamp_millis(value: &str) -> Result<i128, AppError> {
    Timestamp::from_str(value)
        .map(|timestamp| i128::from(timestamp.as_millisecond()))
        .map_err(|error| invalid(&format!("Invalid dispatch timestamp: {error}")))
}

/// Computes interval metrics from validated attempt observations.
fn dispatch_telemetry_from_observations(observations: &[DispatchObservation]) -> Value {
    let mut starts = observations
        .iter()
        .filter_map(|observation| {
            observation
                .started_at
                .map(|started| started.saturating_sub(observation.claimed_at).max(0))
        })
        .collect::<Vec<_>>();
    starts.sort_unstable();

    let mut events = Vec::with_capacity(observations.len().saturating_mul(2));
    for observation in observations {
        if observation.claimed_at >= observation.ended_at {
            continue;
        }
        events.push((observation.claimed_at, 1_i32));
        events.push((observation.ended_at, -1_i32));
    }
    events.sort_unstable_by_key(|(time, delta)| (*time, *delta));
    let mut active = 0_i32;
    let mut max_concurrency = 0_i32;
    let mut vacant_since = Vec::new();
    let mut vacancy_gaps = Vec::new();
    let mut empty_pool_since = None;
    let mut empty_pool_gaps = Vec::new();
    for (time, delta) in events {
        active = active.saturating_add(delta);
        if delta > 0 {
            if !vacant_since.is_empty() {
                vacancy_gaps.push(time.saturating_sub(vacant_since.remove(0)).max(0));
            }
            if let Some(start) = empty_pool_since.take() {
                let gap = time.saturating_sub(start).max(0);
                if gap > 0 {
                    empty_pool_gaps.push(gap);
                }
            }
            max_concurrency = max_concurrency.max(active);
        } else {
            vacant_since.push(time);
            vacant_since.sort_unstable();
            if active == 0 && empty_pool_since.is_none() {
                empty_pool_since = Some(time);
            }
        }
    }
    vacancy_gaps.sort_unstable();
    empty_pool_gaps.sort_unstable();
    json!({
        "observationScope": "latestClaimPerWorkItem",
        "totalClaimed": observations.len(),
        "totalCompleted": observations.iter().filter(|observation| observation.completed).count(),
        "maxObservedConcurrency": max_concurrency,
        "medianClaimToStartMs": median_milliseconds(&starts),
        "maxClaimToStartMs": starts.last().copied(),
        "medianVacancyToNextClaimMs": if observations.len() < 2 {
            None
        } else if vacancy_gaps.is_empty() {
            Some(0)
        } else {
            median_milliseconds(&vacancy_gaps)
        },
        "maxVacancyToNextClaimMs": if observations.len() < 2 {
            None
        } else if vacancy_gaps.is_empty() {
            Some(0)
        } else {
            vacancy_gaps.last().copied()
        },
        "emptyPoolGapCount": empty_pool_gaps.len(),
        "maxEmptyPoolGapMs": empty_pool_gaps.last().copied().unwrap_or(0)
    })
}

/// Selects a median from sorted millisecond durations.
fn median_milliseconds(values: &[i128]) -> Option<i128> {
    let upper = values.len().div_euclid(2);
    if values.len().rem_euclid(2) == 1 {
        return values.get(upper).copied();
    }
    values
        .get(upper.saturating_sub(1))
        .zip(values.get(upper))
        .map(|(left, right)| left.saturating_add(*right).div_euclid(2))
}

/// Extracts nullable attempt metadata from a coordinator claim.
fn claim_metadata(claim: Option<&Value>) -> (Option<String>, Option<String>) {
    (
        claim
            .and_then(|claim| claim.get("attemptName"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        claim
            .and_then(|claim| claim.get("claimedAtUtc"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    )
}

/// Applies strict reviewer completion checks to an artifact and journal already locked in order.
fn validate_locked_reviewer_completion(
    reviewer: &Value,
    journal: &Value,
    artifact: &Value,
    artifact_path: &Path,
    group_index: &HashMap<&str, &Value>,
    filter: &FilterMatrixIndex,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    if journal.get("assignedGroupIds") != reviewer.get("assignedGroupIds") {
        return Err(invalid(
            "Journal assignments differ from the reviewer manifest",
        ));
    }
    if artifact["reviewerId"] != reviewer["reviewerId"] {
        return Err(invalid(
            "Reviewer artifact reviewerId does not match manifest",
        ));
    }
    let expected_focus = validate_focus_area_assignment(reviewer)?;
    let actual_focus = artifact
        .get("focusArea")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Reviewer artifact lacks focusArea"))?;
    if !same_focus_area_identity(actual_focus, expected_focus) {
        return Err(invalid(
            "Reviewer artifact focusArea does not match manifest",
        ));
    }
    findings::validate_queue_with_artifact(journal, false, Some((artifact_path, artifact)), clock)?;
    findings::validate_queue_artifact(journal, artifact, artifact_path)?;
    validate_coverage_with_index(journal, group_index, false)?;
    validate_reviewer_filter(reviewer, journal, artifact, filter, clock)?;
    findings::require_detection_complete(journal)
}

/// Checks one manifest assignment while retaining its artifact-before-journal locks.
fn validate_reviewer(
    reviewer: &Value,
    artifact_summary: Option<&Value>,
    group_index: &HashMap<&str, &Value>,
    filter: &FilterMatrixIndex,
    clock: &dyn Clock,
) -> Result<(Option<String>, bool, usize), AppError> {
    let focus_path = validate_focus_area_assignment(reviewer)?;
    let artifact_path = artifact_summary
        .and_then(|artifact| artifact.get("path"))
        .and_then(Value::as_str);
    let artifact_transaction = artifact_path
        .map(|path| FileTransaction::open_existing_parent(Path::new(path), clock))
        .transpose()?;
    let journal_path = Path::new(nonblank(
        reviewer.get("fileGroupQueuePath"),
        "fileGroupQueuePath",
    )?);
    if artifact_path.is_some_and(|path| same_lock(Path::new(path), journal_path)) {
        return Err(invalid("Artifact and journal paths must differ"));
    }
    let journal_transaction = FileTransaction::open_existing_parent(journal_path, clock)?;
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
    let pending_writeup_count = array(journal.get("pendingWriteups"), "pendingWriteups")?
        .iter()
        .filter(|entry| entry["status"] == "pending")
        .count();
    if failure.is_some() {
        return Ok((failure, false, pending_writeup_count));
    }
    let detection_incomplete = journal["detectionStatus"] != "complete";
    if detection_incomplete {
        return Ok((None, true, pending_writeup_count));
    }
    let Some(artifact_summary) = artifact_summary else {
        return Ok((failure, detection_incomplete, pending_writeup_count));
    };
    let actual_focus = artifact_summary
        .get("focusArea")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Finding artifact lacks focusArea"))?;
    if !same_focus_area_identity(actual_focus, focus_path) {
        return Err(invalid(&format!(
            "Finding artifact field 'focusArea' mismatched: expected '{focus_path}', actual '{actual_focus}'"
        )));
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
    if artifact["reviewerId"] != reviewer["reviewerId"] {
        return Err(invalid(&format!(
            "Finding artifact field 'reviewerId' mismatched: expected '{}', actual '{}'",
            reviewer["reviewerId"].as_str().unwrap_or_default(),
            artifact["reviewerId"].as_str().unwrap_or_default()
        )));
    }
    let expected_focus = reviewer["focusArea"].as_str().unwrap_or_default();
    let actual_focus = artifact["focusArea"].as_str().unwrap_or_default();
    if !same_focus_area_identity(actual_focus, expected_focus) {
        return Err(invalid(&format!(
            "Finding artifact field 'focusArea' mismatched: expected '{expected_focus}', actual '{actual_focus}'"
        )));
    }
    let artifact_path = artifact_path.ok_or_else(|| invalid("Finding artifact missing"))?;
    findings::validate_queue_with_artifact(
        &journal,
        false,
        Some((Path::new(artifact_path), &artifact)),
        clock,
    )?;
    findings::validate_queue_artifact(&journal, &artifact, Path::new(artifact_path))?;
    validate_coverage_with_index(&journal, group_index, false)?;
    validate_reviewer_filter(reviewer, &journal, &artifact, filter, clock)?;
    Ok((failure, detection_incomplete, pending_writeup_count))
}

/// Reads the exact focus-area path carried by the sealed manifest assignment.
fn validate_focus_area_assignment(reviewer: &Value) -> Result<&str, AppError> {
    nonblank(reviewer.get("focusArea"), "focusArea")
}

/// Checks one reviewer's precompleted evidence against the copied filter matrix.
fn validate_reviewer_filter(
    reviewer: &Value,
    journal: &Value,
    artifact: &Value,
    filter: &FilterMatrixIndex,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let focus_area_id = nonblank(reviewer.get("focusAreaId"), "focusAreaId")?;
    let focus_text = read_text(
        Path::new(nonblank(reviewer.get("focusArea"), "focusArea")?),
        clock,
    )?;
    let title = focus_title(&focus_text);
    let filter_scope =
        format!("Semantic relevance filter (precursor matrix): {title} ({focus_area_id})");
    let assigned = array(reviewer.get("assignedGroupIds"), "assignedGroupIds")?;
    let assessments = array(journal.get("assessments"), "assessments")?;
    for group_id in assigned.iter().filter_map(Value::as_str) {
        let group = filter
            .groups
            .get(group_id)
            .ok_or_else(|| invalid("Filter matrix omits reviewer group"))?;
        let decision = group
            .decisions
            .get(focus_area_id)
            .ok_or_else(|| invalid("Filter matrix omits reviewer pair"))?;
        if !decision.relevant {
            if reviewer["shardIndex"] != 1 {
                return Err(invalid("Precursor exclusions must belong to shard 1"));
            }
            let expected: HashSet<_> = group
                .files
                .iter()
                .filter_map(|file| file["path"].as_str())
                .collect();
            let actual: HashSet<_> = assessments
                .iter()
                .filter(|assessment| assessment["groupId"] == group_id)
                .filter_map(|assessment| assessment["path"].as_str())
                .collect();
            if actual != expected {
                return Err(invalid("Precursor exclusion does not cover every file"));
            }
            for assessment in assessments
                .iter()
                .filter(|assessment| assessment["groupId"] == group_id)
            {
                if assessment["disposition"] != "excluded"
                    || assessment["scope"] != filter_scope
                    || assessment["reason"] != decision.reason
                {
                    return Err(invalid("Precursor exclusion evidence changed"));
                }
            }
        }
    }
    if reviewer["dispatch"] == "excluded"
        && (!array(artifact.get("findings"), "findings")?.is_empty()
            || journal["detectionStatus"] != "complete")
    {
        return Err(invalid(
            "Zero-match reviewer is not a completed empty artifact",
        ));
    }
    for assessment in assessments.iter().filter(|assessment| {
        assessment["scope"]
            .as_str()
            .is_some_and(|scope| scope.starts_with("Semantic relevance filter"))
    }) {
        let group_id = nonblank(assessment.get("groupId"), "groupId")?;
        let group = filter
            .groups
            .get(group_id)
            .ok_or_else(|| invalid("Precursor assessment names an unknown group"))?;
        let decision = group
            .decisions
            .get(focus_area_id)
            .ok_or_else(|| invalid("Precursor assessment lacks matrix pair"))?;
        if decision.relevant {
            return Err(invalid(
                "Precursor assessment tampered into a selected pair",
            ));
        }
    }
    Ok(())
}

/// Publishes a new record without allowing an existing one to be reset.
fn write_new(path: &Path, value: &Value, clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(path, clock)?;
    if transaction.read_bytes()?.is_some() {
        return Err(invalid("Review-work destination already exists"));
    }
    publish(&transaction, value)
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
    groups: Value,
}

/// Loads and validates immutable input snapshots before a transaction.
fn read_inputs(inventory: &Path, groups: &Path, clock: &dyn Clock) -> Result<Inputs, AppError> {
    let inventory_text = read_text(inventory, clock)?;
    let groups_text = read_text(groups, clock)?;
    let files = parse_json(inventory_text.as_bytes())?;
    validate_inventory(&files)?;
    let groups = parse_json(groups_text.as_bytes())?;
    validate_groups(&groups, &files)?;
    Ok(Inputs { groups })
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
pub(crate) fn validate_inventory(files: &Value) -> Result<(), AppError> {
    let files = array(Some(files), "inventory")?;
    if files.is_empty() {
        return Err(invalid("Inventory must not be empty"));
    }
    let mut seen = HashSet::new();
    for (index, file) in files.iter().enumerate() {
        let file = object(file, &["path", "sizeBytes", "change"])?;
        let raw_path = file.get("path").and_then(Value::as_str);
        let path = match absolute_path(file.get("path"), "path") {
            Ok(path) => path,
            Err(error) => {
                if let Some(raw) = raw_path {
                    return Err(caused_by(
                        classification(&error),
                        format!(
                            "Inventory entry [{index}] field 'path' must be an absolute path, got '{raw}'"
                        ),
                        error,
                    )
                    .into());
                }
                return Err(caused_by(
                    classification(&error),
                    format!(
                        "Inventory entry [{index}] field 'path' must be an absolute path, got missing or invalid value"
                    ),
                    error,
                )
                .into());
            }
        };
        if !seen.insert(normalize_path(Path::new(path))) {
            return Err(invalid(&format!(
                "Inventory entry [{index}] repeats path '{path}'"
            )));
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
    let transaction = if resume {
        FileTransaction::open_existing_parent(&path, clock)?
    } else {
        FileTransaction::open(&path, clock)?
    };
    let mut queue = match transaction.read_bytes()? {
        Some(bytes) => {
            if !resume {
                return Err(invalid(
                    "Journal already exists; explicit resume is required",
                ));
            }
            let queue = parse_json(decode_text(&bytes)?.as_bytes())?;
            findings::validate_queue(&queue, false, clock)?;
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
            json!({"schemaVersion":7, "kind":"fileGroups", "detectionStatus":"open", "assignedGroupIds":assigned_group_ids, "items":inputs.groups, "inProgress":null, "completedGroupIds":[], "assessments":[], "failure":null, "batchReceipts":[], "pendingWriteups":[], "repairWriteupIds":[]})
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
        "remainingCount":array(queue.get("items"), "items")?.len()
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
    progress_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let progress_status = progress_path
        .map(worker_input::probe_file_status)
        .transpose()?;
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
    let artifact_transaction = if resume {
        let artifact_directory = artifact_path
            .parent()
            .ok_or_else(|| invalid("Artifact path requires a parent directory"))?;
        match fs::metadata(artifact_directory) {
            Ok(metadata) if metadata.is_dir() => {
                // Existing artifact parents never need creation during resume.
                let queue_directory = queue_path
                    .parent()
                    .ok_or_else(|| invalid("Journal path requires a parent directory"))?;
                require_existing_directory(queue_directory)?;
                FileTransaction::open_existing_parent(&artifact_path, clock)?
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                // Inspect journaled progress before creating a misspelled artifact directory.
                let Some(bytes) = read_bytes(&queue_path, clock)? else {
                    return Err(invalid(
                        "Cannot resume a reviewer because its journal is missing",
                    ));
                };
                let queue = parse_json(decode_text(&bytes)?.as_bytes())?;
                findings::validate_queue(&queue, false, clock)?;
                validate_coverage(&queue, &inputs.groups, false)?;
                if !array(queue.get("completedGroupIds"), "completedGroupIds")?.is_empty()
                    || queue.get("inProgress") != Some(&Value::Null)
                {
                    require_existing_directory(artifact_directory)?;
                }

                FileTransaction::open(&artifact_path, clock)?
            }
            Ok(_) | Err(_) => {
                require_existing_directory(artifact_directory)?;
                FileTransaction::open_existing_parent(&artifact_path, clock)?
            }
        }
    } else {
        FileTransaction::open(&artifact_path, clock)?
    };
    let existing_artifact = artifact_transaction.read_bytes()?;
    let queue_transaction = if resume {
        FileTransaction::open_existing_parent(&queue_path, clock)?
    } else {
        FileTransaction::open(&queue_path, clock)?
    };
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
            validate_coverage(&queue, &inputs.groups, false)?;
            queue
        }
        None if resume => {
            return Err(invalid(
                "Cannot resume a reviewer because its journal is missing",
            ));
        }
        None => json!({
            "schemaVersion":7, "kind":"fileGroups", "detectionStatus":"open", "assignedGroupIds":group_ids(&inputs.groups)?,
            "items":inputs.groups,
            "inProgress":null, "completedGroupIds":[], "assessments":[],
            "failure":null, "batchReceipts":[],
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
    let (artifact, resumed_existing) = if let Some(bytes) = existing_artifact {
        if !resume {
            return Err(invalid(
                "Finding artifact already exists; explicit resume is required",
            ));
        }
        let artifact = parse_json(decode_text(&bytes)?.as_bytes())?;
        findings::validate_artifact(&artifact)?;
        if artifact["kind"] != "reviewer" {
            return Err(invalid("Reviewer artifact kind does not match reviewer"));
        }
        let actual_reviewer = artifact["reviewerId"].as_str().unwrap_or_default();
        if actual_reviewer != reviewer_id {
            return Err(invalid(&format!(
                "Reviewer field 'reviewerId' mismatched: expected '{reviewer_id}', actual '{actual_reviewer}'"
            )));
        }
        let actual_focus = artifact["focusArea"].as_str().unwrap_or_default();
        if !same_focus_area_identity(actual_focus, focus_area) {
            return Err(invalid(&format!(
                "Reviewer field 'focusArea' mismatched: expected '{focus_area}', actual '{actual_focus}'"
            )));
        }
        (artifact, true)
    } else {
        (
            json!({
                "schemaVersion":3, "kind":"reviewer", "reviewerId":reviewer_id,
                "focusArea":focus_area, "findings":[],
                "writeupReceipts":[]
            }),
            false,
        )
    };
    findings::validate_artifact(&artifact)?;
    let detection_complete = queue["detectionStatus"] == "complete";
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
    if detection_complete && !journal_was_missing {
        findings::validate_queue_with_artifact(
            &queue,
            false,
            Some((&artifact_path, &artifact)),
            clock,
        )?;
        findings::require_detection_complete(&queue)?;
    }
    let item = if detection_complete {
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
    if !resumed_existing {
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
    let mut result = json!({
        "artifactPath": path_text(&artifact_path)?,
        "detectionStatus": queue["detectionStatus"],
        "findingCount": array(artifact.get("findings"), "findings")?.len(),
        "resumedExisting": resumed_existing,
        "queuePath": path_text(&queue_path)?,
        "groupCount": array(queue.get("assignedGroupIds"), "assignedGroupIds")?.len(),
        "fileCount": assigned_file_count(&queue, &inputs.groups)?,
        "completedGroupCount": array(queue.get("completedGroupIds"), "completedGroupIds")?.len(),
        "remainingCount": array(queue.get("items"), "items")?.len(),
        "pendingWriteupCount": pending_writeup_count,
        "exhausted": exhausted,
        "item": item
    });
    if let Some(path) = progress_path {
        result["progressPath"] = json!(path_text(&full_path(path)?)?);
        result["progressExists"] = json!(progress_status.is_some_and(|status| status.0));
    }
    Ok(result)
}

/// Claims the next work item, replaying an unfinished private claim.
///
/// # Errors
///
/// Returns an error for missing, failed, or malformed queue state.
pub fn next(queue: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let path = full_path(queue)?;
    let transaction = FileTransaction::open_existing_parent(&path, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
    ensure_not_failed(&queue)?;
    if queue["kind"] == "fileGroups" && !queue["inProgress"].is_null() {
        return Ok(
            json!({"exhausted":false,"item":queue["inProgress"],"remainingCount":array(queue.get("items"), "items")?.len()}),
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
    } else if queue["kind"] == "focusAreas" {
        queue["claimed"]
            .as_array_mut()
            .ok_or_else(|| invalid("Missing claimed reviewers"))?
            .push(json!({
                "reviewerId": item["reviewerId"],
                "attemptName": null,
                "attemptDirectory": null,
                "assignmentPath": null,
                "claimedAtUtc": clock.now().to_string()
            }));
    } else if queue["kind"] == "filterGroups" {
        queue["claimed"]
            .as_array_mut()
            .ok_or_else(|| invalid("Missing claimed filter groups"))?
            .push(json!({
                "groupId": item["groupId"],
                "decisionPath": item["decisionPath"],
                "attemptName": null,
                "attemptDirectory": null,
                "assignmentPath": null,
                "claimedAtUtc": clock.now().to_string()
            }));
    }
    publish(&transaction, &queue)?;
    Ok(
        json!({"exhausted":false,"item":item,"remainingCount":array(queue.get("items"), "items")?.len()}),
    )
}

/// Records a failure without modifying claims, assessments, or findings.
///
/// # Errors
///
/// Returns an error for invalid state or an empty reason.
pub fn set_failure(queue: &Path, reason: &str, clock: &dyn Clock) -> Result<Value, AppError> {
    set_failure_inner(queue, reason, None, clock)
}

/// Records a failure tied to the worker attempt that produced it.
///
/// # Errors
///
/// Returns an error for invalid state, invalid attempt identity, or an empty reason.
pub fn set_failure_for_attempt(
    queue: &Path,
    claims_queue: &Path,
    reviewer_id: &str,
    attempt_key: &str,
    reason: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if reviewer_id.trim().is_empty() {
        return Err(invalid("Failure reviewer ID cannot be empty"));
    }
    set_failure_inner(
        queue,
        reason,
        Some((claims_queue, reviewer_id, attempt_key)),
        clock,
    )
}

/// Records a failure after optionally retaining authoritative attempt ownership.
fn set_failure_inner(
    queue: &Path,
    reason: &str,
    ownership: Option<(&Path, &str, &str)>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if reason.trim().is_empty() {
        return Err(invalid("Failure requires a reason"));
    }
    if ownership.is_some_and(|(_, _, attempt_key)| attempt_key.trim().is_empty()) {
        return Err(invalid("Failure attempt key cannot be empty"));
    }
    let path = full_path(queue)?;
    // The coordinator claim is the authority for replacement ownership. Retain
    // it before the private journal so a replacement publication either
    // precedes this operation or waits for it, never leaving a post-claim race.
    let claim_transaction = if let Some((claims_queue, _, _)) = ownership {
        Some(FileTransaction::open_existing_parent(
            &full_path(claims_queue)?,
            clock,
        )?)
    } else {
        None
    };
    let current_attempt = if let (Some((_, reviewer_id, attempt_key)), Some(transaction)) =
        (ownership, claim_transaction.as_ref())
    {
        let claims_bytes = transaction
            .read_bytes()?
            .ok_or_else(|| invalid("Failure ownership requires a published coordinator queue"))?;
        let claims_queue = parse_workflow_json(&claims_bytes)?;
        let claims = dispatch_ledger::reviewer_claims_from_queue(&claims_queue)?;
        let current = claims
            .iter()
            .find(|claim| claim.work_item_key == reviewer_id)
            .ok_or_else(|| invalid("Failure reviewer lacks a durable coordinator claim"))?;
        if current.attempt_key != attempt_key {
            let stale_path = stale_failure_artifact_path(&path, attempt_key);
            let stale_transaction = FileTransaction::open(&stale_path, clock)?;
            let failure_record = ReviewerStaleFailureArtifact {
                schema_version: 1,
                attempt_key: attempt_key.to_owned(),
                active_attempt_key: current.attempt_key.clone(),
                reason: reason.to_owned(),
            };
            let existing = stale_transaction
                .read_bytes()?
                .map(|bytes| {
                    let existing: ReviewerStaleFailureArtifact = serde_json::from_slice(&bytes)
                        .map_err(|error| {
                            invalid(&format!("Invalid stale reviewer failure artifact: {error}"))
                        })?;
                    if existing.schema_version != 1 {
                        return Err(invalid(
                            "Stale reviewer failure artifact schema is incompatible",
                        ));
                    }
                    Ok(existing)
                })
                .transpose()?;
            if existing.as_ref() != Some(&failure_record) {
                stale_transaction.write_bytes(&serde_json::to_vec(&failure_record)?)?;
            }
            return Ok(json!({
                "status":"RecordedStale",
                "queuePath":path_text(&path)?,
                "reason":reason,
                "attemptKey":attempt_key,
                "activeAttemptKey":current.attempt_key
            }));
        }
        Some(current.attempt_key.clone())
    } else {
        None
    };
    let transaction = FileTransaction::open_existing_parent(&path, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
    if queue["kind"] != "fileGroups" {
        return Err(invalid("Failure requires a private journal"));
    }
    let failure_path = failure_artifact_path(&path);
    let failure_transaction = FileTransaction::open(&failure_path, clock)?;
    let failure_record = ReviewerFailureArtifact {
        schema_version: 1,
        attempt_key: current_attempt,
        reason: reason.to_owned(),
    };
    let existing = failure_transaction
        .read_bytes()?
        .map(|bytes| {
            let existing: ReviewerFailureArtifact = serde_json::from_slice(&bytes)
                .map_err(|error| invalid(&format!("Invalid reviewer failure artifact: {error}")))?;
            if existing.schema_version != 1 {
                return Err(invalid("Reviewer failure artifact schema is incompatible"));
            }
            Ok(existing)
        })
        .transpose()?;
    if existing.as_ref() != Some(&failure_record) {
        failure_transaction.write_bytes(&serde_json::to_vec(&failure_record)?)?;
    }
    if queue["failure"] != reason {
        queue["failure"] = json!(reason);
        queue["detectionStatus"] = json!("open");
        publish(&transaction, &queue)?;
    }
    Ok(json!({"status":"Failed","queuePath":path_text(&path)?,"reason":reason}))
}

fn stale_failure_artifact_path(queue: &Path, attempt_key: &str) -> PathBuf {
    let name = queue
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("reviewer.json");
    queue.with_file_name(format!(
        "{}.failure-{}.json",
        name.strip_suffix(".json").unwrap_or(name),
        bytes_hash(attempt_key.as_bytes())
    ))
}

fn failure_artifact_path(queue: &Path) -> PathBuf {
    let name = queue
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("reviewer.json");
    queue.with_file_name(format!(
        "{}.failure.json",
        name.strip_suffix(".json").unwrap_or(name)
    ))
}

fn read_failure_attempt(
    queue: &Path,
    journal_failure: &str,
    clock: &dyn Clock,
) -> Result<Option<String>, AppError> {
    let path = failure_artifact_path(queue);
    let Some(bytes) = read_bytes(&path, clock)? else {
        return Ok(None);
    };
    let record: ReviewerFailureArtifact = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(&format!("Invalid reviewer failure artifact: {error}")))?;
    if record.schema_version != 1 {
        return Err(invalid("Reviewer failure artifact schema is incompatible"));
    }
    if record.reason != journal_failure {
        return Err(invalid(
            "Reviewer failure artifact disagrees with the journal failure",
        ));
    }
    match record.attempt_key {
        None => Ok(None),
        Some(attempt_key) if !attempt_key.trim().is_empty() => Ok(Some(attempt_key)),
        Some(_) => Err(invalid(
            "Reviewer failure artifact has an invalid attempt key",
        )),
    }
}

/// Signs off one reviewer shard after all assigned detection work is durable.
///
/// The operation retains the artifact lock before the journal lock and validates
/// immutable bindings before publishing the Phase 2B signoff.
///
/// # Errors
///
/// Returns an error for incomplete coverage, a failed journal, or stale bindings.
pub fn complete_detection(
    queue_path: &Path,
    inventory_path: &Path,
    groups_path: &Path,
    artifact_path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    complete_detection_inner(
        queue_path,
        inventory_path,
        groups_path,
        artifact_path,
        None,
        clock,
    )
}

/// Signs off detection and records the terminal attempt completion instant.
pub fn complete_detection_with_diagnostics(
    queue_path: &Path,
    inventory_path: &Path,
    groups_path: &Path,
    artifact_path: &Path,
    diagnostics_path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    complete_detection_inner(
        queue_path,
        inventory_path,
        groups_path,
        artifact_path,
        Some(diagnostics_path),
        clock,
    )
}

fn complete_detection_inner(
    queue_path: &Path,
    inventory_path: &Path,
    groups_path: &Path,
    artifact_path: &Path,
    diagnostics_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let inputs = read_inputs(inventory_path, groups_path, clock)?;
    let artifact_path = full_path(artifact_path)?;
    let queue_path = full_path(queue_path)?;
    if same_lock(&artifact_path, &queue_path) {
        return Err(invalid("Artifact and journal paths must differ"));
    }
    let artifact_transaction = FileTransaction::open_existing_parent(&artifact_path, clock)?;
    let artifact_bytes = artifact_transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Finding artifact is missing"))?;
    let artifact = parse_json(decode_text(&artifact_bytes)?.as_bytes())?;
    findings::validate_artifact(&artifact)?;
    if let Some(path) = diagnostics_path {
        worker_input::validate_attempt_diagnostics_path(
            path,
            worker_input::AttemptDiagnosticsOwnership::Review {
                queue: &queue_path,
                artifact: &artifact_path,
                reviewer_id: artifact
                    .get("reviewerId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("Finding artifact lacks reviewer ID"))?,
            },
            clock,
        )?;
    }
    let transaction = FileTransaction::open_existing_parent(&queue_path, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
    ensure_not_failed(&queue)?;
    validate_coverage(&queue, &inputs.groups, false)?;
    findings::validate_queue_artifact(&queue, &artifact, &artifact_path)?;
    findings::validate_queue_with_artifact(
        &queue,
        false,
        Some((&artifact_path, &artifact)),
        clock,
    )?;
    let already_complete = queue["detectionStatus"] == "complete";
    if !already_complete {
        queue["detectionStatus"] = json!("complete");
        findings::validate_queue_with_artifact(
            &queue,
            false,
            Some((&artifact_path, &artifact)),
            clock,
        )?;
        publish(&transaction, &queue)?;
    }
    let diagnostics_error = diagnostics_path.and_then(|path| {
        complete_diagnostic(path, clock)
            .err()
            .map(|error| error.to_string())
    });
    let mut result = json!({
        "status":"Complete",
        "queuePath":path_text(&queue_path)?,
        "detectionStatus":"complete",
        "alreadyComplete":already_complete
    });
    if let Some(error) = diagnostics_error {
        result["diagnosticsError"] = json!(error);
    }
    Ok(result)
}

/// Completes a claimed group after its individual assessments were recorded.
///
/// # Errors
///
/// Returns an error when the claim or its assessments are incomplete.
pub fn complete_group(queue: &Path, group_id: &str, clock: &dyn Clock) -> Result<Value, AppError> {
    let path = full_path(queue)?;
    let transaction = FileTransaction::open_existing_parent(&path, clock)?;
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
    let transaction = FileTransaction::open_existing_parent(&full_path(queue)?, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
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
    if queue
        .get("inProgress")
        .and_then(|entry| entry.get("groupId"))
        .and_then(Value::as_str)
        != Some(group_id)
        && queue["detectionStatus"] == "complete"
    {
        queue["detectionStatus"] = json!("open");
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
    complete_batch_from_file_with_options_and_diagnostics(
        queue,
        inventory,
        groups,
        artifact,
        batch_path,
        claim_next,
        complete_when_exhausted,
        None,
        clock,
    )
}

/// Reads a batch and optionally records terminal attempt completion.
///
/// # Errors
///
/// Rejects an invalid batch or telemetry path before primary publication.
#[expect(
    clippy::too_many_arguments,
    reason = "The command binds both immutable inputs and the optional attempt-local telemetry target"
)]
pub fn complete_batch_from_file_with_options_and_diagnostics(
    queue: &Path,
    inventory: &Path,
    groups: &Path,
    artifact: &Path,
    batch_path: &Path,
    claim_next: bool,
    complete_when_exhausted: bool,
    diagnostics_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let text = read_text(batch_path, clock)?;
    let batch = parse_json(text.as_bytes())?;
    complete_batch_with_options_and_diagnostics(
        queue,
        inventory,
        groups,
        artifact,
        &batch,
        claim_next,
        complete_when_exhausted,
        diagnostics_path,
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
    complete_batch_with_options_and_diagnostics(
        queue,
        inventory,
        groups,
        artifact,
        batch,
        claim_next,
        complete_when_exhausted,
        None,
        clock,
    )
}

/// Commits a batch and reports optional terminal telemetry failure separately.
#[expect(
    clippy::too_many_arguments,
    reason = "The operation binds immutable inputs, mutable artifacts, transitions, and optional telemetry"
)]
fn complete_batch_with_options_and_diagnostics(
    queue: &Path,
    inventory: &Path,
    groups: &Path,
    artifact: &Path,
    batch: &Value,
    claim_next: bool,
    complete_when_exhausted: bool,
    diagnostics_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if complete_when_exhausted && !claim_next {
        return Err(invalid("--complete-when-exhausted requires --claim-next"));
    }
    let batch = object(
        batch,
        &[
            "schemaVersion",
            "groupId",
            "assessments",
            "findingIds",
            "pendingFindings",
        ],
    )?;
    if batch.get("schemaVersion") != Some(&json!(3)) {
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
    let group = find_group(&inputs.groups, group_id)?;
    let artifact_path_buf = full_path(artifact)?;
    let queue_path = full_path(queue)?;
    if same_lock(&artifact_path_buf, &queue_path) {
        return Err(invalid("Artifact and journal paths must differ"));
    }
    // Finding writes take the same artifact-before-journal lock order.
    let artifact_transaction = FileTransaction::open_existing_parent(&artifact_path_buf, clock)?;
    let artifact_bytes = artifact_transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Finding artifact is missing"))?;
    let artifact_value = parse_json(decode_text(&artifact_bytes)?.as_bytes())?;
    findings::validate_artifact(&artifact_value)?;
    if let Some(path) = diagnostics_path {
        worker_input::validate_attempt_diagnostics_path(
            path,
            worker_input::AttemptDiagnosticsOwnership::Review {
                queue,
                artifact: &artifact_path_buf,
                reviewer_id: artifact_value
                    .get("reviewerId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("Finding artifact lacks reviewer ID"))?,
            },
            clock,
        )?;
    }
    assert_findings(&artifact_value, finding_ids)?;
    let transaction = FileTransaction::open_existing_parent(&queue_path, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
    ensure_not_failed(&queue)?;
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
    let exhausted = array(queue.get("items"), "items")?.is_empty()
        && queue.get("inProgress").is_some_and(Value::is_null);
    let detection_completed = if complete_when_exhausted && exhausted {
        queue["detectionStatus"] = json!("complete");
        validate_coverage(&queue, &inputs.groups, false)?;
        findings::validate_queue_with_artifact(
            &queue,
            false,
            Some((&artifact_path_buf, &artifact_value)),
            clock,
        )?;
        findings::require_detection_complete(&queue)?;
        true
    } else {
        queue["detectionStatus"] == "complete"
    };
    if !already || claim_next || detection_completed {
        publish(&transaction, &queue)?;
    }
    let mut result = json!({
        "groupId":group_id,
        "alreadyComplete":already,
        "assessmentCount":records.len(),
        "remainingCount":array(queue.get("items"), "items")?.len(),
        "writeupIds":writeup_ids,
        "detectionCompleted":detection_completed
    });
    if let Some(next) = next {
        result["next"] = next;
    }
    if detection_completed
        && let Some(path) = diagnostics_path
        && let Err(error) = complete_diagnostic(path, clock)
    {
        result["diagnosticsError"] = json!(error.to_string());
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
    let transaction = FileTransaction::open_existing_parent(&path, clock)?;
    let queue = read_queue(&transaction, clock)?;
    findings::require_detection_complete(&queue)?;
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

/// Lists finished reviewer writeups through one stable manifest cursor.
pub fn list_pending_writeups_for_manifest(
    manifest_path: &Path,
    reviewer_ids: Option<&[String]>,
    cursor: Option<&str>,
    limit: usize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    list_pending_writeups_for_manifest_internal(
        manifest_path,
        reviewer_ids,
        cursor,
        limit,
        true,
        clock,
    )
    .map(|(_, page)| page)
}

/// Collects all pending writeups after validating the manifest exactly once.
pub(crate) fn collect_pending_writeups_for_manifest(
    manifest_path: &Path,
    clock: &dyn Clock,
) -> Result<(Value, Value), AppError> {
    list_pending_writeups_for_manifest_internal(manifest_path, None, None, usize::MAX, false, clock)
}

/// Shares manifest validation between bounded pages and internal complete lookups.
fn list_pending_writeups_for_manifest_internal(
    manifest_path: &Path,
    reviewer_ids: Option<&[String]>,
    cursor: Option<&str>,
    limit: usize,
    enforce_serialized_budget: bool,
    clock: &dyn Clock,
) -> Result<(Value, Value), AppError> {
    let manifest_path = full_path(manifest_path)?;
    let validated = read_manifest(&manifest_path, clock)?;
    let manifest = validated.as_value();
    let inventory_path = Path::new(nonblank(manifest.get("inventoryPath"), "inventoryPath")?);
    let groups_path = Path::new(nonblank(manifest.get("fileGroupsPath"), "fileGroupsPath")?);
    let inputs = read_inputs(inventory_path, groups_path, clock)?;
    let group_index = index_groups(&inputs.groups)?;
    let filter = validated.filter();
    let reviewers = array(manifest.get("reviewers"), "reviewers")?;
    let selected_positions: Vec<usize> = if let Some(ids) = reviewer_ids {
        if ids.is_empty() {
            return Err(invalid("Reviewer selection is empty"));
        }
        let unique: HashSet<_> = ids.iter().collect();
        if unique.len() != ids.len() {
            return Err(invalid("Reviewer selection contains duplicate IDs"));
        }
        let mut selected = HashSet::new();
        for id in ids {
            let position = reviewers
                .iter()
                .position(|reviewer| reviewer["reviewerId"] == id.as_str())
                .ok_or_else(|| invalid(&format!("Unknown reviewer '{id}'")))?;
            if reviewers[position]["dispatch"] == "excluded" {
                return Err(invalid(&format!("Reviewer '{id}' is excluded")));
            }
            selected.insert(position);
        }
        (0..reviewers.len())
            .filter(|position| selected.contains(position))
            .collect()
    } else {
        (0..reviewers.len()).collect()
    };
    if reviewer_ids.is_none() {
        let dispatch_path = Path::new(nonblank(
            manifest.get("focusAreaQueuePath"),
            "focusAreaQueuePath",
        )?);
        let dispatch_transaction = FileTransaction::open_existing_parent(dispatch_path, clock)?;
        let dispatch = read_queue(&dispatch_transaction, clock)?;
        if dispatch["kind"] != "focusAreas" || !array(dispatch.get("items"), "items")?.is_empty() {
            return Err(invalid(
                "The focus-area dispatch queue has not been exhausted",
            ));
        }
    }
    let mut all_items = Vec::new();
    let mut inspected_reviewer_count = 0_usize;
    let mut active_reviewer_count = 0_usize;
    let mut failed_reviewer_count = 0_usize;
    let mut affected_reviewer_ids = Vec::new();
    let mut has_detection_validation_error = false;
    let mut pending_count = 0_usize;
    let mut materialized_count = 0_usize;
    let mut full_writeup_positions: HashMap<(String, String), (usize, usize)> = HashMap::new();
    let selected_reviewer_ids: HashMap<String, usize> = selected_positions
        .iter()
        .map(|&position| {
            (
                reviewers[position]["reviewerId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                position,
            )
        })
        .collect();
    for &position in &selected_positions {
        let reviewer = &reviewers[position];
        let reviewer_id = nonblank(reviewer.get("reviewerId"), "reviewerId")?.to_owned();
        let artifact_path = PathBuf::from(nonblank(reviewer.get("artifactPath"), "artifactPath")?);
        let journal_path = PathBuf::from(nonblank(
            reviewer.get("fileGroupQueuePath"),
            "fileGroupQueuePath",
        )?);
        if same_lock(&artifact_path, &journal_path) {
            return Err(invalid("Artifact and journal paths must differ"));
        }
        validate_focus_area_assignment(reviewer).map_err(|error| -> AppError {
            caused_by(
                classification(&error),
                format!("Reviewer '{reviewer_id}' detection validation failed: {error}"),
                error,
            )
            .into()
        })?;
        // Keep the canonical artifact-before-journal order and release both
        // before inspecting another reviewer.
        let artifact_transaction = FileTransaction::open_existing_parent(&artifact_path, clock)?;
        let artifact_bytes = artifact_transaction
            .read_bytes()?
            .ok_or_else(|| invalid("Finding artifact is missing"))?;
        let artifact = parse_json(decode_text(&artifact_bytes)?.as_bytes())?;
        findings::validate_artifact(&artifact)?;
        let journal_transaction = FileTransaction::open_existing_parent(&journal_path, clock)?;
        let journal = read_queue(&journal_transaction, clock)?;
        if journal.get("assignedGroupIds") != reviewer.get("assignedGroupIds") {
            return Err(invalid(&format!(
                "Reviewer '{reviewer_id}' detection validation failed: journal assignments differ from the reviewer manifest"
            )));
        }
        if artifact["kind"] != "reviewer" {
            return Err(invalid(&format!(
                "Reviewer '{reviewer_id}' detection validation failed: finding artifact kind changed from its manifest assignment"
            )));
        }
        if artifact["reviewerId"] != reviewer["reviewerId"] {
            return Err(invalid(&format!(
                "Reviewer '{reviewer_id}' detection validation failed: field 'reviewerId' mismatched: expected '{}', actual '{}'",
                reviewer["reviewerId"].as_str().unwrap_or_default(),
                artifact["reviewerId"].as_str().unwrap_or_default()
            )));
        }
        let expected_focus = reviewer["focusArea"].as_str().unwrap_or_default();
        let actual_focus = artifact["focusArea"].as_str().unwrap_or_default();
        if !same_focus_area_identity(actual_focus, expected_focus) {
            return Err(invalid(&format!(
                "Reviewer '{reviewer_id}' detection validation failed: field 'focusArea' mismatched: expected '{expected_focus}', actual '{actual_focus}'"
            )));
        }
        findings::validate_queue_artifact(&journal, &artifact, &artifact_path).map_err(
            |error| {
                invalid(&format!(
                    "Reviewer '{reviewer_id}' detection validation failed: {error}"
                ))
            },
        )?;
        let complete = journal["detectionStatus"] == "complete";
        findings::validate_queue_with_artifact(
            &journal,
            false,
            Some((&artifact_path, &artifact)),
            clock,
        )
        .map_err(|error| {
            invalid(&format!(
                "Reviewer '{reviewer_id}' detection validation failed: {error}"
            ))
        })?;
        let detection_validation = validate_coverage_with_index(&journal, &group_index, false)
            .and_then(|()| validate_reviewer_filter(reviewer, &journal, &artifact, filter, clock))
            .and_then(|()| findings::require_detection_complete(&journal));
        let failed = journal
            .get("failure")
            .is_some_and(|failure| !failure.is_null());
        let assigned: HashSet<_> = array(reviewer.get("assignedGroupIds"), "assignedGroupIds")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let completed: HashSet<_> = array(journal.get("completedGroupIds"), "completedGroupIds")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let active = !array(journal.get("items"), "items")?.is_empty()
            || !journal.get("inProgress").is_some_and(Value::is_null)
            || completed != assigned;
        if let Err(error) = detection_validation {
            if reviewer_ids.is_some() {
                return Err(invalid(&format!(
                    "Reviewer '{reviewer_id}' detection validation failed: {error}"
                )));
            }
            if failed {
                failed_reviewer_count += 1;
            } else {
                active_reviewer_count += 1;
            }
            affected_reviewer_ids.push(reviewer_id);
            has_detection_validation_error = true;
            continue;
        }
        if failed {
            failed_reviewer_count += 1;
            affected_reviewer_ids.push(reviewer_id.clone());
            if reviewer_ids.is_some() {
                return Err(invalid(&format!(
                    "Reviewer '{reviewer_id}' has a recorded failure"
                )));
            }
        } else if active {
            active_reviewer_count += 1;
            affected_reviewer_ids.push(reviewer_id.clone());
            if reviewer_ids.is_some() {
                return Err(invalid(&format!(
                    "Reviewer '{reviewer_id}' is not finished"
                )));
            }
        } else if !complete {
            if reviewer_ids.is_some() {
                return Err(invalid(&format!(
                    "Reviewer '{reviewer_id}' detection is not complete"
                )));
            }
            active_reviewer_count += 1;
            affected_reviewer_ids.push(reviewer_id.clone());
        } else {
            inspected_reviewer_count += 1;
            let writeups = array(journal.get("pendingWriteups"), "pendingWriteups")?;
            for (journal_index, writeup) in writeups.iter().enumerate() {
                let writeup_id = nonblank(writeup.get("writeupId"), "writeupId")?.to_owned();
                full_writeup_positions.insert(
                    (reviewer_id.clone(), writeup_id.clone()),
                    (position, journal_index),
                );
            }
            pending_count += writeups
                .iter()
                .filter(|entry| entry["status"] == "pending")
                .count();
            materialized_count += writeups
                .iter()
                .filter(|entry| entry["status"] == "materialized")
                .count();
            let pending_entries: Vec<_> = writeups
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry["status"] == "pending")
                .collect();
            for (journal_index, writeup) in &pending_entries {
                let writeup_id = nonblank(writeup.get("writeupId"), "writeupId")?;
                all_items.push((
                    position,
                    *journal_index,
                    json!({
                        "reviewerId": reviewer_id,
                        "queuePath": path_text(&journal_path)?,
                        "artifactPath": path_text(&artifact_path)?,
                        "writeupId": writeup_id,
                        "groupId": writeup["groupId"],
                        "status": "pending",
                        "findingId": null
                    }),
                ));
            }
        }
        drop(journal_transaction);
        drop(artifact_transaction);
    }
    if reviewer_ids.is_none() && (active_reviewer_count != 0 || failed_reviewer_count != 0) {
        let detail = if has_detection_validation_error {
            "Manifest review detection validation failed; affected reviewers: "
        } else {
            "Manifest review detection is incomplete or has failures; affected reviewers: "
        };
        return Err(invalid(&format!(
            "{detail}{}",
            affected_reviewer_ids.join(", ")
        )));
    }

    let mut item_after = None;
    if let Some(cursor) = cursor {
        if let Some(value) = cursor.strip_prefix("writeup:") {
            let (reviewer_id, writeup_id) = value
                .split_once(':')
                .filter(|(_, writeup)| !writeup.is_empty())
                .ok_or_else(|| invalid("Invalid writeup cursor"))?;
            if !selected_reviewer_ids.contains_key(reviewer_id) {
                return Err(invalid("Writeup cursor names an unknown reviewer"));
            }
            item_after = Some(
                *full_writeup_positions
                    .get(&(reviewer_id.to_owned(), writeup_id.to_owned()))
                    .ok_or_else(|| invalid("Writeup cursor names an unknown writeup"))?,
            );
        } else {
            return Err(invalid("Invalid writeup cursor prefix"));
        }
    }
    let mut items = Vec::new();
    let effective_limit = limit.max(1);
    let manifest_path_text = path_text(&manifest_path)?;
    let build_page = |items: &Vec<Value>, next: Option<String>, complete: bool| {
        json!({
            "manifestPath": manifest_path_text,
            "mode": if reviewer_ids.is_none() { "manifest" } else { "selected" },
            "inspectedReviewerCount": inspected_reviewer_count,
            "activeReviewerCount": active_reviewer_count,
            "failedReviewerCount": failed_reviewer_count,
            "pendingCount": pending_count,
            "materializedCount": materialized_count,
            "items": items,
            "nextCursor": next,
            "complete": complete
        })
    };
    let remaining_items: Vec<_> = all_items
        .into_iter()
        .filter(|(reviewer_position, journal_index, _)| {
            item_after.is_none_or(|after| (*reviewer_position, *journal_index) > after)
        })
        .map(|(_, _, item)| item)
        .collect();
    let mut item_index = if !enforce_serialized_budget {
        let item_count = remaining_items.len().min(effective_limit);
        items.extend(remaining_items.iter().take(item_count).cloned());
        item_count
    } else {
        0_usize
    };
    while enforce_serialized_budget
        && item_index < remaining_items.len()
        && items.len() < effective_limit
    {
        let candidate = remaining_items[item_index].clone();
        let mut candidate_items = items.clone();
        candidate_items.push(candidate);
        let candidate_cursor = candidate_items.last().map(|item| {
            format!(
                "writeup:{}:{}",
                item["reviewerId"].as_str().unwrap_or_default(),
                item["writeupId"].as_str().unwrap_or_default()
            )
        });
        let page = build_page(&candidate_items, candidate_cursor, false);
        if items.is_empty()
            || serde_json::to_vec(&page)?.len().saturating_add(1) <= DEFAULT_OUTPUT_BUDGET_BYTES
        {
            items = candidate_items;
            item_index += 1;
        } else {
            break;
        }
    }
    let more_items = item_index < remaining_items.len();
    let next_cursor = if more_items {
        items.last().map(|item| {
            format!(
                "writeup:{}:{}",
                item["reviewerId"].as_str().unwrap_or_default(),
                item["writeupId"].as_str().unwrap_or_default()
            )
        })
    } else {
        None
    };
    let complete = next_cursor.is_none();
    Ok((manifest.clone(), build_page(&items, next_cursor, complete)))
}

/// Validates a parsed coordinator or worker queue at a consumer boundary.
pub(crate) fn validate_queue_value(queue: &Value, clock: &dyn Clock) -> Result<(), AppError> {
    match queue.get("kind").and_then(Value::as_str) {
        Some("fileGroups") => findings::validate_queue(queue, false, clock),
        Some("focusAreas" | "filterGroups") => validate_coordinator_queue(queue),
        _ => Err(invalid("Invalid review queue")),
    }
}

/// Lists unique dispatched focus areas in stable manifest order.
///
/// # Errors
///
/// Returns an error if the manifest, digest, snapshots, cursor, or output
/// budget violates the paging contract.
pub fn list_used_focus_areas(
    manifest_path: &Path,
    offset: usize,
    limit: NonZeroUsize,
    max_bytes: usize,
    expected_manifest_sha256: Option<&str>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if !(MIN_FOCUS_AREA_PAGE_BYTES..=MAX_FOCUS_AREA_PAGE_BYTES).contains(&max_bytes) {
        return Err(invalid(&format!(
            "Focus-area output budget must be in [{MIN_FOCUS_AREA_PAGE_BYTES}, {MAX_FOCUS_AREA_PAGE_BYTES}]"
        )));
    }
    let manifest_path = full_path(manifest_path)?;
    let bytes = read_bytes(&manifest_path, clock)?
        .ok_or_else(|| invalid("Review-work manifest is missing"))?;
    let manifest_sha256 = bytes_hash(&bytes);
    if let Some(expected) = expected_manifest_sha256 {
        if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid("Expected review-work manifest digest is invalid"));
        }
        if !expected.eq_ignore_ascii_case(&manifest_sha256) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Work manifest digest changed during pagination",
            ));
        }
    }
    let manifest = read_manifest(&manifest_path, clock)?;
    let manifest = manifest.as_value();
    let mut unique = Vec::<Value>::new();
    let mut positions = HashMap::<PathBuf, usize>::new();
    let mut dispatched_reviewer_count = 0_usize;
    for reviewer in array(manifest.get("reviewers"), "reviewers")? {
        if reviewer.get("dispatch").and_then(Value::as_str) != Some("review") {
            continue;
        }
        dispatched_reviewer_count = dispatched_reviewer_count
            .checked_add(1)
            .ok_or_else(|| invalid("Dispatched reviewer count overflow"))?;
        let focus_area_path = Path::new(absolute_path(reviewer.get("focusArea"), "focusArea")?);
        let canonical = fs::canonicalize(focus_area_path).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Focus-area snapshot is missing",
                error,
            )
        })?;
        if !fs::metadata(&canonical)
            .map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot inspect focus-area snapshot",
                    error,
                )
            })?
            .is_file()
        {
            return Err(invalid("Focus-area snapshot must be a regular file"));
        }
        let focus_area_id = nonblank(reviewer.get("focusAreaId"), "focusAreaId")?;
        if let Some(position) = positions.get(&canonical) {
            if unique[*position].get("focusAreaId").and_then(Value::as_str) != Some(focus_area_id) {
                return Err(invalid(
                    "Conflicting focusAreaId for duplicate focusAreaPath",
                ));
            }
            let reviewer_count = unique[*position]
                .get("reviewerCount")
                .and_then(Value::as_u64)
                .ok_or_else(|| invalid("Invalid focus-area reviewer count"))?;
            unique[*position]["reviewerCount"] = json!(reviewer_count.saturating_add(1));
        } else {
            positions.insert(canonical.clone(), unique.len());
            unique.push(json!({
                "focusAreaId": focus_area_id,
                "focusAreaPath": path_text(&canonical)?,
                "reviewerCount": 1
            }));
        }
    }
    if offset > unique.len() {
        return Err(invalid(
            "Focus-area pagination offset exceeds unique entries",
        ));
    }
    let manifest_path = path_text(&manifest_path)?.to_owned();
    let unique_focus_area_count = unique.len();
    let build_page = |items: &[Value], next_offset: Option<usize>, complete: bool| {
        json!({
            "schemaVersion": 1,
            "manifestPath": manifest_path,
            "manifestSha256": manifest_sha256,
            "dispatchedReviewerCount": dispatched_reviewer_count,
            "uniqueFocusAreaCount": unique_focus_area_count,
            "offset": offset,
            "nextOffset": next_offset,
            "complete": complete,
            "items": items
        })
    };
    let mut items = Vec::new();
    let mut position = offset;
    while position < unique.len() && items.len() < limit.get() {
        let mut candidate = items.clone();
        candidate.push(unique[position].clone());
        let candidate_next = position.saturating_add(1);
        let complete = candidate_next >= unique.len();
        let page = build_page(&candidate, (!complete).then_some(candidate_next), complete);
        if serde_json::to_vec(&page)?.len().saturating_add(1) > max_bytes {
            if items.is_empty() {
                return Err(invalid(
                    "A single focus-area entry exceeds the configured max-bytes budget",
                ));
            }
            break;
        }
        items = candidate;
        position = candidate_next;
    }
    let complete = position >= unique.len();
    let response = build_page(&items, (!complete).then_some(position), complete);
    if serde_json::to_vec(&response)?.len().saturating_add(1) > max_bytes {
        return Err(invalid(
            "Focus-area page exceeds the configured max-bytes budget",
        ));
    }
    Ok(response)
}

/// Returns the complete immutable assessment for one pending writeup.
///
/// # Errors
///
/// Returns an error for a malformed journal or unknown writeup.
pub fn get_pending_writeup(
    queue: &Path,
    writeup_id: &str,
    staging_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let staging_status = staging_path
        .map(|path| worker_input::probe_json_file_status(path, clock))
        .transpose()?;
    let transaction = FileTransaction::open_existing_parent(&full_path(queue)?, clock)?;
    let queue = read_queue(&transaction, clock)?;
    let entry = array(queue.get("pendingWriteups"), "pendingWriteups")?
        .iter()
        .find(|entry| entry["writeupId"] == writeup_id)
        .ok_or_else(|| invalid("Pending writeup does not exist"))?;
    let mut result = json!({
        "writeupId":entry["writeupId"],
        "groupId":entry["groupId"],
        "status":entry["status"],
        "findingId":entry["findingId"],
        "assessment":entry["assessment"]
    });
    if let Some(path) = staging_path {
        result["stagingPath"] = json!(path_text(&full_path(path)?)?);
        result["stagingExists"] = json!(staging_status.is_some_and(|status| status.0));
        result["stagingValidJson"] = json!(staging_status.is_some_and(|status| status.1));
    }
    Ok(result)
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
    let artifact_transaction = FileTransaction::open_existing_parent(&artifact_path, clock)?;
    let artifact_bytes = artifact_transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Finding artifact is missing"))?;
    let artifact_value = parse_json(decode_text(&artifact_bytes)?.as_bytes())?;
    findings::validate_artifact(&artifact_value)?;
    let queue_transaction = FileTransaction::open_existing_parent(&queue_path, clock)?;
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

    let selected = if let Some(writeup_id) = writeup_id {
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
            return Ok(json!({
                "writeupId":writeup_id,
                "groupId":group_id,
                "status":"materialized",
                "findingId":finding_id
            }));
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
        entry.clone()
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
            existing.clone()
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
            entry
        }
    };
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
            "remainingCount":array(queue.get("items"), "items")?.len()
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
            "remainingCount":0
        }));
    }
    let item = items.remove(0);
    let remaining_count = items.len();
    queue["inProgress"] = item.clone();
    Ok(json!({
        "exhausted":false,
        "item":item,
        "remainingCount":remaining_count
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
    let group_id = assessment_text(fields.get("groupId"), "groupId")?;
    let path = assessment_text(fields.get("path"), "path")?;
    if !Path::new(path).is_absolute() {
        return Err(invalid(&format!(
            "Assessment field 'path' for group '{group_id}' must be an absolute path, got '{path}'"
        )));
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
        Some("focusAreas" | "filterGroups") => validate_coordinator_queue(&queue)?,
        _ => return Err(invalid("Invalid review queue")),
    }
    Ok(queue)
}

/// Opens and validates a coordinator queue while retaining exclusive ownership.
///
/// Source-dependent callers acquire and retain the verified source shared lock
/// before opening this transaction, then commit before releasing either guard.
pub(crate) fn open_coordinator_queue<'a>(
    path: &Path,
    clock: &'a dyn Clock,
) -> Result<(FileTransaction<'a>, Value), AppError> {
    let transaction = FileTransaction::open_existing_parent(path, clock)?;
    let queue = read_queue(&transaction, clock)?;
    Ok((transaction, queue))
}

/// Publishes a coordinator queue after rechecking its complete schema.
pub(crate) fn publish_coordinator_queue(
    transaction: &FileTransaction<'_>,
    queue: &Value,
) -> Result<(), AppError> {
    validate_coordinator_queue(queue)?;
    publish(transaction, queue)
}

/// Retains a claimed coordinator item until its replacement attempt is published.
///
/// The queue transaction establishes the coordinator-side lock before the caller
/// creates any files in the replacement attempt directory.
pub(crate) struct ClaimedAttemptTransaction<'a> {
    transaction: FileTransaction<'a>,
    queue: Value,
    claimed: Option<usize>,
    pending: Option<usize>,
    attempt_name: String,
}

impl ClaimedAttemptTransaction<'_> {
    /// Returns the unique runtime name bound to this replacement directory.
    pub(crate) fn attempt_name(&self) -> &str {
        &self.attempt_name
    }

    /// Returns the queue claims while retaining the transaction lock.
    pub(crate) fn durable_claims(&self) -> Result<Vec<dispatch_ledger::DurableClaim>, AppError> {
        match self.queue.get("kind").and_then(Value::as_str) {
            Some("focusAreas") => dispatch_ledger::reviewer_claims_from_queue(&self.queue),
            Some("filterGroups") => dispatch_ledger::filter_claims_from_queue(&self.queue),
            _ => Err(invalid("Coordinator queue kind changed")),
        }
    }

    /// Requires that this replacement supersedes a durable existing claim.
    pub(crate) fn require_existing_claim(&self) -> Result<(), AppError> {
        if self.claimed.is_some() {
            Ok(())
        } else {
            Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Reviewer replacement requires an existing durable claim",
            ))
        }
    }

    /// Reports whether this transaction supersedes a durable existing claim.
    pub(crate) fn has_existing_claim(&self) -> bool {
        self.claimed.is_some_and(|claimed| {
            self.queue
                .get("claimed")
                .and_then(Value::as_array)
                .and_then(|claims| claims.get(claimed))
                .and_then(|claim| claim.get("attemptName"))
                .and_then(Value::as_str)
                .is_some()
        })
    }

    /// Publishes replacement metadata into the retained coordinator claim.
    pub(crate) fn commit(
        &mut self,
        attempt_directory: &Path,
        assignment_path: &Path,
        clock: &dyn Clock,
    ) -> Result<(), AppError> {
        let entry = if let Some(claimed) = self.claimed {
            &mut self.queue["claimed"]
                .as_array_mut()
                .ok_or_else(|| invalid("Missing claimed items"))?[claimed]
        } else {
            let pending = self
                .pending
                .ok_or_else(|| invalid("Coordinator item disappeared"))?;
            let filter_queue =
                self.queue.get("kind").and_then(Value::as_str) == Some("filterGroups");
            let items = self
                .queue
                .get_mut("items")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| invalid("Missing coordinator queue items"))?;
            let mut item = items
                .get(pending)
                .cloned()
                .ok_or_else(|| invalid("Pending coordinator item disappeared"))?;
            let claim_fields = item
                .as_object_mut()
                .ok_or_else(|| invalid("Pending coordinator item must be an object"))?;
            if filter_queue {
                claim_fields.remove("fileCount");
            } else {
                claim_fields.retain(|name, _| name == "reviewerId");
            }
            items.remove(pending);
            self.queue
                .get_mut("claimed")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| invalid("Missing claimed items"))?
                .push(item);
            self.queue["claimed"]
                .as_array_mut()
                .ok_or_else(|| invalid("Missing claimed items"))?
                .last_mut()
                .ok_or_else(|| invalid("Claimed coordinator item disappeared"))?
        };
        entry["attemptName"] = json!(&self.attempt_name);
        entry["attemptDirectory"] = json!(path_text(attempt_directory)?);
        entry["assignmentPath"] = json!(path_text(assignment_path)?);
        entry["claimedAtUtc"] = json!(clock.now().to_string());
        publish_coordinator_queue(&self.transaction, &self.queue)
    }
}

/// Locks the required claimed coordinator item before replacement preparation.
pub(crate) fn open_claimed_attempt<'a>(
    queue_path: &Path,
    kind: &str,
    item_id: &str,
    expected_decision_path: Option<&Path>,
    attempt_directory: &Path,
    clock: &'a dyn Clock,
) -> Result<ClaimedAttemptTransaction<'a>, AppError> {
    let transaction = FileTransaction::open_existing_parent(queue_path, clock)?;
    let mut queue = read_queue(&transaction, clock)?;
    validate_coordinator_queue(&queue)?;
    if queue["kind"] != kind {
        return Err(invalid("Coordinator queue kind changed"));
    }
    let id_field = match kind {
        "focusAreas" => "reviewerId",
        "filterGroups" => "groupId",
        _ => return Err(invalid("Invalid coordinator queue kind")),
    };
    let claimed = array(queue.get("claimed"), "claimed")?
        .iter()
        .position(|claim| claim[id_field] == item_id);
    let pending = claimed
        .is_none()
        .then(|| {
            array(queue.get("items"), "items")?
                .iter()
                .position(|item| item[id_field] == item_id)
                .ok_or_else(|| invalid("Coordinator item is neither queued nor claimed"))
        })
        .transpose()?;
    let source = if let Some(claimed) = claimed {
        &array(queue.get("claimed"), "claimed")?[claimed]
    } else {
        &array(queue.get("items"), "items")?
            [pending.ok_or_else(|| invalid("Missing pending item"))?]
    };
    let decision_path = if kind == "filterGroups" {
        Some(absolute_path(source.get("decisionPath"), "decisionPath")?.to_owned())
    } else {
        None
    };
    if let Some(expected) = expected_decision_path {
        let actual = Path::new(
            decision_path
                .as_deref()
                .ok_or_else(|| invalid("Filter coordinator claim lacks a decision path"))?,
        );
        if !same_path(actual, expected)? {
            return Err(invalid(
                "Coordinator decision path disagrees with the filter manifest",
            ));
        }
    }
    let basename = attempt_directory
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| invalid("Attempt directory requires a name"))?;
    let prefix = format!("{item_id}-");
    let attempt_name = if basename == item_id || basename.starts_with(&prefix) {
        basename.to_owned()
    } else {
        format!("{prefix}{basename}")
    };
    for existing in array(queue.get("claimed"), "claimed")? {
        if existing.get("attemptName").and_then(Value::as_str) == Some(&attempt_name) {
            return Err(invalid(
                "Replacement attempt name collides with another claimed item",
            ));
        }
    }
    Ok(ClaimedAttemptTransaction {
        transaction,
        queue: std::mem::take(&mut queue),
        claimed,
        pending,
        attempt_name,
    })
}

/// Validates schema v2 coordinator queues and durable claim identities.
fn validate_coordinator_queue(queue: &Value) -> Result<(), AppError> {
    let queue = object(queue, &["schemaVersion", "kind", "items", "claimed"])?;
    if queue.get("schemaVersion") != Some(&json!(2)) {
        return Err(invalid("Invalid coordinator queue schema version"));
    }
    let (kind, id_field) = match queue.get("kind").and_then(Value::as_str) {
        Some("focusAreas") => ("focusAreas", "reviewerId"),
        Some("filterGroups") => ("filterGroups", "groupId"),
        _ => return Err(invalid("Invalid coordinator queue kind")),
    };
    let mut ids = HashSet::new();
    let mut attempt_names = HashSet::new();
    for item in array(queue.get("items"), "items")? {
        let allowed = if kind == "focusAreas" {
            &[][..]
        } else {
            &["groupId", "fileCount", "decisionPath"][..]
        };
        if kind == "filterGroups" {
            let item = object(item, allowed)?;
            if !valid_id(nonblank(item.get("groupId"), "groupId")?)
                || item
                    .get("fileCount")
                    .and_then(Value::as_u64)
                    .is_none_or(|count| count == 0)
            {
                return Err(invalid("Invalid filter-group queue item"));
            }
            absolute_path(item.get("decisionPath"), "decisionPath")?;
            if !ids.insert(nonblank(item.get("groupId"), "groupId")?.to_owned()) {
                return Err(invalid("Duplicate coordinator item"));
            }
        } else {
            let item = item
                .as_object()
                .ok_or_else(|| invalid("Queue item must be an object"))?;
            let id = nonblank(item.get("reviewerId"), "reviewerId")?;
            if !valid_id(id) || !ids.insert(id.to_owned()) {
                return Err(invalid("Invalid or duplicate reviewer queue item"));
            }
        }
    }
    for claim in array(queue.get("claimed"), "claimed")? {
        let fields = if kind == "focusAreas" {
            &[
                "reviewerId",
                "attemptName",
                "attemptDirectory",
                "assignmentPath",
                "claimedAtUtc",
            ][..]
        } else {
            &[
                "groupId",
                "decisionPath",
                "attemptName",
                "attemptDirectory",
                "assignmentPath",
                "claimedAtUtc",
            ][..]
        };
        let claim = object(claim, fields)?;
        let id = nonblank(claim.get(id_field), id_field)?;
        if !valid_id(id) || !ids.insert(id.to_owned()) {
            return Err(invalid("Invalid, duplicate, or reclaimed coordinator item"));
        }
        nonblank(claim.get("claimedAtUtc"), "claimedAtUtc")?;
        if kind == "filterGroups" {
            absolute_path(claim.get("decisionPath"), "decisionPath")?;
        }
        let attempt_name = claim.get("attemptName");
        let attempt_directory = claim.get("attemptDirectory");
        let assignment_path = claim.get("assignmentPath");
        match (
            attempt_name.is_some_and(Value::is_null),
            attempt_directory.is_some_and(Value::is_null),
            assignment_path.is_some_and(Value::is_null),
        ) {
            (true, true, true) => {}
            (false, false, false) => {
                let attempt_name = nonblank(attempt_name, "attemptName")?;
                if !attempt_names.insert(attempt_name.to_owned()) {
                    return Err(invalid("Duplicate coordinator attempt name"));
                }
                let attempt_directory = absolute_path(attempt_directory, "attemptDirectory")?;
                absolute_path(assignment_path, "assignmentPath")?;
                let basename = Path::new(attempt_directory)
                    .file_name()
                    .and_then(OsStr::to_str)
                    .ok_or_else(|| invalid("Attempt directory requires a name"))?;
                let prefix = format!("{id}-");
                let expected = if basename == id || basename.starts_with(&prefix) {
                    basename.to_owned()
                } else {
                    format!("{prefix}{basename}")
                };
                if expected != attempt_name {
                    return Err(invalid(
                        "Attempt name does not identify its coordinator item",
                    ));
                }
            }
            _ => {
                return Err(invalid("Attempt fields must be all null or all populated"));
            }
        }
    }
    Ok(())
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

/// Compares focus-area identities without inferring filesystem case sensitivity.
pub(crate) fn same_focus_area_identity(left: &str, right: &str) -> bool {
    // Stable logical labels are accepted as-is because they are not paths.
    if left == right {
        return true;
    }

    let left = strip_windows_verbatim_prefix(left);
    let right = strip_windows_verbatim_prefix(right);
    portable_absolute_path(left.as_ref())
        .zip(portable_absolute_path(right.as_ref()))
        .is_some_and(|(left, right)| normalize_path(&left) == normalize_path(&right))
}

/// Removes the Windows path marker that changes syntax but not path identity.
fn strip_windows_verbatim_prefix(path: &str) -> Cow<'_, str> {
    if let Some(path) = path.strip_prefix(r"\\?\UNC\") {
        // UNC namespace paths use the ordinary double-leading separator.
        return Cow::Owned(format!(r"\\{path}"));
    }
    Cow::Borrowed(path.strip_prefix(r"\\?\").unwrap_or(path))
}

/// Supplies a separator-independent absolute path view on every platform.
fn portable_absolute_path(path: &str) -> Option<PathBuf> {
    let normalized = path.replace('\\', "/");
    let is_windows_drive = normalized
        .as_bytes()
        .get(1)
        .is_some_and(|separator| *separator == b':')
        && normalized
            .as_bytes()
            .get(2)
            .is_some_and(|separator| *separator == b'/');
    let path = PathBuf::from(normalized);
    (path.is_absolute() || is_windows_drive).then_some(path)
}

/// Compares absolute paths after resolving an existing ancestor for the final entry.
pub(crate) fn same_path(left: &Path, right: &Path) -> Result<bool, AppError> {
    let left = comparable_path(left)?;
    let right = comparable_path(right)?;
    Ok(left == right)
}

/// Resolves a publication path without requiring its final entry to exist.
fn comparable_path(path: &Path) -> Result<PathBuf, AppError> {
    let path = full_path(path)?;
    match fs::canonicalize(&path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let file_name = path
                .file_name()
                .ok_or_else(|| invalid("Path requires a final entry"))?;
            let parent = path
                .parent()
                .ok_or_else(|| invalid("Path requires a parent directory"))?;
            match fs::canonicalize(parent) {
                Ok(parent) => Ok(parent.join(file_name)),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(path),
                Err(error) => Err(error.into()),
            }
        }
        Err(error) => Err(error.into()),
    }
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
pub(crate) fn directory_case_insensitive(path: &Path) -> bool {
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
    // aliases from bypassing path uniqueness checks.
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
    parse_manifest_bytes(path, &manifest, clock)
}

/// Validates manifest bytes already retained by the caller.
pub(crate) fn parse_manifest_bytes(
    path: &Path,
    manifest: &[u8],
    clock: &dyn Clock,
) -> Result<ValidatedManifest, AppError> {
    parse_manifest_bytes_with_scope(path, manifest, Path::new(""), &[], clock)
}

/// Validates manifest bytes while reusing an already-read active scope when bound.
pub(crate) fn parse_manifest_bytes_with_scope(
    path: &Path,
    manifest: &[u8],
    scope_path: &Path,
    scope_bytes: &[u8],
    clock: &dyn Clock,
) -> Result<ValidatedManifest, AppError> {
    let _ = path;
    let manifest = decode_text(manifest)?;
    let manifest = parse_json(manifest.as_bytes())?;
    if manifest.get("schemaVersion") != Some(&json!(4)) {
        return Err(invalid("Invalid manifest schema version"));
    }
    let inputs = read_inputs(
        Path::new(nonblank(manifest.get("inventoryPath"), "inventoryPath")?),
        Path::new(nonblank(manifest.get("fileGroupsPath"), "fileGroupsPath")?),
        clock,
    )?;
    validate_manifest(&manifest, &inputs.groups)?;
    let filter = validate_bound_filter(&manifest, &inputs, scope_path, scope_bytes, clock)?;
    Ok(ValidatedManifest {
        value: manifest,
        filter,
    })
}

/// Verifies the complete copied matrix against immutable review inputs.
fn validate_bound_filter(
    manifest: &Value,
    inputs: &Inputs,
    supplied_scope_path: &Path,
    supplied_scope_bytes: &[u8],
    clock: &dyn Clock,
) -> Result<FilterMatrixIndex, AppError> {
    let filter_bytes = read_bytes(
        Path::new(nonblank(
            manifest.get("filterDecisionsPath"),
            "filterDecisionsPath",
        )?),
        clock,
    )?
    .ok_or_else(|| invalid("Copied filter decisions are missing"))?;
    let sealed = parse_json(decode_text(&filter_bytes)?.as_bytes())?;
    review_filter::validate_sealed_copy(&sealed, clock)?;
    let scope_path = Path::new(nonblank(manifest.get("scopePath"), "scopePath")?);
    if supplied_scope_path.as_os_str().is_empty() {
        read_bytes(scope_path, clock)?.ok_or_else(|| invalid("Review scope is missing"))?;
    } else {
        if !same_path(scope_path, supplied_scope_path)? {
            return Err(invalid(
                "Supplied review scope conflicts with the review manifest",
            ));
        }
        // The caller already retained these exact bytes for publication, so rereading
        // the same scope could observe a different version during preparation.
        if supplied_scope_bytes.is_empty() {
            return Err(invalid("Review scope is missing"));
        }
    }
    read_bytes(
        Path::new(nonblank(manifest.get("overviewPath"), "overviewPath")?),
        clock,
    )?
    .ok_or_else(|| invalid("Content overview is missing"))?;
    if array(sealed.get("groups"), "groups")?.len() != array(Some(&inputs.groups), "groups")?.len()
    {
        return Err(invalid("Filter groups differ from review groups"));
    }
    for (sealed_group, inventory_group) in array(sealed.get("groups"), "groups")?
        .iter()
        .zip(array(Some(&inputs.groups), "groups")?)
    {
        if sealed_group["groupId"] != inventory_group["groupId"]
            || sealed_group["files"] != inventory_group["files"]
        {
            return Err(invalid("Filter group membership changed"));
        }
    }
    let reviewers = array(manifest.get("reviewers"), "reviewers")?;
    let focus_areas = array(sealed.get("focusAreas"), "focusAreas")?;
    let manifest_focus: HashSet<_> = reviewers
        .iter()
        .map(|reviewer| {
            let id = reviewer["focusAreaId"].as_str();
            let file_name = reviewer["focusArea"]
                .as_str()
                .and_then(|path| Path::new(path).file_name())
                .and_then(OsStr::to_str);
            (id, file_name)
        })
        .collect();
    let sealed_focus: HashSet<_> = focus_areas
        .iter()
        .map(|focus| (focus["focusAreaId"].as_str(), focus["fileName"].as_str()))
        .collect();
    // Reviewer shards may repeat a focus pair, but the set of distinct pairs must
    // exactly match the immutable filter handoff.
    if manifest_focus != sealed_focus
        || manifest_focus
            .iter()
            .any(|(id, file_name)| id.is_none() || file_name.is_none())
    {
        return Err(invalid("Review manifest dropped or invented focus areas"));
    }
    for focus in focus_areas {
        let focus_area_id = nonblank(focus.get("focusAreaId"), "focusAreaId")?;
        let focus_reviewers: Vec<_> = reviewers
            .iter()
            .filter(|reviewer| reviewer["focusAreaId"] == focus_area_id)
            .collect();
        if focus_reviewers.is_empty() {
            return Err(invalid("Review manifest omits a focus area"));
        }
        let any_relevant = array(sealed.get("groups"), "groups")?.iter().any(|group| {
            group["decisions"].as_array().is_some_and(|decisions| {
                decisions.iter().any(|decision| {
                    decision["focusAreaId"] == focus_area_id && decision["relevant"] == true
                })
            })
        });
        if any_relevant {
            if focus_reviewers
                .iter()
                .any(|reviewer| reviewer["dispatch"] != "review")
            {
                return Err(invalid("Selected filter group was excluded from dispatch"));
            }
        } else if focus_reviewers.len() != 1
            || focus_reviewers[0]["dispatch"] != "excluded"
            || focus_reviewers[0]["shardIndex"] != 1
            || focus_reviewers[0]["shardCount"] != 1
        {
            return Err(invalid("Zero-match focus area has invalid dispatch"));
        }
    }
    FilterMatrixIndex::new(&sealed)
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
            "filterManifestPath",
            "filterDecisionsPath",
            "scopePath",
            "overviewPath",
            "includePreExisting",
            "repositoryInstructions",
            "reviewers",
            "repositoryRoot",
            "sourceGeneration",
            "historicalPullRequest",
        ],
    )?;
    if object.get("schemaVersion") != Some(&json!(4)) {
        return Err(invalid("Invalid manifest schema version"));
    }
    for field in [
        "inventoryPath",
        "fileGroupsPath",
        "focusAreaQueuePath",
        "filterManifestPath",
        "filterDecisionsPath",
        "scopePath",
        "overviewPath",
    ] {
        absolute_path(object.get(field), field)?;
    }
    for field in ["includePreExisting", "repositoryInstructions"] {
        if object.get(field).and_then(Value::as_bool).is_none() {
            return Err(invalid("Invalid review authorization metadata"));
        }
    }
    nonblank(object.get("repositoryRoot"), "repositoryRoot")?;
    if object
        .get("sourceGeneration")
        .and_then(Value::as_u64)
        .is_none_or(|generation| generation == 0)
    {
        return Err(invalid("Invalid review source generation"));
    }
    if let Some(identity) = object.get("historicalPullRequest") {
        crate::classification_shards::validate_persisted_pull_request(identity)?;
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
        let has_dispatch = reviewer.contains_key("dispatch");
        if !has_dispatch {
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
        }
        shards_by_focus
            .entry(focus_area_id)
            .or_default()
            .push(ManifestShard {
                focus_area: area,
                index: shard_index,
                count: shard_count,
                assigned_group_ids,
            });
    }
    for shards in shards_by_focus.values() {
        let first = &shards[0];
        if shards.iter().any(|shard| {
            !same_focus_area_identity(shard.focus_area, first.focus_area)
                || shard.count != first.count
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
    let Some(value) = value
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    else {
        return Err(invalid(&format!("Expected non-empty absolute {name}")));
    };
    if !Path::new(value).is_absolute() {
        return Err(invalid(&format!("Expected absolute {name}, got '{value}'")));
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
    use std::collections::{HashMap, HashSet};
    use std::num::NonZeroUsize;

    use serde_json::{Value, json};
    use ss_ai_runtime::{ErrorKind, SystemClock, classification};

    use super::{
        DispatchObservation, batch_hash, decode_text, detection_incomplete_state,
        dispatch_telemetry_from_observations, list_pending_writeups, open_coordinator_queue,
        same_focus_area_identity, validate_assessment, validate_inventory, validate_manifest,
    };

    #[test]
    fn dispatch_telemetry_projects_overlap_and_vacancy() {
        let telemetry = dispatch_telemetry_from_observations(&[
            DispatchObservation {
                claimed_at: 0,
                started_at: Some(10),
                ended_at: 100,
                completed: true,
            },
            DispatchObservation {
                claimed_at: 20,
                started_at: Some(25),
                ended_at: 30,
                completed: true,
            },
            DispatchObservation {
                claimed_at: 200,
                started_at: Some(230),
                ended_at: 250,
                completed: true,
            },
        ]);
        assert_eq!(telemetry["observationScope"], "latestClaimPerWorkItem");
        assert_eq!(telemetry["totalClaimed"], 3);
        assert_eq!(telemetry["totalCompleted"], 3);
        assert_eq!(telemetry["maxObservedConcurrency"], 2);
        assert_eq!(telemetry["medianClaimToStartMs"], 10);
        assert_eq!(telemetry["maxClaimToStartMs"], 30);
        assert_eq!(telemetry["medianVacancyToNextClaimMs"], 170);
        assert_eq!(telemetry["maxVacancyToNextClaimMs"], 170);
        assert_eq!(telemetry["emptyPoolGapCount"], 1);
        assert_eq!(telemetry["maxEmptyPoolGapMs"], 100);
    }

    #[test]
    fn dispatch_telemetry_ignores_seamless_empty_pool_handoff() {
        let telemetry = dispatch_telemetry_from_observations(&[
            DispatchObservation {
                claimed_at: 0,
                started_at: None,
                ended_at: 100,
                completed: true,
            },
            DispatchObservation {
                claimed_at: 100,
                started_at: None,
                ended_at: 200,
                completed: true,
            },
        ]);
        assert_eq!(telemetry["medianVacancyToNextClaimMs"], 0);
        assert_eq!(telemetry["maxVacancyToNextClaimMs"], 0);
        assert_eq!(telemetry["emptyPoolGapCount"], 0);
        assert_eq!(telemetry["maxEmptyPoolGapMs"], 0);
    }

    #[test]
    fn dispatch_telemetry_excludes_zero_length_occupancy() {
        let telemetry = dispatch_telemetry_from_observations(&[
            DispatchObservation {
                claimed_at: 0,
                started_at: Some(5),
                ended_at: 100,
                completed: true,
            },
            DispatchObservation {
                claimed_at: 100,
                started_at: Some(100),
                ended_at: 100,
                completed: true,
            },
            DispatchObservation {
                claimed_at: 150,
                started_at: Some(155),
                ended_at: 200,
                completed: true,
            },
        ]);
        assert_eq!(telemetry["totalClaimed"], 3);
        assert_eq!(telemetry["maxObservedConcurrency"], 1);
        assert_eq!(telemetry["medianVacancyToNextClaimMs"], 50);
        assert_eq!(telemetry["emptyPoolGapCount"], 1);
        assert_eq!(telemetry["maxEmptyPoolGapMs"], 50);
    }

    #[test]
    fn completed_attempt_without_terminal_timestamp_does_not_extend_to_now() {
        let claims = [json!({
            "reviewerId":"focus-001",
            "claimedAtUtc":"2026-01-01T00:00:00Z",
            "attemptDirectory":"/review/attempt-missing"
        })];
        let telemetry = super::dispatch_telemetry(
            &claims,
            &["reviewerId"],
            &HashSet::from(["focus-001".to_owned()]),
            &SystemClock::default(),
        )
        .unwrap();
        assert_eq!(telemetry["totalClaimed"], 1);
        assert_eq!(telemetry["totalCompleted"], 1);
        assert_eq!(telemetry["maxObservedConcurrency"], 0);
    }

    /// Supplies a manifest with no applicability assignment.
    fn manifest() -> Value {
        #[cfg(windows)]
        let path = r"C:\review";
        #[cfg(not(windows))]
        let path = "/review";
        json!({
            "schemaVersion": 4,
            "inventoryPath": path,
            "fileGroupsPath": path,
            "focusAreaQueuePath": path,
            "filterManifestPath": path,
            "filterDecisionsPath": path,
            "scopePath": path,
            "overviewPath": path,
            "includePreExisting": false,
            "repositoryInstructions": false,
            "repositoryRoot": path,
            "sourceGeneration": 1,
            "reviewers": [{
                "reviewerId": "focus-001",
                "focusAreaId": "focus-001",
                "focusArea": path,
                "shardIndex": 1,
                "shardCount": 1,
                "assignedGroupIds": ["group-001"],
                "fileGroupQueuePath": path,
                "dispatch": "review"
            }]
        })
    }

    /// Supplies the inventory partition referenced by the manifest fixture.
    fn groups() -> Value {
        json!([{"groupId":"group-001","files":[]}])
    }

    #[test]
    fn focus_area_identity_normalizes_separators_and_verbatim_prefixes() {
        assert!(same_focus_area_identity("logical-focus", "logical-focus"));
        assert!(same_focus_area_identity(
            r"C:\review\focus\.\area.md",
            "C:/review/focus/area.md"
        ));
        #[cfg(unix)]
        assert!(same_focus_area_identity(
            r"/session/focus\correctness.md",
            "/session/focus/correctness.md"
        ));
        assert!(same_focus_area_identity(
            r"\\?\C:\review\focus\area.md",
            "C:/review/focus/area.md"
        ));
        assert!(same_focus_area_identity(
            r"\\?\UNC\server\share\area.md",
            r"\\server/share/area.md"
        ));
        assert!(!same_focus_area_identity(
            r"C:\review\one.md",
            r"C:\review\two.md"
        ));
    }

    #[test]
    fn claimed_unstarted_does_not_require_empty_completed_groups() {
        assert_eq!(
            detection_incomplete_state(3, 4, 1, true, false),
            "claimedUnstarted"
        );
    }

    #[test]
    fn inventory_path_diagnostics_include_entry_and_raw_path() {
        let error = validate_inventory(&json!([
            {"path":"relative/path.rs","sizeBytes":1,"change":"modified"}
        ]))
        .unwrap_err()
        .to_string();
        assert!(error.contains("Inventory entry [0] field 'path'"));
        assert!(error.contains("got 'relative/path.rs'"));
    }

    #[test]
    fn assessment_path_diagnostic_names_group_and_raw_path() {
        let error = validate_assessment(&json!({
            "groupId":"group-001",
            "path":"relative/path.rs",
            "disposition":"reviewed",
            "scope":"",
            "reason":""
        }))
        .unwrap_err()
        .to_string();
        assert!(error.contains("for group 'group-001'"));
        assert!(error.contains("got 'relative/path.rs'"));
    }

    #[test]
    fn validates_manifest_assignments() {
        let mut value = manifest();
        validate_manifest(&value, &groups()).unwrap();
        value["schemaVersion"] = json!(1);
        assert!(validate_manifest(&value, &groups()).is_err());
        value["schemaVersion"] = json!(4);
        value["repositoryRoot"] = json!("root");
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
    fn existing_queue_operations_do_not_create_missing_state_directories() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("mistyped-session");
        let queue = missing.join("queue.json");
        let clock = SystemClock::default();

        let list_error =
            list_pending_writeups(&queue, 0, NonZeroUsize::MIN.get(), &clock).unwrap_err();
        let queue_error = open_coordinator_queue(&queue, &clock).err().unwrap();

        assert_eq!(classification(&list_error), ErrorKind::InvalidInput);
        assert_eq!(classification(&queue_error), ErrorKind::InvalidInput);
        assert!(list_error.to_string().contains("typos"));
        assert!(queue_error.to_string().contains("typos"));
        assert!(!missing.exists());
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
                "schemaVersion": 4,
                "inventoryPath": root,
                "fileGroupsPath": root,
                "focusAreaQueuePath": root,
                "filterManifestPath": root,
                "filterDecisionsPath": root,
                "scopePath": root,
                "overviewPath": root,
                "includePreExisting": false,
                "repositoryInstructions": false,
                "repositoryRoot": root,
                "sourceGeneration": 1,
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

        for mutation in 0..6 {
            let mut value = manifest();
            value["reviewers"][1]["assignedGroupIds"] = json!(["two", "three"]);
            match mutation {
                0 => value["reviewers"][1]["assignedGroupIds"] = json!(["one"]),
                1 => value["reviewers"][1]["assignedGroupIds"] = json!(["two"]),
                2 => value["reviewers"][1]["shardIndex"] = json!(3),
                3 => {
                    value["reviewers"][1]["focusArea"] = json!(format!("{root}-other-area.md"));
                }
                4 => {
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
}
