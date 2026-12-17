//! Immutable Phase 5 classification shard transactions.

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind as IoErrorKind;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::{bytes_hash, parse_capture_bytes};
use ss_ai_runtime::{Clock, FileTransaction, NativeProcess, caused_by, fail, read_bytes};
use url::Url;

use crate::audit::{classification_eligibility, read_journal};
use crate::dispatch_ledger;
use crate::findings::parse_artifact_bytes;
use crate::review_work;
use crate::source_checkout::{ReviewSourceRecord, SourceCheckoutKind, verify_source};
use crate::workflow_plan::{DecisionValue, Plan, PlanItem};

/// Binds one immutable input to its exact bytes.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InputDigest {
    /// Canonical input path retained for commit-time verification.
    pub(crate) path: String,
    /// SHA-256 digest of the exact bytes parsed during preparation.
    pub(crate) sha256: String,
}

/// Records all immutable review inputs consumed by classification.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClassificationInputs {
    /// Consolidated finding artifact.
    pub(crate) artifact: InputDigest,
    /// Immutable Phase 2 review-work manifest.
    pub(crate) review_work_manifest: InputDigest,
    /// Historical scope selected by the Phase 2 review-work manifest.
    pub(crate) historical_scope: InputDigest,
    /// Active Phase 5 scope snapshot.
    pub(crate) scope: InputDigest,
    /// Optional pull-request capture.
    #[serde(deserialize_with = "deserialize_optional_input_digest")]
    pub(crate) context: Option<InputDigest>,
    /// Deduplicated focus-area snapshots in manifest order.
    pub(crate) focus_areas: Vec<InputDigest>,
}

/// Binds a classification pass to the active review source generation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClassificationSourceBinding {
    /// Checkout kind that produced the immutable source.
    pub(crate) kind: SourceCheckoutKind,
    /// Canonical source directory authorized for review reads.
    pub(crate) source_root: String,
    /// Source authority generation retained through preparation.
    pub(crate) source_generation: u64,
    /// Exact commit retained by a pinned source.
    pub(crate) pinned_commit: Option<String>,
}

/// Describes one prepared classification work item.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClassificationShard {
    /// Stable identifier within the pass.
    pub(crate) shard_id: String,
    /// Findings assigned to this shard.
    pub(crate) finding_ids: Vec<String>,
    /// Pretty-printed payload size in bytes.
    pub(crate) byte_size: usize,
    /// Longest pretty-printed line in bytes.
    pub(crate) max_line_bytes: usize,
    /// Digest of the exact payload bytes.
    pub(crate) sha256: String,
    /// Whether one over-budget finding had to be emitted alone.
    pub(crate) oversized_singleton: bool,
    /// Immutable shard input path.
    pub(crate) shard_input_path: String,
    /// Single validated destination accepted from the worker.
    pub(crate) staging_decision_path: String,
}

/// Binds a pass to every input, partition, and destination used by its workers.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClassificationShardManifest {
    /// Closed manifest schema version.
    pub(crate) schema_version: u64,
    /// Fresh pass reserved by preparation.
    pub(crate) pass_id: String,
    /// Active-pass record that retires this pass when replaced.
    pub(crate) active_pass_path: String,
    /// Decision journal selected for this pass.
    pub(crate) decisions_path: String,
    /// Canonical session directory that owns the active source authority.
    pub(crate) session_state: String,
    /// Verified source authority retained by this pass.
    pub(crate) source: ClassificationSourceBinding,
    /// Immutable inputs and their exact-byte digests.
    pub(crate) inputs: ClassificationInputs,
    /// Unique reviewed focus-area paths in manifest order.
    pub(crate) used_focus_area_paths: Vec<String>,
    /// Item-count limit applied during preparation.
    pub(crate) max_items: usize,
    /// Serialized-byte target applied during preparation.
    pub(crate) max_bytes: usize,
    /// Whether no findings remain eligible for policy classification.
    pub(crate) is_complete: bool,
    /// Count of findings that still require policy classification.
    pub(crate) remaining_count: usize,
    /// Findings that still require policy classification or manual audit.
    pub(crate) audit_finding_ids: Vec<String>,
    /// Prepared work items.
    pub(crate) shards: Vec<ClassificationShard>,
}

/// Publishes the currently authorized classification pass.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ClassificationActivePass {
    /// Closed active-pass schema version.
    pub(crate) schema_version: u64,
    /// Numeric component used to reserve the next interrupted-safe directory.
    pub(crate) pass_number: u64,
    /// Human-readable pass identifier.
    pub(crate) pass_id: String,
    /// Canonical manifest location for the active pass.
    pub(crate) manifest_path: String,
    /// Digest of the complete manifest bytes.
    pub(crate) manifest_sha256: String,
    /// Canonical journal location selected by the pass.
    pub(crate) decisions_path: String,
}

/// Selects one prepared shard for plan or journal validation.
pub(crate) struct ShardBinding<'a> {
    /// Manifest retained across plan and commit validation.
    pub(crate) manifest_path: &'a Path,
    /// Shard assigned to the caller.
    pub(crate) shard_id: &'a str,
    /// Whether the worker may intentionally omit eligible findings.
    pub(crate) allow_partial_subset: bool,
}

/// Creates and atomically activates a fresh classification pass.
///
/// # Errors
///
/// Rejects malformed inputs, path aliasing, and filesystem transaction failures.
#[expect(
    clippy::too_many_arguments,
    reason = "The command accepts each independently bound review input"
)]
pub fn prepare(
    session_state: &Path,
    artifact_path: &Path,
    decisions_path: &Path,
    manifest_path: &Path,
    scope_path: &Path,
    context_path: Option<&Path>,
    output_directory: &Path,
    max_items: NonZeroUsize,
    max_bytes: NonZeroUsize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if !session_state.is_absolute() {
        return Err(invalid("Classification session state must be absolute"));
    }
    if !decisions_path.is_absolute() {
        return Err(invalid("Classification decision journal must be absolute"));
    }
    if !output_directory.is_absolute() {
        return Err(invalid("Classification output directory must be absolute"));
    }
    let canonical_session = normalized_path(session_state)?;
    // The source lock remains shared through active-pass publication, preventing
    // refresh or cleanup from changing the authority validated below.
    let source = verify_source(
        session_state,
        None,
        None,
        &NativeProcess::new(session_state),
        clock,
    )?;
    fs::create_dir_all(output_directory).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create classification output directory",
            error,
        )
    })?;
    let output_directory = crate::audit::resolve_write_path(output_directory)?;
    let active_path = crate::audit::resolve_write_path(&output_directory.join("active-pass.json"))?;
    let artifact_bytes = read_required_bytes(artifact_path, clock)?;
    let artifact = parse_artifact_bytes(&artifact_bytes, artifact_path)?;
    if artifact.get("kind").and_then(Value::as_str) != Some("consolidated") {
        return Err(invalid("Audit requires a consolidated artifact"));
    }

    let scope_bytes = read_required_bytes(scope_path, clock)?;
    if scope_bytes.is_empty() {
        return Err(invalid("Classification scope is empty"));
    }
    let review_manifest_bytes = read_required_bytes(manifest_path, clock)?;
    let review_manifest =
        review_work::parse_manifest_bytes(manifest_path, &review_manifest_bytes, clock)?;
    let historical_scope_path = Path::new(
        review_manifest
            .as_value()
            .get("scopePath")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Review manifest has no scope path"))?,
    );
    let historical_scope_bytes = read_required_bytes(historical_scope_path, clock)?;
    let focus_area_paths = used_focus_area_paths(review_manifest.as_value())?;
    let capture = context_path
        .map(|path| {
            let bytes = read_required_bytes(path, clock)?;
            Ok::<_, AppError>((digest(path, &bytes)?, parse_capture_bytes(&bytes)?))
        })
        .transpose()?;
    let context = capture.as_ref().map(|(digest, _)| digest.clone());
    validate_classification_scope_and_source(
        scope_path,
        &scope_bytes,
        historical_scope_path,
        &historical_scope_bytes,
        review_manifest.as_value(),
        capture.as_ref().map(|(_, capture)| capture),
        source.record(),
    )?;

    let mut focus_areas = Vec::new();
    let mut used_focus_area_paths = Vec::new();
    for path in &focus_area_paths {
        let bytes = read_required_bytes(path, clock)?;
        if bytes.is_empty() {
            return Err(invalid(format!(
                "Focus-area snapshot is empty: {}",
                path.display()
            )));
        }
        let bound = digest(path, &bytes)?;
        used_focus_area_paths.push(bound.path.clone());
        focus_areas.push(bound);
    }

    let inputs_to_check: Vec<&Path> = [artifact_path, decisions_path, manifest_path, scope_path]
        .into_iter()
        .chain(std::iter::once(historical_scope_path))
        .chain(context_path)
        .chain(focus_area_paths.iter().map(PathBuf::as_path))
        .collect();
    // The active-pass transaction starts only after immutable-input validation,
    // so invalid preparation never waits on or mutates active-pass state.
    let transaction = FileTransaction::open(&active_path, clock)?;
    // Eligibility must be observed while holding the active-pass transaction;
    // otherwise a concurrent decision commit can publish new journal state
    // after preparation computes an obsolete partition.
    let journal = read_journal(decisions_path, clock)?;
    let eligibility = classification_eligibility(&artifact, &journal)?;
    let shard_inputs = eligibility.eligible_findings;
    let partitions = partition_findings(&shard_inputs, max_items.get(), max_bytes.get());
    let previous = transaction
        .read_bytes()?
        .map(|bytes| parse_active_pass(&bytes))
        .transpose()?;
    if let Some(previous) = &previous {
        let previous_manifest = Path::new(&previous.manifest_path);
        let ledger = dispatch_ledger::open_reconciled(
            dispatch_ledger::DispatchPool::ClassificationShards,
            previous_manifest,
            &[],
            clock,
        )?;
        if ledger.attempts.iter().any(|attempt| {
            attempt.pass_id.as_deref() == Some(previous.pass_id.as_str())
                && attempt.state.occupies_slot()
        }) {
            return Err(invalid(
                "Cannot retire a classification pass with active or uncertain attempts",
            ));
        }
    }
    let next_number = previous
        .as_ref()
        .map_or(1, |pass| pass.pass_number.saturating_add(1));
    let (pass_number, pass_id, pass_directory) = reserve_validated_pass_directory(
        &output_directory,
        next_number,
        partitions.len(),
        &active_path,
        &inputs_to_check,
    )?;
    let pass_manifest_path = pass_directory.join("manifest.json");
    let publication = (|| -> Result<Value, AppError> {
        let staged_directory = pass_directory.join("staged");
        fs::create_dir_all(&staged_directory).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot create classification staging directory",
                error,
            )
        })?;

        let mut shards = Vec::with_capacity(partitions.len());
        for (index, partition) in partitions.into_iter().enumerate() {
            let shard_id = format!("shard-{:03}", index.saturating_add(1));
            let shard_input = pass_directory.join(format!("{shard_id}.json"));
            let staging_decision = staged_directory.join(format!("{shard_id}-decisions.json"));
            let envelope = json!({
                "schemaVersion": 1,
                "shardId": shard_id,
                "findingIds": &partition.finding_ids,
                "findings": &partition.findings
            });
            let bytes = serde_json::to_vec_pretty(&envelope)?;
            let shard_input = crate::audit::resolve_write_path(&shard_input)?;
            let transaction = FileTransaction::open(&shard_input, clock)?;
            transaction.write_bytes(&bytes)?;
            shards.push(ClassificationShard {
                shard_id,
                finding_ids: partition.finding_ids,
                byte_size: bytes.len(),
                max_line_bytes: max_line_bytes(&bytes),
                sha256: bytes_hash(&bytes),
                oversized_singleton: partition.oversized_singleton,
                shard_input_path: path_text(&shard_input)?.to_owned(),
                staging_decision_path: path_text(&staging_decision)?.to_owned(),
            });
        }
        let inputs = ClassificationInputs {
            artifact: digest(artifact_path, &artifact_bytes)?,
            review_work_manifest: digest(manifest_path, &review_manifest_bytes)?,
            historical_scope: digest(historical_scope_path, &historical_scope_bytes)?,
            scope: digest(scope_path, &scope_bytes)?,
            context,
            focus_areas,
        };
        let manifest = ClassificationShardManifest {
            schema_version: 2,
            pass_id: pass_id.clone(),
            active_pass_path: path_text(&active_path)?.to_owned(),
            decisions_path: path_text(decisions_path)?.to_owned(),
            session_state: path_text(&canonical_session)?.to_owned(),
            source: ClassificationSourceBinding {
                kind: source.kind,
                source_root: source.source_root.clone(),
                source_generation: source.generation,
                pinned_commit: source.pinned_commit.clone(),
            },
            inputs,
            used_focus_area_paths,
            max_items: max_items.get(),
            max_bytes: max_bytes.get(),
            is_complete: eligibility.remaining_count == 0,
            remaining_count: eligibility.remaining_count,
            audit_finding_ids: eligibility.audit_finding_ids,
            shards,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        let manifest_sha256 = bytes_hash(&manifest_bytes);
        let pass_manifest_path = crate::audit::resolve_write_path(&pass_manifest_path)?;
        FileTransaction::open(&pass_manifest_path, clock)?.write_bytes(&manifest_bytes)?;
        let active = ClassificationActivePass {
            schema_version: 1,
            pass_number,
            pass_id: pass_id.clone(),
            manifest_path: path_text(&pass_manifest_path)?.to_owned(),
            manifest_sha256,
            decisions_path: manifest.decisions_path.clone(),
        };
        if previous.is_none() {
            // The first pass cannot publish active-pass before its ledger:
            // strict reconciliation must reject any active pass without the
            // initialization record. Later passes retain the opposite order
            // because reconciliation can reactivate their cumulative ledger.
            dispatch_ledger::initialize_classification_before_activation(
                &pass_manifest_path,
                &pass_id,
                None,
                clock,
            )?;
        }
        transaction.write_bytes(&serde_json::to_vec_pretty(&active)?)?;
        Ok(serde_json::to_value(manifest)?)
    })();
    if publication.is_err() {
        fs::remove_dir_all(&pass_directory).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot remove failed classification pass",
                error,
            )
        })?;
    }
    let result = publication?;
    if previous.is_some() {
        dispatch_ledger::activate_classification_pass(&pass_manifest_path, &pass_id, None, clock)?;
    }
    Ok(result)
}

