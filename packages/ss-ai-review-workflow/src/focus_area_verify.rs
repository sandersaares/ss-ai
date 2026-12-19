//! Bounded inspection and semantic verification of focus-area preparation maps.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use ss_ai_review_context::{bytes_hash, powershell_json};
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, ResourceLock, caused_by, fail, read_bytes,
    require_existing_directory,
};

use crate::focus_area_expansion::Expansion;
use crate::focus_area_generation::{
    self, OPERATION_LOCK, OperationLock, assembled_outputs_digest_from_map_sha256,
};
use crate::focus_area_leaf::{
    SCHEMA_VERSION, ScopeVerificationFinalizerAssignment, ScopeVerificationShardAssignment,
    VerificationShardMode,
};
use crate::focus_area_map::{Chapter, CompleteMap, read_applicability};
use crate::focus_area_skeleton::governing_spans;
use crate::focus_area_source::{SourceSnapshot, Span};

/// Selects the bounded read-only map presentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InspectMode {
    /// Report categories and map-wide counts.
    Summary,
    /// Report chapter digests and provenance with stable paging.
    Chapters,
    /// Compare rendered publication artifacts with staged files.
    Compare,
}

/// Options shared by map inspection modes.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI constructs this request directly"
)]
pub struct InspectOptions<'a> {
    /// Canonicalizable preparation map path.
    pub map_path: &'a Path,
    /// Presentation selected by the caller.
    pub mode: InspectMode,
    /// Optional exact category filter.
    pub category_id: Option<&'a str>,
    /// Optional exact chapter filter.
    pub chapter_id: Option<&'a str>,
    /// Exclusive paging cursor in authored chapter order.
    pub after: Option<&'a str>,
    /// Maximum chapter count in the response.
    pub limit: NonZeroUsize,
    /// Whether chapter text selections accompany span coordinates.
    pub include_text: bool,
}

/// Selects a transaction on the authoritative scope-verification record.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_enums,
    reason = "The variants define the supported CLI protocol"
)]
pub enum VerificationOperation {
    /// Report current chapter coverage without changing records.
    Status,
    /// Merge one bounded chapter-verdict batch and optional final verdict.
    Record(Vec<u8>),
    /// Reset current authority while retaining append-only verification history.
    Reset,
}

/// Options shared by scope-verification operations.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI constructs this request directly"
)]
pub struct VerificationOptions<'a> {
    /// Canonicalizable generation map path.
    pub map_path: &'a Path,
    /// Optional generation fence supplied by a worker.
    pub generation_id: Option<&'a str>,
    /// Immutable verification assignment that owns a worker result.
    pub assignment_path: Option<&'a Path>,
    /// Authored verification input bound to a worker assignment.
    pub input_path: Option<&'a Path>,
    /// Exclusive remaining-chapter cursor.
    pub after: Option<&'a str>,
    /// Maximum remaining chapter count in the response.
    pub limit: NonZeroUsize,
}

/// Whole-map and per-chapter scope verification persisted for publication.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ScopeVerification {
    /// Identifies this file format independently of the rest of preparation state.
    pub(crate) schema_version: u32,
    /// Generation fence that owns the semantic verdict.
    pub(crate) generation_id: String,
    /// Canonical absolute path to the inspected map.
    pub(crate) map_path: String,
    /// SHA-256 digest of the exact inspected map bytes.
    pub(crate) map_sha256: String,
    /// SHA-256 digest of the exact map and rendered output tree.
    #[serde(deserialize_with = "required_nullable")]
    pub(crate) outputs_sha256: Option<String>,
    /// Effective whole-map verification state.
    pub(crate) verdict: VerificationVerdict,
    /// Known scope omissions retained for repair and clean-verdict checks.
    pub(crate) omissions: Vec<String>,
    /// Final reviewer summary, required for a clean verdict.
    pub(crate) summary: Option<String>,
    /// Explicit confirmation for an intentionally empty map.
    pub(crate) empty_map_confirmed: bool,
    /// Durable per-chapter observations, including records stale after map edits.
    pub(crate) chapters: Vec<ChapterVerificationRecord>,
}

/// Whole-map verification state carried by the authoritative record.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum VerificationVerdict {
    InProgress,
    Clean,
    NeedsRepair,
}

/// One worker observation bound to the chapter's exact semantic digest.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ChapterVerificationRecord {
    /// Stable chapter identifier from the map.
    pub(crate) chapter_id: String,
    /// Digest observed by the worker before rendering its verdict.
    pub(crate) observed_digest: String,
    /// Append-only observations in monotonic adjudication order.
    pub(crate) observations: Vec<ChapterVerificationObservation>,
}

/// One immutable worker observation for a chapter and exact semantic digest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ChapterVerificationObservation {
    /// Generation-local monotonic sequence within this digest history.
    pub(crate) sequence_number: u64,
    /// Worker assessment of the observed chapter.
    pub(crate) verdict: ChapterVerdict,
    /// Structured semantic defects; empty only for verified observations.
    pub(crate) defects: Vec<SemanticDefect>,
    /// Explicit authority for replacing an opposite prior verdict.
    pub(crate) adjudication: Option<VerdictAdjudication>,
}

/// Records the authority required to reverse a prior verdict for one digest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct VerdictAdjudication {
    /// Effective verdict intentionally replaced by the new observation.
    pub(crate) supersedes_verdict: ChapterVerdict,
    /// Nonblank rationale for the semantic reversal.
    pub(crate) reason: String,
}

/// A concrete semantic applicability defect backed by observable impact.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SemanticDefect {
    /// Stable rule or guideline identifier.
    pub(crate) rule_id: String,
    /// Kind of semantic applicability error.
    pub(crate) defect_type: SemanticDefectType,
    /// Applicability field containing the error.
    pub(crate) affected_field: AffectedApplicabilityField,
    /// Concrete erroneous inclusion or exclusion.
    pub(crate) concrete_impact: String,
}

/// Supported semantic applicability failure classes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SemanticDefectType {
    ErroneousExclusion,
    ErroneousInclusion,
    MissingException,
    DroppedInheritedConstraint,
    MisrepresentedUncertainty,
    InvalidBoundaryAdjustment,
}

/// Focus-area field affected by a semantic defect.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AffectedApplicabilityField {
    EffectiveScope,
    NecessaryPathScope,
    Declarations,
    Origins,
    Uncertainties,
    ContentBoundary,
}

/// Per-chapter worker verdict vocabulary.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ChapterVerdict {
    Verified,
    Defect,
}

/// A bounded worker submission merged into the authoritative verification file.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VerificationInput {
    /// Chapter observations in the worker's current inspection batch.
    #[serde(default)]
    chapters: Vec<ChapterVerificationInput>,
    /// Optional whole-map finalization request.
    verdict: Option<VerificationVerdict>,
    /// Optional complete list of known semantic omissions.
    omissions: Option<Vec<String>>,
    /// Semantic omissions to append without replacing concurrent shard observations.
    append_omissions: Option<Vec<String>>,
    /// Optional semantic summary for repair or clean finalization.
    summary: Option<String>,
    /// Explicit confirmation that an empty map is intentional.
    empty_map_confirmed: Option<bool>,
}

/// One worker observation submitted for append-only verification history.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChapterVerificationInput {
    chapter_id: String,
    verdict: ChapterVerdict,
    defects: Vec<SemanticDefect>,
    adjudication: Option<VerdictAdjudication>,
}

/// One coherent validated map, its canonical path, bytes, and chapter digests.
struct LoadedPreparation {
    /// Canonical private generation that owns all loaded records.
    session: PathBuf,
    /// Canonical map path used for path binding and hashing.
    map_path: PathBuf,
    /// Lowercase digest of the exact current map bytes.
    map_sha256: String,
    /// Coherent source snapshot used to validate spans and resolve text.
    sources: SourceSnapshot,
    /// Finalized reference graph that contributes chapter chains.
    expansion: Expansion,
    /// Fully validated complete map used for digesting and rendering.
    map: CompleteMap,
    /// Semantic digests populated when the caller requests eager loading.
    chapter_digests: BTreeMap<String, String>,
}

/// Digest and scope authority frozen by one verification leaf assignment.
enum VerificationAssignmentBinding {
    /// Binds a shard to one map digest and category-scoped chapter digests.
    Shard {
        map_sha256: String,
        mode: VerificationShardMode,
        category_ids: BTreeSet<String>,
        target_digests: BTreeMap<String, String>,
    },
    /// Binds a finalizer to one whole-map digest.
    Finalizer { map_sha256: String },
}

/// Identity fields shared by persisted shard and finalizer assignments.
struct VerificationAssignmentIdentity<'a> {
    schema_version: u32,
    preparation_state: &'a str,
    generation_id: &'a str,
    map_path: &'a str,
    draft_input_path: &'a str,
}

impl VerificationAssignmentBinding {
    /// Returns the whole-map digest frozen by either assignment kind.
    fn map_sha256(&self) -> &str {
        match self {
            Self::Shard { map_sha256, .. } | Self::Finalizer { map_sha256 } => map_sha256,
        }
    }
}

/// Reuses the file-level comparison for every chapter from one focus file.
struct FocusFileComparison {
    /// Whether the staged focus file exactly matches its rendered counterpart.
    file_bytes_match: bool,
    /// Whether the staged focus file contains valid embedded applicability.
    embedded_present: bool,
    /// Whether staged embedded applicability agrees with the rendered map.
    embedded_matches_map: bool,
    /// Human-readable reasons the staged focus file differs.
    differences: Vec<String>,
}

