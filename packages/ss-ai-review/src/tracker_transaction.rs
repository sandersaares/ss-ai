//! Tracker publication with durable, per-item creation intents.
#![allow(
    clippy::result_large_err,
    reason = "The application retains classified diagnostics"
)]
#![expect(
    clippy::indexing_slicing,
    reason = "Indexes address locally built or validated journal operations"
)]
#![cfg_attr(
    any(test, feature = "private-fuzz"),
    expect(
        clippy::self_named_module_files,
        reason = "The production transaction remains in its existing file while its offline harness has a separate module"
    )
)]

use std::collections::HashSet;
use std::path::Path;

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_runtime::FileTransaction;

use crate::error::fail;
use crate::json::required_optional;
use crate::target::Platform;
use crate::tracker_body::{AcceptedRewrite, BodyVerdict, adjudication_excerpts, compare_ado_body};
use crate::tracker_target::{TrackerTarget, azure_url_identity};
use crate::{TrackerPublicationItem, classification};

/// Separates native tracker journal records from legacy skill-produced records.
const JOURNAL_SCHEMA_VERSION: u64 = 2;

/// Names the mutually exclusive tracker transaction phases.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum TrackerStatus {
    InProgress,
    Failed,
    Succeeded,
    NeedsAdjudication,
    ResumeReady,
}

/// Identifies tracker operations whose receipts may affect external state.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum TrackerOperationKind {
    CreateItem,
    VerifyItems,
}

/// Records the provider-write evidence available for one operation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum TrackerOutcome {
    Pending,
    Succeeded,
    Failed,
    Ambiguous,
}

/// Binds an accepted Azure body deviation to its approved hashes.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AcceptedRewriteRecord {
    expected_body_hash: String,
    stored_body_hash: String,
}

/// Models one durable create or verification operation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TrackerOperationRecord {
    operation: TrackerOperationKind,
    #[serde(deserialize_with = "required_optional")]
    finding_id: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    title: Option<String>,
    outcome: TrackerOutcome,
    #[serde(deserialize_with = "required_optional")]
    item_id: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    item_node_id: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    url: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accepted_rewrite: Option<AcceptedRewriteRecord>,
}

/// Retains the exact evidence required for a human body-rewrite decision.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TrackerAdjudicationRecord {
    finding_id: String,
    item_id: String,
    title: String,
    expected_body_hash: String,
    stored_body_hash: String,
    #[serde(deserialize_with = "required_optional")]
    similarity: Option<f64>,
    first_difference: usize,
    sent_excerpt: String,
    stored_excerpt: String,
}

/// Models the complete tracker journal written by the native transaction.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TrackerJournalRecord {
    schema_version: u64,
    started_utc: String,
    platform: Platform,
    target: TrackerTarget,
    tracker_url: String,
    #[serde(deserialize_with = "required_optional")]
    work_item_type: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    area_path: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    description_field: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    parent_item_id: Option<String>,
    plan_hash: String,
    status: TrackerStatus,
    #[serde(deserialize_with = "required_optional")]
    message: Option<String>,
    operations: Vec<TrackerOperationRecord>,
    #[serde(deserialize_with = "required_optional")]
    verification: Option<Vec<Value>>,
    #[serde(deserialize_with = "required_optional")]
    adjudication: Option<TrackerAdjudicationRecord>,
}

#[cfg(any(test, feature = "private-fuzz"))]
pub use fuzz::fuzz_tracker_transaction;

/// Provider calls supplied by the composition root, which also performs preflight.
pub(crate) trait Effects {
    fn create(&mut self, item: &TrackerPublicationItem) -> Result<Value, AppError>;
    fn read(&mut self, receipt: &Value) -> Result<Value, AppError>;
    /// Pace subsequent creates according to provider requirements.
    fn wait_between_creates(&mut self) -> Result<(), AppError>;
}

/// Journal operations remain under the caller's retained transaction lock.
trait Journal {
    fn read(&mut self) -> Result<Option<Vec<u8>>, AppError>;
    fn write(&mut self, record: &Value) -> Result<(), AppError>;
}

impl Journal for FileTransaction<'_> {
    fn read(&mut self) -> Result<Option<Vec<u8>>, AppError> {
        self.read_bytes()
    }

    fn write(&mut self, record: &Value) -> Result<(), AppError> {
        self.write_bytes(&serde_json::to_vec_pretty(record)?)
    }
}

/// A person explicitly accepts exactly the item and bodies named here.
pub(crate) struct Acceptance<'a> {
    pub(crate) item_id: &'a str,
    pub(crate) expected_body_hash: &'a str,
    pub(crate) stored_body_hash: &'a str,
}

/// Checks a prior record before provider preflight, while retaining the lock.
pub(crate) fn check_prior(
    journal: &mut FileTransaction<'_>,
    target: &Value,
    acceptance: Option<&Acceptance<'_>>,
) -> Result<(), AppError> {
    check_prior_inner(journal, target, acceptance).map(|_| ())
}

/// Checks a prepared plan before destination preflight can contact a provider.
pub(crate) fn check_plan(
    journal: &mut FileTransaction<'_>,
    target: &Value,
    plan: &[TrackerPublicationItem],
    acceptance: Option<&Acceptance<'_>>,
) -> Result<(), AppError> {
    check_plan_inner(journal, target, plan, acceptance).map(|_| ())
}

/// Publishes prepared items with a lock acquired before provider preflight.
///
/// The caller must retain this same `FileTransaction` across `check_prior`,
/// destination preflight, and this call. Failed and paused outcomes must be
/// emitted before the command exits nonzero. No summary is filed remotely.
#[expect(
    clippy::too_many_arguments,
    reason = "Composition supplies the locked journal and prepared publication inputs"
)]
pub(crate) fn execute(
    journal: &mut FileTransaction<'_>,
    path: &Path,
    effects: &mut dyn Effects,
    target: &Value,
    state: &Value,
    plan: &[TrackerPublicationItem],
    summary: &str,
    started_utc: &str,
    acceptance: Option<&Acceptance<'_>>,
) -> Result<Value, AppError> {
    run(
        journal,
        path,
        effects,
        target,
        state,
        plan,
        summary,
        started_utc,
        acceptance,
    )
}

/// Checks the target through its own complete identity validation.
fn validate_target(target: &Value) -> Result<TrackerTarget, AppError> {
    let target: TrackerTarget = serde_json::from_value(target.clone()).map_err(|e| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Invalid tracker target: {e}"),
        )
    })?;
    target.validate()?;
    Ok(target)
}

/// Checks complete prepared input before any provider write.
fn preflight(
    target: &Value,
    state: &Value,
    plan: &[TrackerPublicationItem],
) -> Result<(), AppError> {
    validate_target(target)?;
    if !state.is_object() || state["platform"] != target["platform"] {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid tracker state",
        ));
    }
    if target["platform"] == "gitHub" {
        if !nonempty(&state["repositoryId"]) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Missing repository identity",
            ));
        }
    } else if ["workItemType", "areaPath", "descriptionField"]
        .iter()
        .any(|k| !nonempty(&state[*k]))
        || !(state["parent"].is_null() || nonempty(&state["parent"]["itemId"]))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid work item metadata",
        ));
    }
    validate_plan(plan)
}

