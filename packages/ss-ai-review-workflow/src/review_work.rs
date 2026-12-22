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
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use ohno::AppError;
use schemars::JsonSchema;
use serde::de::value::StringDeserializer;
use serde::de::{DeserializeSeed, IntoDeserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::{bytes_hash, powershell_json};
use ss_ai_runtime::{Clock, FileTransaction, LockMode, ResourceLock, caused_by, fail, read_bytes};
#[cfg(windows)]
use std::{fs::File, mem::MaybeUninit, os::windows::io::AsRawHandle};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};

use crate::contracts::{ReviewerAttempt, WriteupAttempt};
use crate::file_inventory::{self, FileGroup};
use crate::findings;
use crate::focus_area_generation;
use crate::review_filter;
use crate::workflow_plan::parse_json;

/// Caps pending groups per reviewer shard when no override is supplied.
pub const DEFAULT_MAX_GROUPS_PER_REVIEWER: NonZeroUsize =
    NonZeroUsize::new(2).expect("The reviewer group cap is nonzero");
/// Current contract version emitted into immutable reviewer JSON inputs.
const REVIEWER_INPUT_SCHEMA_VERSION: u32 = 1;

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
}

/// Typed immutable input consumed by one Phase 2B reviewer shard.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ReviewerInput {
    /// Input contract version; only the active version is accepted.
    #[schemars(extend("const" = REVIEWER_INPUT_SCHEMA_VERSION))]
    pub schema_version: u32,
    /// File-group identities assigned to this reviewer shard.
    #[schemars(length(min = 1), inner(length(min = 1), pattern(r"\S")))]
    pub assigned_group_ids: Vec<String>,
    /// Inventory groups assigned to this reviewer shard.
    pub items: Vec<FileGroup>,
    /// Findings excluded by the sealed Phase 2A precursor.
    pub precursor_exclusions: Vec<Value>,
}

impl ReviewerInput {
    /// Validates semantic requirements shared by producers and file-backed readers.
    pub fn validate_contract(&self) -> Result<(), AppError> {
        if self.schema_version != REVIEWER_INPUT_SCHEMA_VERSION {
            return Err(invalid("Invalid reviewer input schema version"));
        }
        if self.assigned_group_ids.is_empty() {
            return Err(invalid(
                "Reviewer input contains no assigned group identities",
            ));
        }
        if self
            .assigned_group_ids
            .iter()
            .any(|id| id.trim().is_empty())
        {
            return Err(invalid("Reviewer input contains an empty group identity"));
        }
        Ok(())
    }
}

/// Reads one reviewer input as its versioned production contract.
pub fn read_reviewer_input(path: &Path, clock: &dyn Clock) -> Result<ReviewerInput, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("Reviewer input is missing"))?;
    let input: ReviewerInput = serde_json::from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid reviewer input",
            error,
        )
    })?;
    input.validate_contract()?;
    Ok(input)
}

/// Normalized repository-relative identities from an absolute review inventory.
pub(crate) struct NormalizedInventoryPaths {
    /// Absolute root used to resolve each relative component's containing directory.
    source_root: PathBuf,
    /// Exact repository-relative spellings preferred for all comparisons.
    exact: HashSet<String>,
    /// Case-folded candidates used only after an exact miss on a probed filesystem.
    folded: HashMap<String, Vec<String>>,
    /// Case behavior cached per directory to preserve mount-specific filesystem semantics.
    case_insensitive_directories: RefCell<HashMap<PathBuf, Option<bool>>>,
}

impl NormalizedInventoryPaths {
    /// Reads and normalizes one immutable inventory without repeating filesystem work per attempt.
    pub(crate) fn read(manifest: &Value, clock: &dyn Clock) -> Result<Self, AppError> {
        let source_root = Path::new(nonblank(manifest.get("sourceRoot"), "sourceRoot")?);
        let inventory_path = Path::new(nonblank(manifest.get("inventoryPath"), "inventoryPath")?);
        let inventory = file_inventory::read_inventory(inventory_path, clock)?;
        let source_root = review_filter::resolve_missing_path(&portable_path(source_root)?)?;
        let mut exact = HashSet::new();
        let mut folded: HashMap<String, Vec<String>> = HashMap::new();
        for entry in inventory {
            let relative = normalize_inventory_relative_path(&entry.path, &source_root)?;
            if !exact.insert(relative.clone()) {
                return Err(invalid(
                    "Review inventory contains duplicate relative paths",
                ));
            }
            folded
                .entry(relative.to_lowercase())
                .or_default()
                .push(relative);
        }
        Ok(Self {
            source_root,
            exact,
            folded,
            case_insensitive_directories: RefCell::new(HashMap::new()),
        })
    }

    /// Reports whether one validated finding path is represented by the inventory.
    fn contains(&self, path: &str) -> Result<bool, AppError> {
        if self.exact.contains(path) {
            return Ok(true);
        }
        match self.folded.get(&path.to_lowercase()).map(Vec::as_slice) {
            None => Ok(false),
            Some(candidates) => {
                let mut matched = false;
                for candidate in candidates {
                    if case_alias_allowed(&self.source_root, path, candidate, &|directory| {
                        self.directory_case_insensitive(directory)
                    }) {
                        if matched {
                            return Err(invalid(&format!(
                                "Finding path '{path}' has ambiguous inventory casing"
                            )));
                        }
                        matched = true;
                    }
                }
                Ok(matched)
            }
        }
    }

    /// Reuses one filesystem probe for each directory reached by case fallback.
    fn directory_case_insensitive(&self, directory: &Path) -> bool {
        let mut cache = self.case_insensitive_directories.borrow_mut();
        if let Some(result) = cache.get(directory) {
            return *result == Some(true);
        }
        let result = probe_directory_case_insensitive(directory);
        cache.insert(directory.to_path_buf(), result);
        result == Some(true)
    }
}

/// Accepts casing differences only in directories that independently permit aliases.
fn case_alias_allowed(
    source_root: &Path,
    requested: &str,
    candidate: &str,
    directory_case_insensitive: &impl Fn(&Path) -> bool,
) -> bool {
    let requested = requested.split('/').collect::<Vec<_>>();
    let candidate_components = candidate.split('/').collect::<Vec<_>>();
    if requested.len() != candidate_components.len() {
        return false;
    }
    let mut containing_directory = source_root.to_path_buf();
    for (index, (requested, candidate)) in requested.iter().zip(&candidate_components).enumerate() {
        if requested != candidate && !directory_case_insensitive(&containing_directory) {
            return false;
        }
        if index + 1 < candidate_components.len() {
            containing_directory.push(candidate);
        }
    }
    true
}

/// Converts an absolute inventory spelling into a stable repository-relative identity.
fn normalize_inventory_relative_path(path: &str, source_root: &Path) -> Result<String, AppError> {
    let absolute = inventory_absolute_path(path)?;
    let resolved = review_filter::resolve_missing_path(&absolute)?;
    let relative = resolved.strip_prefix(source_root).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Review inventory path is outside the source root",
            error,
        )
    })?;
    let relative = relative
        .components()
        .map(|component| match component {
            Component::Normal(value) => Ok(value.to_string_lossy()),
            Component::CurDir => unreachable!("path components omit current-directory markers"),
            Component::ParentDir => {
                Err(invalid("Review inventory path contains a parent traversal"))
            }
            Component::Prefix(_) | Component::RootDir => Err(invalid(
                "Review inventory path contains an absolute component",
            )),
        })
        .collect::<Result<Vec<_>, AppError>>()?
        .join("/");
    findings::canonical_path(&relative)
}

