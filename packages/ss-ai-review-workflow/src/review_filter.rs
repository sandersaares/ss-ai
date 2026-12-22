//! Immutable semantic filtering matrix and sealed review handoff.
#![allow(
    clippy::indexing_slicing,
    reason = "All indexed and equality-probed JSON is introduced only after strict schema validation"
)]
#![allow(
    clippy::arithmetic_side_effects,
    reason = "Counts are derived from and bounded by validated collection lengths"
)]
#![allow(
    clippy::format_push_string,
    reason = "Catalog rendering is an infrequent Markdown assembly path where direct formatting is clearer"
)]

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use serde_json::{Map, Value, json};
use ss_ai_review_context::{
    WorkerAssignment, WorkerPhase, bytes_hash, parse_capture_bytes, powershell_json,
};
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, NativeProcess, ResourceLock, caused_by, fail, read_bytes,
};

use crate::classification_shards;
use crate::contracts::{
    FilterDecision, REVIEW_FILTER_SCHEMA_VERSION, ReviewFilterManifest, SealedFilterDecisions,
};
use crate::focus_area_generation;
use crate::focus_area_index::decode_text;
use crate::focus_area_render::{FocusAreaCatalog, catalog_area};
use crate::review_work::focus_path_for_lock;
use crate::source_checkout::verify_source;
use crate::workflow_plan::parse_json;

/// Binds filter creation to an active managed focus-area generation.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The CLI constructs this complete application-internal binding directly"
)]
pub struct PreparationBinding<'a> {
    /// Review session that owns the focus-area generation state.
    pub session: &'a Path,
    /// Active generation identity verified while the operation lock is shared.
    pub identity: &'a str,
}

/// Inputs for creating one immutable filter matrix.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The CLI constructs this complete application-internal option set directly"
)]
pub struct CreateOptions<'a> {
    /// Session state that owns the already-verified review source record.
    pub session_state: &'a Path,
    /// Immutable review scope document.
    pub scope_path: &'a Path,
    /// Immutable overview used for fast semantic decisions.
    pub overview_path: &'a Path,
    /// Complete reviewed-file inventory.
    pub inventory_path: &'a Path,
    /// Complete file groups partitioning the inventory.
    pub file_groups_path: &'a Path,
    /// Source focus-area Markdown files in their generation order.
    pub focus_area_directory: &'a Path,
    /// Repository root used in filter assignments for relative context.
    pub repository_root: &'a Path,
    /// New `review-filter` directory.
    pub output_directory: &'a Path,
    /// Whether workers may report pre-existing findings.
    pub include_pre_existing: bool,
    /// Whether workers may use repository instructions.
    pub repository_instructions: bool,
    /// Optional managed focus-area generation binding.
    pub preparation: Option<&'a PreparationBinding<'a>>,
    /// Optional initial PR capture that supplies an exact historical identity.
    pub context_path: Option<&'a Path>,
}

/// Result of recording one per-group decision.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_structs,
    reason = "The receipt is serialized as one stable CLI record"
)]
pub struct RecordDecisionReceipt {
    /// Group bound to the persisted decision.
    pub group_id: String,
    /// Atomic publication target reserved by the immutable assignment.
    pub decision_path: String,
    /// Number of retained focus-area pairs.
    pub relevant_count: usize,
    /// Number of excluded focus-area pairs.
    pub excluded_count: usize,
    /// Whether the worker inspected reviewed file contents.
    pub inspected_file_contents: bool,
    /// Whether this invocation replayed an identical durable decision.
    pub already_recorded: bool,
    /// Optional failure to publish non-authoritative attempt telemetry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics_error: Option<String>,
}

/// Binds a filter draft and publication path to one reserved worker assignment.
#[derive(Clone, Debug)]
struct FilterDecisionReservation {
    /// Exact filter group authorized by the assignment.
    group_id: String,
    /// Draft path the worker must pass back for recording.
    decision_path: PathBuf,
    /// Create-once destination reserved by the assignment ordinal.
    attempt_path: PathBuf,
}

