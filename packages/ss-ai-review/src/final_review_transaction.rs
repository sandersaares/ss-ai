//! Publishes one final review while retaining its durable transaction lock.
#![allow(
    clippy::result_large_err,
    reason = "The application boundary preserves classified diagnostics"
)]
#![expect(
    clippy::indexing_slicing,
    reason = "The transaction constructs the JSON objects and operation indexes itself"
)]
#![expect(
    clippy::arithmetic_side_effects,
    reason = "Batch and operation arithmetic is bounded by the validated journal and provider limits"
)]

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use ohno::{AppError, EnrichableExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, from_slice, json, to_value, to_vec_pretty};
use ss_ai_runtime::FileTransaction;

use crate::error::fail;
use crate::json::required_optional;
use crate::target::{Platform, Target};
use crate::{AnchorSide, PublicationOperation, PublicationPlanItem, ResolvedAnchor};
use crate::{Clock, classification};

/// Separates native publication journals from the prior PowerShell record format.
const JOURNAL_SCHEMA_VERSION: u64 = 5;

/// Names the state of the complete final-review publication.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum FinalReviewStatus {
    InProgress,
    Failed,
    Succeeded,
    PublishedWithFollowUpFailure,
}

/// Names the state of one independently recoverable review batch.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum BatchStatus {
    Pending,
    InProgress,
    Succeeded,
    Failed,
}

/// Lists provider operations persisted by the final-review transaction.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum FinalReviewOperationKind {
    StartReview,
    NewLineThread,
    NewFileThread,
    Reply,
    VerifyFindings,
    ApproveReview,
    CompleteReview,
    ReopenThread,
}

/// Records how much evidence exists for an external operation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum FinalReviewOutcome {
    Pending,
    Succeeded,
    Failed,
    Ambiguous,
}

/// Models a durable provider operation and its optional external receipt.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OperationRecord {
    operation: FinalReviewOperationKind,
    #[serde(deserialize_with = "required_optional")]
    finding_id: Option<String>,
    outcome: FinalReviewOutcome,
    #[serde(deserialize_with = "required_optional")]
    anchor: Option<Value>,
    was_downgraded: bool,
    #[serde(deserialize_with = "required_optional")]
    thread_id: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    comment_id: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt: Option<Value>,
}

/// Models one bounded review batch and its retained recovery evidence.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatchRecord {
    batch_index: usize,
    total_batches: usize,
    finding_ids: Vec<String>,
    batch_body: String,
    approve: bool,
    status: BatchStatus,
    #[serde(deserialize_with = "required_optional")]
    review_id: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    review_url: Option<String>,
    ever_ambiguous_submit: bool,
    submit_attempts: Vec<Value>,
    operations: Vec<OperationRecord>,
    #[serde(deserialize_with = "required_optional")]
    pre_completion_verification: Option<Value>,
    #[serde(deserialize_with = "required_optional")]
    verification: Option<Value>,
    platform: Platform,
}

/// Identifies the operation whose external effect is currently unresolved.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InFlightRecord {
    batch_index: Option<usize>,
    operation: String,
    index: Option<usize>,
}

/// Models the complete native final-review journal used for recovery.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FinalReviewJournalRecord {
    schema_version: u64,
    started_utc: String,
    platform: Platform,
    target: Target,
    pull_request_url: String,
    source_commit: String,
    merge_base_commit: String,
    reviewed_source_commit: String,
    reviewed_merge_base_commit: String,
    publication_intent_digest: String,
    status: FinalReviewStatus,
    #[serde(deserialize_with = "required_optional")]
    review_id: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    review_url: Option<String>,
    batch_count: usize,
    completed_batch_count: usize,
    batches: Vec<BatchRecord>,
    follow_up_operations: Vec<OperationRecord>,
    #[serde(deserialize_with = "required_optional")]
    message: Option<String>,
    operations: Vec<OperationRecord>,
    #[serde(deserialize_with = "required_optional")]
    pre_completion_verification: Option<Value>,
    #[serde(deserialize_with = "required_optional")]
    verification: Option<Value>,
    #[serde(deserialize_with = "required_optional")]
    in_flight: Option<InFlightRecord>,
}
/// GitHub review submissions stay below the service's transaction timeout.
pub(crate) const MAX_GITHUB_COMMENTS_PER_REVIEW: usize = 20;
/// Keeps adaptive GitHub pacing bounded between batches.
pub(crate) const GITHUB_INTER_BATCH_DELAY: Duration = Duration::from_secs(60);
/// Ambiguous writes wait before reconciliation to allow delayed visibility.
const GITHUB_RECOVERY_COOLDOWN: Duration = Duration::from_secs(60);
/// Keeps transaction-managed rate-limit recovery bounded.
const MAX_GITHUB_RATE_LIMIT_RETRIES: u32 = 8;
/// GitHub staging can rebuild each disposable draft a bounded number of times.
const MAX_GITHUB_BATCH_STAGING_ATTEMPTS: u32 = 3;
/// A submit has one initial attempt and a bounded pair of confirmed retries.
const MAX_GITHUB_SUBMIT_ATTEMPTS: usize = 3;
/// Delayed commits receive increasingly permissive readback windows.
const SUBMIT_POLL_DELAYS: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(15),
];
/// Confirmed pending reviews pause before the next authorized retry.
const SUBMIT_RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(10)];

/// Bounds distinct sibling archive slots allocated for the same timestamp,
/// matching the bounded collision loop used for output probes.
const MAX_RECOVERY_ARCHIVE_ATTEMPTS: usize = 100;

/// Provider effects retain their review handle in the composition layer.
pub(crate) trait Effects {
    fn start(&mut self) -> Result<Value, AppError>;
    fn add(&mut self, operation: &PublicationPlanItem) -> Result<Value, AppError>;
    fn verify_findings(&mut self) -> Result<Value, AppError>;
    fn approve(&mut self) -> Result<Value, AppError>;
    fn complete(&mut self, summary: &str, approve: bool) -> Result<Value, AppError>;
    fn verify(&mut self) -> Result<Value, AppError>;
    fn reopen(
        &mut self,
        thread_id: &str,
        own_comment_id: Option<&str>,
        all_own_comment_ids: &HashSet<String>,
    ) -> Result<bool, AppError>;
    fn list_pending_reviews(&mut self) -> Result<Vec<String>, AppError>;
    fn discard_review(&mut self, review_id: &str) -> Result<(), AppError>;
    /// Restores a journaled review handle before resuming its provider effects.
    fn resume_review(&mut self, _review: Value) {}
    /// Reads the current submission state without performing another write.
    fn review_state(&mut self) -> Result<Value, AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "This provider does not expose review-state recovery",
        ))
    }
    /// Waits for the provider-approved interval before a subsequent GitHub batch.
    fn wait_between_batches(&mut self) -> Result<(), AppError> {
        Ok(())
    }
    /// Slows later mutations after the provider establishes throttling.
    fn note_rate_limit_slowdown(&mut self) {}
    /// Returns the transport-captured delay or the bounded fallback for this attempt.
    fn take_rate_limit_delay(&mut self, attempt: u32) -> Duration {
        github_retry_delay(attempt)
    }
}

/// Computes bounded transaction-level backoff after server guidance is absent.
pub(crate) fn github_retry_delay(attempt: u32) -> Duration {
    Duration::from_secs(
        60_u64
            .saturating_mul(2_u64.saturating_pow(attempt.min(3)))
            .min(300),
    )
}

/// Provides an in-process journal boundary for deterministic failure tests.
trait Journal {
    fn read(&mut self) -> Result<Option<Vec<u8>>, AppError>;
    fn write(&mut self, value: &Value) -> Result<(), AppError>;
}

impl Journal for FileTransaction<'_> {
    fn read(&mut self) -> Result<Option<Vec<u8>>, AppError> {
        self.read_bytes()
    }

    fn write(&mut self, value: &Value) -> Result<(), AppError> {
        self.write_bytes(&to_vec_pretty(value)?)
    }
}

/// Deserializes a native journal and rejects an incompatible schema without writes.
fn parse_journal(bytes: &[u8]) -> Result<FinalReviewJournalRecord, AppError> {
    let record: FinalReviewJournalRecord = from_slice(bytes).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Malformed publication record: {error}"),
        )
    })?;
    if record.schema_version != JOURNAL_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record uses an incompatible schema",
        ));
    }
    Ok(record)
}

/// Converts typed retained evidence for the existing recovery state machine.
fn journal_value(record: FinalReviewJournalRecord) -> Value {
    to_value(record).expect("A typed final-review journal always serializes")
}

/// Describes whether a resumed batch already has provider-visible publication.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BatchRecoveryState {
    Submitted,
    Unsubmitted,
}

/// Captures read-only recovery evidence used after publication freshness passes.
pub(crate) struct RecoveryPlan {
    pub(crate) prior: Value,
    pub(crate) same_intent: bool,
    pub(crate) batch_states: Vec<BatchRecoveryState>,
    pub(crate) contributions: Value,
    pub(crate) pending_review_ids: Vec<String>,
    pub(crate) verified_batches: Vec<Option<Value>>,
}

/// Checks prior publication evidence before any provider operation.
pub(crate) fn check_prior(
    journal: &mut FileTransaction<'_>,
    target: &Value,
) -> Result<(), AppError> {
    check_prior_current(journal, target)
}

/// Classifies and verifies compatible GitHub batches without writing the journal.
#[expect(
    clippy::too_many_arguments,
    reason = "Recovery verification binds each independent authority and intent input"
)]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "The recovery reader participates in the caller's retained exclusive journal transaction"
)]
pub(crate) fn reconcile_resumed_batches(
    journal: &mut FileTransaction<'_>,
    effects: &mut dyn Effects,
    target: &Value,
    state: &Value,
    plan: &[PublicationPlanItem],
    summary: &str,
    approve: bool,
    publication_intent_digest: &str,
    clock: &dyn Clock,
) -> Result<Option<RecoveryPlan>, AppError> {
    let Some(bytes) = journal.read_bytes()? else {
        return Ok(None);
    };
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let record = parse_journal(bytes)?;
    let prior = journal_value(record);
    let expected_batches = derived_batch_records(target, state, plan, summary, approve);
    let expected_follow_up_operations = derived_follow_up_operations(plan);
    let expected = json!({
        "batches": expected_batches,
        "followUpOperations": expected_follow_up_operations
    });
    let same_intent = prior["publicationIntentDigest"] == publication_intent_digest
        && validate_recovery_batches(&prior, &expected, plan).is_ok();
    let batches = prior["batches"].as_array().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Missing publication batches",
        )
    })?;
    validate_in_flight_batch(&prior, batches)?;
    validate_batch_platforms(batches, target)?;
    let classifications = batches
        .iter()
        .enumerate()
        .map(|(index, batch)| classify_prior_batch(&prior, batch, index))
        .collect::<Result<Vec<_>, _>>()?;
    let any_submitted = classifications
        .iter()
        .any(|state| state != &PriorBatchState::Unsubmitted);
    let follow_ups_pending = prior["followUpOperations"]
        .as_array()
        .is_some_and(|operations| {
            operations
                .iter()
                .all(|operation| operation["outcome"] == "pending")
        });
    if !same_intent && (any_submitted || !follow_ups_pending) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "A different publication intent cannot replace provider-visible work",
        ));
    }
    if prior["platform"] == "azureDevOps" {
        let batch_count = classifications.len();
        return Ok(Some(RecoveryPlan {
            prior,
            same_intent,
            batch_states: classifications
                .into_iter()
                .map(|_| BatchRecoveryState::Unsubmitted)
                .collect(),
            contributions: empty_recovery_contributions(),
            pending_review_ids: Vec::new(),
            verified_batches: vec![None; batch_count],
        }));
    }
    if !same_intent {
        return Ok(Some(RecoveryPlan {
            prior,
            same_intent,
            batch_states: expected["batches"]
                .as_array()
                .expect("Derived batches are an array")
                .iter()
                .map(|_| BatchRecoveryState::Unsubmitted)
                .collect(),
            contributions: empty_recovery_contributions(),
            pending_review_ids: Vec::new(),
            verified_batches: expected["batches"]
                .as_array()
                .expect("Derived batches are an array")
                .iter()
                .map(|_| None)
                .collect(),
        }));
    }

    let batch_size = MAX_GITHUB_COMMENTS_PER_REVIEW;
    let slices = if plan.is_empty() {
        vec![&[][..]]
    } else {
        plan.chunks(batch_size).collect::<Vec<_>>()
    };
    let mut review_ids = HashSet::new();
    let mut new_thread_ids = HashSet::new();
    let mut comment_ids = HashSet::new();
    let mut reopened_thread_ids = HashSet::new();
    let mut pending_review_ids = Vec::new();
    let mut batch_states = Vec::with_capacity(batches.len());
    let mut verified_batches = Vec::with_capacity(batches.len());
    for (batch_index, ((batch, classification), slice)) in
        batches.iter().zip(&classifications).zip(slices).enumerate()
    {
        let submitted = match classification {
            PriorBatchState::Submitted => true,
            PriorBatchState::PossiblySubmitted => {
                let review_id = batch["reviewId"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Possibly submitted batch has no review identifier",
                        )
                    })?;
                effects.resume_review(resumed_review_from_id(review_id, batch, state));
                let live = poll_review_state_read_only(effects, clock).map_err(|error| {
                    ambiguous_reconciliation_error(&error, "possibly submitted review state")
                })?;
                if live["state"] == "PENDING" {
                    pending_review_ids.push(review_id.to_owned());
                    false
                } else {
                    true
                }
            }
            PriorBatchState::Unsubmitted => false,
        };
        if submitted {
            if classification == &PriorBatchState::Submitted {
                effects.resume_review(resumed_review(batch, state)?);
            }
            let verification = effects.verify().map_err(|error| {
                ambiguous_reconciliation_error(&error, "submitted review readback")
            })?;
            let expected_batch = &expected_batches[batch_index];
            verify_completed(
                batch,
                slice,
                expected_batch["batchBody"]
                    .as_str()
                    .expect("Derived batch body"),
                expected_batch["approve"] == true,
                None,
                &verification,
            )?;
            let review_id = batch["reviewId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Verified batch has no review identifier",
                    )
                })?;
            review_ids.insert(review_id.to_owned());
            for operation in batch["operations"]
                .as_array()
                .expect("Validated operations")
            {
                if let Some(comment) = operation["commentId"].as_str() {
                    comment_ids.insert(comment.to_owned());
                }
                if matches!(
                    operation["operation"].as_str(),
                    Some("newLineThread" | "newFileThread")
                ) && let Some(thread) = operation["threadId"].as_str()
                {
                    new_thread_ids.insert(thread.to_owned());
                }
            }
            batch_states.push(BatchRecoveryState::Submitted);
            verified_batches.push(Some(verification));
        } else {
            batch_states.push(BatchRecoveryState::Unsubmitted);
            verified_batches.push(None);
        }
    }
    for operation in prior["followUpOperations"]
        .as_array()
        .expect("Validated follow-up operations")
    {
        if let Some(thread_id) = publisher_reopened_thread_id(operation) {
            reopened_thread_ids.insert(thread_id.to_owned());
        }
    }
    Ok(Some(RecoveryPlan {
        prior,
        same_intent,
        batch_states,
        contributions: json!({
            "ownReviewIds": review_ids,
            "ownNewThreadIds": new_thread_ids,
            "ownCommentIds": comment_ids,
            "ownReopenedThreadIds": reopened_thread_ids
        }),
        pending_review_ids,
        verified_batches,
    }))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PriorBatchState {
    Submitted,
    PossiblySubmitted,
    Unsubmitted,
}

fn classify_prior_batch(
    record: &Value,
    batch: &Value,
    batch_index: usize,
) -> Result<PriorBatchState, AppError> {
    let batches = record["batches"].as_array().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record has no batches",
        )
    })?;
    validate_in_flight_batch(record, batches)?;
    let operations = batch["operations"].as_array().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Batch has no operations",
        )
    })?;
    let completions = operations
        .iter()
        .filter(|operation| operation["operation"] == "completeReview")
        .collect::<Vec<_>>();
    let [completion] = completions.as_slice() else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Batch must have exactly one completion operation",
        ));
    };
    let completion = *completion;
    let submit_attempted = batch["submitAttempts"]
        .as_array()
        .is_some_and(|attempts| !attempts.is_empty());
    let review_id = batch["reviewId"].as_str().filter(|id| !id.is_empty());
    if submit_attempted && review_id.is_none() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Contradictory publication batch has submit attempts without a review identifier",
        ));
    }
    let in_flight_complete = record["inFlight"]["batchIndex"].as_u64() == Some(batch_index as u64)
        && record["inFlight"]["operation"] == "completeReview";
    let submitted = batch["status"] == "succeeded"
        || review_id.is_some() && completion["outcome"] == "succeeded";
    let possibly_submitted = !submitted
        && review_id.is_some()
        && (completion["outcome"] == "ambiguous"
            || batch["everAmbiguousSubmit"] == true
            || submit_attempted
            || in_flight_complete);
    if review_id.is_none()
        && (completion["outcome"] != "pending"
            || batch["everAmbiguousSubmit"] == true
            || in_flight_complete)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Contradictory publication batch has submit state without a review identifier",
        ));
    }
    Ok(if submitted {
        PriorBatchState::Submitted
    } else if possibly_submitted {
        PriorBatchState::PossiblySubmitted
    } else {
        PriorBatchState::Unsubmitted
    })
}

fn empty_recovery_contributions() -> Value {
    json!({
        "ownReviewIds": [],
        "ownNewThreadIds": [],
        "ownCommentIds": [],
        "ownReopenedThreadIds": []
    })
}

