//! Strict, shared input-cost records.
#![allow(
    clippy::indexing_slicing,
    reason = "Record shapes are validated before indexing their fields"
)]

use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf, absolute};
use std::str::FromStr;

use jiff::Timestamp;
use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_runtime::{Clock, FileTransaction, fail, read_bytes};

use crate::json::parse_text;

/// Names in the input diagnostics schema; unknown counters are not extensible.
const COUNTERS: [&str; 6] = [
    "setupCalls",
    "repeatedSetupCalls",
    "documentReadCalls",
    "firstReadFailures",
    "malformedQueryFailures",
    "cursorRestarts",
];

/// Keeps malformed diagnostics distinguishable inside this crate.
#[ohno::error]
#[display("{message}")]
pub(crate) struct MalformedDiagnostics {
    message: String,
}

/// Summarizes diagnostics while preserving whether evidence was present.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_structs,
    reason = "This application-internal summary has a fixed public wire contract"
)]
pub struct DiagnosticsSummary {
    /// Whether at least one input diagnostics record was present.
    pub present: bool,
    /// Number of input diagnostics records combined into the result.
    pub record_count: usize,
    /// Validated aggregate diagnostics record.
    pub value: Value,
}

/// Closed assignment shape used only to authorize diagnostics collection.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "The closed projection deserializes the complete assignment authority"
)]
struct AssignmentAuthority {
    schema_version: u32,
    phase: AssignmentPhase,
    resume: bool,
    #[serde(deserialize_with = "required_nullable")]
    source_root: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    source_generation: Option<u64>,
    #[serde(deserialize_with = "required_nullable")]
    pinned_commit: Option<String>,
    diagnostics_path: String,
    #[serde(deserialize_with = "required_nullable")]
    context_path: Option<String>,
    #[serde(default)]
    group_id: Option<String>,
    #[serde(default)]
    manifest_path: Option<String>,
    #[serde(default)]
    shard_manifest_path: Option<String>,
    #[serde(default)]
    shard_id: Option<String>,
    #[serde(default)]
    reviewer_id: Option<String>,
    #[serde(default)]
    progress_path: Option<String>,
    #[serde(default)]
    writeup_id: Option<String>,
    #[serde(default)]
    staging_path: Option<String>,
    #[serde(default)]
    candidates_path: Option<String>,
    #[serde(default)]
    cluster_indices: Option<Vec<usize>>,
    #[serde(default)]
    component_id: Option<String>,
    #[serde(default)]
    grouped: Option<bool>,
    #[serde(default)]
    oversized_component: Option<bool>,
    #[serde(default)]
    component_cluster_count: Option<usize>,
    #[serde(default)]
    component_finding_count: Option<usize>,
    #[serde(default)]
    requires_coordinator_reconciliation: Option<bool>,
    #[serde(default)]
    finding_artifact_paths: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    continuation_path: Option<String>,
    #[serde(default)]
    source_snapshot_path: Option<String>,
    #[serde(default)]
    queue_path: Option<String>,
    documents: Vec<AssignmentDocumentAuthority>,
}

/// Worker phases that distinguish explicit assignments from dispatched work.
#[derive(Deserialize)]
enum AssignmentPhase {
    #[serde(rename = "references")]
    References,
    #[serde(rename = "fileGroups")]
    FileGroups,
    #[serde(rename = "focusAreas")]
    FocusAreas,
    #[serde(rename = "focusAreasStage2")]
    FocusAreasStage2,
    #[serde(rename = "overview")]
    Overview,
    #[serde(rename = "filter")]
    Filter,
    #[serde(rename = "review")]
    Review,
    #[serde(rename = "autoApprove")]
    AutoApprove,
    #[serde(rename = "writeup")]
    Writeup,
    #[serde(rename = "adjudicate")]
    Adjudicate,
}