/// Parses an inventory spelling without retaining platform namespace syntax.
fn inventory_absolute_path(path: &str) -> Result<PathBuf, AppError> {
    if path.trim().is_empty() {
        return Err(invalid("Review inventory contains an empty path"));
    }
    let path = strip_windows_verbatim_prefix(path);
    if path
        .replace('\\', "/")
        .split('/')
        .any(|component| component == "..")
    {
        return Err(invalid("Review inventory path contains a parent traversal"));
    }
    portable_absolute_path(&path).ok_or_else(|| invalid("Review inventory path must be absolute"))
}

/// Adapts a platform path to the separator-independent inventory parser.
fn portable_path(path: &Path) -> Result<PathBuf, AppError> {
    let text = path.to_string_lossy();
    let text = strip_windows_verbatim_prefix(&text);
    portable_absolute_path(&text)
        .ok_or_else(|| invalid(&format!("Path must be absolute: {}", path.display())))
}

impl ValidatedManifest {
    /// Exposes validated immutable manifest data.
    pub(crate) const fn as_value(&self) -> &Value {
        &self.value
    }
}

/// Captures a comparable manifest identity on Unix.
#[cfg(unix)]
type ExistingManifestPathIdentity = (u64, u64);

/// Captures a comparable manifest identity on Windows.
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
    let records = read_external_inventory(inventory, clock)?;
    let records = serde_json::to_value(records)?;
    publish_input(&transaction, &output, &records, replace)
}

fn read_external_inventory(
    path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<file_inventory::InventoryEntry>, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("File inventory is missing"))?;
    serde_json::from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid file inventory",
            error,
        )
        .into()
    })
}

fn publish_input(
    transaction: &FileTransaction<'_>,
    output: &Path,
    value: &Value,
    replace: bool,
) -> Result<Value, AppError> {
    if !replace && transaction.read_bytes()?.is_some() {
        return Err(invalid("Input artifact already exists"));
    }
    transaction.write_bytes(powershell_json(value)?.as_bytes())?;
    Ok(json!({"path":path_text(output)?,"replaced":replace}))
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
    /// Canonical source root copied from the filter manifest.
    source_root: String,
    /// Pinned source commit copied from the verified filter manifest.
    pinned_commit: Option<String>,
    /// Digest of the exact sealed filter bytes consumed by preparation.
    upstream_artifact_digest: String,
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
    let sealed_path = Path::new(nonblank(
        manifest.get("sealedDecisionsPath"),
        "sealedDecisionsPath",
    )?);
    let upstream_artifact_digest = bytes_hash(
        &read_bytes(sealed_path, clock)?.ok_or_else(|| invalid("Sealed filter is missing"))?,
    );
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
            source_root: repository_root.to_string_lossy().into_owned(),
            pinned_commit: manifest
                .get("pinnedCommit")
                .and_then(Value::as_str)
                .map(str::to_owned),
            upstream_artifact_digest,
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
    let files = file_inventory::validate_inventory_entries(file_inventory::read_inventory(
        inventory, clock,
    )?)?;
    let groups = file_inventory::read_groups(groups, clock)?;
    let files = file_inventory::validate_external_inventory(files, &groups)?;
    let files = serde_json::to_value(files)?;
    let groups = serde_json::to_value(groups)?;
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
    let sealed_focus_areas = array(handoff.decisions.get("focusAreas"), "focusAreas")?;
    if sealed_focus_areas.len() != areas.len() {
        return Err(invalid("Focus areas differ from the sealed filter matrix"));
    }
    // The seal binds each generated identifier to one filename, so replacing a
    // directory with an equal-sized but differently named set cannot reassign it.
    for (area, _) in &areas {
        let file_name = area
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| invalid("Focus-area filename is not Unicode"))?;
        if !sealed_focus_areas
            .iter()
            .any(|focus| focus["fileName"] == file_name)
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
    let manifest_path = root.join("manifest.json");
    write_new(&inventory_path, &files, clock)?;
    write_new(&groups_path, &groups, clock)?;
    let filter_decisions_path = root.join("filter-decisions.json");
    let filter_decisions = handoff.decisions.clone();
    let source_filter_manifest_path = handoff.manifest_path.clone();
    write_new(&filter_decisions_path, &filter_decisions, clock)?;
    let inputs_directory = root.join("inputs");
    let outputs_directory = root.join("outputs");
    let writeup_outputs_directory = root.join("writeup-outputs");
    #[expect(
        clippy::create_dir,
        reason = "The new review-work directory cannot already contain journals"
    )]
    for directory in [
        &inputs_directory,
        &outputs_directory,
        &writeup_outputs_directory,
    ] {
        fs::create_dir(directory).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot create review-work worker directory",
                error,
            )
        })?;
    }
    let mut reviewers = Vec::new();
    let mut excluded_count = 0_usize;
    for (area, text) in &areas {
        let file_name = area
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| invalid("Focus-area filename is not Unicode"))?;
        let file_name = format!("{file_name}.md");
        let focus_area_id = array(handoff.decisions.get("focusAreas"), "focusAreas")?
            .iter()
            .find(|focus| focus["fileName"] == file_name)
            .and_then(|focus| focus["focusAreaId"].as_str())
            .ok_or_else(|| invalid("Focus area is not bound by the filter matrix"))?
            .to_owned();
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
            let assigned_group_ids = shard_groups
                .iter()
                .map(|(_, group)| Ok(nonblank(group.get("groupId"), "groupId")?.to_owned()))
                .collect::<Result<Vec<_>, AppError>>()?;
            let input_path = inputs_directory.join(format!("{reviewer_id}.json"));
            let reviewer_output_directory = outputs_directory.join(&reviewer_id);
            #[expect(
                clippy::create_dir,
                reason = "Each manifest reviewer output directory must be created exactly once"
            )]
            fs::create_dir(&reviewer_output_directory).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot create reviewer output directory",
                    error,
                )
            })?;
            let mut reviewer = json!({
                "reviewerId": reviewer_id,
                "focusAreaId": focus_area_id,
                "focusArea": path_text(area)?,
                "shardIndex": shard_index,
                "shardCount": shard_count,
                "assignedGroupIds": assigned_group_ids,
                "inputPath": path_text(&input_path)?,
                "outputDirectory": path_text(&reviewer_output_directory)?,
                "dispatch": if pending_count == 0 { "excluded" } else { "review" }
            });
            let items = shard_pending_indices
                .iter()
                .map(|&group_index| {
                    serde_json::from_value::<FileGroup>(inventory_groups[group_index].clone())
                        .map_err(|error| {
                            caused_by(
                                ss_ai_runtime::ErrorKind::InvalidInput,
                                "Invalid review inventory group",
                                error,
                            )
                            .into()
                        })
                })
                .collect::<Result<Vec<_>, AppError>>()?;
            let mut shard_assessments = Vec::new();
            for group_id in &assigned_group_ids {
                if let Some(assessments) = excluded_by_group.get(group_id) {
                    shard_assessments.extend(assessments.iter().cloned());
                }
            }
            let input = ReviewerInput {
                schema_version: REVIEWER_INPUT_SCHEMA_VERSION,
                assigned_group_ids,
                items,
                precursor_exclusions: shard_assessments,
            };
            let input = serde_json::to_value(input).map_err(AppError::from)?;
            write_new(&input_path, &input, clock)?;
            if let Some(directory) = &artifact_directory {
                reviewer["artifactPath"] =
                    json!(path_text(&directory.join(format!("{reviewer_id}.json")))?);
            }
            if pending_count == 0 {
                excluded_count += 1;
            }
            reviewers.push(reviewer);
        }
    }
    let mut manifest = json!({
        "schemaVersion":5,
        "sourceRoot":handoff.source_root,
        "pinnedCommit":handoff.pinned_commit,
        "upstreamArtifactDigest":handoff.upstream_artifact_digest,
        "inventoryPath":path_text(&inventory_path)?,
        "fileGroupsPath":path_text(&groups_path)?,
        "filterManifestPath":path_text(&source_filter_manifest_path)?,
        "filterDecisionsPath":path_text(&filter_decisions_path)?,
        "scopePath":path_text(&handoff.scope_path)?,
        "overviewPath":path_text(&handoff.overview_path)?,
        "includePreExisting":handoff.include_pre_existing,
        "repositoryInstructions":handoff.repository_instructions,
        "sourceGeneration":handoff.source_generation,
        "reviewDetectionPath":path_text(&root.join("review-detection.json"))?,
        "writeupManifestPath":path_text(&root.join("writeup-manifest.json"))?,
        "findingsIndexPath":path_text(&root.join("findings-index.json"))?,
        "inputsDirectory":path_text(&inputs_directory)?,
        "outputsDirectory":path_text(&outputs_directory)?,
        "writeupOutputsDirectory":path_text(&writeup_outputs_directory)?,
        "reviewers":reviewers
    });
    if let Some(repository) = &repository {
        manifest["repositoryRoot"] = json!(path_text(repository)?);
    }
    if let Some(identity) = &handoff.historical_pull_request {
        manifest["historicalPullRequest"] = identity.clone();
    }
    // Publishing the authority last prevents workers from using partial preparation.
    write_new(&manifest_path, &manifest, clock)?;
    drop(_focus_lock);
    Ok(
        json!({"manifestPath":path_text(&manifest_path)?,"inventoryPath":path_text(&inventory_path)?,"fileGroupsPath":path_text(&groups_path)?,"filterDecisionsPath":path_text(&filter_decisions_path)?,"reviewerCount":reviewers.len(),"dispatchCount":reviewers.iter().filter(|reviewer| reviewer["dispatch"] == "review").count(),"excludedReviewerCount":excluded_count,"fileCount":array(Some(&files), "files")?.len(),"focusAreaCount":areas.len(),"groupCount":array(Some(&groups), "groups")?.len(),"maxGroupsPerReviewer":max_groups_per_reviewer.get()}),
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
    manifest_path: &Path,
    artifact_directory: &Path,
    phase: ValidationPhase,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let manifest_path = full_path(manifest_path)?;
    let manifest_bytes =
        read_bytes(&manifest_path, clock)?.ok_or_else(|| invalid("Review manifest disappeared"))?;
    let session = manifest_path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| invalid("Review manifest requires a session parent"))?;
    let manifest = read_manifest(&manifest_path, clock)?;
    let value = manifest.as_value();
    let pinned_commit = value.get("pinnedCommit").and_then(Value::as_str);
    let generation = value
        .get("sourceGeneration")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("Review manifest lacks source generation"))?;
    let source = crate::source_checkout::verify_source_record(
        session,
        pinned_commit,
        Some(generation),
        clock,
    )?;
    if source.source_root != nonblank(value.get("sourceRoot"), "sourceRoot")?
        || source.pinned_commit.as_deref() != pinned_commit
    {
        return Err(invalid("Review manifest source authority is stale"));
    }
    let upstream = Path::new(nonblank(
        value.get("filterDecisionsPath"),
        "filterDecisionsPath",
    )?);
    let upstream_bytes =
        read_bytes(upstream, clock)?.ok_or_else(|| invalid("Review filter handoff is missing"))?;
    if bytes_hash(&upstream_bytes)
        != nonblank(
            value.get("upstreamArtifactDigest"),
            "upstreamArtifactDigest",
        )?
    {
        return Err(invalid(
            "Review manifest upstream artifact digest no longer matches",
        ));
    }
    let (path, phase_name) = match phase {
        ValidationPhase::Detection => (
            Path::new(nonblank(
                value.get("reviewDetectionPath"),
                "reviewDetectionPath",
            )?),
            "detection",
        ),
        ValidationPhase::Writeups => (
            Path::new(nonblank(
                value.get("findingsIndexPath"),
                "findingsIndexPath",
            )?),
            "writeups",
        ),
    };
    let bytes = read_bytes(path, clock)?
        .ok_or_else(|| invalid(&format!("{phase_name} aggregate is missing")))?;
    let aggregate = parse_json(&bytes)?;
    match phase {
        ValidationPhase::Detection => {
            validate_detection_aggregate(value, &aggregate)?;
            validate_detection_manifest_digest(&manifest_bytes, &aggregate)?;
        }
        ValidationPhase::Writeups => {
            let detection = parse_json(
                &read_bytes(
                    Path::new(nonblank(
                        value.get("reviewDetectionPath"),
                        "reviewDetectionPath",
                    )?),
                    clock,
                )?
                .ok_or_else(|| invalid("Review-detection aggregate is missing"))?,
            )?;
            validate_detection_aggregate(value, &detection)?;
            validate_detection_manifest_digest(&manifest_bytes, &detection)?;
            validate_findings_index(value, &aggregate, artifact_directory, clock)?;
        }
    }
    Ok(json!({"isValid":true,"phase":phase_name,"aggregate":aggregate}))
}