fn resumed_review_from_id(review_id: &str, batch: &Value, state: &Value) -> Value {
    let mut review = resumed_review(batch, state).unwrap_or_else(|_| {
        json!({
            "reviewId": review_id,
            "published": []
        })
    });
    review["reviewId"] = json!(review_id);
    review["pullRequestNodeId"] = state["pullRequestNodeId"].clone();
    review["identity"] = state["identity"].clone();
    review["sourceCommit"] = state["sourceCommit"].clone();
    review
}

/// Polls a possibly submitted review without modifying the journal.
fn poll_review_state_read_only(
    effects: &mut dyn Effects,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    for delay in SUBMIT_POLL_DELAYS {
        clock.wait(delay)?;
        let state = effects.review_state()?;
        if state["state"] != "PENDING" {
            return Ok(state);
        }
    }
    Ok(json!({"state":"PENDING"}))
}

/// Returns a thread identifier only when the publisher established a reopen.
fn publisher_reopened_thread_id(operation: &Value) -> Option<&str> {
    let thread_id = operation["threadId"]
        .as_str()
        .filter(|thread_id| !thread_id.is_empty())?;
    (operation["operation"] == "reopenThread"
        && operation["outcome"] == "succeeded"
        && operation["receipt"]["reopened"] == true
        && operation["receipt"]["threadId"].as_str() == Some(thread_id))
    .then_some(thread_id)
}

/// Runs after caller preflight under the same retained lock used by `check_prior`.
///
/// The caller supplies the path because `FileTransaction` does not expose it.
/// A follow-up failure returns an outcome, not an error: the caller must emit
/// that outcome before exiting nonzero. Other errors leave the journal intact.
#[expect(
    clippy::too_many_arguments,
    reason = "The composition interface keeps the locked journal and transaction inputs explicit"
)]
pub(crate) fn execute(
    journal: &mut FileTransaction<'_>,
    result_path: &Path,
    effects: &mut dyn Effects,
    target: &Value,
    state: &Value,
    plan: &[PublicationPlanItem],
    summary: &str,
    approve: bool,
    publication_intent_digest: &str,
    recovery: Option<&RecoveryPlan>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    check_prior_current(journal, target)?;
    let archive_path = if recovery.is_some() {
        Some(preserve_discarded_prior(journal, result_path, clock)?)
    } else {
        None
    };
    let outcome = execute_inner_with_recovery(
        journal,
        effects,
        target,
        state,
        plan,
        summary,
        approve,
        &clock.now().to_string(),
        &result_path.to_string_lossy(),
        clock,
        publication_intent_digest,
        recovery,
    );
    match outcome {
        Ok(mut result) => {
            if let Some(path) = archive_path {
                result["recoveryArchivePath"] = json!(path);
            }
            Ok(result)
        }
        Err(error) => Err(match archive_path {
            Some(path) => error.enrich(format!(
                "The prior publication record was preserved at '{path}'"
            )),
            None => error,
        }),
    }
}

/// Preserves the exact prior journal bytes before a resumed transaction replaces them.
fn preserve_discarded_prior(
    journal: &FileTransaction<'_>,
    result_path: &Path,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let raw_bytes = journal.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "No publication record is available to resume",
        )
    })?;
    let parent = result_path.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Publication result path requires a parent",
        )
    })?;
    // Allocate a distinct sibling under its retained lock without overwriting earlier archives.
    let suffix = clock
        .now()
        .to_string()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect::<String>();
    for attempt in 1..=MAX_RECOVERY_ARCHIVE_ATTEMPTS {
        let name = if attempt == 1 {
            format!("publication-result-recovered-{suffix}.json")
        } else {
            format!("publication-result-recovered-{suffix}-{attempt}.json")
        };
        let archive_path = parent.join(name);
        let archive = FileTransaction::open_existing_parent(&archive_path, clock)?;
        match fs::symlink_metadata(&archive_path) {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!(
                        "Cannot inspect publication recovery archive '{}': {error}",
                        archive_path.display()
                    ),
                ));
            }
        }
        if archive.read_bytes()?.is_none() {
            archive.write_bytes(&raw_bytes)?;
            return Ok(archive_path.to_string_lossy().into_owned());
        }
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::InvalidState,
        format!("Publication recovery archive slots are exhausted for timestamp '{suffix}'"),
    ))
}

/// Compares provider coordinates rather than incidental browser URL spelling.
fn same_target(left: &Value, right: &Value) -> bool {
    ["platform", "organization", "project", "repository"]
    .iter()
    .all(|key| {
        left[*key]
            .as_str()
            .unwrap_or_default()
            .eq_ignore_ascii_case(right[*key].as_str().unwrap_or_default())
    }) && left["pullRequestId"] == right["pullRequestId"]
    // Collection paths may be case-sensitive even when hostnames are not;
    // a conservative mismatch is preferable to replacing another record.
    && left["collectionUrl"].as_str().map(|value| value.trim_end_matches('/'))
        == right["collectionUrl"].as_str().map(|value| value.trim_end_matches('/'))
}

/// Accepts only enough target evidence to distinguish separate pull requests.
fn valid_target(target: &Value) -> bool {
    matches!(target["platform"].as_str(), Some("gitHub" | "azureDevOps"))
        && ["organization", "repository"]
            .iter()
            .all(|key| target[*key].as_str().is_some_and(|s| !s.trim().is_empty()))
        && target["pullRequestId"].as_u64().is_some_and(|id| id > 0)
        && target["webUrl"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        && (target["platform"] != "azureDevOps"
            || (target["project"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
                && target["collectionUrl"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())))
}

/// Validates prior state through the same journal boundary used in production.
#[cfg(test)]
fn check_prior_inner(journal: &mut dyn Journal, target: &Value) -> Result<(), AppError> {
    check_prior_current(journal, target)
}

/// Validates prior state before provider effects or journal replacement.
fn check_prior_current(journal: &mut dyn Journal, target: &Value) -> Result<(), AppError> {
    if !valid_target(target) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid publication target",
        ));
    }
    let Some(bytes) = journal.read()? else {
        return Ok(());
    };
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let old = journal_value(parse_journal(bytes)?);
    if !same_target(target, &old["target"]) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record names a different pull request",
        ));
    }
    if old["platform"] != target["platform"] {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record platform does not match the target",
        ));
    }
    if matches!(
        old["status"].as_str(),
        Some("succeeded" | "publishedWithFollowUpFailure")
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Prior publication already reached a terminal state",
        ));
    }
    if !matches!(old["status"].as_str(), Some("inProgress" | "failed")) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record has an invalid status",
        ));
    }
    let batches = old["batches"].as_array().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record has no batches",
        )
    })?;
    validate_in_flight_batch(&old, batches)?;
    validate_batch_platforms(batches, target)?;
    for (index, batch) in batches.iter().enumerate() {
        classify_prior_batch(&old, batch, index)?;
    }
    if old["platform"] == "gitHub" {
        return Ok(());
    }
    let no_external_write_in_flight =
        old["inFlight"].is_null() || old["inFlight"]["operation"] == "startReview";
    let no_remote_effect = no_external_write_in_flight
        && batches.iter().all(|batch| {
            batch["operations"].as_array().is_some_and(|operations| {
                operations.iter().all(|operation| {
                    operation["operation"] == "startReview" || operation["outcome"] == "pending"
                })
            })
        })
        && old["followUpOperations"]
            .as_array()
            .is_some_and(|operations| {
                operations
                    .iter()
                    .all(|operation| operation["outcome"] == "pending")
            });
    if no_remote_effect {
        Ok(())
    } else {
        Err(fail(
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            "Prior Azure DevOps publication already attempted irreversible effects and requires manual reconciliation",
        ))
    }
}

/// Rejects in-flight state that cannot refer to a retained batch.
fn validate_in_flight_batch(record: &Value, batches: &[Value]) -> Result<(), AppError> {
    if record["inFlight"].is_null() {
        return Ok(());
    }
    if batches.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record has in-flight work without batches",
        ));
    }
    if record["inFlight"]["batchIndex"]
        .as_u64()
        .is_some_and(|index| index >= batches.len() as u64)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record has an out-of-range in-flight batch",
        ));
    }
    Ok(())
}

/// Rejects batch recovery evidence bound to another provider.
fn validate_batch_platforms(batches: &[Value], target: &Value) -> Result<(), AppError> {
    if batches
        .iter()
        .any(|batch| batch["platform"] != target["platform"])
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication batch platform does not match the target",
        ));
    }
    Ok(())
}

/// Confirms recovery cannot reinterpret immutable operation intent from a journal.
fn validate_recovery_batches(
    record: &Value,
    expected: &Value,
    plan: &[PublicationPlanItem],
) -> Result<(), AppError> {
    let batches = record["batches"].as_array().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record has no batches",
        )
    })?;
    let expected_batches = expected["batches"].as_array().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Derived publication has no batches",
        )
    })?;
    let operation_templates_match = |actual: &Value, expected: &Value, batch: bool| {
        let fields: &[&str] = if batch {
            &["operation", "findingId", "anchor", "wasDowngraded"]
        } else {
            &["operation", "findingId"]
        };
        let matching_thread_id = match actual["operation"].as_str() {
            Some("reply" | "reopenThread") => {
                actual["threadId"].is_null()
                    || actual["threadId"].as_str().is_some_and(|actual_thread_id| {
                        plan.iter()
                            .find(|entry| {
                                Some(entry.finding_id.as_str()) == actual["findingId"].as_str()
                            })
                            .and_then(|entry| entry.thread_id.as_deref())
                            == Some(actual_thread_id)
                    })
            }
            Some("newLineThread" | "newFileThread") if batch => true,
            _ => actual["threadId"] == expected["threadId"],
        };
        fields
            .iter()
            .all(|field| actual.get(*field) == expected.get(*field))
            && matching_thread_id
    };
    let operation_lists_match = |actual: &Value, expected: &Value| {
        actual
            .get("operations")
            .and_then(Value::as_array)
            .zip(expected.get("operations").and_then(Value::as_array))
            .is_some_and(|(actual, expected)| {
                actual.len() == expected.len()
                    && actual
                        .iter()
                        .zip(expected)
                        .all(|(actual, expected)| operation_templates_match(actual, expected, true))
            })
    };
    let follow_ups_match = |actual: &Value, expected: &Value| {
        actual
            .get("followUpOperations")
            .and_then(Value::as_array)
            .zip(expected.get("followUpOperations").and_then(Value::as_array))
            .is_some_and(|(actual, expected)| {
                actual.len() == expected.len()
                    && actual.iter().zip(expected).all(|(actual, expected)| {
                        operation_templates_match(actual, expected, false)
                    })
            })
    };
    if batches.len() != expected_batches.len()
        || batches
            .iter()
            .zip(expected_batches)
            .any(|(actual, expected)| {
                [
                    "batchIndex",
                    "totalBatches",
                    "findingIds",
                    "batchBody",
                    "approve",
                    "platform",
                ]
                .iter()
                .any(|field| actual.get(*field) != expected.get(*field))
                    || !operation_lists_match(actual, expected)
            })
        || !follow_ups_match(record, expected)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record batch intent changed",
        ));
    }
    Ok(())
}

/// Tracks which journal operations may follow the validated prefix.
#[derive(PartialEq, Eq)]
enum OperationPhase {
    AwaitingStart,
    PublishingFindings,
    FindingsVerified,
    ApprovalRecorded,
    ReviewCompleted,
}

/// Rejects incomplete or reordered schema-1 operation lists before replacement.
fn valid_operations(operations: &[Value]) -> bool {
    let mut phase = OperationPhase::AwaitingStart;
    let mut findings = HashSet::new();
    let mut reopen = HashSet::new();
    for (index, op) in operations.iter().enumerate() {
        if !op.is_object()
            || !matches!(
                op["outcome"].as_str(),
                Some("pending" | "succeeded" | "failed" | "ambiguous")
            )
            || !["findingId", "threadId", "commentId", "message"]
                .iter()
                .all(|key| op.get(*key).is_some_and(|v| v.is_null() || v.is_string()))
            || !op
                .get("anchor")
                .is_some_and(|v| v.is_null() || v.is_object())
            || !op["wasDowngraded"].is_boolean()
        {
            return false;
        }
        let id = op["findingId"].as_str();
        match op["operation"].as_str() {
            Some("startReview") if index == 0 && id.is_none() => {
                phase = OperationPhase::PublishingFindings;
            }
            Some("newLineThread" | "newFileThread" | "reply")
                if phase == OperationPhase::PublishingFindings =>
            {
                if id.is_none_or(|id| id.is_empty() || !findings.insert(id)) {
                    return false;
                }
            }
            Some("verifyFindings")
                if phase == OperationPhase::PublishingFindings && id.is_none() =>
            {
                phase = OperationPhase::FindingsVerified;
            }
            Some("approveReview") if phase == OperationPhase::FindingsVerified && id.is_none() => {
                phase = OperationPhase::ApprovalRecorded;
            }
            Some("completeReview")
                if matches!(
                    phase,
                    OperationPhase::PublishingFindings
                        | OperationPhase::FindingsVerified
                        | OperationPhase::ApprovalRecorded
                ) && id.is_none() =>
            {
                phase = OperationPhase::ReviewCompleted;
            }
            Some("reopenThread") if phase == OperationPhase::ReviewCompleted => {
                if id.is_none_or(|id| !findings.contains(id) || !reopen.insert(id)) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    phase == OperationPhase::ReviewCompleted
}

/// Builds the schema-1 operation record shared with PowerShell readers.
fn operation(name: &str, finding: Option<&str>, anchor: &Value, downgraded: bool) -> Value {
    json!({"operation": name, "findingId": finding, "outcome": "pending", "anchor": anchor,
        "wasDowngraded": downgraded, "threadId": null, "commentId": null, "message": null})
}

/// Validates the complete plan before any provider effect.
fn validate_plan(plan: &[PublicationPlanItem]) -> Result<(), AppError> {
    let mut ids = HashSet::new();
    let mut replies = false;
    for entry in plan {
        let id = entry.finding_id.as_str();
        if id.trim().is_empty() || entry.body.trim().is_empty() || !ids.insert(id) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Malformed publication plan",
            ));
        }
        if entry.operation == PublicationOperation::Reply {
            replies = true;
            if entry.thread_id.as_deref().is_none_or(str::is_empty) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Reply requires a thread identifier",
                ));
            }
        } else {
            if replies
                || entry.requires_reopen
                || entry
                    .anchor
                    .as_ref()
                    .is_none_or(|anchor| anchor.path().is_empty())
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid anchor or publication order",
                ));
            }
            let line_valid = match &entry.anchor {
                Some(ResolvedAnchor::Line {
                    start_line,
                    end_line,
                    ..
                }) => start_line <= end_line,
                _ => false,
            };
            if entry.operation == PublicationOperation::NewLineThread && !line_valid
                || entry.operation == PublicationOperation::NewFileThread
                    && entry.anchor.as_ref().is_none_or(ResolvedAnchor::is_line)
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid anchor or publication order",
                ));
            }
        }
    }
    Ok(())
}

/// Checks local transaction inputs before any authorized preflight mutation.
pub(crate) fn preflight(
    target: &Value,
    state: &Value,
    plan: &[PublicationPlanItem],
) -> Result<(), AppError> {
    if !valid_target(target) || !state.is_object() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid publication target or state",
        ));
    }
    validate_plan(plan)
}

/// Distinguishes proven provider refusals from unknown write outcomes.
fn refusal(error: &AppError, platform: &Value) -> bool {
    let kind = classification(error);
    matches!(
        kind,
        ss_ai_runtime::ErrorKind::PermissionDenied
            | ss_ai_runtime::ErrorKind::Authentication
            | ss_ai_runtime::ErrorKind::ValidationRefusal
    ) || (platform == "gitHub" && kind == ss_ai_runtime::ErrorKind::ExplicitRateLimited)
        || (platform == "azureDevOps" && kind == ss_ai_runtime::ErrorKind::RateLimited)
}

/// Couples each journaled effect identity to its replay-safety classification.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EffectKind {
    StartReview,
    NewLineThread,
    NewFileThread,
    Reply,
    VerifyFindings,
    ApproveReview,
    CompleteReview,
    Verify,
}

impl EffectKind {
    /// Returns the stable operation name stored in publication records.
    fn operation_name(self) -> &'static str {
        match self {
            Self::StartReview => "startReview",
            Self::NewLineThread => "newLineThread",
            Self::NewFileThread => "newFileThread",
            Self::Reply => "reply",
            Self::VerifyFindings => "verifyFindings",
            Self::ApproveReview => "approveReview",
            Self::CompleteReview => "completeReview",
            Self::Verify => "verify",
        }
    }

    /// Converts a validated finding operation into its effect kind.
    fn finding(name: &str) -> Option<Self> {
        match name {
            "newLineThread" => Some(Self::NewLineThread),
            "newFileThread" => Some(Self::NewFileThread),
            "reply" => Some(Self::Reply),
            _ => None,
        }
    }

    /// Identifies reads whose failure cannot leave an unknown provider write.
    fn is_read_only(self) -> bool {
        matches!(self, Self::VerifyFindings | Self::Verify)
    }
}

/// Marks storage failures so cleanup cannot follow a failed durable write.
fn save(journal: &mut dyn Journal, result: &Value) -> Result<(), AppError> {
    journal.write(result).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::JournalFailure,
            format!("Cannot persist publication record: {error}"),
        )
    })
}

/// Returns the provider-independent spelling of an anchor side.
const fn anchor_side_name(anchor: &ResolvedAnchor) -> &'static str {
    match anchor {
        ResolvedAnchor::Line {
            side: AnchorSide::Left,
            ..
        } => "left",
        _ => "right",
    }
}