/// Checks the whole ordered plan independently of live destination metadata.
fn validate_plan(plan: &[TrackerPublicationItem]) -> Result<(), AppError> {
    let mut ids = HashSet::new();
    for item in plan {
        if item.finding_id.trim().is_empty()
            || item.title.trim().is_empty()
            || item.body.trim().is_empty()
            || !ids.insert(item.finding_id.as_str())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid tracker publication plan",
            ));
        }
    }
    Ok(())
}

fn nonempty(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

/// Matches the PowerShell plan digest, including UTF-16 field lengths.
fn plan_hash(plan: &[TrackerPublicationItem]) -> String {
    let mut digest = Sha256::new();
    for item in plan {
        for field in [
            item.finding_id.as_str(),
            item.title.as_str(),
            item.body.as_str(),
        ] {
            digest.update(field.encode_utf16().count().to_string().as_bytes());
            digest.update(b":");
            digest.update(field.as_bytes());
        }
    }
    format!("{:x}", digest.finalize())
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// Deserializes the native journal and rejects incompatible schema versions.
fn parse_record(bytes: &[u8]) -> Result<TrackerJournalRecord, AppError> {
    let record: TrackerJournalRecord = serde_json::from_slice(bytes).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Malformed tracker publication journal: {error}"),
        )
    })?;
    if record.schema_version != JOURNAL_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Tracker publication journal uses an incompatible schema",
        ));
    }
    Ok(record)
}

/// Validates a constructed journal through the same typed boundary used on read.
fn validate_record(record: &Value) -> Result<(), AppError> {
    let parsed: TrackerJournalRecord = serde_json::from_value(record.clone()).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Invalid tracker publication journal: {error}"),
        )
    })?;
    if parsed.schema_version != JOURNAL_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Tracker publication journal uses an incompatible schema",
        ));
    }
    let mut created_item_ids = HashSet::new();
    if parsed
        .operations
        .iter()
        .filter(|operation| operation.outcome == TrackerOutcome::Succeeded)
        .filter_map(|operation| operation.item_id.as_deref())
        .any(|item_id| !created_item_ids.insert(item_id))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Tracker publication journal contains a duplicate provider item",
        ));
    }
    Ok(())
}

/// Ensures provider receipts cannot alter the tracker target represented in a read.
fn validate_record_target(record: &TrackerJournalRecord) -> Result<(), AppError> {
    let invalid = || {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Invalid tracker publication journal",
        )
    };
    record.target.validate().map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Invalid tracker publication journal target: {error}"),
        )
    })?;
    if record.platform != record.target.platform || record.tracker_url != record.target.web_url {
        return Err(invalid());
    }
    Ok(())
}

/// Loads a prior complete record and enforces the only allowed continuation.
fn check_prior_inner(
    journal: &mut dyn Journal,
    target: &Value,
    acceptance: Option<&Acceptance<'_>>,
) -> Result<Option<Value>, AppError> {
    let supplied_target = validate_target(target)?;
    let Some(bytes) = journal.read()? else {
        return if acceptance.is_some() {
            Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "No paused tracker publication",
            ))
        } else {
            Ok(None)
        };
    };
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let old = parse_record(bytes)?;
    validate_record_target(&old)?;
    if let Some(acceptance) = acceptance {
        if !old.target.matches(&supplied_target)?
            || !matches!(
                old.status,
                TrackerStatus::NeedsAdjudication | TrackerStatus::ResumeReady
            )
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Tracker publication is not paused for this target",
            ));
        }
        let (item_id, expected_body_hash, stored_body_hash) =
            if old.status == TrackerStatus::NeedsAdjudication {
                let adjudication = old.adjudication.as_ref().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "No tracker adjudication is available",
                    )
                })?;
                (
                    Some(adjudication.item_id.as_str()),
                    adjudication.expected_body_hash.as_str(),
                    adjudication.stored_body_hash.as_str(),
                )
            } else {
                old.operations
                    .iter()
                    .find(|operation| {
                        operation.item_id.as_deref() == Some(acceptance.item_id)
                            && operation.accepted_rewrite.is_some()
                    })
                    .and_then(|operation| operation.accepted_rewrite.as_ref())
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "No matching accepted rewrite",
                        )
                    })
                    .map(|accepted| {
                        (
                            None,
                            accepted.expected_body_hash.as_str(),
                            accepted.stored_body_hash.as_str(),
                        )
                    })?
            };
        let id_matches = item_id.is_none_or(|item_id| item_id == acceptance.item_id);
        if !id_matches
            || expected_body_hash != acceptance.expected_body_hash
            || stored_body_hash != acceptance.stored_body_hash
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Acceptance names a different item or body",
            ));
        }
        return Ok(Some(
            serde_json::to_value(old).expect("A typed tracker journal always serializes"),
        ));
    }
    let clean = old.status == TrackerStatus::Failed
        && old
            .operations
            .iter()
            .filter(|operation| operation.operation == TrackerOperationKind::CreateItem)
            .all(|operation| {
                matches!(
                    operation.outcome,
                    TrackerOutcome::Failed | TrackerOutcome::Pending
                )
            });
    if clean {
        Ok(None)
    } else {
        Err(fail(
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            "Prior tracker publication requires reconciliation or explicit adjudication",
        ))
    }
}

/// Binds a continuation to its complete, ordered approved plan.
fn validate_continuation_plan(
    record: &Value,
    plan: &[TrackerPublicationItem],
) -> Result<(), AppError> {
    if record["planHash"] != plan_hash(plan)
        || record["operations"].as_array().is_none_or(|ops| {
            ops.len().checked_sub(1) != Some(plan.len())
                || plan.iter().zip(ops).any(|(item, op)| {
                    op["findingId"].as_str() != Some(item.finding_id.as_str())
                        || op["title"].as_str() != Some(item.title.as_str())
                })
        })
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Continuation plan changed",
        ));
    }
    Ok(())
}

/// Performs all journal and plan checks that do not require provider access.
fn check_plan_inner(
    journal: &mut dyn Journal,
    target: &Value,
    plan: &[TrackerPublicationItem],
    acceptance: Option<&Acceptance<'_>>,
) -> Result<Option<Value>, AppError> {
    validate_plan(plan)?;
    let prior = check_prior_inner(journal, target, acceptance)?;
    if let Some(record) = &prior {
        validate_continuation_plan(record, plan)?;
    }
    Ok(prior)
}

/// Exercises the same local guard with an in-memory journal in composition tests.
#[cfg(test)]
pub(crate) fn check_plan_bytes(
    bytes: &[u8],
    target: &Value,
    plan: &[TrackerPublicationItem],
    acceptance: Option<&Acceptance<'_>>,
) -> Result<(), AppError> {
    let mut journal = ReadOnlyJournal(bytes);
    check_plan_inner(&mut journal, target, plan, acceptance).map(|_| ())
}

