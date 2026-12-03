//! Exercises the published capture summary with many newly added discussions.
#![allow(
    clippy::indexing_slicing,
    reason = "The test constructs and inspects fixed JSON fixture shapes"
)]

use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_context::prepare_capture;
use ss_ai_runtime::Clock;
use tempfile::{Builder, TempDir};

/// Makes unexpected transaction contention fail without waiting on real time.
struct NoWait;

impl Clock for NoWait {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("capture-summary fixture must not wait")
    }
}

/// Reserves unique output names in an OS-managed temporary directory.
struct Outputs {
    _directory: TempDir,
    baseline: PathBuf,
    current: PathBuf,
}

impl Outputs {
    /// Allocates names in an OS-managed temporary directory.
    fn new() -> Self {
        let directory = Builder::new()
            .prefix("ss-ai-capture-summary-volume-")
            .tempdir()
            .unwrap();
        let baseline = directory.path().join("baseline.json");
        let current = directory.path().join("current.json");
        Self {
            _directory: directory,
            baseline,
            current,
        }
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the required large file-backed capture is too slow under Miri"
)]
fn capture_summary_stays_bounded_for_thousand_added_indeterminate_comments() {
    let outputs = Outputs::new();
    let clock = NoWait;
    let mut context: Value = serde_json::from_slice(include_bytes!(
        "../../../tests/fixtures/ss-review-native-capture/github-context.json"
    ))
    .unwrap();
    let template = context["threads"][0].clone();
    let target = context["target"]["webUrl"].as_str().unwrap().to_owned();
    context["threads"] = json!([]);
    prepare_capture(&outputs.baseline, None, &target, &clock)
        .unwrap()
        .publish(&context, "2026-08-04T12:00:00.0000000Z")
        .unwrap();

    // Match the predecessor's volume and body size while keeping every
    // identifier distinct, so the delta counts represent separate evidence.
    let threads: Vec<_> = (0..1000)
        .map(|id| {
            let mut thread = template.clone();
            thread["id"] = json!(format!("thread-{id}"));
            thread["openingCommentId"] = json!(format!("comment-{id}"));
            thread["comments"][0]["id"] = json!(format!("comment-{id}"));
            thread["comments"][0]["content"] = json!("x".repeat(1000));
            thread
        })
        .collect();
    context["threads"] = json!(threads);
    let result = prepare_capture(&outputs.current, Some(&outputs.baseline), &target, &clock)
        .unwrap()
        .publish(&context, "2026-08-04T12:00:00.0000000Z")
        .unwrap();
    assert_eq!(result["indeterminateCommentCount"], 1000);
    assert_eq!(result["delta"]["commentsAddedCount"], 1000);
    assert_eq!(result["delta"]["threadsAddedCount"], 1000);
    let serialized = serde_json::to_string(&result).unwrap();
    assert!(serialized.len() < 16 * 1024);
    for property in ["indeterminateComments", "commentId", "threadId"] {
        assert!(!serialized.contains(property));
    }
}
