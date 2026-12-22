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
use crate::final_review_github::{FindingReconciliation, StartReconciliation};
use crate::json::required_optional;
use crate::target::{Platform, Target};
use crate::{AnchorSide, PublicationOperation, PublicationPlanItem, ResolvedAnchor};
use crate::{Clock, classification};

/// Separates native publication journals from the prior PowerShell record format.
const JOURNAL_SCHEMA_VERSION: u64 = 4;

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
    draft_discarded: bool,
    #[serde(deserialize_with = "required_optional")]
    draft_discard_kind: Option<ss_ai_runtime::ErrorKind>,
    #[serde(deserialize_with = "required_optional")]
    draft_discard_message: Option<String>,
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
    draft_discarded: bool,
    #[serde(deserialize_with = "required_optional")]
    draft_discard_kind: Option<ss_ai_runtime::ErrorKind>,
    #[serde(deserialize_with = "required_optional")]
    draft_discard_message: Option<String>,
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
/// An uncertain start receives a bounded delayed-visibility reconciliation budget.
const MAX_GITHUB_AMBIGUOUS_START_RETRIES: u32 = 2;
/// Each uncertain finding receives its own bounded reconciliation budget.
const MAX_GITHUB_AMBIGUOUS_FINDING_RETRIES: u32 = 2;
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
    fn discard(&mut self) -> Result<(), AppError>;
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
    /// Reads provider state after an uncertain review start.
    fn reconcile_ambiguous_start(&mut self) -> Result<StartReconciliation, AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "This provider does not expose review-start reconciliation",
        ))
    }
    /// Reads provider state after an uncertain finding write.
    fn reconcile_ambiguous_finding(
        &mut self,
        _prior_comment_ids: &HashSet<String>,
        _operation: &PublicationPlanItem,
    ) -> Result<FindingReconciliation, AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "This provider does not expose finding reconciliation",
        ))
    }
    /// Adds a read-only reconciled receipt to the provider's local review handle.
    fn adopt_finding_receipt(&mut self, _receipt: &Value) {}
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

/// Checks prior publication evidence before any replacement.
pub(crate) fn check_prior(
    journal: &mut FileTransaction<'_>,
    target: &Value,
    resume_discarded: bool,
    resume_pending: bool,
) -> Result<(), AppError> {
    check_prior_inner_with_recovery(journal, target, resume_discarded, resume_pending)
}

/// Rejects changed recovery input without contacting the provider.
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "The recovery reader participates in the retained exclusive journal transaction"
)]
pub(crate) fn check_publication_intent(
    journal: &mut FileTransaction<'_>,
    publication_intent_digest: &str,
) -> Result<(), AppError> {
    let bytes = journal.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "No publication record is available to resume",
        )
    })?;
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let record = parse_journal(bytes)?;
    if record.publication_intent_digest != publication_intent_digest {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication intent changed before recovery",
        ));
    }
    Ok(())
}

/// Verifies journal-submitted batches and returns only their proven self-contributions.
#[expect(
    clippy::too_many_arguments,
    reason = "Recovery verification binds each independent authority and intent input"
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
) -> Result<Value, AppError> {
    check_publication_intent(journal, publication_intent_digest)?;
    let bytes = journal
        .read_bytes()?
        .expect("Intent check proved the publication record exists");
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let record = journal_value(parse_journal(bytes)?);
    let expected_batches = derived_batch_records(target, state, plan, summary, approve);
    let expected_follow_up_operations = derived_follow_up_operations(plan);
    validate_recovery_batches(
        &record,
        &json!({
            "batches": expected_batches,
            "followUpOperations": expected_follow_up_operations
        }),
        plan,
    )?;
    let batch_size = if record["platform"] == "gitHub" {
        MAX_GITHUB_COMMENTS_PER_REVIEW
    } else {
        plan.len().max(1)
    };
    let slices = if plan.is_empty() {
        vec![&[][..]]
    } else {
        plan.chunks(batch_size).collect::<Vec<_>>()
    };
    let mut review_ids = HashSet::new();
    let mut new_thread_ids = HashSet::new();
    let mut comment_ids = HashSet::new();
    let mut reopened_thread_ids = HashSet::new();
    for (batch_index, ((batch, expected_batch), slice)) in record["batches"]
        .as_array()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Missing publication batches",
            )
        })?
        .iter()
        .zip(&expected_batches)
        .zip(slices)
        .enumerate()
    {
        let completion = batch["operations"]
            .as_array()
            .and_then(|operations| {
                operations
                    .iter()
                    .find(|operation| operation["operation"] == "completeReview")
            })
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Batch has no completion operation",
                )
            })?;
        let definitely_submitted =
            completion["outcome"] == "succeeded" || batch["status"] == "succeeded";
        let possibly_submitted =
            batch["reviewId"].is_string() && completion["outcome"] == "ambiguous";
        if !definitely_submitted && !possibly_submitted {
            if batch["draftDiscarded"] == true {
                continue;
            }
            let start = batch["operations"]
                .as_array()
                .and_then(|items| items.first());
            if start.is_some_and(|start| start["outcome"] == "ambiguous") {
                match effects.reconcile_ambiguous_start().map_err(|error| {
                    ambiguous_reconciliation_error(&error, "pending review start")
                })? {
                    StartReconciliation::Absent => {}
                    StartReconciliation::PresentEmpty { review_id } => {
                        review_ids.insert(review_id.clone());
                        effects.resume_review(json!({
                            "reviewId":review_id,
                            "state":"PENDING",
                            "published":[],
                            "pullRequestNodeId":state["pullRequestNodeId"],
                            "identity":state["identity"],
                            "sourceCommit":state["sourceCommit"]
                        }));
                    }
                    StartReconciliation::Conflict(reason) => {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::AmbiguousWrite,
                            format!("Cannot reconcile pending review start: {reason}"),
                        ));
                    }
                }
            } else if batch["reviewId"].is_string() {
                effects.resume_review(resumed_review(batch, state)?);
                review_ids.insert(
                    batch["reviewId"]
                        .as_str()
                        .expect("String review identifiers were checked")
                        .to_owned(),
                );
                let mut prior_comment_ids = HashSet::new();
                for (finding_index, (operation, plan_entry)) in batch["operations"]
                    .as_array()
                    .expect("Validated operations")
                    .iter()
                    .zip(std::iter::once(None).chain(slice.iter().map(Some)))
                    .enumerate()
                {
                    let Some(plan_entry) = plan_entry else {
                        continue;
                    };
                    match operation["outcome"].as_str() {
                        Some("succeeded") => {
                            let thread_id = operation["threadId"].as_str().ok_or_else(|| {
                                fail(
                                    ss_ai_runtime::ErrorKind::InvalidState,
                                    "Succeeded finding has no thread identifier",
                                )
                            })?;
                            let comment_id = operation["commentId"].as_str().ok_or_else(|| {
                                fail(
                                    ss_ai_runtime::ErrorKind::InvalidState,
                                    "Succeeded finding has no comment identifier",
                                )
                            })?;
                            prior_comment_ids.insert(comment_id.to_owned());
                            comment_ids.insert(comment_id.to_owned());
                            if matches!(
                                operation["operation"].as_str(),
                                Some("newLineThread" | "newFileThread")
                            ) {
                                new_thread_ids.insert(thread_id.to_owned());
                            }
                        }
                        _ if uncertain_finding(
                            operation,
                            record["inFlight"].as_object().map(|_| &record["inFlight"]),
                            batch_index,
                            finding_index,
                        ) =>
                        {
                            match effects
                                .reconcile_ambiguous_finding(&prior_comment_ids, plan_entry)
                                .map_err(|error| {
                                    ambiguous_reconciliation_error(&error, "pending finding")
                                })? {
                                FindingReconciliation::Absent => {}
                                FindingReconciliation::Present {
                                    thread_id,
                                    comment_id,
                                } => {
                                    effects.adopt_finding_receipt(&json!({
                                        "threadId": thread_id,
                                        "commentId": comment_id
                                    }));
                                    prior_comment_ids.insert(comment_id.clone());
                                    comment_ids.insert(comment_id);
                                    if plan_entry.operation != PublicationOperation::Reply {
                                        new_thread_ids.insert(thread_id);
                                    }
                                }
                                FindingReconciliation::Conflict(reason) => {
                                    return Err(fail(
                                        ss_ai_runtime::ErrorKind::AmbiguousWrite,
                                        format!("Cannot reconcile pending finding: {reason}"),
                                    ));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let live = effects.verify_findings()?;
                if let Err(error) = verify_recovered_prefix(batch, slice, &live) {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::AmbiguousWrite,
                        format!("Recovered draft no longer matches the approved prefix: {error}"),
                    ));
                }
            }
            continue;
        }
        effects.resume_review(resumed_review(batch, state)?);
        if possibly_submitted
            && effects.review_state().map_err(|error| {
                ambiguous_reconciliation_error(&error, "possibly submitted review state")
            })?["state"]
                == "PENDING"
        {
            continue;
        }
        let verification = effects.verify().map_err(|error| {
            ambiguous_reconciliation_error(&error, "possibly submitted review readback")
        })?;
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
        review_ids.insert(
            batch["reviewId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Verified batch has no review identifier",
                    )
                })?
                .to_owned(),
        );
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
        if batch["batchIndex"].as_u64() != Some(batch_index as u64) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Recovered batch indexes are not contiguous",
            ));
        }
    }
    for operation in record["followUpOperations"]
        .as_array()
        .expect("Validated follow-up operations")
    {
        if let Some(thread_id) = publisher_reopened_thread_id(operation) {
            reopened_thread_ids.insert(thread_id.to_owned());
        }
    }
    Ok(json!({
        "ownReviewIds": review_ids,
        "ownNewThreadIds": new_thread_ids,
        "ownCommentIds": comment_ids,
        "ownReopenedThreadIds": reopened_thread_ids
    }))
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
    resume_discarded: bool,
    resume_pending: bool,
    publication_intent_digest: &str,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    check_prior_inner_with_recovery(journal, target, resume_discarded, resume_pending)?;
    let archive_path = if resume_discarded || resume_pending {
        Some(preserve_discarded_prior(journal, result_path, clock)?)
    } else {
        None
    };
    let outcome = execute_inner(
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
        resume_discarded,
        resume_pending,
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

/// Validates the prior schema before allowing any overwrite.
#[cfg(test)]
fn check_prior_inner(journal: &mut dyn Journal, target: &Value) -> Result<(), AppError> {
    check_prior_inner_with_recovery(journal, target, false, false)
}

/// Validates the prior schema and, when requested, the narrowly recoverable draft state.
fn check_prior_inner_with_recovery(
    journal: &mut dyn Journal,
    target: &Value,
    resume_discarded: bool,
    resume_pending: bool,
) -> Result<(), AppError> {
    if !valid_target(target) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid publication target",
        ));
    }
    let Some(bytes) = journal.read()? else {
        if resume_discarded || resume_pending {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "No publication record is available to resume",
            ));
        }
        return Ok(());
    };
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let old = journal_value(parse_journal(bytes)?);
    let in_flight = old.get("inFlight");
    let batches = old["batches"].as_array().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record has no batches",
        )
    })?;
    if !same_target(target, &old["target"]) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record names a different pull request",
        ));
    }
    // An initial record or a pending intent is not evidence that no request ran.
    // Only a terminal, definitive start refusal proves that no effect occurred.
    let clean_refusal = old["status"] == "failed"
        && in_flight == Some(&Value::Null)
        && batches.first().is_some_and(clean_definite_start_refusal)
        && batches.iter().skip(1).all(valid_pending_batch)
        && old["followUpOperations"]
            .as_array()
            .is_some_and(|operations| operations.iter().all(valid_pending_operation));
    if resume_pending {
        if !recoverable_pending_publication(&old, batches, in_flight) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Prior publication is not safely recoverable",
            ));
        }
    } else if resume_discarded {
        if !recoverable_discarded_batch(&old, batches, in_flight) {
            return Err(if clean_refusal {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Publication record is not a safely discarded GitHub draft",
                )
            } else {
                fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    "Prior publication requires reconciliation before replay",
                )
            });
        }
    } else if !clean_refusal {
        return Err(fail(
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            "Prior publication requires reconciliation before replay",
        ));
    }
    Ok(())
}

/// Limits discarded-draft resume to the failed batch after completed batches.
fn recoverable_discarded_batch(
    record: &Value,
    batches: &[Value],
    in_flight: Option<&Value>,
) -> bool {
    if record["platform"] != "gitHub"
        || record["status"] != "failed"
        || in_flight != Some(&Value::Null)
        || record["draftDiscarded"] != true
        || !record["draftDiscardKind"].is_null()
        || !record["draftDiscardMessage"].is_null()
        || !record["followUpOperations"]
            .as_array()
            .is_some_and(|operations| operations.iter().all(valid_pending_operation))
    {
        return false;
    }
    let Some(failed_index) = batches.iter().position(|batch| batch["status"] == "failed") else {
        return false;
    };
    batches.iter().enumerate().all(|(index, batch)| {
        if index < failed_index {
            batch["status"] == "succeeded" && valid_succeeded_batch(batch)
        } else if index == failed_index {
            let Some(review_id) = batch["reviewId"].as_str().filter(|id| !id.is_empty()) else {
                return false;
            };
            let Some(operations) = batch["operations"].as_array() else {
                return false;
            };
            let Some(start) = operations.first() else {
                return false;
            };
            let Some(completion) = operations
                .iter()
                .find(|operation| operation["operation"] == "completeReview")
            else {
                return false;
            };
            batch["draftDiscarded"] == true
                && batch["draftDiscardKind"].is_null()
                && batch["draftDiscardMessage"].is_null()
                && batch["reviewUrl"].is_null()
                && batch["verification"].is_null()
                && valid_discarded_precompletion_verification(batch, review_id)
                && start["operation"] == "startReview"
                && start["outcome"] == "succeeded"
                && start["receipt"]["reviewId"] == review_id
                && start["receipt"]["state"] == "PENDING"
                && !batch["everAmbiguousSubmit"].as_bool().unwrap_or(true)
                && matches!(completion["outcome"].as_str(), Some("pending" | "failed"))
                && completion["receipt"].is_null()
                && completion["threadId"].is_null()
                && completion["commentId"].is_null()
                && (completion["outcome"] != "pending" || completion["message"].is_null())
                && operations
                    .iter()
                    .filter(|operation| operation["operation"] == "verifyFindings")
                    .all(|operation| {
                        operation["receipt"].is_null()
                            || valid_discarded_verification(&operation["receipt"], review_id)
                    })
                && operations.iter().all(|operation| {
                    operation["outcome"] != "pending" || valid_pending_operation(operation)
                })
                && operations
                    .iter()
                    .filter(|operation| operation["operation"] == "reply")
                    .all(valid_pending_operation)
        } else {
            valid_pending_batch(batch)
        }
    })
}

/// Accepts only readback evidence that proves the discarded draft remained pending.
fn valid_discarded_precompletion_verification(batch: &Value, review_id: &str) -> bool {
    let verification = &batch["preCompletionVerification"];
    if verification.is_null() {
        return true;
    }
    valid_discarded_verification(verification, review_id)
}

/// Validates pending-only draft readback retained under either journal projection.
fn valid_discarded_verification(verification: &Value, review_id: &str) -> bool {
    let Some(verification) = verification.as_object() else {
        return false;
    };
    verification.get("isPublished") == Some(&Value::Bool(false))
        && verification.get("state").and_then(Value::as_str) == Some("PENDING")
        && verification
            .get("reviewId")
            .is_none_or(|id| id.as_str() == Some(review_id))
        && verification
            .get("comments")
            .and_then(Value::as_array)
            .is_some_and(|comments| {
                comments.iter().all(|comment| {
                    comment["isPublished"] == false
                        && (comment["state"].is_null() || comment["state"] == "PENDING")
                })
            })
}

