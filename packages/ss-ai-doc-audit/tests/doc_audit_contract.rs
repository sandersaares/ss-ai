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
#[cfg(unix)]
use ss_ai_doc_audit::render_state;

use ss_ai_doc_audit::{
    AuditState, FileInput, initialize_files, initialize_git, record_feedback_file,
    validate_findings_file,
};
use ss_ai_runtime::{Clock, FileTransaction, NativeProcess, SystemClock};
use tempfile::TempDir;

/// Coordinates one lock-contention transition without sleeping in the unit test clock.
struct ControlledClock {
    /// Signals that the retry reached the lock wait.
    entered: mpsc::SyncSender<()>,
    /// Releases the retry only after the retained transaction is dropped.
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
    let seed_directory = root.path().join("seed-state");
    initialize_files(
        &[FileInput::new(document.clone(), Some("seed.md".to_owned()))],
        &[],
        &[],
        &seed_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let seeded_bytes = fs::read(seed_directory.join("audit-state.json")).unwrap();
    let system_clock = SystemClock::default();
    let first = FileTransaction::open(&state_path, &system_clock).unwrap();
    first.write_bytes(&seeded_bytes).unwrap();
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (released_tx, released_rx) = mpsc::sync_channel(1);
    let controlled = ControlledClock {
        entered: entered_tx,
        released: Arc::new(Mutex::new(released_rx)),
    };
    let state_directory = state_path.parent().unwrap().to_owned();
    let handle = std::thread::spawn(move || {
        initialize_files(
            &[FileInput::new(document, Some("guide.md".to_owned()))],
            &[],
            &[],
            &state_directory,
            &controlled,
        )
    });
    entered_rx.recv().unwrap();
    drop(first);
    released_tx.send(()).unwrap();
    drop(released_tx);
    let error = handle.join().unwrap().unwrap_err();
    assert!(error.to_string().contains("state already exists"));
    assert_eq!(fs::read(state_path).unwrap(), seeded_bytes);
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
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
            .all(|unit| unit["sourcePath"] != "target-only.md")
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
        &[FileInput::new(document, Some("guide.md".to_owned()))],
        &[],
        &[],
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(fs::read(&state_path).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn report_publication_preserves_an_existing_output_symlink() {
    use std::os::unix::fs::symlink;

    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The owner acts.\n").unwrap();
    let state_directory = root.path().join("state");
    initialize_files(
        &[FileInput::new(document, None)],
        &[],
        &[],
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let target = root.path().join("published.md");
    fs::write(&target, "old\n").unwrap();
    let link = root.path().join("report-link.md");
    symlink(&target, &link).unwrap();

    render_state(&state_directory, Some(&link), &SystemClock::default()).unwrap();

    assert_eq!(fs::read_link(&link).unwrap(), target);
    assert!(
        fs::read_to_string(&target)
            .unwrap()
            .contains("# Documentation audit report")
    );
}

#[test]
fn missing_findings_wrapper_fields_preserve_existing_state_bytes() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The worker validates reports.\n").unwrap();
    let state_directory = root.path().join("state");
    initialize_files(
        &[FileInput::new(document, Some("guide.md".to_owned()))],
        &[],
        &[],
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let state_path = state_directory.join("audit-state.json");
    let initialized: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(initialized["checksRun"], json!([]));
    let original = fs::read(&state_path).unwrap();
    let findings_path = root.path().join("findings.json");
    fs::write(&findings_path, b"{}").unwrap();

    validate_findings_file(
        &state_directory,
        &findings_path,
        true,
        &NativeProcess::new(root.path()),
        &SystemClock::default(),
    )
    .unwrap_err();

    assert_eq!(fs::read(&state_path).unwrap(), original);
    fs::write(
        findings_path,
        br#"{"schemaVersion":1,"semanticReviewCompleted":true,"checksRun":["hidden-actor"],"findings":[]}"#,
    )
    .unwrap();
    validate_findings_file(
        &state_directory,
        &root.path().join("findings.json"),
        false,
        &NativeProcess::new(root.path()),
        &SystemClock::default(),
    )
    .unwrap();
    let state: Value = serde_json::from_slice(&fs::read(state_path).unwrap()).unwrap();
    assert_eq!(state["checksRun"], json!(["hidden-actor"]));
}

#[test]
fn blank_rejection_rationale_preserves_verdict_and_state_bytes() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The worker validates reports.\n").unwrap();
    let state_directory = root.path().join("state");
    initialize_files(
        &[FileInput::new(document, Some("guide.md".to_owned()))],
        &[],
        &[],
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
            "checksRun": ["hidden-actor"],
            "findings": [{
                "findingId": "reader-1",
                "axis": "readerEffort",
                "checkId": "hidden-actor",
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
        &NativeProcess::new(root.path()),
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
        record_feedback_file(
            &state_directory,
            &feedback_path,
            &NativeProcess::new(root.path()),
            &SystemClock::default(),
        )
        .unwrap_err();
        let current = fs::read(&state_path).unwrap();
        assert_eq!(current, original);
        let current_state: Value = serde_json::from_slice(&current).unwrap();
        assert_eq!(current_state["verdict"], original_state["verdict"]);
    }
}

#[test]
fn feedback_file_requires_completed_semantic_review_without_publishing_changes() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The worker validates reports.\n").unwrap();
    let state_directory = root.path().join("state");
    initialize_files(
        &[FileInput::new(document, Some("guide.md".to_owned()))],
        &[],
        &[],
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let state_path = state_directory.join("audit-state.json");
    let original = fs::read(&state_path).unwrap();
    let feedback_path = root.path().join("feedback.json");
    fs::write(
        &feedback_path,
        serde_json::to_vec(&json!({
            "findingId": "missing",
            "disposition": "missed",
            "missedFinding": {},
            "rationale": "The review omitted this issue."
        }))
        .unwrap(),
    )
    .unwrap();

    let error = record_feedback_file(
        &state_directory,
        &feedback_path,
        &NativeProcess::new(root.path()),
        &SystemClock::default(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("completed semantic review"));
    assert_eq!(fs::read(state_path).unwrap(), original);
}

#[test]
fn explicit_supporting_source_is_snapshotted_without_becoming_a_reading_unit() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("guide.md");
    let support = root.path().join("support.txt");
    fs::write(&document, "The owner acts.\n").unwrap();
    fs::write(&support, "Supporting context.\n").unwrap();
    let state_directory = root.path().join("state");

    initialize_files(
        &[FileInput::new(document, Some("guide.md".to_owned()))],
        std::slice::from_ref(&support),
        &["support.txt".to_owned()],
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();

    let state: Value =
        serde_json::from_slice(&fs::read(state_directory.join("audit-state.json")).unwrap())
            .unwrap();
    assert_eq!(state["readingUnits"].as_array().unwrap().len(), 1);
    assert_eq!(
        state["readingUnits"][0]["touchedScopes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(state["supportingSources"][0]["sourcePath"], "support.txt");
    assert_eq!(
        state["supportingSources"][0]["content"],
        "Supporting context.\n"
    );
}

#[test]
fn current_state_requires_retained_supporting_sources() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("guide.md");
    let state_directory = root.path().join("state");
    fs::write(&document, "The owner acts.\n").unwrap();
    initialize_files(
        &[FileInput::new(document, Some("guide.md".to_owned()))],
        &[],
        &[],
        &state_directory,
        &SystemClock::default(),
    )
    .unwrap();
    let mut state: Value =
        serde_json::from_slice(&fs::read(state_directory.join("audit-state.json")).unwrap())
            .unwrap();
    state.as_object_mut().unwrap().remove("supportingSources");

    let error = serde_json::from_value::<AuditState>(state).unwrap_err();
    assert!(error.to_string().contains("supportingSources"));
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn git_supporting_evidence_is_loaded_from_the_pinned_head_revision() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "-b", "main"]);
    git(&repository, &["config", "user.email", "audit@example.test"]);
    git(&repository, &["config", "user.name", "Audit Test"]);
    fs::write(repository.join("guide.md"), "The owner acts.\n").unwrap();
    fs::write(repository.join("support.txt"), "Pinned support.\n").unwrap();
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "base"]);
    let base = git_stdout(&repository, &["rev-parse", "HEAD"]);

    fs::write(repository.join("guide.md"), "The owner and worker act.\n").unwrap();
    git(&repository, &["commit", "-am", "head"]);
    let head = git_stdout(&repository, &["rev-parse", "HEAD"]);
    let state_directory = root.path().join("state");
    let process = NativeProcess::new(root.path());
    initialize_git(
        &repository,
        &base,
        &head,
        "exact",
        &state_directory,
        &process,
        &SystemClock::default(),
    )
    .unwrap();
    fs::write(
        repository.join("support.txt"),
        "Uncommitted worktree text.\n",
    )
    .unwrap();

    let findings_path = root.path().join("findings.json");
    fs::write(
        &findings_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "semanticReviewCompleted": true,
            "checksRun": ["hidden-actor"],
            "findings": [{
                "findingId": "support",
                "axis": "readerEffort",
                "checkId": "hidden-actor",
                "summary": "Clarify the actors.",
                "readerConsequence": "The reader cannot distinguish the roles.",
                "evidence": {
                    "sourcePath": "guide.md",
                    "quote": "The owner and worker act.",
                    "startLine": 1,
                    "endLine": 1,
                    "startColumn": 1,
                    "endColumn": 25
                },
                "supportingEvidence": [{
                    "sourcePath": "support.txt",
                    "quote": "Pinned support.",
                    "startLine": 1,
                    "endLine": 1,
                    "startColumn": 1,
                    "endColumn": 15
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    validate_findings_file(
        &state_directory,
        &findings_path,
        false,
        &process,
        &SystemClock::default(),
    )
    .unwrap();
    let state: Value =
        serde_json::from_slice(&fs::read(state_directory.join("audit-state.json")).unwrap())
            .unwrap();
    assert_eq!(
        state["supportingSources"][0]["content"],
        "Pinned support.\n"
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn git_supporting_evidence_rejects_tree_objects() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "-b", "main"]);
    git(&repository, &["config", "user.email", "audit@example.test"]);
    git(&repository, &["config", "user.name", "Audit Test"]);
    fs::write(repository.join("guide.md"), "The owner acts.\n").unwrap();
    fs::create_dir_all(repository.join("packages")).unwrap();
    fs::write(repository.join("packages/support.txt"), "Support.\n").unwrap();
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "base"]);
    let base = git_stdout(&repository, &["rev-parse", "HEAD"]);
    fs::write(repository.join("guide.md"), "The worker acts.\n").unwrap();
    git(&repository, &["commit", "-am", "head"]);
    let head = git_stdout(&repository, &["rev-parse", "HEAD"]);
    let state_directory = root.path().join("state");
    let process = NativeProcess::new(root.path());
    initialize_git(
        &repository,
        &base,
        &head,
        "exact",
        &state_directory,
        &process,
        &SystemClock::default(),
    )
    .unwrap();
    let findings_path = root.path().join("findings.json");
    fs::write(
        &findings_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "semanticReviewCompleted": true,
            "checksRun": ["hidden-actor"],
            "findings": [{
                "findingId": "tree",
                "axis": "readerEffort",
                "checkId": "hidden-actor",
                "summary": "Do not cite directories.",
                "readerConsequence": "The evidence cannot identify a source file.",
                "evidence": {
                    "sourcePath": "guide.md",
                    "quote": "The worker acts.",
                    "startLine": 1,
                    "endLine": 1,
                    "startColumn": 1,
                    "endColumn": 16
                },
                "supportingEvidence": [{
                    "sourcePath": "packages",
                    "quote": "",
                    "startLine": 1,
                    "endLine": 1,
                    "startColumn": 1,
                    "endColumn": 1
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let error = validate_findings_file(
        &state_directory,
        &findings_path,
        false,
        &process,
        &SystemClock::default(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("must be a Git blob"));
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn git_mode_admits_rust_docs_and_filters_code_only_changed_lines() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "-b", "main"]);
    git(&repository, &["config", "user.email", "audit@example.test"]);
    git(&repository, &["config", "user.name", "Audit Test"]);
    fs::write(
        repository.join("lib.rs"),
        "pub fn run() {\n    let value = 1;\n}\n/// Returns the owner.\n",
    )
    .unwrap();
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "base"]);
    let base = git_stdout(&repository, &["rev-parse", "HEAD"]);
    fs::write(
        repository.join("lib.rs"),
        "pub fn run() {\n    let value = 2;\n}\n/// Returns the worker.\n",
    )
    .unwrap();
    git(&repository, &["commit", "-am", "head"]);
    let head = git_stdout(&repository, &["rev-parse", "HEAD"]);
    let state_directory = root.path().join("state");

    initialize_git(
        &repository,
        &base,
        &head,
        "exact",
        &state_directory,
        &NativeProcess::new(root.path()),
        &SystemClock::default(),
    )
    .unwrap();
    let state: Value =
        serde_json::from_slice(&fs::read(state_directory.join("audit-state.json")).unwrap())
            .unwrap();

    assert_eq!(state["readingUnits"].as_array().unwrap().len(), 1);
    assert_eq!(state["readingUnits"][0]["sourcePath"], "lib.rs");
    assert_eq!(state["readingUnits"][0]["changedHeadLines"], json!([2, 4]));
    assert_eq!(
        state["readingUnits"][0]["touchedScopes"],
        json!([{"startLine": 4, "endLine": 4}])
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn deletion_only_markdown_edit_touches_surviving_section() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "-b", "main"]);
    git(&repository, &["config", "user.email", "audit@example.test"]);
    git(&repository, &["config", "user.name", "Audit Test"]);
    fs::write(
        repository.join("guide.md"),
        "# Contract\nRemove this sentence.\nKeep this sentence.\n",
    )
    .unwrap();
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "base"]);
    let base = git_stdout(&repository, &["rev-parse", "HEAD"]);
    fs::write(
        repository.join("guide.md"),
        "# Contract\nKeep this sentence.\n",
    )
    .unwrap();
    git(&repository, &["commit", "-am", "head"]);
    let head = git_stdout(&repository, &["rev-parse", "HEAD"]);
    let state_directory = root.path().join("state");

    initialize_git(
        &repository,
        &base,
        &head,
        "exact",
        &state_directory,
        &NativeProcess::new(root.path()),
        &SystemClock::default(),
    )
    .unwrap();
    let state: Value =
        serde_json::from_slice(&fs::read(state_directory.join("audit-state.json")).unwrap())
            .unwrap();

    assert_eq!(state["readingUnits"].as_array().unwrap().len(), 1);
    assert_eq!(
        state["readingUnits"][0]["touchedScopes"],
        json!([{"startLine": 1, "endLine": 2}])
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn deletion_only_rust_edit_touches_surviving_doc_block() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "-b", "main"]);
    git(&repository, &["config", "user.email", "audit@example.test"]);
    git(&repository, &["config", "user.name", "Audit Test"]);
    fs::write(
        repository.join("lib.rs"),
        "/// First contract line.\n/// Remove this contract line.\n/// Keep this contract line.\npub fn run() {}\n",
    )
    .unwrap();
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "base"]);
    let base = git_stdout(&repository, &["rev-parse", "HEAD"]);
    fs::write(
        repository.join("lib.rs"),
        "/// First contract line.\n/// Keep this contract line.\npub fn run() {}\n",
    )
    .unwrap();
    git(&repository, &["commit", "-am", "head"]);
    let head = git_stdout(&repository, &["rev-parse", "HEAD"]);
    let state_directory = root.path().join("state");

    initialize_git(
        &repository,
        &base,
        &head,
        "exact",
        &state_directory,
        &NativeProcess::new(root.path()),
        &SystemClock::default(),
    )
    .unwrap();
    let state: Value =
        serde_json::from_slice(&fs::read(state_directory.join("audit-state.json")).unwrap())
            .unwrap();

    assert_eq!(state["readingUnits"].as_array().unwrap().len(), 1);
    assert_eq!(
        state["readingUnits"][0]["touchedScopes"],
        json!([{"startLine": 1, "endLine": 2}])
    );
}

fn git(repository: &Path, arguments: &[&str]) {
    let output = isolated_git_command(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn isolated_git_command(repository: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repository)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    #[cfg(unix)]
    command.env("GIT_CONFIG_GLOBAL", "/dev/null");
    #[cfg(windows)]
    command.env("GIT_CONFIG_GLOBAL", "NUL");
    command
}

fn git_stdout(repository: &Path, arguments: &[&str]) -> String {
    let output = isolated_git_command(repository)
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
