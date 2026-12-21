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
        serde_json::to_vec(&assignment_manifest(&attempt, "focusAreas")).unwrap(),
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
fn interrupted_explicit_assignment_does_not_authorize_partial_diagnostics() {
    let workspace = Workspace::new("interrupted-explicit");
    let attempt = workspace.0.path().join("explicit-directory");
    fs::create_dir_all(&attempt).unwrap();
    fs::write(attempt.join("input-diagnostics.json"), b"{").unwrap();

    let summary = read_diagnostics_summary(workspace.0.path(), &ImmediateClock::default()).unwrap();
    assert!(!summary.present);
    assert_eq!(summary.record_count, 0);
}

/// Builds the closed assignment authority required for diagnostics visibility.
fn assignment_manifest(directory: &std::path::Path, phase: &str) -> Value {
    let mut assignment = serde_json::json!({
        "schemaVersion": 6,
        "phase": phase,
        "resume": false,
        "sourceRoot": null,
        "sourceGeneration": null,
        "pinnedCommit": null,
        "outputPath": directory.join("attempt-1.json"),
        "diagnosticsPath": directory.join("input-diagnostics.json"),
        "contextPath": null,
        "documents": [{
            "id": "scope",
            "path": directory.join("scope.md"),
            "sha256": "A".repeat(64),
            "sizeBytes": 1,
            "lineCount": 1
        }]
    });
    let fields = assignment
        .as_object_mut()
        .expect("assignment fixture is an object");
    if phase == "adjudicate" {
        fields.insert(
            "candidatesPath".to_owned(),
            serde_json::json!(directory.join("candidates.json")),
        );
        fields.insert("clusterIndices".to_owned(), serde_json::json!([0]));
        fields.insert("componentId".to_owned(), serde_json::json!("component-1"));
        fields.insert("grouped".to_owned(), serde_json::json!(false));
        fields.insert("oversizedComponent".to_owned(), serde_json::json!(false));
        fields.insert("componentClusterCount".to_owned(), serde_json::json!(1));
        fields.insert("componentFindingCount".to_owned(), serde_json::json!(1));
        fields.insert(
            "findingArtifactPaths".to_owned(),
            serde_json::json!({
            "finding-1": directory.join("finding-1.json")
            }),
        );
    } else if phase == "focusAreas" {
        fields.insert(
            "sourceSnapshotPath".to_owned(),
            serde_json::json!(directory.join("source-snapshot.json")),
        );
    }
    assignment
}

#[test]
fn v5_assignment_does_not_authorize_diagnostics() {
    let workspace = Workspace::new("retired-assignment");
    let attempt = workspace.0.path().join("explicit-directory");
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
    let mut assignment = assignment_manifest(&attempt, "adjudicate");
    assignment
        .as_object_mut()
        .expect("assignment fixture is an object")
        .insert("schemaVersion".to_owned(), serde_json::json!(5));
    fs::write(
        attempt.join("assignment.json"),
        serde_json::to_vec(&assignment).unwrap(),
    )
    .unwrap();

    let summary = read_diagnostics_summary(workspace.0.path(), &ImmediateClock::default()).unwrap();
    assert!(!summary.present);
    assert_eq!(summary.record_count, 0);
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
