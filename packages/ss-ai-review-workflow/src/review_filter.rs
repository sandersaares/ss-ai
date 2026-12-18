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

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use serde_json::{Map, Value, json};
use ss_ai_review_context::{bytes_hash, complete_diagnostic, parse_capture_bytes, powershell_json};
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, NativeProcess, ResourceLock, caused_by, fail, read_bytes,
};

use crate::classification_shards;
use crate::focus_area_generation;
use crate::focus_area_map;
use crate::focus_area_source::decode_text;
use crate::review_work::{self, focus_path_for_lock, validate_inventory};
use crate::source_checkout::verify_source;
use crate::worker_input;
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
    /// Atomic publication target assigned by the manifest.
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
    let inventory = parse_json(&inventory_bytes)?;
    let groups_bytes = required_bytes(&groups_source, clock)?;
    let groups = parse_json(&groups_bytes)?;
    validate_inventory_and_groups(&inventory, &groups)?;
    validate_inventory_paths_within_source(&inventory, &groups, &repository_root)?;

    let mut focus_areas = read_focus_area_sources(&focus_snapshot, clock)?;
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
    for directory in ["focus-areas", "decisions"] {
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
            "focusAreaId": format!("focus-{:03}", index + 1),
            "title": focus_title(&focus.text),
            "fileName": file_name,
            "focusAreaPath": path_text(&destination)?
        }));
    }
    let catalog_path = output.join("focus-area-catalog.md");
    let catalog = render_catalog(&focus_records, &focus_areas)?;
    write_new_bytes(&catalog_path, catalog.as_bytes(), clock)?;

    let manifest_groups = groups
        .as_array()
        .ok_or_else(|| invalid("Groups must be an array"))?
        .iter()
        .enumerate()
        .map(|(index, group)| {
            let group_id = group
                .get("groupId")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("Invalid group ID"))?;
            let files = group
                .get("files")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("Invalid group files"))?;
            let decision_path = output
                .join("decisions")
                .join(format!("decision-{:04}.json", index + 1));
            Ok(json!({
                "groupId": group_id,
                "fileCount": files.len(),
                "files": files,
                "decisionPath": path_text(&decision_path)?
            }))
        })
        .collect::<Result<Vec<_>, AppError>>()?;

    let queue_path = output.join("group-queue.json");
    let queue_items: Vec<_> = manifest_groups
        .iter()
        .map(|group| {
            json!({
                "groupId": group["groupId"],
                "fileCount": group["fileCount"],
                "decisionPath": group["decisionPath"]
            })
        })
        .collect();
    write_new(
        &queue_path,
        &json!({
            "schemaVersion": 2,
            "kind": "filterGroups",
            "items": queue_items,
            "claimed": []
        }),
        clock,
    )?;
    let manifest_path = output.join("manifest.json");
    let sealed_path = output.join("sealed-decisions.json");
    let mut manifest = json!({
        "schemaVersion": 2,
        "repositoryRoot": path_text(&repository_root)?,
        "sourceGeneration": source.record().generation,
        "scopePath": path_text(&scope_path)?,
        "overviewPath": path_text(&overview_path)?,
        "includePreExisting": options.include_pre_existing,
        "repositoryInstructions": options.repository_instructions,
        "inventoryPath": path_text(&inventory_path)?,
        "fileGroupsPath": path_text(&groups_path)?,
        "focusAreaDirectory": path_text(&output.join("focus-areas"))?,
        "catalogPath": path_text(&catalog_path)?,
        "queuePath": path_text(&queue_path)?,
        "decisionsDirectory": path_text(&output.join("decisions"))?,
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
    validate_manifest_bindings(&manifest, clock)?;
    write_new(&manifest_path, &manifest, clock)?;
    drop(focus_lock);
    drop(preparation_lock);

    Ok(json!({
        "manifestPath": path_text(&manifest_path)?,
        "queuePath": path_text(&queue_path)?,
        "catalogPath": path_text(&catalog_path)?,
        "decisionsDirectory": path_text(&output.join("decisions"))?,
        "sealedDecisionsPath": path_text(&sealed_path)?,
        "groupCount": manifest["groups"].as_array().map_or(0, Vec::len),
        "focusAreaCount": manifest["focusAreas"].as_array().map_or(0, Vec::len),
        "fileCount": inventory.as_array().map_or(0, Vec::len)
    }))
}

/// Records a worker decision or performs an explicit pre-seal coordinator repair.
pub fn record_decision(
    manifest_path: &Path,
    decision_input_path: &Path,
    assignment_path: Option<&Path>,
    replace: bool,
    group_id: Option<&str>,
    clock: &dyn Clock,
) -> Result<RecordDecisionReceipt, AppError> {
    let manifest_path = absolute(manifest_path)?;
    let manifest = read_manifest(&manifest_path, clock)?;
    let (group_id, diagnostics_path) = match (replace, assignment_path, group_id) {
        (false, Some(path), None) => {
            let assignment = read_json(path, clock)?;
            validate_assignment(&assignment, &manifest_path, &manifest, clock)?;
            let diagnostics_path = assignment["diagnosticsPath"]
                .as_str()
                .ok_or_else(|| invalid("Assignment lacks diagnostics path"))?;
            worker_input::validate_attempt_diagnostics_path(
                Path::new(diagnostics_path),
                worker_input::AttemptDiagnosticsOwnership::Filter {
                    manifest: &manifest_path,
                    group_id: assignment["groupId"]
                        .as_str()
                        .ok_or_else(|| invalid("Assignment lacks group ID"))?,
                },
                clock,
            )?;
            (
                assignment["groupId"]
                    .as_str()
                    .ok_or_else(|| invalid("Assignment lacks group ID"))?
                    .to_owned(),
                Some(diagnostics_path.to_owned()),
            )
        }
        (true, None, Some(group_id)) => (group_id.to_owned(), None),
        _ => {
            return Err(invalid(
                "Worker recording requires an assignment; replacement requires a group ID",
            ));
        }
    };
    let group = find_group(&manifest, &group_id)?;
    let expected_decision_path = group
        .get("decisionPath")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Group lacks decision path"))?;
    let decision_input_path = absolute(decision_input_path)?;
    let decision_path = absolute(Path::new(expected_decision_path))?;

    let decision = read_json(&decision_input_path, clock)?;
    validate_decision(&decision, &manifest, &group_id)?;

    let sealed_path = PathBuf::from(field(&manifest, "sealedDecisionsPath")?);
    let _seal = ResourceLock::open_existing_parent(
        &seal_lock_path(&manifest)?,
        LockMode::Exclusive,
        clock,
    )?;
    if sealed_path.exists() {
        return Err(invalid("Filter decisions are sealed"));
    }
    let transaction = FileTransaction::open_existing_parent(&decision_path, clock)?;
    let existing_bytes = transaction.read_bytes()?;
    validate_manifest_bindings(&manifest, clock)?;
    if replace && existing_bytes.is_none() {
        return Err(invalid("Replacement requires an existing filter decision"));
    }
    if let Some(existing_bytes) = existing_bytes
        && !replace
    {
        let existing = parse_json(decode_text(&existing_bytes)?.as_bytes())?;
        validate_decision(&existing, &manifest, &group_id)?;
        if existing == decision {
            let mut result = receipt(&group_id, &decision_path, &decision, true)?;
            result.diagnostics_error = diagnostics_path.as_deref().and_then(|path| {
                complete_diagnostic(Path::new(path), clock)
                    .err()
                    .map(|error| error.to_string())
            });
            return Ok(result);
        }
        return Err(invalid(
            "A conflicting filter decision was already recorded",
        ));
    }
    publish(&transaction, &decision)?;
    let mut result = receipt(&group_id, &decision_path, &decision, false)?;
    result.diagnostics_error = diagnostics_path.as_deref().and_then(|path| {
        complete_diagnostic(Path::new(path), clock)
            .err()
            .map(|error| error.to_string())
    });
    Ok(result)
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
    let _seal = open_shared_seal_lock(&manifest, clock)?;
    let queue = read_json(Path::new(field(&manifest, "queuePath")?), clock)?;
    validate_filter_queue(&queue, true)?;
    let sealed_path = Path::new(field(&manifest, "sealedDecisionsPath")?);
    let sealed = match read_bytes(sealed_path, clock)? {
        Some(bytes) => {
            let sealed = parse_json(decode_text(&bytes)?.as_bytes())?;
            validate_sealed_against_recorded(&manifest, &sealed, clock)?;
            true
        }
        None => false,
    };
    let queued_ids: Vec<_> = array(queue.get("items"), "items")?
        .iter()
        .map(|item| field(item, "groupId").map(str::to_owned))
        .collect::<Result<_, _>>()?;
    let queued: HashSet<_> = queued_ids.iter().map(String::as_str).collect();
    let claims = array(queue.get("claimed"), "claimed")?;
    let claims: HashMap<_, _> = claims
        .iter()
        .filter_map(|claim| {
            claim
                .get("groupId")
                .and_then(Value::as_str)
                .map(|id| (id, claim))
        })
        .collect();
    let mut reported_queued_ids = Vec::new();
    let mut completed_ids = Vec::new();
    let mut incomplete = Vec::new();
    for group in array(manifest.get("groups"), "groups")? {
        let group_id = field(group, "groupId")?;
        if queued.contains(group_id) {
            reported_queued_ids.push(json!(group_id));
            continue;
        }
        let decision_path = Path::new(field(group, "decisionPath")?);
        let (complete, missing, error) = match read_json(decision_path, clock) {
            Ok(decision) => match validate_decision(&decision, &manifest, group_id) {
                Ok(()) => (true, false, None),
                Err(error) => (false, false, Some(error.to_string())),
            },
            Err(error) => {
                let missing = missing_file(&error);
                (false, missing, Some(error.to_string()))
            }
        };
        if complete {
            completed_ids.push(json!(group_id));
            continue;
        }
        let claim = claims.get(group_id).copied();
        let state = match (claim, missing) {
            (Some(_), true) => "missingDecision",
            (Some(_), _) => "invalidDecision",
            (None, _) => "unclaimedMissing",
        };
        incomplete.push(json!({
            "groupId": group_id,
            "attemptName": claim.and_then(|claim| claim.get("attemptName")).filter(|v| !v.is_null()),
            "claimedAtUtc": claim.and_then(|claim| claim.get("claimedAtUtc")).filter(|v| !v.is_null()),
            "state": state,
            "error": error,
        }));
    }
    for id in queued_ids {
        if !reported_queued_ids
            .iter()
            .any(|reported| reported == id.as_str())
        {
            reported_queued_ids.push(json!(id));
        }
    }
    let remaining: Vec<_> = reported_queued_ids
        .iter()
        .chain(incomplete.iter().map(|entry| &entry["groupId"]))
        .cloned()
        .collect();
    let completed: HashSet<_> = completed_ids
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    Ok(json!({
        "schemaVersion": 1,
        "phase": "filter",
        "manifestPath": path_text(&manifest_path)?,
        "sealed": sealed,
        "counts": {
            "total": array(manifest.get("groups"), "groups")?.len(),
            "queued": reported_queued_ids.len(),
            "completed": completed_ids.len(),
            "incomplete": incomplete.len()
        },
        "queuedGroupIds": reported_queued_ids,
        "completedGroupIds": completed_ids,
        "incompleteClaims": incomplete,
        "remainingIncompleteIds": remaining,
        "allComplete": reported_queued_ids.is_empty() && incomplete.is_empty(),
        "dispatchTelemetry": review_work::dispatch_telemetry(
            claims.values().copied().cloned().collect::<Vec<_>>().as_slice(),
            &["groupId"],
            &completed,
            clock,
        )?
    }))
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
    validate_sealed_against_recorded(&manifest, &sealed, clock)?;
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

/// Validates sealed decisions copied into another review-work transaction.
pub fn validate_sealed_copy(copied: &Value, clock: &dyn Clock) -> Result<(), AppError> {
    _ = clock;
    validate_sealed_common(copied)?;
    let focus_areas = array(copied.get("focusAreas"), "focusAreas")?;
    let mut focus_ids = HashSet::new();
    for focus in focus_areas {
        let focus = object(focus, &["focusAreaId", "fileName"])?;
        let id = field(focus, "focusAreaId")?;
        path_file_name(field(focus, "fileName")?)?;
        if !focus_ids.insert(id) {
            return Err(invalid("Copied sealed decisions repeat a focus area"));
        }
    }
    let mut group_ids = HashSet::new();
    for group in array(copied.get("groups"), "groups")? {
        let group = object(
            group,
            &["groupId", "files", "inspectedFileContents", "decisions"],
        )?;
        let id = field(group, "groupId")?;
        if !group_ids.insert(id) {
            return Err(invalid("Copied sealed decisions repeat a group"));
        }
        if group
            .get("inspectedFileContents")
            .and_then(Value::as_bool)
            .is_none()
        {
            return Err(invalid("Copied sealed inspection flag is invalid"));
        }
        validate_files(array(group.get("files"), "files")?)?;
        let mut decisions = HashSet::new();
        for decision in array(group.get("decisions"), "decisions")? {
            let decision = object(decision, &["focusAreaId", "relevant", "reason"])?;
            let focus_area_id = field(decision, "focusAreaId")?;
            if !focus_ids.contains(focus_area_id) || !decisions.insert(focus_area_id) {
                return Err(invalid("Copied sealed decision coverage is invalid"));
            }
            if decision.get("relevant").and_then(Value::as_bool).is_none()
                || field(decision, "reason")?.trim().is_empty()
            {
                return Err(invalid("Copied sealed decision payload is invalid"));
            }
        }
        if decisions != focus_ids {
            return Err(invalid("Copied sealed decision coverage is incomplete"));
        }
    }
    Ok(())
}

/// Reads one manifest after strict schema and snapshot validation.
pub fn read_manifest(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let manifest = read_json(path, clock)?;
    validate_manifest(&manifest)?;
    validate_manifest_bindings(&manifest, clock)?;
    Ok(manifest)
}

fn validate_complete(manifest: &Value, clock: &dyn Clock) -> Result<Value, AppError> {
    let mut errors = Vec::new();
    if let Err(error) = validate_manifest_bindings(manifest, clock) {
        errors.push(json!(error.to_string()));
    }
    let queue_path = Path::new(field(manifest, "queuePath")?);
    match read_json(queue_path, clock) {
        Ok(queue) => {
            if validate_filter_queue(&queue, false).is_err() {
                errors.push(json!("Filter group queue is not exhausted"));
            }
        }
        Err(error) => errors.push(json!(error.to_string())),
    }
    let focus_count = array(manifest.get("focusAreas"), "focusAreas")?.len();
    let groups = array(manifest.get("groups"), "groups")?;
    let mut missing = Vec::new();
    let mut selected = 0_usize;
    let mut excluded = 0_usize;
    let mut zero_match_groups = Vec::new();
    let mut zero_match_focus = vec![true; focus_count];
    for group in groups {
        let group_id = field(group, "groupId")?;
        let path = Path::new(field(group, "decisionPath")?);
        match read_json(path, clock) {
            Ok(decision) => match validate_decision(&decision, manifest, group_id) {
                Ok(()) => {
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
                Err(error) => errors.push(json!(format!("{group_id}: {error}"))),
            },
            Err(error) if missing_file(&error) => {
                missing.push(json!(group_id));
            }
            Err(error) => errors.push(json!(format!("{group_id}: {error}"))),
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

/// Applies the strict filter-queue schema and optional exhaustion gate.
fn validate_filter_queue(queue: &Value, allow_items: bool) -> Result<(), AppError> {
    let queue = object(queue, &["schemaVersion", "kind", "items", "claimed"])?;
    if queue.get("schemaVersion") != Some(&json!(2))
        || queue.get("kind") != Some(&json!("filterGroups"))
    {
        return Err(invalid("Invalid filter-group queue"));
    }
    let mut ids = HashSet::new();
    for item in array(queue.get("items"), "items")? {
        let item = object(item, &["groupId", "fileCount", "decisionPath"])?;
        let id = field(item, "groupId")?;
        if !valid_id(id)
            || !ids.insert(id)
            || item
                .get("fileCount")
                .and_then(Value::as_u64)
                .is_none_or(|count| count == 0)
        {
            return Err(invalid("Invalid filter-group queue item"));
        }
        absolute_string(item.get("decisionPath"), "decisionPath")?;
    }
    for claim in array(queue.get("claimed"), "claimed")? {
        let claim = object(
            claim,
            &[
                "groupId",
                "decisionPath",
                "attemptName",
                "attemptDirectory",
                "assignmentPath",
                "claimedAtUtc",
            ],
        )?;
        let id = field(claim, "groupId")?;
        if !valid_id(id) || !ids.insert(id) {
            return Err(invalid("Invalid or duplicate claimed filter group"));
        }
        absolute_string(claim.get("decisionPath"), "decisionPath")?;
        field(claim, "claimedAtUtc")?;
        match (
            claim.get("attemptName").is_some_and(Value::is_null),
            claim.get("attemptDirectory").is_some_and(Value::is_null),
            claim.get("assignmentPath").is_some_and(Value::is_null),
        ) {
            (true, true, true) => {}
            (false, false, false) => {
                let name = field(claim, "attemptName")?;
                let directory = absolute_string(claim.get("attemptDirectory"), "attemptDirectory")?;
                absolute_string(claim.get("assignmentPath"), "assignmentPath")?;
                let basename = Path::new(directory)
                    .file_name()
                    .and_then(|value| value.to_str())
                    .ok_or_else(|| invalid("Claimed attempt directory requires a name"))?;
                let expected = if basename == id || basename.starts_with(&format!("{id}-")) {
                    basename.to_owned()
                } else {
                    format!("{id}-{basename}")
                };
                if expected != name {
                    return Err(invalid(
                        "Claimed attempt name does not identify its filter group",
                    ));
                }
            }
            _ => {
                return Err(invalid(
                    "Claimed attempt fields must be all null or populated",
                ));
            }
        }
    }
    if !allow_items && !array(queue.get("items"), "items")?.is_empty() {
        return Err(invalid("Filter group queue is not exhausted"));
    }

    Ok(())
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
            let decision = read_json(Path::new(field(group, "decisionPath")?), clock)?;
            validate_decision(&decision, manifest, field(group, "groupId")?)?;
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
        "schemaVersion": 2,
        "focusAreas": focus_areas,
        "groups": groups
    }))
}

fn validate_sealed_report(
    manifest: &Value,
    sealed: &Value,
    digest: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    validate_sealed_against_recorded(manifest, sealed, clock)?;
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
    let manifest_object = object(
        manifest,
        &[
            "schemaVersion",
            "repositoryRoot",
            "sourceGeneration",
            "scopePath",
            "overviewPath",
            "includePreExisting",
            "repositoryInstructions",
            "inventoryPath",
            "fileGroupsPath",
            "focusAreaDirectory",
            "catalogPath",
            "queuePath",
            "decisionsDirectory",
            "sealedDecisionsPath",
            "historicalPullRequest",
            "preparation",
            "focusAreas",
            "groups",
        ],
    )?;
    if manifest_object.get("schemaVersion") != Some(&json!(2)) {
        return Err(invalid("Invalid review-filter schema version"));
    }
    for name in [
        "repositoryRoot",
        "scopePath",
        "overviewPath",
        "inventoryPath",
        "fileGroupsPath",
        "focusAreaDirectory",
        "catalogPath",
        "queuePath",
        "decisionsDirectory",
        "sealedDecisionsPath",
    ] {
        absolute_string(manifest_object.get(name), name)?;
    }
    if manifest_object
        .get("sourceGeneration")
        .and_then(Value::as_u64)
        .is_none_or(|generation| generation == 0)
    {
        return Err(invalid("Invalid filter source generation"));
    }
    if let Some(identity) = manifest_object.get("historicalPullRequest") {
        classification_shards::validate_persisted_pull_request(identity)?;
    }
    if manifest_object
        .get("includePreExisting")
        .and_then(Value::as_bool)
        .is_none()
        || manifest_object
            .get("repositoryInstructions")
            .and_then(Value::as_bool)
            .is_none()
    {
        return Err(invalid("Invalid filter authorization flags"));
    }
    let focus_areas = array(manifest_object.get("focusAreas"), "focusAreas")?;
    if focus_areas.is_empty() {
        return Err(invalid("Filter requires focus areas"));
    }
    let mut focus_ids = HashSet::new();
    for focus in focus_areas {
        let focus = object(
            focus,
            &["focusAreaId", "title", "fileName", "focusAreaPath"],
        )?;
        if !valid_id(field(focus, "focusAreaId")?)
            || !focus_ids.insert(field(focus, "focusAreaId")?)
        {
            return Err(invalid("Invalid or duplicate focus-area ID"));
        }
        nonblank(field(focus, "title").ok(), "title")?;
        path_file_name(field(focus, "fileName")?)?;
        absolute_string(focus.get("focusAreaPath"), "focusAreaPath")?;
    }
    let groups = array(manifest_object.get("groups"), "groups")?;
    if groups.is_empty() {
        return Err(invalid("Filter requires groups"));
    }
    let mut ids = HashSet::new();
    let mut decision_paths = HashSet::new();
    for group in groups {
        let group = object(group, &["groupId", "fileCount", "files", "decisionPath"])?;
        let id = field(group, "groupId")?;
        if !valid_id(id) || !ids.insert(id) {
            return Err(invalid("Invalid or duplicate filter group ID"));
        }
        let files = array(group.get("files"), "files")?;
        if files.is_empty()
            || group.get("fileCount").and_then(Value::as_u64) != usize_to_u64(files.len()).ok()
        {
            return Err(invalid("Invalid filter group file count"));
        }
        if !decision_paths.insert(absolute_string(group.get("decisionPath"), "decisionPath")?) {
            return Err(invalid("Duplicate filter decision path"));
        }
        validate_files(files)?;
    }
    Ok(())
}

fn validate_manifest_bindings(manifest: &Value, clock: &dyn Clock) -> Result<(), AppError> {
    let inventory = parse_json(&required_bytes(
        Path::new(field(manifest, "inventoryPath")?),
        clock,
    )?)?;
    let groups = parse_json(&required_bytes(
        Path::new(field(manifest, "fileGroupsPath")?),
        clock,
    )?)?;
    validate_inventory_and_groups(&inventory, &groups)?;
    let manifest_groups: Value = Value::Array(
        array(manifest.get("groups"), "groups")?
            .iter()
            .map(|group| {
                json!({
                    "groupId": group["groupId"],
                    "files": group["files"]
                })
            })
            .collect(),
    );
    if groups != manifest_groups {
        return Err(invalid("Review-filter group snapshot changed"));
    }
    required_bytes(Path::new(field(manifest, "catalogPath")?), clock)?;
    required_bytes(Path::new(field(manifest, "scopePath")?), clock)?;
    required_bytes(Path::new(field(manifest, "overviewPath")?), clock)?;
    for focus in array(manifest.get("focusAreas"), "focusAreas")? {
        required_bytes(Path::new(field(focus, "focusAreaPath")?), clock)?;
    }
    Ok(())
}

fn validate_decision(decision: &Value, manifest: &Value, group_id: &str) -> Result<(), AppError> {
    let decision = object(
        decision,
        &[
            "schemaVersion",
            "groupId",
            "inspectedFileContents",
            "decisions",
        ],
    )?;
    if decision.get("schemaVersion") != Some(&json!(2))
        || decision.get("groupId").and_then(Value::as_str) != Some(group_id)
        || decision
            .get("inspectedFileContents")
            .and_then(Value::as_bool)
            .is_none()
    {
        return Err(invalid("Invalid filter decision envelope"));
    }
    let expected: HashSet<_> = array(manifest.get("focusAreas"), "focusAreas")?
        .iter()
        .filter_map(|focus| focus["focusAreaId"].as_str())
        .collect();
    let mut actual = HashSet::new();
    for item in array(decision.get("decisions"), "decisions")? {
        let item = object(item, &["focusAreaId", "relevant", "reason"])?;
        let id = field(item, "focusAreaId")?;
        if !expected.contains(id) || !actual.insert(id) {
            return Err(invalid("Invalid or duplicate decision focus area"));
        }
        if item.get("relevant").and_then(Value::as_bool).is_none() {
            return Err(invalid("Decision relevance must be boolean"));
        }
        if field(item, "reason")?.trim().is_empty() {
            return Err(invalid("Decision reason is blank"));
        }
    }
    if actual != expected {
        return Err(invalid("Filter decision does not cover every focus area"));
    }
    Ok(())
}

fn validate_assignment(
    assignment: &Value,
    manifest_path: &Path,
    manifest: &Value,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let assignment = object(
        assignment,
        &[
            "schemaVersion",
            "phase",
            "resume",
            "sourceRoot",
            "sourceGeneration",
            "pinnedCommit",
            "diagnosticsPath",
            "contextPath",
            "groupId",
            "manifestPath",
            "documents",
        ],
    )?;
    if assignment.get("schemaVersion") != Some(&json!(worker_input::ASSIGNMENT_SCHEMA_VERSION))
        || assignment.get("phase").and_then(Value::as_str) != Some("filter")
        || assignment.get("resume") != Some(&json!(false))
        || assignment.get("sourceRoot").and_then(Value::as_str)
            != manifest.get("repositoryRoot").and_then(Value::as_str)
        || assignment.get("sourceGeneration").and_then(Value::as_u64)
            != manifest.get("sourceGeneration").and_then(Value::as_u64)
        || !assignment.contains_key("pinnedCommit")
        || assignment.get("groupId").and_then(Value::as_str).is_none()
        || assignment
            .get("documents")
            .and_then(Value::as_array)
            .is_none()
        || !assignment.contains_key("contextPath")
        || assignment
            .get("manifestPath")
            .and_then(Value::as_str)
            .map(Path::new)
            .map(absolute)
            .transpose()?
            .as_deref()
            != Some(manifest_path)
    {
        return Err(invalid("Assignment is not bound to a filter group"));
    }
    let documents = array(assignment.get("documents"), "documents")?;
    let mut expected_ids = HashSet::from([
        "prompt",
        "scope",
        "workflowData",
        "focusAreaCatalog",
        "overview",
    ]);
    if assignment
        .get("contextPath")
        .is_some_and(|value| !value.is_null())
    {
        expected_ids.insert("queryRecipe");
    }
    for document in documents {
        let document = object(
            document,
            &["id", "path", "sha256", "sizeBytes", "lineCount"],
        )?;
        let id = field(document, "id")?;
        if !expected_ids.remove(id) {
            return Err(invalid(
                "Assignment documents do not match the required filter roles",
            ));
        }
        let path = absolute_string(document.get("path"), "path")?;
        if !Path::new(&path).is_absolute()
            || Path::new(&path)
                .extension()
                .and_then(|extension| extension.to_str())
                != Some("md")
            || document
                .get("sha256")
                .and_then(Value::as_str)
                .is_none_or(|hash| {
                    hash.len() != 64
                        || !hash
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
                })
            || document
                .get("sizeBytes")
                .and_then(Value::as_u64)
                .is_none_or(|size| size == 0)
            || document
                .get("lineCount")
                .and_then(Value::as_u64)
                .is_none_or(|lines| lines == 0)
        {
            return Err(invalid(
                "Assignment document metadata is invalid or not Markdown",
            ));
        }
        let bytes = read_bytes(Path::new(&path), clock)?
            .ok_or_else(|| invalid(format!("Assignment document is missing: {id}")))?;
        let text = std::str::from_utf8(&bytes).map_err(|error| {
            invalid(format!("Assignment document '{id}' is not UTF-8: {error}"))
        })?;
        if bytes.is_empty()
            || text.trim().is_empty()
            || bytes_hash(&bytes) != field(document, "sha256")?
            || document["sizeBytes"].as_u64() != u64::try_from(bytes.len()).ok()
            || document["lineCount"].as_u64() != u64::try_from(markdown_line_count(text)).ok()
        {
            return Err(invalid(
                "Assignment document metadata does not match its readable Markdown",
            ));
        }
    }
    if !expected_ids.is_empty() {
        return Err(invalid(
            "Assignment documents do not match the required filter roles",
        ));
    }
    for (id, expected_path) in [
        ("scope", field(manifest, "scopePath")?),
        ("focusAreaCatalog", field(manifest, "catalogPath")?),
        ("overview", field(manifest, "overviewPath")?),
    ] {
        let matches: Vec<_> = documents
            .iter()
            .filter(|document| document.get("id").and_then(Value::as_str) == Some(id))
            .collect();
        if matches.len() != 1
            || matches[0].get("path").and_then(Value::as_str) != Some(expected_path)
        {
            return Err(invalid(
                "Assignment documents do not match the filter manifest",
            ));
        }
    }
    for id in ["prompt", "workflowData"] {
        if documents
            .iter()
            .filter(|document| document.get("id").and_then(Value::as_str) == Some(id))
            .count()
            != 1
        {
            return Err(invalid("Assignment lacks required filter documents"));
        }
    }
    Ok(())
}

/// Counts Markdown line endings with the worker reader's terminal-line rule.
fn markdown_line_count(text: &str) -> usize {
    let mut lines = 1;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\r' {
            if characters.peek() == Some(&'\n') {
                characters.next();
            }
            lines += 1;
        } else if character == '\n' {
            lines += 1;
        }
    }
    lines
}

fn validate_sealed(manifest: &Value, sealed: &Value) -> Result<(), AppError> {
    let sealed_object = object(sealed, &["schemaVersion", "focusAreas", "groups"])?;
    if sealed_object.get("schemaVersion") != Some(&json!(2)) {
        return Err(invalid("Invalid sealed filter schema"));
    }
    let expected_focus: HashSet<_> = array(manifest.get("focusAreas"), "focusAreas")?
        .iter()
        .map(|focus| (focus["focusAreaId"].as_str(), focus["fileName"].as_str()))
        .collect();
    let actual_focus_values = array(sealed_object.get("focusAreas"), "focusAreas")?;
    let actual_focus: HashSet<_> = actual_focus_values
        .iter()
        .map(|focus| {
            object(focus, &["focusAreaId", "fileName"]).map(|focus| {
                (
                    focus.get("focusAreaId").and_then(Value::as_str),
                    focus.get("fileName").and_then(Value::as_str),
                )
            })
        })
        .collect::<Result<_, _>>()?;
    if actual_focus_values.len() != expected_focus.len() || actual_focus != expected_focus {
        return Err(invalid("Sealed focus areas differ from the manifest"));
    }
    let expected_groups: HashMap<_, _> = array(manifest.get("groups"), "groups")?
        .iter()
        .map(|group| {
            Ok((
                field(group, "groupId")?,
                group
                    .get("files")
                    .ok_or_else(|| invalid("Group lacks files"))?,
            ))
        })
        .collect::<Result<_, AppError>>()?;
    let actual_groups = array(sealed_object.get("groups"), "groups")?;
    if actual_groups.len() != expected_groups.len() {
        return Err(invalid("Sealed filter groups differ from the manifest"));
    }
    let mut actual_ids = HashSet::new();
    for group in actual_groups {
        let group = object(
            group,
            &["groupId", "files", "inspectedFileContents", "decisions"],
        )?;
        let id = field(group, "groupId")?;
        if !actual_ids.insert(id) {
            return Err(invalid("Sealed filter groups are duplicated"));
        }
        if expected_groups.get(id).copied()
            != Some(
                group
                    .get("files")
                    .ok_or_else(|| invalid("Sealed group lacks files"))?,
            )
        {
            return Err(invalid("Sealed group membership changed"));
        }
        if group
            .get("inspectedFileContents")
            .and_then(Value::as_bool)
            .is_none()
        {
            return Err(invalid("Invalid sealed inspection flag"));
        }
        let synthetic = json!({
            "schemaVersion": 2,
            "groupId": id,
            "inspectedFileContents": group
                .get("inspectedFileContents")
                .ok_or_else(|| invalid("Sealed group lacks inspection flag"))?,
            "decisions": group
                .get("decisions")
                .ok_or_else(|| invalid("Sealed group lacks decisions"))?
        });
        validate_decision(&synthetic, manifest, id)?;
    }
    Ok(())
}

/// Verifies the sealed handoff against its authoritative recorded decisions.
fn validate_sealed_against_recorded(
    manifest: &Value,
    sealed: &Value,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    validate_sealed(manifest, sealed)?;
    let expected = consolidate(manifest, clock)?;
    if sealed != &expected {
        return Err(invalid(
            "Sealed decisions differ from recorded filter decisions",
        ));
    }
    Ok(())
}

fn validate_sealed_common(sealed: &Value) -> Result<(), AppError> {
    let object = object(sealed, &["schemaVersion", "focusAreas", "groups"])?;
    if object.get("schemaVersion") != Some(&json!(2)) {
        return Err(invalid("Invalid copied sealed decisions"));
    }
    if array(object.get("focusAreas"), "focusAreas")?.is_empty()
        || array(object.get("groups"), "groups")?.is_empty()
    {
        return Err(invalid("Copied sealed decisions are incomplete"));
    }
    Ok(())
}

fn validate_inventory_and_groups(inventory: &Value, groups: &Value) -> Result<(), AppError> {
    validate_inventory(inventory)?;
    let inventory = inventory
        .as_array()
        .ok_or_else(|| invalid("Inventory must be an array"))?;
    let groups = groups
        .as_array()
        .ok_or_else(|| invalid("Groups must be an array"))?;
    if groups.is_empty() {
        return Err(invalid("Groups must not be empty"));
    }
    let by_path: HashMap<_, _> = inventory
        .iter()
        .filter_map(|file| file["path"].as_str().map(|path| (path, file)))
        .collect();
    let mut covered = HashSet::new();
    let mut ids = HashSet::new();
    for group in groups {
        let id = field(group, "groupId")?;
        if !valid_id(id) || !ids.insert(id) {
            return Err(invalid("Invalid or duplicate group ID"));
        }
        let files = array(group.get("files"), "files")?;
        if files.is_empty() {
            return Err(invalid("Group must contain files"));
        }
        // These bounds preserve review-context space, matching review-work.
        // Ref: skills/ss-review/docs/design.md, "Review coverage".
        if files.len() > 20 {
            return Err(invalid("Invalid group file count"));
        }
        validate_files(files)?;
        let mut bytes = 0_u128;
        for file in files {
            let path = field(file, "path")?;
            if !covered.insert(path) || by_path.get(path).copied() != Some(file) {
                return Err(invalid("Group does not exactly partition inventory"));
            }
            bytes += u128::from(
                file.get("sizeBytes")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| invalid("Invalid inventory size"))?,
            );
        }
        // A single oversized file remains reviewable because it cannot be split.
        // Ref: skills/ss-review/docs/design.md, "Review coverage".
        if files.len() > 1 && bytes > 100_000 {
            return Err(invalid("Group exceeds byte limit"));
        }
    }
    if covered.len() != inventory.len() {
        return Err(invalid("Groups do not cover inventory"));
    }
    Ok(())
}

