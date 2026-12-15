//! Typed, file-backed assignments for Phase 1 focus-area leaves.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;
use std::fs;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{Clock, FileTransaction, NativeProcess, caused_by, fail, read_bytes};

use crate::focus_area_expansion;
use crate::focus_area_generation::{self, OperationLock};
use crate::focus_area_source::decode_text;
use crate::focus_area_verify;
use crate::instruction_sources;
use crate::source_checkout::{ReviewSourceRecord, lock_optional_source_record};
use crate::worker_input::{MAX_OUTPUT_LIMIT, MIN_OUTPUT_LIMIT};

const SCHEMA_VERSION: u32 = 1;
/// Version for generation-bound durable dispatch round records.
const VERIFICATION_ATTEMPTS_SCHEMA_VERSION: u32 = 3;
const MAX_VERIFICATION_SHARDS: usize = 16;
const MAX_LEAF_ID_BYTES: usize = 128;
const MAX_LEAF_PATH_BYTES: usize = 16 * 1024;
/// Directory name defined by the active-generation persistence layout.
const ACTIVE_GENERATIONS_DIRECTORY: &str = ".focus-area-generations";

/// Binds one registered reference to its immutable expansion inputs.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public assignment has a fixed schema"
)]
pub struct ReferenceExpansionAssignment {
    /// Version of the leaf assignment contract.
    pub schema_version: u32,
    /// Canonical installed review skill root.
    pub skill_root: String,
    /// Canonical `ss-ai` executable used for leaf commands.
    pub executable: String,
    /// Canonical error-recovery guide.
    pub error_recovery_path: String,
    /// Generation identifier resolved from the preparation directory.
    pub generation_id: String,
    /// Canonical private preparation directory.
    pub preparation_state: String,
    /// Verified source root available to the leaf, when source authority exists.
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub source_root: Option<String>,
    /// Verified pinned commit, when the source authority binds a pinned source.
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub pinned_commit: Option<String>,
    /// Verified source revision ordinal, when source authority exists.
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub source_generation: Option<u64>,
    /// Registered reference that the leaf expands.
    pub reference_id: String,
    /// Generation-local source identity snapshot.
    pub source_snapshot_path: String,
    /// Immutable expansion manifest used for reference lookups.
    pub expansion_manifest_path: String,
    /// Focus-area preparation guide consumed by the leaf.
    pub workflow_data_path: String,
    /// Focus-area data guide consumed by the leaf.
    pub focus_areas_guide_path: String,
    /// Recipe for applying reference expansions.
    pub expansion_recipe_path: String,
    /// Leaf-owned result draft path.
    pub result_output_path: String,
}

/// Binds frozen source ranges and provenance to one categorization worker.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public assignment has a fixed schema"
)]
pub struct ChapterCategorizationAssignment {
    /// Version of the leaf assignment contract.
    pub schema_version: u32,
    /// Canonical installed review skill root.
    pub skill_root: String,
    /// Canonical `ss-ai` executable used for leaf commands.
    pub executable: String,
    /// Canonical error-recovery guide.
    pub error_recovery_path: String,
    /// Generation identifier resolved from the preparation directory.
    pub generation_id: String,
    /// Canonical private preparation directory.
    pub preparation_state: String,
    /// Stable worker identifier used only for coordination.
    pub worker_id: String,
    /// Destination for the worker's partial focus-area map.
    pub output_part_path: String,
    /// Generation-local source identity snapshot.
    pub source_snapshot_path: String,
    /// Immutable expansion manifest used to validate reference identities.
    pub expansion_manifest_path: String,
    /// Installed focus-area format guide.
    pub format_guide_path: String,
    /// Focus-area map schema used to validate the output.
    pub map_schema_path: String,
    /// Recipe for validating a focus-area map.
    pub validate_map_recipe_path: String,
    /// Frozen source chapters assigned to this worker.
    pub chapters: Vec<CategorizationChapterSpec>,
}

/// Describes one frozen source range assigned for categorization.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public chapter has a fixed schema"
)]
pub struct CategorizationChapterSpec {
    /// Stable chapter identifier, unique within the assignment.
    pub chapter_id: String,
    /// Absolute raw-source path or path relative to `instruction-set-raw`.
    pub source_path: String,
    /// First included source line.
    pub start_line: NonZeroU64,
    /// Last included source line.
    pub end_line: NonZeroU64,
    /// Frozen frontmatter associated with the source range.
    pub frontmatter: Option<String>,
    /// Frozen enclosing scope declarations.
    pub enclosing_scope_declarations: Vec<String>,
    /// Registered reference identities applicable to the source range.
    pub reference_ids: Vec<String>,
}

/// Selects the fast path or ordinary shard behavior for scope verification.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The leaf mode set is a fixed protocol"
)]
pub enum VerificationShardMode {
    /// Confirm an intentionally empty map and then finalize it.
    EmptyMapConfirm,
    /// Verify one category and finalize the complete map in one leaf.
    SingleCategoryVerifyAndFinalize,
    /// Verify only the categories assigned to this shard.
    CategoryShard,
}

/// Binds one immutable category partition to a verification leaf.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public assignment has a fixed schema"
)]
pub struct ScopeVerificationShardAssignment {
    /// Version of the leaf assignment contract.
    pub schema_version: u32,
    /// Canonical installed review skill root.
    pub skill_root: String,
    /// Canonical `ss-ai` executable used for leaf commands.
    pub executable: String,
    /// Canonical error-recovery guide.
    pub error_recovery_path: String,
    /// Installed focus-area format guide.
    pub format_guide_path: String,
    /// Focus-area data guide consumed by the leaf.
    pub focus_areas_guide_path: String,
    /// Recipe for inspecting the focus-area map.
    pub inspect_map_recipe_path: String,
    /// Recipe for persisting verification results.
    pub update_verification_recipe_path: String,
    /// Generation identifier resolved from the preparation directory.
    pub generation_id: String,
    /// Canonical private preparation directory.
    pub preparation_state: String,
    /// Exact focus-area map inspected by the leaf.
    pub map_path: String,
    /// SHA-256 digest of the exact map bytes.
    pub map_sha256: String,
    /// Selected verification behavior.
    pub mode: VerificationShardMode,
    /// Stable shard identifier.
    pub shard_id: String,
    /// Durable attempt identifier for dispatch reconciliation.
    pub attempt_name: String,
    /// Complete category subset owned by this shard.
    pub category_ids: Vec<String>,
    /// Leaf-owned verification draft path.
    pub draft_input_path: String,
}

/// Binds the whole-map final verification to one leaf.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public assignment has a fixed schema"
)]
pub struct ScopeVerificationFinalizerAssignment {
    /// Version of the leaf assignment contract.
    pub schema_version: u32,
    /// Canonical installed review skill root.
    pub skill_root: String,
    /// Canonical `ss-ai` executable used for leaf commands.
    pub executable: String,
    /// Canonical error-recovery guide.
    pub error_recovery_path: String,
    /// Installed focus-area format guide.
    pub format_guide_path: String,
    /// Focus-area data guide consumed by the leaf.
    pub focus_areas_guide_path: String,
    /// Recipe for inspecting the focus-area map.
    pub inspect_map_recipe_path: String,
    /// Recipe for persisting verification results.
    pub update_verification_recipe_path: String,
    /// Generation identifier resolved from the preparation directory.
    pub generation_id: String,
    /// Canonical private preparation directory.
    pub preparation_state: String,
    /// Exact focus-area map inspected by the leaf.
    pub map_path: String,
    /// SHA-256 digest of the exact map bytes.
    pub map_sha256: String,
    /// Durable identifier for this finalizer attempt.
    pub attempt_name: String,
    /// Leaf-owned finalizer draft path.
    pub draft_input_path: String,
}

