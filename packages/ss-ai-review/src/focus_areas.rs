//! Prepares and verifies the user-scoped focus-area queue for one assessment.

use std::fs;
use std::io::Write;
use std::path::Path;

use ohno::AppError;
use serde::Deserializer;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_assessment::{FocusAreaBatchVerdict, FocusAreaBinding, FocusAreaRef, Inventory};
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

/// Records one immutable focus-area batch and every attempt created for it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FocusAreaBatchDispatch {
    /// Digest of the PR evidence snapshot owned by every attempt.
    pub(crate) snapshot_digest: String,
    /// Deterministic contiguous queue batches.
    pub(crate) batches: Vec<FocusAreaBatchRecord>,
}

/// Owns the focus areas and append-only attempt history for one queue position.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FocusAreaBatchRecord {
    /// Stable queue identifier, independent of replacement attempts.
    pub(crate) batch_id: String,
    /// Contiguous bound focus-area references.
    pub(crate) focus_areas: Vec<FocusAreaRef>,
    /// Prepared byte sizes aligned with `focus_areas`, including exact packing boundaries.
    pub(crate) focus_area_byte_sizes: Vec<usize>,
    /// Monotonic write-once attempt history.
    pub(crate) attempts: Vec<FocusAreaBatchAttempt>,
    /// Whether queue-order acceptance consumed this batch or short-circuited it.
    #[serde(deserialize_with = "required_nullable")]
    pub(crate) accepted: Option<FocusAreaBatchAccepted>,
    /// Focus-area identifiers committed from this batch in queue order.
    pub(crate) accepted_focus_area_ids: Vec<String>,
    /// Focus-area identifiers retired without semantic acceptance after short-circuit.
    pub(crate) short_circuited_focus_area_ids: Vec<String>,
}

/// Describes how the coordinator retired one batch.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum FocusAreaBatchAccepted {
    Verdict,
    ShortCircuited,
}

/// Durable ownership state for one batch attempt.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum FocusAreaBatchAttemptState {
    Pending,
    Dispatching,
    Active,
    Uncertain,
    Completed,
    Failed,
    ShortCircuited,
    Abandoned,
}

/// Explicit terminal disposition for a worker attempt that cannot continue.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum FocusAreaBatchReconcileOutcome {
    Failed,
    Uncertain,
    Abandoned,
}

/// Binds an immutable assignment revision to a worker and its staged result.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FocusAreaBatchAttempt {
    /// Monotonic batch-local ownership identifier.
    pub(crate) attempt_id: String,
    /// Digest of the canonical assignment payload.
    pub(crate) assignment_digest: String,
    /// Write-once absolute assignment artifact.
    pub(crate) assignment_path: String,
    /// Current lifecycle state.
    pub(crate) state: FocusAreaBatchAttemptState,
    /// Eligible request count bound into the worker assignment.
    pub(crate) self_request_count: usize,
    /// Digest of the complete immutable request extraction bound to this attempt.
    pub(crate) self_requests_digest: String,
    /// Validated worker result retained until queue-order acceptance.
    #[serde(deserialize_with = "required_nullable")]
    pub(crate) verdict: Option<FocusAreaBatchVerdict>,
    /// Exact character ranges of the immutable self-request document delivered to this attempt.
    #[serde(default)]
    pub(crate) self_requests_delivered_ranges: Vec<DeliveredCharacterRange>,
}

/// One native delivery receipt for a half-open document character range.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DeliveredCharacterRange {
    /// Snapshot captured by the assignment that owns this delivery.
    pub(crate) snapshot_digest: String,
    /// Stable queue batch that owns this delivery.
    pub(crate) batch_id: String,
    /// Exact assignment revision that owns this delivery.
    pub(crate) attempt_id: String,
    /// Canonical assignment digest that owns this delivery.
    pub(crate) assignment_digest: String,
    /// First delivered character, inclusive.
    pub(crate) start: usize,
    /// End of the delivered character range, exclusive.
    pub(crate) end: usize,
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
    /// Bound focus-area documents in queue order.
    focus_areas: Vec<FocusAreaRef>,
    /// Eligible self-authored request count workers may skip only when empty.
    self_request_count: usize,
    /// Exact digest of the all-surface immutable request extraction.
    self_requests_digest: String,
}

