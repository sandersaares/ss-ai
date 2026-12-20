//! Exercises saved-query evidence validation at the file transaction boundary.
#![allow(
    clippy::indexing_slicing,
    reason = "The tests construct fixed JSON fixtures and inspect their known fields"
)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_context::{
    SavedRequestAction, prepare, read_diagnostics, read_saved,
    write_comment_authorship_current as persist_comment_authorship,
};
use ss_ai_runtime::{Clock, classification};
use tempfile::{Builder, TempDir};

/// Makes unexpected transaction contention fail without waiting on real time.
struct NoWait;

impl Clock for NoWait {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("saved-query fixture must not wait")
    }
}

/// Keeps each real file transaction independent in an OS-managed temporary directory.
struct Files {
    _directory: TempDir,
    capture: PathBuf,
    request: PathBuf,
    diagnostics: PathBuf,
    document: Value,
}

impl Files {
    /// Allocates unique temporary files for one saved-query scenario.
    fn new() -> Self {
        let directory = Builder::new()
            .prefix("ss-ai-saved-tampering-")
            .tempdir()
            .unwrap();
        let mut document: Value = serde_json::from_slice(include_bytes!(
            "../../../tests/fixtures/ss-review-query-capture.json"
        ))
        .unwrap();
        let mut reply = document["threads"][0]["comments"][0].clone();
        reply["id"] = json!("Reply");
        document["threads"][0]["comments"]
            .as_array_mut()
            .unwrap()
            .push(reply);

        let capture = directory.path().join("capture.json");
        fs::write(&capture, serde_json::to_vec(&document).unwrap()).unwrap();
        Self {
            capture,
            request: directory.path().join("request.json"),
            diagnostics: directory.path().join("diagnostics.json"),
            document,
            _directory: directory,
        }
    }

    /// Creates a request and records its first page using the production writer.
    fn prepare_first(&self, options: &Value) -> Value {
        let clock = NoWait;
        prepare(
            &self.capture,
            None,
            &self.request,
            &self.diagnostics,
            options,
            &clock,
        )
        .unwrap();
        read_saved(&self.request, SavedRequestAction::Replay, &clock).unwrap();
        self.record()
    }

    /// Reads the record that a caller may inspect or edit between invocations.
    fn record(&self) -> Value {
        serde_json::from_slice(&fs::read(&self.request).unwrap()).unwrap()
    }

    /// Both replay and continuation must refuse edited evidence without rewriting it.
    fn rejects_both(&self, _diagnostic: &str) {
        let before = fs::read(&self.request).unwrap();
        for action in [SavedRequestAction::Replay, SavedRequestAction::Next] {
            let error = read_saved(&self.request, action, &NoWait).unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::InvalidInput
            );
            assert_eq!(fs::read(&self.request).unwrap(), before);
        }
    }
}

