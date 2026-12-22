//! Exercises private attempt publication and write-once aggregation.
#![expect(
    clippy::indexing_slicing,
    reason = "The tests assert fixed positions in test-owned aggregate fixtures"
)]

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::json;
use ss_ai_review_workflow::private_outputs;
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_review_workflow::worker_input::{
    AssignmentOptions, PrepareFilterWorkersOptions, PrepareReviewWorkersOptions,
    PrepareWriteupAssignmentsOptions, create_assignment_with_expectations, prepare_filter_workers,
    prepare_review_workers, prepare_writeup_assignments, read_documents,
};
use ss_ai_review_workflow::{review_filter, review_work};
use ss_ai_runtime::{Clock, LockMode, NativeProcess, ResourceLock};
use tempfile::TempDir;

/// Supplies deterministic timestamps without using process-global time.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        "2026-12-19T20:00:00Z"
            .parse()
            .expect("valid test timestamp")
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        Ok(())
    }
}

/// Pauses one contention retry so tests can publish competing assignment state.
struct BlockingContentionClock {
    entered: mpsc::Sender<()>,
    release: Arc<Mutex<mpsc::Receiver<()>>>,
}

impl Clock for BlockingContentionClock {
    fn now(&self) -> Timestamp {
        FixedClock.now()
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        self.entered.send(()).expect("contention notification");
        self.release
            .lock()
            .expect("contention release lock")
            .recv()
            .expect("contention release");
        Ok(())
    }
}

#[test]
fn open_assignment_tracks_only_published_unfinished_reservations() {
    let temporary = TempDir::new().expect("temporary directory");
    let output = temporary.path().join("item");
    let (ordinal, reservation) = private_outputs::reserve_attempt(&output, "").expect("reserve");
    assert!(!private_outputs::has_open_assignment(&output).expect("empty reservation"));
    std::fs::write(reservation.join("assignment.json"), b"{}").expect("assignment");
    assert!(private_outputs::has_open_assignment(&output).expect("open assignment"));
    std::fs::write(output.join(format!("attempt-{ordinal}.json")), b"{}").expect("attempt");
    assert!(!private_outputs::has_open_assignment(&output).expect("finished assignment"));
}

/// A held item lock serializes overlapping refill decisions around publication.
#[test]
fn overlapping_refills_do_not_dispatch_the_same_item_twice() {
    let temporary = TempDir::new().expect("temporary directory");
    let output = temporary.path().join("item");
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let first = thread::spawn({
        let output = output.clone();
        move || {
            private_outputs::with_assignment_refill(&output, &FixedClock, |_| {
                entered_tx.send(()).expect("first refill entered lock");
                release_rx.recv().expect("first refill released");
                if private_outputs::has_open_assignment(&output)? {
                    return Ok(false);
                }
                let (_, reservation) = private_outputs::reserve_attempt(&output, "")?;
                std::fs::write(reservation.join("assignment.json"), b"{}")
                    .expect("assignment publication");
                Ok(true)
            })
        }
    });
    entered_rx.recv().expect("first refill acquired item lock");

    let (started_tx, started_rx) = mpsc::channel();
    let second = thread::spawn({
        move || {
            started_tx.send(()).expect("second refill started");
            private_outputs::with_assignment_refill(&output, &FixedClock, |_| {
                if private_outputs::has_open_assignment(&output)? {
                    return Ok(false);
                }
                let (_, reservation) = private_outputs::reserve_attempt(&output, "")?;
                std::fs::write(reservation.join("assignment.json"), b"{}")
                    .expect("assignment publication");
                Ok(true)
            })
        }
    });
    started_rx.recv().expect("second refill attempted overlap");
    release_tx.send(()).expect("release first refill");

    let first_dispatched = first
        .join()
        .expect("first refill thread")
        .expect("first refill");
    let second_dispatched = second
        .join()
        .expect("second refill thread")
        .expect("second refill");
    assert!(first_dispatched);
    assert!(!second_dispatched);
    assert_eq!(
        std::fs::read_dir(temporary.path().join("item"))
            .expect("item directory")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with("-assignment"))
            .count(),
        1
    );
}

/// Continuations retain the caller's page budget and fit inside that budget.
#[test]
fn packed_document_continuation_retains_small_page_budget() {
    let temporary = TempDir::new().expect("temporary directory");
    let assignment_directory = temporary.path().join("assignment");
    std::fs::create_dir_all(&assignment_directory).expect("assignment directory");
    let document_path = assignment_directory.join("prompt.md");
    let document = "x".repeat(12_000);
    std::fs::write(&document_path, &document).expect("document");
    let assignment_path = assignment_directory.join("assignment.json");
    let draft_path = assignment_directory.join("draft.json");
    let diagnostics_path = assignment_directory.join("diagnostics.json");
    std::fs::write(
        &assignment_path,
        serde_json::to_vec(&json!({
            "schemaVersion": ss_ai_review_context::WORKER_ASSIGNMENT_SCHEMA_VERSION,
            "phase": "filter",
            "resume": false,
            "sourceRoot": temporary.path(),
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "outputPath": draft_path,
            "inputPath": assignment_directory.join("input.json"),
            "diagnosticsPath": diagnostics_path,
            "contextPath": null,
            "groupId": "group-1",
            "manifestPath": assignment_directory.join("manifest.json"),
            "documents": [{
                "id": "prompt",
                "path": document_path,
                "sha256": ss_ai_review_context::bytes_hash(document.as_bytes()),
                "sizeBytes": document.len(),
                "lineCount": 1
            }]
        }))
        .expect("assignment bytes"),
    )
    .expect("assignment");

    let page = read_documents(&assignment_path, None, 0, 4096, &FixedClock).expect("packed page");
    let command = page["nextCommand"]
        .as_str()
        .expect("packed continuation command");
    assert!(command.contains("--max-bytes 4096"));
    assert!(
        serde_json::to_vec(&page)
            .expect("page serialization")
            .len()
            .saturating_add(if cfg!(windows) { 2 } else { 1 })
            <= 4096
    );
}

/// Spill fallbacks keep a valid caller budget in the persisted continuation.
#[test]
fn spilled_packed_continuation_retains_valid_page_budget() {
    let temporary = TempDir::new().expect("temporary directory");
    let assignment_directory = temporary.path().join("assignment");
    std::fs::create_dir_all(&assignment_directory).expect("assignment directory");
    let document_path = assignment_directory.join("prompt.md");
    let document = "x".repeat(10_000);
    std::fs::write(&document_path, &document).expect("document");
    let document_id = "d".repeat(5000);
    let assignment_path = assignment_directory.join("assignment.json");
    std::fs::write(
        &assignment_path,
        serde_json::to_vec(&json!({
            "schemaVersion": ss_ai_review_context::WORKER_ASSIGNMENT_SCHEMA_VERSION,
            "phase": "filter",
            "resume": false,
            "sourceRoot": temporary.path(),
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "outputPath": assignment_directory.join("draft.json"),
            "inputPath": assignment_directory.join("input.json"),
            "diagnosticsPath": assignment_directory.join("diagnostics.json"),
            "contextPath": null,
            "groupId": "group-1",
            "manifestPath": assignment_directory.join("manifest.json"),
            "documents": [{
                "id": document_id,
                "path": document_path,
                "sha256": ss_ai_review_context::bytes_hash(document.as_bytes()),
                "sizeBytes": document.len(),
                "lineCount": 1
            }]
        }))
        .expect("assignment bytes"),
    )
    .expect("assignment");

    let envelope =
        read_documents(&assignment_path, None, 0, 4096, &FixedClock).expect("spilled packed page");
    let spill_path = PathBuf::from(envelope["path"].as_str().expect("spill path"));
    let spilled: serde_json::Value =
        serde_json::from_slice(&std::fs::read(spill_path).expect("spill bytes"))
            .expect("spilled page JSON");
    let command = spilled["nextCommand"]
        .as_str()
        .expect("spilled continuation command");
    assert!(command.contains("--max-bytes 4096"));
    assert!(command.contains("--offset 1"));

    let continued = read_documents(
        &assignment_path,
        Some(document_id.as_str()),
        1,
        4096,
        &FixedClock,
    )
    .expect("continued command arguments parse");
    assert_eq!(continued["delivery"], "file");
}

