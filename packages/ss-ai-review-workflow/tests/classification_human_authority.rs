//! Verifies human decisions fence late Phase 5 worker aggregation.
#![expect(
    clippy::indexing_slicing,
    reason = "The test asserts fixed shard positions in its owned fixture"
)]

use std::fs;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_workflow::{
    audit, classification_shards, private_outputs,
    source_checkout::{PrepareSourceOptions, SourceCheckoutKind, prepare_source},
    worker_input::{PrepareClassificationShardsOptions, prepare_classification_shards},
};
use ss_ai_runtime::{Clock, NativeProcess};
use tempfile::TempDir;

/// Supplies one fixed instant and no waiting for OS-temporary fixtures.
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

fn finding(id: &str) -> Value {
    json!({
        "schemaVersion": 1,
        "id": id,
        "origin": "reviewer",
        "title": "Terminate the retry loop",
        "description": "The loop condition is not updated.",
        "reasoning": "A retry can continue indefinitely.",
        "consequence": "The review stalls.",
        "recommendedAction": "Update the loop condition.",
        "references": [],
        "impactedLocations": [{"path":"src/lib.rs","startLine":1,"endLine":1}],
        "anchor": {"kind":"line","path":"src/lib.rs","startLine":1,"endLine":1,"side":"right"},
        "sourceFindingIds": []
    })
}