/// Controls whether loading eagerly computes every chapter's semantic digest.
#[derive(Clone, Copy)]
enum ChapterDigestLoading {
    /// Populate the complete digest map for workflows that need map-wide verification.
    Eager,
    /// Leave digesting to a caller that first selects its bounded chapter page.
    Deferred,
}

/// Inspects a single coherent generation snapshot under the operation lock.
///
/// `summary` and `chapters` retain one shared generation lock. `compare` takes
/// that lock before the shared artifact lock, matching artifact publication so
/// readers cannot observe a map-artifact lock inversion.
///
/// Within a generation, all operations acquire an ascending subset of:
/// `operation -> focus-areas -> canonical map -> verification`. Read-only map
/// operations keep the map lock while loading the coherent preparation; this
/// prevents a map transaction from replacing bytes during semantic inspection.
///
/// # Errors
///
/// Returns an error for invalid maps, missing records, invalid paging, or I/O failure.
pub fn inspect(
    session: &Path,
    options: InspectOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    check_limit(options.limit)?;
    let _operation =
        ResourceLock::open_existing_parent(&session.join(OPERATION_LOCK), LockMode::Shared, clock)?;
    let canonical_map = fs::canonicalize(options.map_path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve focus-area map",
            error,
        )
    })?;
    // Generation operations lock the map after higher-level artifacts. This
    // fences map replacement without adding a map-to-artifact inversion.
    match options.mode {
        InspectMode::Summary => {
            let _map = ResourceLock::open(&canonical_map, LockMode::Shared, clock)?;
            inspect_summary(&load_preparation(
                session,
                &canonical_map,
                clock,
                ChapterDigestLoading::Eager,
            )?)
        }
        InspectMode::Chapters => {
            let _map = ResourceLock::open(&canonical_map, LockMode::Shared, clock)?;
            inspect_chapters(
                &load_preparation(
                    session,
                    &canonical_map,
                    clock,
                    ChapterDigestLoading::Deferred,
                )?,
                &options,
            )
        }
        InspectMode::Compare => {
            let _artifacts = ResourceLock::open_existing_parent(
                &session.join("focus-areas"),
                LockMode::Shared,
                clock,
            )?;
            let _map = ResourceLock::open(&canonical_map, LockMode::Shared, clock)?;
            let loaded =
                load_preparation(session, &canonical_map, clock, ChapterDigestLoading::Eager)?;
            inspect_compare(&loaded, &options, clock)
        }
    }
}

/// Maintains the authoritative scope-verification record.
///
/// # Errors
///
/// Returns an error for stale digest observations, malformed state, invalid finalization,
/// invalid paging, or I/O failure.
pub fn update_verification(
    session: &Path,
    operation: VerificationOperation,
    options: VerificationOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    update_verification_inner(session, operation, options, None, clock)
}

/// Maintains verification after an owner has retained the operation lock.
fn update_verification_inner(
    session: &Path,
    operation: VerificationOperation,
    options: VerificationOptions<'_>,
    held_operation: Option<&OperationLock>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if !matches!(&operation, VerificationOperation::Record(_))
        && (options.assignment_path.is_some() || options.input_path.is_some())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Only record verification accepts an assignment or input path",
        ));
    }
    // `Record` retains levels one through three while it computes and opens the
    // verification transaction last, allowing parallel precomputation while the
    // fourth lock serializes durable merges. `Reset` deliberately takes level
    // one exclusively because it fences every generation reader and writer.
    check_limit(options.limit)?;
    require_existing_directory(session)?;
    let session = fs::canonicalize(session).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve preparation state",
            error,
        )
    })?;
    let operation_mode = if matches!(&operation, VerificationOperation::Reset) {
        LockMode::Exclusive
    } else {
        LockMode::Shared
    };
    let _operation = if let Some(operation) = held_operation {
        if operation.session() != session {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Scope verification operation lock protects a different preparation state",
            ));
        }
        None
    } else {
        Some(ResourceLock::open_existing_parent(
            &session.join(OPERATION_LOCK),
            operation_mode,
            clock,
        )?)
    };
    if !matches!(&operation, VerificationOperation::Status) {
        focus_area_generation::ensure_generation_unsealed(&session, clock)?;
    }
    let generation_id = resolve_generation_id(&session, options.generation_id)?;
    let verification_path = session.join("scope-verification.json");
    if matches!(&operation, VerificationOperation::Reset) {
        let transaction = FileTransaction::open_existing_parent(&verification_path, clock)?;
        reset_if_compatible(&transaction, &generation_id)?;
        return Ok(json!({"status":"Reset","generationId":generation_id}));
    }

    let _artifacts =
        ResourceLock::open_existing_parent(&session.join("focus-areas"), LockMode::Shared, clock)?;
    let canonical_map = fs::canonicalize(options.map_path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve focus-area map",
            error,
        )
    })?;
    let _map = ResourceLock::open(&canonical_map, LockMode::Shared, clock)?;
    let loaded = load_preparation(&session, &canonical_map, clock, ChapterDigestLoading::Eager)?;
    let assignment = match &operation {
        VerificationOperation::Record(_) => {
            resolve_verification_assignment(&session, &generation_id, &loaded, &options)?
        }
        VerificationOperation::Status => None,
        VerificationOperation::Reset => unreachable!("reset returns before loading the map"),
    };
    let expected_map = canonical_required_path(&session.join("focus-area-map.json"))?;
    if loaded.map_path != expected_map {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification mapPath must name focus-area-map.json in preparation state",
        ));
    }
    let outputs_sha256 = current_outputs_sha256(&loaded, clock)?;
    let rendered_outputs_match = rendered_outputs_match(&loaded, clock)?;
    let (transaction, existing) = match &operation {
        VerificationOperation::Status => {
            let existing = read_bytes(&verification_path, clock)?
                .map(|bytes| parse_verification(&bytes))
                .transpose()?;
            (None, existing)
        }
        VerificationOperation::Record(_) => {
            let transaction = FileTransaction::open_existing_parent(&verification_path, clock)?;
            let existing = read_verification(&transaction)?;
            (Some(transaction), existing)
        }
        VerificationOperation::Reset => unreachable!("reset returns before loading the map"),
    };
    match operation {
        VerificationOperation::Status => status_value(
            &generation_id,
            &loaded,
            existing.as_ref(),
            outputs_sha256.as_deref(),
            rendered_outputs_match,
            &options,
        ),
        VerificationOperation::Record(input) => {
            let mut verification = record_verification(
                &generation_id,
                &loaded,
                existing.as_ref(),
                outputs_sha256.as_deref(),
                rendered_outputs_match,
                &input,
                assignment.as_ref(),
            )?;
            let response = status_value(
                &generation_id,
                &loaded,
                Some(&verification),
                outputs_sha256.as_deref(),
                rendered_outputs_match,
                &options,
            )?;
            verification.map_sha256.clone_from(&loaded.map_sha256);
            verification.outputs_sha256.clone_from(&outputs_sha256);
            verification.map_path = path_text(&loaded.map_path)?;
            verification.generation_id.clone_from(&generation_id);
            transaction
                .expect("record operations open a verification transaction")
                .write_bytes(powershell_json(&serde_json::to_value(&verification)?)?.as_bytes())?;
            Ok(response)
        }
        VerificationOperation::Reset => unreachable!("reset returns before loading the map"),
    }
}

/// Reports status only when one record is bound to the exact finalizer map.
pub(crate) fn finalizer_status(
    session: &Path,
    map_path: &Path,
    generation_id: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    finalizer_status_inner(session, map_path, generation_id, None, clock)
}

/// Reports finalizer status while retaining an already acquired operation lock.
///
/// This preserves `scope-verification.json` as the sole authoritative
/// verification record while preventing a finalizer from observing a stale
/// record with coincidentally empty chapter counts.
pub(crate) fn finalizer_status_locked(
    session: &Path,
    map_path: &Path,
    generation_id: &str,
    operation: &OperationLock,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    finalizer_status_inner(session, map_path, generation_id, Some(operation), clock)
}

/// Evaluates the finalizer record with the selected operation-lock ownership.
fn finalizer_status_inner(
    session: &Path,
    map_path: &Path,
    generation_id: &str,
    operation: Option<&OperationLock>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let status = update_verification_inner(
        session,
        VerificationOperation::Status,
        VerificationOptions {
            map_path,
            generation_id: Some(generation_id),
            assignment_path: None,
            input_path: None,
            after: None,
            limit: NonZeroUsize::MIN,
        },
        operation,
        clock,
    )?;
    let verification_path = session.join("scope-verification.json");
    let bytes = read_bytes(&verification_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification record is missing",
        )
    })?;
    let verification = parse_verification(&bytes)?;
    let expected_map = canonical_required_path(map_path)?;
    let recorded_map = canonical_required_path(Path::new(&verification.map_path))?;
    let status_digest = status
        .get("mapSha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Scope verification status is missing mapSha256",
            )
        })?;
    if verification.generation_id != generation_id || recorded_map != expected_map {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification record does not match the finalizer map",
        ));
    }
    // A finalizer may preserve valid chapter evidence across a map-only reorder.
    // Finalization must still record a fresh clean verdict bound to this exact
    // whole-map digest, rather than promoting the earlier ledger verdict.
    if status
        .get("totalChapters")
        .and_then(Value::as_u64)
        .is_some_and(|count| count == 0)
        && !verification.empty_map_confirmed
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Empty scope verification requires emptyMapConfirmed",
        ));
    }
    let current_map_preserved = status
        .get("remainingCount")
        .and_then(Value::as_u64)
        .is_some_and(|count| count == 0)
        && status
            .get("defectCount")
            .and_then(Value::as_u64)
            .is_some_and(|count| count == 0)
        && status
            .get("staleCount")
            .and_then(Value::as_u64)
            .is_some_and(|count| count == 0);
    if verification.map_sha256 != status_digest && !current_map_preserved {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification does not preserve coverage of the finalizer map",
        ));
    }
    Ok(status)
}