impl AssignmentPhase {
    /// Reports whether runtime dispatch must commit the assignment in a ledger.
    const fn requires_dispatch_ledger(self) -> bool {
        matches!(
            self,
            Self::Filter | Self::Review | Self::AutoApprove | Self::Writeup | Self::Adjudicate
        )
    }
}

/// Closed document descriptor carried by an assignment manifest.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "The closed projection validates every document descriptor field"
)]
struct AssignmentDocumentAuthority {
    id: String,
    path: String,
    sha256: String,
    size_bytes: usize,
    line_count: usize,
}

/// Closed projection of one committed worker dispatch ledger.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "The closed projection deserializes the complete committed ledger"
)]
struct DispatchLedgerAuthority {
    schema_version: u32,
    pool_kind: DispatchPoolAuthority,
    authority_path: String,
    authority_sha256: String,
    pass_id: Option<String>,
    max_concurrency: u32,
    next_batch_seq: u32,
    peak_occupied_slots: u32,
    batches: Vec<DispatchBatchAuthority>,
    attempts: Vec<DispatchAttemptAuthority>,
}

/// Pool discriminator persisted by dispatch-ledger authority records.
#[derive(Deserialize, PartialEq, Eq)]
enum DispatchPoolAuthority {
    #[serde(rename = "reviewers")]
    Reviewers,
    #[serde(rename = "filterGroups")]
    FilterGroups,
    #[serde(rename = "writeups")]
    Writeups,
    #[serde(rename = "classificationShards")]
    ClassificationShards,
}

/// Closed projection of a committed batch in a dispatch ledger.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "The closed projection validates every committed batch field"
)]
struct DispatchBatchAuthority {
    claim_batch_id: String,
    pass_id: Option<String>,
    authority_sha256: String,
    claimed_at_utc: String,
    attempt_keys: Vec<String>,
    receipt_path: String,
    receipt_sha256: String,
}

/// Closed projection of one assignment committed by a dispatch ledger.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "The closed projection deserializes every committed attempt field"
)]
struct DispatchAttemptAuthority {
    attempt_key: String,
    work_item_key: String,
    claim_batch_id: String,
    pass_id: Option<String>,
    assignment_path: String,
    state: DispatchStateAuthority,
    agent_id: Option<String>,
    binding_verification: Option<BindingVerificationAuthority>,
    claimed_at_utc: String,
    bound_at_utc: Option<String>,
    terminal_at_utc: Option<String>,
    terminal_reason: Option<String>,
    #[serde(default)]
    termination: Option<DispatchTerminationAuthority>,
    #[serde(default)]
    ingestion_diagnostic: Option<String>,
}

/// Durable dispatch state accepted by the committed ledger schema.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DispatchStateAuthority {
    Claimed,
    Bound,
    Uncertain,
    Completed,
    RecoveredCompleted,
    Failed,
    Abandoned,
}

/// Runtime identity verification persisted by dispatch attempts.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum BindingVerificationAuthority {
    VerifiedRuntimeName,
    UnverifiedRuntimeCorrelation,
}

/// Outcome metadata that may accompany a classification termination.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "The closed projection validates termination recovery metadata"
)]
struct DispatchTerminationAuthority {
    outcome: DispatchStateAuthority,
    #[serde(default)]
    recorded: Vec<String>,
}

/// Closed active classification-pass authority used with a classification ledger.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "The closed projection validates the complete active-pass record"
)]
struct ActivePassAuthority {
    schema_version: u64,
    pass_number: u64,
    pass_id: String,
    manifest_path: String,
    manifest_sha256: String,
    decisions_path: String,
}