/// Reviewer envelope errors identify the failing assessment rather than the array.
#[test]
fn reviewer_attempt_diagnostic_includes_nested_assessment_index() {
    let error = review_work::validate_reviewer_attempt_for_test(
        &json!({
            "schemaVersion": 1,
            "reviewerId": "reviewer-1",
            "excludedFiles": [],
            "assessments": [{}, "not an assessment"]
        }),
        "reviewer-1",
    )
    .expect_err("primitive assessment rejected");

    assert!(error.to_string().contains("at assessments[1]"));
}

fn write_filter_manifest(root: &Path) -> (PathBuf, PathBuf) {
    let output_directory = root.join("outputs/group-1");
    std::fs::create_dir_all(&output_directory).expect("filter output directory");
    let manifest_path = root.join("manifest.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 3,
            "repositoryRoot": root,
            "sourceRoot": root,
            "pinnedCommit": null,
            "sourceGeneration": 1,
            "upstreamArtifactDigest": "A".repeat(64),
            "scopePath": root.join("scope.md"),
            "overviewPath": root.join("overview.md"),
            "includePreExisting": false,
            "repositoryInstructions": false,
            "inventoryPath": root.join("inventory.json"),
            "fileGroupsPath": root.join("file-groups.json"),
            "focusAreaDirectory": root.join("focus-areas"),
            "catalogPath": root.join("focus-area-catalog.md"),
            "inputsDirectory": root.join("inputs"),
            "outputsDirectory": root.join("outputs"),
            "focusAreas": [{
                "focusAreaId": "focus-1",
                "title": "Focus one",
                "fileName": "focus-1.md",
                "focusAreaPath": root.join("focus-areas/focus-1.md"),
                "applicability": []
            }],
            "groups": [{
                "groupId": "group-1",
                "fileCount": 1,
                "files": [{
                    "path": "src/lib.rs",
                    "sizeBytes": 1,
                    "change": "modified"
                }],
                "inputPath": root.join("inputs/group-1.json"),
                "outputDirectory": output_directory
            }],
            "sealedDecisionsPath": root.join("sealed-decisions.json")
        }))
        .expect("manifest bytes"),
    )
    .expect("manifest");
    (manifest_path, output_directory)
}

fn write_filter_assignment(
    root: &Path,
    manifest_path: &Path,
    assignment_directory: &Path,
    decision: &serde_json::Value,
) -> (PathBuf, PathBuf) {
    let assignment_path = assignment_directory.join("assignment.json");
    let draft_path = assignment_directory.join("draft.json");
    std::fs::write(
        &assignment_path,
        serde_json::to_vec(&json!({
            "schemaVersion": ss_ai_review_context::WORKER_ASSIGNMENT_SCHEMA_VERSION,
            "phase": "filter",
            "resume": false,
            "sourceRoot": root,
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "outputPath": draft_path,
            "inputPath": root.join("inputs/group-1.json"),
            "diagnosticsPath": assignment_directory.join("input-diagnostics.json"),
            "contextPath": null,
            "groupId": "group-1",
            "manifestPath": manifest_path,
            "documents": [{
                "id": "prompt",
                "path": assignment_directory.join("prompt.md"),
                "sha256": "A".repeat(64),
                "sizeBytes": 1,
                "lineCount": 1
            }]
        }))
        .expect("assignment bytes"),
    )
    .expect("assignment");
    std::fs::write(
        &draft_path,
        serde_json::to_vec(decision).expect("decision bytes"),
    )
    .expect("draft");
    (assignment_path, draft_path)
}

fn filter_decision(reason: &str) -> serde_json::Value {
    json!({
        "schemaVersion": 3,
        "groupId": "group-1",
        "inspectedFileContents": false,
        "decisions": [{
            "focusAreaId": "focus-1",
            "relevant": true,
            "reason": reason
        }]
    })
}

/// A retry cannot replace an earlier accepted attempt or coordinator aggregate.
#[test]
fn competing_attempts_and_aggregates_are_create_once() {
    let temporary = TempDir::new().expect("temporary directory");
    let outputs = temporary.path().join("outputs");

    private_outputs::publish_attempt(
        &outputs,
        "reviewer-1",
        1,
        &json!({"schemaVersion": 1, "value": "accepted"}),
        &FixedClock,
    )
    .expect("first attempt publishes");
    let conflict = private_outputs::publish_attempt(
        &outputs,
        "reviewer-1",
        1,
        &json!({"schemaVersion": 1, "value": "late retry"}),
        &FixedClock,
    );
    _ = conflict.expect_err("duplicate attempt must fail");

    let (attempts, invalid) =
        private_outputs::attempts(&outputs.join("reviewer-1"), "", &FixedClock)
            .expect("attempt scan");
    assert!(invalid.is_empty());
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        attempts
            .first()
            .and_then(|attempt| attempt.value.get("value"))
            .and_then(serde_json::Value::as_str),
        Some("accepted")
    );

    let aggregate = temporary.path().join("review-detection.json");
    assert!(
        private_outputs::publish_once(
            &aggregate,
            &json!({"schemaVersion": 1, "accepted": true}),
            &FixedClock,
        )
        .expect("first aggregate")
    );
    assert!(
        !private_outputs::publish_once(
            &aggregate,
            &json!({"schemaVersion": 1, "accepted": false}),
            &FixedClock,
        )
        .expect("aggregate resume")
    );
}

/// A resumed scan accepts present valid attempts and reports only malformed peers.
#[test]
fn interrupted_publication_resumes_from_valid_attempts() {
    let temporary = TempDir::new().expect("temporary directory");
    let outputs = temporary.path().join("outputs");
    private_outputs::publish_attempt(
        &outputs,
        "reviewer-1",
        2,
        &json!({"schemaVersion": 1, "assessments": []}),
        &FixedClock,
    )
    .expect("surviving valid attempt");
    let item = outputs.join("reviewer-1");
    std::fs::create_dir_all(&item).expect("attempt directory");
    std::fs::write(item.join("attempt-3.json"), b"{partial").expect("interrupted attempt fixture");

    let (attempts, invalid) =
        private_outputs::attempts(&item, "", &FixedClock).expect("resume scan");
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts.first().map(|attempt| attempt.number), Some(2));
    assert_eq!(invalid.len(), 1);
}