/// Validates a clean verification against exactly staged generation inputs.
///
/// The publication caller holds the operation and artifact-directory locks.
/// Individual records use file transactions so their file-local locks remain
/// coordinated without duplicating the caller's directory locks.
///
/// # Errors
///
/// Returns an error if verification is missing, malformed, stale, incomplete,
/// or not clean for the exact map bytes.
pub(crate) fn verify_publication(
    generation: &Path,
    generation_id: &str,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let map_transaction = FileTransaction::open(&generation.join("focus-area-map.json"), clock)?;
    let map_bytes = map_transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area map is missing",
        )
    })?;
    drop(map_transaction);
    let current_map_sha256 = bytes_hash(&map_bytes).to_ascii_lowercase();
    let verification_path = generation.join("scope-verification.json");
    let verification_transaction = FileTransaction::open(&verification_path, clock)?;
    let bytes = verification_transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification verdict is missing",
        )
    })?;
    drop(verification_transaction);
    let verification = parse_verification(&bytes)?;
    if verification.schema_version != 2 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported scope verification schema version",
        ));
    }
    if verification.generation_id != generation_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification generationId does not match the active generation",
        ));
    }
    if verification.verdict != VerificationVerdict::Clean {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification verdict must be clean",
        ));
    }
    if !verification.omissions.is_empty()
        || verification
            .summary
            .as_deref()
            .is_none_or(|summary| summary.trim().is_empty())
        || verification.outputs_sha256.is_none()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification clean verdict is incomplete",
        ));
    }
    let assembly = focus_area_generation::read_assembly_current(generation, clock)?;
    if verification.map_sha256 != current_map_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification mapSha256 does not match focus-area-map.json",
        ));
    }
    if assembly.map_sha256 != current_map_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Assembly current mapSha256 does not match focus-area-map.json",
        ));
    }
    if verification.outputs_sha256.as_deref() != Some(assembly.assembled_outputs_digest.as_str()) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification outputsSha256 does not match the assembled focus-area outputs",
        ));
    }
    Ok(assembly.assembled_outputs_digest)
}

fn inspect_summary(loaded: &LoadedPreparation) -> Result<Value, AppError> {
    let map = loaded.map.inspection_value();
    let categories = map["categories"]
        .as_array()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing categories"))?;
    let chapters = map["chapters"]
        .as_array()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing chapters"))?;
    let mut summaries = Vec::with_capacity(categories.len());
    for category in categories {
        let id = required_string(category, "id")?;
        let chapter_ids: Vec<_> = chapters
            .iter()
            .filter(|chapter| chapter["categoryId"] == Value::String(id.to_owned()))
            .filter_map(|chapter| chapter["id"].as_str().map(str::to_owned))
            .collect();
        summaries.push(json!({
            "id": id,
            "title": required_string(category, "title")?,
            "chapterCount": chapter_ids.len(),
            "chapterIds": chapter_ids
        }));
    }
    Ok(json!({
        "schemaVersion": map["schemaVersion"],
        "mapSha256": loaded.map_sha256,
        "categoryCount": categories.len(),
        "chapterCount": chapters.len(),
        "categories": summaries
    }))
}

fn inspect_chapters(
    loaded: &LoadedPreparation,
    options: &InspectOptions<'_>,
) -> Result<Value, AppError> {
    let chapters = loaded.map.inspection_chapters();
    let matching: Vec<_> = chapters
        .iter()
        .filter(|chapter| {
            options
                .category_id
                .is_none_or(|id| chapter.category_id == id)
                && options.chapter_id.is_none_or(|id| chapter.id == id)
        })
        .collect();
    let indices = page_indices(&matching, options.after, options.limit)?;
    let mut values = Vec::with_capacity(indices.len());
    for index in indices.iter().copied() {
        let chapter = matching.get(index).copied().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Chapter page index is outside the matching set",
            )
        })?;
        let category = loaded
            .map
            .inspection_category(&chapter.category_id)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Chapter category is missing",
                )
            })?;
        let mut chapter_value = serde_json::to_value(chapter)?;
        let item = chapter_value
            .as_object_mut()
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Invalid chapter"))?;
        item.insert(
            "categoryTitle".to_owned(),
            Value::String(category.title.clone()),
        );
        item.insert(
            "chapterDigest".to_owned(),
            Value::String(chapter_digest(
                chapter,
                &loaded.map,
                &loaded.sources,
                &loaded.expansion,
            )?),
        );
        if options.include_text {
            item.insert(
                "resolvedSpans".to_owned(),
                assigned_spans(chapter, &loaded.sources, &loaded.expansion)?,
            );
        }
        values.push(chapter_value);
    }
    let page = page_value(&matching, &indices);
    Ok(json!({
        "mapSha256": loaded.map_sha256,
        "totalMatching": matching.len(),
        "returnedCount": values.len(),
        "nextAfter": page.next_after,
        "complete": page.complete,
        "chapters": values
    }))
}

fn inspect_compare(
    loaded: &LoadedPreparation,
    options: &InspectOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let rendered = loaded.map.render(&loaded.sources)?;
    let actual = read_staged_artifacts(&loaded.session, clock)?;
    let artifact_tree_issues = artifact_tree_issues(&loaded.session, clock)?;
    let categories_file = "instruction-set-categories.md";
    let categories_file_present = actual.contains_key(categories_file);
    let categories_file_matches = actual.get(categories_file).is_some_and(|actual| {
        rendered
            .get(categories_file)
            .is_some_and(|expected| actual.as_bytes() == expected.as_bytes())
    });
    let rendered_focus: BTreeSet<_> = rendered
        .keys()
        .filter(|path| path.starts_with("focus-areas/"))
        .cloned()
        .collect();
    let actual_focus: BTreeSet<_> = actual
        .keys()
        .filter(|path| path.starts_with("focus-areas/"))
        .cloned()
        .collect();
    let missing_categories: Vec<_> = rendered_focus.difference(&actual_focus).cloned().collect();
    let extra_files: Vec<_> = actual_focus.difference(&rendered_focus).cloned().collect();
    let mut mismatched_files = BTreeSet::new();
    mismatched_files.extend(artifact_tree_issues);
    if !categories_file_present || !categories_file_matches {
        mismatched_files.insert(categories_file.to_owned());
    }
    mismatched_files.extend(missing_categories.iter().cloned());
    mismatched_files.extend(extra_files.iter().cloned());
    for path in &rendered_focus {
        if rendered
            .get(path)
            .zip(actual.get(path))
            .is_none_or(|(expected, actual)| expected.as_bytes() != actual.as_bytes())
        {
            mismatched_files.insert(path.clone());
        }
    }

    let matching: Vec<_> = loaded
        .map
        .inspection_chapters()
        .iter()
        .filter(|chapter| {
            options
                .category_id
                .is_none_or(|id| chapter.category_id == id)
                && options.chapter_id.is_none_or(|id| chapter.id == id)
        })
        .collect();
    let indices = page_indices(&matching, options.after, options.limit)?;
    let mut values = Vec::with_capacity(indices.len());
    let mut focus_file_comparisons = BTreeMap::new();
    for index in indices.iter().copied() {
        let chapter = matching.get(index).copied().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Chapter page index is outside the matching set",
            )
        })?;
        let focus_file = format!("focus-areas/focus-{}.md", chapter.category_id);
        let comparison = focus_file_comparisons
            .entry(focus_file.clone())
            .or_insert_with(|| {
                let expected = rendered.get(&focus_file);
                let actual_file = actual.get(&focus_file);
                let file_bytes_match = expected
                    .zip(actual_file)
                    .is_some_and(|(expected, actual)| expected.as_bytes() == actual.as_bytes());
                let expected_embedded =
                    expected.and_then(|text| read_applicability(text).ok().flatten());
                let actual_embedded =
                    actual_file.and_then(|text| read_applicability(text).ok().flatten());
                let embedded_present = actual_embedded.is_some();
                let embedded_matches_map = embedded_present && actual_embedded == expected_embedded;
                let mut differences = Vec::new();
                if actual_file.is_none() {
                    differences.push("Focus file is missing".to_owned());
                } else if !file_bytes_match {
                    differences.push("Focus file bytes differ from rendered map".to_owned());
                }
                if actual_file.is_some() && !embedded_present {
                    differences.push("Focus file has no valid embedded applicability".to_owned());
                } else if embedded_present && !embedded_matches_map {
                    differences.push("Embedded applicability differs from rendered map".to_owned());
                }
                FocusFileComparison {
                    file_bytes_match,
                    embedded_present,
                    embedded_matches_map,
                    differences,
                }
            });
        if !comparison.differences.is_empty() {
            mismatched_files.insert(focus_file.clone());
        }
        values.push(json!({
            "id": chapter.id,
            "categoryId": chapter.category_id,
            "focusFile": focus_file,
            "embeddedPresent": comparison.embedded_present,
            "embeddedMatchesMap": comparison.embedded_matches_map,
            "fileBytesMatch": comparison.file_bytes_match,
            "differences": comparison.differences
        }));
    }
    let page = page_value(&matching, &indices);
    let mismatch_count = mismatched_files.len();
    let missing_categories: Vec<_> = missing_categories
        .iter()
        .filter_map(|path| {
            path.strip_prefix("focus-areas/focus-")
                .and_then(|name| name.strip_suffix(".md"))
                .map(str::to_owned)
        })
        .collect();
    Ok(json!({
        "status": if mismatch_count == 0 { "Matched" } else { "Mismatch" },
        "mapSha256": loaded.map_sha256,
        "outputsSha256": current_outputs_sha256(loaded, clock)?,
        "mismatchCount": mismatch_count,
        "missingCategories": missing_categories,
        "extraFiles": extra_files,
        "categoriesFilePresent": categories_file_present,
        "categoriesFileMatches": categories_file_matches,
        "totalMatching": matching.len(),
        "returnedCount": values.len(),
        "nextAfter": page.next_after,
        "complete": page.complete,
        "chapters": values
    }))
}