/// Validates one plan against the manifest-selected shard.
pub(crate) fn validate_plan(
    plan: &Plan,
    destination: &Path,
    binding: &ShardBinding<'_>,
    clock: &dyn Clock,
) -> Result<ClassificationShardManifest, AppError> {
    let (manifest, shard) = read_binding(binding, clock)?;
    if normalized_path(destination)? != normalized_path(Path::new(&shard.staging_decision_path))? {
        return Err(invalid(
            "Plan destination does not match shard staging path",
        ));
    }
    validate_plan_items(plan, &shard, binding.allow_partial_subset)?;
    Ok(manifest)
}

/// Reads and validates a manifest and selected shard without mutating state.
pub(crate) fn read_binding(
    binding: &ShardBinding<'_>,
    clock: &dyn Clock,
) -> Result<(ClassificationShardManifest, ClassificationShard), AppError> {
    let bytes = read_required_bytes(binding.manifest_path, clock)?;
    let manifest = parse_manifest(&bytes)?;
    let shard = select_shard(&manifest, binding.shard_id)?;
    Ok((manifest, shard))
}

/// Selects one manifest entry without rereading the immutable file.
pub(crate) fn select_shard(
    manifest: &ClassificationShardManifest,
    shard_id: &str,
) -> Result<ClassificationShard, AppError> {
    manifest
        .shards
        .iter()
        .find(|shard| shard.shard_id == shard_id)
        .cloned()
        .ok_or_else(|| invalid(format!("Unknown shard '{shard_id}'")))
}

/// Reads the exact manifest bytes and validates its closed schema.
pub(crate) fn read_manifest_bytes(
    path: &Path,
    clock: &dyn Clock,
) -> Result<(ClassificationShardManifest, Vec<u8>), AppError> {
    let bytes = read_required_bytes(path, clock)?;
    let manifest = parse_manifest(&bytes)?;
    Ok((manifest, bytes))
}

/// Reads the active pass manifest and verifies its source binding.
///
/// Preparation uses this before selecting unstarted shards.
pub(crate) fn read_active_manifest(
    path: &Path,
    source: &ReviewSourceRecord,
    clock: &dyn Clock,
) -> Result<ClassificationShardManifest, AppError> {
    let (_, manifest) = open_active_manifest(path, source, clock)?;
    Ok(manifest)
}

/// Retains the active-pass transaction while validating its selected manifest.
///
/// The returned transaction orders pass selection before any dispatch-ledger
/// transaction acquired by the caller.
pub(crate) fn open_active_manifest<'a>(
    path: &Path,
    source: &ReviewSourceRecord,
    clock: &'a dyn Clock,
) -> Result<(FileTransaction<'a>, ClassificationShardManifest), AppError> {
    let (manifest, bytes) = read_manifest_bytes(path, clock)?;
    validate_source_binding(&manifest.source, source)?;
    let active_path = expected_active_pass_path(&manifest, path)?;
    let transaction = FileTransaction::open_existing_parent(&active_path, clock)?;
    let active = parse_active_pass(
        &transaction
            .read_bytes()?
            .ok_or_else(|| invalid("Classification active pass is missing"))?,
    )?;
    if active.pass_id != manifest.pass_id
        || normalized_path(Path::new(&active.manifest_path))? != normalized_path(path)?
        || active.manifest_sha256 != bytes_hash(&bytes)
    {
        return Err(invalid("Classification manifest is not the active pass"));
    }
    Ok((transaction, manifest))
}

/// Reports current Phase 5 eligibility independently from worker file presence.
///
/// # Errors
///
/// Returns an error for stale authority, malformed findings, or journal failure.
pub fn pass_status(shard_manifest_path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let (manifest, _) = read_manifest_bytes(shard_manifest_path, clock)?;
    let source = verify_source(
        Path::new(&manifest.session_state),
        manifest.source.pinned_commit.as_deref(),
        Some(manifest.source.source_generation),
        &NativeProcess::new(Path::new(&manifest.session_state)),
        clock,
    )?;
    let manifest = read_active_manifest(shard_manifest_path, source.record(), clock)?;
    let artifact_bytes = read_required_bytes(Path::new(&manifest.inputs.artifact.path), clock)?;
    let artifact =
        parse_artifact_bytes(&artifact_bytes, Path::new(&manifest.inputs.artifact.path))?;
    let journal = read_journal(Path::new(&manifest.decisions_path), clock)?;
    let eligibility = classification_eligibility(&artifact, &journal)?;
    Ok(json!({
        "passId": manifest.pass_id,
        "shardCount": manifest.shards.len(),
        "isComplete": eligibility.remaining_count == 0,
        "remainingCount": eligibility.remaining_count,
        "needsAuditCount": eligibility.audit_finding_ids.len(),
        "decisionsPath": manifest.decisions_path,
        "manifestIsComplete": manifest.is_complete
    }))
}