/// Selects a durable subset of categories for repair re-verification.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public selection has a fixed schema"
)]
pub struct CategorySelection {
    /// Version of the selection contract.
    pub schema_version: u32,
    /// SHA-256 digest of the map to which the selection applies.
    pub map_sha256: String,
    /// Unique categories selected for re-verification.
    pub category_ids: Vec<String>,
}

/// Arguments for creating a reference-expansion leaf assignment.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI constructs this request directly"
)]
pub struct PrepareReferenceExpansionOptions<'a> {
    /// Canonical private preparation directory.
    pub preparation_state: &'a Path,
    /// Registered reference identity.
    pub reference_id: &'a str,
    /// Installed review skill root.
    pub skill_root: &'a Path,
    /// `ss-ai` executable bound to the assignment.
    pub executable: &'a Path,
    /// Leaf-owned result draft path.
    pub output_path: &'a Path,
}

/// Arguments for preparing a paged scope-verification dispatch.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI constructs this request directly"
)]
pub struct PrepareVerificationShardsOptions<'a> {
    /// Canonical private preparation directory.
    pub preparation_state: &'a Path,
    /// Exact focus-area map to verify.
    pub map_path: &'a Path,
    /// Installed review skill root.
    pub skill_root: &'a Path,
    /// `ss-ai` executable bound to the assignment.
    pub executable: &'a Path,
    /// Optional immutable targeted-repair selection.
    pub selection_path: Option<&'a Path>,
    /// Opaque cursor returned as `nextAfter` by the previous page.
    pub after: Option<&'a str>,
    /// Maximum number of descriptors in the response.
    pub limit: NonZeroUsize,
    /// Serialized response byte budget.
    pub max_bytes: usize,
}

/// Arguments for preparing the whole-map verification finalizer.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI constructs this request directly"
)]
pub struct PrepareVerificationFinalizerOptions<'a> {
    /// Canonical private preparation directory.
    pub preparation_state: &'a Path,
    /// Exact focus-area map to finalize.
    pub map_path: &'a Path,
    /// Installed review skill root.
    pub skill_root: &'a Path,
    /// `ss-ai` executable bound to the assignment.
    pub executable: &'a Path,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VerificationAttempts {
    schema_version: u32,
    generation_id: String,
    map_path: String,
    map_sha256: String,
    selection_mode: String,
    selection_sha256: String,
    active_round_id: String,
    attempts: Vec<VerificationAttempt>,
}

/// Validated identities that every paged verification dispatch must retain.
struct VerificationDispatchBinding<'a> {
    map_path: &'a Path,
    map_sha256: &'a str,
    generation_id: &'a str,
    selection_mode: &'a str,
    selection_sha256: &'a str,
    bootstrap: &'a VerificationBootstrap,
}

/// Canonical bootstrap files shared by every focus-area leaf.
struct LeafBootstrap {
    skill_root: PathBuf,
    executable: PathBuf,
    error_recovery_path: PathBuf,
}