fn load_preparation(
    session: &Path,
    map_path: &Path,
    clock: &dyn Clock,
    chapter_digest_loading: ChapterDigestLoading,
) -> Result<LoadedPreparation, AppError> {
    let session = fs::canonicalize(session).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve preparation state",
            error,
        )
    })?;
    let map_path = canonical_required_path(map_path)?;
    let sources = SourceSnapshot::read_split(
        &session.join("instruction-set-source"),
        &session.join("instruction-set-raw"),
        clock,
    )?;
    let expansion_bytes = read_bytes(&session.join("focus-area-expansion-status.json"), clock)?
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expansion manifest is missing",
            )
        })?;
    let expansion = Expansion::parse(&expansion_bytes, &sources, true)?;
    let map_bytes = read_bytes(&map_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area map is missing",
        )
    })?;
    let map = CompleteMap::parse(&map_bytes, &sources, &expansion)?;
    let mut chapter_digests = BTreeMap::new();
    if matches!(chapter_digest_loading, ChapterDigestLoading::Eager) {
        for chapter in map.inspection_chapters() {
            chapter_digests.insert(
                chapter.id.clone(),
                chapter_digest(chapter, &map, &sources, &expansion)?,
            );
        }
    }
    Ok(LoadedPreparation {
        session,
        map_path,
        map_sha256: bytes_hash(&map_bytes).to_ascii_lowercase(),
        sources,
        expansion,
        map,
        chapter_digests,
    })
}

/// Returns validated chapter digests for focused workflow integration tests.
#[cfg(feature = "private-test-util")]
pub fn test_chapter_digests(
    session: &Path,
    map_path: &Path,
    clock: &dyn Clock,
) -> Result<BTreeMap<String, String>, AppError> {
    Ok(load_preparation(session, map_path, clock, ChapterDigestLoading::Eager)?.chapter_digests)
}

/// Binds a verification worker to a chapter's exact semantic digest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ChapterDigestTarget {
    /// Stable chapter identity.
    pub(crate) chapter_id: String,
    /// Category containing the chapter.
    pub(crate) category_id: String,
    /// Exact current semantic digest.
    pub(crate) expected_digest: String,
}

/// Selects only chapters without an effective verified record for their current digest.
pub(crate) fn unverified_chapter_targets(
    session: &Path,
    map_path: &Path,
    generation_id: &str,
    categories: &BTreeSet<String>,
    clock: &dyn Clock,
) -> Result<Vec<ChapterDigestTarget>, AppError> {
    let targets = chapter_digest_targets(session, map_path, generation_id, categories, clock)?;
    let existing = read_bytes(&session.join("scope-verification.json"), clock)?
        .map(|bytes| parse_verification(&bytes))
        .transpose()?;
    if let Some(existing) = &existing
        && (existing.generation_id != generation_id
            || canonical_required_path(Path::new(&existing.map_path))?
                != canonical_required_path(map_path)?)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Scope verification history is bound to another generation map",
        ));
    }
    Ok(targets
        .into_iter()
        .filter(|target| {
            !existing.as_ref().is_some_and(|verification| {
                verification.chapters.iter().any(|record| {
                    record.chapter_id == target.chapter_id
                        && target.expected_digest.eq(&record.observed_digest)
                        && effective_observation(record).is_some_and(|observation| {
                            observation.verdict == ChapterVerdict::Verified
                        })
                })
            })
        })
        .collect())
}

/// Returns every current chapter target, including chapters already verified.
pub(crate) fn chapter_digest_targets(
    session: &Path,
    map_path: &Path,
    _generation_id: &str,
    categories: &BTreeSet<String>,
    clock: &dyn Clock,
) -> Result<Vec<ChapterDigestTarget>, AppError> {
    let map_bytes = read_bytes(map_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area map is missing",
        )
    })?;
    let draft_map: crate::focus_area_map::Map = serde_json::from_slice(&map_bytes)?;
    if draft_map.schema_version == 2 && draft_map.chapters.is_empty() {
        return Ok(Vec::new());
    }
    let sources = SourceSnapshot::read(session, clock)?;
    let expansion_bytes = read_bytes(&session.join("focus-area-expansion-status.json"), clock)?
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Expansion manifest is missing",
            )
        })?;
    let expansion = Expansion::parse(&expansion_bytes, &sources, false)?;
    let map = CompleteMap::parse(&map_bytes, &sources, &expansion)?;
    let chapter_digests: BTreeMap<_, _> = map
        .inspection_chapters()
        .iter()
        .map(|chapter| {
            Ok((
                chapter.id.clone(),
                chapter_digest(chapter, &map, &sources, &expansion)?,
            ))
        })
        .collect::<Result<_, AppError>>()?;
    let mut targets = Vec::new();
    for chapter in map.inspection_chapters() {
        if !categories.contains(&chapter.category_id) {
            continue;
        }
        let expected_digest = chapter_digests.get(&chapter.id).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Chapter digest is missing",
            )
        })?;
        targets.push(ChapterDigestTarget {
            chapter_id: chapter.id.clone(),
            category_id: chapter.category_id.clone(),
            expected_digest: expected_digest.clone(),
        });
    }
    Ok(targets)
}

fn chapter_digest(
    chapter: &Chapter,
    map: &CompleteMap,
    sources: &SourceSnapshot,
    expansion: &Expansion,
) -> Result<String, AppError> {
    let category = map
        .inspection_category(&chapter.category_id)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Chapter category is missing",
            )
        })?;
    let mut envelope = Map::new();
    envelope.insert(
        "category".to_owned(),
        json!({"id":category.id,"title":category.title}),
    );
    envelope.insert("chapter".to_owned(), serde_json::to_value(chapter)?);
    let chains = expansion.covering_chain_values(&chapter.content)?;
    envelope.insert("coveringExpansionChains".to_owned(), Value::Array(chains));
    envelope.insert(
        "resolvedSpans".to_owned(),
        assigned_spans(chapter, sources, expansion)?,
    );
    Ok(bytes_hash(powershell_json(&Value::Object(envelope))?.as_bytes()).to_ascii_lowercase())
}