/// Resolves one active shard bound to an immutable review scope.
///
/// Assignment preparation uses this stricter boundary so a worker cannot be
/// created from a retired pass or from a shard belonging to another manifest.
#[expect(
    clippy::too_many_arguments,
    reason = "Assignment verification independently binds every required authority path"
)]
pub(crate) fn resolve_shard_for_assignment(
    shard_manifest_path: &Path,
    shard_id: &str,
    review_work_manifest_path: &Path,
    scope_path: &Path,
    context_path: Option<&Path>,
    session_state: &Path,
    source: &ReviewSourceRecord,
    clock: &dyn Clock,
) -> Result<(PathBuf, ClassificationShard), AppError> {
    let (manifest, bytes) = read_manifest_bytes(shard_manifest_path, clock)?;
    let shard = select_shard(&manifest, shard_id)?;
    if normalized_path(Path::new(&manifest.inputs.review_work_manifest.path))?
        != normalized_path(review_work_manifest_path)?
    {
        return Err(invalid(
            "Shard manifest belongs to a different review-work manifest",
        ));
    }
    if normalized_path(Path::new(&manifest.inputs.scope.path))? != normalized_path(scope_path)? {
        return Err(invalid(
            "Shard manifest belongs to a different review scope",
        ));
    }
    match (&manifest.inputs.context, context_path) {
        (Some(bound), Some(supplied))
            if normalized_path(Path::new(&bound.path))? == normalized_path(supplied)? => {}
        (None, None) => {}
        _ => {
            return Err(invalid(
                "Shard manifest belongs to a different review context",
            ));
        }
    }
    if normalized_path(Path::new(&manifest.session_state))? != normalized_path(session_state)? {
        return Err(invalid(
            "Shard manifest belongs to a different session state",
        ));
    }
    validate_source_binding(&manifest.source, source)?;
    let manifest_path = normalized_path(shard_manifest_path)?;
    verify_commit_bindings(
        &manifest,
        &bytes,
        manifest_path.as_ref(),
        Path::new(&manifest.decisions_path),
        &shard,
        source,
        clock,
    )?;
    Ok((manifest_path, shard))
}

/// Verifies active-pass identity and every digest bound by a manifest.
pub(crate) fn verify_commit_bindings(
    manifest: &ClassificationShardManifest,
    manifest_bytes: &[u8],
    manifest_path: &Path,
    decisions_path: &Path,
    shard: &ClassificationShard,
    source: &ReviewSourceRecord,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    verify_commit_bindings_inner(
        manifest,
        manifest_bytes,
        manifest_path,
        decisions_path,
        shard,
        source,
        true,
        clock,
    )
}

/// Verifies immutable shard bindings after a worker has terminated.
///
/// Retired-pass ingestion retains every source, input, destination, and batch
/// digest check without requiring the pass to remain selected by active-pass.
#[expect(
    clippy::too_many_arguments,
    reason = "Retired-pass verification independently binds manifest, journal, shard, source, and receipt authority"
)]
pub(crate) fn verify_terminated_commit_bindings(
    manifest: &ClassificationShardManifest,
    manifest_bytes: &[u8],
    manifest_path: &Path,
    decisions_path: &Path,
    shard: &ClassificationShard,
    source: &ReviewSourceRecord,
    authority_sha256: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    if bytes_hash(manifest_bytes) != authority_sha256 {
        return Err(invalid(
            "Classification assignment manifest differs from its claimed authority",
        ));
    }
    verify_commit_bindings_inner(
        manifest,
        manifest_bytes,
        manifest_path,
        decisions_path,
        shard,
        source,
        false,
        clock,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Verification independently binds pass authority and every shard destination"
)]
fn verify_commit_bindings_inner(
    manifest: &ClassificationShardManifest,
    manifest_bytes: &[u8],
    manifest_path: &Path,
    decisions_path: &Path,
    shard: &ClassificationShard,
    source: &ReviewSourceRecord,
    require_active: bool,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let manifest_path = normalized_path(manifest_path)?;
    let decisions_path = normalized_path(decisions_path)?;
    if normalized_path(Path::new(&manifest.decisions_path))? != decisions_path {
        return Err(invalid(
            "Shard manifest belongs to a different decision journal",
        ));
    }
    validate_source_binding(&manifest.source, source)?;
    let expected_active = expected_active_pass_path(manifest, manifest_path.as_ref())?;
    if require_active {
        let active_bytes = read_required_bytes(&expected_active, clock)?;
        let active = parse_active_pass(&active_bytes)?;
        if active.pass_id != manifest.pass_id
            || normalized_path(Path::new(&active.manifest_path))? != manifest_path
            || active.manifest_sha256 != bytes_hash(manifest_bytes)
            || normalized_path(Path::new(&active.decisions_path))? != decisions_path
        {
            return Err(invalid("Classification pass is stale or retired"));
        }
    }
    verify_digest(&manifest.inputs.artifact, clock)?;
    verify_digest(&manifest.inputs.review_work_manifest, clock)?;
    verify_digest(&manifest.inputs.historical_scope, clock)?;
    verify_digest(&manifest.inputs.scope, clock)?;
    if let Some(context) = &manifest.inputs.context {
        verify_digest(context, clock)?;
    }
    for focus in &manifest.inputs.focus_areas {
        verify_digest(focus, clock)?;
    }
    let shard_bytes = read_required_bytes(Path::new(&shard.shard_input_path), clock)?;
    if bytes_hash(&shard_bytes) != shard.sha256 {
        return Err(invalid(format!(
            "Classification shard input changed: {}",
            shard.shard_id
        )));
    }
    Ok(())
}

/// Resolves the one active-pass path owned by a shard manifest.
pub(crate) fn expected_active_pass_path(
    manifest: &ClassificationShardManifest,
    manifest_path: &Path,
) -> Result<PathBuf, AppError> {
    let expected = manifest_path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| invalid("Shard manifest requires a pass parent"))?
        .join("active-pass.json");
    if normalized_path(Path::new(&manifest.active_pass_path))? != normalized_path(&expected)? {
        return Err(invalid(
            "Shard manifest names an unexpected active-pass path",
        ));
    }
    Ok(expected)
}

/// Applies closed shard coverage and policy-classification rules to a plan.
pub(crate) fn validate_plan_items(
    plan: &Plan,
    shard: &ClassificationShard,
    allow_partial_subset: bool,
) -> Result<(), AppError> {
    let mut plan_ids = HashSet::new();
    for item in plan.items() {
        let PlanItem::Decision(decision) = item else {
            return Err(invalid("Expected a decision plan"));
        };
        if !plan_ids.insert(decision.finding_id.as_str()) {
            return Err(invalid(format!(
                "Decision plan repeats finding '{}'",
                decision.finding_id
            )));
        }
        if !matches!(
            decision.decision,
            DecisionValue::AutoApproved | DecisionValue::NeedsAudit
        ) {
            return Err(invalid(format!(
                "Shard decision for '{}' is not a policy verdict",
                decision.finding_id
            )));
        }
        if decision.feedback.is_some() {
            return Err(invalid(format!(
                "Shard decision for '{}' contains feedback",
                decision.finding_id
            )));
        }
        if decision
            .reason
            .as_deref()
            .is_none_or(|reason| reason.trim().is_empty() || reason.trim() != reason)
        {
            return Err(invalid(format!(
                "Shard decision for '{}' requires a trimmed non-empty reason",
                decision.finding_id
            )));
        }
    }
    let expected: HashSet<_> = shard.finding_ids.iter().map(String::as_str).collect();
    let foreign: Vec<_> = plan_ids.difference(&expected).copied().collect();
    if !foreign.is_empty() {
        return Err(invalid(format!(
            "Decision plan contains foreign finding IDs: {}",
            foreign.join(", ")
        )));
    }
    if allow_partial_subset {
        if plan_ids.is_empty() {
            return Err(invalid("Partial shard decision plan must not be empty"));
        }
    } else {
        let missing: Vec<_> = expected.difference(&plan_ids).copied().collect();
        if !missing.is_empty() {
            return Err(invalid(format!(
                "Decision plan is missing shard finding IDs: {}",
                missing.join(", ")
            )));
        }
    }
    Ok(())
}

/// Resolves one possibly absent final path through its canonical parent.
pub(crate) fn normalized_path(path: &Path) -> Result<PathBuf, AppError> {
    crate::audit::resolve_write_path(path)
}

#[expect(
    clippy::create_dir,
    reason = "Pass reservation must fail on collisions rather than reuse interrupted directories"
)]
/// Reserves the first unused pass after checking every prospective output alias.
fn reserve_validated_pass_directory(
    output_directory: &Path,
    initial: u64,
    shard_count: usize,
    active_path: &Path,
    inputs: &[&Path],
) -> Result<(u64, String, PathBuf), AppError> {
    let mut number = initial.max(1);
    loop {
        let pass_id = format!("pass-{number:03}");
        let directory = output_directory.join(&pass_id);
        if directory.exists() {
            number = number
                .checked_add(1)
                .ok_or_else(|| invalid("Pass number overflow"))?;
            continue;
        }
        let staged = directory.join("staged");
        let mut outputs = vec![active_path.to_owned(), directory.join("manifest.json")];
        for index in 0..shard_count {
            let shard_id = format!("shard-{:03}", index.saturating_add(1));
            outputs.push(directory.join(format!("{shard_id}.json")));
            outputs.push(staged.join(format!("{shard_id}-decisions.json")));
        }
        for input in inputs {
            for output in &outputs {
                crate::audit::reject_same_file(output, input)?;
            }
        }
        match fs::create_dir(&directory) {
            Ok(()) => return Ok((number, pass_id, directory)),
            Err(error) if error.kind() == IoErrorKind::AlreadyExists => {
                number = number
                    .checked_add(1)
                    .ok_or_else(|| invalid("Pass number overflow"))?;
            }
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot reserve classification pass directory",
                    error,
                )
                .into());
            }
        }
    }
}

/// Parsed immutable fields of the ordered review-scope header.
#[derive(Debug)]
struct StructuredScope {
    /// Requested review mode.
    review_mode: String,
    /// Exact user-selected content boundary.
    content_boundary: String,
    /// Immutable source revision.
    source_revision: String,
    /// Change baseline or `none`.
    comparison: String,
    /// Explicit policy for pre-existing findings.
    pre_existing: String,
    /// Explicit repository-instruction authorization.
    repository_instructions: String,
    /// Verbatim prose following the required header.
    trailing: String,
}