/// Canonical scope-verification files bound to a leaf assignment.
struct VerificationBootstrap {
    common: LeafBootstrap,
    format_guide_path: PathBuf,
    focus_areas_guide_path: PathBuf,
    inspect_map_recipe_path: PathBuf,
    update_verification_recipe_path: PathBuf,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VerificationAttempt {
    round_id: String,
    shard_id: String,
    attempt_name: String,
    assignment_path: String,
    draft_input_path: String,
    agent_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MapEnvelope {
    schema_version: u32,
    categories: Vec<MapCategory>,
    chapters: Vec<MapChapter>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapCategory {
    id: String,
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MapChapter {
    #[serde(rename = "id")]
    _id: String,
    category_id: String,
    #[serde(rename = "content")]
    _content: Value,
    #[serde(rename = "sources")]
    _sources: Value,
    #[serde(rename = "applicability")]
    _applicability: Value,
}

/// Writes and returns an immutable reference-expansion assignment.
///
/// # Errors
///
/// Returns an error for stale generation inputs, an unknown reference, invalid
/// paths, or a failed atomic publication.
pub fn prepare_reference_expansion(
    options: &PrepareReferenceExpansionOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(options.preparation_state, "Preparation state")?;
    let (generation_id, _operation) = validated_generation(&state, clock)?;
    let session = generation_session_root(&state)?;
    let source_authority = lock_optional_source_record(&session, clock)?;
    let source_record = source_authority.verify_record(&NativeProcess::new(session.as_path()))?;
    validate_bounded_id("referenceId", options.reference_id)?;
    let snapshot_path = state.join(instruction_sources::SNAPSHOT_RECORD_FILE);
    let expansion_path = state.join("focus-area-expansion-status.json");
    let expansion = focus_area_expansion::read_locked(&state, clock, false)?;
    expansion.reference_contexts(options.reference_id)?;
    let bootstrap = leaf_bootstrap(options.skill_root, options.executable)?;
    let workflow_data_path = canonical_file(&bootstrap.skill_root.join("workflow-data.md"))?;
    let focus_areas_guide_path =
        canonical_file(&bootstrap.skill_root.join("data-guides/focus-areas.md"))?;
    let expansion_recipe_path = canonical_file(
        &bootstrap
            .skill_root
            .join("pwsh-calls/update-focus-area-expansion.md"),
    )?;
    let output_path = resolve_nonexisting_path(options.output_path)?;
    if output_path == state || !output_path.starts_with(&state) {
        return Err(invalid(
            "Reference expansion result path is not inside preparation state",
        ));
    }
    ensure_leaf_directory(&state)?;
    let assignment_path =
        allocate_reference_expansion_assignment_path(&state, options.reference_id)?;
    let assignment = ReferenceExpansionAssignment {
        schema_version: SCHEMA_VERSION,
        skill_root: path_text(&bootstrap.skill_root)?,
        executable: path_text(&bootstrap.executable)?,
        error_recovery_path: path_text(&bootstrap.error_recovery_path)?,
        generation_id,
        preparation_state: path_text(&state)?,
        source_root: source_record
            .as_ref()
            .map(|record| record.source_root.clone()),
        pinned_commit: source_record
            .as_ref()
            .and_then(|record| record.pinned_commit.clone()),
        source_generation: source_record.as_ref().map(|record| record.generation),
        reference_id: options.reference_id.to_owned(),
        source_snapshot_path: path_text(&snapshot_path)?,
        expansion_manifest_path: canonical_text(&expansion_path)?,
        workflow_data_path: path_text(&workflow_data_path)?,
        focus_areas_guide_path: path_text(&focus_areas_guide_path)?,
        expansion_recipe_path: path_text(&expansion_recipe_path)?,
        result_output_path: path_text(&output_path)?,
    };
    validate_assignment_value_size(&assignment)?;
    write_json(&assignment_path, &assignment, clock)?;
    let path = canonical_text(&assignment_path)?;
    let mut source_dispatch = String::new();
    if let Some(source_root) = &assignment.source_root {
        _ = write!(source_dispatch, "\nSOURCE_ROOT: {source_root}");
    }
    if let Some(pinned_commit) = &assignment.pinned_commit {
        _ = write!(source_dispatch, "\nPINNED_COMMIT: {pinned_commit}");
    }
    if let Some(source_generation) = assignment.source_generation {
        _ = write!(source_dispatch, "\nSOURCE_GENERATION: {source_generation}");
    }
    Ok(json!({
        "assignmentPath": path,
        "dispatchPrompt": format!(
            "Act as ss-review-prep. Read assignment {path} directly with view; do not use workflow worker-document. Use its bound executable, skillRoot, guide, schema, and recipe paths. Query this reference only through the bound executable and expansion recipe's update-focus-area-expansion --operation read --reference-id {} command. Write the result draft to resultOutputPath, then return the assignment path and validation outcome.{source_dispatch}",
            options.reference_id
        )
    }))
}

/// Validates one reference-expansion assignment against its current authority.
///
/// # Errors
///
/// Returns an error for schema drift, stale generation or source bindings,
/// unknown references, invalid bootstrap paths, or output-path escape.
pub fn validate_reference_expansion(
    preparation_state: &Path,
    assignment_path: &Path,
    skill_root: &Path,
    executable: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(preparation_state, "Preparation state")?;
    let (expected_generation, _operation) = validated_generation(&state, clock)?;
    let session = generation_session_root(&state)?;
    let source_authority = lock_optional_source_record(&session, clock)?;
    let source_record = source_authority.verify_record(&NativeProcess::new(session.as_path()))?;
    let assignment_path = canonical_file(assignment_path)?;
    let bytes = fs::read(&assignment_path)
        .map_err(|error| io_error("Cannot read leaf assignment", error))?;
    validate_assignment_size(&bytes)?;
    let assignment: ReferenceExpansionAssignment =
        serde_json::from_slice(&bytes).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid reference expansion assignment",
                error,
            )
        })?;
    if assignment.schema_version != SCHEMA_VERSION {
        return Err(invalid("Invalid reference expansion schema version"));
    }
    if assignment.generation_id != expected_generation {
        return Err(invalid("Reference expansion generationId does not match"));
    }
    if canonical_existing_or_error(&assignment.preparation_state)? != state {
        return Err(invalid(
            "Reference expansion preparationState does not match",
        ));
    }
    validate_reference_source_binding(&assignment, source_record.as_ref())?;
    let snapshot_path = state.join(instruction_sources::SNAPSHOT_RECORD_FILE);
    if canonical_existing_or_error(&assignment.source_snapshot_path)?
        != canonical_existing_or_error(&snapshot_path)?
    {
        return Err(invalid(
            "Reference expansion sourceSnapshotPath does not match",
        ));
    }
    let expansion_path = state.join("focus-area-expansion-status.json");
    if canonical_existing_or_error(&assignment.expansion_manifest_path)?
        != canonical_existing_or_error(&expansion_path)?
    {
        return Err(invalid(
            "Reference expansion expansionManifestPath does not match",
        ));
    }
    let bootstrap = leaf_bootstrap(skill_root, executable)?;
    validate_common_bootstrap(
        &assignment.skill_root,
        &assignment.executable,
        &assignment.error_recovery_path,
        &bootstrap,
    )?;
    if canonical_existing_or_error(&assignment.workflow_data_path)?
        != canonical_file(&bootstrap.skill_root.join("workflow-data.md"))?
    {
        return Err(invalid(
            "Reference expansion workflowDataPath does not match",
        ));
    }
    if canonical_existing_or_error(&assignment.focus_areas_guide_path)?
        != canonical_file(&bootstrap.skill_root.join("data-guides/focus-areas.md"))?
    {
        return Err(invalid(
            "Reference expansion focusAreasGuidePath does not match",
        ));
    }
    if canonical_existing_or_error(&assignment.expansion_recipe_path)?
        != canonical_file(
            &bootstrap
                .skill_root
                .join("pwsh-calls/update-focus-area-expansion.md"),
        )?
    {
        return Err(invalid(
            "Reference expansion expansionRecipePath does not match",
        ));
    }
    validate_bounded_id("referenceId", &assignment.reference_id)?;
    focus_area_expansion::read_locked(&state, clock, false)?
        .reference_contexts(&assignment.reference_id)?;
    let output = resolve_nonexisting_path(Path::new(&assignment.result_output_path))?;
    if output == state || !output.starts_with(&state) {
        return Err(invalid(
            "Reference expansion resultOutputPath escapes preparation state",
        ));
    }
    Ok(json!({
        "valid": true,
        "assignmentPath": path_text(&assignment_path)?
    }))
}

/// Validates an immutable chapter-categorization leaf assignment.
///
/// # Errors
///
/// Returns an error for schema drift, stale generation bindings, invalid source
/// ranges, unknown references, or output-path escape.
pub fn validate_chapter_categorization(
    preparation_state: &Path,
    assignment_path: &Path,
    skill_root: &Path,
    executable: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(preparation_state, "Preparation state")?;
    let (expected_generation, _operation) = validated_generation(&state, clock)?;
    let assignment_path = canonical_file(assignment_path)?;
    let bytes = fs::read(&assignment_path)
        .map_err(|error| io_error("Cannot read leaf assignment", error))?;
    validate_assignment_size(&bytes)?;
    let assignment: ChapterCategorizationAssignment =
        serde_json::from_slice(&bytes).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid chapter categorization assignment",
                error,
            )
        })?;
    if assignment.schema_version != SCHEMA_VERSION {
        return Err(invalid("Invalid chapter categorization schema version"));
    }
    if assignment.generation_id != expected_generation {
        return Err(invalid(
            "Chapter categorization generationId does not match",
        ));
    }
    if canonical_existing_or_error(&assignment.preparation_state)? != state {
        return Err(invalid(
            "Chapter categorization preparationState does not match",
        ));
    }
    let snapshot_path = state.join(instruction_sources::SNAPSHOT_RECORD_FILE);
    if canonical_existing_or_error(&assignment.source_snapshot_path)?
        != canonical_existing_or_error(&snapshot_path)?
    {
        return Err(invalid(
            "Chapter categorization sourceSnapshotPath does not match",
        ));
    }
    let expansion_path = state.join("focus-area-expansion-status.json");
    if canonical_existing_or_error(&assignment.expansion_manifest_path)?
        != canonical_existing_or_error(&expansion_path)?
    {
        return Err(invalid(
            "Chapter categorization expansionManifestPath does not match",
        ));
    }
    let bootstrap = leaf_bootstrap(skill_root, executable)?;
    let format_guide_path = canonical_file(&bootstrap.skill_root.join("focus-area-format.md"))?;
    let map_schema_path = canonical_file(
        &bootstrap
            .skill_root
            .join("schemas/focus-area-map.schema.json"),
    )?;
    let validate_map_recipe_path = canonical_file(
        &bootstrap
            .skill_root
            .join("pwsh-calls/validate-focus-area-map.md"),
    )?;
    validate_common_bootstrap(
        &assignment.skill_root,
        &assignment.executable,
        &assignment.error_recovery_path,
        &bootstrap,
    )?;
    if canonical_existing_or_error(&assignment.format_guide_path)? != format_guide_path {
        return Err(invalid(
            "Chapter categorization formatGuidePath does not match",
        ));
    }
    if canonical_existing_or_error(&assignment.map_schema_path)? != map_schema_path {
        return Err(invalid(
            "Chapter categorization mapSchemaPath does not match",
        ));
    }
    if canonical_existing_or_error(&assignment.validate_map_recipe_path)?
        != validate_map_recipe_path
    {
        return Err(invalid(
            "Chapter categorization validateMapRecipePath does not match",
        ));
    }
    let output_root = resolve_nonexisting_path(&state.join("focus-area-parts"))?;
    let output_path = resolve_nonexisting_path(Path::new(&assignment.output_part_path))?;
    if output_path == output_root || !output_path.starts_with(&output_root) {
        return Err(invalid(
            "Chapter categorization outputPartPath escapes focus-area-parts",
        ));
    }
    if assignment.worker_id.trim().is_empty() {
        return Err(invalid("Chapter categorization workerId must not be empty"));
    }
    validate_bounded_id("workerId", &assignment.worker_id)?;
    let expansion = focus_area_expansion::read_locked(&state, clock, false)?;
    let raw_root = canonical_directory(&state.join("instruction-set-raw"), "Raw source root")?;
    let mut chapter_ids = HashSet::new();
    for chapter in &assignment.chapters {
        if chapter.chapter_id.trim().is_empty() || !chapter_ids.insert(chapter.chapter_id.as_str())
        {
            return Err(invalid(
                "Chapter categorization chapterIds must be nonempty and unique",
            ));
        }
        validate_bounded_id("chapterId", &chapter.chapter_id)?;
        if chapter.start_line > chapter.end_line {
            return Err(invalid(
                "Chapter categorization startLine must not exceed endLine",
            ));
        }
        let source_path = Path::new(&chapter.source_path);
        let source_path = if source_path.is_absolute() {
            canonical_file(source_path)?
        } else {
            canonical_file(&raw_root.join(source_path))?
        };
        if !source_path.starts_with(&raw_root) {
            return Err(invalid("Chapter source path escapes instruction-set-raw"));
        }
        let text = decode_text(
            &fs::read(&source_path).map_err(|error| io_error("Cannot read raw source", error))?,
        )?;
        let line_count = u64::try_from(text.lines().count())
            .map_err(|_conversion| invalid("Raw source has too many lines"))?;
        if chapter.end_line.get() > line_count {
            return Err(invalid("Chapter line range exceeds frozen source bounds"));
        }
        for reference_id in &chapter.reference_ids {
            validate_bounded_id("referenceId", reference_id)?;
            expansion.reference_contexts(reference_id)?;
        }
    }
    let path = path_text(&assignment_path)?;
    Ok(json!({
        "valid": true,
        "assignmentPath": path,
        "chapterCount": assignment.chapters.len(),
        "dispatchPrompt": format!(
            "Act as ss-review-prep. Read and validate assignment {path} directly with view; do not use workflow worker-document. Use its bound executable, skillRoot, formatGuidePath, mapSchemaPath, validateMapRecipePath, and errorRecoveryPath. Categorize only the frozen chapters and write exactly the bound outputPartPath. Return the assignment path and output-part path."
        )
    }))
}