/// Recognizes a definite refusal before any review handle or other effect exists.
fn clean_definite_start_refusal(batch: &Value) -> bool {
    let Some(operations) = batch["operations"].as_array() else {
        return false;
    };
    let Some(start) = operations.first() else {
        return false;
    };
    start["operation"] == "startReview"
        && start["outcome"] == "failed"
        && start["receipt"].is_null()
        && start["threadId"].is_null()
        && start["commentId"].is_null()
        && batch["reviewId"].is_null()
        && batch["reviewUrl"].is_null()
        && batch["draftDiscarded"] == false
        && batch["draftDiscardKind"].is_null()
        && batch["draftDiscardMessage"].is_null()
        && batch["everAmbiguousSubmit"] == false
        && batch["submitAttempts"]
            .as_array()
            .is_some_and(Vec::is_empty)
        && batch["preCompletionVerification"].is_null()
        && batch["verification"].is_null()
        && operations.iter().skip(1).all(valid_pending_operation)
}

/// Accepts only narrowly recoverable read/submit/follow-up interruption boundaries.
fn recoverable_pending_publication(
    record: &Value,
    batches: &[Value],
    in_flight: Option<&Value>,
) -> bool {
    if record["platform"] != "gitHub" {
        return false;
    }
    let status = record["status"].as_str();
    if status == Some("inProgress")
        && in_flight != Some(&Value::Null)
        && !in_flight.is_some_and(|intent| {
            matches!(
                intent["operation"].as_str(),
                Some(
                    "startReview"
                        | "newLineThread"
                        | "newFileThread"
                        | "reply"
                        | "completeReview"
                        | "verify"
                        | "verifyFindings"
                        | "reopenThread"
                )
            )
        })
    {
        return false;
    }
    if !matches!(status, Some("failed" | "inProgress"))
        || status == Some("failed") && in_flight != Some(&Value::Null)
    {
        return false;
    }
    let first_incomplete = batches
        .iter()
        .position(|batch| batch["status"] != "succeeded");
    let follow_ups_safe = record["followUpOperations"]
        .as_array()
        .is_some_and(|operations| {
            operations.iter().all(|operation| {
                if first_incomplete.is_some() || operation["outcome"] == "pending" {
                    valid_pending_operation(operation)
                } else {
                    matches!(
                        operation["outcome"].as_str(),
                        Some("succeeded" | "failed" | "ambiguous")
                    )
                }
            })
        });
    if !follow_ups_safe {
        return false;
    }
    batches.iter().enumerate().all(|(index, batch)| {
        if index < first_incomplete.unwrap_or(batches.len()) {
            return valid_succeeded_batch(batch);
        }
        if valid_pending_batch(batch) {
            return true;
        }
        if Some(index) == first_incomplete {
            let Some(operations) = batch["operations"].as_array() else {
                return false;
            };
            let findings = operations
                .iter()
                .filter(|operation| {
                    matches!(
                        operation["operation"].as_str(),
                        Some("newLineThread" | "newFileThread" | "reply")
                    )
                })
                .collect::<Vec<_>>();
            let clean_ambiguous_start =
                recoverable_ambiguous_start(batch, operations, &findings, in_flight, index);
            let clean_partial_findings =
                recoverable_finding_prefix(batch, operations, &findings, in_flight, index);
            let clean_pending_start =
                recoverable_pending_start(batch, operations, &findings, in_flight, index);
            let clean_submission =
                recoverable_submission_boundary(batch, operations, &findings, in_flight, index);
            let clean_verification =
                recoverable_verification_boundary(batch, operations, &findings, in_flight, index);
            let staging_state = clean_definite_start_refusal(batch)
                || clean_pending_start
                || clean_ambiguous_start
                || clean_partial_findings
                || clean_submission
                || clean_verification;
            return batch["draftDiscarded"] == false
                && batch["draftDiscardKind"].is_null()
                && batch["draftDiscardMessage"].is_null()
                && staging_state
                && operations
                    .iter()
                    .filter(|operation| operation["outcome"] == "pending")
                    .all(valid_pending_operation)
                && operations
                    .iter()
                    .filter(|operation| operation["operation"] != "completeReview")
                    .all(|operation| {
                        operation["outcome"] != "ambiguous"
                            || operation["operation"] == "verifyFindings"
                            || clean_ambiguous_start && operation["operation"] == "startReview"
                            || clean_partial_findings
                    });
        }

        valid_pending_batch(batch)
    })
}

/// Accepts a journal interrupted before any review start or finding effect.
fn recoverable_pending_start(
    batch: &Value,
    operations: &[Value],
    findings: &[&Value],
    in_flight: Option<&Value>,
    batch_index: usize,
) -> bool {
    (operations.first().is_some_and(valid_pending_operation)
        && batch["reviewId"].is_null()
        && batch["reviewUrl"].is_null()
        && batch["preCompletionVerification"].is_null()
        && batch["verification"].is_null()
        && !batch["everAmbiguousSubmit"].as_bool().unwrap_or(true)
        && batch["submitAttempts"]
            .as_array()
            .is_some_and(Vec::is_empty)
        && findings
            .iter()
            .all(|finding| valid_pending_operation(finding))
        && operations
            .iter()
            .skip(1 + findings.len())
            .all(valid_pending_operation))
        && (in_flight.is_none_or(Value::is_null)
            || valid_recovery_in_flight(in_flight, batch_index, "startReview", 0))
}

/// Accepts only verified staging followed by a clean submit/verification boundary.
fn recoverable_submission_boundary(
    batch: &Value,
    operations: &[Value],
    findings: &[&Value],
    in_flight: Option<&Value>,
    batch_index: usize,
) -> bool {
    if !recoverable_completed_findings(batch, operations, findings) {
        return false;
    }
    let verify = operations
        .iter()
        .find(|operation| operation["operation"] == "verifyFindings");
    let completion = operations
        .iter()
        .find(|operation| operation["operation"] == "completeReview");
    let Some(verify) = verify else {
        return false;
    };
    let Some(completion) = completion else {
        return false;
    };
    let verify_pending = verify["outcome"] == "pending" && valid_pending_operation(verify);
    let verify_succeeded = verify["outcome"] == "succeeded"
        && verify["receipt"].is_object()
        && batch["preCompletionVerification"].is_object();
    let completion_ambiguous = completion["outcome"] == "ambiguous"
        && completion["receipt"].is_null()
        && batch["everAmbiguousSubmit"] == true;
    let completion_pending =
        completion["outcome"] == "pending" && valid_pending_operation(completion);
    let verify_failed = verify["outcome"] == "failed"
        && verify["receipt"].is_null()
        && batch["verification"].is_null()
        && (batch["everAmbiguousSubmit"] == true || completion_pending || completion_ambiguous);
    if (verify_pending && !batch["preCompletionVerification"].is_null())
        || (completion_pending && !batch["reviewUrl"].is_null())
    {
        return false;
    }
    let verify_index = operations
        .iter()
        .position(|operation| operation["operation"] == "verifyFindings")
        .expect("Verify operation was found");
    let complete_index = operations
        .iter()
        .position(|operation| operation["operation"] == "completeReview")
        .expect("Complete operation was found");
    let exact_intent = in_flight.is_none_or(Value::is_null)
        || valid_recovery_in_flight(in_flight, batch_index, "completeReview", complete_index)
        || in_flight.is_some_and(|intent| {
            intent["batchIndex"].as_u64() == Some(batch_index as u64)
                && intent["operation"] == "completeReview"
                && intent["index"].is_null()
        })
        || valid_recovery_in_flight(in_flight, batch_index, "verifyFindings", verify_index);
    (verify_pending || verify_succeeded || verify_failed)
        && (completion_pending || completion_ambiguous)
        && exact_intent
        && (batch["verification"].is_null() || completion_ambiguous)
}

/// Accepts a proven submission whose final publication readback was interrupted.
fn recoverable_verification_boundary(
    batch: &Value,
    operations: &[Value],
    findings: &[&Value],
    in_flight: Option<&Value>,
    batch_index: usize,
) -> bool {
    if !recoverable_completed_findings(batch, operations, findings) {
        return false;
    }
    let Some(verify) = operations
        .iter()
        .find(|operation| operation["operation"] == "verifyFindings")
    else {
        return false;
    };
    let Some(completion) = operations
        .iter()
        .find(|operation| operation["operation"] == "completeReview")
    else {
        return false;
    };
    let verification_matches = batch["verification"].is_null()
        || batch["verification"]["reviewId"] == batch["reviewId"]
            && batch["verification"]["url"] == batch["reviewUrl"];
    verify["outcome"] == "succeeded"
        && verify["receipt"].is_object()
        && batch["preCompletionVerification"].is_object()
        && completion["outcome"] == "succeeded"
        && completion["receipt"]["reviewId"] == batch["reviewId"]
        && completion["receipt"]["url"] == batch["reviewUrl"]
        && batch["reviewUrl"]
            .as_str()
            .is_some_and(|url| !url.is_empty())
        && verification_matches
        && batch["everAmbiguousSubmit"].as_bool().is_some()
        && (in_flight.is_none_or(Value::is_null)
            || in_flight.is_some_and(|intent| {
                intent["batchIndex"].as_u64() == Some(batch_index as u64)
                    && intent["operation"] == "verify"
                    && intent["index"].is_null()
            }))
}