/// Validates historical authority against the active classification source.
fn validate_classification_scope_and_source(
    active_scope_path: &Path,
    active_scope_bytes: &[u8],
    historical_scope_path: &Path,
    historical_scope_bytes: &[u8],
    review_manifest: &Value,
    capture: Option<&Value>,
    source: &ReviewSourceRecord,
) -> Result<(), AppError> {
    let same_path = review_work::same_path(active_scope_path, historical_scope_path)?;
    let unrefreshed = same_path || active_scope_bytes == historical_scope_bytes;
    if unrefreshed {
        validate_unconverted_source_binding(review_manifest, source)?;
        if let Some(capture) = capture {
            validate_historical_pull_request(review_manifest, capture)?;
            if source.kind == SourceCheckoutKind::PinnedCommit {
                let capture_commit = capture_commit(capture)?;
                let Some(source_commit) = source.pinned_commit.as_deref() else {
                    return Err(invalid("Pinned review source lacks a commit"));
                };
                require_commit_match(source_commit, capture_commit, "source commit")?;
            }
            if let Ok(scope) = parse_structured_scope_bytes(active_scope_bytes) {
                validate_active_scope_capture(&scope, capture, source)?;
            }
        }
        return Ok(());
    }

    let capture = capture.ok_or_else(|| {
                invalid(
                    "Classification scope conflicts with historical authority and requires a pull-request capture",
                )
            })?;
    validate_historical_pull_request(review_manifest, capture)?;
    if source.kind != SourceCheckoutKind::PinnedCommit {
        return Err(invalid(
            "Classification scope refresh requires a pinned review source",
        ));
    }
    let historical = parse_structured_scope_bytes(historical_scope_bytes)
        .map_err(|_error| invalid("Historical scope is not a structured freshness scope"))?;
    let active = parse_structured_scope_bytes(active_scope_bytes)
        .map_err(|_error| invalid("Active scope is not a structured freshness scope"))?;
    if !valid_commit(&historical.source_revision)
        || (historical.review_mode == "change" && !valid_commit(&historical.comparison))
    {
        return Err(invalid(
            "Historical classification scope contains an invalid revision",
        ));
    }
    for (name, old, new) in [
        (
            "review mode",
            historical.review_mode.as_str(),
            active.review_mode.as_str(),
        ),
        (
            "content boundary",
            historical.content_boundary.as_str(),
            active.content_boundary.as_str(),
        ),
        (
            "pre-existing authorization",
            historical.pre_existing.as_str(),
            active.pre_existing.as_str(),
        ),
        (
            "repository instruction authorization",
            historical.repository_instructions.as_str(),
            active.repository_instructions.as_str(),
        ),
        (
            "trailing scope prose",
            historical.trailing.as_str(),
            active.trailing.as_str(),
        ),
    ] {
        if old != new {
            return Err(invalid(format!(
                "Classification scope refresh changed {name}"
            )));
        }
    }
    let include_pre_existing = review_manifest
        .get("includePreExisting")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("Review manifest lacks pre-existing authorization"))?;
    let repository_instructions = review_manifest
        .get("repositoryInstructions")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("Review manifest lacks repository-instruction authorization"))?;
    if (active.pre_existing == "included") != include_pre_existing
        || (active.repository_instructions == "authorized") != repository_instructions
    {
        return Err(invalid(
            "Classification scope authorization conflicts with the review manifest",
        ));
    }
    validate_active_scope_capture(&active, capture, source)?;
    require_commit_match(
        &active.source_revision,
        capture_commit(capture)?,
        "capture source",
    )?;
    let active_commit = source
        .pinned_commit
        .as_deref()
        .ok_or_else(|| invalid("Pinned review source lacks a commit"))?;
    require_commit_match(
        &active.source_revision,
        active_commit,
        "active source commit",
    )?;
    let mode = active.review_mode.as_str();
    if mode == "change" {
        require_commit_match(
            &active.comparison,
            capture_merge_base(capture)?,
            "capture merge base",
        )?;
    } else {
        if historical.comparison != "none" || active.comparison != "none" {
            return Err(invalid(
                "Existing-state scope refresh requires comparison 'none'",
            ));
        }
    }
    let source_changed = !commit_eq(&active.source_revision, &historical.source_revision);
    let comparison_changed =
        mode == "change" && !commit_eq(&active.comparison, &historical.comparison);
    if !source_changed && !comparison_changed {
        return Err(invalid("Classification scope refresh changes no commit"));
    }
    let manifest_generation = review_manifest
        .get("sourceGeneration")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("Review manifest lacks source generation"))?;
    let repository_root = review_manifest
        .get("repositoryRoot")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Review manifest lacks repository root"))?;
    if source_changed {
        if source.generation <= manifest_generation {
            return Err(invalid(
                "Source-commit refresh requires a newer source generation",
            ));
        }
    } else if source.generation != manifest_generation || source.source_root != repository_root {
        return Err(invalid(
            "Merge-base refresh requires the historical source generation and root",
        ));
    }
    Ok(())
}

/// Requires an unrefreshed scope to retain historical source authority exactly.
fn validate_unconverted_source_binding(
    review_manifest: &Value,
    source: &ReviewSourceRecord,
) -> Result<(), AppError> {
    let expected_generation = review_manifest
        .get("sourceGeneration")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("Review manifest lacks source generation"))?;
    let expected_root = review_manifest
        .get("repositoryRoot")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Review manifest lacks repository root"))?;
    if source.generation != expected_generation || source.source_root != expected_root {
        return Err(invalid(
            "Unrefreshed classification scope is stale for the active review source",
        ));
    }
    Ok(())
}

/// Parses the closed review-scope header and preserves normalized trailing prose.
fn parse_structured_scope_bytes(bytes: &[u8]) -> Result<StructuredScope, AppError> {
    let text = std::str::from_utf8(bytes).map_err(|_error| invalid("Review scope is not UTF-8"))?;
    let normalized = text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let header: [&str; 6] = lines
        .get(..6)
        .and_then(|header| header.try_into().ok())
        .ok_or_else(|| invalid("Review scope requires six plain ordered header lines"))?;
    if header.iter().any(|line| line.contains('\r')) {
        return Err(invalid(
            "Review scope requires six plain ordered header lines",
        ));
    }
    let fields = [
        "Review mode: ",
        "Content boundary: ",
        "Source revision: ",
        "Comparison: ",
        "Pre-existing findings: ",
        "Repository instructions: ",
    ];
    let values: Vec<String> = fields
        .iter()
        .zip(header)
        .map(|(prefix, line)| {
            line.strip_prefix(prefix)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| invalid("Review scope header is malformed or out of order"))
        })
        .collect::<Result<_, _>>()?;
    let values: [String; 6] = values
        .try_into()
        .map_err(|_error| invalid("Review scope requires six header fields"))?;
    let [
        review_mode,
        content_boundary,
        source_revision,
        comparison,
        pre_existing,
        repository_instructions,
    ] = values;
    if !matches!(review_mode.as_str(), "change" | "existing-state")
        || !matches!(pre_existing.as_str(), "included" | "excluded")
        || !matches!(
            repository_instructions.as_str(),
            "authorized" | "not authorized"
        )
    {
        return Err(invalid(
            "Review scope header contains an invalid policy value",
        ));
    }
    let trailing = if lines.len() == 6 {
        String::new()
    } else {
        let header_len = header
            .iter()
            .try_fold(0_usize, |total, line| {
                total.checked_add(line.len())?.checked_add(1)
            })
            .ok_or_else(|| invalid("Review scope header length overflow"))?;
        normalized
            .get(header_len..)
            .ok_or_else(|| invalid("Review scope header is not a character boundary"))?
            .to_owned()
    };
    Ok(StructuredScope {
        review_mode,
        content_boundary,
        source_revision,
        comparison,
        pre_existing,
        repository_instructions,
        trailing,
    })
}

/// Aligns a structured scope with the checked PR capture and active source.
fn validate_active_scope_capture(
    scope: &StructuredScope,
    capture: &Value,
    source: &ReviewSourceRecord,
) -> Result<(), AppError> {
    validate_capture_identity(&scope.content_boundary, capture)?;
    require_commit_match(
        &scope.source_revision,
        capture_commit(capture)?,
        "scope source",
    )?;
    if source.kind == SourceCheckoutKind::PinnedCommit {
        let Some(source_commit) = source.pinned_commit.as_deref() else {
            return Err(invalid("Pinned review source lacks a commit"));
        };
        require_commit_match(&scope.source_revision, source_commit, "active source")?;
    }
    if scope.review_mode == "change" {
        require_commit_match(
            &scope.comparison,
            capture_merge_base(capture)?,
            "scope comparison",
        )?;
    } else if scope.comparison != "none" {
        return Err(invalid(
            "Existing-state classification scope requires comparison 'none'",
        ));
    }
    Ok(())
}

/// Provider selected by a persisted pull-request capture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaptureProvider {
    /// GitHub repository and pull-request coordinates.
    GitHub,
    /// Azure DevOps collection, project, repository, and pull-request coordinates.
    AzureDevOps,
}

/// Provider identity extracted from a pull-request browser URL.
#[derive(Debug, Eq, PartialEq)]
struct PullRequestUrlIdentity {
    /// Provider whose URL grammar identified the pull request.
    provider: CaptureProvider,
    /// Browser origin used to route the repository.
    origin: String,
    /// Provider path identifying the repository, excluding the PR operation and ID.
    repository_segments: Vec<String>,
    /// Numeric pull-request identifier from the exact route segment.
    pull_request_id: u64,
}