/// All filenames reserve ordinals, including interrupted malformed publication.
#[test]
fn next_attempt_skips_malformed_and_existing_ordinals() {
    let temporary = TempDir::new().expect("temporary directory");
    let item = temporary.path().join("reviewer-1");
    std::fs::create_dir_all(&item).expect("item directory");
    std::fs::write(item.join("attempt-1.json"), b"{partial").expect("partial attempt");
    std::fs::write(item.join("attempt-7.json"), br#"{"schemaVersion":1}"#).expect("valid attempt");
    assert_eq!(
        private_outputs::next_attempt_number(temporary.path(), "reviewer-1").expect("next ordinal"),
        8
    );
}

#[test]
fn overlapping_preparation_reservations_are_unique() {
    let temporary = TempDir::new().expect("temporary directory");
    let first = private_outputs::reserve_attempt(temporary.path(), "reviewer-1")
        .expect("first reservation");
    let second = private_outputs::reserve_attempt(temporary.path(), "reviewer-1")
        .expect("overlapping reservation");
    assert_eq!(first.0, 1);
    assert_eq!(second.0, 2);
    assert_ne!(first.1, second.1);
}

/// Private assignment drafts are invisible until the native recorder publishes them.
#[test]
fn filter_drafts_do_not_complete_groups() {
    let temporary = TempDir::new().expect("temporary directory");
    let root = temporary.path().join("review filter O'Brien");
    std::fs::create_dir_all(&root).expect("filter root");
    let (manifest_path, output_directory) = write_filter_manifest(&root);
    let (_, assignment_directory) =
        private_outputs::reserve_attempt(&output_directory, "").expect("reserved attempt");
    _ = write_filter_assignment(
        &root,
        &manifest_path,
        &assignment_directory,
        &filter_decision("Applicable."),
    );

    let status = review_filter::status(&manifest_path, &FixedClock).expect("filter status");
    assert_eq!(status["allComplete"], false);
    assert_eq!(status["completedGroupIds"], json!([]));
    assert_eq!(status["missingGroupIds"], json!(["group-1"]));
    let (attempts, invalid) =
        private_outputs::attempts(&output_directory, "", &FixedClock).expect("attempt scan");
    assert!(attempts.is_empty());
    assert!(invalid.is_empty());
}

/// A later reserved assignment can complete before an earlier outstanding assignment.
#[test]
fn filter_attempts_publish_to_assignment_reserved_ordinals_in_reverse_order() {
    let temporary = TempDir::new().expect("temporary directory");
    let root = temporary.path().join("review-filter");
    std::fs::create_dir_all(&root).expect("filter root");
    let (manifest_path, output_directory) = write_filter_manifest(&root);
    let (first_ordinal, first_directory) =
        private_outputs::reserve_attempt(&output_directory, "").expect("first reservation");
    let (second_ordinal, second_directory) =
        private_outputs::reserve_attempt(&output_directory, "").expect("second reservation");
    let (first_assignment, first_draft) = write_filter_assignment(
        &root,
        &manifest_path,
        &first_directory,
        &filter_decision("Applicable."),
    );
    let (second_assignment, second_draft) = write_filter_assignment(
        &root,
        &manifest_path,
        &second_directory,
        &filter_decision("Applicable."),
    );

    let second_receipt = review_filter::record_decision(
        &manifest_path,
        &second_draft,
        &second_assignment,
        &FixedClock,
    )
    .expect("second attempt completes first");
    assert_eq!(
        Path::new(&second_receipt.decision_path),
        output_directory.join(format!("attempt-{second_ordinal}.json"))
    );
    let first_receipt = review_filter::record_decision(
        &manifest_path,
        &first_draft,
        &first_assignment,
        &FixedClock,
    )
    .expect("first attempt completes later");
    assert_eq!(
        Path::new(&first_receipt.decision_path),
        output_directory.join(format!("attempt-{first_ordinal}.json"))
    );
    let (attempts, invalid) =
        private_outputs::attempts(&output_directory, "", &FixedClock).expect("attempt scan");
    assert!(invalid.is_empty());
    assert_eq!(
        attempts
            .iter()
            .map(|attempt| attempt.number)
            .collect::<Vec<_>>(),
        vec![first_ordinal, second_ordinal]
    );
}

#[test]
fn direct_filter_assignment_reserves_a_recordable_draft_path() {
    let temporary = TempDir::new().expect("temporary directory");
    let session = temporary.path();
    std::fs::create_dir_all(session.join("src")).expect("source directory");
    std::fs::write(session.join("src/lib.rs"), "pub fn run() {}\n").expect("source file");
    let source = prepare_source(
        &PrepareSourceOptions {
            session_state: session,
            worktree_root_override: None,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(session),
            pinned_commit: None,
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(session),
        &FixedClock,
    )
    .expect("source authority");
    let (manifest_path, output_directory) = write_filter_manifest(session);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest bytes"))
            .expect("manifest JSON");
    manifest["repositoryRoot"] = json!(source.source_root);
    manifest["sourceRoot"] = json!(source.source_root);
    manifest["sourceGeneration"] = json!(source.generation);
    std::fs::write(
        &manifest_path,
        serde_json::to_vec(&manifest).expect("updated manifest bytes"),
    )
    .expect("updated manifest");
    for (name, contents) in [
        ("scope.md", "# Scope\n"),
        ("overview.md", "# Overview\n"),
        ("focus-area-catalog.md", "# Focus areas\n"),
    ] {
        std::fs::write(session.join(name), contents).expect("required filter input");
    }

    let skill_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let result = create_assignment_with_expectations(
        &AssignmentOptions {
            phase: "filter",
            session_state: session,
            scope_path: Some(&session.join("scope.md")),
            output_directory: &output_directory,
            skill_root: &skill_root,
            executable: &std::env::current_exe().expect("test executable"),
            manifest_path: None,
            shard_manifest_path: None,
            shard_id: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: Some(&manifest_path),
            group_id: Some("group-1"),
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            resume: false,
            repository_instructions: Some(false),
            include_pre_existing: Some(false),
        },
        None,
        Some(source.generation),
        &FixedClock,
    )
    .expect("direct filter assignment");
    let assignment_path =
        PathBuf::from(result["assignmentPath"].as_str().expect("assignment path"));
    let assignment_directory = assignment_path.parent().expect("assignment directory");
    assert_eq!(
        assignment_directory
            .file_name()
            .and_then(|name| name.to_str()),
        Some(".attempt-1-assignment")
    );
    assert_eq!(
        assignment_directory.parent(),
        Some(output_directory.as_path())
    );
    let draft_path = assignment_directory.join("draft.json");
    std::fs::write(
        &draft_path,
        serde_json::to_vec(&filter_decision("Applicable.")).expect("decision bytes"),
    )
    .expect("decision draft");
    let receipt =
        review_filter::record_decision(&manifest_path, &draft_path, &assignment_path, &FixedClock)
            .expect("reserved draft records");
    assert_eq!(
        Path::new(&receipt.decision_path),
        output_directory.join("attempt-1.json")
    );
    assert!(assignment_directory.exists());

    let refill = prepare_filter_workers(
        &PrepareFilterWorkersOptions {
            filter_manifest_path: &manifest_path,
            session_state: session,
            output_directory: &session.join("outputs"),
            skill_root: &skill_root,
            executable: &std::env::current_exe().expect("test executable"),
            count: NonZeroUsize::MIN,
            include_open_assignments: true,
            context_path: None,
            max_bytes: 16_384,
            expected_commit: None,
            expected_generation: Some(source.generation),
        },
        &FixedClock,
    )
    .expect("completed item refill");
    assert_eq!(
        refill["items"].as_array().expect("refill items"),
        &Vec::<serde_json::Value>::new(),
        "a published attempt completes its retained reservation"
    );
}

/// A failed reviewer preparation does not consume its reserved attempt ordinal.
#[test]
fn failed_reviewer_preparation_removes_reserved_assignment_directory() {
    let temporary = TempDir::new().expect("temporary directory");
    let session = temporary.path();
    let review = session.join("review-work");
    let reviewer_output = review.join("outputs/reviewer-1");
    let input = review.join("inputs/reviewer-1.json");
    let focus_area = session.join("focus-areas/focus-1.md");
    let overview = session.join("content-overview.md");
    let scope = session.join("scope.md");
    let inventory = session.join("file-inventory.json");
    let file_groups = session.join("file-groups.json");
    let filter = review.join("filter-decisions.json");
    let manifest_path = review.join("manifest.json");

    std::fs::create_dir_all(&reviewer_output).expect("reviewer output directory");
    std::fs::create_dir_all(input.parent().expect("reviewer input parent"))
        .expect("reviewer input directory");
    std::fs::create_dir_all(focus_area.parent().expect("focus area parent"))
        .expect("focus area directory");
    std::fs::create_dir_all(session.join("src")).expect("source directory");
    std::fs::write(session.join("src/lib.rs"), b"pub fn run() {}\n").expect("source file");
    let source = prepare_source(
        &PrepareSourceOptions {
            session_state: session,
            worktree_root_override: None,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(session),
            pinned_commit: None,
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(session),
        &FixedClock,
    )
    .expect("source authority");
    std::fs::write(&scope, b"# Review scope\n").expect("scope");
    std::fs::write(&overview, b"# Content overview\n").expect("content overview");
    std::fs::write(&focus_area, b"# Focus one\n").expect("focus area");
    std::fs::write(
        &input,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "assignedGroupIds": ["group-1"],
            "items": [{
                "groupId": "group-1",
                "files": [{
                    "path": session.join("src/lib.rs"),
                    "sizeBytes": 15,
                    "change": "modified"
                }]
            }],
            "precursorExclusions": []
        }))
        .expect("reviewer input bytes"),
    )
    .expect("reviewer input");
    std::fs::write(
        &inventory,
        serde_json::to_vec(&json!([{
            "path": session.join("src/lib.rs"),
            "sizeBytes": 15,
            "change": "modified"
        }]))
        .expect("inventory bytes"),
    )
    .expect("inventory");
    std::fs::write(&file_groups, br#"{"schemaVersion":1,"groups":[]}"#).expect("file groups");
    let filter_bytes =
        serde_json::to_vec(&json!({"schemaVersion": 3, "focusAreas": [], "groups": []}))
            .expect("filter bytes");
    std::fs::write(&filter, &filter_bytes).expect("filter");
    std::fs::write(
        &manifest_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 5,
            "sourceRoot": source.source_root,
            "pinnedCommit": null,
            "repositoryRoot": source.source_root,
            "sourceGeneration": source.generation,
            "upstreamArtifactDigest": ss_ai_review_context::bytes_hash(&filter_bytes),
            "filterDecisionsPath": filter,
            "scopePath": scope,
            "reviewDetectionPath": review.join("review-detection.json"),
            "writeupManifestPath": review.join("writeup-manifest.json"),
            "findingsIndexPath": review.join("findings-index.json"),
            "inputsDirectory": review.join("inputs"),
            "outputsDirectory": review.join("outputs"),
            "writeupOutputsDirectory": review.join("writeup-outputs"),
            "inventoryPath": inventory,
            "fileGroupsPath": file_groups,
            "overviewPath": overview,
            "repositoryInstructions": false,
            "includePreExisting": false,
            "reviewers": [{
                "reviewerId": "reviewer-1",
                "focusArea": focus_area,
                "dispatch": "review",
                "inputPath": input,
                "outputDirectory": reviewer_output,
                "artifactPath": session.join("artifacts/reviewer-1.json"),
                "shardIndex": 0,
                "shardCount": 1
            }]
        }))
        .expect("manifest bytes"),
    )
    .expect("manifest");

    let skill_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let options = PrepareReviewWorkersOptions {
        manifest_path: &manifest_path,
        session_state: session,
        output_directory: &review,
        skill_root: &skill_root,
        executable: &std::env::current_exe().expect("test executable"),
        count: None,
        include_open_assignments: false,
        max_bytes: 16_384,
        expected_commit: None,
        expected_generation: Some(source.generation),
        context_path: None,
    };
    let error =
        prepare_review_workers(&options, &FixedClock).expect_err("missing references rejected");
    assert!(error.to_string().contains("references.md"));
    assert_assignment_directory_names(&reviewer_output, &[]);

    std::fs::write(session.join("references.md"), b"# References\n").expect("references");
    let prepared = prepare_review_workers(&options, &FixedClock).expect("reviewer preparation");
    let assignment = PathBuf::from(
        prepared["items"][0]["assignmentPath"]
            .as_str()
            .expect("assignment path"),
    );
    assert_eq!(
        assignment.parent().and_then(Path::file_name),
        Some(std::ffi::OsStr::new(".attempt-1-assignment"))
    );
    assert_assignment_directory_names(&reviewer_output, &[".attempt-1-assignment"]);
}