fn validate_findings_index(
    manifest: &Value,
    index: &Value,
    artifact_directory: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    if index.get("schemaVersion") != Some(&json!(1)) {
        return Err(invalid("Invalid findings-index schema version"));
    }
    let reviewer_ids = array(manifest.get("reviewers"), "reviewers")?
        .iter()
        .map(|reviewer| {
            let id = nonblank(reviewer.get("reviewerId"), "reviewerId")?;
            let expected = full_path(artifact_directory)?.join(format!("{id}.json"));
            let actual = full_path(Path::new(nonblank(
                reviewer.get("artifactPath"),
                "artifactPath",
            )?))?;
            if normalize_path(&expected) != normalize_path(&actual) {
                return Err(invalid(
                    "Review manifest artifact path leaves the supplied artifact directory",
                ));
            }
            Ok(id.to_owned())
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    let report = findings::validate_artifacts(artifact_directory, &reviewer_ids, clock)?;
    if report.get("isValid") != Some(&json!(true)) {
        return Err(invalid("Published reviewer finding artifacts are invalid"));
    }
    let index_items = array(index.get("findings"), "findings")?;
    let indexed: HashSet<_> = index_items
        .iter()
        .filter_map(|entry| entry.get("writeupId").and_then(Value::as_str))
        .collect();
    ensure_unique_writeup_ids(index_items, "Findings index")?;
    let artifacts = findings::validate_artifacts(artifact_directory, &reviewer_ids, clock)?;
    for entry in array(index.get("findings"), "findings")? {
        let reviewer_id = nonblank(entry.get("reviewerId"), "reviewerId")?;
        let finding_id = nonblank(entry.get("id"), "id")?;
        let artifact = array(artifacts.get("artifacts"), "artifacts")?
            .iter()
            .find(|artifact| artifact.get("reviewerId") == Some(&json!(reviewer_id)))
            .ok_or_else(|| invalid("Findings index names an unknown reviewer"))?;
        let artifact_path = Path::new(nonblank(artifact.get("path"), "path")?);
        let document = findings::read_artifact(artifact_path, clock)?;
        let stored = array(document.get("findings"), "findings")?
            .iter()
            .find(|finding| finding.get("id").and_then(Value::as_str) == Some(finding_id))
            .ok_or_else(|| invalid("Findings index names an absent reviewer finding"))?;
        if entry.get("finding") != Some(stored) {
            return Err(invalid(
                "Findings index differs from its published reviewer artifact",
            ));
        }
    }
    let writeup_manifest = parse_json(
        &read_bytes(
            Path::new(nonblank(
                manifest.get("writeupManifestPath"),
                "writeupManifestPath",
            )?),
            clock,
        )?
        .ok_or_else(|| invalid("Writeup manifest is missing"))?,
    )?;
    let expected: HashSet<_> = array(writeup_manifest.get("items"), "items")?
        .iter()
        .filter_map(|entry| entry.get("writeupId").and_then(Value::as_str))
        .collect();
    if indexed != expected {
        return Err(invalid(
            "Findings index does not cover every writeup exactly once",
        ));
    }
    Ok(())
}
/// Reports private Phase 2B attempts without changing workflow state.
pub fn detection_status(manifest_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    private_status(manifest_path, false, clock)
}

/// Reports private Phase 2C attempts without changing workflow state.
pub fn writeup_status(manifest_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    private_status(manifest_path, true, clock)
}

fn private_status(
    manifest_path: &Path,
    writeups: bool,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let manifest_path = full_path(manifest_path)?;
    let manifest = read_manifest(&manifest_path, clock)?;
    let value = manifest.as_value();
    if writeups {
        let valid_paths = NormalizedInventoryPaths::read(value, clock)?;
        let path = Path::new(nonblank(
            value.get("writeupManifestPath"),
            "writeupManifestPath",
        )?);
        let bytes = read_bytes(path, clock)?
            .ok_or_else(|| invalid("Writeup manifest is missing; aggregate Phase 2B first"))?;
        let document = parse_json(&bytes)?;
        let mut complete = Vec::new();
        let mut missing = Vec::new();
        let mut invalid = Vec::new();
        for item in array(document.get("items"), "items")? {
            let item_id = nonblank(item.get("writeupId"), "writeupId")?;
            let (attempts, diagnostics) = crate::private_outputs::attempts(
                Path::new(nonblank(item.get("outputDirectory"), "outputDirectory")?),
                "",
                clock,
            )?;
            invalid.extend(diagnostics);
            let mut complete_attempt = false;
            for attempt in attempts {
                match validate_writeup_attempt_for_item_with_paths(
                    item,
                    &attempt.value,
                    &valid_paths,
                ) {
                    Ok(_) => {
                        complete_attempt = true;
                    }
                    Err(error) => invalid.push(format!("{}: {error}", attempt.path.display())),
                }
            }
            if complete_attempt {
                complete.push(json!(item_id));
            } else {
                missing.push(json!(item_id));
            }
        }
        let aggregate_present = Path::new(nonblank(
            value.get("findingsIndexPath"),
            "findingsIndexPath",
        )?)
        .exists();
        if aggregate_present {
            complete = array(document.get("items"), "items")?
                .iter()
                .map(|item| item["writeupId"].clone())
                .collect();
            missing.clear();
        }
        return Ok(
            json!({"phase":"writeups","manifestPath":path_text(&manifest_path)?,"completedItemIds":complete,"missingItemIds":missing,"allComplete":missing.is_empty(),"invalidAttemptCount":invalid.len(),"invalidAttempts":invalid,"aggregatePresent":aggregate_present}),
        );
    }
    let mut complete = Vec::new();
    let mut missing = Vec::new();
    let mut invalid = Vec::new();
    for reviewer in array(value.get("reviewers"), "reviewers")? {
        let id = nonblank(reviewer.get("reviewerId"), "reviewerId")?;
        let (attempts, diagnostics) = crate::private_outputs::attempts(
            Path::new(nonblank(
                reviewer.get("outputDirectory"),
                "outputDirectory",
            )?),
            "",
            clock,
        )?;
        invalid.extend(diagnostics);
        if reviewer.get("dispatch") == Some(&json!("excluded")) {
            for attempt in attempts {
                if let Err(error) = validate_reviewer_attempt(&attempt.value, id) {
                    invalid.push(format!("{}: {error}", attempt.path.display()));
                }
            }
            complete.push(json!(id));
            continue;
        }
        let mut complete_attempt = false;
        for attempt in attempts {
            match validate_reviewer_attempt(&attempt.value, id) {
                Ok(()) => complete_attempt = true,
                Err(error) => invalid.push(format!("{}: {error}", attempt.path.display())),
            }
        }
        if complete_attempt {
            complete.push(json!(id));
        } else {
            missing.push(json!(id));
        }
    }
    let aggregate_present = Path::new(nonblank(
        value.get("reviewDetectionPath"),
        "reviewDetectionPath",
    )?)
    .exists();
    if aggregate_present {
        complete = array(value.get("reviewers"), "reviewers")?
            .iter()
            .map(|reviewer| reviewer["reviewerId"].clone())
            .collect();
        missing.clear();
    }
    Ok(
        json!({"phase":"detection","manifestPath":path_text(&manifest_path)?,"completedItemIds":complete,"missingItemIds":missing,"allComplete":missing.is_empty(),"invalidAttemptCount":invalid.len(),"invalidAttempts":invalid,"aggregatePresent":aggregate_present}),
    )
}

/// Aggregates Phase 2B reviewer attempts into immutable detection and writeup manifests.
pub fn aggregate_detection(manifest_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let manifest_path = full_path(manifest_path)?;
    let manifest = read_manifest(&manifest_path, clock)?;
    let value = manifest.as_value();
    let detection_path = Path::new(nonblank(
        value.get("reviewDetectionPath"),
        "reviewDetectionPath",
    )?);
    let detection = if detection_path.exists() {
        parse_json(
            &read_bytes(detection_path, clock)?
                .ok_or_else(|| invalid("Detection aggregate disappeared"))?,
        )?
    } else {
        let mut reviewers = Vec::new();
        for reviewer in array(value.get("reviewers"), "reviewers")? {
            let id = nonblank(reviewer.get("reviewerId"), "reviewerId")?;
            let input = read_reviewer_input(
                Path::new(nonblank(reviewer.get("inputPath"), "inputPath")?),
                clock,
            )?;
            let output = if reviewer.get("dispatch") == Some(&json!("excluded")) {
                json!({"schemaVersion":1,"reviewerId":id,"excludedFiles":[],"assessments":[]})
            } else {
                accepted_reviewer_attempt(reviewer, id, clock)?
            };
            if input
                .assigned_group_ids
                .iter()
                .any(|id| id.trim().is_empty())
                || input
                    .items
                    .iter()
                    .any(|group| group.group_id.trim().is_empty())
            {
                return Err(invalid("Reviewer input contains an empty group identity"));
            }
            reviewers.push(json!({
                "reviewerId": id,
                "excludedFiles": output["excludedFiles"],
                "assessments": output["assessments"],
                "precursorExclusions": input.precursor_exclusions
            }));
        }
        let manifest_bytes = read_bytes(&manifest_path, clock)?
            .ok_or_else(|| invalid("Review manifest disappeared"))?;
        crate::private_outputs::publish_authoritative(
            detection_path,
            &json!({"schemaVersion":1,"manifestSha256":bytes_hash(&manifest_bytes),"reviewers":reviewers}),
            clock,
        )?
    };
    validate_detection_aggregate(value, &detection)?;
    let writeup_path = Path::new(nonblank(
        value.get("writeupManifestPath"),
        "writeupManifestPath",
    )?);
    if writeup_path.exists() {
        let persisted = parse_json(
            &read_bytes(writeup_path, clock)?
                .ok_or_else(|| invalid("Writeup manifest disappeared"))?,
        )?;
        let expected = derive_writeup_manifest(value, &detection, clock)?;
        if persisted != expected {
            return Err(invalid(
                "Persisted writeup manifest disagrees with authoritative review detection",
            ));
        }
    } else {
        let candidate = derive_writeup_manifest(value, &detection, clock)?;
        let persisted =
            crate::private_outputs::publish_authoritative(writeup_path, &candidate, clock)?;
        if persisted != candidate {
            return Err(invalid(
                "Concurrent writeup manifest disagrees with authoritative review detection",
            ));
        }
    }
    Ok(detection)
}

fn validate_detection_aggregate(manifest: &Value, detection: &Value) -> Result<(), AppError> {
    if detection.get("schemaVersion") != Some(&json!(1)) {
        return Err(invalid("Invalid review-detection schema version"));
    }

    let expected: HashSet<_> = array(manifest.get("reviewers"), "reviewers")?
        .iter()
        .filter_map(|reviewer| reviewer.get("reviewerId").and_then(Value::as_str))
        .collect();
    let actual: HashSet<_> = array(detection.get("reviewers"), "reviewers")?
        .iter()
        .filter_map(|reviewer| reviewer.get("reviewerId").and_then(Value::as_str))
        .collect();
    if actual != expected {
        return Err(invalid(
            "Review-detection aggregate has incomplete reviewer coverage",
        ));
    }
    if actual.len() != array(detection.get("reviewers"), "reviewers")?.len() {
        return Err(invalid(
            "Review-detection aggregate contains duplicate reviewer IDs",
        ));
    }
    if detection
        .get("manifestSha256")
        .and_then(Value::as_str)
        .is_none_or(|digest| digest.len() != 64)
    {
        return Err(invalid(
            "Review-detection aggregate lacks a manifest digest",
        ));
    }
    Ok(())
}

fn validate_detection_manifest_digest(
    manifest_bytes: &[u8],
    detection: &Value,
) -> Result<(), AppError> {
    if detection.get("manifestSha256").and_then(Value::as_str)
        != Some(bytes_hash(manifest_bytes).as_str())
    {
        return Err(invalid(
            "Review-detection manifest digest does not match the work manifest",
        ));
    }
    Ok(())
}

#[cfg(feature = "private-test-util")]
/// Exposes detection-derived writeup manifest construction to integration tests.
#[cfg(feature = "private-test-util")]
pub fn derive_writeup_manifest_for_test(
    manifest: &Value,
    detection: &Value,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    derive_writeup_manifest(manifest, detection, clock)
}

/// Exposes detection manifest digest validation to integration tests.
#[cfg(feature = "private-test-util")]
pub fn validate_detection_manifest_digest_for_test(
    manifest_bytes: &[u8],
    detection: &Value,
) -> Result<(), AppError> {
    validate_detection_manifest_digest(manifest_bytes, detection)
}

fn derive_writeup_manifest(
    manifest: &Value,
    detection: &Value,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let reviewers: HashMap<_, _> = array(manifest.get("reviewers"), "reviewers")?
        .iter()
        .map(|reviewer| {
            Ok((
                nonblank(reviewer.get("reviewerId"), "reviewerId")?,
                reviewer,
            ))
        })
        .collect::<Result<_, AppError>>()?;
    let output_directory = Path::new(nonblank(
        manifest.get("writeupOutputsDirectory"),
        "writeupOutputsDirectory",
    )?);
    let inputs_directory = output_directory
        .parent()
        .ok_or_else(|| invalid("Writeup outputs require a parent"))?
        .join("writeup-inputs");
    fs::create_dir_all(&inputs_directory).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create writeup input directory",
            error,
        )
    })?;
    let mut items = Vec::new();
    for result in array(detection.get("reviewers"), "reviewers")? {
        let reviewer_id = nonblank(result.get("reviewerId"), "reviewerId")?;
        let reviewer = *reviewers
            .get(reviewer_id)
            .ok_or_else(|| invalid("Detection aggregate names an unknown reviewer"))?;
        for (index, assessment) in array(result.get("assessments"), "assessments")?
            .iter()
            .enumerate()
        {
            let writeup_id = format!("{reviewer_id}-W{:03}", index.saturating_add(1));
            let input_path = inputs_directory.join(format!("{writeup_id}.json"));
            let input = json!({"schemaVersion":1,"writeupId":writeup_id,"reviewerId":reviewer_id,"assessment":assessment});
            if !input_path.exists() {
                let persisted =
                    crate::private_outputs::publish_authoritative(&input_path, &input, clock)?;
                if persisted != input {
                    return Err(invalid(
                        "Concurrent writeup input differs from authoritative review detection",
                    ));
                }
            } else if parse_json(
                &read_bytes(&input_path, clock)?
                    .ok_or_else(|| invalid("Writeup input disappeared"))?,
            )? != input
            {
                return Err(invalid(
                    "Writeup input conflicts with authoritative detection",
                ));
            }

            let item_output = output_directory.join(&writeup_id);
            fs::create_dir_all(&item_output).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot create writeup output directory",
                    error,
                )
            })?;
            items.push(json!({"writeupId":writeup_id,"reviewerId":reviewer_id,"focusArea":reviewer["focusArea"],"artifactPath":reviewer["artifactPath"],"inputPath":path_text(&input_path)?,"outputDirectory":path_text(&item_output)?}));
        }
    }
    ensure_unique_writeup_ids(&items, "Writeup manifest")?;
    Ok(
        json!({"schemaVersion":1,"detectionManifestSha256":detection["manifestSha256"],"items":items}),
    )
}
fn accepted_reviewer_attempt(
    reviewer: &Value,
    reviewer_id: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let (attempts, _) = crate::private_outputs::attempts(
        Path::new(nonblank(
            reviewer.get("outputDirectory"),
            "outputDirectory",
        )?),
        "",
        clock,
    )?;
    attempts
        .into_iter()
        .find_map(|attempt| {
            validate_reviewer_attempt(&attempt.value, reviewer_id)
                .ok()
                .map(|()| attempt.value)
        })
        .ok_or_else(|| {
            invalid(&format!(
                "Reviewer '{reviewer_id}' has no valid detection attempt"
            ))
        })
}

