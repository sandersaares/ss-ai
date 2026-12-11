//! Layer 0 contract coverage for complete snapshots and retained transactions.
#![allow(
    clippy::indexing_slicing,
    reason = "The contract test indexes fixed JSON records produced by its own fixtures"
)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_doc_audit::{
    FileInput, initialize_files, initialize_git, record_feedback_file, render_state,
    validate_findings_file,
};
use ss_ai_runtime::{Clock, FileTransaction, NativeProcess, SystemClock};
use tempfile::TempDir;

/// Coordinates one lock-contention transition without sleeping in the unit test clock.
struct ControlledClock {
    entered: mpsc::SyncSender<()>,
    released: Arc<Mutex<mpsc::Receiver<()>>>,
}

impl Clock for ControlledClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_second(0).unwrap()
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        self.entered.try_send(()).unwrap();
        self.released
            .lock()
            .unwrap()
            .recv()
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        Ok(())
    }
}

#[test]
fn transaction_serializes_controlled_overlapping_initialization() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The coordinator must publish the decision.").unwrap();
    let state_path = root.path().join("state/audit-state.json");
    let system_clock = SystemClock::default();
    let first = FileTransaction::open(&state_path, &system_clock).unwrap();
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (released_tx, released_rx) = mpsc::sync_channel(1);
    let controlled = ControlledClock {
        entered: entered_tx,
        released: Arc::new(Mutex::new(released_rx)),
    };
    let state_directory = state_path.parent().unwrap().to_owned();
    let handle = std::thread::spawn(move || {
        initialize_files(
            &[FileInput::new(document, None, Some("guide.md".to_owned()))],
            None,
            None,
            false,
            &state_directory,
            &controlled,
        )
        .unwrap();
    });
    entered_rx.recv().unwrap();
    drop(first);
    released_tx.send(()).unwrap();
    handle.join().unwrap();
    let state: Value = serde_json::from_slice(&fs::read(state_path).unwrap()).unwrap();
    assert_eq!(state["stateVersion"], 1);
}

#[test]
fn merge_base_excludes_target_only_document_changes() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "-b", "main"]);
    git(&repository, &["config", "user.email", "audit@example.test"]);
    git(&repository, &["config", "user.name", "Audit Test"]);
    fs::write(
        repository.join("guide.md"),
        "The coordinator publishes the decision.\n",
    )
    .unwrap();
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "base"]);
    let base = git_stdout(&repository, &["rev-parse", "HEAD"]);

    git(&repository, &["checkout", "-b", "feature"]);
    fs::write(
        repository.join("guide.md"),
        "The worker publishes the decision.\n",
    )
    .unwrap();
    git(&repository, &["commit", "-am", "feature"]);

    git(&repository, &["checkout", "main"]);
    fs::write(repository.join("target-only.md"), "Target-only wording.\n").unwrap();
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "target"]);

    let process = NativeProcess::new(root.path());
    let merge_state = root.path().join("merge-state");
    initialize_git(
        &repository,
        "main",
        "feature",
        "merge-base",
        None,
        None,
        false,
        &merge_state,
        &process,
        &SystemClock::default(),
    )
    .unwrap();
    let merge: Value =
        serde_json::from_slice(&fs::read(merge_state.join("audit-state.json")).unwrap()).unwrap();
    assert_eq!(merge["comparison"]["baseRevision"], base);
    assert_eq!(merge["comparison"]["mergeBase"], base);
    assert_eq!(merge["readingUnits"].as_array().unwrap().len(), 1);
    assert_eq!(merge["readingUnits"][0]["sourcePath"], "guide.md");

    let exact_state = root.path().join("exact-state");
    initialize_git(
        &repository,
        "main",
        "feature",
        "exact",
        None,
        None,
        false,
        &exact_state,
        &process,
        &SystemClock::default(),
    )
    .unwrap();
    let exact: Value =
        serde_json::from_slice(&fs::read(exact_state.join("audit-state.json")).unwrap()).unwrap();
    assert!(
        exact["readingUnits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|unit| unit["sourcePath"] == "target-only.md")
    );
}

