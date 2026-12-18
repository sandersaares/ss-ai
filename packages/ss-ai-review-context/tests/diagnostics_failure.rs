//! Exercises diagnostic updates when locking or atomic publication fails.

use std::cell::Cell;
use std::fs;
use std::num::NonZeroU32;
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::Command;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::Value;
use ss_ai_review_context::{increment_diagnostic, read_diagnostics, read_diagnostics_summary};
use ss_ai_runtime::{Clock, FileTransaction, LockMode, ResourceLock, classification};
use tempfile::{Builder, TempDir};

/// Exercises bounded retries without consulting or waiting for the real clock.
#[derive(Default)]
struct ImmediateClock(Cell<usize>);

impl Clock for ImmediateClock {
    fn now(&self) -> Timestamp {
        panic!("Diagnostic updates do not need wall-clock time")
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        self.0.set(self.0.get().saturating_add(1));
        Ok(())
    }
}

/// Isolates retained locks and staging files in an OS-managed temporary directory.
struct Workspace(TempDir);

#[test]
fn absent_diagnostics_produce_an_explicit_empty_summary() {
    let workspace = Workspace::new("empty-summary");
    let summary = read_diagnostics_summary(workspace.0.path(), &ImmediateClock::default()).unwrap();

    assert!(!summary.present);
    assert_eq!(summary.record_count, 0);
    assert_eq!(
        summary
            .value
            .get("counts")
            .and_then(|counts| counts.get("firstReadFailures")),
        Some(&Value::from(0))
    );
}

#[test]
fn diagnostics_summary_rejects_an_existing_malformed_record() {
    let workspace = Workspace::new("malformed-summary");
    let diagnostic = workspace.0.path().join("input-diagnostics.json");
    fs::write(&diagnostic, b"{").unwrap();

    read_diagnostics_summary(&diagnostic, &ImmediateClock::default()).unwrap_err();
}