fn ensure_unique_writeup_ids(items: &[Value], label: &str) -> Result<(), AppError> {
    let mut ids = HashSet::new();
    for item in items {
        let id = nonblank(item.get("writeupId"), "writeupId")?;
        if !ids.insert(id) {
            return Err(invalid(&format!(
                "{label} contains duplicate writeup ID '{id}'"
            )));
        }
    }
    Ok(())
}

#[cfg(feature = "private-test-util")]
/// Exposes duplicate writeup ID validation to integration tests.
#[cfg(feature = "private-test-util")]
pub fn ensure_unique_writeup_ids_for_test(items: &[Value], label: &str) -> Result<(), AppError> {
    ensure_unique_writeup_ids(items, label)
}

/// Exposes full writeup-attempt validation to integration tests.
#[cfg(feature = "private-test-util")]
pub fn validate_writeup_attempt_for_item_for_test(
    manifest: &Value,
    item: &Value,
    value: &Value,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    validate_writeup_attempt_for_item(manifest, item, value, clock)
}

/// Exposes strict reviewer-attempt diagnostics to integration tests.
#[cfg(feature = "private-test-util")]
pub fn validate_reviewer_attempt_for_test(
    value: &Value,
    reviewer_id: &str,
) -> Result<(), AppError> {
    validate_reviewer_attempt(value, reviewer_id)
}

