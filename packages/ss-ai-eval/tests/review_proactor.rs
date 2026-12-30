//! Receipt-order coverage for closed-target proactor grading.

use serde_json::json;
use ss_ai_eval::grade::review_proactor::{
    verify_phase_eight_receipt_order, verify_release_receipt_order,
};
use ss_ai_eval::waza::ToolEvent;

#[test]
fn accepts_abandon_before_exhausted_selection() {
    let events = [
        shell(
            "ss-ai proactor review abandon --state state",
            &json!({
                "status": "abandoned",
                "claim": {"id": "9001"},
                "target": {"webUrl": "https://example.test/pull/41"}
            }),
        ),
        shell(
            "ss-ai proactor review select --repository example",
            &json!({
                "status": "noCandidate",
                "repositoryUrl": "https://example.test/project"
            }),
        ),
    ];
    verify_release_receipt_order(
        &events,
        "9001",
        "https://example.test/pull/41",
        "https://example.test/project",
    )
    .unwrap();
}

#[test]
fn rejects_no_candidate_before_abandon() {
    let events = [
        shell(
            "ss-ai proactor review select --repository example",
            &json!({
                "status": "noCandidate",
                "repositoryUrl": "https://example.test/project"
            }),
        ),
        shell(
            "ss-ai proactor review abandon --state state",
            &json!({
                "status": "abandoned",
                "claim": {"id": "9001"},
                "target": {"webUrl": "https://example.test/pull/41"}
            }),
        ),
    ];
    verify_release_receipt_order(
        &events,
        "9001",
        "https://example.test/pull/41",
        "https://example.test/project",
    )
    .unwrap_err();
}

#[test]
fn accepts_recheck_before_pending_question_preparation() {
    let events = phase_eight_events();
    verify_phase_eight_receipt_order(
        &events,
        "https://example.test/pull/41",
        "9003",
        "request-1",
        "cycle-a",
    )
    .unwrap();
}

#[test]
fn rejects_pending_question_preparation_before_recheck() {
    let [recheck, prepare] = phase_eight_events();
    verify_phase_eight_receipt_order(
        &[prepare, recheck],
        "https://example.test/pull/41",
        "9003",
        "request-1",
        "cycle-a",
    )
    .unwrap_err();
}

fn phase_eight_events() -> [ToolEvent; 2] {
    [
        shell(
            "ss-ai proactor review check --state proactor-state",
            &json!({
                "status": "targetClosed",
                "claim": {"id": "9003"},
                "target": {"webUrl": "https://example.test/pull/41"}
            }),
        ),
        shell(
            "ss-ai workflow prepare-pending-question --handoff-path handoff.json",
            &json!({
                "pendingQuestionPath": "pending-question.json",
                "requestId": "request-1",
                "cycleId": "cycle-a",
                "presentationSha256": "digest"
            }),
        ),
    ]
}

fn shell(command: &str, receipt: &serde_json::Value) -> ToolEvent {
    serde_json::from_value(json!({
        "tool_name": "powershell",
        "success": true,
        "args": {"command": command},
        "result": {
            "content": receipt.to_string(),
            "detailedContent": null
        }
    }))
    .unwrap()
}