fn assigned_spans(
    chapter: &Chapter,
    sources: &SourceSnapshot,
    expansion: &Expansion,
) -> Result<Value, AppError> {
    let raw_lines = sources.raw_output(&chapter.content.path)?;
    let (frontmatter, structural_preamble) = governing_spans(&chapter.content.path, raw_lines);
    let mut declarations = Vec::new();
    let mut uncertainties = Vec::new();
    for applicability in &chapter.applicability {
        for span in &applicability.declarations {
            declarations.push(resolved_span(span, sources)?);
        }
        for uncertainty in &applicability.uncertainties {
            let evidence = uncertainty
                .evidence
                .iter()
                .map(|span| resolved_span(span, sources))
                .collect::<Result<Vec<_>, _>>()?;
            uncertainties.push(json!({
                "reason": uncertainty.reason,
                "evidence": evidence
            }));
        }
    }
    let source_spans = chapter
        .sources
        .iter()
        .map(|span| resolved_span(span, sources))
        .collect::<Result<Vec<_>, _>>()?;
    let chain_spans = expansion
        .output_chains_for_span(&chapter.content)?
        .iter()
        .map(|chain| {
            let mut resolved = Vec::with_capacity(chain.len());
            for link in chain {
                resolved.push(json!({
                    "referenceId": link.reference_id,
                    "uri": link.uri,
                    "scope": link.scope,
                    "source": resolved_span(&link.source, sources)?,
                    "declarations": link.declarations.iter()
                        .map(|span| resolved_span(span, sources))
                        .collect::<Result<Vec<_>, _>>()?
                }));
            }
            Ok(Value::Array(resolved))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    Ok(json!({
        "content": resolved_span(&chapter.content, sources)?,
        "frontmatter": frontmatter.as_ref().map(|span| resolved_span(span, sources)).transpose()?,
        "structuralPreamble": structural_preamble.as_ref().map(|span| resolved_span(span, sources)).transpose()?,
        "sources": source_spans,
        "declarations": declarations,
        "uncertainties": uncertainties,
        "coveringExpansionChains": chain_spans
    }))
}

fn resolved_span(span: &Span, sources: &SourceSnapshot) -> Result<Value, AppError> {
    Ok(json!({
        "root": span.root,
        "path": span.path,
        "startLine": span.start_line,
        "endLine": span.end_line,
        "text": sources.span(span)?
    }))
}

fn read_staged_artifacts(
    session: &Path,
    clock: &dyn Clock,
) -> Result<BTreeMap<String, String>, AppError> {
    let assembly = focus_area_generation::read_assembly_current(session, clock)?;
    let session = &session.join(assembly.assembly_relative_dir);
    let mut files = BTreeMap::new();
    let categories_path = session.join("instruction-set-categories.md");
    let categories = match fs::symlink_metadata(&categories_path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
            read_bytes(&categories_path, clock)?
        }
        Ok(_) => None,
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(bytes) = categories {
        files.insert(
            "instruction-set-categories.md".to_owned(),
            String::from_utf8(bytes).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Categories file is not UTF-8",
                    error,
                )
            })?,
        );
    }
    let directory = session.join("focus-areas");
    let directory_entries = match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            Some(fs::read_dir(&directory)?)
        }
        Ok(_) => None,
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(entries) = directory_entries {
        for entry in entries {
            let entry = entry.map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot read focus-area artifacts",
                    error,
                )
            })?;
            let file_type = entry.file_type().map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot inspect focus-area artifact",
                    error,
                )
            })?;
            if !file_type.is_file() || file_type.is_symlink() {
                continue;
            }
            let file_name = entry.file_name();
            let name = file_name
                .to_str()
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Focus-area artifact name is not UTF-8",
                    )
                })?
                .to_owned();
            let text = fs::read_to_string(entry.path())?;
            files.insert(format!("focus-areas/{name}"), text);
        }
    }
    Ok(files)
}

/// Returns the latest append-only observation for one chapter/digest history.
fn effective_observation(
    record: &ChapterVerificationRecord,
) -> Option<&ChapterVerificationObservation> {
    record.observations.last()
}

/// Enforces the structured defect contract at the worker boundary.
fn validate_verification_input(input: &ChapterVerificationInput) -> Result<(), AppError> {
    if input
        .adjudication
        .as_ref()
        .is_some_and(|adjudication| adjudication.reason.trim().is_empty())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Verdict adjudication requires a nonblank reason",
        ));
    }
    if input
        .defects
        .iter()
        .any(|defect| defect.rule_id.trim().is_empty() || defect.concrete_impact.trim().is_empty())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Semantic defects require a rule ID and concrete impact",
        ));
    }
    match input.verdict {
        ChapterVerdict::Verified if !input.defects.is_empty() => Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Verified observations must contain an empty defects list",
        )),
        ChapterVerdict::Defect if input.defects.is_empty() => Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Defect observations require structured semantic defects",
        )),
        _ => Ok(()),
    }
}

/// Appends a semantic verdict while preserving every prior digest adjudication.
fn append_observation(
    record: &mut ChapterVerificationRecord,
    input: ChapterVerificationInput,
) -> Result<(), AppError> {
    let next_sequence = record
        .observations
        .last()
        .map_or(Some(1), |observation| {
            observation.sequence_number.checked_add(1)
        })
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Chapter verification sequence is exhausted",
            )
        })?;
    let previous = record.observations.last();
    if let Some(previous) = previous {
        if previous.verdict == input.verdict {
            if previous.defects == input.defects
                && (input.adjudication.is_none() || previous.adjudication == input.adjudication)
            {
                return Ok(());
            }
            if input
                .adjudication
                .as_ref()
                .is_none_or(|adjudication| adjudication.supersedes_verdict != previous.verdict)
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Conflicting identical verdicts require explicit adjudication",
                ));
            }
        } else if input
            .adjudication
            .as_ref()
            .is_none_or(|adjudication| adjudication.supersedes_verdict != previous.verdict)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Opposite verdict requires explicit matching adjudication",
            ));
        }
    } else if input.adjudication.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "The first observation for a digest cannot be an adjudication",
        ));
    }
    record.observations.push(ChapterVerificationObservation {
        sequence_number: next_sequence,
        verdict: input.verdict,
        defects: input.defects,
        adjudication: input.adjudication,
    });
    Ok(())
}

fn record_verification(
    generation_id: &str,
    loaded: &LoadedPreparation,
    existing: Option<&ScopeVerification>,
    outputs_sha256: Option<&str>,
    outputs_match: bool,
    input: &[u8],
    assignment: Option<&VerificationAssignmentBinding>,
) -> Result<ScopeVerification, AppError> {
    if let Some(assignment) = assignment
        && !assignment
            .map_sha256()
            .eq_ignore_ascii_case(&loaded.map_sha256)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Scope verification assignment belongs to another map digest",
        ));
    }
    let input: VerificationInput = serde_json::from_slice(input).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid scope verification input",
            error,
        )
    })?;
    if let Some(VerificationAssignmentBinding::Shard {
        mode: VerificationShardMode::CategoryShard,
        ..
    }) = assignment
    {
        if input.omissions.is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Shard verification cannot replace scope verification omissions",
            ));
        }
        if input.verdict == Some(VerificationVerdict::Clean) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Shard verification cannot finalize a clean verdict",
            ));
        }
    }
    let mut input_ids = BTreeSet::new();
    let chapter_categories: BTreeMap<_, _> = loaded
        .map
        .inspection_chapters()
        .iter()
        .map(|chapter| (chapter.id.as_str(), chapter.category_id.as_str()))
        .collect();
    for chapter in &input.chapters {
        if !loaded.chapter_digests.contains_key(&chapter.chapter_id) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Unknown chapterId '{}'", chapter.chapter_id),
            ));
        }
        if !input_ids.insert(chapter.chapter_id.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Duplicate chapterId '{}'", chapter.chapter_id),
            ));
        }
        match assignment {
            Some(VerificationAssignmentBinding::Shard {
                mode,
                category_ids,
                target_digests,
                ..
            }) => {
                let category_id = chapter_categories
                    .get(chapter.chapter_id.as_str())
                    .expect("chapter identifiers were checked above");
                if !category_ids.contains(*category_id) {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!(
                            "Chapter '{}' is outside the verification assignment categories",
                            chapter.chapter_id
                        ),
                    ));
                }
                if *mode == VerificationShardMode::CategoryShard
                    && !target_digests.contains_key(&chapter.chapter_id)
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!(
                            "Chapter '{}' is outside the verification assignment target chapters",
                            chapter.chapter_id
                        ),
                    ));
                }
            }
            Some(VerificationAssignmentBinding::Finalizer { .. }) => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Finalizer verification cannot record chapter observations",
                ));
            }
            None => {}
        }
    }
    let mut records: BTreeMap<_, _> = if let Some(existing) = existing {
        if existing.schema_version != 2 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unsupported scope verification schema version",
            ));
        }
        if existing.generation_id != generation_id {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Scope verification belongs to another generation",
            ));
        }
        existing
            .chapters
            .iter()
            .cloned()
            .map(|record| {
                (
                    (record.chapter_id.clone(), record.observed_digest.clone()),
                    record,
                )
            })
            .collect()
    } else {
        BTreeMap::new()
    };
    if records.len() != existing.map_or(0, |value| value.chapters.len()) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification contains duplicate chapter records",
        ));
    }
    for chapter in input.chapters {
        validate_verification_input(&chapter)?;
        let current_digest = loaded
            .chapter_digests
            .get(&chapter.chapter_id)
            .expect("chapter identifiers were checked above")
            .clone();
        if let Some(VerificationAssignmentBinding::Shard { target_digests, .. }) = assignment
            && let Some(expected_digest) = target_digests.get(&chapter.chapter_id)
            && !expected_digest.eq_ignore_ascii_case(&current_digest)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Verification assignment chapter digest is stale",
            ));
        }
        let observed_digest = assignment
            .and_then(|assignment| match assignment {
                VerificationAssignmentBinding::Shard { target_digests, .. } => {
                    target_digests.get(&chapter.chapter_id)
                }
                VerificationAssignmentBinding::Finalizer { .. } => None,
            })
            .map_or_else(|| current_digest.clone(), Clone::clone);
        let key = (chapter.chapter_id.clone(), observed_digest.clone());
        let record = records
            .entry(key)
            .or_insert_with(|| ChapterVerificationRecord {
                chapter_id: chapter.chapter_id.clone(),
                observed_digest,
                observations: Vec::new(),
            });
        append_observation(record, chapter)?;
    }
    if input.omissions.is_some() && input.append_omissions.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification cannot combine omissions and appendOmissions",
        ));
    }
    if input
        .omissions
        .iter()
        .flatten()
        .chain(input.append_omissions.iter().flatten())
        .any(|omission| omission.trim().is_empty())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification omissions must be nonblank",
        ));
    }
    let mut omissions = input.omissions.unwrap_or_else(|| {
        existing.map_or_else(Vec::new, |verification| verification.omissions.clone())
    });
    if let Some(appended) = input.append_omissions {
        for omission in appended {
            if !omissions.contains(&omission) {
                omissions.push(omission);
            }
        }
    }
    let current_defect = records.iter().any(|((id, digest), record)| {
        loaded
            .chapter_digests
            .get(id)
            .is_some_and(|current| current == digest)
            && effective_observation(record)
                .is_some_and(|observation| observation.verdict == ChapterVerdict::Defect)
    });
    if input.verdict == Some(VerificationVerdict::NeedsRepair)
        && !current_defect
        && omissions.is_empty()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "NeedsRepair scope verification requires a current defect or omission",
        ));
    }
    if input.verdict == Some(VerificationVerdict::Clean)
        && input
            .summary
            .as_deref()
            .is_none_or(|summary| summary.trim().is_empty())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Clean scope verification requires a fresh nonblank summary",
        ));
    }
    let preserve_clean = existing.is_some_and(|verification| {
        verification.verdict == VerificationVerdict::Clean
            && verification.map_sha256 == loaded.map_sha256
            && Path::new(&verification.map_path) == loaded.map_path
            && verification.outputs_sha256.as_deref() == outputs_sha256
            && outputs_match
    });
    let mut verification = ScopeVerification {
        schema_version: 2,
        generation_id: generation_id.to_owned(),
        map_path: path_text(&loaded.map_path)?,
        map_sha256: loaded.map_sha256.clone(),
        outputs_sha256: outputs_sha256.map(str::to_owned),
        verdict: if preserve_clean {
            VerificationVerdict::Clean
        } else {
            VerificationVerdict::InProgress
        },
        omissions,
        summary: input.summary.clone().or_else(|| {
            let verification = existing?;
            verification.summary.clone()
        }),
        empty_map_confirmed: input.empty_map_confirmed.unwrap_or(false),
        chapters: records.into_values().collect(),
    };
    if input.verdict == Some(VerificationVerdict::InProgress) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Explicit final verdict must be clean or needsRepair",
        ));
    }
    if input.verdict == Some(VerificationVerdict::Clean) {
        if outputs_sha256.is_none() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Rendered focus-area outputs are missing",
            ));
        }
        if !outputs_match {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Rendered focus-area outputs do not match CompleteMap::render",
            ));
        }
        validate_clean(loaded, &verification)?;
        verification.verdict = VerificationVerdict::Clean;
    } else if input.verdict == Some(VerificationVerdict::NeedsRepair)
        || current_defect
        || !verification.omissions.is_empty()
    {
        verification.verdict = VerificationVerdict::NeedsRepair;
    }
    Ok(verification)
}