pub(crate) fn validate_reviewer_attempt(value: &Value, reviewer_id: &str) -> Result<(), AppError> {
    let expected_version = 1;
    validate_schema_version(value, "reviewer", expected_version)?;
    let attempt: ReviewerAttempt = deserialize_with_path(value).map_err(|(error, path)| {
        invalid(&format!(
            "Invalid reviewer attempt envelope{}: {error}",
            path.map_or_else(String::new, |path| format!(" at {}", path.render()))
        ))
    })?;
    if attempt.reviewer_id != reviewer_id {
        return Err(invalid(&format!(
            "Invalid reviewer attempt envelope at reviewerId: expected {reviewer_id:?}, got {:?}",
            attempt.reviewer_id
        )));
    }
    Ok(())
}

pub(crate) fn validate_writeup_attempt(value: &Value) -> Result<Value, AppError> {
    validate_schema_version(value, "writeup", 1)?;
    let envelope: WriteupAttempt = deserialize_with_path(value).map_err(|(error, path)| {
        let location = path.map(|path| {
            malformed_reference_location(value, &path).unwrap_or_else(|| path.render())
        });
        invalid(&format!(
            "Invalid writeup attempt envelope{}: {error}",
            location.map_or_else(String::new, |location| format!(" at {location}"))
        ))
    })?;
    findings::validate_authored_content(serde_json::to_value(envelope.finding)?)
}