/// Prepares all immutable scope-verification shards and returns one bounded page.
///
/// # Errors
///
/// Returns an error for stale inputs, invalid selections, paging errors, a shard
/// that cannot fit the response budget, or failed atomic publication.
pub fn prepare_verification_shards(
    options: &PrepareVerificationShardsOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    validate_output_limit(options.max_bytes)?;
    let state = canonical_directory(options.preparation_state, "Preparation state")?;
    let (generation_id, _operation) = validated_generation(&state, clock)?;
    let map_path = canonical_file(options.map_path)?;
    if map_path != canonical_file(&state.join("focus-area-map.json"))? {
        return Err(invalid(
            "Verification map must be the preparation focus-area-map.json",
        ));
    }
    let bootstrap = verification_bootstrap(options.skill_root, options.executable)?;
    let map_bytes =
        fs::read(&map_path).map_err(|error| io_error("Cannot read focus-area map", error))?;
    let map_sha256 = bytes_hash(&map_bytes);
    let map: MapEnvelope = serde_json::from_slice(&map_bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid focus-area map",
            error,
        )
    })?;
    if map.schema_version != 1 {
        return Err(invalid("Invalid focus-area map schema version"));
    }
    let categories = map_categories(&map)?;
    let mut selected = if let Some(path) = options.selection_path {
        read_selection(path, &map_sha256, &categories, clock)?
    } else {
        categories.keys().cloned().collect()
    };
    selected.sort();
    for category_id in &selected {
        validate_bounded_id("categoryId", category_id)?;
    }
    let selection_mode = if options.selection_path.is_some() {
        "targeted"
    } else {
        "fullMap"
    };
    let selection_sha256 = bytes_hash(
        serde_json::to_vec(&json!({
            "selectionMode": selection_mode,
            "categoryIds": selected
        }))?
        .as_slice(),
    );
    let dispatch_binding = VerificationDispatchBinding {
        map_path: &map_path,
        map_sha256: &map_sha256,
        generation_id: &generation_id,
        selection_mode,
        selection_sha256: &selection_sha256,
        bootstrap: &bootstrap,
    };
    ensure_leaf_directory(&state)?;
    let attempts_path = state.join("scope-verification-attempts.json");
    if options.after.is_some() {
        return page_existing_shards(
            &attempts_path,
            options.after,
            options.limit,
            options.max_bytes,
            &dispatch_binding,
            clock,
        );
    }
    let partitions = partition_categories(&selected, &categories);
    let modes: Vec<_> = if selected.is_empty() && options.selection_path.is_none() {
        vec![(VerificationShardMode::EmptyMapConfirm, Vec::new())]
    } else if selected.len() == 1 && options.selection_path.is_none() {
        vec![(
            VerificationShardMode::SingleCategoryVerifyAndFinalize,
            selected,
        )]
    } else {
        partitions
            .into_iter()
            .map(|ids| (VerificationShardMode::CategoryShard, ids))
            .collect()
    };
    let previous_log = if attempts_path.exists() {
        Some(read_verification_attempt_log(
            &attempts_path,
            &generation_id,
            clock,
        )?)
    } else {
        None
    };
    let round_number = next_round_number(previous_log.as_ref())?;
    let active_round_id = format!("scope-verification-round-{round_number:03}");
    let mut next_shard_number = previous_log
        .as_ref()
        .map_or_else(|| Ok(1), next_shard_number)?;
    let mut attempts = previous_log.map_or_else(Vec::new, |log| log.attempts);
    for (mode, ids) in &modes {
        let (shard_number, shard_id, assignment_path, draft_input_path) =
            allocate_verification_shard_paths(&state, next_shard_number)?;
        next_shard_number = shard_number
            .checked_add(1)
            .ok_or_else(|| invalid("Verification shard identity space is exhausted"))?;
        let attempt_name = format!("{shard_id}-attempt-{round_number:03}");
        let assignment = ScopeVerificationShardAssignment {
            schema_version: SCHEMA_VERSION,
            skill_root: path_text(&bootstrap.common.skill_root)?,
            executable: path_text(&bootstrap.common.executable)?,
            error_recovery_path: path_text(&bootstrap.common.error_recovery_path)?,
            format_guide_path: path_text(&bootstrap.format_guide_path)?,
            focus_areas_guide_path: path_text(&bootstrap.focus_areas_guide_path)?,
            inspect_map_recipe_path: path_text(&bootstrap.inspect_map_recipe_path)?,
            update_verification_recipe_path: path_text(&bootstrap.update_verification_recipe_path)?,
            generation_id: generation_id.clone(),
            preparation_state: path_text(&state)?,
            map_path: path_text(&map_path)?,
            map_sha256: map_sha256.clone(),
            mode: *mode,
            shard_id: shard_id.clone(),
            attempt_name: attempt_name.clone(),
            category_ids: ids.clone(),
            draft_input_path: path_text(&draft_input_path)?,
        };
        validate_assignment_value_size(&assignment)?;
        write_json(&assignment_path, &assignment, clock)?;
        attempts.push(VerificationAttempt {
            round_id: active_round_id.clone(),
            shard_id,
            attempt_name,
            assignment_path: path_text(&assignment_path)?,
            draft_input_path: path_text(&draft_input_path)?,
            agent_id: None,
        });
    }
    let attempt_log = VerificationAttempts {
        schema_version: VERIFICATION_ATTEMPTS_SCHEMA_VERSION,
        generation_id: generation_id.clone(),
        map_path: path_text(&map_path)?,
        map_sha256: map_sha256.clone(),
        selection_mode: selection_mode.to_owned(),
        selection_sha256: selection_sha256.clone(),
        active_round_id,
        attempts,
    };
    write_json(&attempts_path, &attempt_log, clock)?;
    page_existing_shards(
        &attempts_path,
        options.after,
        options.limit,
        options.max_bytes,
        &dispatch_binding,
        clock,
    )
}