fn status_value(
    generation_id: &str,
    loaded: &LoadedPreparation,
    existing: Option<&ScopeVerification>,
    outputs_sha256: Option<&str>,
    rendered_outputs_match: bool,
    options: &VerificationOptions<'_>,
) -> Result<Value, AppError> {
    let Some(existing) = existing else {
        return status_without_verification(
            generation_id,
            loaded,
            outputs_sha256,
            rendered_outputs_match,
            options,
        );
    };
    if existing.schema_version != 2 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported scope verification schema version",
        ));
    }
    if existing.generation_id != generation_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Scope verification belongs to another generation",
        ));
    }
    let current: BTreeSet<_> = loaded.chapter_digests.keys().map(String::as_str).collect();
    let mut records = BTreeMap::new();
    for record in &existing.chapters {
        if records
            .insert(
                (record.chapter_id.as_str(), record.observed_digest.as_str()),
                record,
            )
            .is_some()
            || record.observations.is_empty()
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Scope verification contains invalid chapter history",
            ));
        }
    }
    if records.len() != existing.chapters.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification contains duplicate chapter histories",
        ));
    }
    let mut verified_count = 0_usize;
    let mut defect_ids = Vec::new();
    let mut stale_count = 0_usize;
    let mut remaining = Vec::new();
    for (id, digest) in &loaded.chapter_digests {
        let Some(record) = records.get(&(id.as_str(), digest.as_str())) else {
            if existing
                .chapters
                .iter()
                .any(|record| record.chapter_id == *id)
            {
                stale_count = stale_count.saturating_add(1);
            }
            remaining.push(id.clone());
            continue;
        };
        if effective_observation(record)
            .is_some_and(|observation| observation.verdict == ChapterVerdict::Defect)
        {
            defect_ids.push(id.clone());
            remaining.push(id.clone());
        } else {
            verified_count = verified_count.saturating_add(1);
        }
    }
    let removed: Vec<_> = existing
        .chapters
        .iter()
        .filter(|record| !current.contains(record.chapter_id.as_str()))
        .map(|record| record.chapter_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let defect_count = defect_ids.len();
    let effective_verdict = if existing.map_sha256 == loaded.map_sha256
        && Path::new(&existing.map_path) == loaded.map_path
        && existing.outputs_sha256.as_deref() == outputs_sha256
        && (existing.verdict != VerificationVerdict::Clean
            || (outputs_sha256.is_some() && rendered_outputs_match))
    {
        existing.verdict
    } else {
        VerificationVerdict::InProgress
    };
    let current_empty_map_confirmed = existing.map_sha256 == loaded.map_sha256
        && Path::new(&existing.map_path) == loaded.map_path
        && existing.empty_map_confirmed;
    let page = page_remaining(
        &loaded.chapter_digests,
        &remaining,
        options.after,
        options.limit,
    )?;
    Ok(json!({
        "schemaVersion": 2,
        "generationId": generation_id,
        "mapSha256": loaded.map_sha256,
        "outputsSha256": outputs_sha256,
        "outputsMatch": rendered_outputs_match
            && outputs_sha256.is_some()
            && existing.outputs_sha256.as_deref() == outputs_sha256,
        "verdict": effective_verdict,
        "emptyMapConfirmed": current_empty_map_confirmed,
        "totalChapters": loaded.chapter_digests.len(),
        "verifiedCount": verified_count,
        "defectCount": defect_count,
        "staleCount": stale_count,
        "remainingCount": remaining.len(),
        "complete": effective_verdict == VerificationVerdict::Clean
            && rendered_outputs_match
            && outputs_sha256.is_some()
            && existing.outputs_sha256.as_deref() == outputs_sha256
            && remaining.is_empty()
            && defect_ids.is_empty()
            && existing.omissions.is_empty(),
        "remainingChapterIds": page.items,
        "defectChapterIds": defect_ids,
        "removedChapterIds": removed,
        "omissions": existing.omissions,
        "summary": existing.summary,
        "nextAfter": page.next_after
    }))
}

fn status_without_verification(
    generation_id: &str,
    loaded: &LoadedPreparation,
    outputs_sha256: Option<&str>,
    outputs_match: bool,
    options: &VerificationOptions<'_>,
) -> Result<Value, AppError> {
    let remaining: Vec<_> = loaded.chapter_digests.keys().cloned().collect();
    let page = page_remaining(
        &loaded.chapter_digests,
        &remaining,
        options.after,
        options.limit,
    )?;
    Ok(json!({
        "schemaVersion": 2,
        "generationId": generation_id,
        "mapSha256": loaded.map_sha256,
        "outputsSha256": outputs_sha256,
        "outputsMatch": outputs_match,
        "verdict": VerificationVerdict::InProgress,
        "emptyMapConfirmed": false,
        "totalChapters": loaded.chapter_digests.len(),
        "verifiedCount": 0,
        "defectCount": 0,
        "staleCount": 0,
        "remainingCount": remaining.len(),
        "complete": false,
        "remainingChapterIds": page.items,
        "defectChapterIds": [],
        "removedChapterIds": [],
        "omissions": [],
        "summary": null,
        "nextAfter": page.next_after
    }))
}

/// Compares every staged rendered file with the exact current map rendering.
fn rendered_outputs_match(loaded: &LoadedPreparation, clock: &dyn Clock) -> Result<bool, AppError> {
    let expected = loaded.map.render(&loaded.sources)?;
    let actual = read_staged_artifacts(&loaded.session, clock)?;
    let assembly = focus_area_generation::read_assembly_current(&loaded.session, clock)?;
    Ok(artifact_tree_issues(&loaded.session, clock)?.is_empty()
        && expected == actual
        && assembly.map_sha256 == loaded.map_sha256)
}

/// Computes the rendered-output identity when both required output roots exist.
fn current_outputs_sha256(
    loaded: &LoadedPreparation,
    clock: &dyn Clock,
) -> Result<Option<String>, AppError> {
    let assembly = match focus_area_generation::read_assembly_current(&loaded.session, clock) {
        Ok(assembly) if assembly.map_sha256 == loaded.map_sha256 => assembly,
        Ok(_) => return Ok(None),
        Err(error)
            if ss_ai_runtime::classification(&error) == ss_ai_runtime::ErrorKind::InvalidState =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let assembly_directory = loaded.session.join(&assembly.assembly_relative_dir);
    for output in ["instruction-set-categories.md", "focus-areas"] {
        match fs::symlink_metadata(assembly_directory.join(output)) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot inspect rendered focus-area outputs",
                    error,
                )
                .into());
            }
        }
    }
    if !artifact_tree_issues(&loaded.session, clock)?.is_empty() {
        return Ok(None);
    }
    let expected = loaded.map.render(&loaded.sources)?;
    let actual = read_staged_artifacts(&loaded.session, clock)?;
    if expected.keys().any(|path| !actual.contains_key(path)) {
        return Ok(None);
    }
    let digest =
        assembled_outputs_digest_from_map_sha256(&assembly_directory, &loaded.map_sha256, clock)?;
    Ok((digest == assembly.assembled_outputs_digest).then_some(digest))
}

