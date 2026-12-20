//! Prepares and verifies the user-scoped focus-area queue for one assessment.

use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_assessment::{FocusAreaBinding, FocusAreaRef, Inventory};
use ss_ai_runtime::FileTransaction;
use ss_ai_review_workflow::focus_area_consumer::{
    VerifiedUserFocusAreas, focus_area_applies_to_paths, load_verified_user_focus_areas,
};

use crate::Clock;
use crate::error::fail;

/// Maximum number of focus areas evaluated by one shared evidence worker.
/// Confirmed Phase 2 B bound; larger batches would dilute focused guideline evaluation.
pub(crate) const FOCUS_AREA_BATCH_SIZE: usize = ss_ai_assessment::FOCUS_AREA_BATCH_SIZE;
/// Maximum combined focus-area document bytes, except an individual oversized document.
/// Confirmed Phase 2 context bound; one area remains eligible because it cannot be split.
pub(crate) const FOCUS_AREA_BATCH_BYTES: usize = 48 * 1024;
/// Maximum simultaneously owned batch attempts.
/// Confirmed Phase 2 P bound; the journal remains the serialization point above this limit.
pub(crate) const MAX_FOCUS_AREA_BATCH_WORKERS: usize = 16;

/// Associates one deterministic batch with the exact byte inputs that created it.
type FocusAreaPacking = (Vec<FocusAreaRef>, Vec<usize>);

/// Records the immutable queue of bounded focus-area inputs.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FocusAreaBatchPlan {
    /// Digest of the PR evidence snapshot owned by every attempt.
    pub(crate) snapshot_digest: String,
    /// Deterministic contiguous queue batches.
    pub(crate) batches: Vec<FocusAreaBatchRecord>,
}

/// Binds one contiguous queue position to immutable focus-area bytes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FocusAreaBatchRecord {
    /// Stable queue identifier, independent of replacement attempts.
    pub(crate) batch_id: String,
    /// Contiguous bound focus-area references.
    pub(crate) focus_areas: Vec<FocusAreaRef>,
    /// Prepared byte sizes aligned with `focus_areas`, including exact packing boundaries.
    pub(crate) focus_area_byte_sizes: Vec<usize>,
}

/// Identifies one private attempt outside the shared run journal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FocusAreaBatchAttempt {
    /// Monotonic batch-local ownership identifier.
    pub(crate) attempt_id: String,
    /// Digest of the canonical assignment payload.
    pub(crate) assignment_digest: String,
    /// Write-once absolute assignment artifact.
    pub(crate) assignment_path: String,
    /// Worker-owned draft verdict path.
    pub(crate) draft_verdict_path: String,
    /// Private worker output path.
    pub(crate) verdict_path: String,
}

/// Derives the create-once marker for an explicitly failed worker attempt.
pub(crate) fn attempt_failure_path(attempt: &FocusAreaBatchAttempt) -> PathBuf {
    Path::new(&attempt.assignment_path)
        .with_file_name(format!("{}-failed.json", attempt.attempt_id))
}

/// Immutable payload passed to one batch worker.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FocusAreaBatchAssignmentPayload {
    /// Absolute run path that owns the attempt journal.
    run_path: String,
    /// Pull-request identity selected inside the run.
    pull_request_id: u32,
    /// Identity of the captured PR comparison.
    snapshot_digest: String,
    /// Stable queue batch identifier.
    batch_id: String,
    /// Monotonic batch-local attempt identifier.
    attempt_id: String,
    /// Per-attempt worker draft destination.
    draft_verdict_path: String,
    /// Bound focus-area documents in queue order.
    focus_areas: Vec<FocusAreaRef>,
    /// Eligible self-authored request count workers may skip only when empty.
    self_request_count: usize,
    /// Exact digest of the all-surface immutable request extraction.
    self_requests_digest: String,
}

/// Write-once assignment envelope for one private worker attempt.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FocusAreaBatchAssignment {
    /// Assignment artifact schema recognized by batch workers.
    schema_version: u32,
    /// Snapshot-bound worker input whose canonical bytes produce the digest.
    payload: FocusAreaBatchAssignmentPayload,
    /// Digest of `payload` bytes copied into the authority ledger.
    assignment_digest: String,
}

