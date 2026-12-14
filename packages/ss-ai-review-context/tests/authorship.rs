//! Exercises semantic authorship persistence through the local file boundary.
#![allow(
    clippy::assertions_on_result_states,
    clippy::indexing_slicing,
    reason = "The tests use fixed fixture shapes and assert failures directly"
)]

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, from_slice, json, to_vec};
use ss_ai_review_context::{read_capture, snapshot_id, write_comment_authorship};
use ss_ai_runtime::{Clock, FileTransaction, SystemClock, classification};
use tempfile::{Builder, TempDir};

#[test]
fn authorship_does_not_create_a_missing_capture_directory() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("mistyped-session");
    let capture = missing.join("capture.json");

    let error = write_comment_authorship(
        &capture,
        "snapshot",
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

/// Signals a lock conflict and resumes only when the test releases the holder.
struct ContendedClock {
    reached: mpsc::Sender<()>,
    release: RefCell<mpsc::Receiver<()>>,
}

impl Clock for ContendedClock {
    fn now(&self) -> Timestamp {
        panic!("Authorship writes do not need wall-clock time")
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        self.reached.send(()).unwrap();
        self.release.borrow_mut().recv().unwrap();
        Ok(())
    }
}

#[test]
fn persists_powershell_hashes_and_reports_overlay_progress() {
    let files = Files::new();
    let original = fs::read(&files.capture).unwrap();
    let snapshot = files.snapshot();
    assert_eq!(
        snapshot,
        "C95B3A6F75D23AB0648EB8EDA7E813B16DE654E13151B3209EF1B6BCB0AB73DC"
    );
    let classification = json!([{"threadId":"T","commentId":"C","kind":"Agent"}]);
    let clock = SystemClock::default();
    let summary =
        write_comment_authorship(&files.capture, &snapshot, &classification, &clock).unwrap();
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
    let summary = write_comment_authorship(&files.capture, &next, &classification, &clock).unwrap();
    assert_eq!(summary["unchanged"], 1);
    assert_eq!(summary["applied"], 0);
    assert_eq!(files.record()["decisions"].as_array().unwrap().len(), 1);
}

#[test]
fn rejects_entire_batch_without_changing_existing_sidecar() {
    let files = Files::new();
    let clock = SystemClock::default();
    let snapshot = files.snapshot();
    write_comment_authorship(&files.capture, &snapshot, &json!([]), &clock).unwrap();
    let before = fs::read(&files.sidecar).unwrap();
    let capture_before = fs::read(&files.capture).unwrap();
    let invalid = [
        json!({}),
        json!([{"threadId":"T","commentId":"C","kind":"agent","extra":1}]),
        json!([{"threadId":"T","commentId":"C","kind":"unknown"}]),
        json!([{"threadId":"missing","commentId":"C","kind":"agent"}]),
        json!([{"threadId":"T","commentId":"missing","kind":"agent"}]),
        json!([{"threadId":"T","commentId":"C","kind":"agent"},{"threadId":"T","commentId":"C","kind":"agent"}]),
        json!([{"threadId":"T","commentId":"C","kind":"agent"},{"threadId":"T","commentId":"missing","kind":"human"}]),
    ];
    for batch in invalid {
        let error =
            write_comment_authorship(&files.capture, &snapshot, &batch, &clock).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        assert_eq!(fs::read(&files.sidecar).unwrap(), before);
        assert_eq!(fs::read(&files.capture).unwrap(), capture_before);
    }
    let error = write_comment_authorship(&files.capture, "stale", &json!([]), &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&files.sidecar).unwrap(), before);
    assert_eq!(fs::read(&files.capture).unwrap(), capture_before);
}