/// Produces a paused record for composition's local-preflight tests.
#[cfg(test)]
pub(crate) fn paused_fixture(
    target: &Value,
    state: &Value,
    plan: &[TrackerPublicationItem],
) -> Value {
    let mut record = new_record(target, state, plan, "2026-01-01T00:00:00Z");
    let first = &plan[0];
    let operation = &mut record["operations"][0];
    operation["outcome"] = json!("succeeded");
    operation["itemId"] = json!("1");
    operation["itemNodeId"] = json!("1");
    operation["url"] = json!("https://example.test/1");
    record["status"] = json!("needsAdjudication");
    record["adjudication"] = json!({
        "findingId":first.finding_id, "itemId":"1", "title":first.title,
        "expectedBodyHash":hash(&first.body),
        "storedBodyHash":hash("stored rewrite"), "similarity":null, "firstDifference":0,
        "sentExcerpt":"approved", "storedExcerpt":"stored"
    });
    record
}

/// Keeps composition tests independent of real filesystem resources.
#[cfg(test)]
struct ReadOnlyJournal<'a>(&'a [u8]);

#[cfg(test)]
impl Journal for ReadOnlyJournal<'_> {
    fn read(&mut self) -> Result<Option<Vec<u8>>, AppError> {
        Ok(Some(self.0.to_vec()))
    }

    fn write(&mut self, _: &Value) -> Result<(), AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Unexpected journal write",
        ))
    }
}

fn metadata(state: &Value, key: &str) -> Value {
    if key == "parentItemId" {
        state["parent"]["itemId"].clone()
    } else {
        state[key].clone()
    }
}

/// Builds the schema shared with the tracker publication command.
fn new_record(target: &Value, state: &Value, plan: &[TrackerPublicationItem], now: &str) -> Value {
    let mut operations: Vec<Value> = plan.iter().map(|item| json!({"operation":"createItem", "findingId":item.finding_id,
        "title":item.title, "outcome":"pending", "itemId":null, "itemNodeId":null, "url":null, "message":null})).collect();
    operations.push(
        json!({"operation":"verifyItems", "findingId":null, "title":null, "outcome":"pending",
        "itemId":null, "itemNodeId":null, "url":null, "message":null}),
    );
    json!({"schemaVersion":JOURNAL_SCHEMA_VERSION, "startedUtc":now, "platform":target["platform"], "target":target,
        "trackerUrl":target["webUrl"], "workItemType":metadata(state,"workItemType"),
        "areaPath":metadata(state,"areaPath"), "descriptionField":metadata(state,"descriptionField"),
        "parentItemId":metadata(state,"parentItemId"), "planHash":plan_hash(plan), "status":"inProgress",
        "message":null, "operations":operations, "verification":null, "adjudication":null})
}

/// Persists a complete record and stops dispatch immediately on failure.
fn save(journal: &mut dyn Journal, record: &Value) -> Result<(), AppError> {
    // Provider responses and preflight metadata also contribute to generated
    // records. Reject contradictions in every build before replacing the
    // durable recovery authority, rather than asserting on external data.
    validate_record(record).map_err(|e| {
        fail(
            ss_ai_runtime::ErrorKind::JournalFailure,
            format!("Cannot persist tracker journal: {e}"),
        )
    })?;
    journal.write(record).map_err(|e| {
        fail(
            ss_ai_runtime::ErrorKind::JournalFailure,
            format!("Cannot persist tracker journal: {e}"),
        )
    })
}

/// Describes created items even when a later operation failed.
fn outcome(record: &Value, path: &Path, summary: &str) -> Value {
    let ops = record["operations"]
        .as_array()
        .expect("constructed operations");
    let items: Vec<_> = ops.iter().filter(|op| op["operation"] == "createItem" && op["outcome"] == "succeeded")
        .map(|op| json!({"findingId":op["findingId"], "itemId":op["itemId"], "url":op["url"], "title":op["title"]})).collect();
    json!({"schemaVersion":1, "status":record["status"], "message":record["message"], "platform":record["platform"],
        "trackerUrl":record["trackerUrl"], "resultPath":path.to_string_lossy(), "publishedItemCount":items.len(),
        "failedOperationCount":ops.iter().filter(|op| op["outcome"] == "failed").count(),
        "ambiguousOperationCount":ops.iter().filter(|op| op["outcome"] == "ambiguous").count(),
        "summary":if record["status"] == "succeeded" { Some(summary) } else { None },
        "adjudication":record["adjudication"], "items":items})
}

/// Performs one readback, retaining exact evidence for a human decision.
fn verify(
    effects: &mut dyn Effects,
    record: &mut Value,
    plan: &[TrackerPublicationItem],
    index: usize,
) -> Result<Option<Value>, AppError> {
    let op = &record["operations"][index];
    let item = &plan[index];
    let actual = effects.read(op)?;
    if actual["itemId"] != op["itemId"]
        || actual["itemNodeId"] != op["itemNodeId"]
        || !same_item_url(&record["platform"], &actual["url"], &op["url"])
        || actual["title"].as_str() != Some(item.title.as_str())
        || !actual["body"].is_string()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Tracker readback identity, title, or body differs",
        ));
    }
    let approved = item.body.as_str();
    let stored = actual["body"].as_str().expect("validated body");
    if record["platform"] == "gitHub" {
        if approved != stored {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub stored a different body",
            ));
        }
    } else {
        if !actual["descriptionFormat"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("markdown"))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Azure DevOps stored a non-Markdown description",
            ));
        }
        let accepted = op.get("acceptedRewrite");
        let accepted_pair = accepted
            .filter(|a| {
                a["expectedBodyHash"] == hash(approved) && a["storedBodyHash"] == hash(stored)
            })
            .map(|_| AcceptedRewrite { approved, stored });
        let mut verdict = compare_ado_body(approved, stored, accepted_pair.as_ref());
        // An existing acceptance must not silently become a new adjudication.
        if accepted.is_some()
            && accepted_pair.is_none()
            && matches!(verdict, BodyVerdict::Adjudicate(_))
        {
            verdict = BodyVerdict::Reject;
        }
        match verdict {
            BodyVerdict::Match => {}
            BodyVerdict::Reject => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Stored description differs from approved or accepted body",
                ));
            }
            BodyVerdict::Adjudicate(deviation) => {
                let (sent_excerpt, stored_excerpt) =
                    adjudication_excerpts(approved, stored, deviation.first_difference);
                record["adjudication"] = json!({"findingId":item.finding_id, "itemId":actual["itemId"],
                    "title":item.title, "expectedBodyHash":hash(approved), "storedBodyHash":hash(stored),
                    "similarity":deviation.similarity, "firstDifference":deviation.first_difference,
                    "sentExcerpt":sent_excerpt, "storedExcerpt":stored_excerpt});
                record["status"] = json!("needsAdjudication");
                return Ok(None);
            }
        }
    }
    Ok(Some(
        json!({"findingId":item.finding_id, "itemId":actual["itemId"], "url":op["url"],
        "title":actual["title"], "descriptionFormat":actual["descriptionFormat"]}),
    ))
}