#[test]
fn replay_and_next_preserve_the_saved_comment_selection() {
    let files = Files::new();
    let clock = NoWait;
    prepare(
        &files.capture,
        None,
        &files.request,
        &files.diagnostics,
        &json!({"query":"comments","threadId":"T","pageSize":1}),
        &clock,
    )
    .unwrap();
    let error = read_saved(&files.request, SavedRequestAction::Next, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let first = read_saved(&files.request, SavedRequestAction::Replay, &clock).unwrap();
    assert_eq!(
        read_saved(&files.request, SavedRequestAction::Replay, &clock).unwrap(),
        first
    );
    let second = read_saved(&files.request, SavedRequestAction::Next, &clock).unwrap();
    assert_eq!(
        read_saved(&files.request, SavedRequestAction::Replay, &clock).unwrap(),
        second
    );
    let second: Value = serde_json::from_str(&second).unwrap();
    assert_eq!(second["items"][0]["commentId"], "Reply");
    assert_eq!(second["complete"], true);
    let error = read_saved(&files.request, SavedRequestAction::Next, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(files.record()["options"]["pageSize"], 1);
}

#[test]
fn changed_capture_rejects_replay_and_next_until_explicit_restart() {
    let mut files = Files::new();
    files.prepare_first(&json!({"query":"comments","threadId":"T","pageSize":1}));
    files.document["threads"][0]["comments"][0]["content"] = json!("changed root");
    fs::write(&files.capture, serde_json::to_vec(&files.document).unwrap()).unwrap();
    files.rejects_both("capture changed");
    let clock = NoWait;
    let restarted: Value = serde_json::from_str(
        &read_saved(&files.request, SavedRequestAction::Restart, &clock).unwrap(),
    )
    .unwrap();
    assert_eq!(restarted["items"][0]["content"], "changed root");
    assert_eq!(
        read_diagnostics(&files.diagnostics, &clock).unwrap()["counts"]["cursorRestarts"],
        1
    );
}

#[test]
fn changed_baseline_rejects_replay_and_restart_rebinds_changes() {
    let files = Files::new();
    let baseline = files.capture.with_extension("baseline.json");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&baseline)
        .unwrap()
        .write_all(&fs::read(&files.capture).unwrap())
        .unwrap();
    let clock = NoWait;
    prepare(
        &files.capture,
        Some(&baseline),
        &files.request,
        &files.diagnostics,
        &json!({"query":"changes"}),
        &clock,
    )
    .unwrap();
    read_saved(&files.request, SavedRequestAction::Replay, &clock).unwrap();
    let mut changed = files.document.clone();
    changed["threads"][0]["comments"][0]["content"] = json!("older root");
    changed["threads"][0]["comments"][0]["lastEditedUtc"] = json!("2026-09-01T12:00:00Z");
    fs::write(&baseline, serde_json::to_vec(&changed).unwrap()).unwrap();
    let before = fs::read(&files.request).unwrap();
    let error = read_saved(&files.request, SavedRequestAction::Replay, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&files.request).unwrap(), before);
    let restarted: Value = serde_json::from_str(
        &read_saved(&files.request, SavedRequestAction::Restart, &clock).unwrap(),
    )
    .unwrap();
    assert_eq!(restarted["items"][0]["change"], "commentsEdited");
}

#[test]
fn changed_semantic_authorship_requires_restart_without_changing_capture() {
    let files = Files::new();
    let options = json!({"query":"comments","authorship":"indeterminate","pageSize":1});
    let request = files.prepare_first(&options);
    let snapshot = request["snapshotId"].as_str().unwrap();
    let before = fs::read(&files.capture).unwrap();
    let clock = NoWait;
    persist_comment_authorship(
        &files.capture,
        &json!([{"threadId":"T","commentId":"C","kind":"human"}]),
        &clock,
    )
    .unwrap();
    assert_eq!(fs::read(&files.capture).unwrap(), before);
    files.rejects_both("capture changed");
    let restarted: Value = serde_json::from_str(
        &read_saved(&files.request, SavedRequestAction::Restart, &clock).unwrap(),
    )
    .unwrap();
    assert_ne!(restarted["snapshotId"], snapshot);
    assert_eq!(restarted["items"][0]["commentId"], "Reply");
}

#[test]
fn setup_failures_and_repeated_setup_preserve_the_existing_request() {
    let files = Files::new();
    let clock = NoWait;
    prepare(
        &files.capture,
        None,
        &files.request,
        &files.diagnostics,
        &json!({"query":"metadata"}),
        &clock,
    )
    .unwrap_err();
    assert!(!files.request.exists());
    prepare(
        &files.capture,
        None,
        &files.request,
        &files.diagnostics,
        &json!({"query":"metadata","field":"title"}),
        &clock,
    )
    .unwrap();
    let before = fs::read(&files.request).unwrap();
    prepare(
        &files.capture,
        None,
        &files.request,
        &files.diagnostics,
        &json!({"query":"metadata","field":"description"}),
        &clock,
    )
    .unwrap_err();
    assert_eq!(fs::read(&files.request).unwrap(), before);
    let counts = &read_diagnostics(&files.diagnostics, &clock).unwrap()["counts"];
    assert_eq!(counts["setupCalls"], 3);
    assert_eq!(counts["repeatedSetupCalls"], 1);
    assert_eq!(counts["malformedQueryFailures"], 1);
}