/// Prepares the whole-map finalizer after all shard records are resolved.
///
/// # Errors
///
/// Returns an error if any current chapter remains unverified, defective, or
/// stale for the exact map, or if assignment publication fails.
pub fn prepare_verification_finalizer(
    options: &PrepareVerificationFinalizerOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(options.preparation_state, "Preparation state")?;
    let (generation_id, operation) = validated_generation(&state, clock)?;
    let map_path = canonical_file(options.map_path)?;
    if map_path != canonical_file(&state.join("focus-area-map.json"))? {
        return Err(invalid(
            "Finalizer map must be the preparation focus-area-map.json",
        ));
    }
    let bootstrap = verification_bootstrap(options.skill_root, options.executable)?;
    let map_sha256 = bytes_hash(
        &fs::read(&map_path).map_err(|error| io_error("Cannot read focus-area map", error))?,
    );
    let operation = operation.ok_or_else(|| invalid("Finalizer requires an operation lock"))?;
    let status = if operation.session() == state {
        focus_area_verify::finalizer_status_locked(
            &state,
            &map_path,
            &generation_id,
            &operation,
            clock,
        )?
    } else {
        focus_area_verify::finalizer_status(&state, &map_path, &generation_id, clock)?
    };
    if !status
        .get("mapSha256")
        .and_then(Value::as_str)
        .is_some_and(|digest| digest.eq_ignore_ascii_case(&map_sha256))
        || status.get("remainingCount").and_then(Value::as_u64) != Some(0)
        || status.get("defectCount").and_then(Value::as_u64) != Some(0)
        || status.get("staleCount").and_then(Value::as_u64) != Some(0)
    {
        return Err(invalid(
            "Scope verification has remaining, defect, or stale chapters",
        ));
    }
    ensure_leaf_directory(&state)?;
    let (attempt_name, assignment_path, draft_input_path) =
        allocate_verification_finalizer_paths(&state)?;
    let assignment = ScopeVerificationFinalizerAssignment {
        schema_version: SCHEMA_VERSION,
        skill_root: path_text(&bootstrap.common.skill_root)?,
        executable: path_text(&bootstrap.common.executable)?,
        error_recovery_path: path_text(&bootstrap.common.error_recovery_path)?,
        format_guide_path: path_text(&bootstrap.format_guide_path)?,
        focus_areas_guide_path: path_text(&bootstrap.focus_areas_guide_path)?,
        inspect_map_recipe_path: path_text(&bootstrap.inspect_map_recipe_path)?,
        update_verification_recipe_path: path_text(&bootstrap.update_verification_recipe_path)?,
        generation_id,
        preparation_state: path_text(&state)?,
        map_path: path_text(&map_path)?,
        map_sha256,
        attempt_name: attempt_name.clone(),
        draft_input_path: path_text(&draft_input_path)?,
    };
    validate_assignment_value_size(&assignment)?;
    write_json(&assignment_path, &assignment, clock)?;
    let assignment_path = path_text(&assignment_path)?;
    Ok(json!({
        "attemptName": attempt_name,
        "assignmentPath": assignment_path,
        "draftInputPath": path_text(&draft_input_path)?,
        "dispatchPrompt": format!(
            "Act as ss-review-prep. Read assignment {assignment_path} directly with view; do not use workflow worker-document. Use its bound executable, skillRoot, formatGuidePath, focusAreasGuidePath, inspectMapRecipePath, updateVerificationRecipePath, and errorRecoveryPath. Page status, summary, and compare from the bound map without copying inline shard summaries. Write the whole-map draft to draftInputPath and return the assignment path."
        )
    }))
}

fn page_existing_shards(
    attempts_path: &Path,
    after: Option<&str>,
    limit: NonZeroUsize,
    max_bytes: usize,
    binding: &VerificationDispatchBinding<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let log = read_verification_attempts(attempts_path, binding, clock)?;
    let offset = parse_verification_after(
        after,
        binding.generation_id,
        binding.map_sha256,
        binding.selection_sha256,
        &log.active_round_id,
    )?;
    let active_attempts: Vec<_> = log
        .attempts
        .iter()
        .filter(|attempt| attempt.round_id == log.active_round_id)
        .collect();
    if active_attempts.is_empty() {
        return Err(invalid(
            "Verification attempts active round has no assignments",
        ));
    }
    let descriptors: Vec<_> = active_attempts
        .into_iter()
        .map(|attempt| {
            let assignment: ScopeVerificationShardAssignment =
                serde_json::from_slice(&fs::read(&attempt.assignment_path).map_err(|error| {
                    io_error("Cannot read verification shard assignment", error)
                })?)
                .map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid verification shard assignment",
                        error,
                    )
                })?;
            if assignment.schema_version != SCHEMA_VERSION
                || assignment.generation_id != binding.generation_id
                || assignment.map_sha256 != log.map_sha256
                || assignment.shard_id != attempt.shard_id
                || assignment.attempt_name != attempt.attempt_name
            {
                return Err(invalid(
                    "Verification shard assignment does not match attempts",
                ));
            }
            validate_common_bootstrap(
                &assignment.skill_root,
                &assignment.executable,
                &assignment.error_recovery_path,
                &binding.bootstrap.common,
            )?;
            validate_verification_bootstrap(
                &assignment.format_guide_path,
                &assignment.focus_areas_guide_path,
                &assignment.inspect_map_recipe_path,
                &assignment.update_verification_recipe_path,
                binding.bootstrap,
            )?;
            let assignment_path = canonical_text(Path::new(&attempt.assignment_path))?;
            Ok(json!({
                "shardId": attempt.shard_id,
                "mode": assignment.mode,
                "attemptName": attempt.attempt_name,
                "categoryCount": assignment.category_ids.len(),
                "assignmentPath": assignment_path,
                "draftInputPath": attempt.draft_input_path,
                "dispatchPrompt": shard_dispatch_prompt(&assignment_path)
            }))
        })
        .collect::<Result<_, AppError>>()?;
    pack_page(
        &descriptors,
        offset,
        limit,
        max_bytes,
        &log.active_round_id,
        binding,
    )
}