/// Compares Azure item URLs using the case-insensitive tracker identity.
fn same_item_url(platform: &Value, actual: &Value, expected: &Value) -> bool {
    if platform == "azureDevOps" {
        actual
            .as_str()
            .and_then(azure_url_identity)
            .zip(expected.as_str().and_then(azure_url_identity))
            .is_some_and(|(actual, expected)| actual == expected)
    } else {
        actual == expected
    }
}

/// Records readback failure separately from the durable creation receipt.
fn checked_verify(
    effects: &mut dyn Effects,
    record: &mut Value,
    plan: &[TrackerPublicationItem],
    index: usize,
) -> Result<Option<Value>, AppError> {
    let result = verify(effects, record, plan, index);
    if let Err(error) = &result {
        record["operations"][plan.len()]["outcome"] = json!("failed");
        record["operations"][plan.len()]["message"] = json!(error.to_string());
    }
    result
}

/// Executes only after the locked journal and complete prepared plan agree.
#[expect(
    clippy::too_many_arguments,
    reason = "The injected boundary mirrors the composition inputs"
)]
fn run(
    journal: &mut dyn Journal,
    path: &Path,
    effects: &mut dyn Effects,
    target: &Value,
    state: &Value,
    plan: &[TrackerPublicationItem],
    summary: &str,
    now: &str,
    acceptance: Option<&Acceptance<'_>>,
) -> Result<Value, AppError> {
    preflight(target, state, plan)?;
    if now.trim().is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Missing start time",
        ));
    }
    let prior = check_plan_inner(journal, target, plan, acceptance)?;
    let mut record = if let Some(mut old) = prior {
        if [
            "workItemType",
            "areaPath",
            "descriptionField",
            "parentItemId",
        ]
        .iter()
        .any(|key| {
            let current = metadata(state, key);
            if target["platform"] == "azureDevOps" && *key == "areaPath" {
                // Azure area names identify the same destination regardless of
                // casing, including the project spelling supplied at preflight.
                // Ref: packages/ss-ai/docs/design.md, "Tracker publication".
                old[*key]
                    .as_str()
                    .zip(current.as_str())
                    .is_none_or(|(prior, current)| prior.to_lowercase() != current.to_lowercase())
            } else {
                old[*key] != current
            }
        }) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Continuation tracker metadata changed",
            ));
        }
        let acceptance = acceptance.expect("prior continuation requires acceptance");
        if old["status"] == "needsAdjudication" {
            let ops = old["operations"]
                .as_array_mut()
                .expect("validated operations");
            let op = ops
                .iter_mut()
                .find(|op| op["itemId"] == acceptance.item_id)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Accepted item is absent",
                    )
                })?;
            op["acceptedRewrite"] = json!({"expectedBodyHash":acceptance.expected_body_hash, "storedBodyHash":acceptance.stored_body_hash});
            old["status"] = json!("resumeReady");
            old["adjudication"] = Value::Null;
            // Keep the accepted decision durable before the next creation
            // intent; a failed intent save can resume it, while a saved
            // ambiguous intent must be reconciled. Ref:
            // skills/ss-review/docs/implementation.md#tracker-publication.
            save(journal, &old)?;
        }
        old
    } else {
        let record = new_record(target, state, plan, now);
        save(journal, &record)?;
        record
    };

    let action = (|| -> Result<(), AppError> {
        let mut created = false;
        for (index, item) in plan.iter().enumerate() {
            if record["operations"][index]["outcome"] == "succeeded" {
                if checked_verify(effects, &mut record, plan, index)?.is_none() {
                    save(journal, &record)?;
                    return Ok(());
                }
                continue;
            }
            if created {
                effects.wait_between_creates()?;
            }
            // A crash after dispatch cannot prove that the service refused the
            // creation, so the durable intent must already forbid replay.
            record["status"] = json!("inProgress");
            record["operations"][index]["outcome"] = json!("ambiguous");
            save(journal, &record)?;
            let receipt = match effects.create(item) {
                Ok(receipt) => receipt,
                Err(error) => {
                    let definite = matches!(
                        classification(&error),
                        ss_ai_runtime::ErrorKind::PermissionDenied
                            | ss_ai_runtime::ErrorKind::Authentication
                            | ss_ai_runtime::ErrorKind::ValidationRefusal
                    ) || (target["platform"] == "gitHub"
                        && classification(&error) == ss_ai_runtime::ErrorKind::ExplicitRateLimited)
                        || (target["platform"] == "azureDevOps"
                            && classification(&error) == ss_ai_runtime::ErrorKind::RateLimited);
                    if definite {
                        record["operations"][index]["outcome"] = json!("failed");
                    }
                    record["operations"][index]["message"] = json!(error.to_string());
                    return Err(error);
                }
            };
            if !nonempty(&receipt["itemId"])
                || !nonempty(&receipt["itemNodeId"])
                || !nonempty(&receipt["url"])
            {
                // Preserve the returned evidence even though it cannot identify
                // a readback or prove that the creation did not happen.
                record["operations"][index]["receipt"] = receipt;
                return Err(fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    "Creation returned an incomplete identity",
                ));
            }
            for key in ["itemId", "itemNodeId", "url"] {
                record["operations"][index][key] = receipt[key].clone();
            }
            record["operations"][index]["outcome"] = json!("succeeded");
            save(journal, &record)?;
            created = true;
            if checked_verify(effects, &mut record, plan, index)?.is_none() {
                save(journal, &record)?;
                return Ok(());
            }
        }
        let mut verified = Vec::new();
        for index in 0..plan.len() {
            match checked_verify(effects, &mut record, plan, index)? {
                Some(item) => verified.push(item),
                None => {
                    save(journal, &record)?;
                    return Ok(());
                }
            }
        }
        record["operations"][plan.len()]["outcome"] = json!("succeeded");
        record["verification"] = json!(verified);
        record["status"] = json!("succeeded");
        save(journal, &record)
    })();

    if let Err(error) = action {
        if classification(&error) == ss_ai_runtime::ErrorKind::JournalFailure {
            // A failed persistence attempt ends dispatch. Keep the last durable
            // record as the recovery authority; this diagnostic is not another
            // transition and must not trigger the ordinary failure save.
            record["status"] = json!(ss_ai_runtime::ErrorKind::JournalFailure);
            record["message"] = json!(error.to_string());
            return Ok(outcome(&record, path, summary));
        }
        record["status"] = json!("failed");
        record["adjudication"] = Value::Null;
        record["message"] = json!(error.to_string());
        if let Err(write_error) = save(journal, &record) {
            record["status"] = json!(ss_ai_runtime::ErrorKind::JournalFailure);
            record["message"] = json!(format!("{error}; {write_error}"));
        }
    }
    Ok(outcome(&record, path, summary))
}