/// Write-once assignment envelope committed through the durable dispatch ledger.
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

impl FocusAreaBatchDispatch {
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
                    attempts: Vec::new(),
                    accepted: None,
                    accepted_focus_area_ids: Vec::new(),
                    short_circuited_focus_area_ids: Vec::new(),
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

    /// Counts attempts that currently own bounded concurrency capacity.
    pub(crate) fn live_attempt_count(&self) -> usize {
        self.batches
            .iter()
            .filter_map(|batch| batch.attempts.last())
            .filter(|attempt| {
                matches!(
                    attempt.state,
                    FocusAreaBatchAttemptState::Dispatching
                        | FocusAreaBatchAttemptState::Active
                        | FocusAreaBatchAttemptState::Uncertain
                )
            })
            .count()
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
            let all_ids = batch
                .focus_areas
                .iter()
                .map(|area| area.focus_area_id.as_str())
                .collect::<Vec<_>>();
            let accepted_ids = batch
                .accepted_focus_area_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            let short_ids = batch
                .short_circuited_focus_area_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            match batch.accepted {
                Some(FocusAreaBatchAccepted::Verdict)
                    if !batch.attempts.last().is_some_and(|attempt| {
                        attempt.state == FocusAreaBatchAttemptState::Completed
                    }) =>
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Accepted focus-area batch lacks a completed attempt",
                    ));
                }
                Some(FocusAreaBatchAccepted::ShortCircuited)
                    if batch.attempts.last().is_some_and(|attempt| {
                        !matches!(
                            attempt.state,
                            FocusAreaBatchAttemptState::ShortCircuited
                                | FocusAreaBatchAttemptState::Completed
                                | FocusAreaBatchAttemptState::Failed
                                | FocusAreaBatchAttemptState::Abandoned
                        )
                    }) =>
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Short-circuited focus-area batch retains a live attempt",
                    ));
                }
                None
                | Some(FocusAreaBatchAccepted::Verdict | FocusAreaBatchAccepted::ShortCircuited) => {
                }
            }

            let valid_acceptance = match batch.accepted {
                None => accepted_ids.is_empty() && short_ids.is_empty(),
                Some(FocusAreaBatchAccepted::Verdict) => {
                    !accepted_ids.is_empty()
                        && all_ids.get(..accepted_ids.len()) == Some(accepted_ids.as_slice())
                        && all_ids.get(accepted_ids.len()..) == Some(short_ids.as_slice())
                }
                Some(FocusAreaBatchAccepted::ShortCircuited) => {
                    accepted_ids.is_empty() && short_ids == all_ids
                }
            };
            if !valid_acceptance {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Focus-area batch acceptance partition is invalid",
                ));
            }
            let mut previous_revision = 0_usize;
            for attempt in &batch.attempts {
                let prefix = format!("{}-attempt-", batch.batch_id);
                let revision = attempt
                    .attempt_id
                    .strip_prefix(&prefix)
                    .and_then(|revision| revision.parse::<usize>().ok())
                    .unwrap_or(0);
                if revision <= previous_revision
                    || !Path::new(&attempt.assignment_path).is_absolute()
                    || !is_sha256_hex(&attempt.assignment_digest)
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Invalid focus-area batch attempt revision",
                    ));
                }
                if attempt.self_requests_delivered_ranges.iter().any(|range| {
                    range.snapshot_digest != self.snapshot_digest
                        || range.batch_id != batch.batch_id
                        || range.attempt_id != attempt.attempt_id
                        || range.assignment_digest != attempt.assignment_digest
                        || range.start > range.end
                }) {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Focus-area self-request receipt has another assignment identity",
                    ));
                }
                previous_revision = revision;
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