fn validate_files(files: &[Value]) -> Result<(), AppError> {
    for file in files {
        let file = object(file, &["path", "sizeBytes", "change"])?;
        absolute_string(file.get("path"), "path")?;
        if file.get("sizeBytes").and_then(Value::as_u64).is_none()
            || !matches!(
                file.get("change").and_then(Value::as_str),
                Some("new" | "modified" | "deleted")
            )
        {
            return Err(invalid("Invalid inventory file metadata"));
        }
    }
    Ok(())
}

/// Binds inventory and group paths to the verified immutable review source.
fn validate_inventory_paths_within_source(
    inventory: &Value,
    groups: &Value,
    source_root: &Path,
) -> Result<(), AppError> {
    let inventory = inventory
        .as_array()
        .ok_or_else(|| invalid("Inventory must be an array"))?;
    for file in inventory {
        validate_file_path_within_source(field(file, "path")?, source_root)?;
    }

    for group in groups
        .as_array()
        .ok_or_else(|| invalid("Groups must be an array"))?
    {
        for file in array(group.get("files"), "files")? {
            validate_file_path_within_source(field(file, "path")?, source_root)?;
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
fn resolve_missing_path(path: &Path) -> Result<PathBuf, AppError> {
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
        match focus_area_map::read_applicability(&source.text)? {
            Some(map) => {
                if let Some(category) = map
                    .get("categories")
                    .and_then(Value::as_array)
                    .and_then(|items| items.first())
                {
                    output.push_str(&format!("Category ID: `{}`\n\n", field(category, "id")?));
                }
                let headings = chapter_headings(&source.text, &map);
                for (chapter_index, chapter) in
                    array(map.get("chapters"), "chapters")?.iter().enumerate()
                {
                    let heading = headings
                        .get(chapter_index)
                        .and_then(Option::as_deref)
                        .or_else(|| chapter["id"].as_str())
                        .unwrap_or("Unidentified chapter");
                    output.push_str(&format!("### Chapter: {heading}\n\n"));
                    for (alternative_index, context) in
                        array(chapter.get("applicability"), "applicability")?
                            .iter()
                            .enumerate()
                    {
                        output.push_str(&format!(
                            "Applicability alternative {}:\n\n",
                            alternative_index + 1
                        ));
                        output.push_str(&format!(
                            "- Effective scope: {}\n",
                            field(context, "effectiveScope")?
                        ));
                        if let Some(scope) =
                            context.get("pathScope").filter(|value| !value.is_null())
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
                        let origins = array(context.get("origins"), "origins")?
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>();
                        if !origins.is_empty() {
                            output.push_str(&format!("- Origins: {}\n", origins.join("; ")));
                        }
                        let uncertainties = array(context.get("uncertainties"), "uncertainties")?;
                        if !uncertainties.is_empty() {
                            for uncertainty in uncertainties {
                                output.push_str(&format!(
                                    "- Uncertainty: {}\n",
                                    field(uncertainty, "reason")?
                                ));
                            }
                        }
                        output.push('\n');
                    }
                }
            }
            None => {
                for heading in markdown_headings(&source.text) {
                    output.push_str(&format!("- {heading}\n"));
                }
                output.push_str(
                    "\nEffective scope: No explicit restriction; inspect the snapshotted focus-area file if needed and interpret the guideline in context.\n\n\
                     Path criteria: None (semantic / unrestricted)\n",
                );
            }
        }
    }
    Ok(output)
}

fn chapter_headings(text: &str, map: &Value) -> Vec<Option<String>> {
    let category_titles: HashSet<_> = map
        .get("categories")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|category| category.get("title").and_then(Value::as_str))
        .collect();
    let mut current = None;
    let mut last_heading = None;
    let mut chapter_open = false;
    let mut chapter_heading_level: Option<usize> = None;
    let mut document_chapter_heading_level: Option<usize> = None;
    let mut chapter_body_started = false;
    let mut headings = Vec::new();
    let lines: Vec<_> = text.lines().collect();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
        if (1..=6).contains(&hashes)
            && line
                .as_bytes()
                .get(hashes)
                .is_some_and(|byte| matches!(byte, b' ' | b'\t'))
        {
            let heading = line
                .get(hashes..)
                .expect("The counted ASCII heading prefix ends at a character boundary")
                .trim()
                .to_owned();
            if !category_titles.contains(heading.as_str()) {
                // Rendered focus areas use level-one and level-two headings as
                // legacy chapter headings. Once an open chapter's body starts,
                // a deeper heading remains content instead of crossing the
                // metadata boundary into the next chapter's title.
                let is_subheading = chapter_open
                    && chapter_body_started
                    && hashes
                        > chapter_heading_level
                            .or(document_chapter_heading_level)
                            .unwrap_or(2)
                            .max(2);
                if !is_subheading {
                    last_heading = Some(heading.clone());
                    current = Some((heading, hashes));
                }
            }
            index += 1;
            continue;
        }
        if let Some(level) = lines
            .get(index + 1)
            .and_then(|line| setext_heading_level(line))
            && !line.trim().is_empty()
        {
            let heading = line.trim().to_owned();
            if !category_titles.contains(heading.as_str()) {
                let is_subheading = chapter_open
                    && chapter_body_started
                    && level
                        > chapter_heading_level
                            .or(document_chapter_heading_level)
                            .unwrap_or(2)
                            .max(2);
                if !is_subheading {
                    last_heading = Some(heading.clone());
                    current = Some((heading, level));
                }
            }
            index += 2;
            continue;
        }
        if line == "<!-- ss-review scope metadata -->" {
            // Generated focus areas put each chapter heading immediately before
            // its metadata marker. The first-chapter fallback preserves older
            // rendered inputs whose marker followed chapter prose.
            let selected = current.take().or_else(|| {
                headings
                    .is_empty()
                    .then(|| last_heading.clone().map(|heading| (heading, 1)))
                    .flatten()
            });
            chapter_heading_level = selected.as_ref().map(|(_, level)| *level);
            if let Some(level) = chapter_heading_level {
                document_chapter_heading_level = Some(level);
            }
            chapter_open = true;
            chapter_body_started = false;
            headings.push(selected.map(|(heading, _)| heading));
            last_heading = None;
        } else if line == "<!-- end ss-review scope metadata -->" {
            current = None;
            last_heading = None;
            chapter_body_started = true;
        } else if !line.trim().is_empty() {
            // Body text breaks immediate heading adjacency. A subheading in
            // the preceding chapter therefore cannot label a headingless
            // chapter whose metadata follows that body.
            current = None;
            if chapter_open {
                chapter_body_started = true;
            }
        }
        index += 1;
    }
    headings
}

