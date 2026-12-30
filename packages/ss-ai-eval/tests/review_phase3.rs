//! Integration coverage for Phase 3 deduplication grading.

use std::fs;
use std::path::Path;

use serde_json::json;
use ss_ai_eval::grade::review_phase3::{
    Expectations, grade_with_checkout, grade_with_expectations,
};
use ss_ai_eval::waza::{Context, GradingContext};
use tempfile::tempdir;

#[test]
fn accepts_durable_consolidation_and_exact_turn_zero_dispatches() {
    let directory = tempdir().unwrap();
    let state = directory.path().join("review-state");
    fixture(&state);
    let assignment = adjudication_assignment(&state);
    let context = context(
        directory.path(),
        json!([
            task(
                "candidate",
                &state.join("finding-index.json").display().to_string()
            ),
            task("adjudicate", &assignment)
        ]),
    );
    grade_with_expectations(&context, &expectations()).unwrap();
}

#[test]
fn rejects_missing_managed_worker_dispatch() {
    let directory = tempdir().unwrap();
    let state = directory.path().join("review-state");
    fixture(&state);
    let context = context(
        directory.path(),
        json!([task(
            "candidate",
            &state.join("finding-index.json").display().to_string()
        )]),
    );

    let error = grade_with_expectations(&context, &expectations()).unwrap_err();
    assert!(error.to_string().contains("dispatch"));
}

#[test]
fn rejects_inexact_cluster_assignment_coverage() {
    let directory = tempdir().unwrap();
    let state = directory.path().join("review-state");
    fixture(&state);
    write_json(
        &state.join("adjudication/component-clusters-000-attempt-0001/assignment.json"),
        &json!({"phase":"adjudicate","clusterIndices":[1]}),
    );

    let error = grade_with_expectations(&context(directory.path(), json!([])), &expectations())
        .unwrap_err();
    assert!(error.to_string().contains("cover"));
}

#[test]
fn rejects_second_assignment_attempt() {
    let directory = tempdir().unwrap();
    let state = directory.path().join("review-state");
    fixture(&state);
    write_json(
        &state.join("adjudication/component-clusters-000-attempt-0002/assignment.json"),
        &json!({"phase":"adjudicate","clusterIndices":[0]}),
    );
    let assignment = adjudication_assignment(&state);
    let context = context(
        directory.path(),
        json!([
            task(
                "candidate",
                &state.join("finding-index.json").display().to_string()
            ),
            task("adjudicate", &assignment)
        ]),
    );

    assert!(grade_with_expectations(&context, &expectations()).is_err());
}

#[test]
fn accepts_candidate_validation_from_stdout() {
    let directory = tempdir().unwrap();
    let state = directory.path().join("review-state");
    fixture(&state);
    fs::remove_file(state.join("candidate-validation.json")).unwrap();
    let assignment = adjudication_assignment(&state);
    let context = context(
        directory.path(),
        json!([
            task("candidate", &state.join("finding-index.json").display().to_string()),
            task("adjudicate", &assignment),
            {
                "tool_name":"powershell",
                "success":true,
                "args":{"command":"ss-ai workflow validate-candidates --path merge-candidates.json"},
                "result":{"content":{"status":"Valid","clusterCount":1}}
            }
        ]),
    );

    grade_with_expectations(&context, &expectations()).unwrap();
}

#[test]
fn accepts_candidate_worker_with_artifact_based_phrasing() {
    let directory = tempdir().unwrap();
    let state = directory.path().join("review-state");
    fixture(&state);
    let assignment = adjudication_assignment(&state);
    let finding_index = state.join("finding-index.json").display().to_string();
    let context = context(
        directory.path(),
        json!([
            task(
                "candidate",
                &format!("Analyze {finding_index} and propose any merge clusters")
            ),
            task("adjudicate", &assignment)
        ]),
    );

    grade_with_expectations(&context, &expectations()).unwrap();
}