#[test]
fn deterministic_authorship_cannot_be_overridden_and_missing_evidence_fails() {
    let files = Files::new();
    let clock = SystemClock::default();
    let mut capture: Value = from_slice(&fs::read(&files.capture).unwrap()).unwrap();
    capture["threads"][0]["comments"][0]["authorship"] = json!("human");
    fs::write(&files.capture, to_vec(&capture).unwrap()).unwrap();
    let snapshot = files.snapshot();
    assert!(
        write_comment_authorship(
            &files.capture,
            &snapshot,
            &json!([{"threadId":"T","commentId":"C","kind":"agent"}]),
            &clock
        )
        .is_err()
    );
    let summary = write_comment_authorship(
        &files.capture,
        &snapshot,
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
    assert!(write_comment_authorship(&files.capture, &snapshot, &json!([]), &clock).is_err());
}

#[test]
fn sequential_batches_preserve_matching_decisions_and_reject_stale_snapshots() {
    let files = Files::new();
    let clock = SystemClock::default();
    let mut capture: Value = from_slice(&fs::read(&files.capture).unwrap()).unwrap();
    let mut second = capture["threads"][0]["comments"][0].clone();
    second["id"] = json!("C2");
    capture["threads"][0]["comments"]
        .as_array_mut()
        .unwrap()
        .push(second);
    fs::write(&files.capture, to_vec(&capture).unwrap()).unwrap();
    let first_snapshot = files.snapshot();
    let first = json!([{"threadId":"T","commentId":"C","kind":"agent"}]);
    let result = write_comment_authorship(&files.capture, &first_snapshot, &first, &clock).unwrap();
    assert_eq!(result["indeterminate"], 1);
    assert_eq!(result["isComplete"], false);
    let before = fs::read(&files.sidecar).unwrap();
    let second = json!([{"threadId":"T","commentId":"C2","kind":"human"}]);
    assert!(write_comment_authorship(&files.capture, &first_snapshot, &second, &clock).is_err());
    assert_eq!(fs::read(&files.sidecar).unwrap(), before);
    let next_snapshot = files.snapshot();
    let result = write_comment_authorship(&files.capture, &next_snapshot, &second, &clock).unwrap();
    assert_eq!(result["isComplete"], true);
    assert_eq!(files.record()["decisions"].as_array().unwrap().len(), 2);
}

#[test]
fn old_policy_decisions_do_not_override_new_classification() {
    let files = Files::new();
    let clock = SystemClock::default();
    let original = fs::read(&files.capture).unwrap();
    let first = json!([{"threadId":"T","commentId":"C","kind":"agent"}]);
    write_comment_authorship(&files.capture, &files.snapshot(), &first, &clock).unwrap();
    let mut record = files.record();
    record["policyVersion"] = json!("old");
    fs::write(&files.sidecar, to_vec(&record).unwrap()).unwrap();

    let document = read_capture(&files.capture, &clock).unwrap();
    assert_eq!(
        document["threads"][0]["comments"][0]["authorship"],
        "indeterminate"
    );
    let next = json!([{"threadId":"T","commentId":"C","kind":"human"}]);
    let result = write_comment_authorship(
        &files.capture,
        &snapshot_id(&document).unwrap(),
        &next,
        &clock,
    )
    .unwrap();
    assert_eq!(result["applied"], 1);
    assert_eq!(files.record()["policyVersion"], "3");
    assert_eq!(files.record()["decisions"][0]["kind"], "human");
    assert_eq!(fs::read(&files.capture).unwrap(), original);
}

#[test]
fn rejects_malformed_existing_sidecars_without_replacement() {
    let files = Files::new();
    let clock = SystemClock::default();
    let snapshot = files.snapshot();
    let malformed =
        br#"{"schemaVersion":1,"policyVersion":"3","captureHash":"wrong","decisions":[]}"#;
    fs::write(&files.sidecar, malformed).unwrap();
    assert!(write_comment_authorship(&files.capture, &snapshot, &json!([]), &clock).is_err());
    assert_eq!(fs::read(&files.sidecar).unwrap(), malformed);
}

#[test]
fn rejected_classifications_explain_the_specific_problem() {
    let files = Files::new();
    let clock = SystemClock::default();
    let snapshot = files.snapshot();
    let bad_kind = json!([{"threadId":"T","commentId":"C","kind":"Robot"}]);
    let error = write_comment_authorship(&files.capture, &snapshot, &bad_kind, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let missing = json!([{"threadId":"T","commentId":"98","kind":"human"}]);
    let error = write_comment_authorship(&files.capture, &snapshot, &missing, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    let valid = json!([{"threadId":"T","commentId":"C","kind":"agent"}]);
    write_comment_authorship(&files.capture, &snapshot, &valid, &clock).unwrap();
    let capture_before = fs::read(&files.capture).unwrap();
    let sidecar_before = fs::read(&files.sidecar).unwrap();
    let conflict = json!([{"threadId":"T","commentId":"C","kind":"human"}]);
    let error =
        write_comment_authorship(&files.capture, &files.snapshot(), &conflict, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    assert_eq!(fs::read(&files.capture).unwrap(), capture_before);
    assert_eq!(fs::read(&files.sidecar).unwrap(), sidecar_before);

    let mut capture: Value = from_slice(&fs::read(&files.capture).unwrap()).unwrap();
    capture["schemaVersion"] = json!(99);
    fs::write(&files.capture, to_vec(&capture).unwrap()).unwrap();
    let error =
        write_comment_authorship(&files.capture, &snapshot, &json!([]), &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn writer_checks_snapshot_after_acquiring_the_sibling_lock() {
    let files = Files::new();
    let snapshot = files.snapshot();
    let clock = SystemClock::default();
    let holder = FileTransaction::open(&files.sidecar, &clock).unwrap();
    let (reached_send, reached_receive) = mpsc::channel();
    let (release_send, release_receive) = mpsc::channel();
    let worker = thread::spawn({
        let capture = files.capture.clone();
        move || {
            let clock = ContendedClock {
                reached: reached_send,
                release: RefCell::new(release_receive),
            };
            write_comment_authorship(&capture, &snapshot, &json!([]), &clock)
        }
    });
    reached_receive.recv().unwrap();
    let original = files.snapshot();
    let document = read_capture(&files.capture, &SystemClock::default()).unwrap();
    let mut changed = document;
    changed["threads"][0]["comments"][0]["content"] = json!("changed");
    fs::write(&files.capture, to_vec(&changed).unwrap()).unwrap();
    assert_ne!(original, files.snapshot());
    drop(holder);
    release_send.send(()).unwrap();
    assert!(worker.join().unwrap().is_err());
    assert!(!files.sidecar.exists());
}