/// Reports version mismatches before typed deserialization can obscure the field.
fn validate_schema_version(value: &Value, kind: &str, expected: u64) -> Result<(), AppError> {
    let actual = value.get("schemaVersion");
    if actual.and_then(Value::as_u64) == Some(expected) {
        return Ok(());
    }
    Err(invalid(&format!(
        "Invalid {kind} attempt envelope at schemaVersion: expected {expected}, got {}",
        actual.map_or_else(|| "missing".to_owned(), Value::to_string)
    )))
}

/// Adds the actionable shape hint only when the actual failure is that element.
fn malformed_reference_location(value: &Value, path: &DeserializationPath) -> Option<String> {
    let [
        DeserializationPathComponent::Field(finding),
        DeserializationPathComponent::Field(references),
        DeserializationPathComponent::Index(index),
    ] = path.0.as_slice()
    else {
        return None;
    };
    if finding != "finding" || references != "references" {
        return None;
    }
    let reference = value
        .pointer("/finding/references")?
        .as_array()?
        .get(*index)?;
    (!reference.is_object()).then(|| {
        format!(
            "{}: expected {{\"text\": \"...\", \"url\"?: \"...\"}} object, got {}",
            path.render(),
            json_kind(reference)
        )
    })
}

/// Identifies one key or sequence element on a failed deserialization path.
#[derive(Clone, Debug, Eq, PartialEq)]
enum DeserializationPathComponent {
    /// A named object member selected by its JSON field.
    Field(String),
    /// A zero-based array member selected by its JSON position.
    Index(usize),
}

/// Retains the exact JSON route to a typed deserialization failure.
#[derive(Clone, Debug, Eq, PartialEq)]
struct DeserializationPath(Vec<DeserializationPathComponent>);

impl DeserializationPath {
    /// Formats the path with the same notation used by workflow diagnostics.
    fn render(&self) -> String {
        let mut rendered = String::new();
        for component in &self.0 {
            match component {
                DeserializationPathComponent::Field(field) => {
                    if !rendered.is_empty() {
                        rendered.push('.');
                    }
                    rendered.push_str(field);
                }
                DeserializationPathComponent::Index(index) => {
                    rendered.push('[');
                    rendered.push_str(&index.to_string());
                    rendered.push(']');
                }
            }
        }
        rendered
    }
}

/// Shares the current route and first failure between nested Serde visitors.
#[derive(Debug)]
struct DeserializationPathTracker {
    /// Route currently being deserialized.
    current: Vec<DeserializationPathComponent>,
    /// First failing route, retained while the error unwinds through parent visitors.
    failure: Option<DeserializationPath>,
}

/// Wraps a JSON value deserializer so nested visitors record their exact route.
#[derive(Clone, Debug)]
struct TrackingDeserializer<D> {
    /// Underlying JSON-capable deserializer.
    inner: D,
    /// State shared across every nested deserialization operation.
    tracker: SharedPathTracker,
}

/// Allows nested Serde adapters to update one path without unsafe shared state.
type SharedPathTracker = Rc<RefCell<DeserializationPathTracker>>;

impl<'de, D> Deserializer<'de> for TrackingDeserializer<D>
where
    D: Deserializer<'de>,
{
    type Error = D::Error;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.inner.deserialize_any(TrackingVisitor {
            delegate: visitor,
            tracker: self.tracker,
        })
    }

    fn deserialize_enum<V>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.inner.deserialize_enum(name, variants, visitor)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map struct identifier ignored_any
    }
}

/// Preserves the typed visitor while wrapping every nested sequence and map.
#[derive(Clone, Debug)]
struct TrackingVisitor<V> {
    /// Typed visitor supplied by the derived or custom deserializer.
    delegate: V,
    /// State shared with the enclosing JSON route.
    tracker: SharedPathTracker,
}

impl<'de, V> Visitor<'de> for TrackingVisitor<V>
where
    V: Visitor<'de>,
{
    type Value = V::Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.delegate.expecting(formatter)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_bool(v)
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_i64(v)
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_u64(v)
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_f64(v)
    }

    fn visit_char<E>(self, v: char) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_char(v)
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_str(v)
    }

    fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_borrowed_str(v)
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_string(v)
    }

    fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_bytes(v)
    }

    fn visit_borrowed_bytes<E>(self, v: &'de [u8]) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_borrowed_bytes(v)
    }

    fn visit_byte_buf<E>(self, v: Vec<u8>) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_byte_buf(v)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_none()
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        self.delegate.visit_unit()
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        self.delegate.visit_some(TrackingDeserializer {
            inner: deserializer,
            tracker: self.tracker,
        })
    }

    fn visit_newtype_struct<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        self.delegate.visit_newtype_struct(TrackingDeserializer {
            inner: deserializer,
            tracker: self.tracker,
        })
    }

    fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        self.delegate.visit_seq(TrackingSeqAccess {
            inner: seq,
            tracker: self.tracker,
            next_index: 0,
        })
    }

    fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        self.delegate.visit_map(TrackingMapAccess {
            inner: map,
            tracker: self.tracker,
            pending_field: None,
        })
    }
}

/// Adds the current array index around each element's typed seed.
struct TrackingSeqAccess<A> {
    /// JSON sequence access owned by the original deserializer.
    inner: A,
    /// State shared with nested visitors.
    tracker: SharedPathTracker,
    /// Index assigned to the next element requested by the typed visitor.
    next_index: usize,
}

impl<'de, A> SeqAccess<'de> for TrackingSeqAccess<A>
where
    A: SeqAccess<'de>,
{
    type Error = A::Error;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: DeserializeSeed<'de>,
    {
        let index = self.next_index;
        self.next_index += 1;
        self.inner.next_element_seed(PathSeed {
            delegate: seed,
            tracker: Rc::clone(&self.tracker),
            component: DeserializationPathComponent::Index(index),
        })
    }
}

/// Adds the current object field around each value's typed seed.
struct TrackingMapAccess<A> {
    /// JSON map access owned by the original deserializer.
    inner: A,
    /// State shared with nested visitors.
    tracker: SharedPathTracker,
    /// Last key returned to the typed visitor and pending its value.
    pending_field: Option<String>,
}