/// Requires provider readback to identify every endpoint of a line range.
fn anchor_matches_comment(anchor: &ResolvedAnchor, comment: &Value) -> bool {
    let ResolvedAnchor::Line {
        start_line,
        end_line,
        ..
    } = anchor
    else {
        return false;
    };
    let start = u64::from(start_line.get());
    let end = u64::from(end_line.get());
    if comment["line"].as_u64() != Some(end) {
        return false;
    }
    // Providers may omit the start for a single-line anchor, but a range
    // cannot be confirmed without evidence of both endpoints.
    match comment.get("startLine") {
        None | Some(Value::Null) => start == end,
        Some(actual) => actual.as_u64() == Some(start),
    }
}

/// Confirms accepted comments against receipts and provider-supported order.
///
/// Review-scoped readback preserves the complete plan order. Independent
/// threads only expose order within each thread; the journal records the
/// sequential dispatch order across them.
fn verify_comments(
    result: &Value,
    plan: &[PublicationPlanItem],
    verification: &Value,
    published: bool,
) -> Result<(), AppError> {
    if verification["reviewId"] != result["reviewId"] {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Verification names a different review",
        ));
    }

    if result["platform"] == "gitHub" && !published && verification["state"] != "PENDING" {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub draft review is not pending",
        ));
    }
    // Azure threads are independently visible; only comments within a thread
    // have a comparable readback order. The journal retains dispatch order.
    let independent_threads = verification["commentsOrder"] == "unavailable";
    let comments = verification["comments"].as_array().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::Service,
            "Verification omitted comments",
        )
    })?;
    let mut next_comment = 0;
    let mut matched = HashSet::new();
    let mut positions = HashMap::new();
    for (index, entry) in plan.iter().enumerate() {
        let record_index = index
            .checked_add(1)
            .expect("A plan index fits after the start operation");
        let record = &result["operations"][record_index];
        let comment_id = record["commentId"].as_str().unwrap_or_default();
        let thread_id = record["threadId"].as_str().unwrap_or_default();
        let found = comments
            .iter()
            .enumerate()
            .skip(if independent_threads { 0 } else { next_comment })
            .find(|(index, comment)| {
                if matched.contains(index)
                    || thread_id.is_empty()
                    || comment["threadId"].as_str() != Some(thread_id)
                {
                    false
                } else if !comment_id.is_empty() {
                    comment["id"].as_str() == Some(comment_id)
                } else {
                    comment["body"].as_str() == Some(entry.body.as_str())
                }
            })
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    format!("Missing or reordered finding {}", entry.finding_id),
                )
            })?;
        // Other comments may appear between findings, but a finding cannot
        // satisfy an earlier plan entry after a later entry has been seen.
        next_comment = found
            .0
            .checked_add(1)
            .expect("A comment index fits within its collection");
        matched.insert(found.0);
        let comment = found.1;
        if independent_threads {
            let position = comment["threadCommentPosition"].as_u64();
            if let Some(previous) = positions.insert(thread_id, position) {
                let ordered = previous
                    .zip(position)
                    .is_some_and(|(previous, position)| previous < position);
                if !ordered {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Provider thread comment order is missing or does not match",
                    ));
                }
            }
        }
        if comment["body"].as_str() != Some(entry.body.as_str())
            || (published && comment["isPublished"] != true)
            || (result["platform"] == "gitHub"
                && !published
                && (comment["isPublished"] != false
                    || comment.get("state").is_some_and(|state| state != "PENDING")))
            || (entry.operation == PublicationOperation::Reply
                && comment["threadId"].as_str() != entry.thread_id.as_deref())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Finding body or visibility does not match",
            ));
        }
        if entry.operation != PublicationOperation::Reply
            && entry.anchor.as_ref().is_some_and(|anchor| {
                let path = anchor.path();
                comment["path"].as_str() != Some(path)
                    || (entry.operation == PublicationOperation::NewFileThread
                        && (comment["subjectType"] != "FILE" || !comment["line"].is_null()))
                    || (entry.operation == PublicationOperation::NewLineThread
                        && (comment["subjectType"] != "LINE"
                            || !anchor_matches_comment(anchor, comment)
                            || comment["side"].as_str().is_none_or(|side| {
                                side.is_empty()
                                    || !side.eq_ignore_ascii_case(anchor_side_name(anchor))
                            })))
            })
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Finding anchor does not match",
            ));
        }
    }
    Ok(())
}

/// Confirms the completed review, verdict, approval and findings against readback.
fn verify_completed(
    result: &Value,
    plan: &[PublicationPlanItem],
    summary: &str,
    approve: bool,
    approval_index: Option<usize>,
    verification: &Value,
) -> Result<(), AppError> {
    if verification["isPublished"] != true
        || verification["body"].as_str() != Some(summary)
        || verification["url"]
            .as_str()
            .is_none_or(|url| url.trim().is_empty())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Published review, URL, or summary does not match",
        ));
    }
    if result["platform"] == "gitHub"
        && verification["state"] != if approve { "APPROVED" } else { "COMMENTED" }
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Published GitHub review verdict does not match",
        ));
    }
    if let Some(index) = approval_index {
        let receipt = &result["operations"][index]["receipt"];
        let approval = &verification["approval"];
        let matching_id = receipt["id"]
            .as_str()
            .zip(approval["id"].as_str())
            .is_some_and(|(expected, actual)| {
                !expected.is_empty() && expected.eq_ignore_ascii_case(actual)
            });
        if !matching_id
            || approval["vote"] != 10
            || !approval["isRequired"].is_boolean()
            || approval["isRequired"] != receipt["isRequired"]
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Published Azure DevOps approval does not match",
            ));
        }
    }
    verify_comments(result, plan, verification, true)
}

/// Returns the compact schema-1 outcome consumed by the command layer.
fn outcome(result: &Value, path: &str) -> Value {
    let batch_operations = result["batches"]
        .as_array()
        .expect("Constructed batches")
        .iter()
        .flat_map(|batch| {
            batch["operations"]
                .as_array()
                .expect("Constructed batch operations")
                .iter()
        });
    let operations = batch_operations
        .chain(
            result["followUpOperations"]
                .as_array()
                .expect("Constructed follow-up operations")
                .iter(),
        )
        .collect::<Vec<_>>();
    let is_finding = |op: &Value| {
        matches!(
            op["operation"].as_str(),
            Some("newLineThread" | "newFileThread" | "reply")
        )
    };
    json!({"schemaVersion": 1, "status": result["status"], "message": result["message"],
        "platform": result["platform"], "pullRequestUrl": result["pullRequestUrl"],
        "reviewId": result["reviewId"], "reviewUrl": result["reviewUrl"], "resultPath": path,
        "publishedFindingCount": operations.iter().filter(|op| is_finding(op) && op["outcome"] == "succeeded").count(),
        "failedOperationCount": operations.iter().filter(|op| op["outcome"] == "failed").count(),
        "ambiguousOperationCount": operations.iter().filter(|op| op["outcome"] == "ambiguous").count(),
        "downgradedAnchorCount": operations.iter().filter(|op| is_finding(op) && op["wasDowngraded"] == true).count()})
}

/// Produces a compact intermediate-batch summary with no verdict or full report.
fn intermediate_batch_body(
    batch_index: usize,
    total_batches: usize,
    source_commit: &str,
    finding_count: usize,
) -> String {
    format!(
        "[Copilot speaking]\n\nAutomated review batch {} of {total_batches} for commit {source_commit} ({finding_count} findings). The full review summary and final verdict appear in batch {total_batches} of {total_batches}.",
        batch_index
            .checked_add(1)
            .expect("Batch number fits in usize")
    )
}

/// Builds one durable batch record from an exact contiguous plan slice.
fn batch_record(
    batch_index: usize,
    total_batches: usize,
    finding_ids: &[PublicationPlanItem],
    body: &str,
    approve: bool,
    verify_findings: bool,
) -> Value {
    let mut operations = vec![operation("startReview", None, &Value::Null, false)];
    for entry in finding_ids {
        operations.push(operation(
            entry.operation.as_str(),
            Some(&entry.finding_id),
            &to_value(&entry.anchor).expect("Publication anchors serialize"),
            entry.was_downgraded,
        ));
    }
    if verify_findings {
        operations.push(operation("verifyFindings", None, &Value::Null, false));
    }
    if approve && verify_findings {
        operations.push(operation("approveReview", None, &Value::Null, false));
    }
    operations.push(operation("completeReview", None, &Value::Null, false));
    debug_assert!(valid_operations(&operations));
    json!({
        "batchIndex": batch_index,
        "totalBatches": total_batches,
        "findingIds": finding_ids.iter().map(|entry| entry.finding_id.as_str()).collect::<Vec<_>>(),
        "batchBody": body,
        "approve": approve,
        "status": "pending",
        "reviewId": null,
        "reviewUrl": null,
        "everAmbiguousSubmit": false,
        "submitAttempts": [],
        "operations": operations,
        "preCompletionVerification": null,
        "verification": null
    })
}

/// Persists one operation under its batch while retaining the top-level authority fields.
fn batch_effect(
    journal: &mut dyn Journal,
    result: &mut Value,
    batch_index: usize,
    operation_index: Option<usize>,
    kind: EffectKind,
    action: impl FnOnce() -> Result<Value, AppError>,
) -> Result<Value, AppError> {
    let name = kind.operation_name();
    let intent = json!({"batchIndex":batch_index,"operation":name,"index":operation_index});
    result["inFlight"] = intent.clone();
    if !kind.is_read_only()
        && let Some(index) = operation_index
    {
        result["batches"][batch_index]["operations"][index]["outcome"] = json!("ambiguous");
        sync_legacy_batch_operations(result, batch_index);
    }

    if let Err(error) = save(journal, result) {
        result["inFlight"] = intent;
        return Err(error);
    }
    match action() {
        Ok(receipt) => {
            if let Some(index) = operation_index {
                let operation = &mut result["batches"][batch_index]["operations"][index];
                operation["outcome"] = json!("succeeded");
                operation["receipt"] = receipt.clone();
                match kind {
                    EffectKind::StartReview => {
                        result["batches"][batch_index]["reviewId"] = receipt["reviewId"].clone();
                        result["reviewId"] = receipt["reviewId"].clone();
                    }
                    EffectKind::CompleteReview => {
                        result["batches"][batch_index]["reviewUrl"] = receipt["url"].clone();
                        result["reviewUrl"] = receipt["url"].clone();
                    }
                    EffectKind::NewLineThread | EffectKind::NewFileThread | EffectKind::Reply => {
                        operation["threadId"] = receipt["threadId"].clone();
                        operation["commentId"] = receipt["commentId"].clone();
                    }
                    _ => {}
                }
            }
            match kind {
                EffectKind::VerifyFindings => {
                    result["batches"][batch_index]["preCompletionVerification"] = receipt.clone();
                    result["preCompletionVerification"] = receipt.clone();
                }
                EffectKind::Verify => {
                    result["batches"][batch_index]["verification"] = receipt.clone();
                    result["verification"] = receipt.clone();
                }
                _ => {}
            }
            result["inFlight"] = Value::Null;
            sync_legacy_batch_operations(result, batch_index);
            save(journal, result)?;
            Ok(receipt)
        }
        Err(error) => {
            if let Some(index) = operation_index {
                result["batches"][batch_index]["operations"][index]["outcome"] = json!(if kind
                    .is_read_only()
                    || refusal(&error, &result["platform"])
                {
                    "failed"
                } else {
                    "ambiguous"
                });
                result["batches"][batch_index]["operations"][index]["message"] =
                    json!(error.to_string());
            }
            if kind == EffectKind::VerifyFindings {
                if let Some(index) = operation_index {
                    result["batches"][batch_index]["operations"][index]["receipt"] = Value::Null;
                }
                result["batches"][batch_index]["preCompletionVerification"] = Value::Null;
                result["preCompletionVerification"] = Value::Null;
                result["batches"][batch_index]["verification"] = Value::Null;
                result["verification"] = Value::Null;
            }
            result["inFlight"] = Value::Null;
            sync_legacy_batch_operations(result, batch_index);
            save(journal, result)?;
            Err(error)
        }
    }
}

/// Retains uncertainty when a read cannot prove an already-uncertain mutation's outcome.
fn ambiguous_reconciliation_error(error: &AppError, operation: &str) -> AppError {
    fail(
        ss_ai_runtime::ErrorKind::AmbiguousWrite,
        format!("Could not reconcile uncertain {operation}: {error}"),
    )
}