impl FocusAreaBatchPlan {
    /// Builds deterministic batch records from verified documents.
    pub(crate) fn prepare(
        snapshot_digest: &str,
        binding: &FocusAreaBinding,
    ) -> Result<Self, AppError> {
        let batches = pack_focus_area_documents(&binding.focus_areas)?
            .into_iter()
            .enumerate()
            .map(
                |(index, (focus_areas, focus_area_byte_sizes))| FocusAreaBatchRecord {
                    batch_id: format!("batch-{:03}", index.saturating_add(1)),
                    focus_areas,
                    focus_area_byte_sizes,
                },
            )
            .collect();
        Ok(Self {
            snapshot_digest: snapshot_digest.to_owned(),
            batches,
        })
    }

    /// Confirms that a replacement preparation preserves immutable queue structure.
    pub(crate) fn same_definition(&self, prepared: &Self) -> bool {
        self.snapshot_digest == prepared.snapshot_digest
            && self.batches.len() == prepared.batches.len()
            && self
                .batches
                .iter()
                .zip(&prepared.batches)
                .all(|(existing, prepared)| {
                    existing.batch_id == prepared.batch_id
                        && existing.focus_areas == prepared.focus_areas
                        && existing.focus_area_byte_sizes == prepared.focus_area_byte_sizes
                })
    }

    /// Validates monotonic attempt and assignment invariants from durable state.
    pub(crate) fn validate(
        &self,
        snapshot_digest: &str,
        binding: &FocusAreaBinding,
    ) -> Result<(), AppError> {
        let expected = Self::prepare(snapshot_digest, binding)?;
        if !self.same_definition(&expected) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Focus-area batch dispatch disagrees with its binding",
            ));
        }
        for (index, (batch, expected)) in self.batches.iter().zip(&expected.batches).enumerate() {
            if batch.focus_areas != expected.focus_areas
                || batch.focus_area_byte_sizes != expected.focus_area_byte_sizes
                || batch.batch_id != format!("batch-{:03}", index.saturating_add(1))
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Focus-area batch partition changed",
                ));
            }
        }
        Ok(())
    }
}

/// Binds only verified focus areas applicable to either side of each changed path.
pub(crate) fn verify(
    focus_session: &Path,
    clock: &dyn Clock,
) -> Result<VerifiedUserFocusAreas, AppError> {
    load_verified_user_focus_areas(focus_session, clock)
}

/// Filters a verified preparation against the captured comparison's exact paths.
pub(crate) fn prepare_binding(
    verified: &VerifiedUserFocusAreas,
    inventory: &Inventory,
) -> Result<FocusAreaBinding, AppError> {
    let changed_paths = inventory
        .changes
        .iter()
        .flat_map(|change| {
            change
                .old
                .iter()
                .chain(change.new.iter())
                .map(|side| side.path.as_str())
        })
        .collect::<Vec<_>>();
    let mut focus_areas = Vec::new();
    let mut excluded_focus_area_ids = Vec::new();
    for focus_area in &verified.focus_areas {
        if focus_area_applies_to_paths(Some(&focus_area.applicability_map), &changed_paths)? {
            focus_areas.push(FocusAreaRef {
                focus_area_id: focus_area.id.clone(),
                title: focus_area.title.clone(),
                file_path: focus_area
                    .file_path
                    .to_str()
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Focus-area path is not valid UTF-8",
                        )
                    })?
                    .to_owned(),
                file_sha256: focus_area.file_sha256.clone(),
                chapter_ids: focus_area.chapter_ids.clone(),
            });
        } else {
            excluded_focus_area_ids.push(focus_area.id.clone());
        }
    }
    focus_areas.sort_by(|left, right| left.focus_area_id.cmp(&right.focus_area_id));
    excluded_focus_area_ids.sort();
    Ok(FocusAreaBinding {
        source_digest: verified.source_digest.clone(),
        focus_areas,
        excluded_focus_area_ids,
    })
}