fn assert_assignment_directory_names(output: &Path, expected: &[&str]) {
    let mut actual = std::fs::read_dir(output)
        .expect("reviewer output")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_dir())
                && entry.file_name().to_string_lossy().starts_with(".attempt-")
                && entry.file_name().to_string_lossy().ends_with("-assignment")
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    actual.sort();
    assert_eq!(actual, expected);
}

/// Re-recording is idempotent only while the assignment's draft remains identical.
#[test]
fn filter_recording_replays_identical_decisions_and_rejects_conflicts() {
    let temporary = TempDir::new().expect("temporary directory");
    let root = temporary.path().join("review-filter");
    std::fs::create_dir_all(&root).expect("filter root");
    let (manifest_path, output_directory) = write_filter_manifest(&root);
    let (_, assignment_directory) =
        private_outputs::reserve_attempt(&output_directory, "").expect("reserved attempt");
    let (assignment_path, draft_path) = write_filter_assignment(
        &root,
        &manifest_path,
        &assignment_directory,
        &filter_decision("Applicable."),
    );

    let first =
        review_filter::record_decision(&manifest_path, &draft_path, &assignment_path, &FixedClock)
            .expect("first recording");
    assert!(!first.already_recorded);
    let replay =
        review_filter::record_decision(&manifest_path, &draft_path, &assignment_path, &FixedClock)
            .expect("identical replay");
    assert!(replay.already_recorded);
    assert_eq!(replay.decision_path, first.decision_path);

    std::fs::write(
        &draft_path,
        serde_json::to_vec(&filter_decision("Conflicting interpretation."))
            .expect("conflicting decision bytes"),
    )
    .expect("conflicting draft");
    _ = review_filter::record_decision(&manifest_path, &draft_path, &assignment_path, &FixedClock)
        .expect_err("conflicting retry must fail");
}

/// Phase 2A returns the persisted seal after a late competing decision.
#[test]
fn filter_aggregate_remains_authoritative_after_late_attempt() {
    let temporary = TempDir::new().expect("temporary directory");
    let root = temporary.path().join("review-filter");
    let outputs = root.join("outputs/group-1");
    std::fs::create_dir_all(&outputs).expect("filter output");
    let manifest_path = root.join("manifest.json");
    let sealed_path = root.join("sealed-decisions.json");
    let decision = json!({
        "schemaVersion":3,
        "groupId":"group-1",
        "inspectedFileContents":false,
        "decisions":[{"focusAreaId":"focus-1","relevant":true,"reason":"Applicable."}]
    });
    private_outputs::publish_attempt(&root.join("outputs"), "group-1", 1, &decision, &FixedClock)
        .expect("filter attempt");
    std::fs::write(
        &manifest_path,
        serde_json::to_vec(&json!({
            "schemaVersion":3,
            "repositoryRoot":temporary.path(),
            "sourceRoot":temporary.path(),
            "pinnedCommit":null,
            "sourceGeneration":1,
            "upstreamArtifactDigest":"A".repeat(64),
            "scopePath":root.join("scope.md"),
            "overviewPath":root.join("overview.md"),
            "includePreExisting":false,
            "repositoryInstructions":false,
            "inventoryPath":root.join("inventory.json"),
            "fileGroupsPath":root.join("file-groups.json"),
            "focusAreaDirectory":root.join("focus-areas"),
            "catalogPath":root.join("focus-area-catalog.md"),
            "inputsDirectory":root.join("inputs"),
            "outputsDirectory":root.join("outputs"),
            "focusAreas":[{
                "focusAreaId":"focus-1",
                "title":"Focus one",
                "fileName":"focus-1.md",
                "focusAreaPath":root.join("focus-areas/focus-1.md"),
                "applicability":[]
            }],
            "groups":[{
                "groupId":"group-1",
                "fileCount":1,
                "files":[{"path":"src/lib.rs","sizeBytes":1,"change":"modified"}],
                "inputPath":root.join("inputs/group-1.json"),
                "outputDirectory":outputs
            }],
            "sealedDecisionsPath":sealed_path
        }))
        .expect("manifest bytes"),
    )
    .expect("manifest");
    let first =
        review_filter::validate(&manifest_path, true, &FixedClock).expect("first filter aggregate");
    private_outputs::publish_attempt(
        &root.join("outputs"),
        "group-1",
        2,
        &json!({
            "schemaVersion":3,
            "groupId":"group-1",
            "inspectedFileContents":false,
            "decisions":[{"focusAreaId":"focus-1","relevant":false,"reason":"Late conflict."}]
        }),
        &FixedClock,
    )
    .expect("late attempt");
    let resumed = review_filter::validate(&manifest_path, true, &FixedClock)
        .expect("resume filter aggregate");
    assert_eq!(first, resumed);
    assert_eq!(
        resumed["sealedDecisionsSha256"].as_str().map(str::len),
        Some(64)
    );
}

