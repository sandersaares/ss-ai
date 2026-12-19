//! Exercises durable workflow completion reporting and argument boundaries.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use ss_ai_review_workflow::completion::{
    CompletionDestination, ExpectedCompletionState, ReviewCompletionMode, VerifyCompleteOptions,
    verify_complete,
};
use ss_ai_review_workflow::review_test_support::verify_completion_terminal;
use ss_ai_runtime::{SystemClock, classification};
use tempfile::Builder;

/// Writes one valid empty consolidated artifact consumed by terminal authority.
fn write_empty_findings(session: &Path) {
    fs::write(
        session.join("findings.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [],
            "removed": []
        }))
        .unwrap(),
    )
    .unwrap();
}

/// Writes one typed empty approved projection.
fn write_empty_approved(session: &Path) {
    fs::write(
        session.join("approved-findings.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "target": null,
            "reviewedSourceCommit": null,
            "reviewedMergeBaseCommit": null,
            "reviewedContextHash": null,
            "findings": []
        }))
        .unwrap(),
    )
    .unwrap();
}

/// Builds the required v4 top-level pull-request publication projection.
fn pull_request_publication(schema_version: u32, status: &str) -> Value {
    json!({
        "schemaVersion": schema_version,
        "platform": "gitHub",
        "target": {"platform": "gitHub"},
        "status": status,
        "startedUtc": "2026-12-19T00:00:00Z",
        "pullRequestUrl": "https://github.com/owner/repo/pull/1",
        "sourceCommit": "a".repeat(40),
        "mergeBaseCommit": "b".repeat(40),
        "reviewedSourceCommit": "a".repeat(40),
        "reviewedMergeBaseCommit": "b".repeat(40),
        "publicationIntentDigest": "c".repeat(64),
        "batchCount": 1,
        "completedBatchCount": 1,
        "operations": [{}],
        "batches": [{}],
        "followUpOperations": [],
        "inFlight": null,
        "reviewId": "review",
        "reviewUrl": "https://example.invalid/review",
        "draftDiscarded": false,
        "draftDiscardKind": null,
        "draftDiscardMessage": null,
        "message": null,
        "preCompletionVerification": null,
        "verification": null
    })
}

/// Builds the required v2 top-level tracker publication projection.
fn tracker_publication(schema_version: u32, status: &str) -> Value {
    json!({
        "schemaVersion": schema_version,
        "platform": "gitHub",
        "target": {"platform": "gitHub", "webUrl": "https://github.com/owner/repo/issues"},
        "status": status,
        "startedUtc": "2026-12-19T00:00:00Z",
        "trackerUrl": "https://github.com/owner/repo/issues",
        "workItemType": null,
        "areaPath": null,
        "descriptionField": null,
        "parentItemId": null,
        "planHash": "c".repeat(64),
        "operations": [{}],
        "verification": null,
        "adjudication": null,
        "message": null
    })
}

#[test]
fn paused_completion_reports_durable_phase_progress() {
    let session = Builder::new().prefix("review-complete-").tempdir().unwrap();
    let report = verify_complete(
        &VerifyCompleteOptions {
            session_state: session.path(),
            mode: ReviewCompletionMode::Ordinary,
            expected_state: ExpectedCompletionState::Paused,
            destination: None,
            combined_report_path: None,
            pause_reason: Some("Awaiting the Phase 6 audit decision"),
        },
        &SystemClock::default(),
    )
    .unwrap();
    assert!(report.verified);
    assert!(report.completed_phases.is_empty());
    assert_eq!(report.incomplete_phases.len(), 7);
}

#[test]
fn paused_completion_rejects_a_blank_reason() {
    let session = Builder::new().prefix("review-complete-").tempdir().unwrap();
    _ = verify_complete(
        &VerifyCompleteOptions {
            session_state: session.path(),
            mode: ReviewCompletionMode::Ordinary,
            expected_state: ExpectedCompletionState::Escalated,
            destination: None,
            combined_report_path: None,
            pause_reason: Some("  "),
        },
        &SystemClock::default(),
    )
    .unwrap_err();
}