impl<'de, A> MapAccess<'de> for TrackingMapAccess<A>
where
    A: MapAccess<'de>,
{
    type Error = A::Error;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
    where
        K: DeserializeSeed<'de>,
    {
        let Some(key) = self.inner.next_key::<String>()? else {
            self.pending_field = None;
            return Ok(None);
        };
        self.pending_field = Some(key.clone());
        let result = seed.deserialize(StringDeserializer::<A::Error>::new(key.clone()));
        if result.is_err() {
            let mut tracker = self.tracker.borrow_mut();
            if tracker.failure.is_none() {
                let mut path = tracker.current.clone();
                path.push(DeserializationPathComponent::Field(key));
                tracker.failure = Some(DeserializationPath(path));
            }
        }
        result.map(Some)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
    where
        V: DeserializeSeed<'de>,
    {
        let field = self.pending_field.take().ok_or_else(|| {
            serde::de::Error::custom("typed map requested a value without a preceding key")
        })?;
        self.inner.next_value_seed(PathSeed {
            delegate: seed,
            tracker: Rc::clone(&self.tracker),
            component: DeserializationPathComponent::Field(field),
        })
    }
}

/// Applies one path component for the duration of one nested typed value.
struct PathSeed<S> {
    /// Seed selected by the original typed visitor.
    delegate: S,
    /// State shared with all enclosing path components.
    tracker: SharedPathTracker,
    /// Component represented by this seed's value.
    component: DeserializationPathComponent,
}

impl<'de, S> DeserializeSeed<'de> for PathSeed<S>
where
    S: DeserializeSeed<'de>,
{
    type Value = S::Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        self.tracker.borrow_mut().current.push(self.component);
        let failure_path = DeserializationPath(self.tracker.borrow().current.clone());
        let result = self.delegate.deserialize(TrackingDeserializer {
            inner: deserializer,
            tracker: Rc::clone(&self.tracker),
        });
        {
            let mut tracker = self.tracker.borrow_mut();
            _ = tracker.current.pop();
            if result.is_err() && tracker.failure.is_none() {
                tracker.failure = Some(failure_path);
            }
        }
        result
    }
}

/// Deserializes one strict workflow record while retaining nested field paths.
fn deserialize_with_path<T>(
    value: &Value,
) -> Result<T, (serde_json::Error, Option<DeserializationPath>)>
where
    T: for<'de> Deserialize<'de>,
{
    let tracker = Rc::new(RefCell::new(DeserializationPathTracker {
        current: Vec::new(),
        failure: None,
    }));
    let deserializer = value.clone().into_deserializer();
    let result = T::deserialize(TrackingDeserializer {
        inner: deserializer,
        tracker: Rc::clone(&tracker),
    });
    result.map_err(|error| {
        let path = tracker.borrow_mut().failure.take();
        (error, path)
    })
}

/// Names a JSON value kind in diagnostics without serializing worker content.
fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Validates one Phase 2C attempt against immutable reviewed inventory.
#[cfg(feature = "private-test-util")]
pub(crate) fn validate_writeup_attempt_for_item(
    manifest: &Value,
    item: &Value,
    value: &Value,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let valid_paths = NormalizedInventoryPaths::read(manifest, clock)?;
    validate_writeup_attempt_for_item_with_paths(item, value, &valid_paths)
}

pub(crate) fn validate_writeup_attempt_for_item_with_paths(
    item: &Value,
    value: &Value,
    valid_paths: &NormalizedInventoryPaths,
) -> Result<Value, AppError> {
    let finding = validate_writeup_attempt(value)?;
    validate_finding_inventory_paths(&finding, valid_paths)?;
    if value.get("reviewerId").is_some() && value.get("reviewerId") != item.get("reviewerId") {
        return Err(invalid("Writeup attempt belongs to another reviewer"));
    }
    Ok(finding)
}

/// Returns the immutable manifest and Phase 2C writeup plan.
pub(crate) fn collect_pending_writeups_for_manifest(
    manifest_path: &Path,
    clock: &dyn Clock,
) -> Result<(Value, Value), AppError> {
    let manifest = read_manifest(manifest_path, clock)?.as_value().clone();
    let path = Path::new(nonblank(
        manifest.get("writeupManifestPath"),
        "writeupManifestPath",
    )?);
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("Writeup manifest is missing"))?;
    Ok((manifest, parse_json(&bytes)?))
}

/// Selects the immutable writeup owned by one explicit reviewer assignment.
pub(crate) fn select_writeup_assignment<'a>(
    writeup_manifest: &'a Value,
    reviewer_id: &str,
    writeup_id: &str,
) -> Result<&'a Value, AppError> {
    array(writeup_manifest.get("items"), "items")?
        .iter()
        .find(|item| {
            item.get("reviewerId").and_then(Value::as_str) == Some(reviewer_id)
                && item.get("writeupId").and_then(Value::as_str) == Some(writeup_id)
        })
        .ok_or_else(|| invalid("Explicit writeup assignment is absent from the immutable manifest"))
}

/// Aggregates Phase 2C formatted findings into a write-once index.
pub fn aggregate_writeups(manifest_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let manifest = read_manifest(manifest_path, clock)?;
    let value = manifest.as_value();
    let index_path = Path::new(nonblank(
        value.get("findingsIndexPath"),
        "findingsIndexPath",
    )?);
    if let Some(bytes) = read_bytes(index_path, clock)? {
        return parse_json(&bytes);
    }
    let writeup_path = Path::new(nonblank(
        value.get("writeupManifestPath"),
        "writeupManifestPath",
    )?);
    let writeup_manifest = parse_json(
        &read_bytes(writeup_path, clock)?.ok_or_else(|| invalid("Writeup manifest is missing"))?,
    )?;
    let valid_paths = NormalizedInventoryPaths::read(value, clock)?;
    let mut indexed = Vec::new();
    let mut by_reviewer: HashMap<String, Vec<(String, Value)>> = HashMap::new();
    for item in array(writeup_manifest.get("items"), "items")? {
        let writeup_id = nonblank(item.get("writeupId"), "writeupId")?;
        let output_directory = Path::new(nonblank(item.get("outputDirectory"), "outputDirectory")?);
        let (attempts, _) = crate::private_outputs::attempts(output_directory, "", clock)?;
        let finding = attempts
            .into_iter()
            .find_map(|attempt| {
                validate_writeup_attempt_for_item_with_paths(item, &attempt.value, &valid_paths)
                    .ok()
            })
            .ok_or_else(|| invalid(&format!("Writeup '{writeup_id}' has no valid attempt")))?;
        validate_finding_inventory_paths(&finding, &valid_paths)?;
        let reviewer_id = nonblank(item.get("reviewerId"), "reviewerId")?.to_owned();
        by_reviewer
            .entry(reviewer_id.clone())
            .or_default()
            .push((writeup_id.to_owned(), finding.clone()));
        indexed.push(json!({"writeupId":writeup_id,"reviewerId":reviewer_id,"focusArea":item["focusArea"],"authoredFinding":finding}));
    }
    let mut materialized: HashMap<String, Value> = HashMap::new();
    for reviewer in array(value.get("reviewers"), "reviewers")? {
        let reviewer_id = nonblank(reviewer.get("reviewerId"), "reviewerId")?;
        let artifact_path = Path::new(nonblank(reviewer.get("artifactPath"), "artifactPath")?);
        let entries = by_reviewer.get(reviewer_id).map_or(&[][..], Vec::as_slice);
        let artifact = findings::publish_reviewer_findings(
            artifact_path,
            reviewer_id,
            nonblank(reviewer.get("focusArea"), "focusArea")?,
            entries,
            clock,
        )?;
        for finding in array(artifact.get("findings"), "findings")? {
            if let Some(writeup_id) = finding
                .get("sourceFindingIds")
                .and_then(Value::as_array)
                .and_then(|ids| ids.first())
                .and_then(Value::as_str)
            {
                materialized.insert(writeup_id.to_owned(), finding.clone());
            }
        }
    }
    for item in &mut indexed {
        let writeup_id = nonblank(item.get("writeupId"), "writeupId")?;
        let finding = materialized
            .get(writeup_id)
            .ok_or_else(|| invalid("Writeup has no materialized reviewer finding"))?;
        let finding_id = finding
            .get("id")
            .cloned()
            .ok_or_else(|| invalid("Materialized reviewer finding lacks an ID"))?;
        item.as_object_mut()
            .ok_or_else(|| invalid("Invalid findings index entry"))?
            .insert("id".to_owned(), finding_id);
        item.as_object_mut()
            .ok_or_else(|| invalid("Invalid findings index entry"))?
            .insert("finding".to_owned(), finding.clone());
        item.as_object_mut()
            .ok_or_else(|| invalid("Invalid findings index entry"))?
            .remove("authoredFinding");
    }
    let index = json!({"schemaVersion":1,"findings":indexed});
    crate::private_outputs::publish_authoritative(index_path, &index, clock)
}