/// A late policy worker cannot change a human verdict already in the journal.
#[test]
fn late_classification_attempt_preserves_intervening_human_verdict() {
    let temporary = TempDir::new().expect("temporary directory");
    let session = temporary.path().join("session");
    let source = temporary.path().join("source");
    fs::create_dir_all(&session).expect("session directory");
    fs::create_dir_all(source.join("src")).expect("source directory");
    fs::write(source.join("src/lib.rs"), "pub fn retry() {}\n").expect("source fixture");

    let source_record = prepare_source(
        &PrepareSourceOptions {
            session_state: &session,
            worktree_root_override: None,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(&source),
            pinned_commit: None,
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(&session),
        &FixedClock,
    )
    .expect("prepared source");

    let scope = session.join("scope.md");
    fs::write(&scope, "# Scope\n\nReview the source.\n").expect("scope fixture");
    let findings = session.join("findings.json");
    fs::write(
        &findings,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [finding("F1"), finding("F2")],
            "removed": []
        }))
        .expect("serialize findings"),
    )
    .expect("findings fixture");
    let sealed_filter = session.join("filter-decisions.json");
    fs::write(
        &sealed_filter,
        serde_json::to_vec(&json!({"schemaVersion":3,"focusAreas":[],"groups":[]}))
            .expect("serialize filter"),
    )
    .expect("filter fixture");
    let review_manifest = session.join("review-work.json");
    fs::write(
        &review_manifest,
        serde_json::to_vec_pretty(&json!({
            "schemaVersion": 5,
            "repositoryRoot": source_record.source_root,
            "sourceGeneration": source_record.generation,
            "filterDecisionsPath": sealed_filter,
            "scopePath": scope,
            "includePreExisting": false,
            "repositoryInstructions": false,
            "reviewers": []
        }))
        .expect("serialize review manifest"),
    )
    .expect("review manifest fixture");

    let decisions = session.join("audit-decisions.json");
    let classification = session.join("classification");
    let prepared = classification_shards::prepare(
        &session,
        &findings,
        &decisions,
        &review_manifest,
        &scope,
        None,
        &classification,
        std::num::NonZeroUsize::new(1).expect("nonzero"),
        std::num::NonZeroUsize::new(16 * 1024).expect("nonzero"),
        &FixedClock,
    )
    .expect("classification pass");
    let pass_id = prepared
        .get("passId")
        .and_then(Value::as_str)
        .expect("pass ID");
    let manifest_path = classification.join(pass_id).join("manifest.json");
    let shards = prepared
        .get("shards")
        .and_then(Value::as_array)
        .expect("classification shards");
    assert_eq!(shards.len(), 2);
    let skill_root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = std::env::current_exe().expect("test executable");
    let initial_assignments = prepare_classification_shards(
        &PrepareClassificationShardsOptions {
            shard_manifest_path: &manifest_path,
            session_state: &session,
            output_directory: &classification,
            skill_root: &skill_root,
            executable: &executable,
            count: std::num::NonZeroUsize::new(2),
            max_bytes: 16 * 1024,
            expected_commit: None,
            expected_generation: Some(source_record.generation),
        },
        &FixedClock,
    )
    .expect("classification assignments");
    let assigned = initial_assignments["items"]
        .as_array()
        .expect("assigned classification items");
    assert_eq!(assigned.len(), 2);
    for item in assigned {
        assert!(item["assignmentPath"].as_str().is_some());
        assert!(item["dispatchPrompt"].as_str().is_some());
        let assignment_path = item["assignmentPath"].as_str().expect("assignment path");
        let assignment: Value =
            serde_json::from_slice(&fs::read(assignment_path).expect("assignment bytes"))
                .expect("assignment JSON");
        assert_eq!(assignment["schemaVersion"], 5);
        assert!(assignment["outputPath"].as_str().is_some());
    }
    let shard = shards.first().expect("first classification shard");
    let outputs = shard
        .get("outputDirectory")
        .and_then(Value::as_str)
        .expect("output directory");
    private_outputs::publish_attempt(
        std::path::Path::new(outputs)
            .parent()
            .expect("outputs parent"),
        std::path::Path::new(outputs)
            .file_name()
            .expect("shard item")
            .to_str()
            .expect("Unicode shard"),
        1,
        &json!({
            "decisions": [{
                "findingId": "F1",
                "decision": "auto-approved",
                "reason": "The worker policy approves this finding."
            }]
        }),
        &FixedClock,
    )
    .expect("worker attempt");

    let retry_assignments = prepare_classification_shards(
        &PrepareClassificationShardsOptions {
            shard_manifest_path: &manifest_path,
            session_state: &session,
            output_directory: &classification,
            skill_root: &skill_root,
            executable: &executable,
            count: std::num::NonZeroUsize::new(1),
            max_bytes: 16 * 1024,
            expected_commit: None,
            expected_generation: Some(source_record.generation),
        },
        &FixedClock,
    )
    .expect("classification retry assignments");
    assert_eq!(
        retry_assignments["items"][0]["itemId"].as_str(),
        Some("shard-002"),
        "completed shards must be skipped when preparing bounded retries"
    );

    let incomplete = classification_shards::aggregate(&manifest_path, &FixedClock)
        .expect_err("missing shard blocks the whole pass");
    assert!(incomplete.to_string().contains("no valid attempt"));
    assert!(
        !decisions.exists(),
        "a partial pass must not mutate the human decision journal"
    );
    assert!(
        !manifest_path
            .parent()
            .expect("pass parent")
            .join("pass-commit.json")
            .exists(),
        "a partial pass must not publish pass-commit.json"
    );
    let second_outputs = shards[1]
        .get("outputDirectory")
        .and_then(Value::as_str)
        .expect("second output directory");
    private_outputs::publish_attempt(
        std::path::Path::new(second_outputs)
            .parent()
            .expect("outputs parent"),
        std::path::Path::new(second_outputs)
            .file_name()
            .expect("shard item")
            .to_str()
            .expect("Unicode shard"),
        1,
        &json!({
            "decisions": [{
                "findingId": "F2",
                "decision": "needs-audit",
                "reason": "The second shard requires audit."
            }]
        }),
        &FixedClock,
    )
    .expect("second worker attempt");

    let human = temporary.path().join("human-decision.json");
    fs::write(
        &human,
        serde_json::to_vec(&json!({
            "findingId":"F1",
            "decision":"rejected",
            "reason":"The human reviewed and rejected the finding."
        }))
        .expect("serialize human decision"),
    )
    .expect("human decision fixture");
    audit::add_decision(
        &decisions,
        &human,
        None,
        false,
        "2026-12-19T20:00:00Z",
        &FixedClock,
    )
    .expect("human verdict commits");

    let error = classification_shards::aggregate(&manifest_path, &FixedClock)
        .expect_err("late worker conflicts with human authority");
    assert!(error.to_string().contains("conflicts with journal history"));
    let journal: Value = serde_json::from_slice(&fs::read(&decisions).expect("read journal"))
        .expect("parse journal");
    let decisions = journal
        .get("decisions")
        .and_then(Value::as_array)
        .expect("decisions");
    assert_eq!(decisions.len(), 1);
    assert_eq!(
        decisions
            .first()
            .and_then(|decision| decision.get("decision"))
            .and_then(Value::as_str),
        Some("rejected")
    );
    assert!(
        !manifest_path
            .parent()
            .expect("pass parent")
            .join("pass-commit.json")
            .exists(),
        "a conflicting pass must not publish pass-commit.json"
    );
}