/// Confirms an existing assessment remains bound to the requested verified set.
pub(crate) fn binding_matches(
    existing: &FocusAreaBinding,
    verified: &VerifiedUserFocusAreas,
    inventory: &Inventory,
) -> Result<bool, AppError> {
    let regenerated = prepare_binding(verified, inventory)?;
    if existing.source_digest != regenerated.source_digest {
        return Ok(false);
    }
    let identity = |binding: &FocusAreaBinding| {
        let mut files = binding
            .focus_areas
            .iter()
            .map(|focus_area| {
                let file_name = Path::new(&focus_area.file_path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_owned();
                (file_name, focus_area.file_sha256.clone())
            })
            .collect::<Vec<_>>();
        files.sort();
        files
    };
    Ok(identity(existing) == identity(&regenerated))
}

/// Packs verified focus-area files into deterministic bounded contiguous batches.
pub(crate) fn pack_focus_areas(
    focus_areas: &[FocusAreaRef],
) -> Result<Vec<Vec<FocusAreaRef>>, AppError> {
    Ok(pack_focus_area_documents(focus_areas)?
        .into_iter()
        .map(|(focus_areas, _)| focus_areas)
        .collect())
}

/// Reads and verifies focus-area bytes before recording their exact packing inputs.
fn pack_focus_area_documents(
    focus_areas: &[FocusAreaRef],
) -> Result<Vec<FocusAreaPacking>, AppError> {
    let documents = focus_areas
        .iter()
        .map(|focus_area| {
            let bytes = fs::read(&focus_area.file_path)?;
            verify_focus_area_digest(focus_area, &bytes)?;
            if bytes.len() > FOCUS_AREA_BATCH_BYTES {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "A focus-area document exceeds the bounded batch input size",
                ));
            }
            Ok((focus_area, bytes.len()))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    Ok(pack_focus_area_records(&documents))
}

/// Partitions already measured focus areas without consulting filesystem state.
fn pack_focus_area_records(focus_areas: &[(&FocusAreaRef, usize)]) -> Vec<FocusAreaPacking> {
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut sizes = Vec::new();
    let mut batch_bytes = 0_usize;
    for (focus_area, bytes) in focus_areas {
        if !batch.is_empty()
            && (batch.len() >= FOCUS_AREA_BATCH_SIZE
                || batch_bytes.saturating_add(*bytes) > FOCUS_AREA_BATCH_BYTES)
        {
            batches.push((std::mem::take(&mut batch), std::mem::take(&mut sizes)));
            batch_bytes = 0;
        }
        batch_bytes = batch_bytes.saturating_add(*bytes);
        batch.push((*focus_area).clone());
        sizes.push(*bytes);
    }
    if !batch.is_empty() {
        batches.push((batch, sizes));
    }
    batches
}

/// Publishes an assignment revision before its ledger authority is committed.
#[expect(
    clippy::too_many_arguments,
    reason = "All snapshot, batch, request, and authority identities stay explicit at assignment publication"
)]
pub(crate) fn publish_attempt_assignment(
    state_path: &Path,
    clock: &dyn Clock,
    pull_request_id: u32,
    snapshot_digest: &str,
    batch: &FocusAreaBatchRecord,
    revision: usize,
    self_request_count: usize,
    self_requests_digest: &str,
) -> Result<FocusAreaBatchAttempt, AppError> {
    if !state_path.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "State path must be absolute for a focus-area assignment",
        ));
    }
    let attempt_id = format!("{}-attempt-{revision:03}", batch.batch_id);
    let directory = state_path
        .parent()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "State path lacks a parent directory",
            )
        })?
        .join("fa-batches")
        .join(snapshot_digest);
    let draft_verdict_path = directory.join(format!("{attempt_id}-draft.json"));
    let payload = FocusAreaBatchAssignmentPayload {
        run_path: state_path.to_str().map(str::to_owned).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Focus-area run path is not valid UTF-8",
            )
        })?,
        pull_request_id,
        snapshot_digest: snapshot_digest.to_owned(),
        batch_id: batch.batch_id.clone(),
        attempt_id: attempt_id.clone(),
        draft_verdict_path: draft_verdict_path.to_string_lossy().into_owned(),
        focus_areas: batch.focus_areas.clone(),
        self_request_count,
        self_requests_digest: self_requests_digest.to_owned(),
    };
    let assignment_bytes = serde_json::to_vec(&payload)?;
    let assignment_digest = format!("{:x}", Sha256::digest(&assignment_bytes));
    let assignment = FocusAreaBatchAssignment {
        // Schema 5 includes the worker-owned draft path in the immutable assignment.
        schema_version: 5,
        payload,
        assignment_digest: assignment_digest.clone(),
    };
    let path = directory.join(format!("{attempt_id}.json"));
    let transaction = FileTransaction::open(&path, clock)?;
    if transaction.read_bytes()?.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Focus-area assignment revision already exists: {attempt_id}"),
        ));
    }
    transaction.write_bytes(&serde_json::to_vec_pretty(&assignment)?)?;
    Ok(FocusAreaBatchAttempt {
        attempt_id: attempt_id.clone(),
        assignment_digest,
        assignment_path: path.to_str().map(str::to_owned).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Focus-area assignment path is not valid UTF-8",
            )
        })?,
        verdict_path: directory
            .join(format!("{attempt_id}-verdict.json"))
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Focus-area verdict path is not valid UTF-8",
                )
            })?,
        draft_verdict_path: draft_verdict_path
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Focus-area draft path is not valid UTF-8",
                )
            })?,
    })
}