#[cfg(any(test, feature = "private-fuzz"))]
mod fuzz;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "Test fixtures and their operation counts are small and bounded"
)]
mod tests {
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;

    use ohno::AppError;
    use serde_json::{Value, json};

    use super::{Acceptance, Effects, Journal, check_prior_inner, plan_hash, run};
    use crate::TrackerPublicationItem;
    use crate::error::fail;

    /// Simulates atomic replacement and deterministic interruption at any write.
    #[derive(Default)]
    struct Memory {
        bytes: Option<Vec<u8>>,
        writes: usize,
        fail_at: Option<usize>,
        observed: Rc<RefCell<Vec<Value>>>,
    }

    impl Journal for Memory {
        fn read(&mut self) -> Result<Option<Vec<u8>>, AppError> {
            Ok(self.bytes.clone())
        }
        fn write(&mut self, record: &Value) -> Result<(), AppError> {
            self.writes += 1;
            if self.fail_at == Some(self.writes) {
                return Err(fail(ss_ai_runtime::ErrorKind::Io, "write failed"));
            }
            self.bytes = Some(serde_json::to_vec(record).unwrap());
            self.observed.borrow_mut().push(record.clone());
            Ok(())
        }
    }

    /// Captures effect order and checks durable intent and receipt boundaries.
    #[derive(Default)]
    struct Provider {
        calls: Vec<String>,
        observed: Rc<RefCell<Vec<Value>>>,
        records: Vec<Value>,
        fail_create: Option<ss_ai_runtime::ErrorKind>,
        fail_after: usize,
        fail_read: bool,
        incomplete_receipt: bool,
        rewrite: bool,
        changed: bool,
        duplicate_id: bool,
    }