/// Reports staged entries that cannot form the rendered artifact tree.
fn artifact_tree_issues(session: &Path, clock: &dyn Clock) -> Result<BTreeSet<String>, AppError> {
    let assembly = focus_area_generation::read_assembly_current(session, clock)?;
    let session = session.join(assembly.assembly_relative_dir);
    let mut issues = BTreeSet::new();
    let categories = session.join("instruction-set-categories.md");
    match fs::symlink_metadata(&categories) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            issues.insert("instruction-set-categories.md".to_owned());
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            issues.insert("instruction-set-categories.md".to_owned());
        }
        Err(error) => return Err(error.into()),
    }

    let focus_directory = session.join("focus-areas");
    match fs::symlink_metadata(&focus_directory) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            for entry in fs::read_dir(&focus_directory)? {
                let entry = entry?;
                if !entry.file_type()?.is_file() || entry.file_type()?.is_symlink() {
                    issues.insert(format!(
                        "focus-areas/{}",
                        entry.file_name().to_string_lossy()
                    ));
                }
            }
        }
        Ok(_) => {
            issues.insert("focus-areas".to_owned());
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            issues.insert("focus-areas".to_owned());
        }
        Err(error) => return Err(error.into()),
    }
    Ok(issues)
}

fn validate_clean(
    loaded: &LoadedPreparation,
    verification: &ScopeVerification,
) -> Result<(), AppError> {
    if verification.verdict != VerificationVerdict::InProgress
        && verification.verdict != VerificationVerdict::Clean
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification cannot finalize clean from a needsRepair record",
        ));
    }
    if !verification.omissions.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Clean scope verification omissions must be empty",
        ));
    }
    if verification
        .summary
        .as_deref()
        .is_none_or(|summary| summary.trim().is_empty())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Clean scope verification requires a nonblank summary",
        ));
    }
    let mut records = BTreeMap::new();
    for record in &verification.chapters {
        if records
            .insert(
                (record.chapter_id.as_str(), record.observed_digest.as_str()),
                record,
            )
            .is_some()
            || record.observations.is_empty()
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Scope verification contains invalid chapter history",
            ));
        }
    }
    if records.len() != verification.chapters.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification contains duplicate chapter histories",
        ));
    }
    if records.iter().any(|((id, digest), record)| {
        loaded
            .chapter_digests
            .get(*id)
            .is_some_and(|current| current == *digest)
            && effective_observation(record)
                .is_some_and(|observation| observation.verdict == ChapterVerdict::Defect)
    }) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Clean scope verification cannot contain defects",
        ));
    }
    if loaded.chapter_digests.is_empty() {
        if !verification.empty_map_confirmed {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Empty scope verification requires emptyMapConfirmed",
            ));
        }
        return Ok(());
    }
    let missing: Vec<_> = loaded
        .chapter_digests
        .iter()
        .filter(|(id, digest)| {
            !records
                .get(&(id.as_str(), digest.as_str()))
                .and_then(|record| effective_observation(record))
                .is_some_and(|observation| observation.verdict == ChapterVerdict::Verified)
        })
        .map(|(id, _)| id.clone())
        .collect();
    if !missing.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Clean scope verification is missing verified current chapters: {}",
                missing.join(", ")
            ),
        ));
    }
    Ok(())
}

fn read_verification(
    transaction: &FileTransaction<'_>,
) -> Result<Option<ScopeVerification>, AppError> {
    transaction
        .read_bytes()?
        .map(|bytes| parse_verification(&bytes))
        .transpose()
}

fn parse_verification(bytes: &[u8]) -> Result<ScopeVerification, AppError> {
    let verification: ScopeVerification =
        serde_json::from_slice(bytes).map_err(|error| -> AppError {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid scope verification record",
                error,
            )
            .into()
        })?;
    if verification.schema_version != 2 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported scope verification schema version",
        ));
    }
    if verification.verdict == VerificationVerdict::Clean && verification.outputs_sha256.is_none() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Clean scope verification must include outputsSha256",
        ));
    }
    for chapter in &verification.chapters {
        let mut previous_sequence: u64 = 0;
        let mut previous_verdict = None;
        for observation in &chapter.observations {
            let opposite_without_adjudication = previous_verdict.is_some_and(|verdict| {
                verdict != observation.verdict
                    && observation
                        .adjudication
                        .as_ref()
                        .is_none_or(|adjudication| adjudication.supersedes_verdict != verdict)
            });
            let first_with_adjudication =
                previous_verdict.is_none() && observation.adjudication.is_some();
            let same_verdict_without_adjudication = previous_verdict.is_some_and(|verdict| {
                verdict == observation.verdict
                    && observation
                        .adjudication
                        .as_ref()
                        .is_none_or(|adjudication| adjudication.supersedes_verdict != verdict)
            });
            if observation.sequence_number != previous_sequence.saturating_add(1)
                || opposite_without_adjudication
                || first_with_adjudication
                || same_verdict_without_adjudication
                || (observation.verdict == ChapterVerdict::Verified
                    && !observation.defects.is_empty())
                || (observation.verdict == ChapterVerdict::Defect && observation.defects.is_empty())
                || observation.defects.iter().any(|defect| {
                    defect.rule_id.trim().is_empty() || defect.concrete_impact.trim().is_empty()
                })
                || observation
                    .adjudication
                    .as_ref()
                    .is_some_and(|adjudication| adjudication.reason.trim().is_empty())
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid scope verification observation history",
                ));
            }
            previous_sequence = observation.sequence_number;
            previous_verdict = Some(observation.verdict);
        }
        if chapter.observations.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Scope verification chapter history is empty",
            ));
        }
    }
    Ok(verification)
}

/// Deserializes a nullable field while rejecting an omitted field.
fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

/// Resets current authority while retaining append-only chapter observations.
pub(crate) fn reset_if_compatible(
    transaction: &FileTransaction<'_>,
    generation_id: &str,
) -> Result<(), AppError> {
    let Some(mut verification) = read_verification(transaction)? else {
        return Ok(());
    };
    if verification.generation_id != generation_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Scope verification belongs to another generation",
        ));
    }
    verification.verdict = VerificationVerdict::InProgress;
    verification.outputs_sha256 = None;
    verification.omissions.clear();
    verification.summary = None;
    verification.empty_map_confirmed = false;
    transaction.write_bytes(powershell_json(&serde_json::to_value(&verification)?)?.as_bytes())
}

/// Verifies a retained record can participate in reset without mutating it.
pub(crate) fn validate_reset_compatibility(
    bytes: &[u8],
    generation_id: &str,
) -> Result<(), AppError> {
    let verification = parse_verification(bytes)?;
    if verification.generation_id != generation_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Scope verification belongs to another generation",
        ));
    }
    Ok(())
}

fn resolve_generation_id(session: &Path, expected: Option<&str>) -> Result<String, AppError> {
    let actual = session
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|id| {
            id.strip_prefix("g-").is_some_and(|suffix| {
                suffix.len() == 8
                    && suffix
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
        })
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation state does not identify a generation",
            )
        })?
        .to_owned();
    if expected.is_some_and(|expected| expected != actual) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation generation ID does not match",
        ));
    }
    Ok(actual)
}

/// Resolves the immutable assignment that owns an authored verification result.
fn resolve_verification_assignment(
    session: &Path,
    generation_id: &str,
    loaded: &LoadedPreparation,
    options: &VerificationOptions<'_>,
) -> Result<Option<VerificationAssignmentBinding>, AppError> {
    if let Some(assignment_path) = options.assignment_path {
        return load_verification_assignment(
            session,
            generation_id,
            loaded,
            options.input_path,
            assignment_path,
        )
        .map(Some);
    }

    let Some(input_path) = options.input_path else {
        return if has_verification_assignments(session)? {
            Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Scope verification record requires a matching verification assignment",
            ))
        } else {
            Ok(None)
        };
    };
    let input_path = canonical_required_path(input_path)?;
    let leaf_assignments = session.join("leaf-assignments");
    if let Some(file_stem) = input_path.file_stem() {
        let candidate =
            leaf_assignments.join(format!("{}.assignment.json", file_stem.to_string_lossy()));
        if candidate.try_exists().map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Cannot inspect verification assignment",
                error,
            )
        })? {
            let bytes = fs::read(&candidate).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot read verification assignment",
                    error,
                )
            })?;
            let draft_input_path = verification_assignment_draft_input(&bytes)?;
            if canonicalize_existing_path(Path::new(&draft_input_path))?.as_ref()
                == Some(&input_path)
            {
                return load_verification_assignment(
                    session,
                    generation_id,
                    loaded,
                    Some(&input_path),
                    &candidate,
                )
                .map(Some);
            }
        }
    }

    if leaf_assignments.try_exists().map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot inspect verification assignments",
            error,
        )
    })? {
        let mut paths = fs::read_dir(&leaf_assignments)
            .map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot enumerate verification assignments",
                    error,
                )
            })?
            .filter_map(|entry| match entry {
                Ok(entry) => {
                    let path = entry.path();
                    let is_assignment = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            name.starts_with("scope-verification-")
                                && name.ends_with(".assignment.json")
                        });
                    is_assignment.then_some(Ok(path))
                }
                Err(error) => Some(Err(error)),
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot enumerate verification assignments",
                    error,
                )
            })?;
        paths.sort();
        for assignment_path in paths {
            let bytes = fs::read(&assignment_path).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot read verification assignment",
                    error,
                )
            })?;
            let draft_input_path = verification_assignment_draft_input(&bytes)?;
            if canonicalize_existing_path(Path::new(&draft_input_path))?.as_ref()
                == Some(&input_path)
            {
                return load_verification_assignment(
                    session,
                    generation_id,
                    loaded,
                    Some(&input_path),
                    &assignment_path,
                )
                .map(Some);
            }
        }
    }

    if has_verification_assignments(session)? {
        Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification record requires a matching verification assignment",
        ))
    } else {
        Ok(None)
    }
}