/// Phase 2B derives Phase 2C authority from persisted detection after interruption.
#[test]
fn detection_recovers_writeup_manifest_from_authoritative_aggregate() {
    let temporary = TempDir::new().expect("temporary directory");
    let session = temporary.path();
    let review = session.join("review-work");
    let outputs = review.join("outputs/reviewer-1");
    let inputs = review.join("inputs");
    let writeup_outputs = review.join("writeup-outputs");
    let artifacts = session.join("artifacts");
    std::fs::create_dir_all(&outputs).expect("review outputs");
    std::fs::create_dir_all(&inputs).expect("review inputs");
    std::fs::create_dir_all(&writeup_outputs).expect("writeup outputs");
    std::fs::create_dir_all(&artifacts).expect("artifacts");
    let filter_path = review.join("filter-decisions.json");
    std::fs::write(
        &filter_path,
        serde_json::to_vec(&json!({"schemaVersion":3,"focusAreas":[],"groups":[]}))
            .expect("filter bytes"),
    )
    .expect("filter");
    let input_path = inputs.join("reviewer-1.json");
    std::fs::write(
        &input_path,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "assignedGroupIds":[],
            "items":[],
            "precursorExclusions":[]
        }))
        .expect("input bytes"),
    )
    .expect("input");
    let manifest_path = review.join("manifest.json");
    let manifest_bytes = serde_json::to_vec(&json!({
        "schemaVersion":5,
        "sourceRoot":session,
        "pinnedCommit":null,
        "repositoryRoot":session,
        "sourceGeneration":1,
        "upstreamArtifactDigest":"A".repeat(64),
        "filterDecisionsPath":filter_path,
        "scopePath":session.join("scope.md"),
        "reviewDetectionPath":review.join("review-detection.json"),
        "writeupManifestPath":review.join("writeup-manifest.json"),
        "findingsIndexPath":review.join("findings-index.json"),
        "inputsDirectory":inputs,
        "outputsDirectory":review.join("outputs"),
        "writeupOutputsDirectory":writeup_outputs,
        "inventoryPath":session.join("inventory.json"),
        "reviewers":[{
            "reviewerId":"reviewer-1",
            "focusArea":"focus.md",
            "dispatch":"review",
            "inputPath":input_path,
            "outputDirectory":outputs,
            "artifactPath":artifacts.join("reviewer-1.json")
        }]
    }))
    .expect("manifest bytes");
    std::fs::write(&manifest_path, &manifest_bytes).expect("manifest");
    let detection = json!({
        "schemaVersion":1,
        "manifestSha256":ss_ai_review_context::bytes_hash(&manifest_bytes),
        "reviewers":[{
            "reviewerId":"reviewer-1",
            "excludedFiles":[],
            "assessments":[{"groupId":"group-1","path":"src/lib.rs","disposition":"included"}],
            "precursorExclusions":[]
        }]
    });
    private_outputs::publish_authoritative(
        &review.join("review-detection.json"),
        &detection,
        &FixedClock,
    )
    .expect("persisted detection");

    let resumed = review_work::aggregate_detection(&manifest_path, &FixedClock)
        .expect("resumed detection aggregation");
    assert_eq!(resumed, detection);
    let writeup: serde_json::Value = serde_json::from_slice(
        &std::fs::read(review.join("writeup-manifest.json")).expect("writeup manifest"),
    )
    .expect("parse writeup manifest");
    assert!(writeup["items"][0]["inputPath"].as_str().is_some());
    assert!(writeup["items"][0].get("assessment").is_none());

    private_outputs::publish_attempt(
        &review.join("outputs"),
        "reviewer-1",
        9,
        &json!({
            "schemaVersion":1,
            "reviewerId":"reviewer-1",
            "excludedFiles":[],
            "assessments":[]
        }),
        &FixedClock,
    )
    .expect("late detection attempt");
    let second = review_work::aggregate_detection(&manifest_path, &FixedClock)
        .expect("authoritative detection resume");
    assert_eq!(second, detection);
}