fn validate_finding_inventory_paths(
    finding: &Value,
    valid_paths: &NormalizedInventoryPaths,
) -> Result<(), AppError> {
    let validate = |location: &Value, label: &str| {
        let path = nonblank(location.get("path"), label)?;
        if !valid_paths.contains(path)? {
            return Err(invalid(&format!(
                "Finding path '{path}' is absent from the reviewed inventory at {label}"
            )));
        }
        Ok::<_, AppError>(())
    };
    validate(
        finding
            .get("anchor")
            .ok_or_else(|| invalid("Finding lacks anchor"))?,
        "anchor.path",
    )?;
    if let Some(locations) = finding.get("impactedLocations").and_then(Value::as_array) {
        for (index, location) in locations.iter().enumerate() {
            validate(
                location,
                &format!("finding.impactedLocations[{index}].path"),
            )?;
        }
    }
    Ok(())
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

/// Confirms every original group remains represented without changed file metadata.
fn write_new(path: &Path, value: &Value, clock: &dyn Clock) -> Result<(), AppError> {
    if path.exists() {
        return Err(invalid("Prepared workflow artifact already exists"));
    }
    FileTransaction::open_existing_parent(path, clock)?
        .write_bytes(powershell_json(value)?.as_bytes())
}

/// Reads complete workflow text using byte-order-mark-aware decoding.
fn read_text(path: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("Required input is missing"))?;
    decode_text(&bytes)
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
    probe_directory_case_insensitive(path).unwrap_or(true)
}

/// Probes case identity through an entry inside the selected directory.
fn probe_directory_case_insensitive(path: &Path) -> Option<bool> {
    if !path.is_dir() {
        return None;
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            if let Some(result) = probe_case_path(path, &entry.file_name()) {
                return Some(result);
            }
        }
    }
    None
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
    if manifest.get("schemaVersion") != Some(&json!(5)) {
        if manifest.get("detectionManifestSha256").is_some()
            && manifest.get("schemaVersion") == Some(&json!(1))
        {
            return Err(invalid(
                "Received writeup-manifest.json; use the owning review-work/manifest.json instead",
            ));
        }
        if manifest.get("sealedDecisionsPath").is_some() {
            return Err(invalid(
                "Received a filter manifest; use the owning review-work/manifest.json instead",
            ));
        }
        if manifest.get("passCommitPath").is_some() {
            return Err(invalid(
                "Received a classification manifest; use the owning review-work/manifest.json instead",
            ));
        }
        return Err(invalid("Invalid manifest schema version"));
    }
    load_bound_filter(&manifest, scope_path, scope_bytes, clock)?;
    Ok(ValidatedManifest { value: manifest })
}

#[cfg(feature = "private-test-util")]
/// Exposes sibling-manifest diagnostics to integration tests.
pub fn parse_manifest_bytes_for_test(
    path: &Path,
    manifest: &[u8],
    clock: &dyn Clock,
) -> Result<(), AppError> {
    parse_manifest_bytes(path, manifest, clock).map(|_| ())
}

/// Loads the copied filter matrix after checking caller-supplied scope identity.
fn load_bound_filter(
    manifest: &Value,
    supplied_scope_path: &Path,
    supplied_scope_bytes: &[u8],
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let scope_path = Path::new(nonblank(manifest.get("scopePath"), "scopePath")?);
    if !supplied_scope_path.as_os_str().is_empty() {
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
    let filter_bytes = read_bytes(
        Path::new(nonblank(
            manifest.get("filterDecisionsPath"),
            "filterDecisionsPath",
        )?),
        clock,
    )?
    .ok_or_else(|| invalid("Copied filter decisions are missing"))?;
    let sealed = parse_json(decode_text(&filter_bytes)?.as_bytes())?;
    review_filter::check_sealed_schema(&sealed)?;
    review_filter::check_sealed_schema(&sealed)
}

/// Validates the shared identifier vocabulary without interpreting case.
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
mod tests {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::path::Path;

    use super::{NormalizedInventoryPaths, case_alias_allowed, inventory_absolute_path};

    #[test]
    fn inventory_path_normalizes_windows_verbatim_unc_and_mixed_separators() {
        let path = inventory_absolute_path(r"\\?\UNC\server\share\repository\src\mixed/path.rs")
            .expect("verbatim UNC path");
        assert_eq!(
            path.to_string_lossy().replace('\\', "/"),
            "//server/share/repository/src/mixed/path.rs"
        );
    }

    #[test]
    fn inventory_path_rejects_parent_traversal() {
        let error = inventory_absolute_path(r"C:\repository\src\..\outside.rs")
            .expect_err("parent traversal");
        assert!(error.to_string().contains("parent traversal"));
    }

    #[test]
    fn inventory_path_rejects_sibling_prefixes_and_preserves_case() {
        let source = inventory_absolute_path(r"C:\repository\src").expect("source");
        let sibling = inventory_absolute_path(r"C:\repository\src-extra\file.rs").expect("sibling");
        _ = sibling.strip_prefix(&source).expect_err("sibling prefix");

        let different_case =
            inventory_absolute_path(r"C:\repository\SRC\file.rs").expect("different case");
        assert!(different_case.to_string_lossy().contains("SRC"));
    }

    #[test]
    fn inventory_path_rejects_ambiguous_case_fallback() {
        let paths = NormalizedInventoryPaths {
            source_root: Path::new("root").to_path_buf(),
            exact: HashSet::from(["src/file.rs".to_owned(), "Src/file.rs".to_owned()]),
            folded: HashMap::from([(
                "src/file.rs".to_owned(),
                vec!["src/file.rs".to_owned(), "Src/file.rs".to_owned()],
            )]),
            case_insensitive_directories: RefCell::new(HashMap::from([(
                Path::new("root").to_path_buf(),
                Some(true),
            )])),
        };
        _ = paths
            .contains("SRC/file.rs")
            .expect_err("ambiguous case fallback");
    }

    #[test]
    fn normalized_inventory_prefers_an_exact_match_without_filesystem_probes() {
        let paths = NormalizedInventoryPaths {
            source_root: Path::new("root").to_path_buf(),
            exact: HashSet::from(["src/file.rs".to_owned()]),
            folded: HashMap::new(),
            case_insensitive_directories: RefCell::new(HashMap::new()),
        };
        assert!(paths.contains("src/file.rs").expect("exact inventory path"));
    }

    #[test]
    fn case_fallback_observes_each_containing_directory() {
        let root = Path::new("root");
        assert!(case_alias_allowed(
            root,
            "SRC/dir/file.rs",
            "src/dir/file.rs",
            &|directory| directory == root,
        ));
        assert!(!case_alias_allowed(
            root,
            "src/dir/FILE.rs",
            "src/dir/file.rs",
            &|directory| directory == root,
        ));
        assert!(case_alias_allowed(
            root,
            "src/dir/file.rs",
            "src/dir/file.rs",
            &|_| false,
        ));
    }
}
