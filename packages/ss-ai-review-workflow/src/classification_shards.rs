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
use ss_ai_runtime::{Clock, FileTransaction, caused_by, fail, read_bytes};

use crate::audit::{classification_eligibility, read_journal};
use crate::findings::parse_artifact_bytes;
use crate::review_work;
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
    /// Active Phase 5 scope snapshot.
    pub(crate) scope: InputDigest,
    /// Optional pull-request capture.
    #[serde(deserialize_with = "deserialize_optional_input_digest")]
    pub(crate) context: Option<InputDigest>,
    /// Deduplicated focus-area snapshots in manifest order.
    pub(crate) focus_areas: Vec<InputDigest>,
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
    if !decisions_path.is_absolute() {
        return Err(invalid("Classification decision journal must be absolute"));
    }
    if !output_directory.is_absolute() {
        return Err(invalid("Classification output directory must be absolute"));
    }
    fs::create_dir_all(output_directory).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create classification output directory",
            error,
        )
    })?;
    let output_directory = crate::audit::resolve_write_path(output_directory)?;
    let active_path = crate::audit::resolve_write_path(&output_directory.join("active-pass.json"))?;
    let transaction = FileTransaction::open(&active_path, clock)?;
    let previous = transaction
        .read_bytes()?
        .map(|bytes| parse_active_pass(&bytes))
        .transpose()?;
    let next_number = previous
        .as_ref()
        .map_or(1, |pass| pass.pass_number.saturating_add(1));
    let (pass_number, pass_id, pass_directory) =
        reserve_pass_directory(&output_directory, next_number)?;

    let artifact_bytes = read_required_bytes(artifact_path, clock)?;
    let artifact = parse_artifact_bytes(&artifact_bytes, artifact_path)?;
    if artifact.get("kind").and_then(Value::as_str) != Some("consolidated") {
        return Err(invalid("Audit requires a consolidated artifact"));
    }
    let journal = read_journal(decisions_path, clock)?;
    let eligibility = classification_eligibility(&artifact, &journal)?;

    let scope_bytes = read_required_bytes(scope_path, clock)?;
    if scope_bytes.is_empty() {
        return Err(invalid("Classification scope is empty"));
    }
    let review_manifest_bytes = read_required_bytes(manifest_path, clock)?;
    let review_manifest = review_work::parse_manifest_bytes_with_scope(
        manifest_path,
        &review_manifest_bytes,
        scope_path,
        &scope_bytes,
        clock,
    )?;
    let focus_area_paths = used_focus_area_paths(review_manifest.as_value())?;
    let context = context_path
        .map(|path| {
            let bytes = read_required_bytes(path, clock)?;
            _ = parse_capture_bytes(&bytes)?;
            digest(path, &bytes)
        })
        .transpose()?;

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

    let staged_directory = pass_directory.join("staged");
    fs::create_dir_all(&staged_directory).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create classification staging directory",
            error,
        )
    })?;
    let shard_inputs = eligibility.eligible_findings;
    let partitions = partition_findings(&shard_inputs, max_items.get(), max_bytes.get());
    let pass_manifest_path = pass_directory.join("manifest.json");
    let mut reserved_outputs =
        Vec::with_capacity(partitions.len().saturating_mul(2).saturating_add(2));
    reserved_outputs.push(active_path.clone());
    reserved_outputs.push(pass_manifest_path.clone());
    for index in 0..partitions.len() {
        let shard_id = format!("shard-{:03}", index.saturating_add(1));
        reserved_outputs.push(pass_directory.join(format!("{shard_id}.json")));
        reserved_outputs.push(staged_directory.join(format!("{shard_id}-decisions.json")));
    }
    for input in [artifact_path, decisions_path, manifest_path, scope_path]
        .into_iter()
        .chain(context_path)
        .chain(focus_area_paths.iter().map(PathBuf::as_path))
    {
        for output in &reserved_outputs {
            crate::audit::reject_same_file(output, input)?;
        }
    }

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
        scope: digest(scope_path, &scope_bytes)?,
        context,
        focus_areas,
    };
    let manifest = ClassificationShardManifest {
        schema_version: 1,
        pass_id: pass_id.clone(),
        active_pass_path: path_text(&active_path)?.to_owned(),
        decisions_path: path_text(decisions_path)?.to_owned(),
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
        pass_id,
        manifest_path: path_text(&pass_manifest_path)?.to_owned(),
        manifest_sha256,
        decisions_path: manifest.decisions_path.clone(),
    };
    transaction.write_bytes(&serde_json::to_vec_pretty(&active)?)?;
    Ok(serde_json::to_value(manifest)?)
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

/// Resolves one active shard bound to an immutable review scope.
///
/// Assignment preparation uses this stricter boundary so a worker cannot be
/// created from a retired pass or from a shard belonging to another manifest.
pub(crate) fn resolve_shard_for_assignment(
    shard_manifest_path: &Path,
    shard_id: &str,
    review_work_manifest_path: &Path,
    scope_path: &Path,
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
    let manifest_path = normalized_path(shard_manifest_path)?;
    verify_commit_bindings(
        &manifest,
        &bytes,
        manifest_path.as_ref(),
        Path::new(&manifest.decisions_path),
        &shard,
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
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let manifest_path = normalized_path(manifest_path)?;
    let decisions_path = normalized_path(decisions_path)?;
    if normalized_path(Path::new(&manifest.decisions_path))? != decisions_path {
        return Err(invalid(
            "Shard manifest belongs to a different decision journal",
        ));
    }
    let expected_active = expected_active_pass_path(manifest, manifest_path.as_ref())?;
    let active_bytes = read_required_bytes(&expected_active, clock)?;
    let active = parse_active_pass(&active_bytes)?;
    if active.pass_id != manifest.pass_id
        || normalized_path(Path::new(&active.manifest_path))? != manifest_path
        || active.manifest_sha256 != bytes_hash(manifest_bytes)
        || normalized_path(Path::new(&active.decisions_path))? != decisions_path
    {
        return Err(invalid("Classification pass is stale or retired"));
    }
    verify_digest(&manifest.inputs.artifact, clock)?;
    verify_digest(&manifest.inputs.review_work_manifest, clock)?;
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
fn reserve_pass_directory(
    output_directory: &Path,
    initial: u64,
) -> Result<(u64, String, PathBuf), AppError> {
    let mut number = initial.max(1);
    loop {
        let pass_id = format!("pass-{number:03}");
        let directory = output_directory.join(&pass_id);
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
    if manifest.schema_version != 1
        || !valid_pass_id(&manifest.pass_id)
        || !valid_text(&manifest.active_pass_path)
        || !valid_text(&manifest.decisions_path)
        || manifest.max_items == 0
        || manifest.max_bytes == 0
    {
        return Err(invalid("Unsupported classification shard manifest version"));
    }
    validate_input_digest(&manifest.inputs.artifact)?;
    validate_input_digest(&manifest.inputs.review_work_manifest)?;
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
            schema_version: 1,
            pass_id: "pass-1000".into(),
            active_pass_path: "active-pass.json".into(),
            decisions_path: "decisions.json".into(),
            inputs: ClassificationInputs {
                artifact: InputDigest {
                    path: "artifact.json".into(),
                    sha256: "A".repeat(64),
                },
                review_work_manifest: InputDigest {
                    path: "manifest.json".into(),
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
}