/// Explicit Phase 2C retries stay discoverable by status and aggregation.
#[test]
fn explicit_writeup_assignment_materializes_manifest_owned_attempt() {
    let temporary = TempDir::new().expect("temporary directory");
    let session = temporary.path();
    let review = session.join("review-work");
    let writeup_outputs = review.join("writeup-outputs/reviewer-1-W001");
    let artifact_path = session.join("artifacts/reviewer-1.json");
    std::fs::create_dir_all(&writeup_outputs).expect("writeup outputs");
    std::fs::create_dir_all(artifact_path.parent().expect("artifact parent")).expect("artifacts");
    std::fs::create_dir_all(session.join("src")).expect("source");
    std::fs::write(session.join("src/lib.rs"), "pub fn run() {}\n").expect("source file");
    let source_record = prepare_source(
        &PrepareSourceOptions {
            session_state: session,
            worktree_root_override: None,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(session),
            pinned_commit: None,
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(session),
        &FixedClock,
    )
    .expect("source authority");
    let inventory = session.join("inventory.json");
    std::fs::write(
        &inventory,
        serde_json::to_vec(&json!([{
            "path":session.join("src/lib.rs"),
            "sizeBytes":15,
            "change":"modified"
        }]))
        .expect("inventory"),
    )
    .expect("inventory file");
    let filter_path = review.join("filter-decisions.json");
    std::fs::create_dir_all(&review).expect("review directory");
    let filter_bytes = serde_json::to_vec(&json!({"schemaVersion":3,"focusAreas":[],"groups":[]}))
        .expect("filter bytes");
    std::fs::write(&filter_path, &filter_bytes).expect("filter");
    let manifest_path = review.join("manifest.json");
    let writeup_manifest_path = review.join("writeup-manifest.json");
    let writeup_input_path = review.join("writeup-inputs/reviewer-1-W001.json");
    std::fs::create_dir_all(writeup_input_path.parent().expect("writeup input parent"))
        .expect("writeup inputs");
    std::fs::write(&writeup_input_path, br#"{"schemaVersion":1}"#).expect("writeup input");
    let scope_path = session.join("scope.md");
    std::fs::write(&scope_path, "# Review scope").expect("scope");
    std::fs::write(
        &writeup_manifest_path,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "detectionManifestSha256":"B".repeat(64),
            "items":[{
                "writeupId":"reviewer-1-W001",
                "reviewerId":"reviewer-1",
                "focusArea":"focus.md",
                "artifactPath":artifact_path,
                "inputPath":writeup_input_path,
                "outputDirectory":writeup_outputs
            }]
        }))
        .expect("writeup manifest"),
    )
    .expect("writeup manifest file");
    let manifest_bytes = serde_json::to_vec(&json!({
        "schemaVersion":5,
        "sourceRoot":source_record.source_root,
        "pinnedCommit":null,
        "repositoryRoot":source_record.source_root,
        "sourceGeneration":source_record.generation,
        "upstreamArtifactDigest":ss_ai_review_context::bytes_hash(&filter_bytes),
        "filterDecisionsPath":filter_path,
        "scopePath":scope_path,
        "reviewDetectionPath":review.join("review-detection.json"),
        "writeupManifestPath":writeup_manifest_path,
        "findingsIndexPath":review.join("findings-index.json"),
        "inputsDirectory":review.join("inputs"),
        "outputsDirectory":review.join("outputs"),
        "writeupOutputsDirectory":review.join("writeup-outputs"),
        "inventoryPath":inventory,
        "repositoryInstructions":false,
        "includePreExisting":false,
        "reviewers":[{
            "reviewerId":"reviewer-1",
            "focusArea":"focus.md",
            "dispatch":"review",
            "inputPath":review.join("inputs/reviewer-1.json"),
            "outputDirectory":review.join("outputs/reviewer-1"),
            "artifactPath":artifact_path
        }]
    }))
    .expect("manifest bytes");
    std::fs::write(&manifest_path, &manifest_bytes).expect("manifest");
    let manifest_value: serde_json::Value =
        serde_json::from_slice(&manifest_bytes).expect("manifest value");
    let writeup_item = json!({
        "reviewerId": "reviewer-1",
        "writeupId": "reviewer-1-W001",
        "outputDirectory": writeup_outputs
    });
    let valid_finding = json!({
        "title":"Fix the retry loop",
        "description":"The loop advances without a bound.",
        "reasoning":"A failed request keeps retrying.",
        "consequence":"The call can run indefinitely.",
        "recommendedAction":"Stop after the bounded retry count.",
        "anchor":{"kind":"line","path":"src/lib.rs","startLine":1,"endLine":1,"side":"right"},
        "impactedLocations":[{"path":"src/lib.rs","startLine":1,"endLine":1,"side":"right"}],
        "references":[{"text":"The assigned source path"}]
    });
    let mut bad_finding = valid_finding.clone();
    bad_finding["references"] = json!(["not an object"]);
    let error = review_work::validate_writeup_attempt_for_item_for_test(
        &manifest_value,
        &writeup_item,
        &json!({"schemaVersion":1,"finding":bad_finding}),
        &FixedClock,
    )
    .expect_err("string reference rejected");
    assert!(
        error.to_string().contains("finding.references[0]"),
        "{error}"
    );
    assert!(error.to_string().contains("expected {\"text\":"));
    let mut wrong_reference_text = valid_finding.clone();
    wrong_reference_text["references"][0]["text"] = json!(42);
    let error = review_work::validate_writeup_attempt_for_item_for_test(
        &manifest_value,
        &writeup_item,
        &json!({"schemaVersion":1,"finding":wrong_reference_text}),
        &FixedClock,
    )
    .expect_err("non-string reference text rejected");
    assert!(error.to_string().contains("finding.references[0].text"));
    let mut unrelated_failure = valid_finding.clone();
    unrelated_failure["title"] = json!(42);
    unrelated_failure["references"] = json!(["not an object"]);
    let error = review_work::validate_writeup_attempt_for_item_for_test(
        &manifest_value,
        &writeup_item,
        &json!({"schemaVersion":1,"finding":unrelated_failure}),
        &FixedClock,
    )
    .expect_err("invalid title rejected");
    assert!(error.to_string().contains("finding.title"));
    assert!(!error.to_string().contains("finding.references"));
    let error = review_work::validate_writeup_attempt_for_item_for_test(
        &manifest_value,
        &writeup_item,
        &json!({"schemaVersion":2,"finding":&valid_finding}),
        &FixedClock,
    )
    .expect_err("wrong schema rejected");
    assert!(error.to_string().contains("expected 1"));
    let mut out_of_inventory = valid_finding.clone();
    out_of_inventory["anchor"]["path"] = json!("src/other.rs");
    let error = review_work::validate_writeup_attempt_for_item_for_test(
        &manifest_value,
        &writeup_item,
        &json!({"schemaVersion":1,"finding":out_of_inventory}),
        &FixedClock,
    )
    .expect_err("out-of-inventory path rejected");
    assert!(
        error
            .to_string()
            .contains("src/other.rs' is absent from the reviewed inventory")
    );
    let mut invalid_impacted_location = valid_finding;
    invalid_impacted_location["impactedLocations"][0]["path"] = json!("src/other.rs");
    let error = review_work::validate_writeup_attempt_for_item_for_test(
        &manifest_value,
        &writeup_item,
        &json!({"schemaVersion":1,"finding":invalid_impacted_location}),
        &FixedClock,
    )
    .expect_err("out-of-inventory impacted path rejected");
    assert!(
        error
            .to_string()
            .contains("at finding.impactedLocations[0].path")
    );
    let sibling_error = review_work::parse_manifest_bytes_for_test(
        &writeup_manifest_path,
        &serde_json::to_vec(&json!({
            "schemaVersion":1,
            "detectionManifestSha256":"A".repeat(64),
            "items":[]
        }))
        .expect("sibling manifest bytes"),
        &FixedClock,
    )
    .expect_err("sibling manifest rejected");
    assert!(
        sibling_error
            .to_string()
            .contains("review-work/manifest.json")
    );
    std::fs::write(
        review.join("review-detection.json"),
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "manifestSha256":ss_ai_review_context::bytes_hash(&manifest_bytes),
            "reviewers":[{
                "reviewerId":"reviewer-1",
                "excludedFiles":[],
                "assessments":[],
                "precursorExclusions":[]
            }]
        }))
        .expect("detection bytes"),
    )
    .expect("detection aggregate");
    let items = vec![("reviewer-1".to_owned(), "reviewer-1-W001".to_owned())];
    let rejected = prepare_writeup_assignments(
        &PrepareWriteupAssignmentsOptions {
            manifest_path: &manifest_path,
            session_state: session,
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &std::env::current_exe().expect("test executable"),
            items: &items,
            context_path: None,
            max_bytes: 16_384,
            expected_commit: None,
            expected_generation: Some(source_record.generation),
        },
        &FixedClock,
    )
    .expect_err("initial explicit retry is rejected");
    assert!(rejected.to_string().contains("prepare-writeup-workers"));
    private_outputs::publish_attempt(
        &review.join("writeup-outputs"),
        "reviewer-1-W001",
        1,
        &json!({"schemaVersion": 2, "finding": {"references": []}}),
        &FixedClock,
    )
    .expect("prior failed writeup attempt");
    let prepared = prepare_writeup_assignments(
        &PrepareWriteupAssignmentsOptions {
            manifest_path: &manifest_path,
            session_state: session,
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &std::env::current_exe().expect("test executable"),
            items: &items,
            context_path: None,
            max_bytes: 16_384,
            expected_commit: None,
            expected_generation: Some(source_record.generation),
        },
        &FixedClock,
    )
    .expect("explicit writeup assignment");
    let attempt_path = PathBuf::from(
        prepared["items"][0]["attemptPath"]
            .as_str()
            .expect("reserved attempt path"),
    );
    assert_eq!(
        attempt_path.parent(),
        prepared["items"][0]["outputDirectory"]
            .as_str()
            .map(Path::new)
    );
    let prompt = std::fs::read_to_string(
        prepared["items"][0]["assignmentPath"]
            .as_str()
            .map(Path::new)
            .expect("assignment path")
            .parent()
            .expect("assignment parent")
            .join("prompt.md"),
    )
    .expect("retry prompt");
    assert!(prompt.contains("# Prior attempt failures"));
    assert!(prompt.contains("schemaVersion"));
    private_outputs::publish_reserved_attempt(
        &attempt_path,
        &json!({
            "schemaVersion":1,
            "finding":{
                "title":"Fix the retry loop",
                "description":"The loop advances without a bound.",
                "reasoning":"A failed request keeps retrying.",
                "consequence":"The call can run indefinitely.",
                "recommendedAction":"Stop after the bounded retry count.",
                "anchor":{"kind":"line","path":"src/lib.rs","startLine":1,"endLine":1,"side":"right"},
                "impactedLocations":[{"path":"src/lib.rs","startLine":1,"endLine":1,"side":"right"}]
            }

        }),
        &FixedClock,
    )
    .expect("writeup attempt");

    let status = review_work::writeup_status(&manifest_path, &FixedClock).expect("writeup status");
    assert_eq!(status["completedItemIds"], json!(["reviewer-1-W001"]));
    assert_eq!(status["missingItemIds"], json!([]));
    assert_eq!(status["allComplete"], true);
    assert_eq!(status["invalidAttemptCount"], 1);
    let index =
        review_work::aggregate_writeups(&manifest_path, &FixedClock).expect("writeup aggregate");
    assert_eq!(
        index
            .get("findings")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    let artifact = ss_ai_review_workflow::findings::read_artifact(&artifact_path, &FixedClock)
        .expect("Phase 3 reviewer artifact");
    assert_eq!(artifact["findings"][0]["id"].as_str(), Some("reviewer-1-1"));
    assert_eq!(artifact["findings"][0]["anchor"]["path"], "src/lib.rs");
    review_work::validate_phase(
        &manifest_path,
        &session.join("artifacts"),
        review_work::ValidationPhase::Writeups,
        &FixedClock,
    )
    .expect("terminal writeup verification");
    let mut tampered = artifact;
    tampered["findings"][0]["anchor"]["path"] = json!("src/other.rs");
    std::fs::write(
        &artifact_path,
        serde_json::to_vec(&tampered).expect("tampered artifact"),
    )
    .expect("tamper artifact");
    review_work::validate_phase(
        &manifest_path,
        &session.join("artifacts"),
        review_work::ValidationPhase::Writeups,
        &FixedClock,
    )
    .expect_err("terminal verification must reject artifact-index disagreement");
}