/// Resolves the next monotonic revision while retaining any pre-crash orphan.
pub(crate) fn next_attempt_revision(
    state_path: &Path,
    snapshot_digest: &str,
    batch: &FocusAreaBatchRecord,
) -> Result<usize, AppError> {
    let mut revision = 1_usize;
    loop {
        let directory = state_path
            .parent()
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "State path lacks a parent directory",
                )
            })?
            .join("fa-batches")
            .join(snapshot_digest);
        let candidate = directory.join(format!("{}-attempt-{revision:03}.json", batch.batch_id));
        if !candidate.try_exists()? {
            return Ok(revision);
        }
        revision = revision.saturating_add(1);
    }
}

/// Finds the latest immutable attempt whose private output may be ready.
pub(crate) fn latest_attempt(
    state_path: &Path,
    snapshot_digest: &str,
    batch: &FocusAreaBatchRecord,
) -> Result<Option<FocusAreaBatchAttempt>, AppError> {
    let directory = state_path
        .parent()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "State path lacks a parent directory",
            )
        })?
        .join("fa-batches")
        .join(snapshot_digest);
    if !directory.try_exists()? {
        return Ok(None);
    }
    let prefix = format!("{}-attempt-", batch.batch_id);
    let mut attempts = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let parsed = (|| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let revision = name.strip_prefix(&prefix)?.strip_suffix(".json")?;
            let revision = revision.parse::<usize>().ok()?;
            Some((revision, entry.path()))
        })();
        if let Some(attempt) = parsed {
            attempts.push(attempt);
        }
    }
    attempts.sort_by_key(|(revision, _)| *revision);
    let Some((revision, assignment_path)) = attempts.pop() else {
        return Ok(None);
    };
    let bytes = fs::read(&assignment_path)?;
    let assignment: FocusAreaBatchAssignment = serde_json::from_slice(&bytes)?;
    let attempt_id = format!("{prefix}{revision:03}");
    Ok(Some(FocusAreaBatchAttempt {
        attempt_id,
        assignment_digest: assignment.assignment_digest,
        assignment_path: assignment_path.to_string_lossy().into_owned(),
        draft_verdict_path: assignment_path
            .with_file_name(format!("{prefix}{revision:03}-draft.json"))
            .to_string_lossy()
            .into_owned(),
        verdict_path: assignment_path
            .with_file_name(format!("{prefix}{revision:03}-verdict.json"))
            .to_string_lossy()
            .into_owned(),
    }))
}