/// Verifies the common succeeded-start and succeeded-finding prefix fields.
fn recoverable_completed_findings(
    batch: &Value,
    operations: &[Value],
    findings: &[&Value],
) -> bool {
    operations.first().is_some_and(|start| {
        start["operation"] == "startReview"
            && start["outcome"] == "succeeded"
            && start["receipt"]["reviewId"] == batch["reviewId"]
            && start["receipt"]["state"] == "PENDING"
    }) && batch["reviewId"].as_str().is_some_and(|id| !id.is_empty())
        && findings.iter().all(|finding| {
            finding["outcome"] == "succeeded"
                && finding["threadId"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
                && finding["commentId"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
                && finding["receipt"]["threadId"] == finding["threadId"]
                && finding["receipt"]["commentId"] == finding["commentId"]
        })
        && batch["draftDiscarded"] == false
        && batch["draftDiscardKind"].is_null()
        && batch["draftDiscardMessage"].is_null()
}

/// Accepts a start interruption only when no review or finding effect is retained.
fn recoverable_ambiguous_start(
    batch: &Value,
    operations: &[Value],
    findings: &[&Value],
    in_flight: Option<&Value>,
    batch_index: usize,
) -> bool {
    operations.first().is_some_and(|start| {
        start["operation"] == "startReview"
            && start["outcome"] == "ambiguous"
            && start["receipt"].is_null()
            && start["threadId"].is_null()
            && start["commentId"].is_null()
    }) && (in_flight.is_none_or(Value::is_null)
        || in_flight.is_some_and(|intent| {
            intent["batchIndex"].as_u64() == Some(batch_index as u64)
                && intent["operation"] == "startReview"
                && intent["index"].as_u64() == Some(0)
        }))
        && batch["reviewId"].is_null()
        && batch["reviewUrl"].is_null()
        && batch["preCompletionVerification"].is_null()
        && batch["verification"].is_null()
        && findings
            .iter()
            .all(|finding| valid_pending_operation(finding))
        && operations
            .iter()
            .skip(1 + findings.len())
            .all(valid_pending_operation)
        && !batch["everAmbiguousSubmit"].as_bool().unwrap_or(true)
        && batch["submitAttempts"]
            .as_array()
            .is_some_and(Vec::is_empty)
}

/// Accepts one clean succeeded finding prefix and at most one uncertain next write.
fn recoverable_finding_prefix(
    batch: &Value,
    operations: &[Value],
    findings: &[&Value],
    in_flight: Option<&Value>,
    batch_index: usize,
) -> bool {
    let Some(start) = operations.first() else {
        return false;
    };
    if start["operation"] != "startReview"
        || start["outcome"] != "succeeded"
        || start["receipt"]["reviewId"] != batch["reviewId"]
        || batch["reviewId"].as_str().is_none_or(str::is_empty)
        || !batch["reviewUrl"].is_null()
        || !batch["preCompletionVerification"].is_null()
        || !batch["verification"].is_null()
        || batch["everAmbiguousSubmit"].as_bool().unwrap_or(true)
        || !batch["submitAttempts"]
            .as_array()
            .is_some_and(Vec::is_empty)
    {
        return false;
    }
    let mut uncertain = false;
    let mut pending = false;
    for (index, finding) in findings.iter().enumerate() {
        let outcome = finding["outcome"].as_str().unwrap_or_default();
        if pending {
            if !valid_pending_operation(finding) {
                return false;
            }
            continue;
        }
        if outcome == "succeeded" {
            if uncertain
                || finding["threadId"].as_str().is_none_or(str::is_empty)
                || finding["commentId"].as_str().is_none_or(str::is_empty)
                || finding["receipt"]["threadId"] != finding["threadId"]
                || finding["receipt"]["commentId"] != finding["commentId"]
            {
                return false;
            }
            continue;
        }
        if !uncertain
            && uncertain_finding(finding, in_flight, batch_index, index + 1)
            && finding["receipt"].is_null()
            && finding["threadId"].is_null()
            && finding["commentId"].is_null()
        {
            if !valid_recovery_in_flight(
                in_flight,
                batch_index,
                finding["operation"].as_str().unwrap_or_default(),
                index + 1,
            ) {
                return false;
            }
            uncertain = true;
            continue;
        }
        if valid_pending_operation(finding) {
            pending = true;
            continue;
        }
        return false;
    }
    operations
        .iter()
        .skip(1 + findings.len())
        .all(valid_pending_operation)
        && in_flight.is_none_or(|intent| {
            intent.is_null()
                || uncertain
                    && findings.iter().enumerate().any(|(index, finding)| {
                        valid_recovery_in_flight(
                            in_flight,
                            batch_index,
                            finding["operation"].as_str().unwrap_or_default(),
                            index + 1,
                        )
                    })
        })
}

/// Accepts only an absent interrupted intent or the exact unresolved operation tuple.
fn valid_recovery_in_flight(
    in_flight: Option<&Value>,
    batch_index: usize,
    operation: &str,
    operation_index: usize,
) -> bool {
    in_flight.is_none_or(Value::is_null)
        || in_flight.is_some_and(|intent| {
            intent["batchIndex"].as_u64() == Some(batch_index as u64)
                && intent["operation"].as_str() == Some(operation)
                && intent["index"].as_u64() == Some(operation_index as u64)
        })
}

/// Identifies an ambiguous finding or a pending dispatch with its exact tuple.
pub(crate) fn uncertain_finding(
    finding: &Value,
    in_flight: Option<&Value>,
    batch_index: usize,
    operation_index: usize,
) -> bool {
    finding["outcome"] == "ambiguous"
        || finding["outcome"] == "pending"
            && finding["operation"].as_str().is_some_and(|operation| {
                valid_recovery_in_flight(in_flight, batch_index, operation, operation_index)
                    && !in_flight.is_none_or(Value::is_null)
            })
}

/// Validates a future batch that has no provider effects or recovery evidence.
fn valid_pending_batch(batch: &Value) -> bool {
    batch["status"] == "pending"
        && batch["reviewId"].is_null()
        && batch["reviewUrl"].is_null()
        && batch["draftDiscarded"] == false
        && batch["draftDiscardKind"].is_null()
        && batch["draftDiscardMessage"].is_null()
        && batch["everAmbiguousSubmit"] == false
        && batch["submitAttempts"]
            .as_array()
            .is_some_and(Vec::is_empty)
        && batch["preCompletionVerification"].is_null()
        && batch["verification"].is_null()
        && batch["operations"]
            .as_array()
            .is_some_and(|operations| operations.iter().all(valid_pending_operation))
}

/// Confirms a pending operation retains no provider-effect or failure evidence.
fn valid_pending_operation(operation: &Value) -> bool {
    operation["outcome"] == "pending"
        && operation["receipt"].is_null()
        && operation["threadId"].is_null()
        && operation["commentId"].is_null()
        && operation["message"].is_null()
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

/// Restores the sticky ambiguity state for an interrupted submit dispatch.
fn restore_submit_ambiguity(record: &mut Value) {
    let in_flight = record.get("inFlight").cloned().unwrap_or(Value::Null);
    for (index, batch) in record["batches"]
        .as_array_mut()
        .expect("Validated recovery batches")
        .iter_mut()
        .enumerate()
    {
        let submit_interrupted = in_flight["batchIndex"].as_u64() == Some(index as u64)
            && in_flight["operation"] == "completeReview";
        let completion_ambiguous = batch["operations"].as_array().is_some_and(|operations| {
            operations.iter().any(|operation| {
                operation["operation"] == "completeReview" && operation["outcome"] == "ambiguous"
            })
        });
        if submit_interrupted || completion_ambiguous {
            batch["everAmbiguousSubmit"] = json!(true);
        }
    }
}

/// Reinitializes one durably discarded batch while preserving completed siblings.
fn reset_discarded_batch(result: &mut Value, batch_index: usize, expected: &Value) {
    result["status"] = json!("inProgress");
    result["message"] = Value::Null;
    result["draftDiscarded"] = json!(false);
    result["draftDiscardKind"] = Value::Null;
    result["draftDiscardMessage"] = Value::Null;
    result["preCompletionVerification"] = Value::Null;
    result["verification"] = Value::Null;
    result["reviewId"] = Value::Null;
    result["reviewUrl"] = Value::Null;
    result["batches"][batch_index] = expected.clone();
    sync_legacy_batch_operations(result, batch_index);
}

/// Validates the receipts retained for one fully submitted batch.
fn valid_succeeded_batch(batch: &Value) -> bool {
    let Some(review_id) = batch["reviewId"].as_str().filter(|id| !id.is_empty()) else {
        return false;
    };
    let Some(review_url) = batch["reviewUrl"].as_str().filter(|url| !url.is_empty()) else {
        return false;
    };
    let Some(operations) = batch["operations"].as_array() else {
        return false;
    };
    let Some(start) = operations.first() else {
        return false;
    };
    let Some(complete) = operations
        .iter()
        .find(|operation| operation["operation"] == "completeReview")
    else {
        return false;
    };
    batch["status"] == "succeeded"
        && batch["draftDiscarded"] == false
        && batch["draftDiscardKind"].is_null()
        && batch["draftDiscardMessage"].is_null()
        && batch["preCompletionVerification"].is_object()
        && batch["verification"].is_object()
        && operations
            .iter()
            .all(|operation| operation["outcome"] == "succeeded")
        && operations.iter().all(|operation| {
            if !matches!(
                operation["operation"].as_str(),
                Some("newLineThread" | "newFileThread" | "reply")
            ) {
                return true;
            }
            operation["threadId"].is_string()
                && operation["commentId"].is_string()
                && operation["receipt"]["threadId"] == operation["threadId"]
                && operation["receipt"]["commentId"] == operation["commentId"]
        })
        && start["receipt"]["reviewId"] == review_id
        && start["receipt"]["state"] == "PENDING"
        && complete["receipt"]["reviewId"] == review_id
        && complete["receipt"]["url"] == review_url
}

#[cfg(test)]
fn recoverable_discarded_draft(
    record: &Value,
    _operations: &[Value],
    in_flight: Option<&Value>,
) -> bool {
    record["draftDiscarded"] == true
        && record["draftDiscardKind"].is_null()
        && record["draftDiscardMessage"].is_null()
        && record["batches"]
            .as_array()
            .is_some_and(|batches| recoverable_discarded_batch(record, batches, in_flight))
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
                    OperationPhase::FindingsVerified | OperationPhase::ApprovalRecorded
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

/// Verifies the durable contiguous finding prefix before recovery adds anything.
fn verify_recovered_prefix(
    batch: &Value,
    plan: &[PublicationPlanItem],
    verification: &Value,
) -> Result<usize, AppError> {
    let succeeded = batch["operations"]
        .as_array()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Missing batch operations",
            )
        })?
        .iter()
        .skip(1)
        .take(plan.len())
        .take_while(|operation| operation["outcome"] == "succeeded")
        .count();
    let mut prefix = batch.clone();
    let operations = prefix["operations"]
        .as_array_mut()
        .expect("Batch operations were checked");
    operations.truncate(succeeded.saturating_add(1));
    verify_comments(&prefix, &plan[..succeeded], verification, false)?;
    Ok(succeeded)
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
    separate_approval: bool,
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
    operations.push(operation("verifyFindings", None, &Value::Null, false));
    if approve && separate_approval {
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
        "draftDiscarded": false,
        "draftDiscardKind": null,
        "draftDiscardMessage": null,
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

/// Identifies a GitHub readback that proves the draft no longer contains its findings.
fn missing_github_draft_findings(error: &AppError) -> bool {
    error
        .to_string()
        .contains("GitHub review is missing all written comment receipts")
}

/// Runs a GitHub start with explicit-refusal and uncertain-write recovery.
fn start_with_recovery(
    effects: &mut dyn Effects,
    state: &Value,
    clock: &dyn Clock,
    preserve_draft: &mut bool,
    reconcile_first: bool,
    github: bool,
) -> Result<Value, AppError> {
    if reconcile_first {
        let reconciliation = effects.reconcile_ambiguous_start().map_err(|error| {
            *preserve_draft = true;
            ambiguous_reconciliation_error(&error, "review start")
        })?;
        match reconciliation {
            StartReconciliation::Absent => {
                // A resumed uncertain write may become visible during the same
                // bounded observation window used for in-process ambiguity.
                effects.note_rate_limit_slowdown();
                clock.wait(GITHUB_RECOVERY_COOLDOWN)?;
                match effects.reconcile_ambiguous_start().map_err(|error| {
                    *preserve_draft = true;
                    ambiguous_reconciliation_error(&error, "review start")
                })? {
                    StartReconciliation::Absent => {}
                    StartReconciliation::PresentEmpty { review_id } => {
                        let review = json!({
                            "reviewId":review_id,
                            "state":"PENDING",
                            "published":[],
                            "pullRequestNodeId":state["pullRequestNodeId"],
                            "identity":state["identity"],
                            "sourceCommit":state["sourceCommit"]
                        });
                        effects.resume_review(review.clone());
                        return Ok(review);
                    }
                    StartReconciliation::Conflict(reason) => {
                        *preserve_draft = true;
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::AmbiguousWrite,
                            format!("Cannot reconcile review start: {reason}"),
                        ));
                    }
                }
            }
            StartReconciliation::PresentEmpty { review_id } => {
                let review = json!({
                    "reviewId":review_id,
                    "state":"PENDING",
                    "published":[],
                    "pullRequestNodeId":state["pullRequestNodeId"],
                    "identity":state["identity"],
                    "sourceCommit":state["sourceCommit"]
                });
                effects.resume_review(review.clone());
                return Ok(review);
            }
            StartReconciliation::Conflict(reason) => {
                *preserve_draft = true;
                return Err(fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    format!("Cannot reconcile review start: {reason}"),
                ));
            }
        }
    }
    let mut rate_attempt = 0;
    let mut ambiguous_attempt = 0;
    loop {
        match effects.start() {
            Ok(receipt)
                if receipt["reviewId"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty()) =>
            {
                if ambiguous_attempt > 0 {
                    *preserve_draft = false;
                }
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
            Err(error) if classification(&error) == ss_ai_runtime::ErrorKind::AmbiguousWrite => {
                if !github {
                    return Err(error);
                }
                *preserve_draft = true;
                let reconciliation = effects.reconcile_ambiguous_start().map_err(|error| {
                    *preserve_draft = true;
                    ambiguous_reconciliation_error(&error, "review start")
                })?;
                let reconciliation = match reconciliation {
                    StartReconciliation::Absent => {
                        effects.note_rate_limit_slowdown();
                        if ambiguous_attempt >= MAX_GITHUB_AMBIGUOUS_START_RETRIES {
                            *preserve_draft = true;
                            return Err(error);
                        }
                        clock.wait(
                            GITHUB_RECOVERY_COOLDOWN
                                .saturating_mul(2_u32.saturating_pow(ambiguous_attempt.min(1))),
                        )?;
                        effects.reconcile_ambiguous_start().map_err(|error| {
                            *preserve_draft = true;
                            ambiguous_reconciliation_error(&error, "review start")
                        })?
                    }
                    other => other,
                };
                match reconciliation {
                    StartReconciliation::Absent => ambiguous_attempt += 1,
                    StartReconciliation::PresentEmpty { review_id } => {
                        *preserve_draft = false;
                        let review = json!({
                            "reviewId":review_id,
                            "state":"PENDING",
                            "published":[],
                            "pullRequestNodeId":state["pullRequestNodeId"],
                            "identity":state["identity"],
                            "sourceCommit":state["sourceCommit"]
                        });
                        effects.resume_review(review.clone());
                        return Ok(review);
                    }
                    StartReconciliation::Conflict(reason) => {
                        *preserve_draft = true;
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::AmbiguousWrite,
                            format!("Cannot reconcile review start: {reason}"),
                        ));
                    }
                }
            }
            Err(error) => {
                if ambiguous_attempt > 0 {
                    *preserve_draft = true;
                }
                return Err(error);
            }
        }
    }
}

/// Runs one finding with delayed readback before any retry of its uncertain write.
fn add_with_recovery(
    effects: &mut dyn Effects,
    operation: &PublicationPlanItem,
    prior_comment_ids: &HashSet<String>,
    clock: &dyn Clock,
    preserve_draft: &mut bool,
    reconcile_first: bool,
    github: bool,
) -> Result<Value, AppError> {
    if reconcile_first {
        let reconciliation = effects
            .reconcile_ambiguous_finding(prior_comment_ids, operation)
            .map_err(|error| {
                *preserve_draft = true;
                ambiguous_reconciliation_error(&error, "draft finding")
            })?;
        match reconciliation {
            FindingReconciliation::Absent => {
                effects.note_rate_limit_slowdown();
                clock.wait(GITHUB_RECOVERY_COOLDOWN)?;
                match effects
                    .reconcile_ambiguous_finding(prior_comment_ids, operation)
                    .map_err(|error| {
                        *preserve_draft = true;
                        ambiguous_reconciliation_error(&error, "draft finding")
                    })? {
                    FindingReconciliation::Absent => {}
                    FindingReconciliation::Present {
                        thread_id,
                        comment_id,
                    } => {
                        let receipt = json!({"threadId":thread_id,"commentId":comment_id});
                        effects.adopt_finding_receipt(&receipt);
                        return Ok(receipt);
                    }
                    FindingReconciliation::Conflict(reason) => {
                        *preserve_draft = true;
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::AmbiguousWrite,
                            format!("Cannot reconcile draft finding: {reason}"),
                        ));
                    }
                }
            }
            FindingReconciliation::Present {
                thread_id,
                comment_id,
            } => {
                let receipt = json!({"threadId":thread_id,"commentId":comment_id});
                effects.adopt_finding_receipt(&receipt);
                return Ok(receipt);
            }
            FindingReconciliation::Conflict(reason) => {
                *preserve_draft = true;
                return Err(fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    format!("Cannot reconcile draft finding: {reason}"),
                ));
            }
        }
    }
    let mut rate_attempt = 0;
    let mut ambiguous_attempt = 0;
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
                if ambiguous_attempt > 0 {
                    *preserve_draft = false;
                }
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
            Err(error) if classification(&error) == ss_ai_runtime::ErrorKind::AmbiguousWrite => {
                if !github {
                    return Err(error);
                }
                *preserve_draft = true;
                let reconciliation = effects
                    .reconcile_ambiguous_finding(prior_comment_ids, operation)
                    .map_err(|error| {
                        *preserve_draft = true;
                        ambiguous_reconciliation_error(&error, "draft finding")
                    })?;
                let reconciliation = match reconciliation {
                    FindingReconciliation::Absent => {
                        effects.note_rate_limit_slowdown();
                        if ambiguous_attempt >= MAX_GITHUB_AMBIGUOUS_FINDING_RETRIES {
                            *preserve_draft = true;
                            return Err(error);
                        }
                        clock.wait(
                            GITHUB_RECOVERY_COOLDOWN
                                .saturating_mul(2_u32.saturating_pow(ambiguous_attempt.min(1))),
                        )?;
                        effects
                            .reconcile_ambiguous_finding(prior_comment_ids, operation)
                            .map_err(|error| {
                                *preserve_draft = true;
                                ambiguous_reconciliation_error(&error, "draft finding")
                            })?
                    }
                    other => other,
                };
                match reconciliation {
                    FindingReconciliation::Absent => ambiguous_attempt += 1,
                    FindingReconciliation::Present {
                        thread_id,
                        comment_id,
                    } => {
                        *preserve_draft = false;
                        let receipt = json!({"threadId":thread_id,"commentId":comment_id});
                        effects.adopt_finding_receipt(&receipt);
                        return Ok(receipt);
                    }
                    FindingReconciliation::Conflict(reason) => {
                        *preserve_draft = true;
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::AmbiguousWrite,
                            format!("Cannot reconcile draft finding: {reason}"),
                        ));
                    }
                }
            }
            Err(error) => {
                if ambiguous_attempt > 0 {
                    *preserve_draft = true;
                }
                return Err(error);
            }
        }
    }
}