#[test]
fn ordinary_pull_request_and_tracker_publications_complete() {
    for (name, destination, path, document) in [
        (
            "pull-request",
            CompletionDestination::PullRequest,
            "publication-result.json",
            pull_request_publication(4, "succeeded"),
        ),
        (
            "tracker",
            CompletionDestination::Tracker,
            "tracker-publication-result.json",
            tracker_publication(2, "succeeded"),
        ),
    ] {
        let session = Builder::new()
            .prefix(&format!("review-complete-{name}-"))
            .tempdir()
            .unwrap();
        write_empty_findings(session.path());
        fs::write(
            session.path().join(path),
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();

        verify_completion_terminal(
            &VerifyCompleteOptions {
                session_state: session.path(),
                mode: ReviewCompletionMode::Ordinary,
                expected_state: ExpectedCompletionState::Completed,
                destination: Some(destination),
                combined_report_path: None,
                pause_reason: None,
            },
            &SystemClock::default(),
        )
        .unwrap();
    }
}

#[test]
fn ordinary_nothing_to_publish_requires_no_publishable_authority() {
    let session = Builder::new()
        .prefix("review-complete-empty-")
        .tempdir()
        .unwrap();
    write_empty_findings(session.path());
    write_empty_approved(session.path());

    verify_completion_terminal(
        &VerifyCompleteOptions {
            session_state: session.path(),
            mode: ReviewCompletionMode::Ordinary,
            expected_state: ExpectedCompletionState::Completed,
            destination: Some(CompletionDestination::NothingToPublish),
            combined_report_path: None,
            pause_reason: None,
        },
        &SystemClock::default(),
    )
    .unwrap();
}

#[test]
fn merge_approval_prevents_empty_review_from_nothing_to_publish() {
    let session = Builder::new()
        .prefix("review-complete-merge-")
        .tempdir()
        .unwrap();
    write_empty_findings(session.path());
    write_empty_approved(session.path());
    fs::write(
        session.path().join("merge-approval.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "pullRequestUrl": "https://github.com/owner/repo/pull/1",
            "approveMerge": true,
            "approvedSourceCommit": "a".repeat(40)
        }))
        .unwrap(),
    )
    .unwrap();

    verify_completion_terminal(
        &VerifyCompleteOptions {
            session_state: session.path(),
            mode: ReviewCompletionMode::Ordinary,
            expected_state: ExpectedCompletionState::Completed,
            destination: Some(CompletionDestination::NothingToPublish),
            combined_report_path: None,
            pause_reason: None,
        },
        &SystemClock::default(),
    )
    .unwrap_err();
}

#[test]
fn self_review_requires_only_the_combined_report_and_no_publication() {
    let session = Builder::new()
        .prefix("review-complete-self-")
        .tempdir()
        .unwrap();
    let report = session.path().join("combined.md");
    fs::write(&report, "# Combined report\n").unwrap();

    verify_completion_terminal(
        &VerifyCompleteOptions {
            session_state: session.path(),
            mode: ReviewCompletionMode::SelfReview,
            expected_state: ExpectedCompletionState::Completed,
            destination: None,
            combined_report_path: Some(&report),
            pause_reason: None,
        },
        &SystemClock::default(),
    )
    .unwrap();
}

#[test]
fn completion_rejects_incompatible_and_malformed_terminal_records() {
    let approved = json!({
        "schemaVersion": 2,
        "target": null,
        "reviewedSourceCommit": null,
        "reviewedMergeBaseCommit": null,
        "reviewedContextHash": null,
        "findings": []
    });
    let merge = json!({
        "schemaVersion": 1,
        "pullRequestUrl": "https://github.com/owner/repo/pull/1",
        "approveMerge": false,
        "approvedSourceCommit": "a".repeat(40)
    });
    for (record, path, destination, version, malformed) in [
        (
            approved.clone(),
            "approved-findings.json",
            CompletionDestination::NothingToPublish,
            true,
            false,
        ),
        (
            approved,
            "approved-findings.json",
            CompletionDestination::NothingToPublish,
            false,
            true,
        ),
        (
            merge.clone(),
            "merge-approval.json",
            CompletionDestination::NothingToPublish,
            true,
            false,
        ),
        (
            merge,
            "merge-approval.json",
            CompletionDestination::NothingToPublish,
            false,
            true,
        ),
        (
            pull_request_publication(4, "succeeded"),
            "publication-result.json",
            CompletionDestination::PullRequest,
            true,
            false,
        ),
        (
            pull_request_publication(4, "succeeded"),
            "publication-result.json",
            CompletionDestination::PullRequest,
            false,
            true,
        ),
        (
            tracker_publication(2, "succeeded"),
            "tracker-publication-result.json",
            CompletionDestination::Tracker,
            true,
            false,
        ),
        (
            tracker_publication(2, "succeeded"),
            "tracker-publication-result.json",
            CompletionDestination::Tracker,
            false,
            true,
        ),
    ] {
        let session = Builder::new()
            .prefix("review-complete-invalid-")
            .tempdir()
            .unwrap();
        write_empty_findings(session.path());
        let mut record = record;
        if version {
            _ = record
                .as_object_mut()
                .unwrap()
                .insert("schemaVersion".to_owned(), json!(99));
        }
        if malformed {
            _ = record.as_object_mut().unwrap().remove("status");
            if path == "approved-findings.json" {
                _ = record.as_object_mut().unwrap().remove("findings");
            }
            if path == "merge-approval.json" {
                _ = record.as_object_mut().unwrap().remove("approveMerge");
            }
            if path.ends_with("publication-result.json") {
                _ = record.as_object_mut().unwrap().remove("operations");
            }
        }
        fs::write(
            session.path().join(path),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();

        let error = verify_completion_terminal(
            &VerifyCompleteOptions {
                session_state: session.path(),
                mode: ReviewCompletionMode::Ordinary,
                expected_state: ExpectedCompletionState::Completed,
                destination: Some(destination),
                combined_report_path: None,
                pause_reason: None,
            },
            &SystemClock::default(),
        )
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
    }
}
