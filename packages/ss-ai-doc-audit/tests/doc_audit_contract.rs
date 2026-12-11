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
use ss_ai_doc_audit::{FileInput, initialize_files, initialize_git, render_state};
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