/// Starts a draft, retrying only explicit GitHub rate-limit refusals in place.
fn start_with_recovery(
    effects: &mut dyn Effects,
    clock: &dyn Clock,
    github: bool,
) -> Result<Value, AppError> {
    let mut rate_attempt = 0;
    loop {
        match effects.start() {
            Ok(receipt)
                if receipt["reviewId"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty()) =>
            {
                return Ok(receipt);
            }
            Ok(_) => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    "Start returned no review identifier",
                ));
            }
            Err(error)
                if github
                    && classification(&error) == ss_ai_runtime::ErrorKind::ExplicitRateLimited =>
            {
                effects.note_rate_limit_slowdown();
                if rate_attempt >= MAX_GITHUB_RATE_LIMIT_RETRIES {
                    return Err(error);
                }
                clock.wait(effects.take_rate_limit_delay(rate_attempt))?;
                rate_attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Adds one finding, retrying only explicit GitHub rate-limit refusals in place.
fn add_with_recovery(
    effects: &mut dyn Effects,
    operation: &PublicationPlanItem,
    clock: &dyn Clock,
    github: bool,
) -> Result<Value, AppError> {
    let mut rate_attempt = 0;
    loop {
        match effects.add(operation) {
            Ok(receipt)
                if receipt["threadId"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
                    && receipt["commentId"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty()) =>
            {
                return Ok(receipt);
            }
            Ok(_) => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    "Finding returned no complete receipt",
                ));
            }
            Err(error)
                if github
                    && classification(&error) == ss_ai_runtime::ErrorKind::ExplicitRateLimited =>
            {
                effects.note_rate_limit_slowdown();
                if rate_attempt >= MAX_GITHUB_RATE_LIMIT_RETRIES {
                    return Err(error);
                }
                clock.wait(effects.take_rate_limit_delay(rate_attempt))?;
                rate_attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Discards one exact GitHub pending review with bounded rate-limit recovery.
pub(crate) fn discard_review_with_recovery(
    effects: &mut dyn Effects,
    clock: &dyn Clock,
    review_id: &str,
) -> Result<(), AppError> {
    let mut rate_attempt = 0;
    loop {
        match effects.discard_review(review_id) {
            Err(error)
                if classification(&error) == ss_ai_runtime::ErrorKind::ExplicitRateLimited =>
            {
                effects.note_rate_limit_slowdown();
                if rate_attempt >= MAX_GITHUB_RATE_LIMIT_RETRIES {
                    return Err(error);
                }
                clock.wait(effects.take_rate_limit_delay(rate_attempt))?;
                rate_attempt += 1;
            }
            result => return result,
        }
    }
}

/// Deletes every pending draft belonging to the authenticated GitHub account.
fn discard_authenticated_pending_drafts(
    effects: &mut dyn Effects,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    for review_id in effects.list_pending_reviews()? {
        discard_review_with_recovery(effects, clock, &review_id)?;
    }
    Ok(())
}
/// Retries transaction-managed GitHub thread reopen throttling.
fn reopen_with_recovery(
    effects: &mut dyn Effects,
    clock: &dyn Clock,
    github: bool,
    thread_id: &str,
    own_comment_id: Option<&str>,
    all_own_comment_ids: &HashSet<String>,
) -> Result<bool, AppError> {
    let mut rate_attempt = 0;
    loop {
        match effects.reopen(thread_id, own_comment_id, all_own_comment_ids) {
            Err(error)
                if github
                    && classification(&error) == ss_ai_runtime::ErrorKind::ExplicitRateLimited =>
            {
                effects.note_rate_limit_slowdown();
                if rate_attempt >= MAX_GITHUB_RATE_LIMIT_RETRIES {
                    return Err(error);
                }
                clock.wait(effects.take_rate_limit_delay(rate_attempt))?;
                rate_attempt += 1;
            }
            result => return result,
        }
    }
}

/// Mirrors one batch in the flattened operation list retained for command compatibility.
fn sync_legacy_batch_operations(result: &mut Value, batch_index: usize) {
    let offset = result["batches"]
        .as_array()
        .expect("Constructed batches")
        .iter()
        .take(batch_index)
        .map(|batch| {
            batch["operations"]
                .as_array()
                .expect("Constructed batch operations")
                .len()
        })
        .sum::<usize>();
    let operations = result["batches"][batch_index]["operations"]
        .as_array()
        .expect("Constructed batch operations")
        .clone();
    let legacy = result["operations"]
        .as_array_mut()
        .expect("Constructed compatibility operations");
    for (index, operation) in operations.into_iter().enumerate() {
        legacy[offset + index] = operation;
    }
}

/// Reconciles a prior submit and its final draft verification with readback.
fn reconcile_completed_batch(
    result: &mut Value,
    batch_index: usize,
    complete_index: usize,
    verify_index: Option<usize>,
    published: &Value,
) {
    let review_id = result["batches"][batch_index]["reviewId"].clone();
    let review_url = published["url"].clone();
    let operations = result["batches"][batch_index]["operations"]
        .as_array_mut()
        .expect("Validated batch operations");

    operations[complete_index]["outcome"] = json!("succeeded");
    operations[complete_index]["message"] = Value::Null;
    operations[complete_index]["receipt"] = json!({
        "reviewId": review_id,
        "url": review_url
    });
    if let Some(verify_index) = verify_index {
        operations[verify_index]["outcome"] = json!("succeeded");
        operations[verify_index]["message"] = Value::Null;
        operations[verify_index]["receipt"] = published.clone();
        result["batches"][batch_index]["preCompletionVerification"] = published.clone();
        result["preCompletionVerification"] = published.clone();
    }
    result["batches"][batch_index]["verification"] = published.clone();
    result["reviewId"] = review_id;
    result["verification"] = published.clone();
    result["batches"][batch_index]["reviewUrl"] = review_url.clone();
    result["reviewUrl"] = review_url;
    sync_legacy_batch_operations(result, batch_index);
}

/// Mirrors one post-publication operation in the compatibility list.
fn sync_legacy_follow_up(result: &mut Value, follow_up_index: usize) {
    let offset = result["batches"]
        .as_array()
        .expect("Constructed batches")
        .iter()
        .map(|batch| {
            batch["operations"]
                .as_array()
                .expect("Constructed batch operations")
                .len()
        })
        .sum::<usize>();
    result["operations"][offset + follow_up_index] =
        result["followUpOperations"][follow_up_index].clone();
}

/// Polls a submission's read-only state after an uncertain mutation.
fn poll_review_state(
    journal: &mut dyn Journal,
    result: &mut Value,
    batch_index: usize,
    effects: &mut dyn Effects,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    for delay in SUBMIT_POLL_DELAYS {
        result["inFlight"] =
            json!({"batchIndex":batch_index,"operation":"completeReview","index":null});
        save(journal, result)?;
        clock.wait(delay)?;
        let state = effects.review_state()?;
        if state["state"] != "PENDING" {
            return Ok(state);
        }
    }
    Ok(json!({"state":"PENDING"}))
}

/// Submits one batch with sticky ambiguity and bounded confirmed retries.
#[expect(
    clippy::too_many_arguments,
    reason = "Submit recovery keeps the journal, batch, verdict, provider, and clock boundaries explicit"
)]
fn complete_with_recovery(
    journal: &mut dyn Journal,
    result: &mut Value,
    batch_index: usize,
    complete_index: usize,
    summary: &str,
    approve: bool,
    effects: &mut dyn Effects,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let review_id = result["batches"][batch_index]["reviewId"].clone();
    let mut accepted: Option<Value> = None;
    for attempt in 1..=MAX_GITHUB_SUBMIT_ATTEMPTS {
        if attempt > 1 {
            clock.wait(SUBMIT_RETRY_DELAYS[attempt - 2])?;
        }
        let was_ambiguous =
            result["batches"][batch_index]["everAmbiguousSubmit"].as_bool() == Some(true);
        result["inFlight"] =
            json!({"batchIndex":batch_index,"operation":"completeReview","index":complete_index});
        result["batches"][batch_index]["everAmbiguousSubmit"] = json!(true);
        result["batches"][batch_index]["operations"][complete_index]["outcome"] =
            json!("ambiguous");
        sync_legacy_batch_operations(result, batch_index);
        save(journal, result)?;
        let completion = (|| {
            let mut rate_attempt = 0;
            loop {
                match effects.complete(summary, approve) {
                    Err(error)
                        if classification(&error)
                            == ss_ai_runtime::ErrorKind::ExplicitRateLimited =>
                    {
                        effects.note_rate_limit_slowdown();
                        if rate_attempt >= MAX_GITHUB_RATE_LIMIT_RETRIES {
                            return Err(error);
                        }
                        clock.wait(effects.take_rate_limit_delay(rate_attempt))?;
                        rate_attempt += 1;
                    }
                    completion => return completion,
                }
            }
        })();
        let (outcome, kind, message) = match completion {
            Ok(receipt)
                if receipt["reviewId"] == review_id
                    && receipt["url"].as_str().is_some_and(|url| !url.is_empty()) =>
            {
                if !was_ambiguous {
                    result["batches"][batch_index]["everAmbiguousSubmit"] = json!(false);
                }
                accepted = Some(receipt.clone());
                result["batches"][batch_index]["operations"][complete_index]["outcome"] =
                    json!("succeeded");
                result["batches"][batch_index]["operations"][complete_index]["receipt"] =
                    receipt.clone();
                result["batches"][batch_index]["reviewUrl"] = receipt["url"].clone();
                result["reviewUrl"] = receipt["url"].clone();
                ("succeeded", None, None)
            }
            Ok(_) => {
                let error = "Completion returned an incomplete or mismatched receipt";
                result["batches"][batch_index]["everAmbiguousSubmit"] = json!(true);
                (
                    "ambiguous",
                    Some(ss_ai_runtime::ErrorKind::AmbiguousWrite),
                    Some(error.to_owned()),
                )
            }
            Err(error) => {
                let kind = classification(&error);
                if kind == ss_ai_runtime::ErrorKind::AmbiguousWrite {
                    result["batches"][batch_index]["everAmbiguousSubmit"] = json!(true);
                    ("ambiguous", Some(kind), Some(error.to_string()))
                } else if was_ambiguous {
                    ("ambiguous", Some(kind), Some(error.to_string()))
                } else {
                    result["batches"][batch_index]["everAmbiguousSubmit"] = json!(false);
                    ("failed", Some(kind), Some(error.to_string()))
                }
            }
        };
        let attempt_record = json!({
            "attempt": attempt,
            "outcome": outcome,
            "errorKind": kind,
            "message": message
        });
        result["batches"][batch_index]["submitAttempts"]
            .as_array_mut()
            .expect("Submit attempts are constructed as an array")
            .push(attempt_record);
        result["batches"][batch_index]["operations"][complete_index]["outcome"] = json!(outcome);
        if let Some(message) = message.as_deref() {
            result["batches"][batch_index]["operations"][complete_index]["message"] =
                json!(message);
        }
        result["inFlight"] = Value::Null;
        sync_legacy_batch_operations(result, batch_index);
        save(journal, result)?;
        if accepted.is_some() {
            break;
        }
        if outcome == "failed" {
            let error = kind.map_or_else(
                || fail(ss_ai_runtime::ErrorKind::Service, "GitHub submit failed"),
                |kind| {
                    fail(
                        kind,
                        message
                            .clone()
                            .unwrap_or_else(|| "GitHub submit failed".to_owned()),
                    )
                },
            );
            return Err(error);
        }
        if matches!(
            kind,
            Some(
                ss_ai_runtime::ErrorKind::Authentication
                    | ss_ai_runtime::ErrorKind::PermissionDenied
            )
        ) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "A definitive submit refusal followed an earlier uncertain attempt",
            ));
        }
        let state = if kind == Some(ss_ai_runtime::ErrorKind::ValidationRefusal) {
            effects.review_state()?
        } else {
            poll_review_state(journal, result, batch_index, effects, clock)?
        };
        if state["state"] != "PENDING" {
            accepted = Some(json!({
                "reviewId": review_id,
                "state": state["state"],
                "url": state["url"]
            }));
            result["batches"][batch_index]["operations"][complete_index]["outcome"] =
                json!("succeeded");
            result["batches"][batch_index]["operations"][complete_index]["receipt"] =
                accepted.clone().expect("Accepted state was constructed");
            result["batches"][batch_index]["reviewUrl"] = state["url"].clone();
            result["reviewUrl"] = state["url"].clone();
            result["inFlight"] = Value::Null;
            sync_legacy_batch_operations(result, batch_index);
            save(journal, result)?;
            break;
        }
        if kind == Some(ss_ai_runtime::ErrorKind::ValidationRefusal) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "GitHub refused the retry while the earlier submission remained uncertain",
            ));
        }
        if attempt == MAX_GITHUB_SUBMIT_ATTEMPTS {
            return Err(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "GitHub submission remained ambiguous after the bounded retry budget",
            ));
        }
    }
    accepted.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            "GitHub submission had no accepted receipt",
        )
    })?;
    batch_effect(
        journal,
        result,
        batch_index,
        None,
        EffectKind::Verify,
        || effects.verify(),
    )
}

/// Derives immutable batch records from the freshly validated publication intent.
fn derived_batch_records(
    target: &Value,
    state: &Value,
    plan: &[PublicationPlanItem],
    summary: &str,
    approve: bool,
) -> Vec<Value> {
    let batch_size = if target["platform"] == "gitHub" {
        MAX_GITHUB_COMMENTS_PER_REVIEW
    } else {
        plan.len().max(1)
    };
    let slices = plan.chunks(batch_size).collect::<Vec<_>>();
    let slices = if slices.is_empty() {
        vec![&[][..]]
    } else {
        slices
    };
    let total_batches = slices.len();
    slices
        .iter()
        .enumerate()
        .map(|(index, slice)| {
            let final_batch = index + 1 == total_batches;
            let body = if total_batches == 1 || final_batch {
                summary.to_owned()
            } else {
                intermediate_batch_body(
                    index,
                    total_batches,
                    state["sourceCommit"].as_str().unwrap_or_default(),
                    slice.len(),
                )
            };
            let mut batch = batch_record(
                index,
                total_batches,
                slice,
                &body,
                final_batch && approve,
                target["platform"] == "azureDevOps",
            );
            batch["platform"] = target["platform"].clone();
            batch
        })
        .collect()
}

/// Builds the immutable post-publication reopen intent from the approved plan.
fn derived_follow_up_operations(plan: &[PublicationPlanItem]) -> Vec<Value> {
    plan.iter()
        .filter(|entry| entry.requires_reopen)
        .map(|entry| {
            let mut operation =
                operation("reopenThread", Some(&entry.finding_id), &Value::Null, false);
            operation["receipt"] = Value::Null;
            operation
        })
        .collect()
}

/// Executes all batches and the single post-publication follow-up phase.
#[expect(
    clippy::too_many_arguments,
    reason = "The in-memory journal boundary mirrors the composition transaction inputs"
)]
#[expect(
    clippy::cognitive_complexity,
    reason = "The function is the single retained-journal transaction boundary for batch, submit, and follow-up state"
)]
fn execute_inner_with_recovery(
    journal: &mut dyn Journal,
    effects: &mut dyn Effects,
    target: &Value,
    state: &Value,
    plan: &[PublicationPlanItem],
    summary: &str,
    approve: bool,
    now: &str,
    path: &str,
    clock: &dyn Clock,
    publication_intent_digest: &str,
    recovery: Option<&RecoveryPlan>,
) -> Result<Value, AppError> {
    preflight(target, state, plan)?;
    let batch_size = if target["platform"] == "gitHub" {
        MAX_GITHUB_COMMENTS_PER_REVIEW
    } else {
        plan.len().max(1)
    };
    let slices = plan.chunks(batch_size).collect::<Vec<_>>();
    let slices = if slices.is_empty() {
        vec![&[][..]]
    } else {
        slices
    };
    let total_batches = slices.len();
    let expected_batches = derived_batch_records(target, state, plan, summary, approve);
    let follow_up_operations = derived_follow_up_operations(plan);
    let reviewed_source_commit = state
        .get("reviewedSourceCommit")
        .unwrap_or_else(|| &state["sourceCommit"]);
    let reviewed_merge_base_commit = state
        .get("reviewedMergeBaseCommit")
        .unwrap_or_else(|| &state["mergeBaseCommit"]);
    let legacy_operations = expected_batches
        .iter()
        .flat_map(|batch| {
            batch["operations"]
                .as_array()
                .expect("Constructed batch operations")
                .iter()
                .cloned()
        })
        .chain(follow_up_operations.iter().cloned())
        .collect::<Vec<_>>();
    let fresh = json!({"schemaVersion": JOURNAL_SCHEMA_VERSION, "startedUtc": now, "platform": target["platform"],
        "target": target, "pullRequestUrl": target["webUrl"], "sourceCommit": state["sourceCommit"],
        "mergeBaseCommit": state["mergeBaseCommit"],
        "reviewedSourceCommit": reviewed_source_commit,
        "reviewedMergeBaseCommit": reviewed_merge_base_commit,
        "publicationIntentDigest": publication_intent_digest,
        "status": "inProgress", "reviewId": null, "reviewUrl": null,
        "batchCount": total_batches, "completedBatchCount": 0, "batches": expected_batches,
        "followUpOperations": follow_up_operations, "message": null,
        "operations": legacy_operations, "preCompletionVerification": null,
        "verification": null, "inFlight": null});
    let mut result = fresh.clone();
    if let Some(recovery) = recovery.filter(|recovery| recovery.same_intent) {
        for (batch_index, state) in recovery.batch_states.iter().enumerate() {
            if *state != BatchRecoveryState::Submitted {
                continue;
            }
            let batch = recovery.prior["batches"][batch_index].clone();
            let published = recovery.verified_batches[batch_index]
                .as_ref()
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Submitted batch lacks readback verification",
                    )
                })?;
            let operations = batch["operations"]
                .as_array()
                .expect("Validated batch operations");
            let complete_index = operations
                .iter()
                .position(|operation| operation["operation"] == "completeReview")
                .expect("Batch includes completion");
            let verify_index = operations
                .iter()
                .position(|operation| operation["operation"] == "verifyFindings");
            result["batches"][batch_index] = batch;
            reconcile_completed_batch(
                &mut result,
                batch_index,
                complete_index,
                verify_index,
                published,
            );
            result["batches"][batch_index]["status"] = json!("succeeded");
            result["completedBatchCount"] = json!(batch_index + 1);
            sync_legacy_batch_operations(&mut result, batch_index);
        }
        result["followUpOperations"] = recovery.prior["followUpOperations"].clone();
        let follow_up_offset = result["operations"]
            .as_array()
            .expect("Constructed operations")
            .len()
            - result["followUpOperations"]
                .as_array()
                .expect("Constructed follow-up operations")
                .len();
        let recovered_follow_ups = result["followUpOperations"]
            .as_array()
            .expect("Constructed follow-up operations")
            .clone();
        for (index, operation) in recovered_follow_ups.into_iter().enumerate() {
            result["operations"][follow_up_offset + index] = operation;
        }
    }
    save(journal, &result)?;

    if let Some(recovery) = recovery {
        for review_id in &recovery.pending_review_ids {
            discard_review_with_recovery(effects, clock, review_id).map_err(|error| {
                fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    format!("Cannot confirm deletion of pending review {review_id}: {error}"),
                )
            })?;
        }
    }

    let mut prior_batch_submitted = false;
    for (batch_index, slice) in slices.iter().enumerate() {
        if recovery.is_some_and(|recovery| {
            recovery.same_intent
                && recovery.batch_states.get(batch_index) == Some(&BatchRecoveryState::Submitted)
        }) {
            prior_batch_submitted = true;
            continue;
        }
        if prior_batch_submitted && target["platform"] == "gitHub" {
            effects.wait_between_batches()?;
        }
        let expected_batch = fresh["batches"][batch_index].clone();
        let plan = *slice;
        let body = expected_batch["batchBody"]
            .as_str()
            .expect("Batch body is constructed")
            .to_owned();
        let batch_approve = expected_batch["approve"] == true;
        let complete_index = expected_batch["operations"]
            .as_array()
            .expect("Batch operations are constructed")
            .len()
            - 1;
        let verify_index = expected_batch["operations"]
            .as_array()
            .expect("Batch operations are constructed")
            .iter()
            .position(|operation| operation["operation"] == "verifyFindings");

        let github = target["platform"] == "gitHub";
        if github {
            let max_attempts = MAX_GITHUB_BATCH_STAGING_ATTEMPTS;
            let mut staged = false;
            let mut final_error = None;
            for staging_attempt in 1..=max_attempts {
                let clean_first_fresh_batch = recovery.is_none()
                    && batch_index == 0
                    && staging_attempt == 1
                    && state["pendingReviewId"].is_null();
                if !clean_first_fresh_batch {
                    discard_authenticated_pending_drafts(effects, clock)?;
                }
                result["batches"][batch_index] = expected_batch.clone();
                result["batches"][batch_index]["status"] = json!("inProgress");
                result["status"] = json!("inProgress");
                result["message"] = Value::Null;
                sync_legacy_batch_operations(&mut result, batch_index);
                save(journal, &result)?;

                let staging = (|| -> Result<(), AppError> {
                    batch_effect(
                        journal,
                        &mut result,
                        batch_index,
                        Some(0),
                        EffectKind::StartReview,
                        || start_with_recovery(effects, clock, true),
                    )?;
                    for (index, entry) in plan.iter().enumerate() {
                        let kind =
                            EffectKind::finding(entry.operation.as_str()).ok_or_else(|| {
                                fail(
                                    ss_ai_runtime::ErrorKind::InvalidState,
                                    "Validated publication plan contains an unknown operation",
                                )
                            })?;
                        batch_effect(
                            journal,
                            &mut result,
                            batch_index,
                            Some(index + 1),
                            kind,
                            || add_with_recovery(effects, entry, clock, true),
                        )?;
                    }
                    Ok(())
                })();
                match staging {
                    Ok(()) => {
                        staged = true;
                        break;
                    }
                    Err(error)
                        if classification(&error) == ss_ai_runtime::ErrorKind::JournalFailure =>
                    {
                        return Err(error);
                    }
                    Err(error) => {
                        let kind = classification(&error);
                        let can_rebuild = staging_attempt < max_attempts
                            && matches!(
                                kind,
                                ss_ai_runtime::ErrorKind::AmbiguousWrite
                                    | ss_ai_runtime::ErrorKind::Service
                            );
                        if can_rebuild {
                            effects.note_rate_limit_slowdown();
                            clock.wait(GITHUB_RECOVERY_COOLDOWN)?;
                            continue;
                        }
                        _ = discard_authenticated_pending_drafts(effects, clock);
                        final_error = Some(error);
                        break;
                    }
                }
            }
            if !staged {
                let error = final_error.unwrap_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::AmbiguousWrite,
                        "GitHub staging exhausted its rebuild budget",
                    )
                });
                result["status"] = json!("failed");
                result["batches"][batch_index]["status"] = json!("failed");
                result["message"] = json!(error.to_string());
                save(journal, &result)?;
                return Err(error);
            }
        } else {
            result["batches"][batch_index] = expected_batch.clone();
            result["batches"][batch_index]["status"] = json!("inProgress");
            result["status"] = json!("inProgress");
            result["message"] = Value::Null;
            sync_legacy_batch_operations(&mut result, batch_index);
            save(journal, &result)?;
            let run = (|| -> Result<(), AppError> {
                batch_effect(
                    journal,
                    &mut result,
                    batch_index,
                    Some(0),
                    EffectKind::StartReview,
                    || effects.start(),
                )?;
                for (index, entry) in plan.iter().enumerate() {
                    let kind = EffectKind::finding(entry.operation.as_str()).ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Validated publication plan contains an unknown operation",
                        )
                    })?;
                    batch_effect(
                        journal,
                        &mut result,
                        batch_index,
                        Some(index + 1),
                        kind,
                        || effects.add(entry),
                    )?;
                }
                let verification_index =
                    verify_index.expect("Azure DevOps batches verify findings");
                let verification = batch_effect(
                    journal,
                    &mut result,
                    batch_index,
                    Some(verification_index),
                    EffectKind::VerifyFindings,
                    || effects.verify_findings(),
                )?;
                verify_comments(&result["batches"][batch_index], plan, &verification, false)?;
                Ok(())
            })();
            if let Err(error) = run {
                result["status"] = json!("failed");
                result["batches"][batch_index]["status"] = json!("failed");
                result["message"] = json!(error.to_string());
                save(journal, &result)?;
                return Err(error);
            }
        }

        let completion = (|| -> Result<(), AppError> {
            if github {
                let published = complete_with_recovery(
                    journal,
                    &mut result,
                    batch_index,
                    complete_index,
                    &body,
                    batch_approve,
                    effects,
                    clock,
                )?;
                verify_completed(
                    &result["batches"][batch_index],
                    plan,
                    &body,
                    batch_approve,
                    None,
                    &published,
                )?;
            } else {
                let approval_index = if batch_approve {
                    let index = complete_index - 1;
                    let approval =
                        effect_batch_approve(journal, &mut result, batch_index, index, effects)?;
                    if approval["id"].as_str().is_none_or(str::is_empty) {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::AmbiguousWrite,
                            "Approval returned an incomplete receipt",
                        ));
                    }
                    Some(index)
                } else {
                    None
                };
                let receipt = batch_effect(
                    journal,
                    &mut result,
                    batch_index,
                    Some(complete_index),
                    EffectKind::CompleteReview,
                    || effects.complete(&body, batch_approve),
                )?;
                if receipt["reviewId"] != result["batches"][batch_index]["reviewId"] {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::AmbiguousWrite,
                        "Completion returned a different review",
                    ));
                }
                let published = batch_effect(
                    journal,
                    &mut result,
                    batch_index,
                    None,
                    EffectKind::Verify,
                    || effects.verify(),
                )?;
                verify_completed(
                    &result["batches"][batch_index],
                    plan,
                    &body,
                    batch_approve,
                    approval_index,
                    &published,
                )?;
            }
            Ok(())
        })();
        if let Err(error) = completion {
            result["status"] = json!("failed");
            result["batches"][batch_index]["status"] = json!("failed");
            result["message"] = json!(error.to_string());
            save(journal, &result)?;
            return Err(error);
        }
        result["batches"][batch_index]["status"] = json!("succeeded");
        result["completedBatchCount"] = json!(batch_index + 1);
        save(journal, &result)?;
        prior_batch_submitted = true;
    }
    let mut follow_up_results = HashMap::new();
    for operation in result["followUpOperations"]
        .as_array()
        .expect("Constructed follow-up operations")
    {
        // Only completed prior attempts are reusable; ambiguous recovery attempts need a live reconcile.
        if operation["outcome"] == "succeeded"
            && let Some(thread) = operation["threadId"].as_str()
        {
            follow_up_results
                .entry(thread.to_owned())
                .or_insert_with(|| operation.clone());
        }
    }

    for (offset, entry) in plan
        .iter()
        .filter(|entry| entry.requires_reopen)
        .enumerate()
    {
        if result["followUpOperations"][offset]["outcome"] == "succeeded" {
            continue;
        }
        let thread = entry.thread_id.as_deref().unwrap_or_default();
        result["followUpOperations"][offset]["threadId"] = json!(thread);
        if let Some(prior) = follow_up_results.get(thread) {
            result["followUpOperations"][offset]["outcome"] = prior["outcome"].clone();
            result["followUpOperations"][offset]["message"] = prior["message"].clone();
            result["followUpOperations"][offset]["receipt"] = if prior["outcome"] == "succeeded" {
                json!({"threadId": thread, "reopened": false})
            } else {
                prior["receipt"].clone()
            };
            sync_legacy_follow_up(&mut result, offset);
            save(journal, &result)?;
            continue;
        }

        result["followUpOperations"][offset]["outcome"] = json!("ambiguous");
        result["inFlight"] = json!({"batchIndex":null,"operation":"reopenThread","index":offset});
        sync_legacy_follow_up(&mut result, offset);
        save(journal, &result)?;
        let own_comment_id = result["batches"].as_array().and_then(|batches| {
            batches.iter().find_map(|batch| {
                let operations = batch["operations"].as_array()?;
                operations
                    .iter()
                    .find(|operation| {
                        operation["operation"] == "reply" && operation["threadId"] == thread
                    })
                    .and_then(|operation| operation["commentId"].as_str())
            })
        });
        if target["platform"] == "gitHub" && own_comment_id.is_none() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "GitHub follow-up has no recorded reply comment",
            ));
        }
        let all_own_comment_ids = result["batches"]
            .as_array()
            .expect("Validated publication batches")
            .iter()
            .flat_map(|batch| {
                batch["operations"]
                    .as_array()
                    .expect("Validated publication operations")
            })
            .filter(|operation| {
                operation["operation"] == "reply" && operation["outcome"] == "succeeded"
            })
            .filter_map(|operation| operation["commentId"].as_str().map(str::to_owned))
            .collect::<HashSet<_>>();
        let reopened = reopen_with_recovery(
            effects,
            clock,
            target["platform"] == "gitHub",
            thread,
            own_comment_id,
            &all_own_comment_ids,
        );
        result["inFlight"] = Value::Null;
        result["followUpOperations"][offset]["outcome"] = json!(match &reopened {
            Ok(_) => "succeeded",
            Err(error) if refusal(error, &result["platform"]) => "failed",
            Err(_) => "ambiguous",
        });
        match &reopened {
            Ok(reopened) => {
                result["followUpOperations"][offset]["receipt"] =
                    json!({"threadId": thread, "reopened": reopened});
                result["followUpOperations"][offset]["message"] = Value::Null;
            }
            Err(error) => {
                result["followUpOperations"][offset]["message"] = json!(error.to_string());
            }
        }
        sync_legacy_follow_up(&mut result, offset);
        save(journal, &result)?;
        follow_up_results.insert(
            thread.to_owned(),
            result["followUpOperations"][offset].clone(),
        );
        if let Err(error) = reopened
            && (classification(&error) == ss_ai_runtime::ErrorKind::JournalFailure
                || !result["inFlight"].is_null())
        {
            return Err(error);
        }
    }
    let mut failed_threads = HashSet::new();
    let failures = result["followUpOperations"]
        .as_array()
        .expect("Constructed follow-up operations")
        .iter()
        .filter(|operation| operation["outcome"] != "succeeded")
        .filter_map(|operation| {
            let thread = operation["threadId"].as_str()?;
            if !failed_threads.insert(thread) {
                return None;
            }
            Some(format!(
                "thread '{thread}': {}",
                operation["message"]
                    .as_str()
                    .unwrap_or("GitHub reopen outcome is uncertain")
            ))
        })
        .collect::<Vec<_>>();
    if failures.is_empty() {
        result["status"] = json!("succeeded");
    } else {
        result["status"] = json!("publishedWithFollowUpFailure");
        result["message"] = json!(format!(
            "The review is published and verified; reconcile these threads without publishing again: {}",
            failures.join("; ")
        ));
    }
    save(journal, &result)?;
    Ok(outcome(&result, path))
}

