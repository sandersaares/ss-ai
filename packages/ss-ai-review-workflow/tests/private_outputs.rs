//! Exercises private attempt publication and write-once aggregation.
#![expect(
    clippy::indexing_slicing,
    reason = "The tests assert fixed positions in test-owned aggregate fixtures"
)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::json;
use ss_ai_review_workflow::private_outputs;
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_review_workflow::worker_input::{
    AssignmentOptions, PrepareWriteupAssignmentsOptions, create_assignment_with_expectations,
    prepare_writeup_assignments,
};
use ss_ai_review_workflow::{review_filter, review_work};
use ss_ai_runtime::{Clock, NativeProcess};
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
    private_outputs::publish_attempt(
        &review.join("writeup-outputs"),
        "reviewer-1-W001",
        1,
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