/// Records one delivered character range without accepting an unbounded receipt.
#[expect(
    clippy::too_many_arguments,
    reason = "The complete snapshot, batch, attempt, and assignment binding stays explicit at the receipt boundary"
)]
pub(crate) fn record_self_request_delivery(
    attempt: &mut FocusAreaBatchAttempt,
    snapshot_digest: &str,
    batch_id: &str,
    attempt_id: &str,
    assignment_digest: &str,
    start: usize,
    end: usize,
    total: usize,
) -> Result<(), AppError> {
    if attempt_id != attempt.attempt_id || assignment_digest != attempt.assignment_digest {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Self-request receipt is not owned by the supplied assignment attempt",
        ));
    }
    if start > end || end > total {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Self-request delivery range is outside the immutable document",
        ));
    }
    attempt
        .self_requests_delivered_ranges
        .push(DeliveredCharacterRange {
            snapshot_digest: snapshot_digest.to_owned(),
            batch_id: batch_id.to_owned(),
            attempt_id: attempt_id.to_owned(),
            assignment_digest: assignment_digest.to_owned(),
            start,
            end,
        });
    attempt
        .self_requests_delivered_ranges
        .sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<DeliveredCharacterRange> = Vec::new();
    for range in &attempt.self_requests_delivered_ranges {
        if let Some(previous) = merged.last_mut()
            && range.snapshot_digest == previous.snapshot_digest
            && range.batch_id == previous.batch_id
            && range.attempt_id == previous.attempt_id
            && range.assignment_digest == previous.assignment_digest
            && range.start <= previous.end
        {
            previous.end = previous.end.max(range.end);
            continue;
        }
        merged.push(range.clone());
    }
    attempt.self_requests_delivered_ranges = merged;
    Ok(())
}

/// Verifies that unioned native receipts cover every document character once.
pub(crate) fn complete_self_request_delivery(
    snapshot_digest: &str,
    batch: &FocusAreaBatchRecord,
    attempt: &FocusAreaBatchAttempt,
    total: usize,
) -> bool {
    attempt.self_requests_delivered_ranges.as_slice()
        == [DeliveredCharacterRange {
            snapshot_digest: snapshot_digest.to_owned(),
            batch_id: batch.batch_id.clone(),
            attempt_id: attempt.attempt_id.clone(),
            assignment_digest: attempt.assignment_digest.clone(),
            start: 0,
            end: total,
        }]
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
pub(crate) fn publish_attempt_assignment(
    state_path: &Path,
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
        focus_areas: batch.focus_areas.clone(),
        self_request_count,
        self_requests_digest: self_requests_digest.to_owned(),
    };
    let assignment_bytes = serde_json::to_vec(&payload)?;
    let assignment_digest = format!("{:x}", Sha256::digest(&assignment_bytes));
    let assignment = FocusAreaBatchAssignment {
        // Schema 3 binds request count and digest to the independent worker's scope.
        schema_version: 3,
        payload,
        assignment_digest: assignment_digest.clone(),
    };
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
    fs::create_dir_all(&directory)?;
    let path = directory.join(format!("{attempt_id}.json"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| {
            crate::error::caused_by(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Focus-area assignment revision already exists: {attempt_id}"),
                error,
            )
        })?;
    file.write_all(&serde_json::to_vec_pretty(&assignment)?)?;
    file.sync_all()?;
    Ok(FocusAreaBatchAttempt {
        attempt_id,
        assignment_digest,
        assignment_path: path.to_str().map(str::to_owned).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Focus-area assignment path is not valid UTF-8",
            )
        })?,
        state: FocusAreaBatchAttemptState::Dispatching,
        self_request_count,
        self_requests_digest: self_requests_digest.to_owned(),
        verdict: None,
        self_requests_delivered_ranges: Vec::new(),
    })
}