/// Explicit retries serialize reservation decisions without deleting live input.
#[test]
fn explicit_writeup_assignment_preserves_competing_publication() {
    let temporary = TempDir::new().expect("temporary directory");
    let session = temporary.path();
    let review = session.join("review-work");
    let writeup_outputs = review.join("writeup-outputs/reviewer-1-W001");
    let artifact_path = session.join("artifacts/reviewer-1.json");
    std::fs::create_dir_all(&writeup_outputs).expect("writeup outputs");
    std::fs::create_dir_all(artifact_path.parent().expect("artifact parent")).expect("artifacts");
    std::fs::create_dir_all(session.join("src")).expect("source");
    std::fs::write(session.join("src/lib.rs"), "pub fn run() {}\n").expect("source file");
    let source_record = prepare_source(
        &PrepareSourceOptions {
            session_state: session,
            worktree_root_override: None,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(session),
            pinned_commit: None,
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(session),
        &FixedClock,
    )
    .expect("source authority");
    let inventory = session.join("inventory.json");
    std::fs::write(
        &inventory,
        serde_json::to_vec(&json!([{
            "path":session.join("src/lib.rs"),
            "sizeBytes":15,
            "change":"modified"
        }]))
        .expect("inventory"),
    )
    .expect("inventory file");
    let filter_path = review.join("filter-decisions.json");
    let filter_bytes = serde_json::to_vec(&json!({"schemaVersion":3,"focusAreas":[],"groups":[]}))
        .expect("filter bytes");
    std::fs::write(&filter_path, &filter_bytes).expect("filter");
    let manifest_path = review.join("manifest.json");
    let writeup_manifest_path = review.join("writeup-manifest.json");
    let writeup_input_path = review.join("writeup-inputs/reviewer-1-W001.json");
    std::fs::create_dir_all(writeup_input_path.parent().expect("writeup input parent"))
        .expect("writeup inputs");
    std::fs::write(&writeup_input_path, br#"{"schemaVersion":1}"#).expect("writeup input");
    let scope_path = session.join("scope.md");
    std::fs::write(&scope_path, "# Review scope").expect("scope");
    std::fs::write(
        &writeup_manifest_path,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "detectionManifestSha256":"B".repeat(64),
            "items":[{
                "writeupId":"reviewer-1-W001",
                "reviewerId":"reviewer-1",
                "focusArea":"focus.md",
                "artifactPath":artifact_path,
                "inputPath":writeup_input_path,
                "outputDirectory":writeup_outputs
            }]
        }))
        .expect("writeup manifest"),
    )
    .expect("writeup manifest file");
    let manifest_bytes = serde_json::to_vec(&json!({
        "schemaVersion":5,
        "sourceRoot":source_record.source_root,
        "pinnedCommit":null,
        "repositoryRoot":source_record.source_root,
        "sourceGeneration":source_record.generation,
        "upstreamArtifactDigest":ss_ai_review_context::bytes_hash(&filter_bytes),
        "filterDecisionsPath":filter_path,
        "scopePath":scope_path,
        "reviewDetectionPath":review.join("review-detection.json"),
        "writeupManifestPath":writeup_manifest_path,
        "findingsIndexPath":review.join("findings-index.json"),
        "inputsDirectory":review.join("inputs"),
        "outputsDirectory":review.join("outputs"),
        "writeupOutputsDirectory":review.join("writeup-outputs"),
        "inventoryPath":inventory,
        "repositoryInstructions":false,
        "includePreExisting":false,
        "reviewers":[{
            "reviewerId":"reviewer-1",
            "focusArea":"focus.md",
            "dispatch":"review",
            "inputPath":review.join("inputs/reviewer-1.json"),
            "outputDirectory":review.join("outputs/reviewer-1"),
            "artifactPath":artifact_path
        }]
    }))
    .expect("manifest bytes");
    std::fs::write(&manifest_path, &manifest_bytes).expect("manifest");
    std::fs::write(
        review.join("review-detection.json"),
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "manifestSha256":ss_ai_review_context::bytes_hash(&manifest_bytes),
            "reviewers":[{
                "reviewerId":"reviewer-1",
                "excludedFiles":[],
                "assessments":[],
                "precursorExclusions":[]
            }]
        }))
        .expect("detection bytes"),
    )
    .expect("detection aggregate");
    private_outputs::publish_attempt(
        &review.join("writeup-outputs"),
        "reviewer-1-W001",
        1,
        &json!({"schemaVersion": 2, "finding": {"references": []}}),
        &FixedClock,
    )
    .expect("prior failed writeup attempt");

    let generation = source_record.generation;
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let clock = BlockingContentionClock {
        entered: entered_tx,
        release: Arc::new(Mutex::new(release_rx)),
    };
    let item_lock =
        ResourceLock::open(&writeup_outputs, LockMode::Exclusive, &FixedClock).expect("item lock");
    let competing_assignment = writeup_outputs.join(".attempt-2-assignment");
    let competing_lock =
        ResourceLock::open(&competing_assignment, LockMode::Exclusive, &FixedClock)
            .expect("competing assignment lock");
    let thread_manifest = manifest_path.clone();
    let thread_session = session.to_owned();
    let items = vec![("reviewer-1".to_owned(), "reviewer-1-W001".to_owned())];
    let preparation = thread::spawn(move || {
        prepare_writeup_assignments(
            &PrepareWriteupAssignmentsOptions {
                manifest_path: &thread_manifest,
                session_state: &thread_session,
                skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
                executable: &std::env::current_exe().expect("test executable"),
                items: &items,
                context_path: None,
                max_bytes: 16_384,
                expected_commit: None,
                expected_generation: Some(generation),
            },
            &clock,
        )
    });
    entered_rx
        .recv()
        .expect("preparation blocked on contention");
    std::fs::create_dir_all(&competing_assignment).expect("competing assignment directory");
    let competing_assignment_path = competing_assignment.join("assignment.json");
    let competing_bytes = br#"{"publisher":"competing"}"#;
    std::fs::write(&competing_assignment_path, competing_bytes).expect("competing assignment");
    drop(competing_lock);
    drop(item_lock);
    release_tx.send(()).expect("contention released");
    let prepared = preparation
        .join()
        .expect("preparation thread")
        .expect("reservation skips competing publication");
    assert_eq!(
        std::fs::read(&competing_assignment_path).expect("competing assignment remains"),
        competing_bytes
    );

    let live_assignment = PathBuf::from(
        prepared["items"][0]["assignmentPath"]
            .as_str()
            .expect("prepared assignment path"),
    );
    let failed_attempt = writeup_outputs.join(".attempt-4-assignment");
    let error = prepare_writeup_assignments(
        &PrepareWriteupAssignmentsOptions {
            manifest_path: &manifest_path,
            session_state: session,
            skill_root: &session.join("missing-skill"),
            executable: &std::env::current_exe().expect("test executable"),
            items: &[("reviewer-1".to_owned(), "reviewer-1-W001".to_owned())],
            context_path: None,
            max_bytes: 16_384,
            expected_commit: None,
            expected_generation: Some(generation),
        },
        &FixedClock,
    )
    .expect_err("missing skill rejects fresh reservation");
    assert!(error.to_string().contains("does not exist"), "{error}");
    assert!(live_assignment.exists(), "live assignment remains");
    assert_eq!(
        std::fs::read(&competing_assignment_path).expect("competing assignment remains"),
        competing_bytes
    );
    assert!(
        !failed_attempt.exists(),
        "failed fresh reservation is cleaned"
    );
}

/// A later valid writeup retry wins over an earlier invalid inventory path.
#[test]
fn writeup_selection_ignores_semantically_invalid_attempt() {
    let temporary = TempDir::new().expect("temporary directory");
    let output = temporary.path().join("outputs/item-1");
    std::fs::create_dir_all(&output).expect("output directory");
    private_outputs::publish_attempt(
        &temporary.path().join("outputs"),
        "item-1",
        1,
        &json!({
            "schemaVersion":1,
            "finding":{
                "title":"Invalid path",
                "description":"A",
                "reasoning":"B",
                "consequence":"C",
                "recommendedAction":"D",
                "anchor":{"path":"outside.rs"}
            }
        }),
        &FixedClock,
    )
    .expect("invalid attempt");
    private_outputs::publish_attempt(
        &temporary.path().join("outputs"),
        "item-1",
        2,
        &json!({
            "schemaVersion":1,
            "finding":{
                "title":"Valid path",
                "description":"A",
                "reasoning":"B",
                "consequence":"C",
                "recommendedAction":"D",
                "anchor":{"path":"src/lib.rs"}
            }
        }),
        &FixedClock,
    )
    .expect("valid attempt");
    let manifest = json!({
        "sourceRoot":temporary.path(),
        "inventoryPath":temporary.path().join("inventory.json")
    });
    std::fs::write(
        temporary.path().join("inventory.json"),
        serde_json::to_vec(&json!([{
            "path":temporary.path().join("src/lib.rs"),
            "sizeBytes":1,
            "change":"modified"
        }]))
        .expect("inventory"),
    )
    .expect("inventory");
    let item = json!({"reviewerId":"reviewer-1","writeupId":"reviewer-1-W001"});
    let (attempts, _) = private_outputs::attempts(&output, "", &FixedClock).expect("attempt scan");
    let selected = attempts
        .into_iter()
        .find_map(|attempt| {
            review_work::validate_writeup_attempt_for_item_for_test(
                &manifest,
                &item,
                &attempt.value,
                &FixedClock,
            )
            .ok()
        })
        .expect("later valid retry");
    assert_eq!(selected["title"], "Valid path");
}