/// Rejects recognizable repository or pull-request identities from another PR.
fn validate_capture_identity(boundary: &str, capture: &Value) -> Result<(), AppError> {
    let pr_url = capture
        .get("pullRequestUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Capture lacks pull request URL"))?;
    let expected_url = parse_pull_request_url(pr_url)
        .ok_or_else(|| invalid("Capture pull request URL is malformed"))?;
    let provider = capture_provider(capture)?.unwrap_or(expected_url.provider);
    if provider != expected_url.provider {
        return Err(invalid("Capture provider and pull request URL conflict"));
    }
    let capture_id = capture
        .get("pullRequest")
        .and_then(|pull_request| pull_request.get("id"))
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("Capture lacks pull request identifier"))?;
    let target_id = capture
        .get("target")
        .and_then(|target| target.get("pullRequestId"))
        .and_then(Value::as_u64);
    if capture_id != expected_url.pull_request_id
        || target_id.is_some_and(|target_id| target_id != capture_id)
    {
        return Err(invalid("Capture pull request identities conflict"));
    }
    let repository_url = capture
        .get("repositoryUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Capture lacks repository URL"))?;
    let expected_repository = parse_repository_url(repository_url, provider)
        .ok_or_else(|| invalid("Capture repository URL is malformed"))?;
    if !same_repository(&expected_url, &expected_repository) {
        return Err(invalid("Capture repository and pull request URLs conflict"));
    }

    let mut recognized_different_identity = boundary.split_whitespace().any(|word| {
        let url_start = word.find("https://").or_else(|| word.find("http://"));
        url_start.is_some_and(|start| {
            word.get(start..).is_some_and(|candidate| {
                parse_pull_request_url(trim_url_token(candidate))
                    .is_some_and(|candidate| !same_pull_request(&candidate, &expected_url))
            })
        })
    });
    if provider == CaptureProvider::GitHub && !recognized_different_identity {
        recognized_different_identity = boundary.split_whitespace().any(|word| {
            parse_github_short_reference(word).is_some_and(|(repository, id)| {
                id != capture_id
                    || repository.is_some_and(|repository| {
                        let actual: Vec<&str> = repository.split('/').collect();
                        actual.len() != expected_url.repository_segments.len()
                            || !actual
                                .iter()
                                .zip(&expected_url.repository_segments)
                                .all(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
                    })
            })
        });
    }
    if recognized_different_identity {
        return Err(invalid(
            "Classification content boundary identifies a different pull request",
        ));
    }
    Ok(())
}

/// Reads the explicit capture provider or recognizes its wire spelling.
fn capture_provider(capture: &Value) -> Result<Option<CaptureProvider>, AppError> {
    let root = capture
        .get("platform")
        .and_then(Value::as_str)
        .map(parse_capture_provider)
        .transpose()?;
    let target = capture
        .get("target")
        .and_then(|target| target.get("platform"))
        .and_then(Value::as_str)
        .map(parse_capture_provider)
        .transpose()?;
    if root.is_some() && target.is_some() && root != target {
        return Err(invalid("Capture provider identities conflict"));
    }
    Ok(root.or(target))
}

/// Parses the provider vocabulary persisted by capture producers.
fn parse_capture_provider(name: &str) -> Result<CaptureProvider, AppError> {
    match name {
        "gitHub" => Ok(CaptureProvider::GitHub),
        "azureDevOps" => Ok(CaptureProvider::AzureDevOps),
        _ => Err(invalid("Capture contains an unsupported provider")),
    }
}

/// Parses provider repository and PR coordinates from a browser URL.
fn parse_pull_request_url(value: &str) -> Option<PullRequestUrlIdentity> {
    let url = Url::parse(trim_url_token(value)).ok()?;
    let origin = url.origin().ascii_serialization();
    let segments: Vec<&str> = url.path_segments()?.collect();
    if segments.len() == 4
        && segments.get(2)?.eq_ignore_ascii_case("pull")
        && let Some(id) = parse_route_id(segments.get(3)?)
    {
        return Some(PullRequestUrlIdentity {
            provider: CaptureProvider::GitHub,
            origin,
            repository_segments: segments
                .get(..2)?
                .iter()
                .map(|segment| (*segment).to_owned())
                .collect(),
            pull_request_id: id,
        });
    }
    let operation = segments.iter().position(|segment| *segment == "_git")?;
    let marker = operation.checked_add(2)?;
    if !segments.get(marker)?.eq_ignore_ascii_case("pullrequest") {
        return None;
    }
    let id_index = marker.checked_add(1)?;
    let id = parse_route_id(segments.get(id_index)?)?;
    let repository_end = operation.checked_add(2)?;
    let repository_segments = segments.get(..repository_end)?;
    Some(PullRequestUrlIdentity {
        provider: CaptureProvider::AzureDevOps,
        origin,
        repository_segments: repository_segments
            .iter()
            .map(|segment| (*segment).to_owned())
            .collect(),
        pull_request_id: id,
    })
}

/// Parses a provider browser repository URL into the same path identity as a PR URL.
fn parse_repository_url(value: &str, provider: CaptureProvider) -> Option<PullRequestUrlIdentity> {
    let url = Url::parse(trim_url_token(value)).ok()?;
    let segments: Vec<&str> = url.path_segments()?.collect();
    Some(PullRequestUrlIdentity {
        provider,
        origin: url.origin().ascii_serialization(),
        repository_segments: match provider {
            CaptureProvider::GitHub if segments.len() == 2 => {
                segments.into_iter().map(str::to_owned).collect()
            }
            CaptureProvider::GitHub => return None,
            CaptureProvider::AzureDevOps => {
                let operation = segments.iter().position(|segment| *segment == "_git")?;
                let repository_end = operation.checked_add(2)?;
                if repository_end != segments.len() {
                    return None;
                }
                segments
                    .get(..repository_end)?
                    .iter()
                    .map(|segment| (*segment).to_owned())
                    .collect()
            }
        },
        pull_request_id: 0,
    })
}

/// Compares provider routing identities while ignoring URL decorations.
fn same_pull_request(left: &PullRequestUrlIdentity, right: &PullRequestUrlIdentity) -> bool {
    left.pull_request_id == right.pull_request_id && same_repository(left, right)
}

/// Compares provider repository routes without depending on URL case spelling.
fn same_repository(left: &PullRequestUrlIdentity, right: &PullRequestUrlIdentity) -> bool {
    left.provider == right.provider
        && left.origin.eq_ignore_ascii_case(&right.origin)
        && left.repository_segments.len() == right.repository_segments.len()
        && left
            .repository_segments
            .iter()
            .zip(&right.repository_segments)
            .all(|(left, right)| left.eq_ignore_ascii_case(right))
}

/// Derives the original PR identity that survives later review-source refreshes.
pub(crate) fn historical_pull_request(
    scope_bytes: &[u8],
    capture: Option<&Value>,
) -> Result<Option<Value>, AppError> {
    let from_capture = capture
        .map(pull_request_identity_from_capture)
        .transpose()?;
    let from_scope = pull_request_identity_from_scope(scope_bytes);
    if from_capture.is_some()
        && from_scope.is_some()
        && !same_persisted_pull_request(
            from_capture.as_ref().expect("capture identity is present"),
            from_scope.as_ref().expect("scope identity is present"),
        )
    {
        return Err(invalid(
            "Review scope and pull-request capture identify different pull requests",
        ));
    }
    Ok(from_capture.or(from_scope))
}

/// Requires a refreshed capture to retain the identity persisted with review work.
fn validate_historical_pull_request(
    review_manifest: &Value,
    capture: &Value,
) -> Result<(), AppError> {
    let Some(expected) = review_manifest.get("historicalPullRequest") else {
        return Ok(());
    };
    let actual = pull_request_identity_from_capture(capture)?;
    if !same_persisted_pull_request(expected, &actual) {
        return Err(invalid(
            "Refreshed capture identifies a different historical pull request",
        ));
    }
    Ok(())
}

/// Extracts a validated provider, repository, and PR ID from a capture.
fn pull_request_identity_from_capture(capture: &Value) -> Result<Value, AppError> {
    validate_capture_identity("", capture)?;
    let url = capture
        .get("pullRequestUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Capture lacks pull request URL"))?;
    let identity = parse_pull_request_url(url)
        .ok_or_else(|| invalid("Capture pull request URL is malformed"))?;
    persisted_pull_request(&identity)
}

/// Extracts a PR identity from a structured scope boundary when one is present.
fn pull_request_identity_from_scope(scope_bytes: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(scope_bytes).ok()?;
    let boundary = parse_structured_scope_bytes(scope_bytes)
        .ok()
        .map_or_else(|| text.to_owned(), |scope| scope.content_boundary);
    for word in boundary.split_whitespace() {
        let candidate = trim_url_token(word);
        if let Some(identity) = parse_pull_request_url(candidate) {
            return persisted_pull_request(&identity).ok();
        }
        if let Some((repository, id)) = parse_github_short_reference(candidate) {
            let repository = repository?
                .split('/')
                .map(str::to_owned)
                .collect::<Vec<_>>();
            if repository.len() != 2 || id == 0 {
                return None;
            }
            return Some(json!({
                "provider":"gitHub",
                "repository":repository,
                "pullRequestId":id
            }));
        }
    }
    None
}

/// Converts a parsed URL identity into the persisted manifest shape.
fn persisted_pull_request(identity: &PullRequestUrlIdentity) -> Result<Value, AppError> {
    let provider = match identity.provider {
        CaptureProvider::GitHub => "gitHub",
        CaptureProvider::AzureDevOps => "azureDevOps",
    };
    if identity.pull_request_id == 0 || identity.repository_segments.is_empty() {
        return Err(invalid("Pull-request identity is incomplete"));
    }
    Ok(json!({
        "provider":provider,
        "origin":identity.origin,
        "repository":identity.repository_segments,
        "pullRequestId":identity.pull_request_id
    }))
}

/// Compares identities without treating an absent scope-derived origin as a mismatch.
fn same_persisted_pull_request(left: &Value, right: &Value) -> bool {
    let repositories_match = match (left.get("repository"), right.get("repository")) {
        (Some(left), Some(right)) => left.as_array().is_some_and(|left| {
            right.as_array().is_some_and(|right| {
                left.len() == right.len()
                    && left.iter().zip(right).all(|(left, right)| {
                        left.as_str().is_some_and(|left| {
                            right
                                .as_str()
                                .is_some_and(|right| left.eq_ignore_ascii_case(right))
                        })
                    })
            })
        }),
        _ => false,
    };
    let origins_match = match (
        left.get("origin").and_then(Value::as_str),
        right.get("origin").and_then(Value::as_str),
    ) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => true,
    };
    left.get("provider") == right.get("provider")
        && left.get("pullRequestId") == right.get("pullRequestId")
        && repositories_match
        && origins_match
}

