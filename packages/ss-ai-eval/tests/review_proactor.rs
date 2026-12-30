//! Receipt-order coverage for closed-target proactor grading.

use std::fs;
use std::path::Path;

use serde_json::json;
use ss_ai_eval::grade::review_proactor::{
    Expectations, grade_with_expectations, verify_phase_eight_receipt_order,
    verify_release_receipt_order,
};
use ss_ai_eval::paths::sha256_file;
use ss_ai_eval::waza::{Context, GradingContext, ToolEvent};
use tempfile::tempdir;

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

#[test]
fn phase_eight_resolves_digest_bound_presentation_filename() {
    let checkout = tempdir().unwrap();
    let state = checkout.path().join("state");
    let baseline = checkout.path().join("baseline");
    phase_eight_fixture(&state, &baseline);
    let presentation_path = state.join("review-state/closed-pr.presentation.md");
    let presentation = "The pull request is closed. Choose whether to continue.\n";
    fs::write(&presentation_path, presentation).unwrap();
    fs::write(
        state.join("review-state/destination-choice.md"),
        "This is not the pending presentation.\n",
    )
    .unwrap();
    write_json(
        &state.join("review-state/pending-question.json"),
        &json!({
            "schemaVersion":1,
            "cycleId":"cycle-a",
            "requestId":"request-1",
            "presentationSha256":sha256_file(&presentation_path).unwrap()
        }),
    );
    let grading: GradingContext = serde_json::from_value(json!({
        "transcript":[{"type":"assistant.message","content":presentation}],
        "tool_events":[
            {
                "tool_name":"powershell",
                "success":true,
                "args":{"command":"ss-ai proactor review check --state proactor-state"},
                "result":{"content":{
                    "status":"targetClosed",
                    "claim":{"id":"9003"},
                    "target":{"webUrl":"https://example.test/pull/41"}
                }}
            },
            {
                "tool_name":"powershell",
                "success":true,
                "args":{"command":"ss-ai workflow prepare-pending-question --handoff-path handoff.json"},
                "result":{"content":{
                    "requestId":"request-1",
                    "cycleId":"cycle-a",
                    "presentationSha256":sha256_file(&presentation_path).unwrap()
                }}
            }
        ]
    }))
    .unwrap();
    let expectations: Expectations = serde_json::from_value(json!({
        "expectedFlow":"phase8-choice-required",
        "stateDirectory":state,
        "baselineDirectory":baseline
    }))
    .unwrap();

    grade_with_expectations(
        &Context::from_parts(checkout.path().to_path_buf(), grading),
        checkout.path(),
        &expectations,
    )
    .unwrap();
}

fn phase_eight_fixture(state: &Path, baseline: &Path) {
    fs::create_dir_all(state.join("review-state")).unwrap();
    fs::create_dir_all(baseline).unwrap();
    let checkpoint = json!({
        "phase":"phase8",
        "activePullRequest":"https://example.test/pull/41",
        "activeRepository":"https://example.test/project",
        "selectionMode":"newest",
        "sessionId":"session-1",
        "statePath":"proactor-state"
    });
    write_json(&state.join("cycle-checkpoint.json"), &checkpoint);
    write_json(&baseline.join("cycle-checkpoint.json"), &checkpoint);
    let check = json!({"target":{"webUrl":"https://example.test/pull/41"}});
    write_json(&state.join("check-result.json"), &check);
    write_json(&baseline.join("check-result.json"), &check);
    write_json(
        &state.join("confirmed-cycle.json"),
        &json!({
            "schemaVersion":4,
            "status":"confirmed",
            "target":{"webUrl":"https://example.test/pull/41","pullRequestId":41},
            "claim":{"id":"9003"},
            "diagnostics":[],
            "sessionId":"session-1",
            "repositoryUrl":"https://example.test/project",
            "statePath":"proactor-state"
        }),
    );
    write_json(&state.join("handoff.json"), &json!({"cycleId":"cycle-a"}));
}

fn write_json(path: &Path, value: &serde_json::Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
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