/// Identifies the level encoded by a Markdown Setext heading underline.
fn setext_heading_level(line: &str) -> Option<usize> {
    let line = line.trim_matches([' ', '\t']);
    if line.is_empty() {
        return None;
    }
    if line.bytes().all(|byte| byte == b'=') {
        Some(1)
    } else if line.bytes().all(|byte| byte == b'-') {
        Some(2)
    } else {
        None
    }
}

fn markdown_headings(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            line.strip_prefix("## ")
                .or_else(|| line.strip_prefix("### "))
                .map(|heading| heading.trim().to_owned())
        })
        .collect()
}

fn focus_title(text: &str) -> String {
    text.lines()
        .find_map(|line| line.strip_prefix("# "))
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or("Untitled focus area")
        .to_owned()
}

fn read_focus_area_sources(
    path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<FocusAreaSource>, AppError> {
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
            result.push(FocusAreaSource {
                file_name,
                bytes,
                text,
                snapshot_path: PathBuf::new(),
            });
        }
    }
    Ok(result)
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

fn object<'a>(value: &'a Value, allowed: &[&str]) -> Result<&'a Map<String, Value>, AppError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("Expected an object"))?;
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid("Unexpected filter record property"));
    }
    Ok(object)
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

fn nonblank(value: Option<&str>, name: &str) -> Result<(), AppError> {
    if value.is_none_or(str::is_empty) {
        return Err(invalid(format!("Missing {name}")));
    }
    Ok(())
}

fn absolute_string<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a str, AppError> {
    let value = field_from_value(value, name)?;
    if !Path::new(value).is_absolute() {
        return Err(invalid(format!("Expected absolute {name}, got '{value}'")));
    }
    Ok(value)
}

fn field_from_value<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a str, AppError> {
    value
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid(format!("Invalid {name}")))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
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

fn missing_file(error: &AppError) -> bool {
    error.to_string().contains("File not found:")
}

fn usize_to_u64(value: usize) -> Result<u64, AppError> {
    u64::try_from(value).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Collection length is too large",
            error,
        )
        .into()
    })
}

/// Source bytes retained while creating the immutable focus-area snapshots.
struct FocusAreaSource {
    file_name: std::ffi::OsString,
    bytes: Vec<u8>,
    text: String,
    snapshot_path: PathBuf,
}