fn read_verification_attempts(
    attempts_path: &Path,
    binding: &VerificationDispatchBinding<'_>,
    clock: &dyn Clock,
) -> Result<VerificationAttempts, AppError> {
    let log = read_verification_attempt_log(attempts_path, binding.generation_id, clock)?;
    if canonical_existing_or_error(&log.map_path)? != canonical_existing_or_error(binding.map_path)?
        || !log.map_sha256.eq_ignore_ascii_case(binding.map_sha256)
        || log.selection_mode != binding.selection_mode
        || log.selection_sha256 != binding.selection_sha256
    {
        return Err(invalid("Invalid verification attempts cursor"));
    }
    Ok(log)
}

fn read_verification_attempt_log(
    attempts_path: &Path,
    generation_id: &str,
    clock: &dyn Clock,
) -> Result<VerificationAttempts, AppError> {
    let bytes = read_bytes(attempts_path, clock)?
        .ok_or_else(|| invalid("Verification dispatch attempts are missing"))?;
    let log: VerificationAttempts = serde_json::from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid verification attempts record",
            error,
        )
    })?;
    if log.schema_version != VERIFICATION_ATTEMPTS_SCHEMA_VERSION
        || log.generation_id != generation_id
        || (log.selection_mode != "fullMap" && log.selection_mode != "targeted")
        || log.selection_sha256.len() != 64
        || log
            .attempts
            .iter()
            .any(|attempt| attempt.round_id.is_empty())
    {
        return Err(invalid("Invalid verification attempts record"));
    }
    Ok(log)
}

fn next_round_number(log: Option<&VerificationAttempts>) -> Result<usize, AppError> {
    let Some(log) = log else {
        return Ok(1);
    };
    let current = log
        .active_round_id
        .strip_prefix("scope-verification-round-")
        .and_then(|value| value.parse::<usize>().ok())
        .ok_or_else(|| invalid("Verification attempts active round is invalid"))?;
    let next = current
        .checked_add(1)
        .ok_or_else(|| invalid("Verification round identity space is exhausted"))?;
    Ok(next)
}

fn parse_verification_after(
    after: Option<&str>,
    generation_id: &str,
    map_sha256: &str,
    selection_sha256: &str,
    active_round_id: &str,
) -> Result<usize, AppError> {
    let Some(after) = after else {
        return Ok(0);
    };
    let mut fields = after.split(':');
    let (
        Some(cursor_generation),
        Some(cursor_map),
        Some(cursor_selection),
        Some(round_id),
        Some(index_text),
        None,
    ) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    )
    else {
        return Err(invalid("Invalid verification shard cursor"));
    };
    if cursor_generation != generation_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Verification shard cursor belongs to a different generation",
        ));
    }
    let round_number = round_id
        .strip_prefix("scope-verification-round-")
        .filter(|number| !number.is_empty())
        .and_then(|number| number.parse::<usize>().ok())
        .ok_or_else(|| invalid("Invalid verification shard cursor"))?;
    if round_number == 0 || format!("scope-verification-round-{round_number:03}") != round_id {
        return Err(invalid("Invalid verification shard cursor"));
    }
    if round_id != active_round_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Verification shard cursor belongs to a different round",
        ));
    }
    if cursor_map != map_sha256 || cursor_selection != selection_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Verification shard cursor belongs to a different map or selection",
        ));
    }
    let index = index_text
        .parse::<usize>()
        .map_err(|_error| invalid("Invalid verification shard cursor"))?;
    if index == 0 || index.to_string() != index_text {
        return Err(invalid("Invalid verification shard cursor"));
    }
    Ok(index)
}

fn next_shard_number(log: &VerificationAttempts) -> Result<usize, AppError> {
    log.attempts
        .iter()
        .try_fold(0_usize, |maximum, attempt| {
            let number = attempt
                .shard_id
                .strip_prefix("scope-verification-shard-")
                .and_then(|value| value.parse::<usize>().ok())
                .ok_or_else(|| invalid("Verification shard identity is invalid"))?;
            Ok::<usize, AppError>(maximum.max(number))
        })?
        .checked_add(1)
        .ok_or_else(|| invalid("Verification shard identity space is exhausted"))
}

/// Allocates immutable finalizer paths while generation validation holds its lock.
fn allocate_verification_finalizer_paths(
    state: &Path,
) -> Result<(String, PathBuf, PathBuf), AppError> {
    let mut number = 1_usize;
    loop {
        let attempt_name = format!("scope-verification-finalizer-attempt-{number:03}");
        let assignment_path = state
            .join("leaf-assignments")
            .join(format!("{attempt_name}.assignment.json"));
        let draft_input_path = state.join(format!("{attempt_name}.json"));
        if !assignment_path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect verification finalizer assignment", error))?
            && !draft_input_path.try_exists().map_err(|error| {
                io_error("Cannot inspect verification finalizer draft path", error)
            })?
        {
            return Ok((attempt_name, assignment_path, draft_input_path));
        }
        number = number
            .checked_add(1)
            .ok_or_else(|| invalid("Verification finalizer identity space is exhausted"))?;
    }
}

/// Allocates an immutable attempt path for one registered reference expansion.
fn allocate_reference_expansion_assignment_path(
    state: &Path,
    reference_id: &str,
) -> Result<PathBuf, AppError> {
    let digest = bytes_hash(reference_id.as_bytes());
    let mut number = 1_usize;
    loop {
        let assignment_path = state.join("leaf-assignments").join(format!(
            "reference-expansion-{digest}-attempt-{number:03}.assignment.json"
        ));
        if !assignment_path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect reference expansion assignment", error))?
        {
            return Ok(assignment_path);
        }
        number = number
            .checked_add(1)
            .ok_or_else(|| invalid("Reference expansion identity space is exhausted"))?;
    }
}

/// Allocates shard paths that cannot replace committed or partially published files.
fn allocate_verification_shard_paths(
    state: &Path,
    mut number: usize,
) -> Result<(usize, String, PathBuf, PathBuf), AppError> {
    loop {
        let shard_id = format!("scope-verification-shard-{number}");
        let assignment_path = state
            .join("leaf-assignments")
            .join(format!("{shard_id}.assignment.json"));
        let draft_input_path = state.join(format!("{shard_id}.json"));
        let assignment_exists = assignment_path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect verification shard assignment", error))?;
        let draft_exists = draft_input_path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect verification shard draft path", error))?;
        if !assignment_exists && !draft_exists {
            return Ok((number, shard_id, assignment_path, draft_input_path));
        }
        number = number
            .checked_add(1)
            .ok_or_else(|| invalid("Verification shard identity space is exhausted"))?;
    }
}

