//! Publishes one final review while retaining its durable transaction lock.
#![allow(
    clippy::result_large_err,
    reason = "The application boundary preserves classified diagnostics"
)]
#![expect(
    clippy::indexing_slicing,
    reason = "The transaction constructs the JSON objects and operation indexes itself"
)]

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::{fmt, fs, io};

use ohno::{AppError, EnrichableExt};
use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, from_slice, json, to_vec_pretty};
use ss_ai_runtime::FileTransaction;

use crate::error::fail;
use crate::{AnchorSide, PublicationOperation, PublicationPlanItem, ResolvedAnchor};
use crate::{Clock, classification};

/// Separates native publication journals from the prior PowerShell record format.
const JOURNAL_SCHEMA_VERSION: u64 = 3;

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
    fn reopen(&mut self, thread_id: &str) -> Result<(), AppError>;
    fn discard(&mut self) -> Result<(), AppError>;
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

/// Checks prior publication evidence before any replacement.
pub(crate) fn check_prior(
    journal: &mut FileTransaction<'_>,
    target: &Value,
    resume_discarded: bool,
) -> Result<(), AppError> {
    check_prior_inner_with_recovery(journal, target, resume_discarded)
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
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    check_prior_inner_with_recovery(journal, target, resume_discarded)?;
    let archive_path = if resume_discarded {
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

/// Preserves object keys until duplicates have been rejected recursively.
struct UniqueValue(Value);

impl<'de> Deserialize<'de> for UniqueValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(UniqueVisitor)
    }
}

/// Converts complete JSON values without silently dropping repeated properties.
struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = UniqueValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("JSON without duplicate object properties")
    }

    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
        Ok(UniqueValue(json!(v)))
    }

    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(UniqueValue(json!(v)))
    }

    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(UniqueValue(json!(v)))
    }

    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
        Ok(UniqueValue(json!(v)))
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(UniqueValue(json!(v)))
    }

    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
        Ok(UniqueValue(json!(v)))
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(UniqueValue(Value::Null))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = seq.next_element::<UniqueValue>()? {
            values.push(value.0);
        }
        Ok(UniqueValue(Value::Array(values)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut values = Map::new();
        let mut names = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            // PowerShell consumers compare property names without ASCII case.
            if !names.insert(key.to_ascii_lowercase()) {
                return Err(A::Error::custom("Duplicate or ambiguous JSON property"));
            }
            values.insert(key, map.next_value::<UniqueValue>()?.0);
        }
        Ok(UniqueValue(Value::Object(values)))
    }
}

/// Validates the prior schema before allowing any overwrite.
#[cfg(test)]
fn check_prior_inner(journal: &mut dyn Journal, target: &Value) -> Result<(), AppError> {
    check_prior_inner_with_recovery(journal, target, false)
}