/// Reads diagnostics and represents an absent directory as an empty summary.
pub fn read_diagnostics_summary(
    path: &Path,
    clock: &dyn Clock,
) -> Result<DiagnosticsSummary, AppError> {
    let path = absolute(path)?;
    if path.is_file() {
        return Ok(DiagnosticsSummary {
            present: true,
            record_count: 1,
            value: read_record(&path, clock)?,
        });
    }
    if !path.exists() {
        return Ok(DiagnosticsSummary {
            present: false,
            record_count: 0,
            value: empty(),
        });
    }

    let paths = committed_diagnostics_paths(&path)?;
    let mut total = empty();
    let mut record_count = 0_usize;
    for path in paths {
        let record = read_record(&path, clock)?;
        add_counts(&mut total, &record)?;
        record_count = record_count.checked_add(1).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Input diagnostics record count overflow",
            )
        })?;
    }
    Ok(DiagnosticsSummary {
        present: record_count != 0,
        record_count,
        value: total,
    })
}

/// Returns diagnostics records authorized by persisted workflow evidence.
///
/// Directory-contained records require a committed assignment, and dispatched
/// assignments additionally require the committed dispatch-ledger entry.
pub fn committed_diagnostics_paths(path: &Path) -> Result<Vec<PathBuf>, AppError> {
    let path = absolute(path)?;
    if path.is_file() {
        return Ok(vec![path]);
    }
    if !path.exists() {
        return Ok(Vec::new());
    }

    let mut diagnostics = Vec::new();
    let mut ledger_paths = Vec::new();
    let mut active_pass_paths = Vec::new();
    let mut pending = vec![path];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                pending.push(entry.path());
            } else if file_type.is_file() {
                match entry.file_name().to_str() {
                    Some("input-diagnostics.json") => diagnostics.push(entry.path()),
                    Some("dispatch-ledger.json") => ledger_paths.push(entry.path()),
                    Some("active-pass.json") => active_pass_paths.push(entry.path()),
                    _ => {}
                }
            }
        }
    }

    let active_passes = active_pass_paths
        .iter()
        .filter_map(|path| {
            let bytes = fs::read(path).ok()?;
            let active: ActivePassAuthority = serde_json::from_slice(&bytes).ok()?;
            (active.schema_version == 1).then_some((path.clone(), active))
        })
        .collect::<Vec<_>>();
    let mut ledger_assignments = std::collections::HashSet::new();
    for ledger_path in ledger_paths {
        let Ok(bytes) = fs::read(&ledger_path) else {
            continue;
        };
        let Ok(ledger) = serde_json::from_slice::<DispatchLedgerAuthority>(&bytes) else {
            continue;
        };
        if ledger.schema_version != 1
            || ledger.pool_kind == DispatchPoolAuthority::ClassificationShards
                && !active_passes.iter().any(|(path, active)| {
                    path.parent() == ledger_path.parent()
                        && active.pass_id == ledger.pass_id.clone().unwrap_or_default()
                        && active.manifest_path == ledger.authority_path
                })
        {
            continue;
        }
        let batch_ids = ledger
            .batches
            .iter()
            .map(|batch| batch.claim_batch_id.as_str())
            .collect::<std::collections::HashSet<_>>();
        for attempt in ledger.attempts {
            if batch_ids.contains(attempt.claim_batch_id.as_str())
                && let Ok(path) = fs::canonicalize(attempt.assignment_path)
                && let Some(ledger_directory) = ledger_path.parent()
                && let Ok(ledger_directory) = fs::canonicalize(ledger_directory)
            {
                ledger_assignments.insert((path, ledger_directory));
            }
        }
    }

    diagnostics.retain(|diagnostic| {
        let Some(directory) = diagnostic.parent() else {
            return false;
        };
        let assignment_path = directory.join("assignment.json");
        let Some(assignment) = read_assignment_authority(&assignment_path) else {
            return false;
        };
        fs::canonicalize(diagnostic).is_ok_and(|diagnostic_path| {
            fs::canonicalize(&assignment.diagnostics_path)
                .is_ok_and(|assignment_diagnostic| assignment_diagnostic == diagnostic_path)
        }) && (!assignment.phase.requires_dispatch_ledger()
            || fs::canonicalize(&assignment_path).is_ok_and(|assignment_path| {
                fs::canonicalize(directory).is_ok_and(|directory| {
                    ledger_assignments
                        .iter()
                        .any(|(ledger_assignment, ledger_directory)| {
                            ledger_assignment == &assignment_path
                                && !ledger_directory.starts_with(directory.as_path())
                        })
                })
            }))
    });
    diagnostics.sort_unstable();
    Ok(diagnostics)
}