/// Preserves the historical unit-test entry point for fresh publications.
#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "The compatibility test entry point mirrors the historical transaction boundary"
)]
fn execute_inner(
    journal: &mut dyn Journal,
    effects: &mut dyn Effects,
    target: &Value,
    state: &Value,
    plan: &[PublicationPlanItem],
    summary: &str,
    approve: bool,
    now: &str,
    path: &str,
    clock: &dyn Clock,
    publication_intent_digest: &str,
    _resume_discarded: bool,
    _resume_pending: bool,
) -> Result<Value, AppError> {
    execute_inner_with_recovery(
        journal,
        effects,
        target,
        state,
        plan,
        summary,
        approve,
        now,
        path,
        clock,
        publication_intent_digest,
        None,
    )
}

/// Records the ADO approval as a batch-local operation.
fn effect_batch_approve(
    journal: &mut dyn Journal,
    result: &mut Value,
    batch_index: usize,
    index: usize,
    effects: &mut dyn Effects,
) -> Result<Value, AppError> {
    batch_effect(
        journal,
        result,
        batch_index,
        Some(index),
        EffectKind::ApproveReview,
        || effects.approve(),
    )
}

/// Restores the provider handle and write receipts retained in one batch.
fn resumed_review(batch: &Value, state: &Value) -> Result<Value, AppError> {
    let start = batch["operations"]
        .as_array()
        .and_then(|operations| operations.first())
        .and_then(|operation| operation.get("receipt"))
        .filter(|receipt| receipt.is_object())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Recovered batch has no valid start receipt",
            )
        })?
        .clone();
    let mut review = start;
    review["pullRequestNodeId"] = state["pullRequestNodeId"].clone();
    review["identity"] = state["identity"].clone();
    review["sourceCommit"] = state["sourceCommit"].clone();
    review["published"] = json!(
        batch["operations"]
            .as_array()
            .expect("Validated batch operations")
            .iter()
            .filter_map(|operation| operation.get("receipt"))
            .filter(|receipt| receipt.get("commentId").is_some())
            .cloned()
            .collect::<Vec<_>>()
    );
    Ok(review)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::rc::Rc;
    use std::time::Duration;

    use super::{
        Effects, JOURNAL_SCHEMA_VERSION, Journal, MAX_GITHUB_COMMENTS_PER_REVIEW, batch_record,
        check_prior_inner, execute_inner,
    };
    use crate::classification;
    use crate::error::fail;
    use crate::{AnchorSide, Clock, PublicationPlanItem, ResolvedAnchor};
    use jiff::Timestamp;
    use ohno::AppError;
    use serde_json::{Value, json, to_string, to_vec};

    /// Models complete durable records; raw bytes take precedence on reads.
    ///
    /// A refused replacement leaves both the stored record and history intact.
    #[derive(Default)]
    struct Memory {
        record: Option<Value>,
        raw: Option<Vec<u8>>,
        history: Vec<Value>,
        writes: usize,
        fail_at: Option<usize>,
        fail_batch_start: Option<usize>,
        fail_verification_record: bool,
        failure_triggered: bool,
        events: Rc<RefCell<Vec<String>>>,
    }

    impl Journal for Memory {
        fn read(&mut self) -> Result<Option<Vec<u8>>, AppError> {
            if let Some(raw) = &self.raw {
                return Ok(Some(raw.clone()));
            }
            Ok(self.record.as_ref().map(|value| to_vec(value).unwrap()))
        }

        fn write(&mut self, value: &Value) -> Result<(), AppError> {
            self.writes = self
                .writes
                .checked_add(1)
                .expect("Test writes fit in usize");
            let failed_verification = self.fail_verification_record
                && value["operations"].as_array().is_some_and(|operations| {
                    operations.iter().any(|operation| {
                        operation["operation"] == "verifyFindings"
                            && operation["outcome"] == "failed"
                    })
                });
            let failed_batch_start = self
                .fail_batch_start
                .is_some_and(|batch_index| value["batches"][batch_index]["status"] == "inProgress");
            if self.fail_at == Some(self.writes) || failed_verification || failed_batch_start {
                self.failure_triggered = true;
                self.events
                    .borrow_mut()
                    .push("journal:write-failed".to_owned());
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "Journal refused replacement",
                ));
            }
            self.record = Some(value.clone());
            self.history.push(value.clone());
            Ok(())
        }
    }

    /// Models provider effects and controlled deviations in their readback.
    #[derive(Default)]
    struct Provider {
        calls: Vec<String>,
        failure: Option<(&'static str, ss_ai_runtime::ErrorKind)>,
        failure_on_call: Option<(&'static str, usize, ss_ai_runtime::ErrorKind)>,
        completion_error: Option<AppError>,
        bad_pre: bool,
        bad_post: bool,
        bad_pre_state: bool,
        bad_post_state: bool,
        approved: bool,
        bad_approval: Option<&'static str>,
        two_findings: bool,
        pending_on_ambiguous_state: bool,
        review_state_failure: Option<ss_ai_runtime::ErrorKind>,
        bad_pre_first_only: bool,
        events: Rc<RefCell<Vec<String>>>,
    }

    impl Provider {
        fn call(&mut self, name: &str) -> Result<(), AppError> {
            let occurrence = self
                .calls
                .iter()
                .filter(|call| call.as_str() == name)
                .count()
                .checked_add(1)
                .expect("provider calls fit in usize");
            self.calls.push(name.to_owned());
            self.events.borrow_mut().push(format!("provider:{name}"));
            if let Some((operation, kind)) = self.failure
                && operation == name
            {
                return Err(fail(kind, "Provider failure"));
            }

            if let Some((operation, expected, kind)) = self.failure_on_call
                && operation == name
                && occurrence == expected
            {
                return Err(fail(kind, "Provider failure"));
            }
            Ok(())
        }

        /// Matches `plan()` and effect receipts unless a scenario corrupts evidence.
        fn verification(&self, published: bool) -> Value {
            let state = if !published {
                if self.bad_pre_state {
                    "COMMENTED"
                } else {
                    "PENDING"
                }
            } else if self.bad_post_state {
                if self.approved {
                    "COMMENTED"
                } else {
                    "APPROVED"
                }
            } else if self.approved {
                "APPROVED"
            } else {
                "COMMENTED"
            };
            let mut approval = json!({"id":"reviewer", "vote":10, "isRequired":true});
            match self.bad_approval {
                Some("missing") => approval = Value::Null,
                Some("id") => approval["id"] = json!("other"),
                Some("vote") => approval["vote"] = json!(0),
                Some("required") => approval["isRequired"] = json!(false),
                _ => {}
            }
            let mut verification = json!({"reviewId": "review", "url": "url", "state": state, "isPublished": published, "body": "summary", "approval": approval, "comments": [
                {"id": "comment", "threadId": "thread", "body": if self.bad_pre && !published || self.bad_post && published { "wrong" } else { "finding" },
                 "isPublished": published, "path": "src/file", "subjectType": "LINE",
                 "line": 7, "startLine": null, "side": "RIGHT"}
            ]});
            if self.two_findings {
                let mut second = verification["comments"][0].clone();
                second["id"] = json!("comment2");
                second["threadId"] = json!("thread2");
                verification["comments"]
                    .as_array_mut()
                    .unwrap()
                    .push(second);
                verification["commentsOrder"] = json!("unavailable");
                if self.bad_pre_first_only && !published {
                    verification["comments"][0]["body"] = json!("edited");
                }
            }
            verification
        }
    }

    /// Advances retry waits without consuming wall time in transaction tests.
    struct ImmediateClock;

    impl Clock for ImmediateClock {
        fn now(&self) -> Timestamp {
            "2026-01-01T00:00:00Z".parse().unwrap()
        }

        fn wait(&self, _delay: Duration) -> Result<(), AppError> {
            Ok(())
        }
    }

    /// Records virtual waits so tests can prove retry ordering without sleeping.
    struct RecordingClock {
        events: Rc<RefCell<Vec<String>>>,
    }

    impl Clock for RecordingClock {
        fn now(&self) -> Timestamp {
            "2026-01-01T00:00:00Z".parse().unwrap()
        }

        fn wait(&self, duration: Duration) -> Result<(), AppError> {
            self.events
                .borrow_mut()
                .push(format!("clock:wait-{}", duration.as_secs()));
            Ok(())
        }
    }

    #[test]
    fn submit_retry_waits_before_reusing_the_review_identifier() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut journal = Memory::default();
        let mut provider = Provider {
            completion_error: Some(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "lost submit response",
            )),
            pending_on_ambiguous_state: true,
            events: Rc::clone(&events),
            ..Provider::default()
        };
        execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan(),
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &RecordingClock { events },
            "digest",
            false,
            false,
        )
        .unwrap();
        let events = provider.events.borrow();
        let final_poll = events
            .iter()
            .rposition(|event| event == "provider:review_state")
            .unwrap();
        let wait = events
            .iter()
            .enumerate()
            .skip(final_poll + 1)
            .find_map(|(index, event)| (event == "clock:wait-5").then_some(index))
            .unwrap();
        let retry = events
            .iter()
            .enumerate()
            .skip(wait + 1)
            .find_map(|(index, event)| (event == "provider:complete").then_some(index))
            .unwrap();
        assert!(final_poll < wait && wait < retry);
        assert_eq!(
            events
                .iter()
                .filter(|event| event.as_str() == "provider:verify_findings")
                .count(),
            0
        );
    }

    #[test]
    fn polled_submit_success_clears_in_flight_before_persisting_receipt() {
        let plan = plan();
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let mut journal = Memory::default();
        let mut provider = Provider {
            completion_error: Some(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "lost submit response",
            )),
            ..Provider::default()
        };
        let result = execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &state,
            &plan,
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            false,
        )
        .unwrap();
        assert_eq!(result["status"], "succeeded");
        let record = journal.record.as_ref().unwrap();
        assert!(record["inFlight"].is_null());
        let receipt_save = journal
            .history
            .iter()
            .find(|snapshot| {
                snapshot["batches"][0]["operations"][2]["outcome"] == "succeeded"
                    && snapshot["batches"][0]["operations"][2]["receipt"]["reviewId"] == "review"
                    && snapshot["batches"][0]["everAmbiguousSubmit"] == true
            })
            .expect("Successful polled receipt must be persisted");
        assert!(receipt_save["inFlight"].is_null(), "{receipt_save}");
    }

    #[test]
    fn explicit_rate_limit_retries_after_the_recorded_wait() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure_on_call: Some(("start", 1, ss_ai_runtime::ErrorKind::ExplicitRateLimited)),
            events: Rc::clone(&events),
            ..Provider::default()
        };
        execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan(),
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &RecordingClock { events },
            "digest",
            false,
            false,
        )
        .unwrap();
        let events = provider.events.borrow();
        let wait = events
            .iter()
            .position(|event| event == "clock:wait-60")
            .unwrap();
        let retry = events
            .iter()
            .rposition(|event| event == "provider:start")
            .unwrap();
        assert!(wait < retry);
        assert_eq!(
            provider
                .calls
                .iter()
                .filter(|call| call.as_str() == "start")
                .count(),
            2
        );
    }

    #[test]
    fn throttled_submit_does_not_reread_the_staged_draft() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure_on_call: Some(("complete", 1, ss_ai_runtime::ErrorKind::ExplicitRateLimited)),
            events: Rc::clone(&events),
            ..Provider::default()
        };
        let result = execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan(),
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &RecordingClock { events },
            "digest",
            false,
            false,
        )
        .unwrap();
        assert_eq!(result["status"], "succeeded");
        assert!(
            !provider.calls.iter().any(|call| call == "discard"),
            "{:?}",
            provider.calls
        );
        assert_eq!(
            provider
                .calls
                .iter()
                .filter(|call| call.as_str() == "complete")
                .count(),
            2
        );
        assert_eq!(
            provider
                .calls
                .iter()
                .filter(|call| call.as_str() == "verify_findings")
                .count(),
            0
        );
    }

    #[test]
    fn azure_ambiguous_finding_preserves_its_original_error() {
        let mut provider = Provider {
            failure: Some(("add", ss_ai_runtime::ErrorKind::AmbiguousWrite)),
            ..Provider::default()
        };
        let error = super::add_with_recovery(
            &mut provider,
            &plan().into_iter().next().unwrap(),
            &ImmediateClock,
            false,
        )
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert!(error.to_string().contains("Provider failure"));
    }

    #[test]
    fn validation_refusal_after_ambiguous_submit_checks_review_state_once() {
        let mut journal = Memory::default();
        let mut provider = Provider {
            completion_error: Some(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "lost submit response",
            )),
            failure_on_call: Some(("complete", 2, ss_ai_runtime::ErrorKind::ValidationRefusal)),
            pending_on_ambiguous_state: true,
            ..Provider::default()
        };
        _ = run(&mut journal, &mut provider, "gitHub", false).unwrap_err();
        assert_eq!(
            provider
                .calls
                .iter()
                .filter(|call| call.as_str() == "complete")
                .count(),
            2
        );
        assert_eq!(
            provider
                .events
                .borrow()
                .iter()
                .filter(|event| event.as_str() == "provider:review_state")
                .count(),
            5
        );
        assert!(!provider.calls.iter().any(|call| call == "discard"));
    }

    impl Effects for Provider {
        fn start(&mut self) -> Result<Value, AppError> {
            self.call("start")?;
            Ok(json!({"reviewId": "review", "state": "PENDING"}))
        }
        fn add(&mut self, _: &PublicationPlanItem) -> Result<Value, AppError> {
            let second = self.two_findings && self.calls.iter().any(|call| call == "add");
            self.call("add")?;
            Ok(if second {
                json!({"threadId": "thread2", "commentId": "comment2"})
            } else {
                json!({"threadId": "thread", "commentId": "comment"})
            })
        }
        fn verify_findings(&mut self) -> Result<Value, AppError> {
            self.call("verify_findings")?;
            Ok(self.verification(false))
        }
        fn approve(&mut self) -> Result<Value, AppError> {
            self.call("approve")?;
            Ok(json!({"id":"reviewer", "vote":10, "isRequired":true}))
        }
        fn complete(&mut self, _: &str, approve: bool) -> Result<Value, AppError> {
            self.call("complete")?;
            if let Some(error) = self.completion_error.take() {
                return Err(error);
            }
            self.approved = approve;
            Ok(json!({"reviewId": "review", "url": "url"}))
        }
        fn verify(&mut self) -> Result<Value, AppError> {
            self.call("verify")?;
            Ok(self.verification(true))
        }
        fn reopen(
            &mut self,
            _: &str,
            _: Option<&str>,
            _: &HashSet<String>,
        ) -> Result<bool, AppError> {
            self.call("reopen").map(|()| true)
        }
        fn list_pending_reviews(&mut self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn discard_review(&mut self, _: &str) -> Result<(), AppError> {
            self.call("discard")
        }

        fn review_state(&mut self) -> Result<Value, AppError> {
            self.events
                .borrow_mut()
                .push("provider:review_state".to_owned());
            if let Some(kind) = self.review_state_failure {
                return Err(fail(kind, "Review state read failed"));
            }
            Ok(json!({
                "reviewId": "review",
                "state": if self.pending_on_ambiguous_state {"PENDING"} else if self.approved {"APPROVED"} else {"COMMENTED"},
                "url": "url",
                "body": "summary"
            }))
        }

        fn wait_between_batches(&mut self) -> Result<(), AppError> {
            self.events
                .borrow_mut()
                .push("provider:wait_between_batches".to_owned());
            Ok(())
        }
    }

    /// Models the independent review handles required for every GitHub batch.
    #[derive(Default)]
    struct BatchProvider {
        batch: usize,
        findings: Vec<Value>,
        findings_by_batch: HashMap<usize, Vec<Value>>,
        bodies: Vec<String>,
        verdicts: Vec<bool>,
        starts: usize,
        refuse_start: Option<usize>,
        reopen_calls: Vec<(String, String, HashSet<String>)>,
        reopen_failure: Option<ss_ai_runtime::ErrorKind>,
        reopen_rate_failures: usize,
        discard_failure: Option<ss_ai_runtime::ErrorKind>,
        events: Rc<RefCell<Vec<String>>>,
    }

    impl Effects for BatchProvider {
        fn wait_between_batches(&mut self) -> Result<(), AppError> {
            self.events
                .borrow_mut()
                .push("provider:wait_between_batches".to_owned());
            Ok(())
        }
        fn start(&mut self) -> Result<Value, AppError> {
            self.events.borrow_mut().push("provider:start".to_owned());
            let attempt = self.starts + 1;
            if self
                .refuse_start
                .take_if(|expected| *expected == attempt)
                .is_some()
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::PermissionDenied,
                    "Start review refused",
                ));
            }
            self.batch = self.starts;
            self.starts += 1;
            self.findings.clear();
            Ok(json!({"reviewId":format!("review-{}",self.batch),"state":"PENDING"}))
        }

        fn add(&mut self, operation: &PublicationPlanItem) -> Result<Value, AppError> {
            let index = self.findings.len();
            let thread_id = operation
                .thread_id
                .clone()
                .unwrap_or_else(|| format!("thread-{}-{index}", self.batch));
            self.findings.push(json!({
                "id":format!("comment-{}-{index}",self.batch),
                "threadId":thread_id,
                "body":operation.body,
                "isPublished":false,
                "state":"PENDING",
                "path":"src/file",
                "subjectType":"FILE",
                "line":null,
                "startLine":null,
                "side":"RIGHT"
            }));
            self.findings_by_batch
                .insert(self.batch, self.findings.clone());
            Ok(json!({
                "threadId":thread_id,
                "commentId":format!("comment-{}-{index}",self.batch)
            }))
        }

        fn verify_findings(&mut self) -> Result<Value, AppError> {
            Ok(json!({
                "reviewId":format!("review-{}",self.batch),
                "url":format!("url-{}",self.batch),
                "state":"PENDING",
                "isPublished":false,
                "body":"",
                "comments":self.findings.clone()
            }))
        }

        fn approve(&mut self) -> Result<Value, AppError> {
            unreachable!("GitHub batches carry their approval in complete")
        }

        fn complete(&mut self, summary: &str, approve: bool) -> Result<Value, AppError> {
            self.bodies.push(summary.to_owned());
            self.verdicts.push(approve);
            Ok(json!({
                "reviewId":format!("review-{}",self.batch),
                "url":format!("url-{}",self.batch)
            }))
        }

        fn verify(&mut self) -> Result<Value, AppError> {
            for comment in &mut self.findings {
                comment["isPublished"] = json!(true);
                comment["state"] = json!("SUBMITTED");
            }
            Ok(json!({
                "reviewId":format!("review-{}",self.batch),
                "url":format!("url-{}",self.batch),
                "state":if self.verdicts.last() == Some(&true) {"APPROVED"} else {"COMMENTED"},
                "isPublished":true,
                "body":self.bodies.last().cloned().unwrap_or_default(),
                "comments":self.findings.clone()
            }))
        }

        fn reopen(
            &mut self,
            thread_id: &str,
            own_comment_id: Option<&str>,
            all_own_comment_ids: &HashSet<String>,
        ) -> Result<bool, AppError> {
            self.events.borrow_mut().push("provider:reopen".to_owned());
            self.reopen_calls.push((
                thread_id.to_owned(),
                own_comment_id
                    .expect("GitHub reopen has an owned reply")
                    .to_owned(),
                all_own_comment_ids.clone(),
            ));
            if self.reopen_rate_failures > 0 {
                self.reopen_rate_failures -= 1;
                return Err(fail(
                    ss_ai_runtime::ErrorKind::ExplicitRateLimited,
                    "Reopen was throttled",
                ));
            }
            if let Some(kind) = self.reopen_failure {
                return Err(fail(kind, "External comment prevents automatic reopen"));
            }
            Ok(true)
        }

        fn list_pending_reviews(&mut self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }

        fn discard_review(&mut self, _: &str) -> Result<(), AppError> {
            if let Some(kind) = self.discard_failure {
                return Err(fail(kind, "Provider failure"));
            }
            Ok(())
        }

        fn resume_review(&mut self, review: Value) {
            let batch = review["reviewId"]
                .as_str()
                .and_then(|id| id.rsplit_once('-'))
                .and_then(|(_, index)| index.parse::<usize>().ok())
                .expect("Batch review identifier contains its index");
            self.batch = batch;
            self.findings = self
                .findings_by_batch
                .get(&batch)
                .cloned()
                .unwrap_or_default();
        }

        fn review_state(&mut self) -> Result<Value, AppError> {
            Ok(json!({
                "reviewId":format!("review-{}",self.batch),
                "state":"PENDING",
                "url":format!("url-{}",self.batch),
                "body":self.bodies.last().cloned().unwrap_or_default()
            }))
        }
    }

    /// Builds recovery evidence for a submitted batch followed by an uncertain submission.
    fn two_batch_pending_recovery() -> (Vec<PublicationPlanItem>, super::RecoveryPlan) {
        let plan = (0..=MAX_GITHUB_COMMENTS_PER_REVIEW)
            .map(|index| {
                PublicationPlanItem::new_thread(
                    format!("F{index}"),
                    format!("finding-{index}"),
                    ResolvedAnchor::file("src/file", false, None),
                )
            })
            .collect::<Vec<_>>();
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let mut journal = Memory::default();
        let mut provider = BatchProvider::default();
        execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &state,
            &plan,
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            false,
        )
        .unwrap();

        let mut prior = journal.record.unwrap();
        let verified_batch = prior["batches"][0]["verification"].clone();
        prior["status"] = json!("inProgress");
        prior["message"] = Value::Null;
        prior["completedBatchCount"] = json!(1);
        prior["inFlight"] = Value::Null;
        prior["batches"][1]["status"] = json!("inProgress");
        prior["batches"][1]["reviewUrl"] = Value::Null;
        prior["batches"][1]["everAmbiguousSubmit"] = json!(true);
        prior["batches"][1]["verification"] = Value::Null;
        let completion_index = prior["batches"][1]["operations"].as_array().unwrap().len() - 1;
        prior["batches"][1]["operations"][completion_index]["outcome"] = json!("ambiguous");
        prior["batches"][1]["operations"][completion_index]["receipt"] = Value::Null;
        super::sync_legacy_batch_operations(&mut prior, 1);

        (
            plan,
            super::RecoveryPlan {
                prior,
                same_intent: true,
                batch_states: vec![
                    super::BatchRecoveryState::Submitted,
                    super::BatchRecoveryState::Unsubmitted,
                ],
                contributions: super::empty_recovery_contributions(),
                pending_review_ids: vec!["review-1".to_owned()],
                verified_batches: vec![Some(verified_batch), None],
            },
        )
    }

    #[test]
    fn github_publication_splits_large_plans_and_approves_only_the_final_batch() {
        let plan = (0..51)
            .map(|index| {
                PublicationPlanItem::new_thread(
                    format!("F{index}"),
                    format!("finding-{index}"),
                    ResolvedAnchor::file("src/file", false, None),
                )
            })
            .collect::<Vec<_>>();
        let mut journal = Memory::default();
        let mut provider = BatchProvider::default();
        let result = execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b","reviewedSourceCommit":"s",
                "reviewedMergeBaseCommit":"b"}),
            &plan,
            "summary",
            true,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            false,
        )
        .unwrap();
        assert_eq!(result["status"], "succeeded");
        assert_eq!(provider.starts, 3);
        assert_eq!(provider.verdicts, [false, false, true]);
        assert_eq!(
            journal.record.as_ref().unwrap()["batches"][0]["findingIds"]
                .as_array()
                .unwrap()
                .len(),
            MAX_GITHUB_COMMENTS_PER_REVIEW
        );
        assert_eq!(
            journal.record.as_ref().unwrap()["batches"][1]["findingIds"]
                .as_array()
                .unwrap()
                .len(),
            20
        );
        assert_eq!(
            journal.record.as_ref().unwrap()["batches"][2]["findingIds"]
                .as_array()
                .unwrap()
                .len(),
            11
        );
    }

    #[test]
    fn subsequent_batches_observe_the_inter_batch_wait() {
        let plan = (0..=MAX_GITHUB_COMMENTS_PER_REVIEW)
            .map(|index| {
                PublicationPlanItem::new_thread(
                    format!("F{index}"),
                    format!("finding-{index}"),
                    ResolvedAnchor::file("src/file", false, None),
                )
            })
            .collect::<Vec<_>>();
        let mut journal = Memory::default();
        let mut provider = BatchProvider::default();
        execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan,
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            false,
        )
        .unwrap();
        assert!(
            provider
                .events
                .borrow()
                .iter()
                .any(|event| event == "provider:wait_between_batches")
        );
        assert_eq!(provider.starts, 2);
    }

    #[test]
    fn pending_delete_failure_preserves_recoverable_batch_state() {
        let (plan, recovery) = two_batch_pending_recovery();
        assert_eq!(
            super::classify_prior_batch(&recovery.prior, &recovery.prior["batches"][1], 1,)
                .unwrap(),
            super::PriorBatchState::PossiblySubmitted
        );
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let mut journal = Memory::default();
        let mut provider = BatchProvider {
            discard_failure: Some(ss_ai_runtime::ErrorKind::AmbiguousWrite),
            ..BatchProvider::default()
        };

        let error = super::execute_inner_with_recovery(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &state,
            &plan,
            "summary",
            false,
            "2026-01-02T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            Some(&recovery),
        )
        .unwrap_err();

        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert!(
            error
                .to_string()
                .contains("Cannot confirm deletion of pending review review-1:"),
            "{error}"
        );
        let persisted = journal.record.clone().unwrap();
        assert_eq!(persisted["batches"][0]["status"], "succeeded");
        assert_eq!(persisted["batches"][0]["reviewId"], "review-0");
        assert_eq!(persisted["batches"][1]["status"], "pending");
        assert!(persisted["batches"][1]["reviewId"].is_null());
        assert_eq!(
            persisted["batches"][1]["operations"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["outcome"],
            "pending"
        );
        check_prior_inner(&mut journal, &target("gitHub")).unwrap();

        let retry_recovery = super::RecoveryPlan {
            prior: persisted.clone(),
            same_intent: true,
            batch_states: vec![
                super::BatchRecoveryState::Submitted,
                super::BatchRecoveryState::Unsubmitted,
            ],
            contributions: super::empty_recovery_contributions(),
            pending_review_ids: Vec::new(),
            verified_batches: vec![Some(persisted["batches"][0]["verification"].clone()), None],
        };
        let mut provider = BatchProvider::default();
        let result = super::execute_inner_with_recovery(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &state,
            &plan,
            "summary",
            false,
            "2026-01-03T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            Some(&retry_recovery),
        )
        .unwrap();
        assert_eq!(result["status"], "succeeded");
        assert_eq!(provider.starts, 1);
    }

    #[test]
    fn recovery_waits_before_starting_a_batch_after_a_submitted_batch() {
        let (plan, recovery) = two_batch_pending_recovery();
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut journal = Memory::default();
        let mut provider = BatchProvider {
            events: Rc::clone(&events),
            ..BatchProvider::default()
        };
        super::execute_inner_with_recovery(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan,
            "summary",
            false,
            "2026-01-02T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            Some(&recovery),
        )
        .unwrap();

        let events = events.borrow();
        let wait = events
            .iter()
            .position(|event| event == "provider:wait_between_batches")
            .unwrap();
        let start = events
            .iter()
            .position(|event| event == "provider:start")
            .unwrap();
        assert!(wait < start);
        assert_eq!(provider.starts, 1);
    }

    #[test]
    fn multiple_replies_reopen_with_all_journaled_owned_comments() {
        let plan = [
            PublicationPlanItem::reply("reply-1", "finding-1", "shared", "comment", true),
            PublicationPlanItem::reply("reply-2", "finding-2", "shared", "comment", true),
        ];
        let mut journal = Memory::default();
        let mut provider = BatchProvider::default();

        let result = execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan,
            "summary",
            true,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            false,
        )
        .unwrap();

        assert_eq!(result["status"], "succeeded");
        assert_eq!(provider.reopen_calls.len(), 1);
        for (_, _, owned) in provider.reopen_calls {
            assert_eq!(
                owned,
                HashSet::from(["comment-0-0".to_owned(), "comment-0-1".to_owned()])
            );
        }
        assert_eq!(
            journal.record.as_ref().unwrap()["followUpOperations"][1]["receipt"],
            json!({"threadId":"shared","reopened":false})
        );
    }

    #[test]
    fn throttled_reopen_retries_without_follow_up_failure() {
        let plan = [PublicationPlanItem::reply(
            "reply-1",
            "finding-1",
            "shared",
            "comment",
            true,
        )];
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut journal = Memory::default();
        let mut provider = BatchProvider {
            reopen_rate_failures: 1,
            events: Rc::clone(&events),
            ..BatchProvider::default()
        };
        let result = execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan,
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &RecordingClock { events },
            "digest",
            false,
            false,
        )
        .unwrap();
        assert_eq!(result["status"], "succeeded");
        assert_eq!(provider.reopen_calls.len(), 2);
        let events = provider.events.borrow();
        let wait = events
            .iter()
            .position(|event| event == "clock:wait-60")
            .unwrap();
        let retry = events
            .iter()
            .rposition(|event| event == "provider:reopen")
            .unwrap();
        assert!(wait < retry);
    }

    #[test]
    fn pending_recovery_reconciles_ambiguous_follow_up_before_reusing_it() {
        for in_flight in [
            Value::Null,
            json!({"batchIndex":null,"operation":"reopenThread","index":0}),
        ] {
            let plan = [
                PublicationPlanItem::reply("reply-1", "finding-1", "shared", "first comment", true),
                PublicationPlanItem::reply(
                    "reply-2",
                    "finding-2",
                    "shared",
                    "second comment",
                    true,
                ),
            ];
            let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
            let mut journal = Memory::default();
            let mut provider = BatchProvider::default();
            execute_inner(
                &mut journal,
                &mut provider,
                &target("gitHub"),
                &state,
                &plan,
                "summary",
                true,
                "2026-01-01T00:00:00Z",
                "publication-result.json",
                &ImmediateClock,
                "digest",
                false,
                false,
            )
            .unwrap();

            let verification = provider.verify().unwrap();
            let record = journal.record.as_mut().unwrap();
            record["status"] = json!("inProgress");
            record["message"] = Value::Null;
            record["inFlight"] = in_flight;
            record["followUpOperations"][0]["outcome"] = json!("ambiguous");
            record["followUpOperations"][0]["receipt"] = Value::Null;
            record["followUpOperations"][0]["message"] = json!("reopen response was interrupted");
            super::sync_legacy_follow_up(record, 0);
            record["followUpOperations"][1]["outcome"] = json!("pending");
            record["followUpOperations"][1]["threadId"] = Value::Null;
            record["followUpOperations"][1]["receipt"] = Value::Null;
            record["followUpOperations"][1]["message"] = Value::Null;
            super::sync_legacy_follow_up(record, 1);
            let recovery = super::RecoveryPlan {
                prior: record.clone(),
                same_intent: true,
                batch_states: vec![super::BatchRecoveryState::Submitted],
                contributions: super::empty_recovery_contributions(),
                pending_review_ids: Vec::new(),
                verified_batches: vec![Some(verification)],
            };
            provider.reopen_calls.clear();

            let result = super::execute_inner_with_recovery(
                &mut journal,
                &mut provider,
                &target("gitHub"),
                &state,
                &plan,
                "summary",
                true,
                "2026-01-02T00:00:00Z",
                "publication-result.json",
                &ImmediateClock,
                "digest",
                Some(&recovery),
            )
            .unwrap();

            assert_eq!(result["status"], "succeeded");
            assert_ne!(result["status"], "publishedWithFollowUpFailure");
            assert_eq!(provider.reopen_calls.len(), 1);
            let recovered = &journal.record.as_ref().unwrap()["followUpOperations"][0];
            assert_eq!(recovered["outcome"], "succeeded");
            assert_eq!(
                recovered["receipt"],
                json!({"threadId":"shared","reopened":true})
            );
            assert_eq!(recovered["message"], Value::Null);
            assert_eq!(
                journal.record.as_ref().unwrap()["followUpOperations"][1]["outcome"],
                "succeeded"
            );
        }
    }

    #[test]
    fn intervening_external_comment_blocks_shared_thread_reopen_across_batches() {
        let mut plan = (0..19)
            .map(|index| {
                PublicationPlanItem::new_thread(
                    format!("F{index}"),
                    format!("finding-{index}"),
                    ResolvedAnchor::file("src/file", false, None),
                )
            })
            .collect::<Vec<_>>();
        plan.push(PublicationPlanItem::reply(
            "reply-1",
            "reply-finding-1",
            "shared",
            "first owned reply",
            true,
        ));
        plan.push(PublicationPlanItem::reply(
            "reply-2",
            "reply-finding-2",
            "shared",
            "second owned reply",
            true,
        ));
        let mut journal = Memory::default();
        let mut provider = BatchProvider {
            reopen_failure: Some(ss_ai_runtime::ErrorKind::InvalidState),
            ..BatchProvider::default()
        };

        let result = execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan,
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            false,
        )
        .unwrap();

        assert_eq!(provider.starts, 2);
        assert_eq!(provider.reopen_calls.len(), 1);
        assert_eq!(provider.reopen_calls[0].1, "comment-0-19");
        assert_eq!(result["status"], "publishedWithFollowUpFailure");
        let follow_ups = journal.record.as_ref().unwrap()["followUpOperations"]
            .as_array()
            .unwrap();
        assert_eq!(follow_ups[0]["outcome"], follow_ups[1]["outcome"]);
        assert_eq!(follow_ups[0]["message"], follow_ups[1]["message"]);
    }

    fn target(platform: &str) -> Value {
        json!({"platform": platform, "collectionUrl": "https://example.test/collection", "organization": "org", "project": "project",
            "repository": "repo", "pullRequestId": 1, "webUrl": "url"})
    }

    fn plan() -> Vec<PublicationPlanItem> {
        vec![PublicationPlanItem::new_thread(
            "f",
            "finding",
            ResolvedAnchor::line(
                "src/file",
                std::num::NonZeroU32::new(7).unwrap(),
                std::num::NonZeroU32::new(7).unwrap(),
                AnchorSide::Right,
            ),
        )]
    }

    fn run(
        journal: &mut Memory,
        effects: &mut Provider,
        platform: &str,
        approve: bool,
    ) -> Result<Value, AppError> {
        execute_inner(
            journal,
            effects,
            &target(platform),
            &json!({"sourceCommit":"s", "mergeBaseCommit":"b"}),
            &plan(),
            "summary",
            approve,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            false,
        )
    }

    #[test]
    fn recovery_rejects_tampered_immutable_batch_intent() {
        let plan = plan();
        let expected = batch_record(0, 1, &plan, "summary", false, false);
        let mut tampered = expected.clone();
        tampered["approve"] = json!(true);
        let record = json!({
            "publicationIntentDigest": "unchanged-digest",
            "batches": [tampered],
            "followUpOperations": []
        });
        let expected = json!({"batches": [expected], "followUpOperations": []});
        assert_eq!(
            classification(
                &super::validate_recovery_batches(&record, &expected, &plan).unwrap_err()
            ),
            ss_ai_runtime::ErrorKind::InvalidState
        );
    }

    #[test]
    fn recovery_operation_templates_accept_only_planned_thread_identifiers() {
        let plan = [PublicationPlanItem::reply(
            "reply",
            "finding",
            "planned-thread",
            "comment",
            true,
        )];
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let batches =
            super::derived_batch_records(&target("gitHub"), &state, &plan, "summary", false);
        let follow_ups = super::derived_follow_up_operations(&plan);
        let expected = json!({
            "batches": batches,
            "followUpOperations": follow_ups
        });

        super::validate_recovery_batches(&expected, &expected, &plan).unwrap();

        let mut matching = expected.clone();
        matching["batches"][0]["operations"][1]["threadId"] = json!("planned-thread");
        matching["followUpOperations"][0]["threadId"] = json!("planned-thread");
        super::validate_recovery_batches(&matching, &expected, &plan).unwrap();

        for (batch_operation, follow_up_operation) in [(true, false), (false, true)] {
            let mut conflicting = matching.clone();
            if batch_operation {
                conflicting["batches"][0]["operations"][1]["threadId"] =
                    json!("conflicting-thread");
            }
            if follow_up_operation {
                conflicting["followUpOperations"][0]["threadId"] = json!("conflicting-thread");
            }
            assert_eq!(
                classification(
                    &super::validate_recovery_batches(&conflicting, &expected, &plan).unwrap_err()
                ),
                ss_ai_runtime::ErrorKind::InvalidState
            );
        }
    }

    #[test]
    fn recovery_attributes_only_reopens_executed_by_the_publisher() {
        let unchanged = json!({
            "operation":"reopenThread",
            "outcome":"succeeded",
            "threadId":"thread",
            "receipt":{"threadId":"thread","reopened":false}
        });
        assert_eq!(super::publisher_reopened_thread_id(&unchanged), None);

        let reopened = json!({
            "operation":"reopenThread",
            "outcome":"succeeded",
            "threadId":"thread",
            "receipt":{"threadId":"thread","reopened":true}
        });
        assert_eq!(
            super::publisher_reopened_thread_id(&reopened),
            Some("thread")
        );

        let ambiguous = json!({
            "operation":"reopenThread",
            "outcome":"ambiguous",
            "threadId":"thread",
            "receipt":null
        });
        // Ambiguous intent does not prove that the publisher reopened the thread.
        assert_eq!(super::publisher_reopened_thread_id(&ambiguous), None);
    }

    #[test]
    fn recovery_rejects_mismatched_reopen_receipts() {
        for receipt in [
            json!({"reopened":true}),
            json!({"threadId":"other","reopened":true}),
        ] {
            let operation = json!({
                "operation":"reopenThread",
                "outcome":"succeeded",
                "threadId":"thread",
                "receipt":receipt
            });
            assert_eq!(super::publisher_reopened_thread_id(&operation), None);
        }
    }

    #[test]
    fn publishes_in_order_and_checks_both_readbacks() {
        for platform in ["gitHub", "azureDevOps"] {
            let mut journal = Memory::default();
            let mut provider = Provider::default();
            let result = run(&mut journal, &mut provider, platform, true).unwrap();
            assert_eq!(result["status"], "succeeded");
            assert_eq!(
                journal.record.as_ref().unwrap()["schemaVersion"],
                JOURNAL_SCHEMA_VERSION
            );
            assert_eq!(result["publishedFindingCount"], 1);
            assert_eq!(result["resultPath"], "publication-result.json");
            let expected = if platform == "gitHub" {
                vec!["start", "add", "complete", "verify"]
            } else {
                vec![
                    "start",
                    "add",
                    "verify_findings",
                    "approve",
                    "complete",
                    "verify",
                ]
            };
            assert_eq!(provider.calls, expected);
            _ = check_prior_inner(&mut journal, &target(platform)).unwrap_err();
        }
    }

    #[test]
    fn later_ado_finding_refusal_preserves_prior_receipt_and_prevents_approval() {
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure_on_call: Some(("add", 2, ss_ai_runtime::ErrorKind::PermissionDenied)),
            two_findings: true,
            ..Provider::default()
        };
        let mut plan = plan();
        let mut second = plan[0].clone();
        second.finding_id = "g".to_owned();
        plan.push(second);
        let error = execute_inner(
            &mut journal,
            &mut provider,
            &target("azureDevOps"),
            &json!({"sourceCommit":"s", "mergeBaseCommit":"b"}),
            &plan,
            "summary",
            true,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            false,
        )
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::PermissionDenied
        );
        assert_eq!(provider.calls, ["start", "add", "add"]);
        let record = journal.record.as_ref().unwrap();
        assert_eq!(record["status"], "failed");
        assert_eq!(record["operations"][1]["outcome"], "succeeded");
        assert_eq!(
            record["operations"][1]["receipt"],
            json!({"threadId":"thread","commentId":"comment"})
        );
        assert_eq!(record["operations"][2]["outcome"], "failed");
        assert_eq!(record["operations"][3]["outcome"], "pending");
        assert_eq!(record["operations"][4]["operation"], "approveReview");
        assert_eq!(record["operations"][4]["outcome"], "pending");
        assert_eq!(
            classification(&check_prior_inner(&mut journal, &target("azureDevOps")).unwrap_err()),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
    }

    #[test]
    fn ambiguous_github_completion_is_reconciled_by_readback() {
        let mut journal = Memory::default();
        let mut provider = Provider {
            completion_error: Some(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "GitHub request failed: HTTP 502 Bad Gateway",
            )),
            ..Provider::default()
        };
        let result = run(&mut journal, &mut provider, "gitHub", false).unwrap();
        assert_eq!(result["status"], "succeeded");
        assert_eq!(provider.calls, ["start", "add", "complete", "verify"]);
        let record = journal.record.as_ref().unwrap();
        assert!(journal.history.iter().any(|snapshot| {
            snapshot["inFlight"]["operation"] == "completeReview"
                && snapshot["batches"][0]["everAmbiguousSubmit"] == true
        }));
        let complete = record["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|operation| operation["operation"] == "completeReview")
            .unwrap();
        assert_eq!(complete["outcome"], "succeeded");
        assert!(complete["message"].is_string());
        assert_eq!(record["reviewUrl"], "url");
        assert_eq!(record["verification"]["isPublished"], true);
        _ = check_prior_inner(&mut journal, &target("gitHub")).unwrap_err();
    }

    #[test]
    fn approval_vote_remains_visible_when_ado_summary_fails() {
        for (kind, expected_completion) in [
            (ss_ai_runtime::ErrorKind::PermissionDenied, "failed"),
            (ss_ai_runtime::ErrorKind::AmbiguousWrite, "ambiguous"),
        ] {
            let mut journal = Memory::default();
            let mut provider = Provider {
                failure: Some(("complete", kind)),
                ..Provider::default()
            };
            _ = run(&mut journal, &mut provider, "azureDevOps", true).unwrap_err();
            let record = journal.record.as_ref().unwrap();
            let ops = record["operations"].as_array().unwrap();
            assert_eq!(
                ops.iter()
                    .find(|op| op["operation"] == "approveReview")
                    .unwrap()["outcome"],
                "succeeded"
            );
            assert_eq!(
                ops.iter()
                    .find(|op| op["operation"] == "completeReview")
                    .unwrap()["outcome"],
                expected_completion
            );
            assert!(journal.history.iter().any(|version| {
                let ops = version["operations"].as_array().unwrap();
                ops.iter()
                    .any(|op| op["operation"] == "approveReview" && op["outcome"] == "succeeded")
                    && ops
                        .iter()
                        .any(|op| op["operation"] == "completeReview" && op["outcome"] == "pending")
            }));
            _ = check_prior_inner(&mut journal, &target("azureDevOps")).unwrap_err();
        }
    }

    #[test]
    fn journal_operation_order_requires_completed_review_before_follow_up() {
        let start = super::operation("startReview", None, &Value::Null, false);
        let finding = super::operation("reply", Some("f"), &Value::Null, false);
        let verify = super::operation("verifyFindings", None, &Value::Null, false);
        let approve = super::operation("approveReview", None, &Value::Null, false);
        let complete = super::operation("completeReview", None, &Value::Null, false);
        let reopen = super::operation("reopenThread", Some("f"), &Value::Null, false);

        assert!(super::valid_operations(&[
            start.clone(),
            finding.clone(),
            verify.clone(),
            complete.clone(),
            reopen.clone()
        ]));
        assert!(super::valid_operations(&[
            start.clone(),
            finding.clone(),
            verify.clone(),
            approve.clone(),
            complete.clone(),
            reopen.clone()
        ]));
        assert!(!super::valid_operations(&[
            start.clone(),
            finding.clone(),
            verify.clone(),
            reopen,
            complete.clone()
        ]));
        assert!(!super::valid_operations(&[
            start, finding, approve, verify, complete
        ]));
    }

    #[test]
    fn verification_rejects_mismatched_identity_body_visibility_and_anchor() {
        let result = json!({"reviewId": "review", "operations": [
            {"operation": "startReview"},
            {"threadId": "thread", "commentId": "comment"}
        ]});
        let provider = Provider::default();
        let original = provider.verification(true);
        super::verify_comments(&result, &plan(), &original, true).unwrap();
        for (field, wrong) in [
            ("id", json!("other")),
            ("threadId", json!("other")),
            ("threadId", json!("")),
            ("threadId", Value::Null),
            ("body", json!("other")),
            ("isPublished", json!(false)),
            ("path", json!("other")),
            ("subjectType", json!("FILE")),
            ("line", json!(8)),
            ("startLine", json!(3)),
            ("side", json!("left")),
            ("side", json!("")),
            ("side", Value::Null),
        ] {
            let mut bad = original.clone();
            bad["comments"][0][field] = wrong;
            _ = super::verify_comments(&result, &plan(), &bad, true).expect_err(field);
        }
        let mut bad = original;
        bad["reviewId"] = json!("other");
        _ = super::verify_comments(&result, &plan(), &bad, true).unwrap_err();
    }

    #[test]
    fn line_readback_requires_actual_thread_and_side_at_both_stages() {
        let result = json!({"reviewId": "review", "operations": [
            {"operation": "startReview"},
            {"threadId": "thread", "commentId": "comment"}
        ]});
        for published in [false, true] {
            let original = Provider::default().verification(published);
            super::verify_comments(&result, &plan(), &original, published).unwrap();
            for field in ["threadId", "side"] {
                for missing in [Value::Null, json!("")] {
                    let mut bad = original.clone();
                    bad["comments"][0][field] = missing;
                    _ = super::verify_comments(&result, &plan(), &bad, published).unwrap_err();
                }
                let mut absent = original.clone();
                absent["comments"][0].as_object_mut().unwrap().remove(field);
                _ = super::verify_comments(&result, &plan(), &absent, published).unwrap_err();
            }
            let mut left_plan = plan();
            let ResolvedAnchor::Line { side, .. } = left_plan[0].anchor.as_mut().unwrap() else {
                panic!("fixture uses a line anchor")
            };
            *side = AnchorSide::Left;
            let mut left = original;
            left["comments"][0]["side"] = json!("LEFT");
            super::verify_comments(&result, &left_plan, &left, published).unwrap();
        }
    }

    #[test]
    fn line_readback_requires_range_start_but_allows_single_line_omission() {
        let result = json!({"reviewId": "review", "operations": [
            {"operation": "startReview"},
            {"threadId": "thread", "commentId": "comment"}
        ]});
        for published in [false, true] {
            let original = Provider::default().verification(published);
            super::verify_comments(&result, &plan(), &original, published).unwrap();
            let mut range = plan();
            let ResolvedAnchor::Line { start_line, .. } = range[0].anchor.as_mut().unwrap() else {
                panic!("fixture uses a line anchor")
            };
            *start_line = std::num::NonZeroU32::new(3).unwrap();
            _ = super::verify_comments(&result, &range, &original, published).unwrap_err();
            let mut absent = original.clone();
            absent["comments"][0]
                .as_object_mut()
                .unwrap()
                .remove("startLine");
            _ = super::verify_comments(&result, &range, &absent, published).unwrap_err();
            let mut matching = original.clone();
            matching["comments"][0]["startLine"] = json!(3);
            super::verify_comments(&result, &range, &matching, published).unwrap();
            matching["comments"][0]["startLine"] = json!(4);
            _ = super::verify_comments(&result, &range, &matching, published).unwrap_err();
        }
    }

    #[test]
    fn verification_requires_finding_order_before_and_after_completion() {
        let entries = vec![
            PublicationPlanItem::reply(
                "first",
                "First title\nBody",
                "first-thread",
                "first-comment",
                false,
            ),
            PublicationPlanItem::reply(
                "second",
                "Second title\nBody",
                "second-thread",
                "second-comment",
                false,
            ),
        ];
        let result = json!({"reviewId":"review", "operations":[
            {"operation":"startReview"},
            {"threadId":"first-thread", "commentId":"first-comment"},
            {"threadId":"second-thread", "commentId":"second-comment"}
        ]});
        for published in [false, true] {
            let first = json!({"id":"first-comment", "threadId":"first-thread", "body":"First title\nBody",
                "isPublished":published});
            let second = json!({"id":"second-comment", "threadId":"second-thread", "body":"Second title\nBody",
                "isPublished":published});
            let verification = json!({"reviewId":"review", "comments":[first, second]});
            super::verify_comments(&result, &entries, &verification, published).unwrap();
            let mut unavailable = verification.clone();
            unavailable["commentsOrder"] = json!("unavailable");
            unavailable["comments"].as_array_mut().unwrap().reverse();
            super::verify_comments(&result, &entries, &unavailable, published).unwrap();
            let mut with_extra = verification.clone();
            with_extra["comments"]
                .as_array_mut()
                .unwrap()
                .insert(1, json!({"id":"unrelated", "body":"other"}));
            super::verify_comments(&result, &entries, &with_extra, published).unwrap();
            let mut reordered = verification;
            let mut missing_thread = reordered.clone();
            missing_thread["comments"][0]
                .as_object_mut()
                .unwrap()
                .remove("threadId");
            _ = super::verify_comments(&result, &entries, &missing_thread, published).unwrap_err();
            let mut empty_thread = reordered.clone();
            empty_thread["comments"][0]["threadId"] = json!("");
            _ = super::verify_comments(&result, &entries, &empty_thread, published).unwrap_err();
            reordered["comments"].as_array_mut().unwrap().reverse();
            _ = super::verify_comments(&result, &entries, &reordered, published).unwrap_err();
        }
    }

    #[test]
    fn ado_uses_provider_comment_positions_within_each_thread() {
        let entries = [
            PublicationPlanItem::reply("first", "first", "thread", "first", false),
            PublicationPlanItem::reply("second", "second", "thread", "second", false),
        ];
        let result = json!({"reviewId":"review", "operations":[
            {"operation":"startReview"},
            {"threadId":"thread", "commentId":"first"},
            {"threadId":"thread", "commentId":"second"}
        ]});
        for published in [false, true] {
            let verification = json!({"reviewId":"review", "commentsOrder":"unavailable", "comments":[
                {"id":"first", "threadId":"thread", "body":"first", "isPublished":published, "threadCommentPosition":2},
                {"id":"second", "threadId":"thread", "body":"second", "isPublished":published, "threadCommentPosition":4}
            ]});
            super::verify_comments(&result, &entries, &verification, published).unwrap();
            let mut bad = verification.clone();
            bad["comments"][0]["threadCommentPosition"] = json!(5);
            _ = super::verify_comments(&result, &entries, &bad, published).unwrap_err();
            let mut missing = verification;
            missing["comments"][0]["threadCommentPosition"] = Value::Null;
            _ = super::verify_comments(&result, &entries, &missing, published).unwrap_err();
        }
    }

    #[test]
    fn ado_multiple_threads_are_dispatched_and_verified() {
        let mut entries = plan();
        let mut second = entries[0].clone();
        second.finding_id = "second".to_owned();
        entries.push(second);
        let mut journal = Memory::default();
        let mut provider = Provider {
            two_findings: true,
            ..Provider::default()
        };
        let outcome = execute_inner(
            &mut journal,
            &mut provider,
            &target("azureDevOps"),
            &json!({}),
            &entries,
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            false,
        )
        .unwrap();
        assert_eq!(outcome["status"], "succeeded");
        assert_eq!(outcome["publishedFindingCount"], 2);
        assert_eq!(
            provider.calls,
            [
                "start",
                "add",
                "add",
                "verify_findings",
                "complete",
                "verify"
            ]
        );
        let records = journal.record.as_ref().unwrap()["operations"]
            .as_array()
            .unwrap();
        assert_eq!(records[1]["threadId"], "thread");
        assert_eq!(records[2]["threadId"], "thread2");
    }

    #[test]
    fn preflight_refuses_invalid_plan_before_any_effect() {
        let valid = plan();
        super::preflight(&target("gitHub"), &json!({}), &valid).unwrap();
        let mut bad = valid.clone();
        bad[0].body.clear();
        _ = super::preflight(&target("gitHub"), &json!({}), &bad).unwrap_err();
        let mut out_of_order = vec![PublicationPlanItem::reply(
            "reply", "reply", "thread", "comment", false,
        )];
        out_of_order.extend(valid);
        _ = super::preflight(&target("gitHub"), &json!({}), &out_of_order).unwrap_err();
        let mut multiple = plan();
        let mut second = plan()[0].clone();
        second.finding_id = "second".to_owned();
        multiple.push(second);
        super::preflight(&target("azureDevOps"), &json!({}), &multiple).unwrap();
        _ = super::preflight(&json!({}), &json!({}), &plan()).unwrap_err();
    }

    #[test]
    fn duplicate_keys_and_distinct_collection_never_replace_prior_evidence() {
        let mut start = super::operation("startReview", None, &Value::Null, false);
        start["outcome"] = json!("failed");
        let previous = json!({"schemaVersion": 1, "target": target("azureDevOps"), "status": "failed",
            "operations": [start,
                super::operation("verifyFindings", None, &Value::Null, false),
                super::operation("completeReview", None, &Value::Null, false)]});
        let encoded = to_string(&previous).unwrap();
        for duplicate in [
            encoded.replace(
                "\"status\":\"failed\"",
                "\"status\":\"inProgress\",\"status\":\"failed\"",
            ),
            encoded.replace(
                "\"outcome\":\"failed\"",
                "\"outcome\":\"ambiguous\",\"outcome\":\"failed\"",
            ),
            encoded.replace(
                "\"schemaVersion\":1",
                "\"SCHEMAVERSION\":1,\"schemaVersion\":1",
            ),
        ] {
            let mut journal = Memory {
                raw: Some(duplicate.into_bytes()),
                ..Memory::default()
            };
            _ = check_prior_inner(&mut journal, &target("azureDevOps")).unwrap_err();
        }
        let mut other = target("azureDevOps");
        other["collectionUrl"] = json!("https://other.example.test/collection");
        let mut journal = Memory {
            record: Some(previous),
            ..Memory::default()
        };
        _ = check_prior_inner(&mut journal, &other).unwrap_err();
    }

    #[test]
    fn ado_approval_requires_readback_of_recorded_reviewer_vote() {
        for bad in ["missing", "id", "vote", "required"] {
            let mut journal = Memory::default();
            let mut provider = Provider {
                bad_approval: Some(bad),
                ..Provider::default()
            };
            _ = run(&mut journal, &mut provider, "azureDevOps", true).unwrap_err();
            assert!(provider.calls.iter().any(|call| call == "complete"));
            assert_eq!(journal.record.as_ref().unwrap()["status"], "failed");
            _ = check_prior_inner(&mut journal, &target("azureDevOps")).unwrap_err();
        }
    }

    #[test]
    fn follow_up_failure_is_returned_after_verified_publication() {
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure: Some(("reopen", ss_ai_runtime::ErrorKind::Service)),
            ..Provider::default()
        };
        let entries = [PublicationPlanItem::reply(
            "reply", "finding", "thread", "comment", true,
        )];
        let outcome = execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &json!({}),
            &entries,
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            false,
        )
        .unwrap();
        assert_eq!(outcome["status"], "publishedWithFollowUpFailure");
        assert_eq!(outcome["ambiguousOperationCount"], 1);
        assert_eq!(
            provider.calls,
            ["start", "add", "complete", "verify", "reopen"]
        );
        _ = check_prior_inner(&mut journal, &target("gitHub")).unwrap_err();
    }

    #[test]
    fn recovery_classifies_submitted_unsubmitted_and_possibly_submitted_batches() {
        let pending = batch_record(0, 1, &plan(), "summary", false, false);
        let mut possibly_submitted = pending.clone();
        possibly_submitted["reviewId"] = json!("review");
        possibly_submitted["everAmbiguousSubmit"] = json!(true);
        let mut submitted = possibly_submitted.clone();
        submitted["status"] = json!("succeeded");
        submitted["operations"][2]["outcome"] = json!("succeeded");
        for (batch, expected) in [
            (pending, super::PriorBatchState::Unsubmitted),
            (
                possibly_submitted,
                super::PriorBatchState::PossiblySubmitted,
            ),
            (submitted, super::PriorBatchState::Submitted),
        ] {
            let record = json!({"inFlight": null, "batches": [batch.clone()]});
            assert_eq!(
                super::classify_prior_batch(&record, &batch, 0).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn recovery_rejects_submit_state_without_a_review_identifier() {
        let mut batch = batch_record(0, 1, &plan(), "summary", false, false);
        batch["operations"][2]["outcome"] = json!("ambiguous");
        let record = json!({"inFlight": null, "batches": [batch.clone()]});
        let error = super::classify_prior_batch(&record, &batch, 0).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
    }

    #[test]
    fn github_staging_rebuilds_an_uncertain_finding_without_verifying_the_draft() {
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure_on_call: Some(("add", 1, ss_ai_runtime::ErrorKind::AmbiguousWrite)),
            ..Provider::default()
        };
        let result = run(&mut journal, &mut provider, "gitHub", false).unwrap();
        assert_eq!(result["status"], "succeeded");
        assert_eq!(
            provider
                .calls
                .iter()
                .filter(|call| call.as_str() == "start")
                .count(),
            2
        );
        assert!(!provider.calls.iter().any(|call| call == "verify_findings"));
    }

    #[test]
    fn prior_platform_must_match_the_requested_target() {
        let mut journal = Memory::default();
        run(&mut journal, &mut Provider::default(), "azureDevOps", false).unwrap();
        let record = journal.record.as_mut().unwrap();
        record["status"] = json!("failed");
        record["platform"] = json!("gitHub");
        let error = check_prior_inner(&mut journal, &target("azureDevOps")).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
    }

    #[test]
    fn prior_batch_platform_must_match_the_requested_target() {
        let mut journal = Memory::default();
        run(&mut journal, &mut Provider::default(), "gitHub", false).unwrap();
        let record = journal.record.as_mut().unwrap();
        record["status"] = json!("failed");
        record["batches"][0]["platform"] = json!("azureDevOps");
        let error = check_prior_inner(&mut journal, &target("gitHub")).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
    }

    #[test]
    fn non_null_in_flight_rejected_without_a_matching_batch() {
        for (clear_batches, in_flight) in [
            (
                true,
                json!({"batchIndex":0,"operation":"completeReview","index":2}),
            ),
            (
                false,
                json!({"batchIndex":1,"operation":"completeReview","index":2}),
            ),
        ] {
            let mut journal = Memory::default();
            run(&mut journal, &mut Provider::default(), "gitHub", false).unwrap();
            let record = journal.record.as_mut().unwrap();
            record["status"] = json!("failed");
            if clear_batches {
                record["batches"] = json!([]);
            }
            record["inFlight"] = in_flight;
            let error = check_prior_inner(&mut journal, &target("gitHub")).unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::InvalidState
            );
        }
    }

    #[test]
    fn contradictory_submit_evidence_rejects_or_marks_batches_possibly_submitted() {
        let base = batch_record(0, 1, &plan(), "summary", false, false);
        let record = json!({"inFlight": null, "batches": [base]});
        let mut duplicate = base.clone();
        let completion = duplicate["operations"][2].clone();
        duplicate["operations"]
            .as_array_mut()
            .unwrap()
            .push(completion);
        let duplicate_record = json!({"inFlight": null, "batches": [duplicate.clone()]});
        let duplicate_error =
            super::classify_prior_batch(&duplicate_record, &duplicate, 0).unwrap_err();
        assert_eq!(
            classification(&duplicate_error),
            ss_ai_runtime::ErrorKind::InvalidState
        );

        let mut attempted_without_review = base.clone();
        attempted_without_review["submitAttempts"] = json!([{"attempt":1,"outcome":"failed"}]);
        let attempted_record =
            json!({"inFlight": null, "batches": [attempted_without_review.clone()]});
        let attempted_error =
            super::classify_prior_batch(&attempted_record, &attempted_without_review, 0)
                .unwrap_err();
        assert_eq!(
            classification(&attempted_error),
            ss_ai_runtime::ErrorKind::InvalidState
        );

        let mut attempted_with_review = base;
        attempted_with_review["reviewId"] = json!("review");
        attempted_with_review["submitAttempts"] = json!([{"attempt":1,"outcome":"ambiguous"}]);
        let attempted_record =
            json!({"inFlight": null, "batches": [attempted_with_review.clone()]});
        assert_eq!(
            super::classify_prior_batch(&attempted_record, &attempted_with_review, 0).unwrap(),
            super::PriorBatchState::PossiblySubmitted
        );

        let out_of_range_record = json!({
            "inFlight":{"batchIndex":1,"operation":"completeReview","index":2},
            "batches":[record["batches"][0]]
        });
        let out_of_range_error = super::classify_prior_batch(
            &out_of_range_record,
            &out_of_range_record["batches"][0],
            0,
        )
        .unwrap_err();
        assert_eq!(
            classification(&out_of_range_error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
        super::classify_prior_batch(&record, &record["batches"][0], 0).unwrap();
    }

    #[test]
    fn recovered_completion_restores_top_level_review_identity() {
        let plan = plan();
        let mut result = json!({
            "batches":[batch_record(0, 1, &plan, "summary", false, false)],
            "operations":batch_record(0, 1, &plan, "summary", false, false)["operations"],
            "reviewId":null,
            "reviewUrl":null,
            "preCompletionVerification":null,
            "verification":null
        });
        result["batches"][0]["reviewId"] = json!("review");
        let published = json!({
            "reviewId":"review",
            "url":"review-url",
            "state":"COMMENTED",
            "isPublished":true,
            "body":"summary",
            "comments":[]
        });
        super::reconcile_completed_batch(&mut result, 0, 2, None, &published);
        assert_eq!(result["reviewId"], "review");
        assert_eq!(result["reviewUrl"], "review-url");
        assert_eq!(result["verification"], published);
    }

    #[test]
    fn ado_allows_recovery_before_any_external_write() {
        for in_flight in [
            Value::Null,
            json!({"batchIndex":0,"operation":"startReview","index":0}),
        ] {
            let mut journal = Memory::default();
            run(&mut journal, &mut Provider::default(), "azureDevOps", false).unwrap();
            let record = journal.record.as_mut().unwrap();
            record["status"] = json!("failed");
            record["inFlight"] = in_flight;
            record["followUpOperations"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .for_each(|operation| operation["outcome"] = json!("pending"));
            for operation in record["batches"][0]["operations"].as_array_mut().unwrap() {
                if operation["operation"] != "startReview" {
                    operation["outcome"] = json!("pending");
                    operation["receipt"] = Value::Null;
                }
            }
            check_prior_inner(&mut journal, &target("azureDevOps")).unwrap();
        }
    }
}