/// Creates snapshots, catalog, queue, and the manifest for semantic filtering.
pub fn create(options: &CreateOptions<'_>, clock: &dyn Clock) -> Result<Value, AppError> {
    let session = fs::canonicalize(options.session_state).map_err(io_error)?;
    focus_area_generation::validate_focus_area_root(&session)?;
    // The source shared lock precedes focus, output, and manifest publication
    // locks and remains retained through the filter manifest's final commit.
    let source = verify_source(&session, None, None, &NativeProcess::new(&session), clock)?;
    let output = absolute(options.output_directory)?;
    let scope_source = absolute(options.scope_path)?;
    let overview_source = absolute(options.overview_path)?;
    let inventory_source = absolute(options.inventory_path)?;
    let groups_source = absolute(options.file_groups_path)?;
    let focus_source = absolute(options.focus_area_directory)?;
    // The snapshot is immutable input to every later scope-to-capture check.
    // Validate it before publication so a rejected capture leaves the output path reusable.
    let scope_bytes = required_bytes(&scope_source, clock)?;
    let historical_pull_request = classification_shards::historical_pull_request(
        &scope_bytes,
        options
            .context_path
            .map(|path| -> Result<Value, AppError> {
                parse_capture_bytes(&required_bytes(path, clock)?)
            })
            .transpose()?
            .as_ref(),
    )?;
    let repository_root =
        fs::canonicalize(absolute(options.repository_root)?).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot resolve repository root",
                error,
            )
        })?;
    if repository_root != Path::new(&source.record().source_root) {
        return Err(invalid(
            "Repository root differs from the verified review source root",
        ));
    }

    let (preparation_lock, focus_lock, focus_snapshot) = if let Some(binding) = options.preparation
    {
        let session = fs::canonicalize(binding.session).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot resolve preparation session",
                error,
            )
        })?;
        let lock = ResourceLock::open_existing_parent(
            &session.join("focus-area-cache-operation"),
            LockMode::Shared,
            clock,
        )?;
        // Focus-area assembly acquires the operation lock before the artifact
        // lock. Snapshot readers retain both in that order so publication
        // cannot interleave with generation verification or focus-area reads.
        let focus_lock = ResourceLock::open_existing_parent(
            &session.join("focus-areas"),
            LockMode::Shared,
            clock,
        )?;
        if !focus_area_generation::verify_ready_locked(&session, binding.identity, clock)? {
            return Err(invalid("Focus-area preparation is not ready"));
        }
        let canonical_focus_source = fs::canonicalize(&focus_source).map_err(io_error)?;
        let published =
            focus_area_generation::active_publication_directory_locked(&session, clock)?;
        if canonical_focus_source
            != fs::canonicalize(published.join("focus-areas")).map_err(io_error)?
        {
            return Err(invalid("Focus areas do not belong to the preparation"));
        }
        let focus_snapshot = canonical_focus_source;
        (Some(lock), Some(focus_lock), focus_snapshot)
    } else {
        let focus_lock_path = focus_path_for_lock(&focus_source)?;
        let lock_session = focus_lock_path
            .parent()
            .ok_or_else(|| invalid("Focus areas require a parent directory"))?
            .to_path_buf();
        let lock = ResourceLock::open_existing_parent(
            &lock_session.join("focus-area-cache-operation"),
            LockMode::Shared,
            clock,
        )?;
        let focus_lock =
            ResourceLock::open_existing_parent(&focus_lock_path, LockMode::Shared, clock)?;
        let canonical_focus = fs::canonicalize(&focus_source).map_err(io_error)?;
        let locked_focus = fs::canonicalize(&focus_lock_path).map_err(io_error)?;
        if fs::canonicalize(session.join("fa")).is_ok_and(|root| canonical_focus.starts_with(root))
        {
            return Err(invalid(
                "Unmanaged focus-area directories cannot be used from session-owned fa/",
            ));
        }
        // Resolve the alias before locking, then verify it still identifies the
        // locked target. Publication may replace the directory while this
        // reader waits, so checking the original alias alone is not sufficient.
        if locked_focus != canonical_focus || fs::symlink_metadata(&focus_lock_path)?.is_symlink() {
            return Err(invalid("Focus-area directory changed"));
        }
        let is_session_focus = match fs::canonicalize(lock_session.join("focus-areas")) {
            Ok(path) => path == canonical_focus,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(io_error(error)),
        };
        if is_session_focus && focus_area_generation::is_managed_locked(&lock_session, clock)? {
            return Err(invalid(
                "Managed focus-area preparation requires --session-state",
            ));
        }
        (Some(lock), Some(focus_lock), locked_focus)
    };

    let inventory_bytes = required_bytes(&inventory_source, clock)?;
    let inventory: Vec<crate::file_inventory::InventoryEntry> =
        serde_json::from_slice(&inventory_bytes).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid file inventory",
                error,
            )
        })?;
    let groups_bytes = required_bytes(&groups_source, clock)?;
    let groups: Vec<crate::file_inventory::FileGroup> = serde_json::from_slice(&groups_bytes)
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid file groups",
                error,
            )
        })?;
    let inventory = crate::file_inventory::validate_external_inventory(inventory, &groups)?;
    validate_inventory_paths_within_source(&inventory, &groups, &repository_root)?;

    let (mut focus_areas, catalog_bytes) = read_focus_area_sources(&focus_snapshot, clock)?;
    if focus_areas.is_empty() {
        return Err(invalid("No focus areas found"));
    }
    focus_areas.sort_by(|left, right| left.file_name.cmp(&right.file_name));

    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    #[expect(
        clippy::create_dir,
        reason = "Filter creation must never replace or merge an existing matrix"
    )]
    fs::create_dir(&output).map_err(io_error)?;
    for directory in ["focus-areas", "inputs", "outputs"] {
        #[expect(
            clippy::create_dir,
            reason = "The new filter directory cannot already contain this child"
        )]
        fs::create_dir(output.join(directory)).map_err(io_error)?;
    }

    let scope_path = output.join("scope.md");
    let overview_path = output.join("content-overview.md");
    let inventory_path = output.join("file-inventory.json");
    let groups_path = output.join("file-inventory-grouped.json");
    write_new_bytes(&scope_path, &scope_bytes, clock)?;
    write_new_bytes(
        &overview_path,
        &required_bytes(&overview_source, clock)?,
        clock,
    )?;
    write_new_bytes(&inventory_path, &inventory_bytes, clock)?;
    write_new_bytes(&groups_path, &groups_bytes, clock)?;
    if let Some(bytes) = catalog_bytes {
        // Later workflow phases derive catalog.json from the focus-area snapshot
        // parent, so the structured publication data must travel with the Markdown.
        write_new_bytes(&output.join("catalog.json"), &bytes, clock)?;
    }

    let mut focus_records = Vec::with_capacity(focus_areas.len());
    for (index, focus) in focus_areas.iter_mut().enumerate() {
        let destination = output.join("focus-areas").join(&focus.file_name);
        write_new_bytes(&destination, &focus.bytes, clock)?;
        focus.snapshot_path.clone_from(&destination);
        let file_name = path_file_name(
            focus
                .file_name
                .to_str()
                .ok_or_else(|| invalid("Focus-area filename is not Unicode"))?,
        )?;
        focus_records.push(json!({
            "focusAreaId": if focus.catalog_backed {
                format!("focus-{}", focus.id)
            } else {
                format!("focus-{:03}", index.saturating_add(1))
            },
            "title": focus.title.clone(),
            "fileName": file_name,
            "focusAreaPath": path_text(&destination)?,
            "applicability": focus.applicability.clone()
        }));
    }
    let catalog_path = output.join("focus-area-catalog.md");
    let catalog = render_catalog(&focus_records, &focus_areas)?;
    write_new_bytes(&catalog_path, catalog.as_bytes(), clock)?;

    let inputs_directory = output.join("inputs");
    let outputs_directory = output.join("outputs");
    let mut manifest_groups = Vec::new();
    for group in &groups {
        let group_id = &group.group_id;
        let group_input_path = inputs_directory.join(format!("{group_id}.json"));
        let group_output_directory = outputs_directory.join(group_id);
        fs::create_dir_all(&group_output_directory).map_err(io_error)?;
        let input = json!({
            "schemaVersion": 1,
            "groupId": group_id,
            "files": group.files
        });
        write_new(&group_input_path, &input, clock)?;
        manifest_groups.push(json!({
            "groupId": group_id,
            "fileCount": group.files.len(),
            "files": group.files,
            "inputPath": path_text(&group_input_path)?,
            "outputDirectory": path_text(&group_output_directory)?
        }));
    }
    let manifest_path = output.join("manifest.json");
    let sealed_path = output.join("sealed-decisions.json");
    let mut manifest = json!({
        "schemaVersion": 3,
        "repositoryRoot": path_text(&repository_root)?,
        "sourceRoot": path_text(&repository_root)?,
        "pinnedCommit": source.record().pinned_commit,
        "sourceGeneration": source.record().generation,
        "upstreamArtifactDigest": bytes_hash(catalog.as_bytes()),
        "scopePath": path_text(&scope_path)?,
        "overviewPath": path_text(&overview_path)?,
        "includePreExisting": options.include_pre_existing,
        "repositoryInstructions": options.repository_instructions,
        "inventoryPath": path_text(&inventory_path)?,
        "fileGroupsPath": path_text(&groups_path)?,
        "focusAreaDirectory": path_text(&output.join("focus-areas"))?,
        "catalogPath": path_text(&catalog_path)?,
        "inputsDirectory": path_text(&inputs_directory)?,
        "outputsDirectory": path_text(&outputs_directory)?,
        "sealedDecisionsPath": path_text(&sealed_path)?,
        "focusAreas": focus_records,
        "groups": manifest_groups
    });
    if let Some(binding) = options.preparation {
        manifest["preparation"] = json!({
            "sessionState": path_text(&absolute(binding.session)?)?,
            "identity": binding.identity
        });
    }
    if let Some(identity) = historical_pull_request {
        manifest["historicalPullRequest"] = identity;
    }
    validate_manifest(&manifest)?;
    write_new(&manifest_path, &manifest, clock)?;
    drop(focus_lock);
    drop(preparation_lock);

    Ok(json!({
        "manifestPath": path_text(&manifest_path)?,
        "catalogPath": path_text(&catalog_path)?,
        "outputsDirectory": path_text(&outputs_directory)?,
        "sealedDecisionsPath": path_text(&sealed_path)?,
        "groupCount": manifest["groups"].as_array().map_or(0, Vec::len),
        "focusAreaCount": manifest["focusAreas"].as_array().map_or(0, Vec::len),
        "fileCount": inventory.len()
    }))
}