/// Validates the prior schema and, when requested, the narrowly recoverable draft state.
fn check_prior_inner_with_recovery(
    journal: &mut dyn Journal,
    target: &Value,
    resume_discarded: bool,
) -> Result<(), AppError> {
    if !valid_target(target) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid publication target",
        ));
    }
    let Some(bytes) = journal.read()? else {
        if resume_discarded {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "No publication record is available to resume",
            ));
        }
        return Ok(());
    };
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let old: UniqueValue = from_slice(bytes).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Malformed publication record: {error}"),
        )
    })?;
    let old = old.0;
    let operations = old["operations"].as_array().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication record has no operations",
        )
    })?;
    let in_flight = old.get("inFlight");
    if old["schemaVersion"] != JOURNAL_SCHEMA_VERSION
        || !valid_target(&old["target"])
        || old["platform"] != old["target"]["platform"]
        || !old["startedUtc"].is_string()
        || !old["pullRequestUrl"].is_string()
        || !old["sourceCommit"].is_string()
        || !old["mergeBaseCommit"].is_string()
        || !has_nullable_string(&old, "reviewId")
        || !has_nullable_string(&old, "reviewUrl")
        || !old["draftDiscarded"].is_boolean()
        || !has_nullable_error_kind(&old, "draftDiscardKind")
        || !has_nullable_string(&old, "draftDiscardMessage")
        || !valid_discard_fields(&old)
        || !has_nullable_string(&old, "message")
        || !has_nullable_object(&old, "preCompletionVerification")
        || !has_nullable_object(&old, "verification")
        || !in_flight.is_some_and(valid_in_flight)
        || !matches!(
            old["status"].as_str(),
            Some("inProgress" | "failed" | "succeeded" | "publishedWithFollowUpFailure")
        )
        || !valid_operations(operations)
        || operations.iter().any(|op| {
            !matches!(
                op["operation"].as_str(),
                Some(
                    "startReview"
                        | "newLineThread"
                        | "newFileThread"
                        | "reply"
                        | "verifyFindings"
                        | "approveReview"
                        | "completeReview"
                        | "reopenThread"
                )
            ) || !matches!(
                op["outcome"].as_str(),
                Some("pending" | "succeeded" | "failed" | "ambiguous")
            )
        })
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Invalid publication record",
        ));
    }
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
        && operations
            .first()
            .is_some_and(|op| op["operation"] == "startReview" && op["outcome"] == "failed")
        && operations
            .iter()
            .skip(1)
            .all(|op| op["outcome"] == "pending");
    if resume_discarded {
        if !recoverable_discarded_draft(&old, operations, in_flight) {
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

/// Limits recovery to a confirmed deletion of one unsubmitted GitHub draft.
fn recoverable_discarded_draft(
    record: &Value,
    operations: &[Value],
    in_flight: Option<&Value>,
) -> bool {
    let Some(review_id) = record["reviewId"].as_str().filter(|id| !id.is_empty()) else {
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

    record["platform"] == "gitHub"
        && record["status"] == "failed"
        && record["draftDiscarded"] == true
        && record["draftDiscardKind"].is_null()
        && record["draftDiscardMessage"].is_null()
        && record["reviewUrl"].is_null()
        && pending_pre_completion_readback(&record["preCompletionVerification"], review_id)
        && record["verification"].is_null()
        && in_flight == Some(&Value::Null)
        && start["operation"] == "startReview"
        && start["outcome"] == "succeeded"
        && start["receipt"]["reviewId"] == review_id
        && start["receipt"]["state"] == "PENDING"
        && ((completion["outcome"] == "pending" && completion["message"].is_null())
            || completion["outcome"] == "failed")
        && completion.get("receipt").is_none_or(Value::is_null)
        && completion["threadId"].is_null()
        && completion["commentId"].is_null()
        && operations.iter().all(|operation| {
            match operation["operation"].as_str() {
                Some("startReview" | "newLineThread" | "newFileThread" | "completeReview") => true,
                Some("verifyFindings") => operation
                    .get("receipt")
                    .is_none_or(|receipt| pending_pre_completion_readback(receipt, review_id)),
                // Planned replies and thread reopens are safe only while unattempted.
                Some("reply" | "reopenThread") => {
                    operation["outcome"] == "pending"
                        && operation.get("receipt").is_none_or(Value::is_null)
                        && operation["threadId"].is_null()
                        && operation["commentId"].is_null()
                        && operation["message"].is_null()
                }
                _ => false,
            }
        })
}

/// Confirms any retained pre-completion readback identifies the same pending, unpublished draft.
fn pending_pre_completion_readback(readback: &Value, review_id: &str) -> bool {
    if readback.is_null() {
        return true;
    }
    let Some(object) = readback.as_object() else {
        return false;
    };
    let Some(comments) = object.get("comments").and_then(Value::as_array) else {
        return false;
    };
    let comments_unpublished = comments.iter().all(|comment| {
        comment.get("isPublished") == Some(&Value::Bool(false))
            && comment.get("state").is_none_or(|state| state == "PENDING")
    });
    object.get("reviewId").and_then(Value::as_str) == Some(review_id)
        && object.get("state").and_then(Value::as_str) == Some("PENDING")
        && object.get("isPublished") == Some(&Value::Bool(false))
        && comments_unpublished
}

/// Requires a field that the journal may leave unset until its effect succeeds.
fn has_nullable_string(record: &Value, name: &str) -> bool {
    matches!(record.get(name), Some(Value::Null | Value::String(_)))
}

/// Recognizes the nullable, typed discard classification required by this schema.
fn has_nullable_error_kind(record: &Value, name: &str) -> bool {
    match record.get(name) {
        Some(Value::Null) => true,
        Some(value) => serde_json::from_value::<ss_ai_runtime::ErrorKind>(value.clone()).is_ok(),
        None => false,
    }
}

/// Keeps successful, failed, and unattempted draft deletion states unambiguous.
fn valid_discard_fields(record: &Value) -> bool {
    let Some(discarded) = record.get("draftDiscarded").and_then(Value::as_bool) else {
        return false;
    };
    let kind = record.get("draftDiscardKind");
    let message = record.get("draftDiscardMessage");
    if discarded {
        return kind.is_some_and(Value::is_null) && message.is_some_and(Value::is_null);
    }
    if kind.is_some_and(Value::is_null) {
        return message.is_some_and(Value::is_null);
    }
    message.is_some_and(|message| {
        message
            .as_str()
            .is_some_and(|message| !message.trim().is_empty())
    })
}

/// Requires a verification field that may remain unset before it is read.
fn has_nullable_object(record: &Value, name: &str) -> bool {
    matches!(record.get(name), Some(Value::Null | Value::Object(_)))
}

/// Validates the durable intent written before each provider effect.
fn valid_in_flight(value: &Value) -> bool {
    let Some(intent) = value.as_object() else {
        return value.is_null();
    };
    matches!(
        intent.get("operation").and_then(Value::as_str),
        Some(
            "startReview"
                | "newLineThread"
                | "newFileThread"
                | "reply"
                | "verifyFindings"
                | "approveReview"
                | "completeReview"
                | "verify"
                | "reopenThread"
                | "discard"
        )
    ) && intent
        .get("index")
        .is_some_and(|index| index.is_null() || index.as_u64().is_some())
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
        ss_ai_runtime::ErrorKind::PermissionDenied | ss_ai_runtime::ErrorKind::Authentication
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
    ReopenThread,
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
            Self::ReopenThread => "reopenThread",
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

/// Persists the in-flight effect before dispatch and its outcome afterward.
fn effect(
    journal: &mut dyn Journal,
    result: &mut Value,
    index: Option<usize>,
    kind: EffectKind,
    action: impl FnOnce() -> Result<Value, AppError>,
) -> Result<Value, AppError> {
    let name = kind.operation_name();
    let read_only = kind.is_read_only();
    let intent = json!({"operation": name, "index": index});
    result["inFlight"] = intent.clone();
    if !read_only && let Some(index) = index {
        result["operations"][index]["outcome"] = json!("ambiguous");
    }
    if let Err(error) = save(journal, result) {
        result["inFlight"] = intent;
        return Err(error);
    }
    match action() {
        Ok(receipt) => {
            if let Some(index) = index {
                result["operations"][index]["outcome"] = json!("succeeded");
                result["operations"][index]["receipt"] = receipt.clone();
                match kind {
                    EffectKind::StartReview => {
                        result["reviewId"] = receipt["reviewId"].clone();
                    }
                    EffectKind::CompleteReview => {
                        result["reviewUrl"] = receipt["url"].clone();
                    }
                    EffectKind::NewLineThread | EffectKind::NewFileThread | EffectKind::Reply => {
                        result["operations"][index]["threadId"] = receipt["threadId"].clone();
                        result["operations"][index]["commentId"] = receipt["commentId"].clone();
                    }
                    _ => {}
                }
            }
            match kind {
                EffectKind::VerifyFindings => {
                    result["preCompletionVerification"] = receipt.clone();
                }
                EffectKind::Verify => {
                    result["verification"] = receipt.clone();
                }
                _ => {}
            }
            result["inFlight"] = Value::Null;
            if let Err(error) = save(journal, result) {
                result["inFlight"] = intent;
                return Err(error);
            }
            Ok(receipt)
        }
        Err(error) => {
            if let Some(index) = index {
                result["operations"][index]["outcome"] =
                    json!(if read_only || refusal(&error, &result["platform"]) {
                        "failed"
                    } else {
                        "ambiguous"
                    });
                result["operations"][index]["message"] = json!(error.to_string());
            }
            result["inFlight"] = Value::Null;
            if let Err(error) = save(journal, result) {
                result["inFlight"] = intent;
                return Err(error);
            }
            Err(error)
        }
    }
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
    if verification["isPublished"] != true || verification["body"].as_str() != Some(summary) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Published review or summary does not match",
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
    let operations = result["operations"]
        .as_array()
        .expect("Constructed operations");
    let findings = |op: &&Value| {
        matches!(
            op["operation"].as_str(),
            Some("newLineThread" | "newFileThread" | "reply")
        )
    };
    json!({"schemaVersion": 1, "status": result["status"], "message": result["message"],
        "platform": result["platform"], "pullRequestUrl": result["pullRequestUrl"],
        "reviewId": result["reviewId"], "reviewUrl": result["reviewUrl"], "resultPath": path,
        "publishedFindingCount": operations.iter().filter(findings).filter(|op| op["outcome"] == "succeeded").count(),
        "failedOperationCount": operations.iter().filter(|op| op["outcome"] == "failed").count(),
        "ambiguousOperationCount": operations.iter().filter(|op| op["outcome"] == "ambiguous").count(),
        "downgradedAnchorCount": operations.iter().filter(findings).filter(|op| op["wasDowngraded"] == true).count()})
}

/// Executes the ordered transaction; all remote operations have durable intent.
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
) -> Result<Value, AppError> {
    preflight(target, state, plan)?;
    let mut operations = vec![operation("startReview", None, &Value::Null, false)];
    for entry in plan {
        let anchor = serde_json::to_value(&entry.anchor)?;
        operations.push(operation(
            entry.operation.as_str(),
            Some(entry.finding_id.as_str()),
            &anchor,
            entry.was_downgraded,
        ));
    }
    let verify_index = operations.len();
    operations.push(operation("verifyFindings", None, &Value::Null, false));
    let approval_index = if approve && target["platform"] == "azureDevOps" {
        let index = operations.len();
        operations.push(operation("approveReview", None, &Value::Null, false));
        Some(index)
    } else {
        None
    };
    let complete_index = operations.len();
    operations.push(operation("completeReview", None, &Value::Null, false));
    for entry in plan.iter().filter(|entry| entry.requires_reopen) {
        operations.push(operation(
            "reopenThread",
            Some(entry.finding_id.as_str()),
            &Value::Null,
            false,
        ));
    }
    // Keep saved indices aligned with the validated journal phase sequence.
    debug_assert!(valid_operations(&operations));
    debug_assert_eq!(
        operations
            .get(verify_index)
            .and_then(|op| op["operation"].as_str()),
        Some("verifyFindings")
    );
    if let Some(index) = approval_index {
        debug_assert_eq!(
            operations
                .get(index)
                .and_then(|op| op["operation"].as_str()),
            Some("approveReview")
        );
    }
    debug_assert_eq!(
        operations
            .get(complete_index)
            .and_then(|op| op["operation"].as_str()),
        Some("completeReview")
    );
    let mut result = json!({"schemaVersion": JOURNAL_SCHEMA_VERSION, "startedUtc": now, "platform": target["platform"],
        "target": target, "pullRequestUrl": target["webUrl"], "sourceCommit": state["sourceCommit"],
        "mergeBaseCommit": state["mergeBaseCommit"], "status": "inProgress", "reviewId": null,
        "reviewUrl": null, "draftDiscarded": false, "draftDiscardKind": null, "draftDiscardMessage": null, "message": null,
        "operations": operations, "preCompletionVerification": null, "verification": null, "inFlight": null});
    save(journal, &result)?;
    let mut started = false;
    let mut submitted = false;
    let run = (|| -> Result<(), AppError> {
        effect(
            journal,
            &mut result,
            Some(0),
            EffectKind::StartReview,
            || {
                let receipt = effects.start()?;
                if receipt["reviewId"].as_str().is_none_or(str::is_empty) {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::AmbiguousWrite,
                        "Start returned no review identifier",
                    ));
                }
                Ok(receipt)
            },
        )?;
        started = true;
        for (index, entry) in plan.iter().enumerate() {
            let name = entry.operation.as_str();
            let kind = EffectKind::finding(name).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Validated publication plan contains an unknown operation",
                )
            })?;
            let record_index = index
                .checked_add(1)
                .expect("A plan index fits after the start operation");
            effect(journal, &mut result, Some(record_index), kind, || {
                let receipt = effects.add(entry)?;
                if receipt["threadId"].as_str().is_none_or(str::is_empty)
                    || (kind == EffectKind::Reply
                        && receipt["threadId"].as_str() != entry.thread_id.as_deref())
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::AmbiguousWrite,
                        "Finding returned no matching thread identifier",
                    ));
                }
                Ok(receipt)
            })?;
        }
        let verification = effect(
            journal,
            &mut result,
            Some(verify_index),
            EffectKind::VerifyFindings,
            || effects.verify_findings(),
        )?;
        let checked = if target["platform"] == "gitHub" && verification["state"] != "PENDING" {
            Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub draft review is not pending",
            ))
        } else {
            verify_comments(&result, plan, &verification, false)
        };
        if let Err(error) = checked {
            result["operations"][verify_index]["outcome"] = json!("failed");
            result["operations"][verify_index]["message"] = json!(error.to_string());
            save(journal, &result)?;
            return Err(error);
        }
        if let Some(index) = approval_index {
            effect(
                journal,
                &mut result,
                Some(index),
                EffectKind::ApproveReview,
                || {
                    let receipt = effects.approve()?;
                    if receipt["id"].as_str().is_none_or(str::is_empty)
                        || receipt["vote"] != 10
                        || !receipt["isRequired"].is_boolean()
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::AmbiguousWrite,
                            "Approval returned an incomplete receipt",
                        ));
                    }
                    Ok(receipt)
                },
            )?;
        }
        let review_id = result["reviewId"].clone();
        let completion = effect(
            journal,
            &mut result,
            Some(complete_index),
            EffectKind::CompleteReview,
            || {
                let receipt = effects.complete(summary, approve)?;
                if receipt["reviewId"] != review_id
                    || receipt["url"].as_str().is_none_or(str::is_empty)
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::AmbiguousWrite,
                        "Completion returned an incomplete or mismatched receipt",
                    ));
                }
                Ok(receipt)
            },
        );
        let verification = match completion {
            Ok(_) => effect(journal, &mut result, None, EffectKind::Verify, || {
                effects.verify()
            })?,
            Err(completion_error)
                if target["platform"] == "gitHub"
                    && classification(&completion_error)
                        == ss_ai_runtime::ErrorKind::AmbiguousWrite =>
            {
                // A GitHub gateway failure can occur after the review is
                // submitted. A readback decides the outcome without repeating
                // the submission or treating the lost response as success.
                let verification = effect(journal, &mut result, None, EffectKind::Verify, || {
                    effects.verify()
                })?;
                if let Err(error) = verify_completed(
                    &result,
                    plan,
                    summary,
                    approve,
                    approval_index,
                    &verification,
                ) {
                    result["operations"][complete_index]["message"] = json!(format!(
                        "{completion_error}; automatic reconciliation: {error}"
                    ));
                    save(journal, &result)?;
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::AmbiguousWrite,
                        format!("{completion_error}; automatic reconciliation failed: {error}"),
                    ));
                }
                let url = verification["url"].as_str().filter(|url| !url.is_empty());
                if url.is_none() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Reconciled GitHub review omitted its URL",
                    ));
                }
                result["operations"][complete_index]["outcome"] = json!("succeeded");
                result["operations"][complete_index]["message"] = json!(format!(
                    "{completion_error}; automatic readback confirmed the submitted review"
                ));
                result["operations"][complete_index]["receipt"] =
                    json!({"reviewId":review_id,"url":verification["url"]});
                result["reviewUrl"] = verification["url"].clone();
                save(journal, &result)?;
                verification
            }
            Err(error) => return Err(error),
        };
        verify_completed(
            &result,
            plan,
            summary,
            approve,
            approval_index,
            &verification,
        )?;
        submitted = true;
        Ok(())
    })();

    if let Err(error) = run {
        // Never dispatch cleanup after a journal failure: its prior intent is the
        // only durable evidence, and another effect would overwrite that evidence.
        if classification(&error) == ss_ai_runtime::ErrorKind::JournalFailure
            || !result["inFlight"].is_null()
        {
            return Err(error);
        }
        result["status"] = json!("failed");
        result["message"] = json!(error.to_string());
        save(journal, &result)?;
        let completion = &result["operations"][complete_index]["outcome"];
        if started
            && !submitted
            && target["platform"] == "gitHub"
            && completion != "ambiguous"
            && completion != "succeeded"
        {
            result["inFlight"] = json!({"operation": "discard", "index": null});
            save(journal, &result)?;
            match effects.discard() {
                Ok(()) => result["draftDiscarded"] = json!(true),
                Err(discard_error) => {
                    result["draftDiscardKind"] = json!(classification(&discard_error));
                    result["draftDiscardMessage"] = json!(discard_error.to_string());
                }
            }
            result["inFlight"] = Value::Null;
            save(journal, &result)?;
        }
        return Err(error);
    }

    let mut failures = Vec::new();
    let follow_start = complete_index
        .checked_add(1)
        .expect("Completion precedes follow-up records");
    for (offset, entry) in plan
        .iter()
        .filter(|entry| entry.requires_reopen)
        .enumerate()
    {
        let follow_index = follow_start
            .checked_add(offset)
            .expect("Follow-up indices fit within the operation collection");
        let thread = entry.thread_id.as_deref().unwrap_or_default();
        result["operations"][follow_index]["threadId"] = json!(thread);
        let reopened = effect(
            journal,
            &mut result,
            Some(follow_index),
            EffectKind::ReopenThread,
            || effects.reopen(thread).map(|()| Value::Null),
        );
        if let Err(error) = reopened {
            if classification(&error) == ss_ai_runtime::ErrorKind::JournalFailure
                || !result["inFlight"].is_null()
            {
                return Err(error);
            }
            failures.push(format!("thread '{thread}': {error}"));
        }
    }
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::io;
    use std::rc::Rc;
    use std::time::Duration;

    use super::{
        Effects, JOURNAL_SCHEMA_VERSION, Journal, check_prior_inner,
        check_prior_inner_with_recovery, execute_inner,
    };
    use crate::classification;
    use crate::error::fail;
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
            if self.fail_at == Some(self.writes) || failed_verification {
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
            }
            verification
        }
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
        fn reopen(&mut self, _: &str) -> Result<(), AppError> {
            self.call("reopen")
        }
        fn discard(&mut self) -> Result<(), AppError> {
            self.call("discard")
        }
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
        )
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
            ("verify_findings", ss_ai_runtime::ErrorKind::Service, true),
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
        check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true).unwrap();

        // Planned follow-up replies and thread reopens that never ran remain recoverable.
        let mut with_pending_follow_ups = journal.record.clone().unwrap();
        let operations = with_pending_follow_ups["operations"]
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
        operations.push(json!({
            "operation": "reopenThread",
            "findingId": "F2",
            "outcome": "pending",
            "anchor": null,
            "wasDowngraded": false,
            "threadId": null,
            "commentId": null,
            "message": null
        }));
        let mut pending_follow_ups_journal = Memory {
            record: Some(with_pending_follow_ups),
            ..Memory::default()
        };
        check_prior_inner_with_recovery(&mut pending_follow_ups_journal, &target("gitHub"), true)
            .unwrap();
    }

    #[test]
    fn discarded_draft_does_not_authorize_replies_or_uncertain_completion() {
        let prior = discarded_github_draft().record.unwrap();
        for outcome in ["succeeded", "ambiguous", "failed"] {
            let mut journal = Memory {
                record: Some(prior.clone()),
                ..Memory::default()
            };
            journal.record.as_mut().unwrap()["operations"][1]["operation"] = json!("reply");
            journal.record.as_mut().unwrap()["operations"][1]["threadId"] = json!("PRRT_existing");
            journal.record.as_mut().unwrap()["operations"][1]["outcome"] = json!(outcome);
            assert!(
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true).is_err(),
                "reply outcome {outcome} must remain blocked"
            );
        }

        for outcome in ["succeeded", "ambiguous", "failed"] {
            let mut record = prior.clone();
            record["operations"].as_array_mut().unwrap().push(json!({
                "operation": "reopenThread",
                "findingId": "f",
                "outcome": outcome,
                "anchor": null,
                "wasDowngraded": false,
                "threadId": "PRRT_existing",
                "commentId": null,
                "message": null
            }));
            let mut journal = Memory {
                record: Some(record),
                ..Memory::default()
            };
            let error =
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true).unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "reopenThread outcome {outcome} must be blocked by the recovery guard"
            );
        }

        for outcome in ["succeeded", "ambiguous"] {
            let mut journal = Memory {
                record: Some(prior.clone()),
                ..Memory::default()
            };
            journal.record.as_mut().unwrap()["operations"][3]["outcome"] = json!(outcome);
            assert!(
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true).is_err(),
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
        with_pending_readback["operations"][2]["receipt"] = matching_pending;
        let mut pending_readback_journal = Memory {
            record: Some(with_pending_readback),
            ..Memory::default()
        };
        check_prior_inner_with_recovery(&mut pending_readback_journal, &target("gitHub"), true)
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
        let mut contradictory_receipt = prior.clone();
        contradictory_receipt["operations"][2]["receipt"] = published_readback;
        let mut malformed_comments_top = prior.clone();
        malformed_comments_top["preCompletionVerification"] = non_array_comments;
        let mut missing_flag_top = prior.clone();
        missing_flag_top["preCompletionVerification"] = missing_comment_published;
        let mut conflicting_state_top = prior.clone();
        conflicting_state_top["preCompletionVerification"] = submitted_comment_state;
        let mut receipt_on_pending_completion = prior.clone();
        receipt_on_pending_completion["operations"][3]["receipt"] =
            json!({"reviewId": prior["reviewId"], "url": "https://github.com/o/r/pull/1#r"});
        let mut message_on_pending_completion = prior.clone();
        message_on_pending_completion["operations"][3]["message"] = json!("submission error");
        let mut non_pending_start_receipt = prior.clone();
        non_pending_start_receipt["operations"][0]["receipt"]["state"] = json!("COMMENTED");
        let mut pending_reply_with_thread = prior;
        pending_reply_with_thread["operations"]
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
                check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true).unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite
            );
        }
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
                check_prior_inner_with_recovery(&mut journal, &target(platform), true).is_err()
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
    fn contradictory_discard_fields_are_rejected_without_mutation() {
        let prior = discarded_github_draft().record.unwrap();
        let mut contradictory_success = prior.clone();
        contradictory_success["draftDiscardKind"] = json!("ambiguousWrite");
        let mut message_without_kind = prior.clone();
        message_without_kind["draftDiscarded"] = json!(false);
        message_without_kind["draftDiscardMessage"] = json!("delete refused");
        let mut kind_without_message = prior.clone();
        kind_without_message["draftDiscarded"] = json!(false);
        kind_without_message["draftDiscardKind"] = json!("ambiguousWrite");
        let mut empty_message = kind_without_message.clone();
        empty_message["draftDiscardMessage"] = json!(" ");
        let mut unknown_kind = kind_without_message.clone();
        unknown_kind["draftDiscardKind"] = json!("unknownKind");
        unknown_kind["draftDiscardMessage"] = json!("delete refused");
        let mut wrong_kind_type = kind_without_message.clone();
        wrong_kind_type["draftDiscardKind"] = json!(7);
        wrong_kind_type["draftDiscardMessage"] = json!("delete refused");
        let mut object_kind_type = kind_without_message.clone();
        object_kind_type["draftDiscardKind"] = json!({"ambiguousWrite":null});
        object_kind_type["draftDiscardMessage"] = json!("delete refused");
        let mut missing_kind = prior;
        missing_kind
            .as_object_mut()
            .unwrap()
            .remove("draftDiscardKind");

        for record in [
            contradictory_success,
            message_without_kind,
            kind_without_message,
            empty_message,
            unknown_kind,
            wrong_kind_type,
            object_kind_type,
            missing_kind,
        ] {
            let raw = to_vec(&record).unwrap();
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

        let error =
            check_prior_inner_with_recovery(&mut journal, &target("gitHub"), true).unwrap_err();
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
                .graphql_mutation("mutation { test }", &json!({}))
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
                            && operation["outcome"] == "ambiguous"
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
        let prior = json!({"schemaVersion": JOURNAL_SCHEMA_VERSION, "startedUtc":"2026-01-01T00:00:00Z",
        "platform":"gitHub","target": target("gitHub"),"pullRequestUrl":"https://github.com/acme/repo/pull/42",
        "sourceCommit":"head","mergeBaseCommit":"base","reviewId":null,"reviewUrl":null,
        "draftDiscarded":false,"draftDiscardKind":null,"draftDiscardMessage":null,"message":null,
        "preCompletionVerification":null,"verification":null,"inFlight":null,"status": "inProgress",
        "operations": [
            super::operation("startReview", None, &Value::Null, false),
            super::operation("verifyFindings", None, &Value::Null, false),
            super::operation("completeReview", None, &Value::Null, false)
        ]});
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
        let mut clean_refusal = prior;
        clean_refusal["status"] = json!("failed");
        clean_refusal["operations"][0]["outcome"] = json!("failed");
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
            assert_eq!(provider.calls.iter().any(|call| call == "discard"), !post);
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
                assert_eq!(provider.calls.iter().any(|call| call == "discard"), !post);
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