fn shard_dispatch_prompt(assignment_path: &str) -> String {
    format!(
        "Act as ss-review-prep. Read and validate assignment {assignment_path} directly with view; do not use workflow worker-document. Use its bound executable, skillRoot, formatGuidePath, focusAreasGuidePath, inspectMapRecipePath, updateVerificationRecipePath, and errorRecoveryPath. Verify only the bound categoryIds (or the selected fast-path mode), write the draft to draftInputPath, and return the assignment path."
    )
}

fn pack_page(
    descriptors: &[Value],
    offset: usize,
    limit: NonZeroUsize,
    max_bytes: usize,
    round_id: &str,
    binding: &VerificationDispatchBinding<'_>,
) -> Result<Value, AppError> {
    if offset >= descriptors.len() {
        return Err(invalid(
            "Verification shard descriptor cursor is out of bounds",
        ));
    }
    let mut page = Vec::new();
    let end = offset.saturating_add(limit.get()).min(descriptors.len());
    for item in descriptors
        .get(offset..end)
        .ok_or_else(|| invalid("Verification shard descriptor cursor is out of bounds"))?
    {
        page.push(item.clone());
        let next_offset = offset.saturating_add(page.len());
        let complete = next_offset == descriptors.len();
        let response = json!({
            "schemaVersion": 1,
            "offset": offset,
            "nextAfter": (!complete).then(|| format!(
                "{}:{}:{}:{round_id}:{next_offset}",
                binding.generation_id,
                binding.map_sha256,
                binding.selection_sha256
            )),
            "complete": complete,
            "items": page
        });
        if serde_json::to_vec(&response)?.len().saturating_add(1) > max_bytes {
            page.pop();
            if page.is_empty() {
                return Err(invalid(
                    "A single verification shard descriptor exceeds max-bytes",
                ));
            }
            break;
        }
    }
    let next_offset = offset.saturating_add(page.len());
    let complete = next_offset == descriptors.len();
    Ok(json!({
        "schemaVersion": 1,
        "offset": offset,
        "nextAfter": (!complete).then(|| format!(
            "{}:{}:{}:{round_id}:{next_offset}",
            binding.generation_id,
            binding.map_sha256,
            binding.selection_sha256
        )),
        "complete": complete,
        "items": page
    }))
}

fn map_categories(map: &MapEnvelope) -> Result<BTreeMap<String, usize>, AppError> {
    let mut categories: BTreeMap<String, usize> = BTreeMap::new();
    for category in &map.categories {
        if category.id.trim().is_empty()
            || category.title.trim().is_empty()
            || categories.insert(category.id.clone(), 0).is_some()
        {
            return Err(invalid(
                "Focus-area map contains an invalid or duplicate category",
            ));
        }
    }
    for chapter in &map.chapters {
        let count = categories
            .get_mut(&chapter.category_id)
            .ok_or_else(|| invalid("Focus-area map chapter references an unknown category"))?;
        *count = (*count).saturating_add(1);
    }
    if categories.is_empty() != map.chapters.is_empty() {
        return Err(invalid(
            "Focus-area map category and chapter presence is inconsistent",
        ));
    }
    Ok(categories)
}

fn read_selection(
    path: &Path,
    map_sha256: &str,
    categories: &BTreeMap<String, usize>,
    clock: &dyn Clock,
) -> Result<Vec<String>, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("Category selection is missing"))?;
    let selection: CategorySelection = serde_json::from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid category selection",
            error,
        )
    })?;
    if selection.schema_version != SCHEMA_VERSION {
        return Err(invalid("Invalid category selection schema version"));
    }
    if !selection.map_sha256.eq_ignore_ascii_case(map_sha256) {
        return Err(invalid("Category selection map digest does not match"));
    }
    if selection.category_ids.is_empty() {
        return Err(invalid("Category selection must not be empty"));
    }
    let mut unique = HashSet::new();
    for id in &selection.category_ids {
        if !unique.insert(id.as_str()) {
            return Err(invalid("Category selection contains duplicate categoryIds"));
        }
        if !categories.contains_key(id) {
            return Err(invalid("Category selection contains an unknown categoryId"));
        }
    }
    Ok(selection.category_ids)
}

fn partition_categories(selected: &[String], counts: &BTreeMap<String, usize>) -> Vec<Vec<String>> {
    if selected.len() <= MAX_VERIFICATION_SHARDS {
        return selected.iter().cloned().map(|id| vec![id]).collect();
    }
    let mut ordered: Vec<_> = selected.iter().collect();
    ordered.sort_by_key(|id| (Reverse(counts.get(*id).copied().unwrap_or(0)), *id));
    let mut bins: Vec<(usize, Vec<String>)> = std::iter::repeat_with(|| (0, Vec::new()))
        .take(MAX_VERIFICATION_SHARDS)
        .collect();
    for id in ordered {
        let (index, _) = bins
            .iter()
            .enumerate()
            .min_by_key(|(index, (weight, _))| (*weight, *index))
            .expect("The fixed shard count is nonzero");
        let bin = bins
            .get_mut(index)
            .expect("The selected bin index comes from enumerate");
        bin.0 = bin.0.saturating_add(counts.get(id).copied().unwrap_or(0));
        bin.1.push(id.clone());
    }
    bins.into_iter().map(|(_, ids)| ids).collect()
}

fn generation_id(state: &Path) -> Result<String, AppError> {
    state
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|id| {
            id.starts_with("generation-")
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase() || byte == b'-')
        })
        .map(str::to_owned)
        .ok_or_else(|| invalid("Preparation state does not identify a generation"))
}

/// Resolves the coordinator session that owns a generation directory.
fn generation_session_root(state: &Path) -> Result<PathBuf, AppError> {
    state
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| invalid("Preparation state has no session directory"))
}

/// Compares a leaf's source fields with the verified session authority.
fn validate_reference_source_binding(
    assignment: &ReferenceExpansionAssignment,
    record: Option<&ReviewSourceRecord>,
) -> Result<(), AppError> {
    let expected_root = record.map(|record| record.source_root.as_str());
    if assignment.source_root.as_deref() != expected_root
        || assignment.pinned_commit.as_deref()
            != record.and_then(|record| record.pinned_commit.as_deref())
        || assignment.source_generation != record.map(|record| record.generation)
    {
        return Err(invalid(
            "Reference expansion source binding does not match review-source.json",
        ));
    }
    Ok(())
}

/// Deserializes a required field whose JSON value may explicitly be `null`.
fn deserialize_required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

fn validated_generation(
    state: &Path,
    clock: &dyn Clock,
) -> Result<(String, Option<OperationLock>), AppError> {
    let generation_id = generation_id(state)?;
    let generations = state
        .parent()
        .ok_or_else(|| invalid("Preparation state has no generation directory"))?;
    if generations.file_name().and_then(|name| name.to_str()) != Some(ACTIVE_GENERATIONS_DIRECTORY)
    {
        return Err(invalid(
            "Preparation state is not in the managed focus-area generation directory",
        ));
    }
    let session = generations
        .parent()
        .ok_or_else(|| invalid("Preparation state has no session directory"))?;
    let lock = OperationLock::exclusive(session, clock)?;
    let active = focus_area_generation::validate_active_generation_locked(&lock, state, clock)?;
    if active.generation_id != generation_id {
        return Err(invalid("Preparation generationId does not match"));
    }
    validate_generation_snapshot_locked(&lock, state, clock)?;
    Ok((generation_id, Some(lock)))
}