/// Records one decision into the attempt ordinal reserved by its assignment.
pub fn record_decision(
    manifest_path: &Path,
    decision_input_path: &Path,
    assignment_path: &Path,
    clock: &dyn Clock,
) -> Result<RecordDecisionReceipt, AppError> {
    let manifest_path = absolute(manifest_path)?;
    let manifest = read_manifest(&manifest_path, clock)?;
    let assignment_path = absolute(assignment_path)?;
    let assignment: WorkerAssignment = serde_json::from_value(read_json(&assignment_path, clock)?)
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid worker assignment",
                error,
            )
        })?;
    let reservation =
        validate_assignment(&assignment, &assignment_path, &manifest_path, &manifest)?;
    let decision_path = absolute(decision_input_path)?;
    if decision_path != reservation.decision_path {
        return Err(invalid(
            "Decision path differs from the assignment draft path",
        ));
    }
    let decision = read_json(&decision_path, clock)?;
    validate_decision(&decision, &manifest, &reservation.group_id)?;
    let sealed_path = PathBuf::from(field(&manifest, "sealedDecisionsPath")?);
    let _seal = ResourceLock::open_existing_parent(
        &seal_lock_path(&manifest)?,
        LockMode::Exclusive,
        clock,
    )?;
    if sealed_path.exists() {
        return Err(invalid("Filter decisions are sealed"));
    }
    if let Some(bytes) = read_bytes(&reservation.attempt_path, clock)? {
        let retained = parse_json(&bytes).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Reserved attempt path does not contain valid JSON",
                error,
            )
        })?;
        if retained != decision {
            return Err(invalid(
                "Reserved attempt conflicts with the recorded decision",
            ));
        }
        return receipt(
            &reservation.group_id,
            &reservation.attempt_path,
            &decision,
            true,
        );
    }
    let path = crate::private_outputs::publish_reserved_attempt(
        &reservation.attempt_path,
        &decision,
        clock,
    )?;
    receipt(&reservation.group_id, &path, &decision, false)
}
/// Validates the complete matrix and optionally publishes its immutable seal.
pub fn validate(manifest_path: &Path, seal: bool, clock: &dyn Clock) -> Result<Value, AppError> {
    let manifest_path = absolute(manifest_path)?;
    let manifest = read_manifest(&manifest_path, clock)?;
    let sealed_path = PathBuf::from(field(&manifest, "sealedDecisionsPath")?);
    let seal_lock_path = seal_lock_path(&manifest)?;

    if seal {
        // The manifest's sealed target identifies the retained fence. Decision
        // writers take the same fence before their decision lock, so copied
        // manifests cannot let repairs interleave with sealing.
        let _seal =
            ResourceLock::open_existing_parent(&seal_lock_path, LockMode::Exclusive, clock)?;
        if sealed_path.exists() {
            let bytes = required_bytes(&sealed_path, clock)?;
            let sealed = parse_json(decode_text(&bytes)?.as_bytes())?;
            let digest = bytes_hash(&bytes);
            let mut report = validate_sealed_report(&manifest, &sealed, &digest, clock)?;
            report["manifestPath"] = json!(path_text(&manifest_path)?);
            return Ok(report);
        }
        let mut report = validate_complete(&manifest, clock)?;
        if report["isValid"] != true {
            report["manifestPath"] = json!(path_text(&manifest_path)?);
            return Ok(report);
        }
        let sealed = consolidate(&manifest, clock)?;
        let sealed_transaction = FileTransaction::open_existing_parent(&sealed_path, clock)?;
        if sealed_transaction.read_bytes()?.is_some() {
            return Err(invalid("Seal appeared during filter validation"));
        }
        publish(&sealed_transaction, &sealed)?;
        let bytes = required_bytes(&sealed_path, clock)?;
        let digest = bytes_hash(&bytes);
        let mut report = validate_sealed_report(&manifest, &sealed, &digest, clock)?;
        report["manifestPath"] = json!(path_text(&manifest_path)?);
        Ok(report)
    } else {
        let _seal = ResourceLock::open_existing_parent(&seal_lock_path, LockMode::Shared, clock)?;
        if sealed_path.exists() {
            let bytes = required_bytes(&sealed_path, clock)?;
            let sealed = parse_json(decode_text(&bytes)?.as_bytes())?;
            let digest = bytes_hash(&bytes);
            let mut report = validate_sealed_report(&manifest, &sealed, &digest, clock)?;
            report["manifestPath"] = json!(path_text(&manifest_path)?);
            return Ok(report);
        }
        let mut report = validate_complete(&manifest, clock)?;
        report["manifestPath"] = json!(path_text(&manifest_path)?);
        Ok(report)
    }
}