/// Parses a committed worker assignment authority without accepting arbitrary JSON.
fn read_assignment_authority(path: &Path) -> Option<AssignmentAuthority> {
    let bytes = fs::read(path).ok()?;
    let assignment: AssignmentAuthority = serde_json::from_slice(&bytes).ok()?;
    (assignment.schema_version == 4).then_some(assignment)
}

/// Deserializes a nullable field that the assignment schema requires to be present.
fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// Reads one diagnostic record or sums records in a run directory.
pub fn read_diagnostics(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let path = absolute(path)?;
    if path.is_dir() {
        let mut total = empty();
        let mut found = false;
        for path in committed_diagnostics_paths(&path)? {
            let record = read_record(&path, clock)?;
            add_counts(&mut total, &record)?;
            found = true;
        }
        if !found {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "No input diagnostics records exist in the selected run directory",
            ));
        }
        Ok(total)
    } else {
        read_record(&path, clock)
    }
}

/// Counts an observed input event in one atomically published record.
pub fn increment_diagnostic(
    path: &Path,
    name: &str,
    count: NonZeroU32,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    update_diagnostic(path, name, count, false, clock)
}

/// Counts an input event and records the attempt's first activity once.
pub fn increment_diagnostic_with_activity(
    path: &Path,
    name: &str,
    count: NonZeroU32,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    update_diagnostic(path, name, count, true, clock)
}

/// Records the durable terminal instant for one attempt.
pub fn complete_diagnostic(path: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let path = absolute(path)?;
    let transaction = FileTransaction::open(&path, clock)?;
    let mut record = match transaction.read_bytes()? {
        Some(bytes) => parse(&bytes)?,
        None => empty(),
    };
    if record.get("completedAtUtc").is_none_or(Value::is_null) {
        record["completedAtUtc"] = json!(clock.now().to_string());
    }
    validate(&record)?;
    transaction.write_bytes(&serde_json::to_vec(&record)?)?;
    Ok(())
}

/// Updates one attempt-local diagnostics transaction.
fn update_diagnostic(
    path: &Path,
    name: &str,
    count: NonZeroU32,
    record_first_activity: bool,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    if count.get() > i32::MAX as u32 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid input diagnostic name or count",
        ));
    }
    let name = COUNTERS
        .iter()
        .copied()
        .find(|counter| counter.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid input diagnostic name or count",
            )
        })?;
    let path = absolute(path)?;
    let transaction = FileTransaction::open(&path, clock)?;
    let mut record = match transaction.read_bytes()? {
        Some(bytes) => parse(&bytes)?,
        None => empty(),
    };
    let counts = record["counts"].as_object_mut().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid input diagnostics counts",
        )
    })?;
    let old = counts.get(name).and_then(Value::as_u64).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid input diagnostic counter",
        )
    })?;
    let new = old
        .checked_add(std::num::NonZeroU64::from(count).get())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Input diagnostic counter overflow",
            )
        })?;
    counts.insert(name.to_owned(), json!(new));
    if record_first_activity && record.get("firstActivityAtUtc").is_none_or(Value::is_null) {
        record["firstActivityAtUtc"] = json!(clock.now().to_string());
    }
    validate(&record)?;
    transaction.write_bytes(&serde_json::to_vec(&record)?)?;
    Ok(())
}