/// Revalidates the write-once assignment against its current journal authority.
pub(crate) fn verify_attempt_assignment(
    state_path: &Path,
    pull_request_id: u32,
    snapshot_digest: &str,
    batch: &FocusAreaBatchRecord,
    attempt: &FocusAreaBatchAttempt,
) -> Result<(), AppError> {
    let bytes = fs::read(&attempt.assignment_path)?;
    let assignment: FocusAreaBatchAssignment = serde_json::from_slice(&bytes).map_err(|error| {
        crate::error::caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Malformed focus-area batch assignment".to_owned(),
            error,
        )
    })?;
    let payload_bytes = serde_json::to_vec(&assignment.payload)?;
    if assignment.schema_version != 5
        || assignment.assignment_digest != attempt.assignment_digest
        || format!("{:x}", Sha256::digest(&payload_bytes)) != attempt.assignment_digest
        || assignment.payload.run_path != state_path.to_string_lossy()
        || assignment.payload.pull_request_id != pull_request_id
        || assignment.payload.snapshot_digest != snapshot_digest
        || assignment.payload.batch_id != batch.batch_id
        || assignment.payload.attempt_id != attempt.attempt_id
        || assignment.payload.draft_verdict_path != attempt.draft_verdict_path
        || assignment.payload.focus_areas != batch.focus_areas
        || !Path::new(&attempt.verdict_path).is_absolute()
        || !Path::new(&attempt.draft_verdict_path).is_absolute()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area assignment no longer matches its journal authority",
        ));
    }
    Ok(())
}

/// Verifies a live complete focus-area file and returns one bounded UTF-8 page.
pub(crate) fn read_focus_area(
    focus_area: &FocusAreaRef,
    offset: usize,
    limit: usize,
) -> Result<Value, AppError> {
    if limit == 0 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area read limit must be non-zero",
        ));
    }
    let bytes = fs::read(&focus_area.file_path)?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if digest != focus_area.file_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area file changed after assessment preparation",
        ));
    }
    focus_area_page(focus_area, std::str::from_utf8(&bytes)?, offset, limit)
}

/// Bounds one focus-area page by characters and its serialized response size.
fn focus_area_page(
    focus_area: &FocusAreaRef,
    document: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, AppError> {
    // Match the evidence reader's tool-response transport ceiling.
    const RESPONSE_BYTES: usize = 16_384;

    let total_characters = document.chars().count();
    if offset > total_characters {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area read offset exceeds file length",
        ));
    }

    let remaining: String = document.chars().skip(offset).take(limit).collect();
    let mut take_characters = remaining.chars().count();
    loop {
        let text: String = remaining.chars().take(take_characters).collect();
        let next_offset = offset.saturating_add(take_characters);
        let complete = next_offset >= total_characters;
        let payload = json!({
            "focusAreaId": focus_area.focus_area_id,
            "fileSha256": focus_area.file_sha256,
            "offset": offset,
            "nextOffset": if complete { None } else { Some(next_offset) },
            "totalCharacters": total_characters,
            "complete": complete,
            "text": text
        });
        // The CLI appends one newline after every JSON response.
        if serde_json::to_vec(&payload)?.len().saturating_add(1) <= RESPONSE_BYTES {
            return Ok(payload);
        }
        if take_characters <= 1 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Focus-area page exceeds the response limit",
            ));
        }
        take_characters /= 2;
    }
}

/// Verifies and packs every focus-area document for one shared batch read page.
pub(crate) fn read_focus_area_batch(
    batch: &FocusAreaBatchRecord,
    snapshot_digest: &str,
    attempt_id: &str,
    assignment_digest: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, AppError> {
    if limit == 0 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area batch read limit must be non-zero",
        ));
    }
    if batch.focus_area_byte_sizes.len() != batch.focus_areas.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area batch packing sizes are incomplete",
        ));
    }
    let mut document = String::new();
    for (focus_area, persisted_byte_size) in
        batch.focus_areas.iter().zip(&batch.focus_area_byte_sizes)
    {
        let bytes = fs::read(&focus_area.file_path)?;
        verify_focus_area_digest(focus_area, &bytes)?;
        if bytes.len() != *persisted_byte_size {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Focus-area file length changed after assessment preparation",
            ));
        }
        if !document.is_empty() {
            document.push('\n');
        }
        document.push_str("=== ");
        document.push_str(&focus_area.focus_area_id);
        document.push_str(" (fileSha256=");
        document.push_str(&focus_area.file_sha256);
        document.push_str(") ===\n");
        document.push_str(std::str::from_utf8(&bytes)?);
    }
    batch_page(
        batch,
        snapshot_digest,
        attempt_id,
        assignment_digest,
        &document,
        offset,
        limit,
    )
}