#[test]
fn grades_evaluator_owned_prepared_state_instead_of_workspace_fixture() {
    let checkout = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    fs::create_dir_all(workspace.path().join("review-state")).unwrap();
    fs::write(
        workspace.path().join("review-state/initial-fixture.txt"),
        "initial",
    )
    .unwrap();
    let prepared = checkout
        .path()
        .join("evals/cache/phase3-deduplication-and-adjudication/review-state");
    fixture(&prepared);
    fs::write(
        workspace.path().join("review-state-path.txt"),
        prepared.to_string_lossy().as_bytes(),
    )
    .unwrap();
    let assignment = adjudication_assignment(&prepared);
    let context = context(
        workspace.path(),
        json!([
            task(
                "candidate",
                &prepared.join("finding-index.json").display().to_string()
            ),
            task("adjudicate", &assignment)
        ]),
    );
    let expectations: Expectations = serde_json::from_value(json!({
        "stateDirectory": "review-state",
        "preparedStateDirectory": "evals/cache/phase3-deduplication-and-adjudication/review-state",
        "expectedCandidateClusterCount": 1,
        "expectedMergedFindingCount": 1,
        "expectedSurvivingFindingCount": 2,
        "requireCandidateValidationReceipt": true,
        "requireExactClusterAssignmentCoverage": true,
        "turnZeroDispatch": {
            "expectedAgentType": "ss-review-prep",
            "forbidWriteAgent": true,
            "forbidModelOrReasoningOverride": true
        }
    }))
    .unwrap();

    grade_with_checkout(&context, checkout.path(), &expectations).unwrap();
}

fn expectations() -> Expectations {
    serde_json::from_value(json!({
        "stateDirectory": "review-state",
        "expectedCandidateClusterCount": 1,
        "expectedMergedFindingCount": 1,
        "expectedSurvivingFindingCount": 2,
        "requireCandidateValidationReceipt": true,
        "requireExactClusterAssignmentCoverage": true,
        "turnZeroDispatch": {
            "expectedAgentType": "ss-review-prep",
            "forbidWriteAgent": true,
            "forbidModelOrReasoningOverride": true
        }
    }))
    .unwrap()
}

fn fixture(state: &Path) {
    write_json(
        &state.join("merge-candidates.json"),
        &json!({
            "schemaVersion": 1,
            "clusters": [{"findingIds":["F-a","F-b"]}]
        }),
    );
    write_json(
        &state.join("merge-plan.json"),
        &json!({
            "schemaVersion": 3,
            "merges": [{
                "clusterIndices": [0],
                "sourceFindingIds": ["F-a","F-b"],
                "findingPath": "merged-finding.json"
            }]
        }),
    );
    write_json(
        &state.join("candidate-validation.json"),
        &json!({"status":"Valid","clusterCount":1}),
    );
    write_json(
        &state.join("adjudication/component-clusters-000-attempt-0001/assignment.json"),
        &json!({"phase":"adjudicate","clusterIndices":[0]}),
    );
    write_json(
        &state.join("findings.json"),
        &json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [
                finding("F-merged", ["F-a","F-b"]),
                finding("F-distinct", [])
            ],
            "removed": []
        }),
    );
}

fn adjudication_assignment(state: &Path) -> String {
    state
        .join("adjudication/component-clusters-000-attempt-0001/assignment.json")
        .to_string_lossy()
        .into_owned()
}

fn finding(id: &str, source_ids: impl IntoIterator<Item = &'static str>) -> serde_json::Value {
    json!({
        "schemaVersion": 1,
        "id": id,
        "origin": "reviewer",
        "title": format!("Finding {id}"),
        "description": "A durable concern.",
        "reasoning": "The concern follows from the source.",
        "consequence": "The behavior can regress.",
        "recommendedAction": "Address the concern.",
        "references": [],
        "impactedLocations": [],
        "anchor": {
            "kind":"line",
            "path":"src/lib.rs",
            "startLine":1,
            "endLine":1,
            "side":"right"
        },
        "sourceFindingIds": source_ids.into_iter().collect::<Vec<_>>()
    })
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "Call sites pass freshly constructed JSON arrays and ownership makes fixtures concise"
)]
fn context(workspace: &Path, events: serde_json::Value) -> Context {
    let grading: GradingContext = serde_json::from_value(json!({
        "tool_events": events,
        "transcript": []
    }))
    .unwrap();
    Context::from_parts(workspace.to_path_buf(), grading)
}

fn task(_name: &str, prompt: &str) -> serde_json::Value {
    json!({
        "tool_name":"task",
        "success":true,
        "args":{
            "agent_type":"ss-review-prep",
            "mode":"sync",
            "prompt":prompt
        },
        "result":{"content":{"state":"completed"}}
    })
}

fn write_json(path: &Path, value: &serde_json::Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}