/// Reports Phase 2A queue and decision durability without changing workflow state.
pub fn status(manifest_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let manifest_path = absolute(manifest_path)?;
    let manifest = read_manifest(&manifest_path, clock)?;
    let sealed_path = Path::new(field(&manifest, "sealedDecisionsPath")?);
    if sealed_path.exists() {
        return Ok(json!({
            "schemaVersion": 3,
            "phase": "filter",
            "manifestPath": path_text(&manifest_path)?,
            "sealed": true,
            "allComplete": true,
            "completedGroupIds": array(manifest.get("groups"), "groups")?.iter().map(|group| group["groupId"].clone()).collect::<Vec<_>>(),
            "missingGroupIds": [],
            "invalidAttempts": []
        }));
    }
    let mut completed = Vec::new();
    let mut missing = Vec::new();
    let mut invalid = Vec::new();
    for group in array(manifest.get("groups"), "groups")? {
        let group_id = field(group, "groupId")?;
        let (decision, failures) = accepted_decision(group, &manifest, clock)?;
        invalid.extend(failures);
        if decision.is_some() {
            completed.push(json!(group_id));
        } else {
            missing.push(json!(group_id));
        }
    }
    Ok(json!({
        "schemaVersion": 3,
        "phase": "filter",
        "manifestPath": path_text(&manifest_path)?,
        "sealed": false,
        "allComplete": missing.is_empty(),
        "completedGroupIds": completed,
        "missingGroupIds": missing,
        "invalidAttempts": invalid
    }))
}

/// Selects the first valid private attempt for a filter group.
fn accepted_decision(
    group: &Value,
    manifest: &Value,
    clock: &dyn Clock,
) -> Result<(Option<Value>, Vec<String>), AppError> {
    let group_id = field(group, "groupId")?;
    let output_directory = Path::new(field(group, "outputDirectory")?);
    let (attempts, failures) = crate::private_outputs::attempts(output_directory, "", clock)?;
    let mut invalid = failures;
    for attempt in attempts {
        match validate_decision(&attempt.value, manifest, group_id) {
            Ok(()) => return Ok((Some(attempt.value), invalid)),
            Err(error) => invalid.push(format!("{}: {error}", attempt.path.display())),
        }
    }
    Ok((None, invalid))
}
/// Loads and validates the sealed decision handoff for a filter manifest.
pub fn load_sealed_decisions(manifest_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let manifest_path = absolute(manifest_path)?;
    let manifest = read_manifest(&manifest_path, clock)?;
    let sealed_path = Path::new(field(&manifest, "sealedDecisionsPath")?);
    let _seal =
        ResourceLock::open_existing_parent(&seal_lock_path(&manifest)?, LockMode::Shared, clock)?;
    let bytes = required_bytes(sealed_path, clock)?;
    let sealed = parse_json(decode_text(&bytes)?.as_bytes())?;
    check_sealed_schema(&sealed)?;
    Ok(sealed)
}

/// Binds filter synchronization to the manifest's authoritative sealed target.
fn seal_lock_path(manifest: &Value) -> Result<PathBuf, AppError> {
    let sealed_path = Path::new(field(manifest, "sealedDecisionsPath")?);
    let root = sealed_path
        .parent()
        .ok_or_else(|| invalid("Sealed decisions path requires a parent directory"))?;
    Ok(root.join("seal"))
}