#[test]
fn orphan_receipt_before_ledger_commit_does_not_authorize_attempt() {
    let workspace = Workspace::new("committed-authority");
    let orphan = workspace.0.path().join("orphan-attempt-002");
    fs::create_dir_all(&orphan).unwrap();
    let record = serde_json::json!({
        "schemaVersion": 1,
        "counts": {
            "setupCalls": 9,
            "repeatedSetupCalls": 0,
            "documentReadCalls": 0,
            "firstReadFailures": 0,
            "malformedQueryFailures": 0,
            "cursorRestarts": 0
        }
    });
    fs::write(
        orphan.join("input-diagnostics.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    fs::write(
        orphan.join("assignment.json"),
        serde_json::to_vec(&assignment_manifest(&orphan, "review")).unwrap(),
    )
    .unwrap();
    fs::create_dir_all(workspace.0.path().join("dispatch-receipts")).unwrap();
    fs::write(
        workspace.0.path().join("dispatch-receipts/batch-0001.json"),
        serde_json::to_vec(&serde_json::json!({
            "assignmentPath": orphan.join("assignment.json")
        }))
        .unwrap(),
    )
    .unwrap();

    let summary = read_diagnostics_summary(workspace.0.path(), &ImmediateClock::default()).unwrap();
    assert!(!summary.present);
    assert_eq!(summary.record_count, 0);
}

#[test]
fn committed_focus_areas_stage_two_assignment_authorizes_diagnostics() {
    let workspace = Workspace::new("focus-stage-two-authority");
    let attempt = workspace.0.path().join("focus-stage-two");
    fs::create_dir_all(&attempt).unwrap();
    fs::write(
        attempt.join("input-diagnostics.json"),
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "counts": {
                "setupCalls": 1,
                "repeatedSetupCalls": 0,
                "documentReadCalls": 0,
                "firstReadFailures": 0,
                "malformedQueryFailures": 0,
                "cursorRestarts": 0
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        attempt.join("assignment.json"),
        serde_json::to_vec(&assignment_manifest(&attempt, "focusAreasStage2")).unwrap(),
    )
    .unwrap();

    let summary = read_diagnostics_summary(workspace.0.path(), &ImmediateClock::default()).unwrap();
    assert!(summary.present);
    assert_eq!(summary.record_count, 1);
}

#[test]
fn committed_adjudication_assignment_authorizes_diagnostics() {
    let workspace = Workspace::new("adjudication-authority");
    let attempt = workspace.0.path().join("adjudicate");
    fs::create_dir_all(&attempt).unwrap();
    fs::write(
        attempt.join("input-diagnostics.json"),
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "counts": {
                "setupCalls": 1,
                "repeatedSetupCalls": 0,
                "documentReadCalls": 0,
                "firstReadFailures": 0,
                "malformedQueryFailures": 0,
                "cursorRestarts": 0
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        attempt.join("assignment.json"),
        serde_json::to_vec(&assignment_manifest(&attempt, "adjudicate")).unwrap(),
    )
    .unwrap();

    let summary = read_diagnostics_summary(workspace.0.path(), &ImmediateClock::default()).unwrap();
    assert!(summary.present);
    assert_eq!(summary.record_count, 1);
}

#[test]
fn committed_dispatch_ledger_authorizes_review_diagnostics() {
    let workspace = Workspace::new("review-ledger-authority");
    let attempt = workspace.0.path().join("review-attempt-001");
    fs::create_dir_all(&attempt).unwrap();
    fs::write(
        attempt.join("input-diagnostics.json"),
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "counts": {
                "setupCalls": 1,
                "repeatedSetupCalls": 0,
                "documentReadCalls": 0,
                "firstReadFailures": 0,
                "malformedQueryFailures": 0,
                "cursorRestarts": 0
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let assignment = attempt.join("assignment.json");
    fs::write(
        &assignment,
        serde_json::to_vec(&assignment_manifest(&attempt, "review")).unwrap(),
    )
    .unwrap();
    fs::write(
        workspace.0.path().join("dispatch-ledger.json"),
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "poolKind": "reviewers",
            "authorityPath": workspace.0.path().join("manifest.json"),
            "authoritySha256": "authority",
            "passId": null,
            "maxConcurrency": 1,
            "nextBatchSeq": 2,
            "peakOccupiedSlots": 1,
            "batches": [{
                "claimBatchId": "batch-0001",
                "passId": null,
                "authoritySha256": "authority",
                "claimedAtUtc": "2026-01-01T00:00:00Z",
                "attemptKeys": ["review-attempt-001"],
                "receiptPath": workspace.0.path().join("receipt.json"),
                "receiptSha256": "receipt"
            }],
            "attempts": [{
                "attemptKey": "review-attempt-001",
                "workItemKey": "reviewer-1",
                "claimBatchId": "batch-0001",
                "passId": null,
                "assignmentPath": assignment,
                "state": "claimed",
                "agentId": null,
                "bindingVerification": null,
                "claimedAtUtc": "2026-01-01T00:00:00Z",
                "boundAtUtc": null,
                "terminalAtUtc": null,
                "terminalReason": null
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let summary = read_diagnostics_summary(workspace.0.path(), &ImmediateClock::default()).unwrap();
    assert!(summary.present);
    assert_eq!(summary.record_count, 1);
}

#[test]
fn current_classification_ledger_authorizes_shard_diagnostics() {
    let workspace = Workspace::new("classification-ledger-authority");
    let output = workspace.0.path().join("classification/pass-0001");
    let attempt = output.join("classification-attempt-001");
    fs::create_dir_all(&attempt).unwrap();
    fs::write(
        attempt.join("input-diagnostics.json"),
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "counts": {
                "setupCalls": 1,
                "repeatedSetupCalls": 0,
                "documentReadCalls": 0,
                "firstReadFailures": 0,
                "malformedQueryFailures": 0,
                "cursorRestarts": 0
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let assignment = attempt.join("assignment.json");
    fs::write(
        &assignment,
        serde_json::to_vec(&assignment_manifest(&attempt, "autoApprove")).unwrap(),
    )
    .unwrap();
    let manifest = output.join("manifest.json");
    fs::write(&manifest, b"{}").unwrap();
    fs::write(
        output.parent().unwrap().join("active-pass.json"),
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "passNumber": 1,
            "passId": "pass-0001",
            "manifestPath": manifest,
            "manifestSha256": "manifest",
            "decisionsPath": output.join("decisions.json")
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        output.parent().unwrap().join("dispatch-ledger.json"),
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "poolKind": "classificationShards",
            "authorityPath": manifest,
            "authoritySha256": "manifest",
            "passId": "pass-0001",
            "maxConcurrency": 1,
            "nextBatchSeq": 2,
            "peakOccupiedSlots": 1,
            "batches": [{
                "claimBatchId": "batch-0001",
                "passId": "pass-0001",
                "authoritySha256": "manifest",
                "claimedAtUtc": "2026-01-01T00:00:00Z",
                "attemptKeys": ["classification-attempt-001"],
                "receiptPath": output.join("receipt.json"),
                "receiptSha256": "receipt"
            }],
            "attempts": [{
                "attemptKey": "classification-attempt-001",
                "workItemKey": "shard-001",
                "claimBatchId": "batch-0001",
                "passId": "pass-0001",
                "assignmentPath": assignment,
                "state": "claimed",
                "agentId": null,
                "bindingVerification": null,
                "claimedAtUtc": "2026-01-01T00:00:00Z",
                "boundAtUtc": null,
                "terminalAtUtc": null,
                "terminalReason": null
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let summary = read_diagnostics_summary(workspace.0.path(), &ImmediateClock::default()).unwrap();
    assert!(summary.present);
    assert_eq!(summary.record_count, 1);
}

#[test]
fn interrupted_explicit_assignment_does_not_authorize_partial_diagnostics() {
    let workspace = Workspace::new("interrupted-explicit");
    let attempt = workspace.0.path().join("explicit-directory");
    fs::create_dir_all(&attempt).unwrap();
    fs::write(attempt.join("input-diagnostics.json"), b"{").unwrap();

    let summary = read_diagnostics_summary(workspace.0.path(), &ImmediateClock::default()).unwrap();
    assert!(!summary.present);
    assert_eq!(summary.record_count, 0);
}

#[test]
fn cli_diagnostics_read_excludes_orphan_attempts() {
    let workspace = Workspace::new("cli-orphan");
    let attempt = workspace.0.path().join("review-attempt-001");
    fs::create_dir_all(&attempt).unwrap();
    fs::write(
        attempt.join("input-diagnostics.json"),
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "counts": {
                "setupCalls": 1,
                "repeatedSetupCalls": 0,
                "documentReadCalls": 0,
                "firstReadFailures": 0,
                "malformedQueryFailures": 0,
                "cursorRestarts": 0
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        attempt.join("assignment.json"),
        serde_json::to_vec(&assignment_manifest(&attempt, "review")).unwrap(),
    )
    .unwrap();

    read_diagnostics(workspace.0.path(), &ImmediateClock::default()).unwrap_err();
}

/// Builds the closed assignment authority required for diagnostics visibility.
fn assignment_manifest(directory: &std::path::Path, phase: &str) -> Value {
    serde_json::json!({
        "schemaVersion": 4,
        "phase": phase,
        "resume": false,
        "sourceRoot": null,
        "sourceGeneration": null,
        "pinnedCommit": null,
        "diagnosticsPath": directory.join("input-diagnostics.json"),
        "contextPath": null,
        "documents": []
    })
}

impl Workspace {
    fn new(name: &str) -> Self {
        Self(
            Builder::new()
                .prefix(&format!("ss-ai-diagnostic-failure-{name}-"))
                .tempdir()
                .unwrap(),
        )
    }

    fn diagnostic(&self) -> PathBuf {
        self.0.path().join("input-diagnostics.json")
    }
}

#[test]
#[cfg_attr(
    mutants,
    ignore = "Removing the retry limit can prevent the held-lock scenario from terminating"
)]
fn exhausted_contention_preserves_record_and_retained_owner() {
    let workspace = Workspace::new("contention");
    let path = workspace.diagnostic();
    let clock = ImmediateClock::default();
    increment_diagnostic(&path, "setupCalls", NonZeroU32::MIN, &clock).unwrap();
    let before = fs::read(&path).unwrap();
    let owner = FileTransaction::open(&path, &clock).unwrap();
    let error = increment_diagnostic(&path, "setupCalls", NonZeroU32::MIN, &clock).unwrap_err();
    assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Contention);
    assert!(clock.0.get() > 0);
    assert_eq!(fs::read(&path).unwrap(), before);
    let lock_path = workspace.0.path().join("input-diagnostics.json.lock");
    assert!(lock_path.is_file());
    assert!(
        ResourceLock::try_open(&path, LockMode::Exclusive)
            .unwrap()
            .is_none()
    );
    drop(owner);
    assert!(lock_path.is_file());
    increment_diagnostic(&path, "setupCalls", NonZeroU32::MIN, &clock).unwrap();
    assert_eq!(
        read_diagnostics(&path, &clock)
            .unwrap()
            .pointer("/counts/setupCalls")
            .and_then(Value::as_u64),
        Some(2)
    );
}

/// The parent limits this process's file size so staging fails after lock acquisition.
#[test]
#[cfg(target_os = "linux")]
#[cfg_attr(
    miri,
    ignore = "requires a native subprocess and kernel file-size limits"
)]
fn diagnostic_write_failure_child() {
    let Some(path) = std::env::var_os("SS_DIAGNOSTIC_FAILURE_PATH") else {
        return;
    };
    let error = increment_diagnostic(
        &PathBuf::from(path),
        "setupCalls",
        NonZeroU32::MIN,
        &ImmediateClock::default(),
    )
    .unwrap_err();
    assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Io);
}

#[test]
#[cfg(target_os = "linux")]
#[cfg_attr(
    miri,
    ignore = "requires a native subprocess and kernel file-size limits"
)]
#[cfg_attr(
    mutants,
    ignore = "A mutation may block the child process rather than completing the test"
)]
fn failed_staging_write_preserves_counts_and_releases_lock() {
    let workspace = Workspace::new("write");
    let path = workspace.diagnostic();
    let clock = ImmediateClock::default();
    increment_diagnostic(&path, "setupCalls", NonZeroU32::MIN, &clock).unwrap();
    let before = fs::read(&path).unwrap();
    // Ignoring SIGXFSZ makes a zero file-size limit produce a synchronous
    // staging write error while leaving the already-written record readable.
    let output = Command::new("/bin/sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 0; exec \"$@\"", "sh"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "diagnostic_write_failure_child", "--nocapture"])
        .env("SS_DIAGNOSTIC_FAILURE_PATH", &path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(fs::read_dir(workspace.0.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".ss-ai-transaction-")
    }));
    let record: Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(
        record.pointer("/counts/setupCalls").and_then(Value::as_u64),
        Some(1)
    );
    assert!(
        workspace
            .0
            .path()
            .join("input-diagnostics.json.lock")
            .is_file()
    );
    let lock = ResourceLock::try_open(&path, LockMode::Exclusive).unwrap();
    assert!(lock.is_some(), "The failed update must release its lock");
    drop(lock);
    increment_diagnostic(&path, "setupCalls", NonZeroU32::MIN, &clock).unwrap();
    assert_eq!(
        read_diagnostics(&path, &clock)
            .unwrap()
            .pointer("/counts/setupCalls")
            .and_then(Value::as_u64),
        Some(2)
    );
}
