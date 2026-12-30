//! Receipt-order coverage for closed-target proactor grading.

use serde_json::json;
use ss_ai_eval::grade::review_proactor::verify_release_receipt_order;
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