/// Reads one manifest after strict schema and snapshot validation.
pub fn read_manifest(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let manifest = read_json(path, clock)?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

fn validate_complete(manifest: &Value, clock: &dyn Clock) -> Result<Value, AppError> {
    let mut errors = Vec::new();
    let focus_count = array(manifest.get("focusAreas"), "focusAreas")?.len();
    let groups = array(manifest.get("groups"), "groups")?;
    let mut missing = Vec::new();
    let mut selected = 0_usize;
    let mut excluded = 0_usize;
    let mut zero_match_groups = Vec::new();
    let mut zero_match_focus = vec![true; focus_count];
    for group in groups {
        let group_id = field(group, "groupId")?;
        let (decision, invalid_attempts) = accepted_decision(group, manifest, clock)?;
        errors.extend(invalid_attempts.into_iter().map(Value::String));
        match decision {
            Some(decision) => {
                let mut group_selected = false;
                for decision in array(decision.get("decisions"), "decisions")? {
                    let focus_index = focus_index(manifest, field(decision, "focusAreaId")?)?;
                    if decision["relevant"] == true {
                        selected += 1;
                        group_selected = true;
                        zero_match_focus[focus_index] = false;
                    } else {
                        excluded += 1;
                    }
                }
                if !group_selected {
                    zero_match_groups.push(json!(group_id));
                }
            }
            None => missing.push(json!(group_id)),
        }
    }
    let zero_match_focus: Vec<_> = array(manifest.get("focusAreas"), "focusAreas")?
        .iter()
        .zip(zero_match_focus)
        .filter_map(|(focus, zero)| zero.then_some(focus["focusAreaId"].clone()))
        .collect();
    Ok(json!({
        "isValid": errors.is_empty() && missing.is_empty(),
        "sealed": false,
        "manifestPath": "",
        "sealedDecisionsPath": field(manifest, "sealedDecisionsPath")?,
        "sealedDecisionsSha256": Value::Null,
        "groupCount": groups.len(),
        "focusAreaCount": focus_count,
        "selectedPairCount": selected,
        "excludedPairCount": excluded,
        "zeroMatchGroupIds": zero_match_groups,
        "zeroMatchFocusAreaIds": zero_match_focus,
        "missingGroupIds": missing,
        "errors": errors
    }))
}

/// Opens the shared seal fence used by all pre-seal Phase 2A operations.
pub(crate) fn open_shared_seal_lock(
    manifest: &Value,
    clock: &dyn Clock,
) -> Result<ResourceLock, AppError> {
    ResourceLock::open_existing_parent(&seal_lock_path(manifest)?, LockMode::Shared, clock)
}

fn consolidate(manifest: &Value, clock: &dyn Clock) -> Result<Value, AppError> {
    let focus_areas: Vec<_> = array(manifest.get("focusAreas"), "focusAreas")?
        .iter()
        .map(|focus| {
            json!({
                "focusAreaId": focus["focusAreaId"],
                "fileName": focus["fileName"]
            })
        })
        .collect();
    let groups = array(manifest.get("groups"), "groups")?
        .iter()
        .map(|group| {
            let (decision, _) = accepted_decision(group, manifest, clock)?;
            let decision = decision.ok_or_else(|| invalid("Filter group has no valid attempt"))?;
            Ok(json!({
                "groupId": group["groupId"],
                "files": group["files"],
                "inspectedFileContents": decision
                    .get("inspectedFileContents")
                    .ok_or_else(|| invalid("Filter decision lacks inspection flag"))?,
                "decisions": decision
                    .get("decisions")
                    .ok_or_else(|| invalid("Filter decision lacks decisions"))?
            }))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    Ok(json!({
        "schemaVersion": 3,
        "focusAreas": focus_areas,
        "groups": groups
    }))
}

fn validate_sealed_report(
    manifest: &Value,
    sealed: &Value,
    digest: &str,
    _clock: &dyn Clock,
) -> Result<Value, AppError> {
    check_sealed_schema(sealed)?;
    let selected = sealed_groups(sealed)?
        .iter()
        .flat_map(|group| group["decisions"].as_array().into_iter().flatten())
        .filter(|decision| decision["relevant"] == true)
        .count();
    let excluded = array(manifest.get("focusAreas"), "focusAreas")?.len()
        * array(manifest.get("groups"), "groups")?.len()
        - selected;
    let zero_groups: Vec<_> = sealed_groups(sealed)?
        .iter()
        .filter(|group| {
            group["decisions"].as_array().is_some_and(|decisions| {
                decisions
                    .iter()
                    .all(|decision| decision["relevant"] == false)
            })
        })
        .map(|group| group["groupId"].clone())
        .collect();
    let zero_focus: Vec<_> = array(manifest.get("focusAreas"), "focusAreas")?
        .iter()
        .filter(|focus| {
            !sealed_groups(sealed).is_ok_and(|groups| {
                groups.iter().any(|group| {
                    group["decisions"].as_array().is_some_and(|decisions| {
                        decisions.iter().any(|decision| {
                            decision["focusAreaId"] == focus["focusAreaId"]
                                && decision["relevant"] == true
                        })
                    })
                })
            })
        })
        .map(|focus| focus["focusAreaId"].clone())
        .collect();
    Ok(json!({
        "isValid": true,
        "sealed": true,
        "manifestPath": "",
        "sealedDecisionsPath": field(manifest, "sealedDecisionsPath")?,
        "sealedDecisionsSha256": digest,
        "groupCount": sealed_groups(sealed)?.len(),
        "focusAreaCount": sealed["focusAreas"].as_array().map_or(0, Vec::len),
        "selectedPairCount": selected,
        "excludedPairCount": excluded,
        "zeroMatchGroupIds": zero_groups,
        "zeroMatchFocusAreaIds": zero_focus,
        "missingGroupIds": [],
        "errors": []
    }))
}

fn validate_manifest(manifest: &Value) -> Result<(), AppError> {
    let manifest: ReviewFilterManifest = serde_json::from_value(manifest.clone())
        .map_err(|error| invalid(format!("Invalid review-filter manifest: {error}")))?;
    if manifest.schema_version != REVIEW_FILTER_SCHEMA_VERSION
        || manifest
            .groups
            .iter()
            .any(|group| group.file_count != group.files.len())
    {
        return Err(invalid("Invalid review-filter manifest"));
    }
    Ok(())
}

pub(crate) fn validate_decision(
    decision: &Value,
    manifest: &Value,
    group_id: &str,
) -> Result<(), AppError> {
    let decision: FilterDecision = serde_json::from_value(decision.clone())
        .map_err(|_error| invalid("Invalid filter decision envelope"))?;
    if decision.schema_version != REVIEW_FILTER_SCHEMA_VERSION || decision.group_id != group_id {
        return Err(invalid("Invalid filter decision envelope"));
    }
    let expected: HashSet<_> = array(manifest.get("focusAreas"), "focusAreas")?
        .iter()
        .filter_map(|focus| focus["focusAreaId"].as_str())
        .collect();
    let mut actual = HashSet::new();
    for item in &decision.decisions {
        let id = item.focus_area_id.as_str();
        if !expected.contains(id) || !actual.insert(id) {
            return Err(invalid("Invalid or duplicate decision focus area"));
        }
        if item.reason.trim().is_empty() {
            return Err(invalid("Decision reason is blank"));
        }
    }
    if actual != expected {
        return Err(invalid("Filter decision does not cover every focus area"));
    }
    Ok(())
}

fn validate_assignment(
    assignment: &WorkerAssignment,
    assignment_path: &Path,
    manifest_path: &Path,
    manifest: &Value,
) -> Result<FilterDecisionReservation, AppError> {
    assignment.validate_contract().map_err(invalid)?;
    if assignment.phase != WorkerPhase::Filter
        || assignment.source_root.as_deref() != manifest.get("sourceRoot").and_then(Value::as_str)
        || assignment.source_generation != manifest.get("sourceGeneration").and_then(Value::as_u64)
        || assignment.pinned_commit.as_deref()
            != manifest.get("pinnedCommit").and_then(Value::as_str)
        || assignment
            .manifest_path
            .as_deref()
            .map(Path::new)
            .map(absolute)
            .transpose()?
            .as_deref()
            != Some(manifest_path)
    {
        return Err(invalid("Assignment is not bound to a filter group"));
    }
    let group_id = assignment
        .group_id
        .as_deref()
        .ok_or_else(|| invalid("Filter assignment lacks a group ID"))?;
    let group = find_group(manifest, group_id)?;
    let assignment_directory = assignment_path
        .parent()
        .ok_or_else(|| invalid("Assignment path requires a parent"))?;
    let output_directory = Path::new(field(group, "outputDirectory")?);
    let expected_output_directory = absolute(output_directory)?;
    if assignment_directory
        .parent()
        .map(absolute)
        .transpose()?
        .as_deref()
        != Some(expected_output_directory.as_path())
    {
        return Err(invalid(
            "Filter assignment directory differs from the manifest output directory",
        ));
    }
    let name = assignment_directory
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Filter assignment directory name is invalid"))?;
    let ordinal = name
        .strip_prefix(".attempt-")
        .and_then(|suffix| suffix.strip_suffix("-assignment"))
        .filter(|ordinal| !ordinal.is_empty() && ordinal.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or_else(|| invalid("Filter assignment does not reserve an attempt ordinal"))?;
    let decision_path = assignment_directory.join("draft.json");
    if absolute(Path::new(&assignment.output_path))? != absolute(&decision_path)? {
        return Err(invalid(
            "Filter assignment output path is not its private draft",
        ));
    }
    Ok(FilterDecisionReservation {
        group_id: group_id.to_owned(),
        decision_path,
        attempt_path: output_directory.join(format!("attempt-{ordinal}.json")),
    })
}

/// Rejects sealed matrices emitted by an incompatible utility version.
pub(crate) fn check_sealed_schema(sealed: &Value) -> Result<(), AppError> {
    let typed: SealedFilterDecisions = serde_json::from_value(sealed.clone())
        .map_err(|_error| invalid("Invalid sealed filter schema"))?;
    if typed.schema_version != REVIEW_FILTER_SCHEMA_VERSION {
        return Err(invalid("Invalid sealed filter schema"));
    }
    Ok(())
}

/// Binds inventory and group paths to the verified immutable review source.
fn validate_inventory_paths_within_source(
    inventory: &[crate::file_inventory::InventoryEntry],
    groups: &[crate::file_inventory::FileGroup],
    source_root: &Path,
) -> Result<(), AppError> {
    for file in inventory {
        validate_file_path_within_source(&file.path, source_root)?;
    }

    for group in groups {
        for file in &group.files {
            validate_file_path_within_source(&file.path, source_root)?;
        }
    }
    Ok(())
}

/// Resolves an inventory path through its existing ancestor and enforces containment.
fn validate_file_path_within_source(path: &str, source_root: &Path) -> Result<(), AppError> {
    let path = Path::new(path);
    let path = if path.is_absolute() {
        // Reject parent traversals in absolute paths before walking existing ancestors so
        // non-existent leaves cannot disguise traversal across directories.
        if path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(invalid("Inventory path contains a parent traversal"));
        }
        path.to_path_buf()
    } else {
        let mut relative = PathBuf::new();
        for component in path.components() {
            match component {
                Component::Normal(component) => relative.push(component),
                Component::CurDir => {}
                Component::ParentDir if relative.pop() => {}
                Component::ParentDir | Component::Prefix(_) | Component::RootDir => {
                    return Err(invalid("Inventory path escapes the review source root"));
                }
            }
        }
        source_root.join(relative)
    };
    let resolved = resolve_missing_path(&path)?;
    if !resolved.starts_with(source_root) {
        return Err(invalid(format!(
            "Inventory path '{}' is outside the review source root",
            path.display()
        )));
    }
    Ok(())
}

/// Resolves a missing leaf through the deepest existing ancestor.
pub(crate) fn resolve_missing_path(path: &Path) -> Result<PathBuf, AppError> {
    let mut ancestor = path.to_path_buf();
    let mut missing = Vec::new();
    // Use symlink_metadata rather than try_exists so a dangling symlink is treated as
    // an existing entry (and rejected by canonicalize) rather than a deleted file.
    loop {
        match fs::symlink_metadata(&ancestor) {
            Ok(_) => break,
            // Replacing a directory with a file makes descendants report NotADirectory;
            // that still means the suffix is missing and walking to the file is required.
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(io_error(error)),
        }
        match ancestor.components().next_back() {
            Some(Component::Normal(component)) => missing.push(component.to_owned()),
            Some(Component::ParentDir) => {
                return Err(invalid(
                    "Missing inventory path contains a parent traversal",
                ));
            }
            Some(Component::CurDir) => {}
            Some(Component::Prefix(_) | Component::RootDir) | None => {
                return Err(invalid("Inventory path has no existing ancestor"));
            }
        }
        if !ancestor.pop() {
            return Err(invalid("Inventory path has no existing ancestor"));
        }
    }
    let mut resolved = fs::canonicalize(&ancestor).map_err(io_error)?;
    for component in missing.iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

fn render_catalog(records: &[Value], focus_areas: &[FocusAreaSource]) -> Result<String, AppError> {
    let mut output = String::from(
        "# Semantic filter focus-area catalog\n\n\
         This catalog preserves every applicability alternative. Read the linked snapshotted focus-area file when an entry is inconclusive.\n",
    );
    for (record, source) in records.iter().zip(focus_areas) {
        output.push_str(&format!(
            "\n## {}: {}\n\nSource filename: `{}`\n\nSnapshotted path: `{}`\n\n",
            field(record, "focusAreaId")?,
            field(record, "title")?,
            field(record, "fileName")?,
            field(record, "focusAreaPath")?
        ));
        if let Some(category) = record.get("categoryId").and_then(Value::as_str) {
            output.push_str(&format!("Category ID: `{category}`\n\n"));
        }
        for (alternative_index, context) in array(record.get("applicability"), "applicability")?
            .iter()
            .enumerate()
        {
            output.push_str(&format!(
                "Applicability alternative {}:\n\n",
                alternative_index.saturating_add(1)
            ));
            if let Some(scope) = context
                .get("necessaryPathScope")
                .filter(|value| !value.is_null())
            {
                let patterns = array(scope.get("include"), "include")?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                output.push_str(&format!(
                    "- Path criteria: {}: {}\n",
                    field(scope, "base")?,
                    patterns
                ));
            } else {
                output.push_str("- Path criteria: None (semantic / unrestricted)\n");
            }
            let uncertainties = array(context.get("uncertainties"), "uncertainties")?;
            for uncertainty in uncertainties {
                output.push_str(&format!(
                    "- Uncertainty: {}\n",
                    uncertainty
                        .as_str()
                        .or_else(|| uncertainty.get("reason").and_then(Value::as_str))
                        .ok_or_else(|| invalid("Invalid focus-area uncertainty"))?
                ));
            }
            output.push('\n');
        }
        if source.text.trim().is_empty() {
            output.push_str("- No rendered source body was present.\n");
        }
    }
    Ok(output)
}

fn read_focus_area_sources(
    path: &Path,
    clock: &dyn Clock,
) -> Result<(Vec<FocusAreaSource>, Option<Vec<u8>>), AppError> {
    let catalog_path = path
        .parent()
        .ok_or_else(|| invalid("Focus-area directory has no publication parent"))?
        .join("catalog.json");
    let catalog_bytes = read_bytes(&catalog_path, clock)?;
    let catalog = catalog_bytes
        .as_deref()
        .map(FocusAreaCatalog::parse)
        .transpose()?;
    let mut result = Vec::new();
    for entry in fs::read_dir(path).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        if entry.file_type().map_err(io_error)?.is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("md"))
        {
            let file_name = entry.file_name();
            let bytes = required_bytes(&entry.path(), clock)?;
            let text = decode_text(&bytes)?;
            if text.trim().is_empty() {
                return Err(invalid("Focus area is empty"));
            }
            let path = entry.path();
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(|stem| stem.strip_prefix("focus-").unwrap_or(stem))
                .ok_or_else(|| invalid("Invalid focus-area filename"))?
                .to_owned();
            let (id, title, applicability, catalog_backed) = if let Some(catalog) = &catalog {
                let area = catalog_area(catalog, &id)?;
                (
                    area.id.clone(),
                    area.title.clone(),
                    serde_json::to_value(&area.applicability)?,
                    true,
                )
            } else {
                (
                    id,
                    text.lines()
                        .find_map(|line| line.strip_prefix("# "))
                        .map_or("Untitled focus area", str::trim)
                        .to_owned(),
                    json!([{
                        "sectionId": "standalone",
                        "alternativeChain": [],
                        "necessaryPathScope": null,
                        "uncertainties": []
                    }]),
                    false,
                )
            };
            result.push(FocusAreaSource {
                file_name,
                bytes,
                text,
                snapshot_path: PathBuf::new(),
                id,
                title,
                applicability,
                catalog_backed,
            });
        }
    }
    Ok((result, catalog_bytes))
}

fn receipt(
    group_id: &str,
    path: &Path,
    decision: &Value,
    already_recorded: bool,
) -> Result<RecordDecisionReceipt, AppError> {
    let relevant_count = array(decision.get("decisions"), "decisions")?
        .iter()
        .filter(|decision| decision["relevant"] == true)
        .count();
    Ok(RecordDecisionReceipt {
        group_id: group_id.to_owned(),
        decision_path: path_text(path)?.to_owned(),
        relevant_count,
        excluded_count: array(decision.get("decisions"), "decisions")?
            .len()
            .saturating_sub(relevant_count),
        inspected_file_contents: decision["inspectedFileContents"] == true,
        already_recorded,
        diagnostics_error: None,
    })
}

fn find_group<'a>(manifest: &'a Value, group_id: &str) -> Result<&'a Value, AppError> {
    array(manifest.get("groups"), "groups")?
        .iter()
        .find(|group| group["groupId"] == group_id)
        .ok_or_else(|| invalid("Unknown filter group"))
}