/// Produces the schema's explicit initial counts, only for a new file.
fn empty() -> Value {
    json!({
        "schemaVersion": 1,
        "counts": {
            "setupCalls": 0, "repeatedSetupCalls": 0, "documentReadCalls": 0,
            "firstReadFailures": 0, "malformedQueryFailures": 0, "cursorRestarts": 0
        }
    })
}

/// Reads a complete record without taking a writer's lock.
fn read_record(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Input diagnostics record missing: {}", path.display()),
        )
    })?;
    parse(&bytes)
}

/// Rejects malformed or incomplete records rather than filling missing fields.
fn parse(bytes: &[u8]) -> Result<Value, AppError> {
    let result = parse_json(bytes).and_then(|record| {
        validate(&record)?;
        Ok(record)
    });
    result.map_err(|error| {
        MalformedDiagnostics::caused_by(error.to_string(), error.into_std_error()).into()
    })
}

/// Reads workflow JSON using the Unicode encodings accepted by the shared reader.
///
/// # Errors
///
/// Rejects malformed text and duplicate or ambiguous property names.
pub fn parse_json(bytes: &[u8]) -> Result<Value, AppError> {
    parse_text(&decode_workflow_text(bytes)?)
}

/// Decodes structured workflow data without replacing malformed characters.
///
/// # Errors
///
/// Rejects malformed Unicode input.
pub fn decode_workflow_text(bytes: &[u8]) -> Result<String, AppError> {
    if let Some(bytes) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        decode_utf8(bytes)
    } else if let Some(bytes) = bytes.strip_prefix(&[0xff, 0xfe, 0x00, 0x00]) {
        decode_utf32(bytes, true)
    } else if let Some(bytes) = bytes.strip_prefix(&[0x00, 0x00, 0xfe, 0xff]) {
        decode_utf32(bytes, false)
    } else if let Some(bytes) = bytes.strip_prefix(&[0xff, 0xfe]) {
        decode_utf16(bytes, true)
    } else if let Some(bytes) = bytes.strip_prefix(&[0xfe, 0xff]) {
        decode_utf16(bytes, false)
    } else {
        decode_utf8(bytes)
    }
}

/// Rejects invalid UTF-8 rather than changing data before validation.
fn decode_utf8(bytes: &[u8]) -> Result<String, AppError> {
    String::from_utf8(bytes.to_vec()).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Invalid UTF-8 workflow JSON: {error}"),
        )
    })
}

/// Decodes a complete UTF-16 record without replacing malformed characters.
fn decode_utf16(bytes: &[u8], little: bool) -> Result<String, AppError> {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    let words: Vec<u16> = chunks
        .iter()
        .map(|word| {
            if little {
                u16::from_le_bytes(*word)
            } else {
                u16::from_be_bytes(*word)
            }
        })
        .collect();
    if !remainder.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid UTF-16 workflow JSON",
        ));
    }
    String::from_utf16(&words).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Invalid UTF-16 workflow JSON: {error}"),
        )
    })
}

/// Decodes UTF-32 only when every code point has a valid Unicode representation.
fn decode_utf32(bytes: &[u8], little: bool) -> Result<String, AppError> {
    let (chunks, remainder) = bytes.as_chunks::<4>();
    let mut text = String::new();
    for &word in chunks {
        let code = if little {
            u32::from_le_bytes(word)
        } else {
            u32::from_be_bytes(word)
        };
        text.push(char::from_u32(code).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid UTF-32 workflow JSON",
            )
        })?);
    }
    if !remainder.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid UTF-32 workflow JSON",
        ));
    }
    Ok(text)
}