/// Parses, contains, and identity-binds one verification assignment.
fn load_verification_assignment(
    session: &Path,
    generation_id: &str,
    loaded: &LoadedPreparation,
    input_path: Option<&Path>,
    assignment_path: &Path,
) -> Result<VerificationAssignmentBinding, AppError> {
    let assignment_path = canonical_required_path(assignment_path)?;
    let leaf_assignments = canonical_required_path(&session.join("leaf-assignments"))?;
    if !assignment_path.starts_with(leaf_assignments) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Verification assignment must reside in preparation leaf assignments",
        ));
    }
    let bytes = fs::read(&assignment_path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot read verification assignment",
            error,
        )
    })?;
    let input_path = input_path.map(canonical_required_path).transpose()?;

    match serde_json::from_slice::<ScopeVerificationShardAssignment>(&bytes) {
        Ok(assignment) => {
            validate_verification_assignment_identity(
                session,
                generation_id,
                loaded,
                input_path.as_deref(),
                &VerificationAssignmentIdentity {
                    schema_version: assignment.schema_version,
                    preparation_state: &assignment.preparation_state,
                    generation_id: &assignment.generation_id,
                    map_path: &assignment.map_path,
                    draft_input_path: &assignment.draft_input_path,
                },
            )?;
            let mut target_digests = BTreeMap::new();
            for target in assignment.target_chapters {
                if target_digests
                    .insert(target.chapter_id, target.expected_digest)
                    .is_some()
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Verification assignment contains duplicate target chapter IDs",
                    ));
                }
            }
            Ok(VerificationAssignmentBinding::Shard {
                map_sha256: assignment.map_sha256,
                mode: assignment.mode,
                category_ids: assignment.category_ids.into_iter().collect(),
                target_digests,
            })
        }
        Err(_) => {
            let assignment = serde_json::from_slice::<ScopeVerificationFinalizerAssignment>(&bytes)
                .map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid scope verification assignment",
                        error,
                    )
                })?;
            validate_verification_assignment_identity(
                session,
                generation_id,
                loaded,
                input_path.as_deref(),
                &VerificationAssignmentIdentity {
                    schema_version: assignment.schema_version,
                    preparation_state: &assignment.preparation_state,
                    generation_id: &assignment.generation_id,
                    map_path: &assignment.map_path,
                    draft_input_path: &assignment.draft_input_path,
                },
            )?;
            Ok(VerificationAssignmentBinding::Finalizer {
                map_sha256: assignment.map_sha256,
            })
        }
    }
}

/// Validates immutable identity fields shared by both verification assignments.
fn validate_verification_assignment_identity(
    session: &Path,
    generation_id: &str,
    loaded: &LoadedPreparation,
    input_path: Option<&Path>,
    identity: &VerificationAssignmentIdentity<'_>,
) -> Result<(), AppError> {
    // Verification assignment producers and consumers share one leaf schema version.
    if identity.schema_version != SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported scope verification assignment schema version",
        ));
    }
    if canonical_required_path(Path::new(identity.preparation_state))? != session
        || canonical_required_path(Path::new(identity.map_path))? != loaded.map_path
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification assignment identity does not match preparation state",
        ));
    }
    if identity.generation_id != generation_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Scope verification assignment belongs to another generation",
        ));
    }
    if let Some(input_path) = input_path
        && canonical_required_path(Path::new(identity.draft_input_path))? != input_path
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Scope verification input does not match the assignment draft path",
        ));
    }
    Ok(())
}

/// Extracts a draft path without accepting an assignment outside either schema.
fn verification_assignment_draft_input(bytes: &[u8]) -> Result<String, AppError> {
    if let Ok(assignment) = serde_json::from_slice::<ScopeVerificationShardAssignment>(bytes) {
        return Ok(assignment.draft_input_path);
    }
    if let Ok(assignment) = serde_json::from_slice::<ScopeVerificationFinalizerAssignment>(bytes) {
        return Ok(assignment.draft_input_path);
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::InvalidInput,
        "Invalid scope verification assignment",
    ))
}

/// Reports whether this generation has entered assignment-backed verification.
fn has_verification_assignments(session: &Path) -> Result<bool, AppError> {
    if session.join("scope-verification-attempts.json").exists() {
        return Ok(true);
    }
    let leaf_assignments = session.join("leaf-assignments");
    if !leaf_assignments.exists() {
        return Ok(false);
    }
    for entry in fs::read_dir(&leaf_assignments).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot enumerate verification assignments",
            error,
        )
    })? {
        let entry = entry.map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Cannot enumerate verification assignments",
                error,
            )
        })?;
        if entry.file_name().to_str().is_some_and(|name| {
            name.starts_with("scope-verification-") && name.ends_with(".assignment.json")
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn canonical_required_path(path: &Path) -> Result<PathBuf, AppError> {
    fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot resolve {}", path.display()),
            error,
        )
        .into()
    })
}

/// Canonicalizes an existing assignment draft while allowing absent drafts.
fn canonicalize_existing_path(path: &Path) -> Result<Option<PathBuf>, AppError> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot resolve {}", path.display()),
            error,
        )
        .into()),
    }
}

fn path_text(path: &Path) -> Result<String, AppError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation paths must be valid UTF-8",
        )
    })
}

fn required_string<'a>(value: &'a Value, field: &str) -> Result<&'a str, AppError> {
    value[field].as_str().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Missing string field {field}"),
        )
    })
}

fn check_limit(limit: NonZeroUsize) -> Result<(), AppError> {
    if limit.get() > 50 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Limit cannot exceed 50",
        ));
    }
    Ok(())
}

fn page_indices(
    matching: &[&Chapter],
    after: Option<&str>,
    limit: NonZeroUsize,
) -> Result<Vec<usize>, AppError> {
    let start = match after {
        Some(after) => matching
            .iter()
            .position(|chapter| chapter.id == after)
            .map(|index| index.saturating_add(1))
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Paging cursor was not found",
                )
            })?,
        None => 0,
    };
    let end = start.saturating_add(limit.get()).min(matching.len());
    Ok((start..end).collect())
}

/// Completes paging after chapter indices have been selected.
struct Page {
    /// Paged remaining identifiers.
    items: Vec<String>,
    /// Cursor for the next page, absent when the response is complete.
    next_after: Option<String>,
    /// Whether no later matching item remains.
    complete: bool,
}

fn page_value(matching: &[&Chapter], indices: &[usize]) -> Page {
    let last = indices.last().and_then(|index| matching.get(*index));
    let complete = indices
        .last()
        .is_none_or(|index| index.saturating_add(1) == matching.len());
    Page {
        items: Vec::new(),
        next_after: (!complete).then(|| {
            last.expect("a noncomplete page contains an item")
                .id
                .clone()
        }),
        complete,
    }
}

fn page_strings(
    values: &[String],
    after: Option<&str>,
    limit: NonZeroUsize,
) -> Result<Page, AppError> {
    let start = match after {
        Some(after) => values
            .iter()
            .position(|value| value == after)
            .map(|index| index.saturating_add(1))
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Paging cursor was not found",
                )
            })?,
        None => 0,
    };
    let end = start.saturating_add(limit.get()).min(values.len());
    let items = values.get(start..end).unwrap_or_default().to_vec();
    let complete = end == values.len();
    Ok(Page {
        next_after: (!complete).then(|| items.last().cloned()).flatten(),
        items,
        complete,
    })
}

/// Pages unresolved chapters after a cursor from the full stable map order.
fn page_remaining(
    chapters: &BTreeMap<String, String>,
    remaining: &[String],
    after: Option<&str>,
    limit: NonZeroUsize,
) -> Result<Page, AppError> {
    let cursor_index = match after {
        Some(after) => chapters
            .keys()
            .position(|chapter_id| chapter_id == after)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Paging cursor was not found",
                )
            })?,
        None => return page_strings(remaining, None, limit),
    };
    let chapters_after_cursor: BTreeSet<_> = chapters
        .keys()
        .skip(cursor_index.saturating_add(1))
        .map(String::as_str)
        .collect();
    let unresolved: Vec<_> = remaining
        .iter()
        .filter(|chapter_id| chapters_after_cursor.contains(chapter_id.as_str()))
        .cloned()
        .collect();
    page_strings(&unresolved, None, limit)
}