fn focus_index(manifest: &Value, focus_area_id: &str) -> Result<usize, AppError> {
    array(manifest.get("focusAreas"), "focusAreas")?
        .iter()
        .position(|focus| focus["focusAreaId"] == focus_area_id)
        .ok_or_else(|| invalid("Unknown focus area"))
}

fn sealed_groups(sealed: &Value) -> Result<&Vec<Value>, AppError> {
    array(sealed.get("groups"), "groups")
}

fn read_json(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let bytes = required_bytes(path, clock)?;
    parse_json(decode_text(&bytes)?.as_bytes())
}

fn write_new(path: &Path, value: &Value, clock: &dyn Clock) -> Result<(), AppError> {
    write_new_bytes(path, powershell_json(value)?.as_bytes(), clock)
}

fn write_new_bytes(path: &Path, bytes: &[u8], clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(path, clock)?;
    if transaction.read_bytes()?.is_some() {
        return Err(invalid("Filter destination already exists"));
    }
    transaction.write_bytes(bytes)
}

fn publish(transaction: &FileTransaction<'_>, value: &Value) -> Result<(), AppError> {
    transaction.write_bytes(powershell_json(value)?.as_bytes())
}

fn required_bytes(path: &Path, clock: &dyn Clock) -> Result<Vec<u8>, AppError> {
    read_bytes(path, clock)?.ok_or_else(|| invalid(format!("File not found: {}", path.display())))
}