fn validate_generation_snapshot_locked(
    lock: &OperationLock,
    state: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let snapshot = focus_area_generation::validate_generation_snapshot_locked(lock, state, clock)?;
    let session_source = canonical_directory(
        &lock.session().join("instruction-set-source"),
        "Session instruction sources",
    )?;
    if canonical_existing_or_error(&snapshot.source_directory)? != session_source {
        return Err(invalid(
            "Generation instruction source directory does not match",
        ));
    }
    canonical_directory(
        &state.join("instruction-set-source"),
        "Generation instruction sources",
    )?;
    Ok(())
}

fn ensure_leaf_directory(state: &Path) -> Result<(), AppError> {
    fs::create_dir_all(state.join("leaf-assignments"))
        .map_err(|error| io_error("Cannot create leaf assignment directory", error))
}

fn write_json<T: Serialize>(path: &Path, value: &T, clock: &dyn Clock) -> Result<(), AppError> {
    FileTransaction::open_existing_parent(path, clock)?.write_bytes(&serde_json::to_vec(value)?)
}

fn validate_output_limit(value: usize) -> Result<(), AppError> {
    if (MIN_OUTPUT_LIMIT..=MAX_OUTPUT_LIMIT).contains(&value) {
        Ok(())
    } else {
        Err(invalid(format!(
            "max-bytes must be in [{MIN_OUTPUT_LIMIT}, {MAX_OUTPUT_LIMIT}]"
        )))
    }
}

fn validate_bounded_id(label: &str, value: &str) -> Result<(), AppError> {
    if value.is_empty() || value.len() > MAX_LEAF_ID_BYTES {
        return Err(invalid(format!(
            "{label} must contain between 1 and {MAX_LEAF_ID_BYTES} bytes"
        )));
    }
    Ok(())
}

fn validate_assignment_value_size<T: Serialize>(assignment: &T) -> Result<(), AppError> {
    validate_assignment_size(&serde_json::to_vec(assignment)?)
}

fn validate_assignment_size(bytes: &[u8]) -> Result<(), AppError> {
    if bytes.len() > MAX_OUTPUT_LIMIT {
        return Err(invalid("Leaf assignment exceeds the bounded file contract"));
    }
    Ok(())
}

/// Resolves every guide and recipe that a leaf assignment may bind.
fn leaf_bootstrap(skill_root: &Path, executable: &Path) -> Result<LeafBootstrap, AppError> {
    let skill_root = canonical_directory(skill_root, "Skill root")?;
    let executable = canonical_file(executable)?;
    Ok(LeafBootstrap {
        error_recovery_path: canonical_file(&skill_root.join("error-recovery.md"))?,
        skill_root,
        executable,
    })
}

/// Resolves common and scope-verification-specific leaf bootstrap paths.
fn verification_bootstrap(
    skill_root: &Path,
    executable: &Path,
) -> Result<VerificationBootstrap, AppError> {
    let common = leaf_bootstrap(skill_root, executable)?;
    Ok(VerificationBootstrap {
        format_guide_path: canonical_file(&common.skill_root.join("focus-area-format.md"))?,
        focus_areas_guide_path: canonical_file(
            &common.skill_root.join("data-guides/focus-areas.md"),
        )?,
        inspect_map_recipe_path: canonical_file(
            &common
                .skill_root
                .join("pwsh-calls/inspect-focus-area-map.md"),
        )?,
        update_verification_recipe_path: canonical_file(
            &common
                .skill_root
                .join("pwsh-calls/update-focus-area-verification.md"),
        )?,
        common,
    })
}

/// Verifies common assignment bootstrap paths against caller-resolved inputs.
fn validate_common_bootstrap(
    skill_root: &str,
    executable: &str,
    error_recovery_path: &str,
    expected: &LeafBootstrap,
) -> Result<(), AppError> {
    if canonical_directory(Path::new(skill_root), "Assignment skill root")? != expected.skill_root
        || canonical_file(Path::new(executable))? != expected.executable
        || canonical_existing_or_error(error_recovery_path)? != expected.error_recovery_path
    {
        return Err(invalid("Leaf assignment bootstrap paths do not match"));
    }
    Ok(())
}

/// Verifies scope-verification bootstrap paths against caller-resolved inputs.
fn validate_verification_bootstrap(
    format_guide_path: &str,
    focus_areas_guide_path: &str,
    inspect_map_recipe_path: &str,
    update_verification_recipe_path: &str,
    expected: &VerificationBootstrap,
) -> Result<(), AppError> {
    if canonical_existing_or_error(format_guide_path)? != expected.format_guide_path
        || canonical_existing_or_error(focus_areas_guide_path)? != expected.focus_areas_guide_path
        || canonical_existing_or_error(inspect_map_recipe_path)? != expected.inspect_map_recipe_path
        || canonical_existing_or_error(update_verification_recipe_path)?
            != expected.update_verification_recipe_path
    {
        return Err(invalid(
            "Verification assignment bootstrap paths do not match",
        ));
    }
    Ok(())
}

fn canonical_directory(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(invalid(format!("{label} must be absolute")));
    }
    let path = fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot resolve {label}"),
            error,
        )
    })?;
    if !path.is_dir() {
        return Err(invalid(format!("{label} must be a directory")));
    }
    Ok(path)
}

fn canonical_file(path: &Path) -> Result<PathBuf, AppError> {
    let path = fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve required file",
            error,
        )
    })?;
    if !path.is_file() {
        return Err(invalid("Required path is not a file"));
    }
    Ok(path)
}

fn canonical_existing_or_error(path: impl AsRef<Path>) -> Result<PathBuf, AppError> {
    Ok(fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve bound path",
            error,
        )
    })?)
}

fn resolve_nonexisting_path(path: &Path) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(invalid("Bound path must be absolute"));
    }
    let mut existing = path.to_path_buf();
    let mut missing = Vec::new();
    loop {
        match fs::canonicalize(&existing) {
            Ok(existing) => {
                let mut resolved = existing;
                for component in missing.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(
                    existing
                        .file_name()
                        .ok_or_else(|| invalid("Path has no existing ancestor"))?
                        .to_owned(),
                );
                existing.pop();
            }
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot resolve path ancestor",
                    error,
                )
                .into());
            }
        }
    }
}

fn path_text(path: &Path) -> Result<String, AppError> {
    let text = path
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("Bound path is not valid UTF-8"))?;
    if text.len() > MAX_LEAF_PATH_BYTES {
        return Err(invalid("Bound path exceeds the leaf path byte limit"));
    }
    Ok(text)
}

fn canonical_text(path: &Path) -> Result<String, AppError> {
    path_text(&fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve assignment path",
            error,
        )
    })?)
}

fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}

fn io_error(message: &str, error: std::io::Error) -> AppError {
    caused_by(ss_ai_runtime::ErrorKind::Io, message, error).into()
}
