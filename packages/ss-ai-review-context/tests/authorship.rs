//! Exercises semantic authorship persistence through the local file boundary.
#![allow(
    clippy::assertions_on_result_states,
    clippy::indexing_slicing,
    reason = "The tests use fixed fixture shapes and assert failures directly"
)]

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, from_slice, json, to_vec};
use ss_ai_review_context::{
    read_capture, snapshot_id, write_comment_authorship_current as persist_comment_authorship,
};
use ss_ai_runtime::{SystemClock, classification};
use tempfile::{Builder, TempDir};

#[test]
fn authorship_does_not_create_a_missing_capture_directory() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("mistyped-session");
    let capture = missing.join("capture.json");

    let error = persist_comment_authorship(
        &capture,
        &json!({"classifications":[]}),
        &SystemClock::default(),
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("typos"));
    assert!(!missing.exists());
}

/// Isolates capture and sidecar files in an OS-managed temporary directory for each test.
struct Files {
    _directory: TempDir,
    capture: PathBuf,
    sidecar: PathBuf,
}

impl Files {
    /// Copies the shared PowerShell parity fixture.
    fn new() -> Self {
        let directory = Builder::new()
            .prefix("ss-ai-authorship-test-")
            .tempdir()
            .unwrap();
        let capture = directory.path().join("capture.json");
        fs::write(
            &capture,
            include_bytes!("../../../tests/fixtures/ss-review-query-capture.json"),
        )
        .unwrap();
        let mut sidecar = capture.as_os_str().to_os_string();
        sidecar.push(".authorship.json");
        Self {
            _directory: directory,
            capture,
            sidecar: sidecar.into(),
        }
    }

    /// Obtains the snapshot a classifier would have read.
    fn snapshot(&self) -> String {
        snapshot_id(&read_capture(&self.capture, &SystemClock::default()).unwrap()).unwrap()
    }

    /// Reads the persisted semantic record.
    fn record(&self) -> Value {
        from_slice(&fs::read(&self.sidecar).unwrap()).unwrap()
    }
}

#[test]
fn persists_powershell_hashes_and_reports_overlay_progress() {
    let files = Files::new();
    let snapshot = files.snapshot();
    let original = fs::read(&files.capture).unwrap();
    assert_eq!(
        snapshot,
        "C95B3A6F75D23AB0648EB8EDA7E813B16DE654E13151B3209EF1B6BCB0AB73DC"
    );
    let classification = json!([{"threadId":"T","commentId":"C","kind":"Agent"}]);
    let clock = SystemClock::default();
    let summary = persist_comment_authorship(&files.capture, &classification, &clock).unwrap();
    assert_eq!(
        summary,
        json!({
            "contextPath": files.capture.to_str().unwrap(),
            "applied": 1, "unchanged": 0, "indeterminate": 0, "isComplete": true
        })
    );
    assert_eq!(
        files.record(),
        json!({
            "schemaVersion": 1,
            "policyVersion": "3",
            "captureHash": "83EAEA844C57F3C95127C86615C383C09A184FB50967D2EC2763A583E6EDF9F8",
            "decisions": [{
                "threadId": "T", "commentId": "C", "kind": "agent",
                "inputHash": "E0C8E6CF178A45F7B3832C25E2EC3B4B80F4415CF6A25C6D445EABD25A6A790D",
                "origin": "classified"
            }]
        })
    );
    assert_eq!(fs::read(&files.capture).unwrap(), original);
    let effective = read_capture(&files.capture, &clock).unwrap();
    assert_eq!(
        effective["threads"][0]["comments"][0]["authorship"],
        "agent"
    );
    assert_eq!(
        effective["threads"][0]["comments"][0]["authorshipEvidence"],
        json!(["classification:reviewed"])
    );
    let next = snapshot_id(&effective).unwrap();
    assert_ne!(snapshot, next);
    let summary = persist_comment_authorship(&files.capture, &classification, &clock).unwrap();
    assert_eq!(summary["unchanged"], 1);
    assert_eq!(summary["applied"], 0);
    assert_eq!(files.record()["decisions"].as_array().unwrap().len(), 1);
}

#[test]
fn deterministic_authorship_cannot_be_overridden_and_missing_evidence_fails() {
    let files = Files::new();
    let clock = SystemClock::default();
    let mut capture: Value = from_slice(&fs::read(&files.capture).unwrap()).unwrap();
    capture["threads"][0]["comments"][0]["authorship"] = json!("human");
    fs::write(&files.capture, to_vec(&capture).unwrap()).unwrap();
    assert!(
        persist_comment_authorship(
            &files.capture,
            &json!([{"threadId":"T","commentId":"C","kind":"agent"}]),
            &clock
        )
        .is_err()
    );
    let summary = persist_comment_authorship(
        &files.capture,
        &json!([{"threadId":"T","commentId":"C","kind":"human"}]),
        &clock,
    )
    .unwrap();
    assert_eq!(summary["unchanged"], 1);
    assert_eq!(files.record()["decisions"], json!([]));
    capture["threads"][0]["comments"][0]
        .as_object_mut()
        .unwrap()
        .remove("authorshipEvidence");
    fs::write(&files.capture, to_vec(&capture).unwrap()).unwrap();
    assert!(persist_comment_authorship(&files.capture, &json!([]), &clock).is_err());
}