fn array<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a Vec<Value>, AppError> {
    value
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(format!("Expected {name} array")))
}

trait JsonFields {
    fn json_get(&self, name: &str) -> Option<&Value>;
}

impl JsonFields for Value {
    fn json_get(&self, name: &str) -> Option<&Value> {
        self.get(name)
    }
}

impl JsonFields for Map<String, Value> {
    fn json_get(&self, name: &str) -> Option<&Value> {
        self.get(name)
    }
}

fn field<'a, T: JsonFields + ?Sized>(object: &'a T, name: &str) -> Result<&'a str, AppError> {
    let value = object
        .json_get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("Missing {name}")))?;
    if value.trim().is_empty() {
        return Err(invalid(format!("Blank {name}")));
    }
    Ok(value)
}

fn path_file_name(value: &str) -> Result<&str, AppError> {
    let path = Path::new(value);
    if path.file_name().and_then(|name| name.to_str()) != Some(value) || value.trim().is_empty() {
        return Err(invalid("Focus-area filename must be a file name"));
    }
    Ok(value)
}

fn path_text(path: &Path) -> Result<&str, AppError> {
    path.to_str().ok_or_else(|| invalid("Path is not Unicode"))
}

fn absolute(path: &Path) -> Result<PathBuf, AppError> {
    std::path::absolute(path).map_err(|error| {
        caused_by(ss_ai_runtime::ErrorKind::Io, "Cannot resolve path", error).into()
    })
}