/// Validates the provider identity persisted in filter and review-work manifests.
pub(crate) fn validate_persisted_pull_request(value: &Value) -> Result<(), AppError> {
    let provider = value.get("provider").and_then(Value::as_str);
    let repository = value.get("repository").and_then(Value::as_array);
    let id = value.get("pullRequestId").and_then(Value::as_u64);
    let object = value
        .as_object()
        .ok_or_else(|| invalid("Historical pull request must be an object"))?;
    if object
        .keys()
        .any(|key| !["provider", "origin", "repository", "pullRequestId"].contains(&key.as_str()))
        || !matches!(provider, Some("gitHub" | "azureDevOps"))
        || repository.is_none_or(|repository| {
            repository.len() < 2
                || repository
                    .iter()
                    .any(|segment| segment.as_str().is_none_or(str::is_empty))
        })
        || id.is_none_or(|id| id == 0)
        || value
            .get("origin")
            .is_some_and(|origin| origin.as_str().is_none_or(str::is_empty))
    {
        return Err(invalid("Historical pull request identity is invalid"));
    }
    Ok(())
}

/// Removes prose punctuation that cannot be part of the parsed browser URL.
fn trim_url_token(value: &str) -> &str {
    value.trim_matches(|character: char| {
        matches!(
            character,
            '<' | '>' | '[' | ']' | '(' | ')' | ',' | '.' | ';'
        )
    })
}

/// Parses an exact positive decimal route segment.
fn parse_route_id(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|id| *id > 0)
}

/// Parses a GitHub `owner/repository#number` or `#number` reference.
fn parse_github_short_reference(word: &str) -> Option<(Option<&str>, u64)> {
    let word = word.trim_matches(|character: char| {
        matches!(
            character,
            '<' | '>' | '[' | ']' | '(' | ')' | ',' | '.' | ';' | ':' | '!'
        )
    });
    if word.starts_with("http://") || word.starts_with("https://") {
        return None;
    }
    let (repository, id) = word.rsplit_once('#')?;
    let id = parse_route_id(id)?;
    if repository.is_empty() {
        return Some((None, id));
    }
    let mut segments = repository.split('/');
    let owner = segments.next()?;
    let name = segments.next()?;
    if owner.is_empty() || name.is_empty() || segments.next().is_some() {
        return None;
    }
    Some((Some(repository), id))
}

/// Reads the reviewed source commit required for PR-bound scope validation.
fn capture_commit(capture: &Value) -> Result<&str, AppError> {
    capture
        .get("pullRequest")
        .and_then(|pull_request| pull_request.get("reviewedSourceCommit"))
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Capture lacks reviewed source commit"))
}

/// Reads the reviewed merge base required for change-scope validation.
fn capture_merge_base(capture: &Value) -> Result<&str, AppError> {
    capture
        .get("pullRequest")
        .and_then(|pull_request| pull_request.get("reviewedMergeBaseCommit"))
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Capture lacks reviewed merge base"))
}

/// Compares canonical or caller-supplied hexadecimal commit identities.
fn commit_eq(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

/// Requires two values to be equal supported hexadecimal commit identities.
fn require_commit_match(left: &str, right: &str, label: &str) -> Result<(), AppError> {
    if !valid_commit(left) || !valid_commit(right) || !commit_eq(left, right) {
        return Err(invalid(format!("Classification {label} does not match")));
    }
    Ok(())
}

/// Recognizes the full SHA-1 and SHA-256 identities accepted by review source.
fn valid_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Requires a shard manifest to retain the caller's verified source binding.
fn validate_source_binding(
    binding: &ClassificationSourceBinding,
    source: &ReviewSourceRecord,
) -> Result<(), AppError> {
    let generation_matches = binding.source_generation == source.generation;
    if binding.kind != source.kind
        || binding.source_root != source.source_root
        || !generation_matches
        || binding.pinned_commit.as_deref().is_some_and(|expected| {
            source
                .pinned_commit
                .as_deref()
                .is_none_or(|actual| !commit_eq(expected, actual))
        })
        || (binding.pinned_commit.is_none() && source.pinned_commit.is_some())
    {
        return Err(invalid(
            "Classification shard no longer matches the active review source",
        ));
    }
    Ok(())
}

/// Keeps manifest path spelling while using filesystem identity for deduplication.
fn used_focus_area_paths(manifest: &Value) -> Result<Vec<PathBuf>, AppError> {
    let reviewers = manifest
        .get("reviewers")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("Review manifest has no reviewers"))?;
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for reviewer in reviewers {
        if reviewer.get("dispatch").and_then(Value::as_str) != Some("review") {
            continue;
        }
        let text = reviewer
            .get("focusArea")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Reviewed manifest entry lacks focusArea"))?;
        let path = Path::new(text);
        let identity = normalized_path(path)?;
        if seen.insert(identity) {
            paths.push(path.to_owned());
        }
    }
    Ok(paths)
}

/// One greedily assembled shard and its publication metadata.
#[derive(Clone)]
struct Partition {
    /// Stable finding identifiers in the same order as the shard payload.
    finding_ids: Vec<String>,
    /// Complete findings serialized into the shard payload.
    findings: Vec<Value>,
    /// Marks the permitted exception when one finding alone exceeds the byte cap.
    oversized_singleton: bool,
}

/// Greedily partitions findings without splitting an individual record.
///
/// The serialized envelope participates in the byte limit, so the helper
/// evaluates each prospective shard exactly as it will be published.
fn partition_findings(findings: &[Value], max_items: usize, max_bytes: usize) -> Vec<Partition> {
    let mut partitions = Vec::new();
    let mut current = Partition {
        finding_ids: Vec::new(),
        findings: Vec::new(),
        oversized_singleton: false,
    };
    for finding in findings {
        let id = finding
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .expect("validated findings carry string identifiers");
        let mut candidate = current.findings.clone();
        candidate.push(finding.clone());
        let shard_id = format!("shard-{:03}", partitions.len().saturating_add(1));
        let candidate_bytes =
            serialized_shard(&shard_id, &candidate).expect("JSON values always serialize");
        let over_items = current.findings.len() >= max_items;
        let over_bytes = !current.findings.is_empty() && candidate_bytes.len() > max_bytes;
        if over_items || over_bytes {
            current.oversized_singleton = current.findings.len() == 1
                && serialized_shard(&shard_id, &current.findings)
                    .is_ok_and(|bytes| bytes.len() > max_bytes);
            partitions.push(current);
            current = Partition {
                finding_ids: Vec::new(),
                findings: Vec::new(),
                oversized_singleton: false,
            };
        }
        current.finding_ids.push(id);
        current.findings.push(finding.clone());
    }
    if !current.findings.is_empty() {
        let shard_id = format!("shard-{:03}", partitions.len().saturating_add(1));
        current.oversized_singleton = current.findings.len() == 1
            && serialized_shard(&shard_id, &current.findings)
                .is_ok_and(|bytes| bytes.len() > max_bytes);
        partitions.push(current);
    }
    partitions
}

fn serialized_shard(shard_id: &str, findings: &[Value]) -> Result<Vec<u8>, serde_json::Error> {
    let finding_ids: Vec<_> = findings
        .iter()
        .filter_map(|finding| finding.get("id").and_then(Value::as_str))
        .collect();
    serde_json::to_vec_pretty(&json!({
        "schemaVersion": 1,
        "shardId": shard_id,
        "findingIds": finding_ids,
        "findings": findings
    }))
}

fn digest(path: &Path, bytes: &[u8]) -> Result<InputDigest, AppError> {
    Ok(InputDigest {
        path: path_text(path)?.to_owned(),
        sha256: bytes_hash(bytes),
    })
}

fn verify_digest(input: &InputDigest, clock: &dyn Clock) -> Result<(), AppError> {
    let bytes = read_required_bytes(Path::new(&input.path), clock)?;
    if bytes_hash(&bytes) != input.sha256 {
        return Err(invalid(format!(
            "Classification input changed: {}",
            input.path
        )));
    }
    Ok(())
}

fn parse_manifest(bytes: &[u8]) -> Result<ClassificationShardManifest, AppError> {
    let manifest: ClassificationShardManifest = serde_json::from_slice(bytes)?;
    if manifest.schema_version != 2
        || !valid_pass_id(&manifest.pass_id)
        || !valid_text(&manifest.active_pass_path)
        || !valid_text(&manifest.decisions_path)
        || !valid_text(&manifest.session_state)
        || !valid_text(&manifest.source.source_root)
        || manifest.source.source_generation == 0
        || manifest
            .source
            .pinned_commit
            .as_deref()
            .is_some_and(|commit| !valid_commit(commit))
        || (manifest.source.kind == SourceCheckoutKind::PinnedCommit)
            != manifest.source.pinned_commit.is_some()
        || manifest.max_items == 0
        || manifest.max_bytes == 0
    {
        return Err(invalid("Unsupported classification shard manifest version"));
    }
    validate_input_digest(&manifest.inputs.artifact)?;
    validate_input_digest(&manifest.inputs.review_work_manifest)?;
    validate_input_digest(&manifest.inputs.historical_scope)?;
    validate_input_digest(&manifest.inputs.scope)?;
    if let Some(context) = &manifest.inputs.context {
        validate_input_digest(context)?;
    }
    let mut focus_paths = HashSet::new();
    for focus in &manifest.inputs.focus_areas {
        validate_input_digest(focus)?;
        if !focus_paths.insert(focus.path.clone()) {
            return Err(invalid(
                "Classification manifest repeats a focus-area input",
            ));
        }
    }
    let mut used_focus_paths = HashSet::new();
    if manifest.used_focus_area_paths.len() != manifest.inputs.focus_areas.len()
        || manifest
            .used_focus_area_paths
            .iter()
            .any(|path| !valid_text(path) || !used_focus_paths.insert(path))
        || manifest
            .used_focus_area_paths
            .iter()
            .zip(&manifest.inputs.focus_areas)
            .any(|(path, focus)| path != &focus.path)
    {
        return Err(invalid("Classification manifest focus-area lists disagree"));
    }
    let mut shard_ids = HashSet::new();
    let mut finding_ids = HashSet::new();
    for shard in &manifest.shards {
        if !validate_shard_id(&shard.shard_id)
            || !shard_ids.insert(&shard.shard_id)
            || shard.finding_ids.is_empty()
            || shard
                .finding_ids
                .iter()
                .any(|finding_id| !valid_text(finding_id))
            || shard.byte_size == 0
            || shard.max_line_bytes == 0
            || !valid_sha256(&shard.sha256)
            || !valid_text(&shard.shard_input_path)
            || !valid_text(&shard.staging_decision_path)
        {
            return Err(invalid("Invalid classification shard entry"));
        }
        if shard
            .finding_ids
            .iter()
            .any(|finding_id| !finding_ids.insert(finding_id))
        {
            return Err(invalid(
                "Classification manifest assigns a finding to multiple shards",
            ));
        }
    }
    if manifest
        .audit_finding_ids
        .iter()
        .any(|finding_id| !valid_text(finding_id))
        || manifest
            .audit_finding_ids
            .iter()
            .collect::<HashSet<_>>()
            .len()
            != manifest.audit_finding_ids.len()
    {
        return Err(invalid(
            "Classification manifest contains invalid audit finding identifiers",
        ));
    }
    Ok(manifest)
}