/// Resolves the next monotonic revision while retaining any pre-crash orphan.
pub(crate) fn next_attempt_revision(
    state_path: &Path,
    snapshot_digest: &str,
    batch: &FocusAreaBatchRecord,
) -> Result<usize, AppError> {
    let mut revision = batch.attempts.len().saturating_add(1);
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
    if assignment.schema_version != 3
        || assignment.assignment_digest != attempt.assignment_digest
        || format!("{:x}", Sha256::digest(&payload_bytes)) != attempt.assignment_digest
        || assignment.payload.run_path != state_path.to_string_lossy()
        || assignment.payload.pull_request_id != pull_request_id
        || assignment.payload.snapshot_digest != snapshot_digest
        || assignment.payload.batch_id != batch.batch_id
        || assignment.payload.attempt_id != attempt.attempt_id
        || assignment.payload.focus_areas != batch.focus_areas
        || assignment.payload.self_request_count != attempt.self_request_count
        || assignment.payload.self_requests_digest != attempt.self_requests_digest
        || !is_sha256_hex(&attempt.self_requests_digest)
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

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "The tests assert exact fields in JSON objects they construct"
    )]

    use super::*;
    use std::path::PathBuf;

    use ss_ai_assessment::{Change, Content, Disposition, FocusAreaVerdict, Side};
    use ss_ai_review_workflow::focus_area_consumer::PreparedFocusArea;

    fn focus_area() -> FocusAreaRef {
        FocusAreaRef {
            focus_area_id: "rules".to_owned(),
            title: "Rules".to_owned(),
            file_path: "focus-rules.md".to_owned(),
            file_sha256: "digest".to_owned(),
            chapter_ids: vec!["chapter".to_owned()],
        }
    }

    fn file_focus_area(root: &Path, id: &str, content: &[u8]) -> FocusAreaRef {
        let path = root.join(format!("focus-{id}.md"));
        fs::write(&path, content).unwrap();
        FocusAreaRef {
            focus_area_id: id.to_owned(),
            title: id.to_owned(),
            file_path: path.to_str().unwrap().to_owned(),
            file_sha256: format!("{:x}", Sha256::digest(content)),
            chapter_ids: vec!["chapter".to_owned()],
        }
    }

    #[test]
    fn batch_packing_respects_focus_area_and_size_bounds() {
        let root = tempfile::tempdir().unwrap();
        let small = (0..6)
            .map(|index| file_focus_area(root.path(), &format!("f{index}"), b"rule"))
            .collect::<Vec<_>>();
        assert_eq!(
            pack_focus_areas(&small)
                .unwrap()
                .iter()
                .map(Vec::len)
                .collect::<Vec<_>>(),
            vec![4, 2]
        );

        let large = (0..5)
            .map(|index| {
                file_focus_area(
                    root.path(),
                    &format!("large{index}"),
                    &vec![b'x'; 20 * 1024],
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            pack_focus_areas(&large)
                .unwrap()
                .iter()
                .map(Vec::len)
                .collect::<Vec<_>>(),
            vec![2, 2, 1]
        );

        let oversized = file_focus_area(
            root.path(),
            "oversized",
            &vec![b'x'; FOCUS_AREA_BATCH_BYTES.saturating_add(1)],
        );
        assert_eq!(pack_focus_areas(&[oversized]).unwrap()[0].len(), 1);
    }

    #[test]
    fn journal_validation_rejects_packing_size_tampering() {
        let root = tempfile::tempdir().unwrap();
        let focus_area = file_focus_area(root.path(), "rules", b"rule");
        let binding = FocusAreaBinding {
            source_digest: "source".to_owned(),
            focus_areas: vec![focus_area.clone()],
            excluded_focus_area_ids: Vec::new(),
        };
        let mut dispatch = FocusAreaBatchDispatch::prepare("snapshot", &binding).unwrap();
        dispatch.batches[0].focus_area_byte_sizes[0] = 0;
        dispatch.validate("snapshot", &binding).unwrap_err();

        dispatch.batches[0].focus_area_byte_sizes[0] = 4;
        fs::remove_file(&focus_area.file_path).unwrap();

        dispatch.validate("snapshot", &binding).unwrap_err();
        assert!(
            read_focus_area(&focus_area, 0, 1).is_err(),
            "direct reads still verify live focus-area bytes"
        );
        assert!(
            read_focus_area_batch(
                &dispatch.batches[0],
                "snapshot",
                "batch-001-attempt-001",
                &"a".repeat(64),
                0,
                1,
            )
            .is_err(),
            "batch reads still verify every assigned focus-area file"
        );
    }

    #[test]
    fn assigned_batch_read_rejects_persisted_file_length_mismatch() {
        let root = tempfile::tempdir().unwrap();
        let focus_area = file_focus_area(root.path(), "rules", b"rule");
        let binding = FocusAreaBinding {
            source_digest: "source".to_owned(),
            focus_areas: vec![focus_area],
            excluded_focus_area_ids: Vec::new(),
        };
        let mut dispatch = FocusAreaBatchDispatch::prepare("snapshot", &binding).unwrap();
        dispatch.batches[0].focus_area_byte_sizes[0] = 5;

        read_focus_area_batch(
            &dispatch.batches[0],
            "snapshot",
            "batch-001-attempt-001",
            &"a".repeat(64),
            0,
            1,
        )
        .unwrap_err();
    }

    #[test]
    fn significant_acceptance_supersedes_failed_or_abandoned_later_attempts() {
        for later_state in [
            FocusAreaBatchAttemptState::Failed,
            FocusAreaBatchAttemptState::Abandoned,
        ] {
            let root = tempfile::tempdir().unwrap();
            let focus_areas = ["alpha", "beta"]
                .map(|id| file_focus_area(root.path(), id, &vec![b'x'; 30 * 1024]))
                .to_vec();
            let binding = FocusAreaBinding {
                source_digest: "source".to_owned(),
                focus_areas,
                excluded_focus_area_ids: Vec::new(),
            };
            let mut dispatch = FocusAreaBatchDispatch::prepare("snapshot", &binding).unwrap();
            for batch in &mut dispatch.batches {
                batch.accepted = Some(FocusAreaBatchAccepted::ShortCircuited);
                batch.short_circuited_focus_area_ids = batch
                    .focus_areas
                    .iter()
                    .map(|area| area.focus_area_id.clone())
                    .collect();
                batch.attempts.push(FocusAreaBatchAttempt {
                    attempt_id: format!("{}-attempt-001", batch.batch_id),
                    assignment_digest: "a".repeat(64),
                    assignment_path: root
                        .path()
                        .join(format!("{}.json", batch.batch_id))
                        .to_string_lossy()
                        .into_owned(),
                    state: later_state,
                    self_request_count: 0,
                    self_requests_digest: "b".repeat(64),
                    verdict: None,
                    self_requests_delivered_ranges: Vec::new(),
                });
            }
            let first = dispatch.batches.first_mut().unwrap();
            first.accepted = Some(FocusAreaBatchAccepted::Verdict);
            first.accepted_focus_area_ids =
                vec![first.focus_areas.first().unwrap().focus_area_id.clone()];
            first.short_circuited_focus_area_ids.clear();
            let first_digest = first.focus_areas.first().unwrap().file_sha256.clone();
            let first_attempt = first.attempts.last_mut().unwrap();
            first_attempt.state = FocusAreaBatchAttemptState::Completed;
            first_attempt.verdict = Some(FocusAreaBatchVerdict {
                verdicts: vec![FocusAreaVerdict {
                    snapshot_digest: "snapshot".to_owned(),
                    focus_area_id: "alpha".to_owned(),
                    focus_area_digest: first_digest,
                    disposition: Disposition::Significant,
                    rationale: "Mandatory rule violated.".to_owned(),
                    violations: Vec::new(),
                    evidence: Vec::new(),
                    self_authored_exemptions: Vec::new(),
                }],
            });

            dispatch.validate("snapshot", &binding).unwrap();
        }
    }

    #[test]
    fn write_once_assignment_revisions_skip_orphans_and_bind_the_payload() {
        let root = tempfile::tempdir().unwrap();
        let focus_area = file_focus_area(root.path(), "f1", b"rule");
        let binding = FocusAreaBinding {
            source_digest: "source".to_owned(),
            focus_areas: vec![focus_area],
            excluded_focus_area_ids: Vec::new(),
        };
        let state_path = root.path().join("discovery.json");
        let snapshot = "snapshot-digest";
        let mut dispatch = FocusAreaBatchDispatch::prepare(snapshot, &binding).unwrap();
        let batch = dispatch.batches.first_mut().unwrap();
        let first = publish_attempt_assignment(
            &state_path,
            7,
            snapshot,
            batch,
            next_attempt_revision(&state_path, snapshot, batch).unwrap(),
            0,
            &"b".repeat(64),
        )
        .unwrap();
        batch.attempts.push(first.clone());
        verify_attempt_assignment(&state_path, 7, snapshot, batch, &first).unwrap();

        let orphan = state_path
            .parent()
            .unwrap()
            .join("fa-batches")
            .join(snapshot)
            .join(format!("{}-attempt-002.json", batch.batch_id));
        fs::write(&orphan, "inert orphan").unwrap();
        assert_eq!(
            next_attempt_revision(&state_path, snapshot, batch).unwrap(),
            3
        );
        publish_attempt_assignment(&state_path, 7, snapshot, batch, 1, 0, &"b".repeat(64))
            .unwrap_err();
    }

    #[test]
    fn batch_dispatch_counts_sixteen_live_attempts() {
        let root = tempfile::tempdir().unwrap();
        let focus_areas = (0..MAX_FOCUS_AREA_BATCH_WORKERS.saturating_mul(FOCUS_AREA_BATCH_SIZE))
            .map(|index| file_focus_area(root.path(), &format!("f{index}"), b"rule"))
            .collect::<Vec<_>>();
        let binding = FocusAreaBinding {
            source_digest: "source".to_owned(),
            focus_areas,
            excluded_focus_area_ids: Vec::new(),
        };
        let mut dispatch = FocusAreaBatchDispatch::prepare("snapshot", &binding).unwrap();
        for batch in &mut dispatch.batches {
            batch.attempts.push(FocusAreaBatchAttempt {
                attempt_id: format!("{}-attempt-001", batch.batch_id),
                assignment_digest: "a".repeat(64),
                assignment_path: root
                    .path()
                    .join("assignment.json")
                    .to_str()
                    .unwrap()
                    .to_owned(),
                state: FocusAreaBatchAttemptState::Active,
                self_request_count: 0,
                self_requests_digest: "b".repeat(64),
                verdict: None,
                self_requests_delivered_ranges: Vec::new(),
            });
        }
        assert_eq!(MAX_FOCUS_AREA_BATCH_WORKERS, 16);
        assert_eq!(dispatch.live_attempt_count(), MAX_FOCUS_AREA_BATCH_WORKERS);
    }

    #[test]
    fn focus_attempt_receipts_require_complete_unioned_coverage() {
        let root = tempfile::tempdir().unwrap();
        let batch = FocusAreaBatchRecord {
            batch_id: "batch-001".to_owned(),
            focus_areas: Vec::new(),
            focus_area_byte_sizes: Vec::new(),
            attempts: Vec::new(),
            accepted: None,
            accepted_focus_area_ids: Vec::new(),
            short_circuited_focus_area_ids: Vec::new(),
        };
        let mut attempt = FocusAreaBatchAttempt {
            attempt_id: "batch-001-attempt-001".to_owned(),
            assignment_digest: "a".repeat(64),
            assignment_path: root
                .path()
                .join("assignment.json")
                .to_string_lossy()
                .into_owned(),
            state: FocusAreaBatchAttemptState::Active,
            self_request_count: 1,
            self_requests_digest: "b".repeat(64),
            verdict: None,
            self_requests_delivered_ranges: Vec::new(),
        };
        record_self_request_delivery(
            &mut attempt,
            "snapshot",
            "batch-001",
            "batch-001-attempt-001",
            &"a".repeat(64),
            4,
            10,
            10,
        )
        .unwrap();
        assert!(!complete_self_request_delivery(
            "snapshot", &batch, &attempt, 10
        ));
        record_self_request_delivery(
            &mut attempt,
            "snapshot",
            "batch-001",
            "batch-001-attempt-001",
            &"a".repeat(64),
            0,
            4,
            10,
        )
        .unwrap();
        assert!(complete_self_request_delivery(
            "snapshot", &batch, &attempt, 10
        ));
        attempt.self_requests_delivered_ranges[0].snapshot_digest = "stale".to_owned();
        assert!(!complete_self_request_delivery(
            "snapshot", &batch, &attempt, 10
        ));
        record_self_request_delivery(
            &mut attempt,
            "snapshot",
            "batch-001",
            "batch-001-attempt-001",
            &"a".repeat(64),
            0,
            11,
            10,
        )
        .unwrap_err();
    }

    #[test]
    fn focus_area_pages_advance_for_multibyte_characters_at_limit_one() {
        let focus_area = focus_area();
        let first = focus_area_page(&focus_area, "é終", 0, 1).unwrap();
        assert_eq!(first["text"], "é");
        assert_eq!(first["nextOffset"], 1);
        assert_eq!(first["totalCharacters"], 2);
        assert_eq!(first["complete"], false);

        let second = focus_area_page(&focus_area, "é終", 1, 1).unwrap();
        assert_eq!(second["text"], "終");
        assert_eq!(second["nextOffset"], Value::Null);
        assert_eq!(second["complete"], true);
    }

    #[test]
    fn focus_area_pages_bound_escaped_json_responses() {
        let focus_area = focus_area();
        let document = "\"\\".repeat(20_000);
        let page = focus_area_page(&focus_area, &document, 0, document.chars().count()).unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len().saturating_add(1) <= 16_384);
        assert_eq!(page["offset"], 0);
        assert_eq!(
            page["nextOffset"],
            page["text"].as_str().unwrap().chars().count()
        );
        assert_eq!(page["complete"], false);
    }

    #[test]
    fn oversized_singleton_batch_pages_include_identity_in_byte_budget() {
        let root = tempfile::tempdir().unwrap();
        let focus_area = file_focus_area(
            root.path(),
            "oversized",
            &vec![b'x'; FOCUS_AREA_BATCH_BYTES.saturating_add(1)],
        );
        let batches = pack_focus_areas(std::slice::from_ref(&focus_area)).unwrap();
        let batch = FocusAreaBatchRecord {
            batch_id: "batch-001".to_owned(),
            focus_areas: batches.first().unwrap().clone(),
            focus_area_byte_sizes: vec![FOCUS_AREA_BATCH_BYTES.saturating_add(1)],
            attempts: Vec::new(),
            accepted: None,
            accepted_focus_area_ids: Vec::new(),
            short_circuited_focus_area_ids: Vec::new(),
        };
        let page = read_focus_area_batch(
            &batch,
            &"s".repeat(64),
            "batch-001-attempt-001",
            &"a".repeat(64),
            0,
            usize::MAX,
        )
        .unwrap();
        assert!(
            serde_json::to_vec(&page).unwrap().len().saturating_add(1) <= FOCUS_AREA_BATCH_BYTES
        );
        assert_eq!(page["complete"], false);
        assert!(page["nextOffset"].as_u64().unwrap() > 0);
    }

    #[test]
    fn repeated_prepare_recomputes_changed_applicability() {
        let inventory = Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "d".repeat(40),
            target_projection: None,
            changes: vec![Change {
                id: "change".to_owned(),
                kind: "M".to_owned(),
                old: Some(Side {
                    path: "docs/guide.md".to_owned(),
                    object: "a".repeat(40),
                    mode: "100644".to_owned(),
                    content: Content::Text {
                        text: "old".to_owned(),
                    },
                }),
                new: None,
            }],
            complete: true,
        };
        let applicability = |base: &str| {
            json!({
                "schemaVersion": 2,
                "categories": [{"id": "guidance", "title": "Guidance"}],
                "chapters": [{
                    "id": "rule",
                    "categoryId": "guidance",
                    "content": {
                        "root": "instruction-set-raw",
                        "path": "rules.md",
                        "startLine": 1,
                        "endLine": 1
                    },
                    "sources": [{
                        "root": "instruction-set-source",
                        "path": "rules.md",
                        "startLine": 1,
                        "endLine": 1
                    }],
                    "applicability": [{
                        "effectiveScope": "Selected files",
                        "necessaryPathScope": {"base": base, "include": ["**"]},
                        "pathScope": {"base": base, "include": ["**"]},
                        "declarations": [{
                            "root": "instruction-set-source",
                            "path": "rules.md",
                            "startLine": 1,
                            "endLine": 1
                        }],
                        "origins": [],
                        "uncertainties": []
                    }]
                }]
            })
        };
        let original = VerifiedUserFocusAreas {
            source_digest: "source".to_owned(),
            focus_areas: vec![PreparedFocusArea {
                id: "guidance".to_owned(),
                title: "Guidance".to_owned(),
                file_path: PathBuf::from("focus-guidance.md"),
                file_sha256: "unchanged-digest".to_owned(),
                chapter_ids: vec!["rule".to_owned()],
                applicability_map: applicability("src"),
            }],
        };
        let existing = prepare_binding(&original, &inventory).unwrap();
        assert!(existing.focus_areas.is_empty());

        let regenerated = VerifiedUserFocusAreas {
            source_digest: original.source_digest,
            focus_areas: vec![PreparedFocusArea {
                id: "guidance".to_owned(),
                title: "Guidance".to_owned(),
                file_path: PathBuf::from("focus-guidance.md"),
                file_sha256: "unchanged-digest".to_owned(),
                chapter_ids: vec!["rule".to_owned()],
                applicability_map: applicability("docs"),
            }],
        };
        assert!(!binding_matches(&existing, &regenerated, &inventory).unwrap());
    }

    #[test]
    fn repeated_prepare_matches_republished_files_by_logical_identity() {
        let inventory = Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "d".repeat(40),
            target_projection: None,
            changes: Vec::new(),
            complete: true,
        };
        let verified = VerifiedUserFocusAreas {
            source_digest: "source".to_owned(),
            focus_areas: vec![PreparedFocusArea {
                id: "guidance".to_owned(),
                title: "Guidance".to_owned(),
                file_path: PathBuf::from("fa/p-11111111/focus-areas/focus-guidance.md"),
                file_sha256: "digest".to_owned(),
                chapter_ids: vec!["rule".to_owned()],
                applicability_map: json!({
                    "schemaVersion": 2,
                    "categories": [{"id": "guidance", "title": "Guidance"}],
                    "chapters": [{
                        "id": "rule",
                        "categoryId": "guidance",
                        "content": {
                            "root": "instruction-set-raw",
                            "path": "rules.md",
                            "startLine": 1,
                            "endLine": 1
                        },
                        "sources": [{
                            "root": "instruction-set-source",
                            "path": "rules.md",
                            "startLine": 1,
                            "endLine": 1
                        }],
                        "applicability": [{
                            "effectiveScope": "All files",
                            "pathScope": null,
                            "declarations": [{
                                "root": "instruction-set-source",
                                "path": "rules.md",
                                "startLine": 1,
                                "endLine": 1
                            }],
                            "origins": [],
                            "uncertainties": []
                        }]
                    }]
                }),
            }],
        };
        let existing = prepare_binding(&verified, &inventory).unwrap();
        let mut republished = VerifiedUserFocusAreas {
            source_digest: "source".to_owned(),
            focus_areas: verified.focus_areas,
        };
        republished.focus_areas[0].file_path =
            PathBuf::from("fa/p-22222222/focus-areas/focus-guidance.md");
        assert!(binding_matches(&existing, &republished, &inventory).unwrap());
    }
}