#[test]
fn initialization_rejects_incompatible_state_without_changing_bytes() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The document is understandable.").unwrap();
    let state_directory = root.path().join("state");
    fs::create_dir_all(&state_directory).unwrap();
    let state_path = state_directory.join("audit-state.json");
    let original = br#"{"stateVersion":99,"keep":"exact bytes"}"#;
    fs::write(&state_path, original).unwrap();
    initialize_files(
        &[FileInput::new(document, None, Some("guide.md".to_owned()))],
        None,
        None,
        false,
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(fs::read(state_path).unwrap(), original);
}

#[test]
fn mechanical_fail_reports_other_unavailable_checks() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The contract remains current.").unwrap();
    let checks = root.path().join("checks.json");
    fs::write(
        &checks,
        serde_json::to_vec_pretty(&json!({
            "checks": [
                {
                    "name": "internal-links",
                    "status": "violated",
                    "detail": "A changed link target is missing."
                },
                {
                    "name": "symbol-resolver",
                    "status": "unavailable",
                    "detail": "Resolver coverage was skipped."
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let state_directory = root.path().join("state");
    initialize_files(
        &[FileInput::new(document, None, None)],
        None,
        Some(&checks),
        false,
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let output = render_state(&state_directory, None, &SystemClock::default()).unwrap();
    let receipt: Value = serde_json::from_str(&output).unwrap();
    let report = receipt["report"].as_str().unwrap();
    assert!(report.contains("Mechanical Status: **Fail**"));
    assert!(report.contains("`internal-links`: Violated"));
    assert!(report.contains("`symbol-resolver`: Unavailable"));
}

#[test]
fn missing_reference_definition_check_reports_incomplete_mechanical_status() {
    let root = TempDir::new().unwrap();
    let baseline = root.path().join("baseline.md");
    let document = root.path().join("document.md");
    fs::write(&baseline, "[guide]: old.md\n").unwrap();
    fs::write(&document, "[guide]: missing.md\n").unwrap();
    let state_directory = root.path().join("state");

    let initialization = initialize_files(
        &[FileInput::new(
            document,
            Some(baseline),
            Some("guide.md".to_owned()),
        )],
        None,
        None,
        false,
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();

    let receipt: Value = serde_json::from_str(&initialization).unwrap();
    assert_eq!(receipt["mechanicalStatus"], "incomplete");
    let output = render_state(&state_directory, None, &SystemClock::default()).unwrap();
    let report: Value = serde_json::from_str(&output).unwrap();
    assert!(
        report["report"]
            .as_str()
            .unwrap()
            .contains("Mechanical Status: **Incomplete**")
    );
}

#[test]
fn added_shortcut_reference_to_internal_definition_reports_incomplete_mechanical_status() {
    let root = TempDir::new().unwrap();
    let baseline = root.path().join("baseline.md");
    let document = root.path().join("document.md");
    fs::write(&baseline, "[guide]: missing.md\n").unwrap();
    fs::write(&document, "See [guide].\n\n[guide]: missing.md\n").unwrap();
    let state_directory = root.path().join("state");

    initialize_files(
        &[FileInput::new(document, Some(baseline), None)],
        None,
        None,
        false,
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let receipt: Value = serde_json::from_str(
        &render_state(&state_directory, None, &SystemClock::default()).unwrap(),
    )
    .unwrap();
    let report = receipt["report"].as_str().unwrap();

    assert!(report.contains("Mechanical Status: **Incomplete**"));
    assert!(report.contains("`internal-links`: Unavailable"));
}

#[test]
fn missing_findings_wrapper_fields_preserve_existing_state_bytes() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The worker validates reports.\n").unwrap();
    let state_directory = root.path().join("state");
    initialize_files(
        &[FileInput::new(document, None, Some("guide.md".to_owned()))],
        None,
        None,
        false,
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let state_path = state_directory.join("audit-state.json");
    let original = fs::read(&state_path).unwrap();
    let findings_path = root.path().join("findings.json");
    fs::write(&findings_path, b"{}").unwrap();

    validate_findings_file(
        &state_directory,
        &findings_path,
        true,
        &SystemClock::default(),
    )
    .unwrap_err();

    assert_eq!(fs::read(state_path).unwrap(), original);
    fs::write(
        findings_path,
        br#"{"schemaVersion":1,"semanticReviewCompleted":true,"findings":[]}"#,
    )
    .unwrap();
    validate_findings_file(
        &state_directory,
        &root.path().join("findings.json"),
        false,
        &SystemClock::default(),
    )
    .unwrap();
}

#[test]
fn changed_internal_link_without_check_result_is_incomplete() {
    let root = TempDir::new().unwrap();
    let baseline = root.path().join("baseline.md");
    let document = root.path().join("document.md");
    fs::write(&baseline, "See the overview.\n").unwrap();
    fs::write(&document, "See the [overview](overview.md).\n").unwrap();
    let state_directory = root.path().join("state");

    initialize_files(
        &[FileInput::new(document, Some(baseline), None)],
        None,
        None,
        false,
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let receipt: Value = serde_json::from_str(
        &render_state(&state_directory, None, &SystemClock::default()).unwrap(),
    )
    .unwrap();
    let report = receipt["report"].as_str().unwrap();

    assert!(report.contains("Mechanical Status: **Incomplete**"));
    assert!(report.contains("`internal-links`: Unavailable"));
    assert!(!report.contains("Mechanical Status: **Pass**"));
}

#[test]
fn separated_edits_do_not_introduce_unchanged_rejected_alias() {
    let root = TempDir::new().unwrap();
    let baseline = root.path().join("baseline.md");
    let document = root.path().join("document.md");
    let glossary = root.path().join("glossary.json");
    fs::write(
        &baseline,
        "Before changed.\nrejected alias\nAfter changed.\n",
    )
    .unwrap();
    fs::write(&document, "Before edited.\nrejected alias\nAfter edited.\n").unwrap();
    fs::write(
        &glossary,
        br#"{"rejectedAliases":{"rejected alias":"accepted alias"}}"#,
    )
    .unwrap();
    let state_directory = root.path().join("state");

    initialize_files(
        &[FileInput::new(document, Some(baseline), None)],
        Some(&glossary),
        None,
        false,
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let state: Value =
        serde_json::from_slice(&fs::read(state_directory.join("audit-state.json")).unwrap())
            .unwrap();
    assert_eq!(state["readingUnits"][0]["changedHeadLines"], json!([1, 3]));
    assert!(
        state["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|check| { check["name"] != "glossary" || check["outcome"] == "passed" })
    );
}

#[test]
fn blank_rejection_rationale_preserves_verdict_and_state_bytes() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The worker validates reports.\n").unwrap();
    let state_directory = root.path().join("state");
    initialize_files(
        &[FileInput::new(document, None, Some("guide.md".to_owned()))],
        None,
        None,
        false,
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let findings_path = root.path().join("findings.json");
    fs::write(
        &findings_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "semanticReviewCompleted": true,
            "findings": [{
                "findingId": "reader-1",
                "axis": "readerEffort",
                "summary": "Name the validator.",
                "readerConsequence": "A reader cannot identify the validator.",
                "evidence": {
                    "sourcePath": "guide.md",
                    "quote": "The worker validates reports.",
                    "startLine": 1,
                    "endLine": 1,
                    "startColumn": 1,
                    "endColumn": 29
                },
                "actionable": true,
                "rejectionLevel": true
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    validate_findings_file(
        &state_directory,
        &findings_path,
        false,
        &SystemClock::default(),
    )
    .unwrap();
    let state_path = state_directory.join("audit-state.json");
    let original = fs::read(&state_path).unwrap();
    let original_state: Value = serde_json::from_slice(&original).unwrap();
    let feedback_path = root.path().join("feedback.json");

    for payload in [
        json!({
            "findingId": "reader-1",
            "disposition": "confirmedReject",
            "confirmedConsequence": "A reader cannot identify the validator."
        }),
        json!({
            "findingId": "reader-1",
            "disposition": "confirmedReject",
            "confirmedConsequence": "A reader cannot identify the validator.",
            "rationale": " \n "
        }),
    ] {
        fs::write(&feedback_path, serde_json::to_vec(&payload).unwrap()).unwrap();
        record_feedback_file(&state_directory, &feedback_path, &SystemClock::default())
            .unwrap_err();
        let current = fs::read(&state_path).unwrap();
        assert_eq!(current, original);
        let current_state: Value = serde_json::from_slice(&current).unwrap();
        assert_eq!(current_state["verdict"], original_state["verdict"]);
    }
}

fn git(repository: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_stdout(repository: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}