/// Enforces the inputDiagnostics workflow schema.
fn validate(record: &Value) -> Result<(), AppError> {
    let object = record.as_object().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid input diagnostics record",
        )
    })?;
    let has_first_activity = object.contains_key("firstActivityAtUtc");
    let has_completed = object.contains_key("completedAtUtc");
    if object.keys().any(|key| {
        ![
            "schemaVersion",
            "counts",
            "firstActivityAtUtc",
            "completedAtUtc",
        ]
        .contains(&key.as_str())
    }) || object.len()
        != 2_usize
            .saturating_add(usize::from(has_first_activity))
            .saturating_add(usize::from(has_completed))
        || object.get("schemaVersion") != Some(&json!(1))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid input diagnostics envelope",
        ));
    }
    validate_timestamp(
        object,
        "firstActivityAtUtc",
        has_first_activity,
        "Invalid first activity timestamp",
    )?;
    validate_timestamp(
        object,
        "completedAtUtc",
        has_completed,
        "Invalid completion timestamp",
    )?;
    let counts = object
        .get("counts")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid input diagnostics counts",
            )
        })?;
    if counts.len() != COUNTERS.len()
        || COUNTERS
            .iter()
            .any(|name| counts.get(*name).and_then(Value::as_u64).is_none())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid input diagnostics counters",
        ));
    }
    Ok(())
}

/// Requires optional diagnostics instants to use the schema's date-time format.
fn validate_timestamp(
    object: &serde_json::Map<String, Value>,
    name: &str,
    present: bool,
    message: &'static str,
) -> Result<(), AppError> {
    if present
        && object
            .get(name)
            .and_then(Value::as_str)
            .and_then(|value| Timestamp::from_str(value).ok())
            .is_none()
    {
        return Err(fail(ss_ai_runtime::ErrorKind::InvalidInput, message));
    }
    Ok(())
}

/// Accumulates independent complete records without losing overflow errors.
fn add_counts(total: &mut Value, record: &Value) -> Result<(), AppError> {
    let counts = total["counts"].as_object_mut().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid input diagnostics counts",
        )
    })?;
    for name in COUNTERS {
        let left = counts.get(name).and_then(Value::as_u64).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid input diagnostic counter",
            )
        })?;
        let right = record["counts"][name].as_u64().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid input diagnostic counter",
            )
        })?;
        let sum = left.checked_add(right).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Input diagnostic counter overflow",
            )
        })?;
        counts.insert(name.to_owned(), json!(sum));
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::parse;
    use serde_json::json;

    #[test]
    fn malformed_records_keep_the_typed_diagnostic_cause() {
        let error = parse(br#"{"schemaVersion":1,"counts":{}}"#).unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn optional_timestamps_reject_null_and_malformed_values() {
        for name in ["firstActivityAtUtc", "completedAtUtc"] {
            for invalid in [json!(null), json!(""), json!("not-a-timestamp"), json!(17)] {
                let mut record = json!({
                    "schemaVersion": 1,
                    "counts": {
                        "setupCalls": 0,
                        "repeatedSetupCalls": 0,
                        "documentReadCalls": 0,
                        "firstReadFailures": 0,
                        "malformedQueryFailures": 0,
                        "cursorRestarts": 0
                    }
                });
                record[name] = invalid;

                assert!(
                    parse(&serde_json::to_vec(&record).unwrap()).is_err(),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn optional_timestamps_accept_rfc3339_values_and_omission() {
        for record in [
            json!({
                "schemaVersion": 1,
                "counts": {
                    "setupCalls": 0, "repeatedSetupCalls": 0, "documentReadCalls": 0,
                    "firstReadFailures": 0, "malformedQueryFailures": 0, "cursorRestarts": 0
                }
            }),
            json!({
                "schemaVersion": 1,
                "counts": {
                    "setupCalls": 0, "repeatedSetupCalls": 0, "documentReadCalls": 0,
                    "firstReadFailures": 0, "malformedQueryFailures": 0, "cursorRestarts": 0
                },
                "firstActivityAtUtc": "2026-12-16T19:19:47.435Z",
                "completedAtUtc": "2026-12-16T21:19:47.435+02:00"
            }),
        ] {
            parse(&serde_json::to_vec(&record).unwrap()).unwrap();
        }
    }
}