    impl Effects for Provider {
        fn create(&mut self, item: &TrackerPublicationItem) -> Result<Value, AppError> {
            let current = self.observed.borrow();
            let record = current.last().unwrap();
            let op = record["operations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|op| op["findingId"].as_str() == Some(item.finding_id.as_str()))
                .unwrap();
            assert_eq!(op["outcome"], "ambiguous");
            drop(current);
            self.calls.push(format!("create {}", item.finding_id));
            if let Some(kind) = self
                .fail_create
                .filter(|_| self.records.len() >= self.fail_after)
            {
                return Err(fail(kind, "creation failed"));
            }
            let id = if self.duplicate_id && !self.records.is_empty() {
                "1".to_owned()
            } else {
                (self.records.len() + 1).to_string()
            };
            let body = if self.rewrite && self.records.is_empty() {
                format!("{}!", item.body)
            } else {
                item.body.clone()
            };
            let record = json!({"itemId":id, "itemNodeId":id, "url":format!("https://example.test/{id}"),
                "title":item.title, "body":body, "descriptionFormat":"Markdown"});
            self.records.push(record.clone());
            if self.incomplete_receipt {
                Ok(json!({"itemId":id, "itemNodeId":id, "title":item.title, "body":body}))
            } else {
                Ok(record)
            }
        }
        fn read(&mut self, receipt: &Value) -> Result<Value, AppError> {
            let current = self.observed.borrow();
            assert!(
                current.last().unwrap()["operations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|op| op["itemId"] == receipt["itemId"] && op["outcome"] == "succeeded")
            );
            drop(current);
            self.calls
                .push(format!("read {}", receipt["itemId"].as_str().unwrap()));
            if self.fail_read {
                return Err(fail(ss_ai_runtime::ErrorKind::Service, "read failed"));
            }
            let mut item = self
                .records
                .iter()
                .find(|r| r["itemId"] == receipt["itemId"])
                .unwrap()
                .clone();
            if self.changed && item["itemId"] == "1" {
                item["body"] = json!("changed");
            }
            Ok(item)
        }
        fn wait_between_creates(&mut self) -> Result<(), AppError> {
            self.calls.push("wait".into());
            Ok(())
        }
    }

    fn target(platform: &str) -> Value {
        if platform == "gitHub" {
            json!({"platform":"gitHub","collectionUrl":null,"organization":"org","project":null,
                "repository":"repo","webUrl":"https://github.com/org/repo/issues"})
        } else {
            json!({"platform":"azureDevOps","collectionUrl":"https://dev.azure.com/org","organization":"org",
                "project":"Project","repository":null,"webUrl":"https://dev.azure.com/org/Project/_workitems"})
        }
    }
    fn state(platform: &str) -> Value {
        if platform == "gitHub" {
            json!({"platform":"gitHub","repositoryId":"repo-id"})
        } else {
            json!({"platform":"azureDevOps","workItemType":"Bug","areaPath":"Project",
            "descriptionField":"System.Description","parent":null})
        }
    }
    fn plan() -> Vec<TrackerPublicationItem> {
        vec![
            TrackerPublicationItem::new(
                "first",
                "First",
                "A finding with enough approved text to compare accurately.",
            ),
            TrackerPublicationItem::new("second", "Second", "Another finding."),
        ]
    }
    fn call(
        journal: &mut Memory,
        effects: &mut Provider,
        platform: &str,
        plan: &[TrackerPublicationItem],
        acceptance: Option<&Acceptance<'_>>,
    ) -> Result<Value, AppError> {
        run(
            journal,
            Path::new("result.json"),
            effects,
            &target(platform),
            &state(platform),
            plan,
            "summary",
            "2026-01-01T00:00:00Z",
            acceptance,
        )
    }
    fn setup() -> (Memory, Provider) {
        let journal = Memory::default();
        let provider = Provider {
            observed: Rc::clone(&journal.observed),
            ..Provider::default()
        };
        (journal, provider)
    }

    #[test]
    fn publishes_one_item_at_a_time_and_returns_summary_only_after_final_readback() {
        for platform in ["gitHub", "azureDevOps"] {
            let (mut journal, mut provider) = setup();
            let result = call(&mut journal, &mut provider, platform, &plan(), None).unwrap();
            assert_eq!(result["status"], "succeeded");
            assert_eq!(result["summary"], "summary");
            assert_eq!(result["publishedItemCount"], 2);
            super::validate_record(
                &serde_json::from_slice::<Value>(journal.bytes.as_ref().unwrap()).unwrap(),
            )
            .unwrap();
            assert_eq!(
                provider.calls,
                [
                    "create first",
                    "read 1",
                    "wait",
                    "create second",
                    "read 2",
                    "read 1",
                    "read 2"
                ]
            );
            _ = check_prior_inner(&mut journal, &target(platform), None).unwrap_err();
        }
    }

    #[test]
    fn each_failed_journal_write_prevents_further_effects_and_replay() {
        let (mut baseline, mut provider) = setup();
        call(&mut baseline, &mut provider, "gitHub", &plan(), None).unwrap();
        for failure in 2..=baseline.writes {
            let (mut journal, mut provider) = setup();
            journal.fail_at = Some(failure);
            let result = call(&mut journal, &mut provider, "gitHub", &plan(), None).unwrap();
            assert_eq!(result["status"], "journalFailure", "{failure}");
            _ = check_prior_inner(&mut journal, &target("gitHub"), None)
                .expect_err(&format!("write {failure} must block replay"));
        }
        let (mut journal, mut provider) = setup();
        journal.fail_at = Some(1);
        _ = call(&mut journal, &mut provider, "gitHub", &plan(), None).unwrap_err();
        assert!(provider.calls.is_empty());
    }

    #[test]
    fn contradictory_provider_receipt_preserves_the_durable_creation_intent() {
        let (mut journal, mut provider) = setup();
        provider.duplicate_id = true;
        let result = call(&mut journal, &mut provider, "gitHub", &plan(), None).unwrap();
        assert_eq!(result["status"], "journalFailure");
        let record: Value = serde_json::from_slice(journal.bytes.as_ref().unwrap()).unwrap();
        super::validate_record(&record).unwrap();
        assert_eq!(record["operations"][0]["outcome"], "succeeded");
        assert_eq!(record["operations"][1]["outcome"], "ambiguous");
        assert_eq!(
            provider.calls,
            ["create first", "read 1", "wait", "create second"]
        );
        _ = check_prior_inner(&mut journal, &target("gitHub"), None).unwrap_err();
    }

    #[test]
    fn incomplete_provider_identity_persists_its_receipt_and_blocks_replay() {
        let (mut journal, mut provider) = setup();
        provider.incomplete_receipt = true;

        let result = call(&mut journal, &mut provider, "gitHub", &plan(), None).unwrap();

        assert_eq!(result["status"], "failed");
        assert_eq!(result["ambiguousOperationCount"], 1);
        let record: Value = serde_json::from_slice(journal.bytes.as_ref().unwrap()).unwrap();
        super::validate_record(&record).unwrap();
        assert_eq!(record["operations"][0]["outcome"], "ambiguous");
        assert_eq!(
            record["operations"][0]["receipt"],
            json!({
                "itemId": "1",
                "itemNodeId": "1",
                "title": "First",
                "body": "A finding with enough approved text to compare accurately."
            })
        );
        assert_eq!(provider.calls, ["create first"]);
        let error = check_prior_inner(&mut journal, &target("gitHub"), None).unwrap_err();
        assert_eq!(
            crate::classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
    }

    #[test]
    fn contradictory_generated_metadata_is_not_persisted_or_dispatched() {
        let (mut journal, mut provider) = setup();
        let mut state = state("gitHub");
        state["workItemType"] = json!({"unexpected": true});
        let error = run(
            &mut journal,
            Path::new("result.json"),
            &mut provider,
            &target("gitHub"),
            &state,
            &plan(),
            "summary",
            "now",
            None,
        )
        .unwrap_err();
        assert_eq!(
            crate::classification(&error),
            ss_ai_runtime::ErrorKind::JournalFailure
        );
        assert!(journal.bytes.is_none());
        assert!(provider.calls.is_empty());
    }

    #[test]
    fn bounded_offline_transaction_harness_covers_scripted_transitions() {
        for data in [
            vec![0, 3, 0, 0],
            vec![1, 3, 0, 0, 8, 0, 0, 8, 0, 0, 8],
            vec![0, 3, 1, 4, 0, 0, 2],
            vec![1, 2, 0, 3, 1],
        ] {
            super::fuzz_tracker_transaction(&data);
        }
    }

    #[test]
    fn ambiguous_failure_blocks_retry_but_proven_refusal_allows_it() {
        for (kind, retry) in [
            (ss_ai_runtime::ErrorKind::AmbiguousWrite, false),
            (ss_ai_runtime::ErrorKind::PermissionDenied, true),
            (ss_ai_runtime::ErrorKind::ValidationRefusal, true),
        ] {
            let (mut journal, mut provider) = setup();
            provider.fail_create = Some(kind);
            let result = call(&mut journal, &mut provider, "gitHub", &plan(), None).unwrap();
            assert_eq!(result["status"], "failed");
            assert!(result["summary"].is_null());
            assert_eq!(
                check_prior_inner(&mut journal, &target("gitHub"), None).is_ok(),
                retry
            );
        }
    }

    #[test]
    fn partial_outcomes_keep_acknowledged_items_and_do_not_replay() {
        let (mut journal, mut provider) = setup();
        provider.fail_create = Some(ss_ai_runtime::ErrorKind::PermissionDenied);
        provider.fail_after = 1;
        let result = call(&mut journal, &mut provider, "gitHub", &plan(), None).unwrap();
        assert_eq!(result["status"], "failed");
        assert_eq!(result["publishedItemCount"], 1);
        assert_eq!(result["items"][0]["itemId"], "1");
        assert!(result["summary"].is_null());
        _ = check_prior_inner(&mut journal, &target("gitHub"), None).unwrap_err();
        let (mut journal, mut provider) = setup();
        provider.fail_read = true;
        let result = call(&mut journal, &mut provider, "gitHub", &plan(), None).unwrap();
        assert_eq!(result["publishedItemCount"], 1);
        assert_eq!(provider.calls, ["create first", "read 1"]);
        _ = check_prior_inner(&mut journal, &target("gitHub"), None).unwrap_err();
    }

    #[test]
    fn an_interrupted_accepted_decision_can_resume_but_a_new_intent_cannot() {
        let (mut journal, mut provider) = setup();
        provider.rewrite = true;
        let paused = call(&mut journal, &mut provider, "azureDevOps", &plan(), None).unwrap();
        let a = &paused["adjudication"];
        let decision = Acceptance {
            item_id: "1",
            expected_body_hash: a["expectedBodyHash"].as_str().unwrap(),
            stored_body_hash: a["storedBodyHash"].as_str().unwrap(),
        };
        // The accepted decision is durable; the next attempted intent cannot be.
        journal.fail_at = Some(journal.writes + 2);
        let failed = call(
            &mut journal,
            &mut provider,
            "azureDevOps",
            &plan(),
            Some(&decision),
        )
        .unwrap();
        assert_eq!(failed["status"], "journalFailure");
        journal.fail_at = None;
        assert_eq!(
            check_prior_inner(&mut journal, &target("azureDevOps"), Some(&decision))
                .unwrap()
                .unwrap()["status"],
            "resumeReady"
        );
        let resumed = call(
            &mut journal,
            &mut provider,
            "azureDevOps",
            &plan(),
            Some(&decision),
        )
        .unwrap();
        assert_eq!(resumed["status"], "succeeded");
        assert_eq!(
            provider
                .calls
                .iter()
                .filter(|call| *call == "create first")
                .count(),
            1
        );
    }

    #[test]
    fn continuation_rejects_changed_target_metadata_and_body_hashes() {
        let (mut journal, mut provider) = setup();
        provider.rewrite = true;
        let paused = call(&mut journal, &mut provider, "azureDevOps", &plan(), None).unwrap();
        let a = &paused["adjudication"];
        let expected = a["expectedBodyHash"].as_str().unwrap();
        let stored = a["storedBodyHash"].as_str().unwrap();
        let wrong = Acceptance {
            item_id: "1",
            expected_body_hash: stored,
            stored_body_hash: expected,
        };
        _ = call(
            &mut journal,
            &mut provider,
            "azureDevOps",
            &plan(),
            Some(&wrong),
        )
        .unwrap_err();
        let decision = Acceptance {
            item_id: "1",
            expected_body_hash: expected,
            stored_body_hash: stored,
        };
        let mut metadata = state("azureDevOps");
        metadata["areaPath"] = json!("Project\\Other");
        _ = run(
            &mut journal,
            Path::new("result.json"),
            &mut provider,
            &target("azureDevOps"),
            &metadata,
            &plan(),
            "summary",
            "now",
            Some(&decision),
        )
        .unwrap_err();
        let mut other = target("azureDevOps");
        other["organization"] = json!("different");
        other["collectionUrl"] = json!("https://dev.azure.com/different");
        other["webUrl"] = json!("https://dev.azure.com/different/Project/_workitems");
        _ = check_prior_inner(&mut journal, &other, Some(&decision)).unwrap_err();
        assert_eq!(provider.calls, ["create first", "read 1"]);
    }

    #[test]
    fn continuation_matches_case_insensitive_tracker_coordinates() {
        let (mut journal, mut provider) = setup();
        provider.rewrite = true;
        let paused = call(&mut journal, &mut provider, "azureDevOps", &plan(), None).unwrap();
        let adjudication = &paused["adjudication"];
        let acceptance = Acceptance {
            item_id: "1",
            expected_body_hash: adjudication["expectedBodyHash"].as_str().unwrap(),
            stored_body_hash: adjudication["storedBodyHash"].as_str().unwrap(),
        };
        let mut same_tracker = target("azureDevOps");
        same_tracker["organization"] = json!("ORG");
        same_tracker["project"] = json!("pROJECT");
        same_tracker["collectionUrl"] = json!("https://dev.azure.com/ORG");
        same_tracker["webUrl"] = json!("https://dev.azure.com/ORG/pROJECT/_workitems");
        let expected_url = "https://dev.azure.com/org/Project/_workitems/edit/1";
        let actual_url = "https://dev.azure.com/ORG/Project/_workitems/edit/1";
        let mut saved: Value = serde_json::from_slice(journal.bytes.as_ref().unwrap()).unwrap();
        saved["operations"][0]["url"] = json!(expected_url);
        journal.bytes = Some(serde_json::to_vec(&saved).unwrap());
        provider.records[0]["url"] = json!(actual_url);

        let mut different_collection = same_tracker.clone();
        different_collection["collectionUrl"] = json!("https://dev.azure.com/ORG/other");
        different_collection["webUrl"] =
            json!("https://dev.azure.com/ORG/other/pROJECT/_workitems");
        _ = super::validate_target(&different_collection).unwrap();
        _ = check_prior_inner(&mut journal, &different_collection, Some(&acceptance)).unwrap_err();

        let result = run(
            &mut journal,
            Path::new("result.json"),
            &mut provider,
            &same_tracker,
            &state("azureDevOps"),
            &plan(),
            "summary",
            "2026-01-01T00:00:00Z",
            Some(&acceptance),
        )
        .unwrap();
        assert_eq!(result["status"], "succeeded");
        assert_eq!(result["items"][0]["url"], expected_url);
        assert_eq!(
            &provider.calls[..4],
            ["create first", "read 1", "read 1", "create second"]
        );
    }

    #[test]
    fn readback_failure_preserves_created_identity_and_forbids_replay() {
        for platform in ["gitHub", "azureDevOps"] {
            let (mut journal, mut provider) = setup();
            provider.fail_read = true;
            let result = call(&mut journal, &mut provider, platform, &plan(), None).unwrap();
            assert_eq!(result["status"], "failed");
            let saved: Value = serde_json::from_slice(journal.bytes.as_ref().unwrap()).unwrap();
            assert_eq!(saved["operations"][0]["itemId"], "1");
            assert_eq!(saved["operations"][0]["url"], "https://example.test/1");
            let calls = provider.calls.clone();
            _ = call(&mut journal, &mut provider, platform, &plan(), None).unwrap_err();
            assert_eq!(provider.calls, calls);
        }
    }

    #[test]
    fn continuation_accepts_only_case_changes_to_azure_area_paths() {
        for area in ["Project", "Project\\Prøduct\\Area"] {
            let (mut journal, mut provider) = setup();
            provider.rewrite = true;
            let mut initial_state = state("azureDevOps");
            initial_state["areaPath"] = json!(area);
            let paused = run(
                &mut journal,
                Path::new("result.json"),
                &mut provider,
                &target("azureDevOps"),
                &initial_state,
                &plan(),
                "summary",
                "now",
                None,
            )
            .unwrap();
            let adjudication = &paused["adjudication"];
            let acceptance = Acceptance {
                item_id: "1",
                expected_body_hash: adjudication["expectedBodyHash"].as_str().unwrap(),
                stored_body_hash: adjudication["storedBodyHash"].as_str().unwrap(),
            };
            let bytes = journal.bytes.clone();
            let writes = journal.writes;
            let calls = provider.calls.clone();
            let mut resumed_state = initial_state;
            resumed_state["areaPath"] = json!(format!("{area}\\Other"));
            let error = run(
                &mut journal,
                Path::new("result.json"),
                &mut provider,
                &target("azureDevOps"),
                &resumed_state,
                &plan(),
                "summary",
                "now",
                Some(&acceptance),
            )
            .unwrap_err();
            assert_eq!(
                crate::classification(&error),
                ss_ai_runtime::ErrorKind::InvalidState
            );
            assert_eq!(journal.bytes, bytes);
            assert_eq!(journal.writes, writes);
            assert_eq!(provider.calls, calls);

            resumed_state["areaPath"] = json!(area.to_uppercase());
            let resumed = run(
                &mut journal,
                Path::new("result.json"),
                &mut provider,
                &target("azureDevOps"),
                &resumed_state,
                &plan(),
                "summary",
                "now",
                Some(&acceptance),
            )
            .unwrap();
            assert_eq!(resumed["status"], "succeeded");
            let saved: Value = serde_json::from_slice(journal.bytes.as_ref().unwrap()).unwrap();
            assert_eq!(saved["areaPath"], area);
            assert_eq!(
                &provider.calls[..4],
                ["create first", "read 1", "read 1", "create second"]
            );
        }
    }

    #[test]
    fn azure_item_url_identity_decodes_case_insensitive_path_segments() {
        let platform = json!("azureDevOps");
        let actual = json!("https://dev.azure.com/ORG/Pr%C3%98JECT/_WORKITEMS/EDIT/1");
        let expected = json!("https://dev.azure.com/org/Pr%C3%B8ject/_workitems/edit/1");
        assert!(super::same_item_url(&platform, &actual, &expected));

        let different_project =
            json!("https://dev.azure.com/org/Another%20Project/_workitems/edit/1");
        assert!(!super::same_item_url(
            &platform,
            &actual,
            &different_project
        ));
    }

    #[test]
    fn local_plan_check_rejects_changes_before_provider_access() {
        let (mut journal, mut provider) = setup();
        provider.rewrite = true;
        let paused = call(&mut journal, &mut provider, "azureDevOps", &plan(), None).unwrap();
        let adjudication = &paused["adjudication"];
        let acceptance = Acceptance {
            item_id: "1",
            expected_body_hash: adjudication["expectedBodyHash"].as_str().unwrap(),
            stored_body_hash: adjudication["storedBodyHash"].as_str().unwrap(),
        };
        let target = target("azureDevOps");
        let mut variants = Vec::new();
        let mut body = plan();
        body[1].body = "different".to_owned();
        variants.push(body);
        let mut title = plan();
        title[1].title = "different".to_owned();
        variants.push(title);
        let mut finding = plan();
        finding[1].finding_id = "different".to_owned();
        variants.push(finding);
        let mut reordered = plan();
        reordered.reverse();
        variants.push(reordered);
        let calls = provider.calls.len();
        let writes = journal.writes;
        for variant in variants {
            _ = super::check_plan_inner(&mut journal, &target, &variant, Some(&acceptance))
                .unwrap_err();
            assert_eq!(provider.calls.len(), calls);
            assert_eq!(journal.writes, writes);
        }
        _ = super::check_plan_inner(&mut journal, &target, &plan(), Some(&acceptance)).unwrap();
        let mut fixture = super::paused_fixture(&target, &state("azureDevOps"), &plan());
        fixture["adjudication"]["similarity"] = json!(0.995);
        let evidence = &fixture["adjudication"];
        let item_id = evidence["itemId"].as_str().unwrap().to_owned();
        let expected = evidence["expectedBodyHash"].as_str().unwrap().to_owned();
        let stored = evidence["storedBodyHash"].as_str().unwrap().to_owned();
        let acceptance = Acceptance {
            item_id: &item_id,
            expected_body_hash: &expected,
            stored_body_hash: &stored,
        };
        super::check_plan_bytes(
            &serde_json::to_vec(&fixture).unwrap(),
            &target,
            &plan(),
            Some(&acceptance),
        )
        .unwrap();
        fixture["adjudication"]["similarity"] = json!({"$serde_json::private::Number":"0.995"});
        _ = super::check_plan_bytes(
            &serde_json::to_vec(&fixture).unwrap(),
            &target,
            &plan(),
            Some(&acceptance),
        )
        .unwrap_err();
    }

    #[test]
    fn continuation_requires_explicit_exact_binding_and_rereads_before_creating() {
        let (mut journal, mut provider) = setup();
        provider.rewrite = true;
        let paused = call(&mut journal, &mut provider, "azureDevOps", &plan(), None).unwrap();
        assert_eq!(paused["status"], "needsAdjudication");
        super::validate_record(
            &serde_json::from_slice::<Value>(journal.bytes.as_ref().unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(paused["publishedItemCount"], 1);
        assert!(paused["summary"].is_null());
        let adjudication = &paused["adjudication"];
        let expected = adjudication["expectedBodyHash"].as_str().unwrap();
        let stored = adjudication["storedBodyHash"].as_str().unwrap();
        let bad = Acceptance {
            item_id: "2",
            expected_body_hash: expected,
            stored_body_hash: stored,
        };
        _ = call(
            &mut journal,
            &mut provider,
            "azureDevOps",
            &plan(),
            Some(&bad),
        )
        .unwrap_err();
        let good = Acceptance {
            item_id: "1",
            expected_body_hash: expected,
            stored_body_hash: stored,
        };
        let mut changed_plan = plan();
        changed_plan[1].body = "different".to_owned();
        _ = call(
            &mut journal,
            &mut provider,
            "azureDevOps",
            &changed_plan,
            Some(&good),
        )
        .unwrap_err();
        provider.changed = true;
        let failed = call(
            &mut journal,
            &mut provider,
            "azureDevOps",
            &plan(),
            Some(&good),
        )
        .unwrap();
        assert_eq!(failed["status"], "failed");
        assert_eq!(
            provider
                .calls
                .iter()
                .filter(|call| *call == "create second")
                .count(),
            0
        );

        let (mut journal, mut provider) = setup();
        provider.rewrite = true;
        let paused = call(&mut journal, &mut provider, "azureDevOps", &plan(), None).unwrap();
        let a = &paused["adjudication"];
        let good = Acceptance {
            item_id: "1",
            expected_body_hash: a["expectedBodyHash"].as_str().unwrap(),
            stored_body_hash: a["storedBodyHash"].as_str().unwrap(),
        };
        let result = call(
            &mut journal,
            &mut provider,
            "azureDevOps",
            &plan(),
            Some(&good),
        )
        .unwrap();
        assert_eq!(result["status"], "succeeded");
        assert_eq!(
            &provider.calls[..4],
            ["create first", "read 1", "read 1", "create second"]
        );
    }

    #[test]
    fn legacy_paused_record_is_rejected_without_changing_the_journal() {
        let (mut journal, mut provider) = setup();
        provider.rewrite = true;
        let paused = call(&mut journal, &mut provider, "azureDevOps", &plan(), None).unwrap();
        let a = &paused["adjudication"];
        let acceptance = Acceptance {
            item_id: "1",
            expected_body_hash: a["expectedBodyHash"].as_str().unwrap(),
            stored_body_hash: a["storedBodyHash"].as_str().unwrap(),
        };
        let native: Value = serde_json::from_slice(journal.bytes.as_ref().unwrap()).unwrap();
        let mut legacy = native.clone();
        legacy["schemaVersion"] = json!(1);
        legacy["adjudication"]
            .as_object_mut()
            .unwrap()
            .remove("firstDifference");
        let mut incomplete_native = native;
        incomplete_native["adjudication"]
            .as_object_mut()
            .unwrap()
            .remove("firstDifference");
        for record in [legacy, incomplete_native] {
            let bytes = serde_json::to_vec(&record).unwrap();
            journal.bytes = Some(bytes.clone());
            _ = check_prior_inner(&mut journal, &target("azureDevOps"), Some(&acceptance))
                .unwrap_err();
            assert_eq!(journal.bytes.as_deref(), Some(bytes.as_slice()));
        }
        assert_eq!(provider.calls, ["create first", "read 1"]);
    }

    #[test]
    fn plan_hash_counts_utf16_units_and_preserves_field_boundaries() {
        let first = vec![TrackerPublicationItem::new("a", "😀", "b")];
        let second = vec![TrackerPublicationItem::new("a", "😀b", "")];
        assert_eq!(plan_hash(&first), super::hash("1:a2:😀1:b"));
        assert_ne!(plan_hash(&first), plan_hash(&second));
    }
}