/// Writeup status keeps an out-of-inventory path pending with a diagnostic.
#[test]
fn writeup_status_rejects_attempt_path_outside_inventory() {
    let temporary = TempDir::new().expect("temporary directory");
    let review = temporary.path().join("review-work");
    let output = review.join("outputs/writeup-1");
    std::fs::create_dir_all(&output).expect("output directory");
    private_outputs::publish_attempt(
        &review.join("outputs"),
        "writeup-1",
        1,
        &json!({
            "schemaVersion":1,
            "finding":{
                "title":"Outside",
                "description":"A",
                "reasoning":"B",
                "consequence":"C",
                "recommendedAction":"D",
                "anchor":{"path":"outside.rs"}
            }
        }),
        &FixedClock,
    )
    .expect("attempt");
    let inventory = temporary.path().join("inventory.json");
    std::fs::write(
        &inventory,
        serde_json::to_vec(&json!([{
            "path":temporary.path().join("src/lib.rs"),
            "sizeBytes":1,
            "change":"modified"
        }]))
        .expect("inventory"),
    )
    .expect("inventory");
    let filter = review.join("filter-decisions.json");
    std::fs::write(
        &filter,
        serde_json::to_vec(&json!({"schemaVersion":3,"focusAreas":[],"groups":[]}))
            .expect("filter"),
    )
    .expect("filter");
    let writeups = review.join("writeup-manifest.json");
    std::fs::write(
        &writeups,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "detectionManifestSha256":"B".repeat(64),
            "items":[{
                "writeupId":"writeup-1",
                "reviewerId":"reviewer-1",
                "outputDirectory":output
            }]
        }))
        .expect("writeups"),
    )
    .expect("writeups");
    let manifest = review.join("manifest.json");
    std::fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "schemaVersion":5,
            "sourceRoot":temporary.path(),
            "inventoryPath":inventory,
            "filterDecisionsPath":filter,
            "scopePath":temporary.path().join("scope.md"),
            "writeupManifestPath":writeups,
            "findingsIndexPath":review.join("findings-index.json"),
            "reviewers":[]
        }))
        .expect("manifest"),
    )
    .expect("manifest");

    let status = review_work::writeup_status(&manifest, &FixedClock).expect("status");
    assert_eq!(status["completedItemIds"], json!([]));
    assert_eq!(status["missingItemIds"], json!(["writeup-1"]));
    assert_eq!(
        status["invalidAttempts"]
            .as_array()
            .expect("diagnostics")
            .len(),
        1
    );
}

#[cfg(unix)]
/// A symlinked inventory ancestor resolves to its canonical source-relative identity.
#[test]
fn writeup_path_accepts_inventory_aliases_beneath_source_root() {
    use std::os::unix::fs::symlink;

    let temporary = TempDir::new().expect("temporary directory");
    let source = temporary.path().join("source");
    let real = source.join("real");
    std::fs::create_dir_all(&real).expect("real directory");
    let file = real.join("file.rs");
    std::fs::write(&file, "pub fn run() {}\n").expect("source file");
    let alias = source.join("alias");
    symlink(&real, &alias).expect("directory alias");
    let inventory = temporary.path().join("inventory.json");
    std::fs::write(
        &inventory,
        serde_json::to_vec(&json!([{
            "path":alias.join("file.rs"),
            "sizeBytes":1,
            "change":"modified"
        }]))
        .expect("inventory"),
    )
    .expect("inventory");
    let manifest = json!({"sourceRoot":source, "inventoryPath":inventory});
    let item = json!({"reviewerId":"reviewer-1", "writeupId":"writeup-1"});
    let attempt = json!({
        "schemaVersion":1,
        "finding":{
            "title":"Alias",
            "description":"A",
            "reasoning":"B",
            "consequence":"C",
            "recommendedAction":"D",
            "anchor":{"path":"real/file.rs"}
        }
    });

    review_work::validate_writeup_attempt_for_item_for_test(
        &manifest,
        &item,
        &attempt,
        &FixedClock,
    )
    .expect("canonical alias");
}

/// Duplicate writeup identities cannot be collapsed by set projection.
#[test]
fn duplicate_writeup_ids_are_rejected() {
    let temporary = TempDir::new().expect("temporary directory");
    let review = temporary.path().join("review-work");
    let detection = review.join("review-detection.json");
    std::fs::create_dir_all(&review).expect("review directory");
    std::fs::write(
        &detection,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "manifestSha256":"A".repeat(64),
            "reviewers":[{
                "reviewerId":"reviewer-1",
                "excludedFiles":[],
                "assessments":[{"groupId":"g"},{"groupId":"g"}],
                "precursorExclusions":[]
            }]
        }))
        .expect("detection"),
    )
    .expect("detection file");
    let manifest = json!({
        "reviewers":[{
            "reviewerId":"reviewer-1",
            "focusArea":"focus.md",
            "artifactPath":review.join("reviewer-1.json")
        }],
        "writeupOutputsDirectory":review.join("writeup-outputs")
    });
    let derived = review_work::derive_writeup_manifest_for_test(
        &manifest,
        &serde_json::from_slice::<serde_json::Value>(&std::fs::read(&detection).expect("read"))
            .expect("parse"),
        &FixedClock,
    )
    .expect("fixed ordinals stay distinct");
    assert_eq!(
        derived["items"]
            .as_array()
            .expect("items")
            .iter()
            .filter_map(|item| item["writeupId"].as_str())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        2
    );
}

#[test]
fn detection_digest_and_duplicate_ids_are_terminal_errors() {
    let manifest = br#"{"schemaVersion":5}"#;
    let wrong = json!({
        "schemaVersion":1,
        "manifestSha256":"A".repeat(64),
        "reviewers":[]
    });
    review_work::validate_detection_manifest_digest_for_test(manifest, &wrong)
        .expect_err("wrong digest must fail");
    let duplicate = json!([
        {"writeupId":"reviewer-1-W001"},
        {"writeupId":"reviewer-1-W001"}
    ]);
    review_work::ensure_unique_writeup_ids_for_test(
        duplicate.as_array().expect("duplicate array"),
        "Test manifest",
    )
    .expect_err("duplicate IDs must fail");
}

/// Excluded reviewers still materialize valid empty artifacts.
#[test]
fn all_excluded_writeup_aggregation_materializes_empty_artifacts() {
    let temporary = TempDir::new().expect("temporary directory");
    let review = temporary.path().join("review-work");
    let artifact = temporary.path().join("artifacts/reviewer-1.json");
    std::fs::create_dir_all(artifact.parent().expect("artifact parent")).expect("artifact dir");
    std::fs::create_dir_all(&review).expect("review");
    let writeups = review.join("writeup-manifest.json");
    std::fs::write(
        &writeups,
        serde_json::to_vec(
            &json!({"schemaVersion":1,"items":[],"detectionManifestSha256":"B".repeat(64)}),
        )
        .expect("writeups"),
    )
    .expect("writeups file");
    let inventory = temporary.path().join("inventory.json");
    std::fs::write(&inventory, b"[]").expect("inventory");
    let filter_path = review.join("filter-decisions.json");
    let scope_path = temporary.path().join("scope.md");
    std::fs::write(
        &filter_path,
        serde_json::to_vec(&json!({"schemaVersion":3,"focusAreas":[],"groups":[]}))
            .expect("filter"),
    )
    .expect("filter");
    std::fs::write(&scope_path, "# Scope").expect("scope");
    let manifest = review.join("manifest.json");
    std::fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "schemaVersion":5,
            "sourceRoot":temporary.path(),
            "inventoryPath":inventory,
            "filterDecisionsPath":filter_path,
            "scopePath":scope_path,
            "writeupManifestPath":writeups,
            "findingsIndexPath":review.join("findings-index.json"),
            "reviewers":[{
                "reviewerId":"reviewer-1",
                "focusArea":"focus.md",
                "dispatch":"excluded",
                "artifactPath":artifact
            }]
        }))
        .expect("manifest"),
    )
    .expect("manifest file");
    review_work::aggregate_writeups(&manifest, &FixedClock).expect("empty aggregate");
    let document =
        ss_ai_review_workflow::findings::read_artifact(&artifact, &FixedClock).expect("artifact");
    assert_eq!(document["findings"], json!([]));
}