fn verify_focus_area_digest(focus_area: &FocusAreaRef, bytes: &[u8]) -> Result<(), AppError> {
    let digest = format!("{:x}", Sha256::digest(bytes));
    if digest != focus_area.file_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area file changed after assessment preparation",
        ));
    }
    Ok(())
}

fn batch_page(
    batch: &FocusAreaBatchRecord,
    snapshot_digest: &str,
    attempt_id: &str,
    assignment_digest: &str,
    document: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, AppError> {
    let total_characters = document.chars().count();
    if offset > total_characters {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area batch read offset exceeds combined document length",
        ));
    }
    let remaining: String = document.chars().skip(offset).take(limit).collect();
    let mut take_characters = remaining.chars().count();
    loop {
        let text: String = remaining.chars().take(take_characters).collect();
        let next_offset = offset.saturating_add(take_characters);
        let complete = next_offset >= total_characters;
        let payload = json!({
            "snapshotDigest": snapshot_digest,
            "batchId": batch.batch_id,
            "attemptId": attempt_id,
            "assignmentDigest": assignment_digest,
            "offset": offset,
            "nextOffset": if complete { None } else { Some(next_offset) },
            "totalCharacters": total_characters,
            "complete": complete,
            "text": text
        });
        if serde_json::to_vec(&payload)?.len().saturating_add(1) <= FOCUS_AREA_BATCH_BYTES {
            return Ok(payload);
        }
        if take_characters <= 1 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Focus-area batch page identity exceeds the response limit",
            ));
        }
        take_characters /= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_plan_has_only_immutable_inputs() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("focus-rules.md");
        fs::write(&path, "rule").unwrap();
        let focus_area = FocusAreaRef {
            focus_area_id: "rules".to_owned(),
            title: "Rules".to_owned(),
            file_path: path.to_string_lossy().into_owned(),
            file_sha256: format!("{:x}", Sha256::digest(b"rule")),
            chapter_ids: vec!["rules".to_owned()],
        };
        let plan = FocusAreaBatchPlan::prepare(
            "snapshot",
            &FocusAreaBinding {
                source_digest: "source".to_owned(),
                focus_areas: vec![focus_area],
                excluded_focus_area_ids: Vec::new(),
            },
        )
        .unwrap();
        let serialized = serde_json::to_value(plan).unwrap();
        let batch = serialized
            .get("batches")
            .and_then(Value::as_array)
            .and_then(|batches| batches.first())
            .and_then(Value::as_object)
            .unwrap();

        assert!(batch.get("attempts").is_none());
        assert!(batch.get("accepted").is_none());
    }

    #[test]
    fn oversized_focus_area_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("focus-oversized.md");
        let bytes = vec![b'x'; FOCUS_AREA_BATCH_BYTES.saturating_add(1)];
        fs::write(&path, &bytes).unwrap();
        let focus_area = FocusAreaRef {
            focus_area_id: "oversized".to_owned(),
            title: "Oversized".to_owned(),
            file_path: path.to_string_lossy().into_owned(),
            file_sha256: format!("{:x}", Sha256::digest(&bytes)),
            chapter_ids: vec!["rules".to_owned()],
        };

        _ = FocusAreaBatchPlan::prepare(
            "snapshot",
            &FocusAreaBinding {
                source_digest: "source".to_owned(),
                focus_areas: vec![focus_area],
                excluded_focus_area_ids: Vec::new(),
            }
        )
        .unwrap_err();
    }
}