fn parse_active_pass(bytes: &[u8]) -> Result<ClassificationActivePass, AppError> {
    let pass: ClassificationActivePass = serde_json::from_slice(bytes)?;
    if pass.schema_version != 1
        || pass.pass_number == 0
        || !valid_pass_id(&pass.pass_id)
        || !valid_text(&pass.manifest_path)
        || !valid_text(&pass.decisions_path)
        || !valid_sha256(&pass.manifest_sha256)
    {
        return Err(invalid("Unsupported classification active-pass version"));
    }
    Ok(pass)
}

/// Validates a digest boundary used by commit-time freshness checks.
fn validate_input_digest(input: &InputDigest) -> Result<(), AppError> {
    if !valid_text(&input.path) || !valid_sha256(&input.sha256) {
        return Err(invalid("Invalid classification input digest"));
    }
    Ok(())
}

/// Requires a schema-present optional digest without treating omission as `null`.
fn deserialize_optional_input_digest<'de, D>(
    deserializer: D,
) -> Result<Option<InputDigest>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<InputDigest>::deserialize(deserializer)
}

/// Recognizes the schema's nonblank text vocabulary.
fn valid_text(value: &str) -> bool {
    value.chars().any(|character| !character.is_whitespace())
}

/// Recognizes canonical pass identifiers emitted by `format!("pass-{index:03}")`.
fn valid_pass_id(value: &str) -> bool {
    valid_indexed_id(value, "pass-")
}

/// Recognizes canonical shard identifiers emitted by `format!("shard-{index:03}")`.
pub(crate) fn validate_shard_id(value: &str) -> bool {
    valid_indexed_id(value, "shard-")
}

/// Enforces minimum three-digit padding without accepting leading zeroes after that width.
fn valid_indexed_id(value: &str, prefix: &str) -> bool {
    let Some(number) = value.strip_prefix(prefix) else {
        return false;
    };
    if number.len() < 3 || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    if number.len() == 3 {
        return number.bytes().any(|byte| byte != b'0');
    }
    number.as_bytes().first() != Some(&b'0')
}

/// Recognizes the canonical uppercase SHA-256 spelling used by workflow records.
fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
}

fn read_required_bytes(path: &Path, clock: &dyn Clock) -> Result<Vec<u8>, AppError> {
    read_bytes(path, clock)?
        .ok_or_else(|| invalid(format!("Missing classification input: {}", path.display())))
}

fn path_text(path: &Path) -> Result<&str, AppError> {
    path.to_str().ok_or_else(|| invalid("Path is not Unicode"))
}

fn max_line_bytes(bytes: &[u8]) -> usize {
    bytes
        .split(|byte| *byte == b'\n')
        .map(<[u8]>::len)
        .max()
        .unwrap_or_default()
}

fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn indexed_identifiers_accept_canonical_extended_numbers_only() {
        for value in ["shard-001", "shard-010", "shard-999", "shard-1000"] {
            assert!(validate_shard_id(value), "{value}");
        }
        for value in [
            "shard-000",
            "shard-01",
            "shard-0001",
            "shard-01000",
            "shard-١٠٠",
        ] {
            assert!(!validate_shard_id(value), "{value}");
        }
        for value in ["pass-001", "pass-999", "pass-1000"] {
            assert!(valid_pass_id(value), "{value}");
        }
        for value in ["pass-000", "pass-01", "pass-01000", "pass-١٠٠"] {
            assert!(!valid_pass_id(value), "{value}");
        }
    }

    #[test]
    fn manifest_parser_accepts_extended_shard_and_pass_identifiers() {
        let shard = ClassificationShard {
            shard_id: "shard-1000".into(),
            finding_ids: vec!["F-1".into()],
            byte_size: 1,
            max_line_bytes: 1,
            sha256: "A".repeat(64),
            oversized_singleton: false,
            shard_input_path: "shard-1000.json".into(),
            staging_decision_path: "shard-1000-decisions.json".into(),
        };
        let manifest = ClassificationShardManifest {
            schema_version: 2,
            pass_id: "pass-1000".into(),
            active_pass_path: "active-pass.json".into(),
            decisions_path: "decisions.json".into(),
            session_state: "session".into(),
            source: ClassificationSourceBinding {
                kind: SourceCheckoutKind::DirectorySnapshot,
                source_root: "source".into(),
                source_generation: 1,
                pinned_commit: None,
            },
            inputs: ClassificationInputs {
                artifact: InputDigest {
                    path: "artifact.json".into(),
                    sha256: "A".repeat(64),
                },
                review_work_manifest: InputDigest {
                    path: "manifest.json".into(),
                    sha256: "A".repeat(64),
                },
                historical_scope: InputDigest {
                    path: "historical-scope.md".into(),
                    sha256: "A".repeat(64),
                },
                scope: InputDigest {
                    path: "scope.md".into(),
                    sha256: "A".repeat(64),
                },
                context: None,
                focus_areas: vec![],
            },
            used_focus_area_paths: vec![],
            max_items: 1,
            max_bytes: 1,
            is_complete: false,
            remaining_count: 1,
            audit_finding_ids: vec!["F-1".into()],
            shards: vec![shard],
        };
        let bytes = serde_json::to_vec(&manifest).unwrap();
        assert_eq!(
            parse_manifest(&bytes)
                .unwrap()
                .shards
                .first()
                .unwrap()
                .shard_id,
            "shard-1000"
        );

        for invalid in ["shard-000", "shard-01000"] {
            let mut invalid_manifest = manifest.clone();
            invalid_manifest.shards.first_mut().unwrap().shard_id = invalid.into();
            parse_manifest(&serde_json::to_vec(&invalid_manifest).unwrap()).unwrap_err();
        }
    }

    #[test]
    fn manifest_parser_rejects_incompatible_schema_versions() {
        let manifest = json!({
            "schemaVersion": 1
        });
        parse_manifest(&serde_json::to_vec(&manifest).unwrap()).unwrap_err();
        let mut manifest = manifest;
        manifest
            .as_object_mut()
            .unwrap()
            .insert("schemaVersion".to_owned(), json!(3));
        parse_manifest(&serde_json::to_vec(&manifest).unwrap()).unwrap_err();
    }

    #[test]
    fn pull_request_routes_accept_pull_in_repository_coordinates() {
        for (url, expected_repository, expected_id) in [
            (
                "https://github.example/pull/repo/pull/7",
                vec!["pull", "repo"],
                7,
            ),
            (
                "https://github.example/owner/pull/pull/8",
                vec!["owner", "pull"],
                8,
            ),
            (
                "https://dev.azure.com/owner/pull/_git/repo/pullrequest/9",
                vec!["owner", "pull", "_git", "repo"],
                9,
            ),
        ] {
            let identity = parse_pull_request_url(url).unwrap();
            assert_eq!(identity.repository_segments, expected_repository, "{url}");
            assert_eq!(identity.pull_request_id, expected_id, "{url}");
        }
    }

    #[test]
    fn pull_segment_is_only_github_operation_at_its_route_position() {
        assert!(parse_pull_request_url("https://github.example/prefix/pull/7").is_none());
        assert!(parse_pull_request_url("https://github.example/owner/repo/not-pull/7").is_none());
    }

    #[test]
    fn source_commit_refresh_requires_new_generation() {
        let fixture = FreshnessFixture::new(&"a".repeat(40), &"b".repeat(40));
        let active = FreshnessFixture::scope(&"c".repeat(40), &"b".repeat(40), "Same prose");
        let stale_source = fixture.source(1, "c".repeat(40));
        let error = validate_classification_scope_and_source(
            &fixture.active_path,
            active.as_bytes(),
            &fixture.historical_path,
            fixture.historical.as_bytes(),
            &fixture.manifest,
            Some(&fixture.capture),
            &stale_source,
        )
        .unwrap_err();
        assert!(error.to_string().contains("newer source generation"));

        let refreshed_source = fixture.source(2, "c".repeat(40));
        validate_classification_scope_and_source(
            &fixture.active_path,
            active.as_bytes(),
            &fixture.historical_path,
            fixture.historical.as_bytes(),
            &fixture.manifest,
            Some(&fixture.capture),
            &refreshed_source,
        )
        .unwrap();
    }

    #[test]
    fn merge_base_refresh_retains_historical_generation() {
        let fixture = FreshnessFixture::new(&"a".repeat(40), &"b".repeat(40));
        let active = FreshnessFixture::scope(&"a".repeat(40), &"d".repeat(40), "Same prose");
        let source = fixture.source(1, "a".repeat(40));
        let capture = json!({
            "pullRequestUrl": "https://github.example/owner/repo/pull/7",
            "repositoryUrl": "https://github.example/owner/repo",
            "pullRequest": {
                "id": 7,
                "reviewedSourceCommit": "a".repeat(40),
                "reviewedMergeBaseCommit": "d".repeat(40)
            }
        });
        validate_classification_scope_and_source(
            &fixture.active_path,
            active.as_bytes(),
            &fixture.historical_path,
            fixture.historical.as_bytes(),
            &fixture.manifest,
            Some(&capture),
            &source,
        )
        .unwrap();
    }

    #[test]
    fn freshness_rejects_policy_prose_and_identity_changes() {
        let fixture = FreshnessFixture::new(&"a".repeat(40), &"b".repeat(40));
        let source = fixture.source(2, "c".repeat(40));
        for active in [
            FreshnessFixture::scope_with(
                &"c".repeat(40),
                &"b".repeat(40),
                "Different prose",
                "included",
                "not authorized",
            ),
            FreshnessFixture::scope(&"c".repeat(40), &"b".repeat(40), "Same prose\n").replacen(
                "https://github.example/owner/repo/pull/7",
                "https://github.example/owner/other/pull/8",
                1,
            ),
        ] {
            assert!(
                validate_classification_scope_and_source(
                    &fixture.active_path,
                    active.as_bytes(),
                    &fixture.historical_path,
                    fixture.historical.as_bytes(),
                    &fixture.manifest,
                    Some(&fixture.capture),
                    &source,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn freshness_rejects_unchanged_github_short_reference_for_other_pull_request() {
        let fixture = FreshnessFixture::new(&"a".repeat(40), &"b".repeat(40));
        let historical = fixture
            .historical
            .replace("https://github.example/owner/repo/pull/7", "owner/repo#70");
        let active = FreshnessFixture::scope(&"c".repeat(40), &"b".repeat(40), "Same prose")
            .replace("https://github.example/owner/repo/pull/7", "owner/repo#70");
        let error = validate_classification_scope_and_source(
            &fixture.active_path,
            active.as_bytes(),
            &fixture.historical_path,
            historical.as_bytes(),
            &fixture.manifest,
            Some(&fixture.capture),
            &fixture.source(2, "c".repeat(40)),
        )
        .unwrap_err();
        assert!(error.to_string().contains("different pull request"));
    }

    #[test]
    fn azure_devops_content_boundary_matches_exact_pull_request_urls() {
        let capture = json!({
            "target": {
                "platform": "azureDevOps",
                "pullRequestId": 7
            },
            "pullRequestUrl": "https://dev.azure.com/owner/project/_git/repo/pullrequest/7",
            "repositoryUrl": "https://dev.azure.com/owner/project/_git/repo",
            "pullRequest": { "id": 7 }
        });
        validate_capture_identity(
            "https://dev.azure.com/owner/project/_git/repo/pullrequest/7",
            &capture,
        )
        .unwrap();
        validate_capture_identity(
            "https://dev.azure.com/owner/project/_git/repo/pullrequest/7?tab=files",
            &capture,
        )
        .unwrap();
        assert!(
            validate_capture_identity(
                "https://dev.azure.com/owner/project/_git/repo/pullrequest/70",
                &capture,
            )
            .is_err()
        );
        validate_capture_identity("Work item #70 is outside the review", &capture).unwrap();
    }

    #[test]
    fn freshness_rejects_malformed_historical_revisions() {
        let fixture = FreshnessFixture::new(&"a".repeat(40), &"b".repeat(40));
        let active = FreshnessFixture::scope(&"c".repeat(40), &"b".repeat(40), "Same prose");
        for (old_source, old_comparison) in [
            ("not-a-commit".to_owned(), "b".repeat(40)),
            ("a".repeat(40), "not-a-commit".to_owned()),
        ] {
            let historical = FreshnessFixture::scope(&old_source, &old_comparison, "Same prose");
            let error = validate_classification_scope_and_source(
                &fixture.active_path,
                active.as_bytes(),
                &fixture.historical_path,
                historical.as_bytes(),
                &fixture.manifest,
                Some(&fixture.capture),
                &fixture.source(2, "c".repeat(40)),
            )
            .unwrap_err();
            assert!(error.to_string().contains("invalid revision"));
        }
    }

    #[test]
    fn stale_unrefreshed_scope_rejects_refreshed_source() {
        let fixture = FreshnessFixture::new(&"a".repeat(40), &"b".repeat(40));
        let error = validate_classification_scope_and_source(
            &fixture.active_path,
            fixture.historical.as_bytes(),
            &fixture.historical_path,
            fixture.historical.as_bytes(),
            &fixture.manifest,
            None,
            &fixture.source(2, "c".repeat(40)),
        )
        .unwrap_err();
        assert!(error.to_string().contains("stale"));
    }

    #[test]
    fn refreshed_capture_rejects_a_different_pr_when_scope_names_only_repository() {
        let fixture = FreshnessFixture::new(&"a".repeat(40), &"b".repeat(40));
        let historical =
            FreshnessFixture::scope_with_boundary(&"a".repeat(40), &"b".repeat(40), "owner/repo");
        let active =
            FreshnessFixture::scope_with_boundary(&"c".repeat(40), &"b".repeat(40), "owner/repo");
        let mut manifest = fixture.manifest.clone();
        manifest.as_object_mut().unwrap().insert(
            "historicalPullRequest".to_owned(),
            json!({
                "provider":"gitHub",
                "origin":"https://github.example",
                "repository":["owner","repo"],
                "pullRequestId":7
            }),
        );
        let mut capture = fixture.capture.clone();
        capture.as_object_mut().unwrap().insert(
            "pullRequestUrl".to_owned(),
            json!("https://github.example/owner/repo/pull/8"),
        );
        capture
            .get_mut("pullRequest")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("id".to_owned(), json!(8));
        capture.as_object_mut().unwrap().insert(
            "target".to_owned(),
            json!({"platform":"gitHub","pullRequestId":8}),
        );
        let error = validate_classification_scope_and_source(
            &fixture.active_path,
            active.as_bytes(),
            &fixture.historical_path,
            historical.as_bytes(),
            &manifest,
            Some(&capture),
            &fixture.source(2, "c".repeat(40)),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("different historical pull request")
        );
    }

    #[test]
    fn unchanged_capture_rejects_a_different_pr_when_scope_names_only_repository() {
        let fixture = FreshnessFixture::new(&"a".repeat(40), &"b".repeat(40));
        let scope =
            FreshnessFixture::scope_with_boundary(&"a".repeat(40), &"b".repeat(40), "owner/repo");
        let mut manifest = fixture.manifest.clone();
        manifest.as_object_mut().unwrap().insert(
            "historicalPullRequest".to_owned(),
            json!({
                "provider":"gitHub",
                "origin":"https://github.example",
                "repository":["owner","repo"],
                "pullRequestId":7
            }),
        );
        let mut capture = fixture.capture.clone();
        capture.as_object_mut().unwrap().insert(
            "pullRequestUrl".to_owned(),
            json!("https://github.example/owner/repo/pull/8"),
        );
        capture
            .get_mut("pullRequest")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("id".to_owned(), json!(8));
        capture.as_object_mut().unwrap().insert(
            "target".to_owned(),
            json!({"platform":"gitHub","pullRequestId":8}),
        );

        let error = validate_classification_scope_and_source(
            &fixture.active_path,
            scope.as_bytes(),
            &fixture.historical_path,
            scope.as_bytes(),
            &manifest,
            Some(&capture),
            &fixture.source(1, "a".repeat(40)),
        )
        .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("different historical pull request")
        );
    }

    /// Supplies immutable structured scopes and a matching source authority.
    struct FreshnessFixture {
        directory: TempDir,
        historical_path: PathBuf,
        active_path: PathBuf,
        historical: String,
        manifest: Value,
        capture: Value,
    }

    impl FreshnessFixture {
        fn new(source_commit: &str, merge_base: &str) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let historical_path = directory.path().join("historical-scope.md");
            let active_path = directory.path().join("active-scope.md");
            let historical = format!(
                "Review mode: change\n\
                 Content boundary: https://github.example/owner/repo/pull/7\n\
                 Source revision: {source_commit}\n\
                 Comparison: {merge_base}\n\
                 Pre-existing findings: excluded\n\
                 Repository instructions: not authorized\n\
                 Same prose"
            );
            fs::write(&historical_path, &historical).unwrap();
            fs::write(&active_path, &historical).unwrap();
            let root = directory.path().join("source");
            fs::create_dir_all(&root).unwrap();
            Self {
                capture: json!({
                    "pullRequestUrl": "https://github.example/owner/repo/pull/7",
                    "repositoryUrl": "https://github.example/owner/repo",
                    "pullRequest": {
                        "id": 7,
                        "reviewedSourceCommit": "c".repeat(40),
                        "reviewedMergeBaseCommit": merge_base
                    }
                }),
                directory,
                historical_path,
                active_path,
                historical,
                manifest: json!({
                    "sourceGeneration": 1,
                    "repositoryRoot": root,
                    "includePreExisting": false,
                    "repositoryInstructions": false
                }),
            }
        }

        fn scope(source_commit: &str, merge_base: &str, trailing: &str) -> String {
            Self::scope_with(
                source_commit,
                merge_base,
                trailing,
                "excluded",
                "not authorized",
            )
        }

        fn scope_with_boundary(
            source_commit: &str,
            merge_base: &str,
            content_boundary: &str,
        ) -> String {
            format!(
                "Review mode: change\n\
                 Content boundary: {content_boundary}\n\
                 Source revision: {source_commit}\n\
                 Comparison: {merge_base}\n\
                 Pre-existing findings: excluded\n\
                 Repository instructions: not authorized\n\
                 Same prose"
            )
        }

        fn scope_with(
            source_commit: &str,
            merge_base: &str,
            trailing: &str,
            pre_existing: &str,
            repository_instructions: &str,
        ) -> String {
            format!(
                "Review mode: change\n\
                 Content boundary: https://github.example/owner/repo/pull/7\n\
                 Source revision: {source_commit}\n\
                 Comparison: {merge_base}\n\
                 Pre-existing findings: {pre_existing}\n\
                 Repository instructions: {repository_instructions}\n\
                 {trailing}"
            )
        }

        fn source(&self, generation: u64, commit: String) -> ReviewSourceRecord {
            ReviewSourceRecord {
                schema_version: 1,
                kind: SourceCheckoutKind::PinnedCommit,
                source_root: self.directory.path().join("source").display().to_string(),
                origin_repository_root: Some(
                    self.directory.path().join("source").display().to_string(),
                ),
                pinned_commit: Some(commit),
                pending_commit: None,
                head_commit: None,
                diff_capture_path: None,
                managed_worktree: false,
                generation,
                state: crate::source_checkout::SourceCheckoutState::Ready,
                cleaned_up: false,
            }
        }
    }
}