/// Retries transaction-managed GitHub draft discard throttling.
pub(crate) fn discard_with_recovery(
    effects: &mut dyn Effects,
    clock: &dyn Clock,
    github: bool,
) -> Result<(), AppError> {
    let mut rate_attempt = 0;
    loop {
        match effects.discard() {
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
    verify_index: usize,
    published: &Value,
) {
    let review_id = result["batches"][batch_index]["reviewId"].clone();
    let review_url = published["url"].clone();
    let operations = result["batches"][batch_index]["operations"]
        .as_array_mut()
        .expect("Validated batch operations");

    operations[verify_index]["outcome"] = json!("succeeded");
    operations[verify_index]["message"] = Value::Null;
    operations[complete_index]["outcome"] = json!("succeeded");
    operations[verify_index]["receipt"] = published.clone();
    operations[complete_index]["receipt"] = json!({
        "reviewId": review_id,
        "url": review_url
    });

    result["batches"][batch_index]["preCompletionVerification"] = published.clone();
    result["preCompletionVerification"] = published.clone();
    result["batches"][batch_index]["verification"] = published.clone();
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
                final_batch && approve && target["platform"] == "azureDevOps",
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
    resume_discarded: bool,
    resume_pending: bool,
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
        "draftDiscarded": false, "draftDiscardKind": null, "draftDiscardMessage": null,
        "operations": legacy_operations, "preCompletionVerification": null,
        "verification": null, "inFlight": null});
    let mut result = if resume_discarded || resume_pending {
        let bytes = journal.read()?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "No publication record is available to resume",
            )
        })?;
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
        let mut prior = journal_value(parse_journal(bytes)?);
        validate_recovery_batches(&prior, &fresh, plan)?;
        if prior["publicationIntentDigest"] != publication_intent_digest
            || prior["reviewedSourceCommit"] != state["reviewedSourceCommit"]
            || prior["reviewedMergeBaseCommit"] != state["reviewedMergeBaseCommit"]
            || prior["batchCount"] != total_batches
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Publication record does not match the validated intent",
            ));
        }
        restore_submit_ambiguity(&mut prior);
        prior
    } else {
        fresh.clone()
    };
    if !(resume_discarded || resume_pending) {
        save(journal, &result)?;
    }
    let mut resume_started = false;
    for (batch_index, slice) in slices.iter().enumerate() {
        let plan = *slice;
        let expected_batch = fresh["batches"][batch_index].clone();
        if resume_discarded
            && result["batches"][batch_index]["status"] == "failed"
            && result["batches"][batch_index]["draftDiscarded"] == true
        {
            reset_discarded_batch(&mut result, batch_index, &expected_batch);
            result["status"] = json!("inProgress");
            result["message"] = Value::Null;
            resume_started = true;
            save(journal, &result)?;
        } else if (resume_discarded || resume_pending)
            && result["batches"][batch_index]["status"] == "succeeded"
        {
            effects.resume_review(resumed_review(&result["batches"][batch_index], state)?);
            let verification = effects.verify()?;
            verify_completed(
                &result["batches"][batch_index],
                plan,
                expected_batch["batchBody"]
                    .as_str()
                    .expect("Derived batch body"),
                expected_batch["approve"] == true,
                None,
                &verification,
            )?;
            continue;
        }
        if (resume_discarded || resume_pending) && !resume_started {
            result["status"] = json!("inProgress");
            result["message"] = Value::Null;
            resume_started = true;
            save(journal, &result)?;
        }
        if batch_index > 0 && target["platform"] == "gitHub" {
            effects.wait_between_batches()?;
        }
        result["batches"][batch_index]["status"] = json!("inProgress");
        save(journal, &result)?;
        let batch = result["batches"][batch_index].clone();
        let operations = batch["operations"]
            .as_array()
            .expect("Batch operations are constructed");
        let verify_index = operations
            .iter()
            .position(|operation| operation["operation"] == "verifyFindings")
            .expect("Batch includes verification");
        let complete_index = operations.len() - 1;
        let body = expected_batch["batchBody"]
            .as_str()
            .expect("Batch body is constructed")
            .to_owned();
        let batch_approve = expected_batch["approve"] == true;
        let resume_existing = resume_pending && batch["reviewId"].is_string();
        let mut preserve_draft = false;
        let run = (|| -> Result<(), AppError> {
            if resume_existing {
                effects.resume_review(resumed_review(&result["batches"][batch_index], state)?);
                let completion_succeeded = result["batches"][batch_index]["operations"]
                    [complete_index]["outcome"]
                    == "succeeded";
                if completion_succeeded {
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
                        None,
                        &published,
                    )?;
                    reconcile_completed_batch(
                        &mut result,
                        batch_index,
                        complete_index,
                        verify_index,
                        &published,
                    );
                    save(journal, &result)?;
                    return Ok(());
                }
                let live = effects.review_state().inspect_err(|_error| {
                    preserve_draft = true;
                })?;
                if live["state"] != "PENDING" {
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
                        None,
                        &published,
                    )?;
                    reconcile_completed_batch(
                        &mut result,
                        batch_index,
                        complete_index,
                        verify_index,
                        &published,
                    );
                    save(journal, &result)?;
                    return Ok(());
                }
                for (index, entry) in plan.iter().enumerate() {
                    let operation_index = index + 1;
                    let outcome =
                        result["batches"][batch_index]["operations"][operation_index]["outcome"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                    if outcome == "succeeded" {
                        continue;
                    }
                    let kind = EffectKind::finding(entry.operation.as_str()).ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Validated publication plan contains an unknown operation",
                        )
                    })?;
                    let prior_comment_ids = result["batches"][batch_index]["operations"]
                        .as_array()
                        .expect("Batch operations are constructed")
                        .iter()
                        .take(operation_index)
                        .filter_map(|operation| {
                            (operation["outcome"] == "succeeded")
                                .then(|| operation["commentId"].as_str())
                                .flatten()
                                .map(str::to_owned)
                        })
                        .collect::<HashSet<_>>();
                    let reconcile_first = uncertain_finding(
                        &result["batches"][batch_index]["operations"][operation_index],
                        result.get("inFlight").filter(|intent| !intent.is_null()),
                        batch_index,
                        operation_index,
                    );
                    batch_effect(
                        journal,
                        &mut result,
                        batch_index,
                        Some(operation_index),
                        kind,
                        || {
                            add_with_recovery(
                                effects,
                                entry,
                                &prior_comment_ids,
                                clock,
                                &mut preserve_draft,
                                reconcile_first,
                                target["platform"] == "gitHub",
                            )
                        },
                    )?;
                }
            } else {
                let reconcile_start = resume_pending
                    && result["batches"][batch_index]["operations"][0]["outcome"] == "ambiguous";
                batch_effect(
                    journal,
                    &mut result,
                    batch_index,
                    Some(0),
                    EffectKind::StartReview,
                    || {
                        start_with_recovery(
                            effects,
                            state,
                            clock,
                            &mut preserve_draft,
                            reconcile_start,
                            target["platform"] == "gitHub",
                        )
                    },
                )?;
                for (index, entry) in plan.iter().enumerate() {
                    let kind = EffectKind::finding(entry.operation.as_str()).ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Validated publication plan contains an unknown operation",
                        )
                    })?;
                    let prior_comment_ids = result["batches"][batch_index]["operations"]
                        .as_array()
                        .expect("Batch operations are constructed")
                        .iter()
                        .take(index + 1)
                        .filter_map(|operation| {
                            (operation["outcome"] == "succeeded")
                                .then(|| operation["commentId"].as_str())
                                .flatten()
                                .map(str::to_owned)
                        })
                        .collect::<HashSet<_>>();
                    batch_effect(
                        journal,
                        &mut result,
                        batch_index,
                        Some(index + 1),
                        kind,
                        || {
                            add_with_recovery(
                                effects,
                                entry,
                                &prior_comment_ids,
                                clock,
                                &mut preserve_draft,
                                false,
                                target["platform"] == "gitHub",
                            )
                        },
                    )?;
                }
            }
            let verification = batch_effect(
                journal,
                &mut result,
                batch_index,
                Some(verify_index),
                EffectKind::VerifyFindings,
                || {
                    effects.verify_findings().inspect_err(|error| {
                        if !missing_github_draft_findings(error) {
                            preserve_draft = true;
                        }
                    })
                },
            )?;
            if let Err(error) =
                verify_comments(&result["batches"][batch_index], plan, &verification, false)
            {
                // Missing comments can mean GitHub already removed the draft, which cleanup
                // may discard safely. Any visible but changed draft may contain human edits.
                if verification["comments"]
                    .as_array()
                    .is_some_and(|comments| !comments.is_empty())
                {
                    preserve_draft = true;
                }
                result["batches"][batch_index]["operations"][verify_index]["outcome"] =
                    json!("failed");
                result["batches"][batch_index]["operations"][verify_index]["message"] =
                    json!(error.to_string());
                sync_legacy_batch_operations(&mut result, batch_index);
                save(journal, &result)?;
                return Err(error);
            }
            if target["platform"] == "gitHub" {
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
                if result["batches"][batch_index]["everAmbiguousSubmit"] == true {
                    reconcile_completed_batch(
                        &mut result,
                        batch_index,
                        complete_index,
                        verify_index,
                        &published,
                    );
                    save(journal, &result)?;
                }
            } else {
                let approval_index = if batch_approve {
                    let index = result["batches"][batch_index]["operations"]
                        .as_array()
                        .expect("Batch operations are constructed")
                        .len()
                        - 2;
                    let operation =
                        effect_batch_approve(journal, &mut result, batch_index, index, effects)?;
                    if operation["id"].as_str().is_none_or(str::is_empty) {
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
        if let Err(error) = run {
            if classification(&error) == ss_ai_runtime::ErrorKind::JournalFailure
                || !result["inFlight"].is_null()
            {
                return Err(error);
            }
            result["status"] = json!("failed");
            result["batches"][batch_index]["status"] = json!("failed");
            result["message"] = json!(error.to_string());
            save(journal, &result)?;
            let ambiguous = result["batches"][batch_index]["everAmbiguousSubmit"] == true;
            let completion =
                &result["batches"][batch_index]["operations"][complete_index]["outcome"];
            if target["platform"] == "gitHub"
                && result["batches"][batch_index]["reviewId"].is_string()
                && !preserve_draft
                && !ambiguous
                && completion != "ambiguous"
                && completion != "succeeded"
            {
                result["inFlight"] =
                    json!({"batchIndex":batch_index,"operation":"discard","index":null});
                save(journal, &result)?;
                match discard_with_recovery(effects, clock, target["platform"] == "gitHub") {
                    Ok(()) => {
                        result["batches"][batch_index]["draftDiscarded"] = json!(true);
                        result["draftDiscarded"] = json!(true);
                    }
                    Err(discard_error) => {
                        result["batches"][batch_index]["draftDiscardKind"] =
                            json!(classification(&discard_error));
                        result["batches"][batch_index]["draftDiscardMessage"] =
                            json!(discard_error.to_string());
                        result["draftDiscardKind"] = json!(classification(&discard_error));
                        result["draftDiscardMessage"] = json!(discard_error.to_string());
                    }
                }
                result["inFlight"] = Value::Null;
                sync_legacy_batch_operations(&mut result, batch_index);
                save(journal, &result)?;
            }
            return Err(error);
        }
        result["batches"][batch_index]["status"] = json!("succeeded");
        result["completedBatchCount"] = json!(batch_index + 1);
        save(journal, &result)?;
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
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, HashSet};
    use std::io;
    use std::rc::Rc;
    use std::time::Duration;

    use super::{
        Effects, JOURNAL_SCHEMA_VERSION, Journal, MAX_GITHUB_COMMENTS_PER_REVIEW, batch_record,
        check_prior_inner, check_prior_inner_with_recovery, execute_inner,
        sync_legacy_batch_operations,
    };
    use crate::classification;
    use crate::error::fail;
    use crate::final_review_github::{FindingReconciliation, StartReconciliation};
    use crate::target::Target;
    use crate::transport::Transport;
    use crate::{
        AnchorSide, Clock, Http, HttpResponse, Process, ProcessOutput, PublicationPlanItem,
        ResolvedAnchor,
    };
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
        reconcile_start_conflict: bool,
        reconcile_start_failure: Option<ss_ai_runtime::ErrorKind>,
        start_present_after: Option<usize>,
        start_reconciliations: Cell<usize>,
        reconcile_finding_failure: Option<ss_ai_runtime::ErrorKind>,
        finding_present_after: Option<usize>,
        finding_reconciliations: Cell<usize>,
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
            1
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
                snapshot["batches"][0]["operations"][3]["outcome"] == "succeeded"
                    && snapshot["batches"][0]["operations"][3]["receipt"]["reviewId"] == "review"
                    && snapshot["batches"][0]["everAmbiguousSubmit"] == true
            })
            .expect("Successful polled receipt must be persisted");
        assert!(receipt_save["inFlight"].is_null(), "{receipt_save}");

        let mut resumed_journal = Memory {
            record: Some(receipt_save.clone()),
            ..Memory::default()
        };
        let mut resumed = Provider::default();
        let resumed_result = execute_inner(
            &mut resumed_journal,
            &mut resumed,
            &target("gitHub"),
            &state,
            &plan,
            "summary",
            false,
            "2026-01-02T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            true,
        )
        .unwrap();
        assert_eq!(resumed_result["status"], "succeeded");
        assert_eq!(
            resumed
                .calls
                .iter()
                .filter(|call| call.as_str() == "complete")
                .count(),
            0
        );
        assert!(!resumed.calls.iter().any(|call| call == "discard"));
        assert!(resumed.calls.iter().any(|call| call == "verify"));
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
    fn cleanup_discard_retries_an_explicit_rate_limit() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure_on_call: Some(("discard", 1, ss_ai_runtime::ErrorKind::ExplicitRateLimited)),
            events: Rc::clone(&events),
            ..Provider::default()
        };
        provider.failure = Some(("add", ss_ai_runtime::ErrorKind::PermissionDenied));
        let error = execute_inner(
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
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::PermissionDenied
        );
        assert_eq!(
            provider
                .calls
                .iter()
                .filter(|call| call.as_str() == "discard")
                .count(),
            2
        );
        assert_eq!(journal.record.as_ref().unwrap()["draftDiscarded"], true);
        let events = provider.events.borrow();
        let wait = events
            .iter()
            .position(|event| event == "clock:wait-60")
            .unwrap();
        let retry = events
            .iter()
            .rposition(|event| event == "provider:discard")
            .unwrap();
        assert!(wait < retry);
    }

    #[test]
    fn failed_findings_readback_resumes_pending_publication() {
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let plan = plan();
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure_on_call: Some(("verify_findings", 1, ss_ai_runtime::ErrorKind::Service)),
            ..Provider::default()
        };
        let error = execute_inner(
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
        .unwrap_err();
        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
        assert_eq!(
            journal.record.as_ref().unwrap()["batches"][0]["operations"][2]["outcome"],
            "failed"
        );
        assert!(!provider.calls.iter().any(|call| call == "discard"));

        check_prior_inner_with_recovery(&mut journal, &target("gitHub"), false, true).unwrap();
        let resumed = execute_inner(
            &mut journal,
            &mut Provider::default(),
            &target("gitHub"),
            &state,
            &plan,
            "summary",
            false,
            "2026-01-02T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            true,
        )
        .unwrap();
        assert_eq!(resumed["status"], "succeeded");
    }

    #[test]
    fn failed_resumed_findings_readback_clears_stale_verification() {
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let plan = plan();
        let mut journal = Memory::default();
        run(&mut journal, &mut Provider::default(), "gitHub", false).unwrap();
        let record = journal.record.as_mut().unwrap();
        record["status"] = json!("inProgress");
        record["batches"][0]["status"] = json!("inProgress");
        record["batches"][0]["reviewUrl"] = Value::Null;
        record["reviewUrl"] = Value::Null;
        record["batches"][0]["verification"] = Value::Null;
        record["verification"] = Value::Null;
        record["batches"][0]["operations"][3]["outcome"] = json!("pending");
        record["batches"][0]["operations"][3]["receipt"] = Value::Null;
        record["batches"][0]["operations"][3]["message"] = Value::Null;
        record["inFlight"] = Value::Null;
        sync_legacy_batch_operations(record, 0);
        check_prior_inner_with_recovery(&mut journal, &target("gitHub"), false, true).unwrap();

        let mut provider = Provider {
            failure_on_call: Some(("verify_findings", 1, ss_ai_runtime::ErrorKind::Service)),
            pending_on_ambiguous_state: true,
            ..Provider::default()
        };
        let error = execute_inner(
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
            false,
            true,
        )
        .unwrap_err();
        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
        let record = journal.record.as_ref().unwrap();
        assert_eq!(record["batches"][0]["operations"][2]["outcome"], "failed");
        assert!(record["batches"][0]["operations"][2]["receipt"].is_null());
        assert!(record["batches"][0]["preCompletionVerification"].is_null());
        assert!(record["batches"][0]["verification"].is_null());
        assert!(record["verification"].is_null());
        assert!(!provider.calls.iter().any(|call| call == "discard"));
        check_prior_inner_with_recovery(&mut journal, &target("gitHub"), false, true).unwrap();
    }

    #[test]
    fn failed_resumed_review_state_read_preserves_draft() {
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let plan = plan();
        let mut journal = Memory::default();
        run(&mut journal, &mut Provider::default(), "gitHub", false).unwrap();
        let record = journal.record.as_mut().unwrap();
        record["status"] = json!("inProgress");
        record["batches"][0]["status"] = json!("inProgress");
        record["batches"][0]["reviewUrl"] = Value::Null;
        record["reviewUrl"] = Value::Null;
        record["batches"][0]["verification"] = Value::Null;
        record["verification"] = Value::Null;
        record["batches"][0]["operations"][3]["outcome"] = json!("pending");
        record["batches"][0]["operations"][3]["receipt"] = Value::Null;
        record["inFlight"] = Value::Null;
        sync_legacy_batch_operations(record, 0);

        let mut provider = Provider {
            review_state_failure: Some(ss_ai_runtime::ErrorKind::Service),
            ..Provider::default()
        };
        let error = execute_inner(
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
            false,
            true,
        )
        .unwrap_err();
        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
        assert!(
            !provider.calls.iter().any(|call| call == "discard"),
            "{:?}",
            provider.calls
        );
    }

    #[test]
    fn uncertain_write_reconciliation_failures_remain_ambiguous() {
        for (operation, read_kind) in [
            ("start", ss_ai_runtime::ErrorKind::ExplicitRateLimited),
            ("add", ss_ai_runtime::ErrorKind::Authentication),
        ] {
            let mut journal = Memory::default();
            let mut provider = Provider {
                failure: Some((operation, ss_ai_runtime::ErrorKind::AmbiguousWrite)),
                reconcile_start_failure: (operation == "start").then_some(read_kind),
                reconcile_finding_failure: (operation == "add").then_some(read_kind),
                ..Provider::default()
            };
            let error = execute_inner(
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
                &ImmediateClock,
                "digest",
                false,
                false,
            )
            .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "{operation}"
            );
            let index = if operation == "start" { 0 } else { 1 };
            assert_eq!(
                journal.record.as_ref().unwrap()["batches"][0]["operations"][index]["outcome"],
                "ambiguous",
                "{operation}"
            );
            assert!(error.to_string().contains("reconciliation read failed"));
        }
    }

    #[test]
    fn resumed_start_ambiguity_waits_before_post_cooldown_reconciliation() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut provider = Provider {
            start_present_after: Some(2),
            events: Rc::clone(&events),
            ..Provider::default()
        };
        let mut preserve_draft = false;
        let receipt = super::start_with_recovery(
            &mut provider,
            &json!({"pullRequestNodeId":"pr","identity":"reviewer","sourceCommit":"head"}),
            &RecordingClock {
                events: Rc::clone(&events),
            },
            &mut preserve_draft,
            true,
            true,
        )
        .unwrap();
        assert_eq!(receipt["reviewId"], "review");
        assert!(!provider.calls.iter().any(|call| call == "start"));
        assert!(events.borrow().iter().any(|event| event == "clock:wait-60"));
        assert_eq!(provider.start_reconciliations.get(), 2);
    }

    #[test]
    fn resumed_finding_in_flight_waits_before_post_cooldown_reconciliation() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut provider = Provider {
            finding_present_after: Some(2),
            events: Rc::clone(&events),
            ..Provider::default()
        };
        let mut preserve_draft = false;
        let operation = plan().into_iter().next().unwrap();
        let receipt = super::add_with_recovery(
            &mut provider,
            &operation,
            &HashSet::new(),
            &RecordingClock {
                events: Rc::clone(&events),
            },
            &mut preserve_draft,
            true,
            true,
        )
        .unwrap();
        assert_eq!(receipt["commentId"], "comment");
        assert!(!provider.calls.iter().any(|call| call == "add"));
        assert!(events.borrow().iter().any(|event| event == "clock:wait-60"));
    }

    #[test]
    fn ambiguous_start_conflict_preserves_the_draft_without_discarding() {
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure: Some(("start", ss_ai_runtime::ErrorKind::AmbiguousWrite)),
            reconcile_start_conflict: true,
            ..Provider::default()
        };
        let error = execute_inner(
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
            &ImmediateClock,
            "digest",
            false,
            false,
        )
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert!(
            !provider.calls.iter().any(|call| call == "discard"),
            "{:?}",
            provider.calls
        );
    }

    #[test]
    fn resumed_pending_finding_with_matching_in_flight_uses_cooldown() {
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let mut journal = Memory::default();
        let mut provider = Provider {
            pending_on_ambiguous_state: true,
            ..Provider::default()
        };
        execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &state,
            &plan(),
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
        let record = journal.record.as_mut().unwrap();
        record["status"] = json!("inProgress");
        record["batches"][0]["status"] = json!("inProgress");
        record["batches"][0]["operations"][1]["outcome"] = json!("pending");
        record["batches"][0]["operations"][1]["receipt"] = Value::Null;
        record["batches"][0]["operations"][1]["threadId"] = Value::Null;
        record["batches"][0]["operations"][1]["commentId"] = Value::Null;
        record["batches"][0]["operations"][2]["outcome"] = json!("pending");
        record["batches"][0]["operations"][3]["outcome"] = json!("pending");
        record["inFlight"] = json!({"batchIndex":0,"operation":"newLineThread","index":1});
        let events = Rc::new(RefCell::new(Vec::new()));
        provider.calls.clear();
        provider.events = Rc::clone(&events);
        provider.finding_present_after = Some(2);
        execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &state,
            &plan(),
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &RecordingClock { events },
            "digest",
            false,
            true,
        )
        .unwrap();
        assert!(!provider.calls.iter().any(|call| call == "add"));
        assert!(
            provider
                .events
                .borrow()
                .iter()
                .any(|event| event == "clock:wait-60")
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
            1
        );
    }

    #[test]
    fn azure_ambiguous_finding_preserves_its_original_error() {
        let mut provider = Provider {
            failure: Some(("add", ss_ai_runtime::ErrorKind::AmbiguousWrite)),
            ..Provider::default()
        };
        let mut preserve_draft = false;
        let error = super::add_with_recovery(
            &mut provider,
            &plan().into_iter().next().unwrap(),
            &HashSet::new(),
            &ImmediateClock,
            &mut preserve_draft,
            false,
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
    fn delayed_start_visibility_is_adopted_before_retrying_the_mutation() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure: Some(("start", ss_ai_runtime::ErrorKind::AmbiguousWrite)),
            start_present_after: Some(2),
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
        assert_eq!(
            provider
                .calls
                .iter()
                .filter(|call| call.as_str() == "start")
                .count(),
            1
        );
        assert!(
            provider
                .events
                .borrow()
                .iter()
                .any(|event| event == "clock:wait-60")
        );
        assert!(!provider.calls.iter().any(|call| call == "discard"));
    }

    #[test]
    fn delayed_finding_visibility_is_adopted_before_retrying_the_mutation() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure: Some(("add", ss_ai_runtime::ErrorKind::AmbiguousWrite)),
            finding_present_after: Some(2),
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
        assert_eq!(
            provider
                .calls
                .iter()
                .filter(|call| call.as_str() == "add")
                .count(),
            1
        );
        assert!(
            provider
                .events
                .borrow()
                .iter()
                .any(|event| event == "clock:wait-60")
        );
        assert!(!provider.calls.iter().any(|call| call == "discard"));
    }

    #[test]
    fn externally_modified_recovered_prefix_is_preserved_without_discard() {
        let plan = [
            PublicationPlanItem::new_thread(
                "f1",
                "finding",
                ResolvedAnchor::line(
                    "src/file",
                    std::num::NonZeroU32::new(7).unwrap(),
                    std::num::NonZeroU32::new(7).unwrap(),
                    AnchorSide::Right,
                ),
            ),
            PublicationPlanItem::new_thread(
                "f2",
                "finding",
                ResolvedAnchor::line(
                    "src/file",
                    std::num::NonZeroU32::new(7).unwrap(),
                    std::num::NonZeroU32::new(7).unwrap(),
                    AnchorSide::Right,
                ),
            ),
        ];
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let mut journal = Memory::default();
        let mut provider = Provider {
            two_findings: true,
            ..Provider::default()
        };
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
        let record = journal.record.as_mut().unwrap();
        record["status"] = json!("failed");
        record["batches"][0]["status"] = json!("failed");
        record["batches"][0]["operations"][2]["outcome"] = json!("ambiguous");
        record["batches"][0]["operations"][2]["receipt"] = Value::Null;
        record["batches"][0]["operations"][2]["threadId"] = Value::Null;
        record["batches"][0]["operations"][2]["commentId"] = Value::Null;
        record["batches"][0]["operations"][3]["outcome"] = json!("pending");
        record["batches"][0]["operations"][4]["outcome"] = json!("pending");
        record["batches"][0]["operations"][4]["receipt"] = Value::Null;
        record["batches"][0]["reviewUrl"] = Value::Null;
        record["reviewUrl"] = Value::Null;
        record["inFlight"] = Value::Null;
        provider.calls.clear();
        provider.bad_pre = true;
        provider.approved = false;
        provider.pending_on_ambiguous_state = true;
        provider.calls.clear();
        provider.resume_review(
            super::resumed_review(&journal.record.as_ref().unwrap()["batches"][0], &state).unwrap(),
        );
        let prefix = provider.verify_findings().unwrap();
        super::verify_recovered_prefix(
            &journal.record.as_ref().unwrap()["batches"][0],
            &plan,
            &prefix,
        )
        .unwrap_err();
        provider.calls.clear();
        let error = execute_inner(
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
            true,
        )
        .unwrap_err();
        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
        assert!(
            !provider.calls.iter().any(|call| call == "discard"),
            "{:?}",
            provider.calls
        );
    }

    #[test]
    fn in_process_reconciliation_preserves_an_edited_earlier_comment() {
        let mut first = plan().into_iter().next().unwrap();
        first.finding_id = "f1".to_owned();
        let mut second = plan().into_iter().next().unwrap();
        second.finding_id = "f2".to_owned();
        let plan = [first, second];
        let mut journal = Memory::default();
        let mut provider = Provider {
            two_findings: true,
            failure_on_call: Some(("add", 2, ss_ai_runtime::ErrorKind::AmbiguousWrite)),
            finding_present_after: Some(2),
            bad_pre_first_only: true,
            ..Provider::default()
        };
        let error = execute_inner(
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
        .unwrap_err();
        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
        assert!(
            !provider.calls.iter().any(|call| call == "discard"),
            "{:?}",
            provider.calls
        );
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
        fn discard(&mut self) -> Result<(), AppError> {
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
        fn reconcile_ambiguous_start(&mut self) -> Result<StartReconciliation, AppError> {
            let calls = self.start_reconciliations.get().saturating_add(1);
            self.start_reconciliations.set(calls);
            if let Some(kind) = self.reconcile_start_failure.take() {
                return Err(fail(kind, "Start reconciliation read failed"));
            }
            if self.reconcile_start_conflict {
                Ok(StartReconciliation::Conflict(
                    "scripted unrelated draft".to_owned(),
                ))
            } else if self
                .start_present_after
                .is_some_and(|visible_after| calls >= visible_after)
            {
                Ok(StartReconciliation::PresentEmpty {
                    review_id: "review".to_owned(),
                })
            } else {
                Ok(StartReconciliation::Absent)
            }
        }
        fn reconcile_ambiguous_finding(
            &mut self,
            _: &HashSet<String>,
            _: &PublicationPlanItem,
        ) -> Result<FindingReconciliation, AppError> {
            let calls = self.finding_reconciliations.get().saturating_add(1);
            self.finding_reconciliations.set(calls);
            if let Some(kind) = self.reconcile_finding_failure.take() {
                return Err(fail(kind, "Finding reconciliation read failed"));
            }
            if self
                .finding_present_after
                .is_some_and(|visible_after| calls >= visible_after)
            {
                Ok(FindingReconciliation::Present {
                    thread_id: if self.two_findings {
                        "thread2"
                    } else {
                        "thread"
                    }
                    .to_owned(),
                    comment_id: if self.two_findings {
                        "comment2"
                    } else {
                        "comment"
                    }
                    .to_owned(),
                })
            } else {
                Ok(FindingReconciliation::Absent)
            }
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

        fn discard(&mut self) -> Result<(), AppError> {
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
            provider.reopen_calls.clear();

            check_prior_inner_with_recovery(&mut journal, &target("gitHub"), false, true).unwrap();
            let result = execute_inner(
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
                false,
                true,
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
    fn recovery_rejects_changed_operation_templates_before_provider_effects() {
        let plan = [
            PublicationPlanItem::reply("f1", "finding-1", "thread-1", "comment-1", true),
            PublicationPlanItem::reply("f2", "finding-2", "thread-2", "comment-2", true),
            PublicationPlanItem::reply("f3", "finding-3", "thread-3", "comment-3", true),
        ];
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let expected_batches =
            super::derived_batch_records(&target("gitHub"), &state, &plan, "summary", false);
        let expected_follow_ups = super::derived_follow_up_operations(&plan);

        let mut missing_operation = expected_batches.clone();
        missing_operation[0]["operations"]
            .as_array_mut()
            .unwrap()
            .remove(2);
        let mut tampered_operation = expected_batches.clone();
        tampered_operation[0]["operations"][1]["findingId"] = json!("changed");
        let mut shortened_follow_ups = expected_follow_ups.clone();
        shortened_follow_ups.pop();
        for (batches, follow_ups) in [
            (missing_operation, expected_follow_ups.clone()),
            (tampered_operation, expected_follow_ups),
            (expected_batches, shortened_follow_ups),
        ] {
            let mut journal = Memory {
                record: Some(json!({
                    "publicationIntentDigest":"digest",
                    "reviewedSourceCommit":"s",
                    "reviewedMergeBaseCommit":"b",
                    "batchCount":1,
                    "batches":batches,
                    "followUpOperations":follow_ups
                })),
                ..Memory::default()
            };
            let mut provider = Provider::default();

            let error = execute_inner(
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
                true,
            )
            .unwrap_err();

            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::InvalidState
            );
            assert!(provider.calls.is_empty());
            assert_eq!(journal.writes, 0);
        }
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
    fn interrupted_submit_restores_sticky_ambiguity() {
        let plan = plan();
        let batch = batch_record(0, 1, &plan, "summary", false, false);
        let mut record = json!({
            "batches": [batch],
            "inFlight": {"batchIndex": 0, "operation": "completeReview", "index": 3}
        });
        super::restore_submit_ambiguity(&mut record);
        assert_eq!(record["batches"][0]["everAmbiguousSubmit"], true);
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
    fn resumed_interrupted_submit_never_discards_after_a_refusal() {
        let mut initial = Memory::default();
        let mut initial_provider = Provider {
            failure: Some(("complete", ss_ai_runtime::ErrorKind::PermissionDenied)),
            ..Provider::default()
        };
        _ = run(&mut initial, &mut initial_provider, "gitHub", false).unwrap_err();
        let mut crashed = initial.record.unwrap();
        crashed["status"] = json!("inProgress");
        crashed["inFlight"] = json!({"batchIndex":0,"operation":"completeReview","index":3});
        crashed["batches"][0]["status"] = json!("inProgress");
        crashed["batches"][0]["draftDiscarded"] = json!(false);
        crashed["batches"][0]["draftDiscardKind"] = Value::Null;
        crashed["batches"][0]["draftDiscardMessage"] = Value::Null;
        crashed["batches"][0]["everAmbiguousSubmit"] = json!(false);
        crashed["batches"][0]["operations"][3]["outcome"] = json!("ambiguous");
        crashed["draftDiscarded"] = json!(false);
        crashed["draftDiscardKind"] = Value::Null;
        crashed["draftDiscardMessage"] = Value::Null;
        sync_legacy_batch_operations(&mut crashed, 0);

        let mut resumed = Memory {
            record: Some(crashed),
            ..Memory::default()
        };
        let mut provider = Provider {
            failure: Some(("complete", ss_ai_runtime::ErrorKind::PermissionDenied)),
            pending_on_ambiguous_state: true,
            ..Provider::default()
        };
        _ = execute_inner(
            &mut resumed,
            &mut provider,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan(),
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            true,
        )
        .unwrap_err();
        assert!(!provider.calls.iter().any(|call| call == "discard"));
        assert_eq!(
            resumed.record.as_ref().unwrap()["batches"][0]["everAmbiguousSubmit"],
            true,
            "{}",
            resumed.record.as_ref().unwrap()
        );
    }

    #[test]
    fn reconciled_completion_synchronizes_flattened_operation() {
        let mut journal = Memory::default();
        let mut original = Provider::default();
        _ = execute_inner(
            &mut journal,
            &mut original,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan(),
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
        let record = journal.record.as_mut().unwrap();
        record["status"] = json!("failed");
        record["batches"][0]["status"] = json!("inProgress");
        record["batches"][0]["operations"][3]["outcome"] = json!("ambiguous");
        record["batches"][0]["everAmbiguousSubmit"] = json!(true);
        record["batches"][0]["verification"] = Value::Null;
        record["verification"] = Value::Null;
        record["inFlight"] = Value::Null;
        record["batches"][0]["operations"][3]["receipt"] = Value::Null;
        sync_legacy_batch_operations(record, 0);
        let mut resumed = Provider::default();
        _ = execute_inner(
            &mut journal,
            &mut resumed,
            &target("gitHub"),
            &json!({"sourceCommit":"s","mergeBaseCommit":"b",
                "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"}),
            &plan(),
            "summary",
            false,
            "2026-01-02T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            true,
        )
        .unwrap();
        let record = journal.record.as_ref().unwrap();
        assert_eq!(
            record["operations"][3],
            record["batches"][0]["operations"][3]
        );
        assert_eq!(record["operations"][3]["outcome"], "succeeded");
    }

    #[test]
    fn discarded_resume_reset_clears_terminal_and_discard_state() {
        let plan = plan();
        let expected = batch_record(0, 1, &plan, "summary", false, false);
        let mut stale = expected.clone();
        stale["status"] = json!("failed");
        stale["draftDiscarded"] = json!(true);
        let mut record = json!({
            "status": "failed",
            "message": "old failure",
            "draftDiscarded": true,
            "draftDiscardKind": null,
            "draftDiscardMessage": null,
            "preCompletionVerification": {"old": true},
            "verification": {"old": true},
            "reviewId": "old-review",
            "reviewUrl": "old-url",
            "batches": [stale],
            "operations": expected["operations"].clone()
        });
        super::reset_discarded_batch(&mut record, 0, &expected);
        assert_eq!(record["status"], "inProgress");
        assert_eq!(record["draftDiscarded"], false);
        assert!(record["draftDiscardKind"].is_null());
        assert_eq!(record["batches"][0], expected);
        assert!(record["reviewId"].is_null());
    }

    #[test]
    fn failed_prior_batch_verification_does_not_mutate_resume_journal() {
        let expanded = (0..=MAX_GITHUB_COMMENTS_PER_REVIEW)
            .map(|index| {
                PublicationPlanItem::new_thread(
                    format!("F{index}"),
                    "finding",
                    ResolvedAnchor::file("src/file", false, None),
                )
            })
            .collect::<Vec<_>>();
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let expected =
            super::derived_batch_records(&target("gitHub"), &state, &expanded, "summary", false);
        let mut prior = expected[0].clone();
        prior["platform"] = json!("gitHub");
        prior["status"] = json!("succeeded");
        prior["reviewId"] = json!("review");
        prior["reviewUrl"] = json!("url");
        for operation in prior["operations"].as_array_mut().unwrap() {
            operation["outcome"] = json!("succeeded");
        }
        prior["operations"][0]["receipt"] = json!({"reviewId":"review","state":"PENDING"});
        prior["operations"][1]["receipt"] = json!({"threadId":"thread","commentId":"comment"});
        prior["operations"][1]["threadId"] = json!("thread");
        prior["operations"][1]["commentId"] = json!("comment");
        prior["operations"][2]["receipt"] = json!({
            "reviewId":"review","state":"PENDING","isPublished":false,"comments":[]
        });
        prior["operations"][3]["receipt"] = json!({"reviewId":"review","url":"url"});
        prior["preCompletionVerification"] = json!({
            "reviewId":"review","state":"PENDING","isPublished":false,"comments":[]
        });
        prior["verification"] = json!({
            "reviewId":"review","state":"COMMENTED","isPublished":true,
            "body":"summary","comments":[]
        });
        let mut failed = expected[1].clone();
        failed["status"] = json!("failed");
        failed["draftDiscarded"] = json!(true);
        let record = json!({
            "schemaVersion":4,"platform":"gitHub","target":target("gitHub"),
            "status":"failed","publicationIntentDigest":"digest",
            "sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b",
            "batchCount":2,"completedBatchCount":1,
            "batches":[prior,failed],
            "followUpOperations":[],
            "draftDiscarded":true,"draftDiscardKind":null,"draftDiscardMessage":null,
            "reviewId":"review","reviewUrl":"url",
            "preCompletionVerification":null,"verification":null,
            "inFlight":null
        });
        let original = record.clone();
        let mut journal = Memory {
            record: Some(record),
            ..Memory::default()
        };
        let mut provider = Provider {
            failure: Some(("verify", ss_ai_runtime::ErrorKind::Service)),
            ..Provider::default()
        };
        _ = execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &state,
            &expanded,
            "summary",
            false,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            true,
            false,
        )
        .unwrap_err();
        assert_eq!(journal.record.unwrap(), original);
    }

    #[test]
    fn pending_recovery_rejects_partially_staged_findings() {
        let first = plan().into_iter().next().unwrap();
        let plan = vec![
            first,
            PublicationPlanItem::new_thread(
                "f2",
                "finding2",
                ResolvedAnchor::file("src/file2", false, None),
            ),
        ];
        let mut batch = batch_record(0, 1, &plan, "summary", false, false);
        batch["platform"] = json!("gitHub");
        batch["status"] = json!("inProgress");
        batch["reviewId"] = json!("review");
        batch["operations"][0]["outcome"] = json!("succeeded");
        batch["operations"][1]["outcome"] = json!("succeeded");
        batch["operations"][2]["outcome"] = json!("pending");
        let record = json!({
            "platform": "gitHub",
            "status": "inProgress",
            "batches": [batch],
            "followUpOperations": []
        });
        assert!(!super::recoverable_pending_publication(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&Value::Null),
        ));
    }

    #[test]
    fn pending_recovery_accepts_clean_partial_and_one_ambiguous_finding_prefix() {
        let plan = (0..3)
            .map(|index| {
                PublicationPlanItem::new_thread(
                    format!("f{index}"),
                    format!("finding-{index}"),
                    ResolvedAnchor::file(format!("src/file-{index}"), false, None),
                )
            })
            .collect::<Vec<_>>();
        let mut batch = batch_record(0, 1, &plan, "summary", false, false);
        batch["platform"] = json!("gitHub");
        batch["status"] = json!("inProgress");
        batch["reviewId"] = json!("review");
        batch["operations"][0]["outcome"] = json!("succeeded");
        batch["operations"][0]["receipt"] =
            json!({"reviewId":"review","state":"PENDING","published":[]});
        batch["operations"][1]["outcome"] = json!("succeeded");
        batch["operations"][1]["threadId"] = json!("thread-0");
        batch["operations"][1]["commentId"] = json!("comment-0");
        batch["operations"][1]["receipt"] = json!({"threadId":"thread-0","commentId":"comment-0"});
        batch["operations"][2]["outcome"] = json!("ambiguous");
        let record = json!({
            "platform":"gitHub",
            "status":"inProgress",
            "batches":[batch],
            "followUpOperations":[]
        });
        assert!(super::recoverable_pending_publication(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&Value::Null),
        ));
    }

    #[test]
    fn verification_boundary_accepts_null_readback_and_sticky_submit_ambiguity() {
        let plan = plan();
        let mut batch = batch_record(0, 1, &plan, "summary", false, false);
        batch["status"] = json!("failed");
        batch["reviewId"] = json!("review");
        batch["reviewUrl"] = json!("url");
        batch["everAmbiguousSubmit"] = json!(true);
        batch["operations"][0]["outcome"] = json!("succeeded");
        batch["operations"][0]["receipt"] = json!({"reviewId":"review","state":"PENDING"});
        batch["operations"][1]["outcome"] = json!("succeeded");
        batch["operations"][1]["threadId"] = json!("thread");
        batch["operations"][1]["commentId"] = json!("comment");
        batch["operations"][1]["receipt"] = json!({"threadId":"thread","commentId":"comment"});
        batch["operations"][2]["outcome"] = json!("succeeded");
        batch["operations"][2]["receipt"] = json!({"reviewId":"review","state":"PENDING"});
        batch["preCompletionVerification"] = json!({"reviewId":"review","state":"PENDING"});
        batch["operations"][3]["outcome"] = json!("succeeded");
        batch["operations"][3]["receipt"] =
            json!({"reviewId":"review","state":"COMMENTED","url":"url"});
        let record = json!({"platform":"gitHub","status":"failed","batches":[batch],
            "followUpOperations":[]});
        assert!(super::recoverable_pending_publication(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&Value::Null),
        ));
    }

    #[test]
    fn submit_polling_accepts_only_null_index_or_exact_dispatch_index() {
        let plan = plan();
        let mut batch = batch_record(0, 1, &plan, "summary", false, false);
        batch["status"] = json!("inProgress");
        batch["reviewId"] = json!("review");
        batch["operations"][0]["outcome"] = json!("succeeded");
        batch["operations"][0]["receipt"] = json!({"reviewId":"review","state":"PENDING"});
        batch["operations"][1]["outcome"] = json!("succeeded");
        batch["operations"][1]["threadId"] = json!("thread");
        batch["operations"][1]["commentId"] = json!("comment");
        batch["operations"][1]["receipt"] = json!({"threadId":"thread","commentId":"comment"});
        batch["operations"][2]["outcome"] = json!("succeeded");
        batch["operations"][2]["receipt"] = json!({"reviewId":"review","state":"PENDING"});
        batch["preCompletionVerification"] = json!({"reviewId":"review","state":"PENDING"});
        batch["operations"][3]["outcome"] = json!("ambiguous");
        batch["everAmbiguousSubmit"] = json!(true);
        let record = json!({"platform":"gitHub","status":"inProgress","batches":[batch],
            "followUpOperations":[]});
        for (intent, expected) in [
            (
                json!({"batchIndex":0,"operation":"completeReview","index":null}),
                true,
            ),
            (
                json!({"batchIndex":0,"operation":"completeReview","index":3}),
                true,
            ),
            (
                json!({"batchIndex":0,"operation":"completeReview","index":2}),
                false,
            ),
        ] {
            assert_eq!(
                super::recoverable_pending_publication(
                    &record,
                    record["batches"].as_array().unwrap(),
                    Some(&intent),
                ),
                expected,
                "{intent}"
            );
        }
    }

    #[test]
    fn clean_pre_start_batch_accepts_null_verification_evidence() {
        let mut batch = batch_record(0, 1, &plan(), "summary", false, false);
        batch["status"] = json!("inProgress");
        let record = json!({"platform":"gitHub","status":"inProgress","batches":[batch],
            "followUpOperations":[]});
        assert!(super::recoverable_pending_publication(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&json!({"batchIndex":0,"operation":"startReview","index":0})),
        ));
    }

    #[test]
    fn pending_recovery_accepts_an_ambiguous_start_before_any_findings() {
        let mut batch = batch_record(0, 1, &plan(), "summary", false, false);
        batch["status"] = json!("failed");
        batch["operations"][0]["outcome"] = json!("ambiguous");
        let record = json!({
            "platform":"gitHub",
            "status":"failed",
            "batches":[batch],
            "followUpOperations":[]
        });
        assert!(super::recoverable_pending_publication(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&Value::Null),
        ));
    }

    #[test]
    fn pending_recovery_rejects_staging_verification_evidence() {
        let plan = plan();
        for ambiguous_start in [true, false] {
            for field in ["reviewUrl", "preCompletionVerification", "verification"] {
                let mut batch = batch_record(0, 1, &plan, "summary", false, false);
                batch["status"] = json!("inProgress");
                if ambiguous_start {
                    batch["operations"][0]["outcome"] = json!("ambiguous");
                } else {
                    batch["reviewId"] = json!("review");
                    batch["operations"][0]["outcome"] = json!("succeeded");
                    batch["operations"][0]["receipt"] =
                        json!({"reviewId":"review","state":"PENDING"});
                }
                batch[field] = json!({"contradictory":true});
                let record = json!({
                    "platform":"gitHub",
                    "status":"inProgress",
                    "batches":[batch],
                    "followUpOperations":[]
                });
                assert!(
                    !super::recoverable_pending_publication(
                        &record,
                        record["batches"].as_array().unwrap(),
                        Some(&Value::Null),
                    ),
                    "ambiguous_start={ambiguous_start} field={field}"
                );
            }
        }
    }

    #[test]
    fn pending_recovery_rejects_all_succeeded_fallback_evidence() {
        let plan = plan();
        for (field, evidence) in [
            ("reviewUrl", json!("url")),
            ("preCompletionVerification", json!({"state":"PENDING"})),
            ("verification", json!({"state":"PENDING"})),
        ] {
            let mut batch = batch_record(0, 1, &plan, "summary", false, false);
            batch["status"] = json!("inProgress");
            batch["reviewId"] = json!("review");
            batch["operations"][0]["outcome"] = json!("succeeded");
            batch["operations"][0]["receipt"] = json!({"reviewId":"review","state":"PENDING"});
            batch["operations"][1]["outcome"] = json!("succeeded");
            batch["operations"][1]["threadId"] = json!("thread");
            batch["operations"][1]["commentId"] = json!("comment");
            batch["operations"][1]["receipt"] = json!({"threadId":"thread","commentId":"comment"});
            batch[field] = evidence;
            let record = json!({
                "platform":"gitHub",
                "status":"inProgress",
                "batches":[batch],
                "followUpOperations":[]
            });
            assert!(!super::recoverable_pending_publication(
                &record,
                record["batches"].as_array().unwrap(),
                Some(&json!({"batchIndex":0,"operation":"verifyFindings","index":2})),
            ));
        }
    }

    #[test]
    fn pending_recovery_rejects_zero_finding_fallback_evidence() {
        for (field, evidence) in [
            ("preCompletionVerification", json!({"state":"PENDING"})),
            ("verification", json!({"state":"PENDING"})),
        ] {
            let mut batch = batch_record(0, 1, &[], "summary", false, false);
            batch["status"] = json!("inProgress");
            batch["reviewId"] = json!("review");
            batch["operations"][0]["outcome"] = json!("succeeded");
            batch["operations"][0]["receipt"] = json!({"reviewId":"review","state":"PENDING"});
            batch[field] = evidence;
            let record = json!({
                "platform":"gitHub",
                "status":"inProgress",
                "batches":[batch],
                "followUpOperations":[]
            });
            assert!(!super::recoverable_pending_publication(
                &record,
                record["batches"].as_array().unwrap(),
                Some(&json!({"batchIndex":0,"operation":"startReview","index":0})),
            ));
        }
    }

    #[test]
    fn pending_recovery_rejects_an_in_flight_tuple_for_another_finding() {
        let plan = [
            PublicationPlanItem::new_thread(
                "f1",
                "finding",
                ResolvedAnchor::file("src/a", false, None),
            ),
            PublicationPlanItem::new_thread(
                "f2",
                "finding",
                ResolvedAnchor::file("src/b", false, None),
            ),
        ];
        let mut batch = batch_record(0, 1, &plan, "summary", false, false);
        batch["status"] = json!("inProgress");
        batch["reviewId"] = json!("review");
        batch["operations"][0]["outcome"] = json!("succeeded");
        batch["operations"][0]["receipt"] = json!({"reviewId":"review","state":"PENDING"});
        batch["operations"][1]["outcome"] = json!("ambiguous");
        let record = json!({
            "platform":"gitHub",
            "status":"inProgress",
            "batches":[batch],
            "followUpOperations":[]
        });
        let wrong = json!({"batchIndex":0,"operation":"newFileThread","index":2});
        assert!(!super::recoverable_pending_publication(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&wrong),
        ));
    }

    #[test]
    fn pending_recovery_rejects_contradictory_pending_batch_operations() {
        let plan = [PublicationPlanItem::new_thread(
            "finding",
            "finding",
            ResolvedAnchor::file("src/file", false, None),
        )];
        for (operation_index, field) in [
            (0, "receipt"),
            (0, "message"),
            (1, "receipt"),
            (1, "message"),
        ] {
            let mut batch = batch_record(0, 1, &plan, "summary", false, false);
            batch["operations"][operation_index][field] = match field {
                "receipt" => json!({"reviewId":"review","state":"PENDING"}),
                "message" => json!("unexpected failure"),
                _ => unreachable!("Test selects a supported contradictory field"),
            };
            let record = json!({
                "platform": "gitHub",
                "status": "inProgress",
                "batches": [batch],
                "followUpOperations": []
            });
            assert!(
                !super::recoverable_pending_publication(
                    &record,
                    record["batches"].as_array().unwrap(),
                    Some(&Value::Null),
                ),
                "operation {operation_index}, {field}"
            );
        }
    }

    #[test]
    fn pending_recovery_rejects_a_thread_identifier_on_an_untouched_new_thread() {
        let plan = [PublicationPlanItem::new_thread(
            "finding",
            "finding",
            ResolvedAnchor::file("src/file", false, None),
        )];
        let mut batch = batch_record(0, 1, &plan, "summary", false, false);
        batch["platform"] = json!("gitHub");
        batch["operations"][1]["threadId"] = json!("unexpected-thread");
        let record = json!({
            "platform": "gitHub",
            "status": "inProgress",
            "batches": [batch],
            "followUpOperations": []
        });

        assert!(!super::recoverable_pending_publication(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&Value::Null),
        ));
    }

    #[test]
    fn pending_recovery_requires_null_reply_and_reopen_thread_identifiers() {
        let plan = [PublicationPlanItem::reply(
            "reply",
            "finding",
            "planned-thread",
            "comment",
            true,
        )];
        let mut batch = batch_record(0, 1, &plan, "summary", false, false);
        batch["platform"] = json!("gitHub");
        let follow_up = super::derived_follow_up_operations(&plan);
        let record = json!({
            "platform": "gitHub",
            "status": "inProgress",
            "batches": [batch],
            "followUpOperations": follow_up
        });
        assert!(super::recoverable_pending_publication(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&Value::Null),
        ));

        for (batch_operation, follow_up_operation) in [(true, false), (false, true)] {
            let mut conflicting = record.clone();
            if batch_operation {
                conflicting["batches"][0]["operations"][1]["threadId"] =
                    json!("conflicting-thread");
            }
            if follow_up_operation {
                conflicting["followUpOperations"][0]["threadId"] = json!("conflicting-thread");
            }

            assert!(!super::recoverable_pending_publication(
                &conflicting,
                conflicting["batches"].as_array().unwrap(),
                Some(&Value::Null),
            ));
        }
    }

    #[test]
    fn pending_recovery_rejects_pending_completion_operations_with_evidence() {
        let batch_template = batch_record(0, 1, &[], "summary", false, false);
        for operation_name in ["verifyFindings", "completeReview"] {
            for (field, value) in [
                ("receipt", json!({"reviewId":"review","state":"PENDING"})),
                ("message", json!("unexpected failure")),
            ] {
                let mut batch = batch_template.clone();
                let operation = batch["operations"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|operation| operation["operation"] == operation_name)
                    .unwrap();
                operation[field] = value;
                let record = json!({
                    "platform": "gitHub",
                    "status": "inProgress",
                    "batches": [batch],
                    "followUpOperations": []
                });
                assert!(
                    !super::recoverable_pending_publication(
                        &record,
                        record["batches"].as_array().unwrap(),
                        Some(&Value::Null),
                    ),
                    "{operation_name}, {field}"
                );
            }
        }
    }

    #[test]
    fn pending_recovery_accepts_staged_approval_only_batch() {
        let mut batch = batch_record(0, 1, &[], "summary", true, false);
        batch["platform"] = json!("gitHub");
        batch["status"] = json!("inProgress");
        batch["reviewId"] = json!("review");
        batch["operations"][0]["outcome"] = json!("succeeded");
        batch["operations"][0]["receipt"] = json!({"reviewId":"review","state":"PENDING"});
        let record = json!({
            "platform": "gitHub",
            "status": "inProgress",
            "batches": [batch],
            "followUpOperations": []
        });
        assert!(super::recoverable_pending_publication(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&Value::Null),
        ));
    }

    #[test]
    fn pending_recovery_rejects_contradictory_pending_follow_ups() {
        let mut batch = batch_record(0, 1, &[], "summary", true, false);
        batch["platform"] = json!("gitHub");
        for (field, value) in [
            ("receipt", json!({"threadId":"thread"})),
            ("message", json!("unexpected failure")),
        ] {
            let mut follow_up =
                super::operation("reopenThread", Some("finding"), &Value::Null, false);
            follow_up[field] = value;
            let record = json!({
                "platform":"gitHub",
                "status":"inProgress",
                "batches":[batch.clone()],
                "followUpOperations":[follow_up]
            });
            assert!(
                !super::recoverable_pending_publication(
                    &record,
                    record["batches"].as_array().unwrap(),
                    Some(&Value::Null),
                ),
                "{field}"
            );
        }
    }

    #[test]
    fn pending_recovery_resumes_a_later_definite_start_refusal() {
        let plan = (0..=MAX_GITHUB_COMMENTS_PER_REVIEW)
            .map(|index| {
                PublicationPlanItem::new_thread(
                    format!("F{index}"),
                    "finding",
                    ResolvedAnchor::file("src/file", false, None),
                )
            })
            .collect::<Vec<_>>();
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let mut journal = Memory::default();
        let mut provider = BatchProvider {
            refuse_start: Some(2),
            ..BatchProvider::default()
        };
        _ = execute_inner(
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
        .unwrap_err();
        assert_eq!(
            journal.record.as_ref().unwrap()["batches"][1]["operations"][0]["outcome"],
            "failed"
        );
        check_prior_inner_with_recovery(&mut journal, &target("gitHub"), false, true).unwrap();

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
            true,
        )
        .unwrap();

        assert_eq!(result["status"], "succeeded");
        assert_eq!(provider.starts, 2);
    }

    #[test]
    fn pending_recovery_resumes_an_approval_only_start_refusal() {
        let state = json!({"sourceCommit":"s","mergeBaseCommit":"b",
            "reviewedSourceCommit":"s","reviewedMergeBaseCommit":"b"});
        let mut journal = Memory::default();
        let mut provider = BatchProvider {
            refuse_start: Some(1),
            ..BatchProvider::default()
        };
        _ = execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &state,
            &[],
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
        check_prior_inner_with_recovery(&mut journal, &target("gitHub"), false, true).unwrap();

        let result = execute_inner(
            &mut journal,
            &mut provider,
            &target("gitHub"),
            &state,
            &[],
            "summary",
            true,
            "2026-01-01T00:00:00Z",
            "publication-result.json",
            &ImmediateClock,
            "digest",
            false,
            true,
        )
        .unwrap();

        assert_eq!(result["status"], "succeeded");
        assert_eq!(provider.starts, 1);
    }

    #[test]
    fn pending_recovery_rejects_start_refusal_with_a_handle_or_receipt() {
        let mut initial = Memory::default();
        let mut provider = Provider {
            failure: Some(("start", ss_ai_runtime::ErrorKind::PermissionDenied)),
            ..Provider::default()
        };
        _ = run(&mut initial, &mut provider, "gitHub", false).unwrap_err();
        let prior = initial.record.unwrap();
        let mut with_handle = prior.clone();
        with_handle["batches"][0]["reviewId"] = json!("review");
        with_handle["reviewId"] = json!("review");
        let mut with_receipt = prior;
        with_receipt["batches"][0]["operations"][0]["receipt"] =
            json!({"reviewId":"review","state":"PENDING"});
        sync_legacy_batch_operations(&mut with_receipt, 0);

        for record in [with_handle, with_receipt] {
            let mut journal = Memory {
                record: Some(record),
                ..Memory::default()
            };
            let error =
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), false, true)
                    .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::InvalidState
            );
        }
    }

    #[test]
    fn pending_recovery_accepts_untouched_approval_only_batch_after_reset() {
        let mut batch = batch_record(0, 1, &[], "summary", true, false);
        batch["platform"] = json!("gitHub");
        batch["status"] = json!("pending");
        let record = json!({
            "platform": "gitHub",
            "status": "inProgress",
            "batches": [batch],
            "followUpOperations": []
        });
        assert!(super::recoverable_pending_publication(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&Value::Null),
        ));
    }

    /// Builds a failed GitHub attempt whose entire draft was confirmed deleted.
    fn discarded_github_draft() -> Memory {
        let mut journal = Memory::default();
        let mut provider = Provider {
            failure: Some(("add", ss_ai_runtime::ErrorKind::Service)),
            ..Provider::default()
        };
        _ = run(&mut journal, &mut provider, "gitHub", false).unwrap_err();
        assert_eq!(journal.record.as_ref().unwrap()["draftDiscarded"], true);
        journal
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
                vec!["start", "add", "verify_findings", "complete", "verify"]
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
    fn failures_do_not_submit_or_discard_an_ambiguous_submission() {
        for (stage, kind, expected_discard) in [
            ("add", ss_ai_runtime::ErrorKind::Service, true),
            ("verify_findings", ss_ai_runtime::ErrorKind::Service, false),
            ("complete", ss_ai_runtime::ErrorKind::AmbiguousWrite, false),
            ("complete", ss_ai_runtime::ErrorKind::PermissionDenied, true),
            ("verify", ss_ai_runtime::ErrorKind::Service, false),
        ] {
            let mut journal = Memory::default();
            let mut provider = Provider {
                failure: Some((stage, kind)),
                bad_post: stage == "complete" && kind == ss_ai_runtime::ErrorKind::AmbiguousWrite,
                ..Provider::default()
            };
            _ = run(&mut journal, &mut provider, "gitHub", false).unwrap_err();
            assert_eq!(
                provider.calls.iter().any(|call| call == "discard"),
                expected_discard,
                "{stage}"
            );
            _ = check_prior_inner(&mut journal, &target("gitHub")).unwrap_err();
        }
    }

    #[test]
    fn explicitly_resumes_only_a_confirmed_discarded_github_draft() {
        let mut journal = discarded_github_draft();

        assert!(check_prior_inner(&mut journal, &target("gitHub")).is_err());
        check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true, false).unwrap();

        // Planned follow-up replies and thread reopens that never ran remain recoverable.
        let mut with_pending_follow_ups = journal.record.clone().unwrap();
        with_pending_follow_ups["batches"][0]["findingIds"]
            .as_array_mut()
            .unwrap()
            .push(json!("F2"));
        let operations = with_pending_follow_ups["batches"][0]["operations"]
            .as_array_mut()
            .unwrap();
        operations.insert(
            2,
            json!({
                "operation": "reply",
                "findingId": "F2",
                "outcome": "pending",
                "anchor": null,
                "wasDowngraded": false,
                "threadId": null,
                "commentId": null,
                "message": null
            }),
        );
        with_pending_follow_ups["followUpOperations"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "operation": "reopenThread",
                "findingId": "F2",
                "outcome": "pending",
                "anchor": null,
                "wasDowngraded": false,
                "threadId": null,
                "commentId": null,
                "receipt": null,
                "message": null
            }));
        let batch_operations = with_pending_follow_ups["batches"][0]["operations"]
            .as_array()
            .unwrap()
            .clone();
        let follow_ups = with_pending_follow_ups["followUpOperations"]
            .as_array()
            .unwrap()
            .clone();
        with_pending_follow_ups["operations"] = json!(
            batch_operations
                .into_iter()
                .chain(follow_ups)
                .collect::<Vec<_>>()
        );
        let mut pending_follow_ups_journal = Memory {
            record: Some(with_pending_follow_ups),
            ..Memory::default()
        };
        check_prior_inner_with_recovery(
            &mut pending_follow_ups_journal,
            &target("gitHub"),
            true,
            false,
        )
        .unwrap();
    }

    #[test]
    fn staged_completion_requires_a_valid_outcome_before_recovery() {
        let mut initial = Memory::default();
        run(&mut initial, &mut Provider::default(), "gitHub", false).unwrap();
        let prior = initial.record.unwrap();
        for invalid in [Value::Null, json!("bogus")] {
            let mut record = prior.clone();
            record["batches"][0]["operations"][3]["outcome"] = invalid;
            sync_legacy_batch_operations(&mut record, 0);
            let mut journal = Memory {
                record: Some(record),
                ..Memory::default()
            };
            let error =
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), false, true)
                    .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::InvalidState
            );
            assert_eq!(journal.writes, 0);
        }
    }

    #[test]
    fn discarded_recovery_rejects_completion_receipt_verification_and_bad_start_receipt() {
        let prior = discarded_github_draft().record.unwrap();
        let mut completion_receipt = prior.clone();
        completion_receipt["batches"][0]["operations"][3]["receipt"] =
            json!({"reviewId":"review","url":"url"});
        sync_legacy_batch_operations(&mut completion_receipt, 0);
        let mut verification = prior.clone();
        verification["batches"][0]["verification"] = json!({
            "reviewId":"review","state":"COMMENTED","isPublished":true,"comments":[]
        });
        verification["verification"] = verification["batches"][0]["verification"].clone();
        let mut missing_start_receipt = prior.clone();
        missing_start_receipt["batches"][0]["operations"][0]["receipt"] = Value::Null;
        sync_legacy_batch_operations(&mut missing_start_receipt, 0);
        let mut non_pending_start_receipt = prior;
        non_pending_start_receipt["batches"][0]["operations"][0]["receipt"]["state"] =
            json!("COMMENTED");
        sync_legacy_batch_operations(&mut non_pending_start_receipt, 0);

        for record in [
            completion_receipt,
            verification,
            missing_start_receipt,
            non_pending_start_receipt,
        ] {
            let mut journal = Memory {
                record: Some(record),
                ..Memory::default()
            };
            let error =
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true, false)
                    .unwrap_err();
            _ = error;
        }
    }

    #[test]
    fn discarded_draft_does_not_authorize_replies_or_uncertain_completion() {
        let prior = discarded_github_draft().record.unwrap();
        for outcome in ["succeeded", "ambiguous", "failed"] {
            let mut journal = Memory {
                record: Some(prior.clone()),
                ..Memory::default()
            };
            let record = journal.record.as_mut().unwrap();
            record["batches"][0]["operations"][1]["operation"] = json!("reply");
            record["batches"][0]["operations"][1]["threadId"] = json!("PRRT_existing");
            record["batches"][0]["operations"][1]["outcome"] = json!(outcome);
            record["operations"][1] = record["batches"][0]["operations"][1].clone();
            assert!(
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true, false,)
                    .is_err(),
                "reply outcome {outcome} must remain blocked"
            );
        }

        for outcome in ["succeeded", "ambiguous", "failed"] {
            let mut record = prior.clone();
            let follow_up = json!({
                "operation": "reopenThread",
                "findingId": "f",
                "outcome": outcome,
                "anchor": null,
                "wasDowngraded": false,
                "threadId": "PRRT_existing",
                "commentId": null,
                "receipt": null,
                "message": null
            });
            record["followUpOperations"]
                .as_array_mut()
                .unwrap()
                .push(follow_up.clone());
            record["operations"].as_array_mut().unwrap().push(follow_up);
            let mut journal = Memory {
                record: Some(record),
                ..Memory::default()
            };
            let error =
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true, false)
                    .unwrap_err();
            _ = error;
        }

        for outcome in ["succeeded", "ambiguous"] {
            let mut journal = Memory {
                record: Some(prior.clone()),
                ..Memory::default()
            };
            let record = journal.record.as_mut().unwrap();
            record["batches"][0]["operations"][3]["outcome"] = json!(outcome);
            sync_legacy_batch_operations(record, 0);
            assert!(
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true, false,)
                    .is_err(),
                "completion outcome {outcome} must remain blocked"
            );
        }

        // Contradictory pre-completion readback evidence must block recovery.
        let matching_pending = json!({
            "reviewId": prior["reviewId"],
            "state": "PENDING",
            "isPublished": false,
            "comments": [{"state": "PENDING", "isPublished": false}]
        });
        let mut with_pending_readback = prior.clone();
        with_pending_readback["preCompletionVerification"] = matching_pending.clone();
        with_pending_readback["batches"][0]["preCompletionVerification"] = matching_pending;
        let mut pending_readback_journal = Memory {
            record: Some(with_pending_readback),
            ..Memory::default()
        };
        check_prior_inner_with_recovery(
            &mut pending_readback_journal,
            &target("gitHub"),
            true,
            false,
        )
        .unwrap();

        let published_readback = json!({
            "reviewId": prior["reviewId"],
            "state": "COMMENTED",
            "isPublished": true,
            "comments": [{"state": "SUBMITTED", "isPublished": true}]
        });
        let non_array_comments = json!({
            "reviewId": prior["reviewId"],
            "state": "PENDING",
            "isPublished": false,
            "comments": "unexpected"
        });
        let missing_comment_published = json!({
            "reviewId": prior["reviewId"],
            "state": "PENDING",
            "isPublished": false,
            "comments": [{"state": "PENDING"}]
        });
        let submitted_comment_state = json!({
            "reviewId": prior["reviewId"],
            "state": "PENDING",
            "isPublished": false,
            "comments": [{"state": "SUBMITTED", "isPublished": false}]
        });
        let mut contradictory_top = prior.clone();
        contradictory_top["preCompletionVerification"] = published_readback.clone();
        contradictory_top["batches"][0]["preCompletionVerification"] = published_readback.clone();
        let mut contradictory_receipt = prior.clone();
        contradictory_receipt["batches"][0]["operations"][2]["receipt"] = published_readback;
        sync_legacy_batch_operations(&mut contradictory_receipt, 0);
        let mut malformed_comments_top = prior.clone();
        malformed_comments_top["preCompletionVerification"] = non_array_comments.clone();
        malformed_comments_top["batches"][0]["preCompletionVerification"] = non_array_comments;
        let mut missing_flag_top = prior.clone();
        missing_flag_top["preCompletionVerification"] = missing_comment_published.clone();
        missing_flag_top["batches"][0]["preCompletionVerification"] = missing_comment_published;
        let mut conflicting_state_top = prior.clone();
        conflicting_state_top["preCompletionVerification"] = submitted_comment_state.clone();
        conflicting_state_top["batches"][0]["preCompletionVerification"] = submitted_comment_state;
        let mut receipt_on_pending_completion = prior.clone();
        receipt_on_pending_completion["batches"][0]["operations"][3]["receipt"] =
            json!({"reviewId": prior["reviewId"], "url": "https://github.com/o/r/pull/1#r"});
        sync_legacy_batch_operations(&mut receipt_on_pending_completion, 0);
        let mut message_on_pending_completion = prior.clone();
        message_on_pending_completion["batches"][0]["operations"][3]["message"] =
            json!("submission error");
        sync_legacy_batch_operations(&mut message_on_pending_completion, 0);
        let mut non_pending_start_receipt = prior.clone();
        non_pending_start_receipt["batches"][0]["operations"][0]["receipt"]["state"] =
            json!("COMMENTED");
        sync_legacy_batch_operations(&mut non_pending_start_receipt, 0);
        let mut pending_reply_with_thread = prior;
        pending_reply_with_thread["batches"][0]["operations"]
            .as_array_mut()
            .unwrap()
            .insert(
                2,
                json!({
                    "operation": "reply",
                    "findingId": "F2",
                    "outcome": "pending",
                    "anchor": null,
                    "wasDowngraded": false,
                    "threadId": "PRRT_existing",
                    "commentId": null,
                    "message": null
                }),
            );
        pending_reply_with_thread["operations"] =
            pending_reply_with_thread["batches"][0]["operations"].clone();
        for record in [
            contradictory_top,
            contradictory_receipt,
            malformed_comments_top,
            missing_flag_top,
            conflicting_state_top,
            receipt_on_pending_completion,
            message_on_pending_completion,
            non_pending_start_receipt,
            pending_reply_with_thread,
        ] {
            let mut journal = Memory {
                record: Some(record),
                ..Memory::default()
            };
            let error =
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true, false)
                    .unwrap_err();
            assert!(matches!(
                classification(&error),
                ss_ai_runtime::ErrorKind::InvalidState | ss_ai_runtime::ErrorKind::AmbiguousWrite
            ));
        }
    }

    #[test]
    fn discarded_recovery_rejects_contradictory_pending_follow_ups() {
        let prior = discarded_github_draft().record.unwrap();
        for (field, value) in [
            ("receipt", json!({"threadId":"thread"})),
            ("message", json!("unexpected failure")),
        ] {
            let mut follow_up =
                super::operation("reopenThread", Some("finding"), &Value::Null, false);
            follow_up[field] = value;
            let mut record = prior.clone();
            record["followUpOperations"] = json!([follow_up]);
            assert!(
                !super::recoverable_discarded_batch(
                    &record,
                    record["batches"].as_array().unwrap(),
                    Some(&Value::Null),
                ),
                "{field}"
            );
        }
    }

    #[test]
    fn discarded_recovery_rejects_pending_thread_creation_with_effect_evidence() {
        let mut record = discarded_github_draft().record.unwrap();
        record["batches"][0]["operations"][1]["outcome"] = json!("pending");
        record["batches"][0]["operations"][1]["threadId"] = json!("PRRT_created");

        assert!(!super::recoverable_discarded_batch(
            &record,
            record["batches"].as_array().unwrap(),
            Some(&Value::Null),
        ));
    }

    #[test]
    fn failed_or_ambiguous_discard_and_non_github_journals_remain_blocked() {
        let prior = discarded_github_draft().record.unwrap();
        let mut failed_discard = prior.clone();
        failed_discard["draftDiscarded"] = json!(false);
        failed_discard["draftDiscardKind"] = json!("ambiguousWrite");
        failed_discard["draftDiscardMessage"] = json!("delete refused");
        let mut ambiguous_discard = prior.clone();
        ambiguous_discard["draftDiscarded"] = json!(false);
        ambiguous_discard["inFlight"] = json!({"operation":"discard","index":null});
        let mut ado_record = prior;
        ado_record["platform"] = json!("azureDevOps");
        ado_record["target"]["platform"] = json!("azureDevOps");

        for (record, platform) in [
            (failed_discard, "gitHub"),
            (ambiguous_discard, "gitHub"),
            (ado_record, "azureDevOps"),
        ] {
            let mut journal = Memory {
                record: Some(record),
                ..Memory::default()
            };
            assert!(
                check_prior_inner_with_recovery(&mut journal, &target(platform), true, false,)
                    .is_err()
            );
        }
    }

    #[test]
    fn prior_schema_version_two_is_rejected_without_mutation() {
        let mut prior = discarded_github_draft().record.unwrap();
        prior["schemaVersion"] = json!(2);
        let raw = to_vec(&prior).unwrap();
        let mut journal = Memory {
            raw: Some(raw.clone()),
            ..Memory::default()
        };

        let error = check_prior_inner(&mut journal, &target("gitHub")).unwrap_err();

        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
        assert_eq!(journal.raw.as_deref(), Some(raw.as_slice()));
        assert_eq!(journal.writes, 0);
    }

    #[test]
    fn discard_failure_classification_blocks_recovery() {
        let mut record = discarded_github_draft().record.unwrap();
        record["draftDiscarded"] = json!(false);
        record["draftDiscardKind"] = json!("ambiguousWrite");
        record["draftDiscardMessage"] = json!("delete outcome unknown");
        let operations = record["operations"].as_array().unwrap();
        assert!(!super::recoverable_discarded_draft(
            &record,
            operations,
            Some(&Value::Null)
        ));
        let mut journal = Memory {
            record: Some(record),
            ..Memory::default()
        };

        let error = check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true, false)
            .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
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
    fn partial_graphql_submission_preserves_journal_and_blocks_replay() {
        /// Models possible mutation success despite CLI failure; neither
        /// network fallback nor a retry wait may hide the uncertain outcome.
        struct PartialResponse {
            calls: Cell<usize>,
            response: &'static [u8],
        }

        impl Process for PartialResponse {
            fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
                assert_eq!(self.calls.get(), 0, "unexpected replay");
                self.calls.set(1);
                Ok(ProcessOutput::new(
                    false,
                    self.response.to_vec(),
                    b"rate limit".to_vec(),
                ))
            }
        }

        impl Http for PartialResponse {
            fn send(
                &self,
                _: &str,
                _: &str,
                _: &str,
                _: Option<&[u8]>,
            ) -> Result<HttpResponse, crate::HttpError> {
                panic!("GitHub uses gh")
            }
        }

        impl Clock for PartialResponse {
            fn now(&self) -> Timestamp {
                Timestamp::UNIX_EPOCH
            }

            fn wait(&self, _: Duration) -> Result<(), AppError> {
                panic!("partial evidence must not authorize a retry")
            }
        }

        for response in [
            br#"HTTP/2 403

{"data":{"submitPullRequestReview":{"id":"review"}},"errors":[{"type":"RATE_LIMITED","message":"rate limit"}]}"#.as_slice(),
            br#"HTTP/2 429

{"data":{"submitPullRequestReview":{"id":"review"}"#.as_slice(),
        ] {
            let process = PartialResponse { calls: Cell::new(0), response };
            let github = Target::repository("https://github.com/org/repo").unwrap();
            let transport = Transport::new(&github, None, &process, &process, &process);
            let error = transport
                .graphql_mutation("mutation { test }", &json!({}), "test")
                .unwrap_err();
            assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::AmbiguousWrite);
            let mut provider = Provider {
                completion_error: Some(error),
                bad_post: true,
                ..Provider::default()
            };
            let mut journal = Memory::default();
            _ = run(&mut journal, &mut provider, "gitHub", false).unwrap_err();
            let record = journal.record.as_ref().unwrap();
            assert_eq!(record["reviewId"], "review");
            assert!(
                record["operations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|operation| {
                        operation["operation"] == "completeReview"
                            && operation["outcome"] == "succeeded"
                    })
            );
            assert!(!provider.calls.iter().any(|call| call == "discard"));
            let calls = provider.calls.len();
            _ = check_prior_inner(&mut journal, &target("gitHub")).unwrap_err();
            assert_eq!(provider.calls.len(), calls);
            assert_eq!(process.calls.get(), 1);
        }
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
        assert_eq!(
            provider.calls,
            ["start", "add", "verify_findings", "complete", "verify"]
        );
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
    fn incompatible_and_incomplete_records_never_authorize_replay() {
        let mut initial = Memory::default();
        let mut provider = Provider {
            failure: Some(("start", ss_ai_runtime::ErrorKind::PermissionDenied)),
            ..Provider::default()
        };
        _ = run(&mut initial, &mut provider, "gitHub", false).unwrap_err();
        let prior = initial.record.unwrap();
        let mut legacy = prior.clone();
        legacy["schemaVersion"] = json!(2);
        legacy.as_object_mut().unwrap().remove("inFlight");
        legacy["status"] = json!("failed");
        legacy["operations"][0]["outcome"] = json!("failed");
        let mut missing_in_flight = prior.clone();
        missing_in_flight
            .as_object_mut()
            .unwrap()
            .remove("inFlight");
        let mut missing_verification = prior.clone();
        missing_verification
            .as_object_mut()
            .unwrap()
            .remove("verification");
        let clean_refusal = prior;
        let mut malformed_intent = clean_refusal.clone();
        malformed_intent["inFlight"] = json!({"operation":"unknown","index":null});

        for record in [
            legacy,
            missing_in_flight,
            missing_verification,
            malformed_intent,
            json!({"schemaVersion": 1, "target": target("gitHub"), "status":"failed", "operations": []}),
            json!({"schemaVersion": 3, "target": target("gitHub"), "status":"failed", "operations": []}),
        ] {
            let raw = to_vec(&record).unwrap();
            let mut journal = Memory {
                raw: Some(raw.clone()),
                ..Memory::default()
            };
            _ = check_prior_inner(&mut journal, &target("gitHub")).unwrap_err();
            assert_eq!(journal.raw.as_deref(), Some(raw.as_slice()));
            assert_eq!(journal.writes, 0);
        }
        let mut journal = Memory {
            record: Some(clean_refusal),
            ..Memory::default()
        };
        check_prior_inner(&mut journal, &target("gitHub")).unwrap();
    }

    #[test]
    fn clean_refusal_requires_untouched_follow_up_operations_for_replay() {
        let mut initial = Memory::default();
        let mut provider = Provider {
            failure: Some(("start", ss_ai_runtime::ErrorKind::PermissionDenied)),
            ..Provider::default()
        };
        _ = run(&mut initial, &mut provider, "gitHub", false).unwrap_err();
        let clean_refusal = initial.record.unwrap();
        let pending = json!({
            "operation":"reopenThread",
            "findingId":"finding",
            "outcome":"pending",
            "anchor":null,
            "wasDowngraded":false,
            "threadId":null,
            "commentId":null,
            "receipt":null,
            "message":null
        });

        let mut pending_record = clean_refusal;
        pending_record["followUpOperations"] = json!([pending]);
        pending_record["operations"] = json!(
            pending_record["batches"][0]["operations"]
                .as_array()
                .unwrap()
                .iter()
                .chain(std::iter::once(&pending))
                .cloned()
                .collect::<Vec<_>>()
        );
        let mut pending_journal = Memory {
            record: Some(pending_record.clone()),
            ..Memory::default()
        };
        check_prior_inner(&mut pending_journal, &target("gitHub")).unwrap();

        for (outcome, receipt) in [
            ("succeeded", json!({"threadId":"thread","reopened":true})),
            ("ambiguous", Value::Null),
        ] {
            let mut attempted_record = pending_record.clone();
            attempted_record["followUpOperations"][0]["outcome"] = json!(outcome);
            attempted_record["followUpOperations"][0]["receipt"] = receipt;
            let follow_up = attempted_record["followUpOperations"][0].clone();
            *attempted_record["operations"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap() = follow_up;
            let mut attempted_journal = Memory {
                record: Some(attempted_record),
                ..Memory::default()
            };

            let error = check_prior_inner(&mut attempted_journal, &target("gitHub")).unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "{outcome}"
            );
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
    fn journal_failures_never_authorize_another_effect_or_replay() {
        let mut baseline = Memory::default();
        run(&mut baseline, &mut Provider::default(), "gitHub", false).unwrap();
        // The initial write has no prior record to protect; test every later write.
        for fail_at in 2..=baseline.writes {
            let events: Rc<RefCell<Vec<String>>> = Rc::default();
            let mut journal = Memory {
                fail_at: Some(fail_at),
                events: Rc::clone(&events),
                ..Memory::default()
            };
            let mut provider = Provider {
                events: Rc::clone(&events),
                ..Provider::default()
            };
            _ = run(&mut journal, &mut provider, "gitHub", false)
                .expect_err(&format!("write {fail_at} must fail"));
            assert!(journal.failure_triggered);
            let events = events.borrow();
            let failed_write = events
                .iter()
                .position(|event| event == "journal:write-failed")
                .expect("failed journal write is recorded");
            assert!(
                !events
                    .iter()
                    .skip(failed_write + 1)
                    .any(|event| event.starts_with("provider:")),
                "provider effect followed failed journal write {fail_at}: {events:?}"
            );
            assert!(
                !provider.calls.iter().any(|call| call == "discard"),
                "{fail_at}"
            );
            _ = check_prior_inner(&mut journal, &target("gitHub"))
                .expect_err(&format!("write {fail_at} must block replay"));
        }
    }

    #[test]
    fn failed_verification_record_write_prevents_draft_cleanup() {
        let mut journal = Memory {
            fail_verification_record: true,
            ..Memory::default()
        };
        let mut provider = Provider {
            bad_pre: true,
            ..Provider::default()
        };
        let error = run(&mut journal, &mut provider, "gitHub", false).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::JournalFailure
        );
        assert!(journal.failure_triggered);
        assert!(
            journal.record.as_ref().unwrap()["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| operation["operation"] == "verifyFindings"
                    && operation["outcome"] == "succeeded")
        );
        assert_eq!(provider.calls, ["start", "add", "verify_findings"]);
        _ = check_prior_inner(&mut journal, &target("gitHub")).unwrap_err();
    }

    #[test]
    fn mismatched_readback_fails_before_or_after_completion() {
        for post in [false, true] {
            let mut journal = Memory::default();
            let mut provider = Provider {
                bad_pre: !post,
                bad_post: post,
                ..Provider::default()
            };
            _ = run(&mut journal, &mut provider, "gitHub", false).unwrap_err();
            assert_eq!(provider.calls.iter().any(|call| call == "complete"), post);
            assert!(!provider.calls.iter().any(|call| call == "discard"));
        }
    }

    #[test]
    fn github_verdict_requires_pending_draft_and_requested_completed_state() {
        for approve in [false, true] {
            for post in [false, true] {
                let mut journal = Memory::default();
                let mut provider = Provider {
                    bad_pre_state: !post,
                    bad_post_state: post,
                    ..Provider::default()
                };
                _ = run(&mut journal, &mut provider, "gitHub", approve).unwrap_err();
                assert_eq!(provider.calls.iter().any(|call| call == "complete"), post);
                assert!(!provider.calls.iter().any(|call| call == "discard"));
                assert_eq!(journal.record.as_ref().unwrap()["status"], "failed");
            }
        }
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
            [
                "start",
                "add",
                "verify_findings",
                "complete",
                "verify",
                "reopen"
            ]
        );
        _ = check_prior_inner(&mut journal, &target("gitHub")).unwrap_err();
    }
}