#[test]
fn old_policy_decisions_do_not_override_new_classification() {
    let files = Files::new();
    let clock = SystemClock::default();
    let original = fs::read(&files.capture).unwrap();
    let first = json!([{"threadId":"T","commentId":"C","kind":"agent"}]);
    persist_comment_authorship(&files.capture, &first, &clock).unwrap();
    let mut record = files.record();
    record["policyVersion"] = json!("old");
    fs::write(&files.sidecar, to_vec(&record).unwrap()).unwrap();

    let document = read_capture(&files.capture, &clock).unwrap();
    assert_eq!(
        document["threads"][0]["comments"][0]["authorship"],
        "indeterminate"
    );
    let next = json!([{"threadId":"T","commentId":"C","kind":"human"}]);
    let result = persist_comment_authorship(&files.capture, &next, &clock).unwrap();
    assert_eq!(result["applied"], 1);
    assert_eq!(files.record()["policyVersion"], "3");
    assert_eq!(files.record()["decisions"][0]["kind"], "human");
    assert_eq!(fs::read(&files.capture).unwrap(), original);
}

#[test]
fn rejects_malformed_existing_sidecars_without_replacement() {
    let files = Files::new();
    let clock = SystemClock::default();
    let malformed =
        br#"{"schemaVersion":1,"policyVersion":"3","captureHash":"wrong","decisions":[]}"#;
    fs::write(&files.sidecar, malformed).unwrap();
    assert!(persist_comment_authorship(&files.capture, &json!([]), &clock).is_err());
    assert_eq!(fs::read(&files.sidecar).unwrap(), malformed);
}

#[test]
fn rejects_mixed_valid_and_unknown_batch_without_persisting_any_decision() {
    let files = Files::new();
    let clock = SystemClock::default();
    persist_comment_authorship(&files.capture, &json!([]), &clock).unwrap();
    let capture_before = fs::read(&files.capture).unwrap();
    let sidecar_before = fs::read(&files.sidecar).unwrap();
    let classifications = json!([
        {"threadId":"T","commentId":"C","kind":"agent"},
        {"threadId":"T","commentId":"unknown","kind":"human"}
    ]);

    let error = persist_comment_authorship(&files.capture, &classifications, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&files.capture).unwrap(), capture_before);
    assert_eq!(fs::read(&files.sidecar).unwrap(), sidecar_before);
}

#[test]
fn rejects_duplicate_batch_entries_without_persisting_any_decision() {
    let files = Files::new();
    let clock = SystemClock::default();
    persist_comment_authorship(&files.capture, &json!([]), &clock).unwrap();
    let capture_before = fs::read(&files.capture).unwrap();
    let sidecar_before = fs::read(&files.sidecar).unwrap();
    let classifications = json!([
        {"threadId":"T","commentId":"C","kind":"agent"},
        {"threadId":"T","commentId":"C","kind":"human"}
    ]);

    let error = persist_comment_authorship(&files.capture, &classifications, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&files.capture).unwrap(), capture_before);
    assert_eq!(fs::read(&files.sidecar).unwrap(), sidecar_before);
}

#[test]
fn rejected_classifications_explain_the_specific_problem() {
    let files = Files::new();
    let clock = SystemClock::default();
    let bad_kind = json!([{"threadId":"T","commentId":"C","kind":"Robot"}]);
    let error = persist_comment_authorship(&files.capture, &bad_kind, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let missing = json!([{"threadId":"T","commentId":"98","kind":"human"}]);
    let error = persist_comment_authorship(&files.capture, &missing, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    let valid = json!([{"threadId":"T","commentId":"C","kind":"agent"}]);
    persist_comment_authorship(&files.capture, &valid, &clock).unwrap();
    let capture_before = fs::read(&files.capture).unwrap();
    let sidecar_before = fs::read(&files.sidecar).unwrap();
    let conflict = json!([{"threadId":"T","commentId":"C","kind":"human"}]);
    let error = persist_comment_authorship(&files.capture, &conflict, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    assert_eq!(fs::read(&files.capture).unwrap(), capture_before);
    assert_eq!(fs::read(&files.sidecar).unwrap(), sidecar_before);

    let mut capture: Value = from_slice(&fs::read(&files.capture).unwrap()).unwrap();
    capture["schemaVersion"] = json!(99);
    fs::write(&files.capture, to_vec(&capture).unwrap()).unwrap();
    let error = persist_comment_authorship(&files.capture, &json!([]), &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}