fn io_error(error: std::io::Error) -> AppError {
    caused_by(
        ss_ai_runtime::ErrorKind::Io,
        "Review-filter I/O failed",
        error,
    )
    .into()
}

fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}

/// Source bytes retained while creating the immutable focus-area snapshots.
struct FocusAreaSource {
    file_name: std::ffi::OsString,
    bytes: Vec<u8>,
    text: String,
    snapshot_path: PathBuf,
    id: String,
    title: String,
    applicability: Value,
    catalog_backed: bool,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::{FocusAreaSource, render_catalog};

    #[test]
    fn published_string_uncertainty_reaches_filter_catalog() {
        let record = json!({
            "focusAreaId": "focus-rule",
            "title": "Rule",
            "fileName": "focus-rule.md",
            "focusAreaPath": "/publication/focus-areas/focus-rule.md",
            "applicability": [{
                "sectionId": "s1",
                "alternativeChain": [],
                "necessaryPathScope": null,
                "uncertainties": ["The inherited path scope remains uncertain."]
            }]
        });
        let source = FocusAreaSource {
            file_name: "focus-rule.md".into(),
            bytes: b"# Rule\n".to_vec(),
            text: "# Rule\n".into(),
            snapshot_path: PathBuf::from("/publication/focus-areas/focus-rule.md"),
            id: "rule".into(),
            title: "Rule".into(),
            applicability: record["applicability"].clone(),
            catalog_backed: true,
        };
        let rendered = render_catalog(&[record], &[source]).unwrap();
        assert!(
            rendered.contains("The inherited path scope remains uncertain."),
            "{rendered}"
        );
    }
}
