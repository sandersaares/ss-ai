//! Exercises typed workflow input reconciliation and decision response fencing.
#![allow(
    clippy::indexing_slicing,
    reason = "Test assertions index known JSON fixtures directly"
)]

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_review_workflow::workflow_input::{WorkflowInputKind, validate_workflow_input};
use ss_ai_review_workflow::workflow_plan;
use ss_ai_runtime::{SystemClock, classification};
use tempfile::Builder;

/// Keeps mutable workflow fixtures outside the checkout.
struct Workspace(
    PathBuf,
    #[expect(
        dead_code,
        reason = "The temporary directory remains owned for automatic cleanup"
    )]
    tempfile::TempDir,
);

impl Workspace {
    fn new(name: &str) -> Self {
        let temporary = Builder::new()
            .prefix(&format!("ss-ai-workflow-input-{name}-"))
            .tempdir()
            .unwrap();
        Self(temporary.path().to_owned(), temporary)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

/// Materializes the complete v4 component authorization for a draft fixture.
fn write_adjudication_assignment(
    workspace: &Workspace,
    candidates_path: &std::path::Path,
    cluster_indices: &[usize],
) {
    let candidates: Value = serde_json::from_slice(&fs::read(candidates_path).unwrap()).unwrap();
    let cluster_count = cluster_indices.len();
    let finding_count = cluster_indices
        .iter()
        .flat_map(|index| {
            candidates["clusters"][*index]["findingIds"]
                .as_array()
                .unwrap()
        })
        .filter_map(Value::as_str)
        .collect::<std::collections::HashSet<_>>()
        .len();
    let documents = ["prompt", "scope", "workflowData"]
        .into_iter()
        .map(|id| {
            json!({
                "id": id,
                "path": workspace.path(&format!("{id}.md")),
                "sha256": "F".repeat(64),
                "sizeBytes": 1,
                "lineCount": 1
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        workspace.path("assignment.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "phase": "adjudicate",
            "resume": false,
            "sourceRoot": workspace.0,
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "diagnosticsPath": workspace.path("diagnostics.json"),
            "contextPath": null,
            "candidatesPath": candidates_path,
            "clusterIndices": cluster_indices,
            "componentId": "component-001",
            "grouped": cluster_count > 1,
            "oversizedComponent": false,
            "componentClusterCount": cluster_count,
            "componentFindingCount": finding_count,
            "requiresCoordinatorReconciliation": false,
            "documents": documents
        }))
        .unwrap(),
    )
    .unwrap();
}

/// Creates an immutable overlapping-cluster plan and its strict finding index.
fn merge_candidates(workspace: &Workspace) -> (PathBuf, Value) {
    let candidates_path = workspace.path("merge-candidates.json");
    let candidates = json!({
        "schemaVersion": 1,
        "clusters": [
            {"findingIds": ["A", "B"]},
            {"findingIds": ["B", "C"]}
        ]
    });
    fs::write(&candidates_path, serde_json::to_vec(&candidates).unwrap()).unwrap();
    fs::write(
        workspace.path("finding-index.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "findings": (["A", "B", "C"].into_iter().map(|id| json!({
                "id": id,
                "reviewerId": "reviewer",
                "focusArea": "correctness",
                "title": id,
                "description": "Problem",
                "recommendedAction": "Fix",
                "anchorPath": "src/lib.rs",
                "impactedPaths": ["src/lib.rs"]
            })).collect::<Vec<_>>())
        }))
        .unwrap(),
    )
    .unwrap();
    write_adjudication_assignment(workspace, &candidates_path, &[0, 1]);
    (candidates_path, candidates)
}

#[test]
fn overlapping_merge_outcome_reconciles_all_contributing_clusters() {
    let workspace = Workspace::new("overlapping-merge");
    let clock = SystemClock::default();
    let (candidates_path, candidates) = merge_candidates(&workspace);
    let outcome_path = workspace.path("merge-outcome.json");
    let document = json!({
        "schemaVersion": 1,
        "mergeCandidatesPath": candidates_path,
        "mergeCandidatesSha256": bytes_hash(&serde_json::to_vec(&candidates).unwrap()),
        "clusterIndices": [0, 1],
        "outcomes": [{
            "decision": "merge",
            "clusterIndices": [0, 1],
            "sourceFindingIds": ["A", "B", "C"],
            "findingPath": "merged.json"
        }]
    });
    fs::write(&outcome_path, serde_json::to_vec(&document).unwrap()).unwrap();

    let receipt = validate_workflow_input(
        WorkflowInputKind::MergeClusterOutcome,
        &outcome_path,
        &clock,
    )
    .unwrap();
    assert_eq!(receipt["clusterIndices"], json!([0, 1]));
    assert_eq!(receipt["findingIds"], json!(["A", "B", "C"]));

    let plan_path = workspace.path("merge-plan.json");
    workflow_plan::initialize(workflow_plan::PlanKind::MergePlan, &plan_path, &clock).unwrap();
    workflow_plan::append(
        workflow_plan::PlanKind::MergePlan,
        &plan_path,
        &outcome_path,
        None,
        &clock,
    )
    .unwrap();
    let plan: Value = serde_json::from_slice(&fs::read(plan_path).unwrap()).unwrap();
    assert_eq!(plan["outcomes"][0]["clusterIndices"], json!([0, 1]));
    assert_eq!(
        plan["outcomes"][0]["sourceFindingIds"],
        json!(["A", "B", "C"])
    );

    for (selected, outcome_indices, finding_ids) in [
        (json!([0, 2]), json!([0, 2]), json!(["A", "B"])),
        (json!([0, 1]), json!([0, 2]), json!(["A", "B"])),
        (json!([0, 1]), json!([1]), json!(["A", "B", "C"])),
        (json!([0, 1]), json!([0, 1]), json!(["A", "B", "Z"])),
    ] {
        let mut invalid = document.clone();
        invalid["clusterIndices"] = selected;
        invalid["outcomes"][0]["clusterIndices"] = outcome_indices;
        invalid["outcomes"][0]["sourceFindingIds"] = finding_ids;
        fs::write(&outcome_path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        let error = validate_workflow_input(
            WorkflowInputKind::MergeClusterOutcome,
            &outcome_path,
            &clock,
        )
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }
}

/// A grouped unit keeps its overlapping clusters separate with one outcome each.
#[test]
fn grouped_outcome_accepts_multiple_keep_separate_entries() {
    let workspace = Workspace::new("grouped-keep-separate");
    let clock = SystemClock::default();
    let (candidates_path, candidates) = merge_candidates(&workspace);
    let outcome_path = workspace.path("merge-outcome.json");
    let document = json!({
        "schemaVersion": 1,
        "mergeCandidatesPath": candidates_path,
        "mergeCandidatesSha256": bytes_hash(&serde_json::to_vec(&candidates).unwrap()),
        "clusterIndices": [0, 1],
        "outcomes": [
            {
                "decision": "keep-separate",
                "clusterIndices": [0],
                "findingIds": ["A", "B"],
                "reason": "Distinct concerns in the first cluster"
            },
            {
                "decision": "keep-separate",
                "clusterIndices": [1],
                "findingIds": ["B", "C"],
                "reason": "Distinct concerns in the second cluster"
            }
        ]
    });
    fs::write(&outcome_path, serde_json::to_vec(&document).unwrap()).unwrap();

    let receipt = validate_workflow_input(
        WorkflowInputKind::MergeClusterOutcome,
        &outcome_path,
        &clock,
    )
    .unwrap();

    assert_eq!(receipt["clusterIndices"], json!([0, 1]));
    assert_eq!(receipt["outcomeCount"], 2);
}

#[test]
fn grouped_outcome_rejects_cluster_authorization_narrowing() {
    let workspace = Workspace::new("grouped-authority");
    let clock = SystemClock::default();
    let (candidates_path, candidates) = merge_candidates(&workspace);
    let outcome_path = workspace.path("merge-outcome.json");
    let document = json!({
        "schemaVersion": 1,
        "mergeCandidatesPath": candidates_path,
        "mergeCandidatesSha256": bytes_hash(&serde_json::to_vec(&candidates).unwrap()),
        "clusterIndices": [0],
        "outcomes": [{
            "decision": "keep-separate",
            "clusterIndices": [0],
            "findingIds": ["A", "B"],
            "reason": "Distinct concerns"
        }]
    });
    fs::write(&outcome_path, serde_json::to_vec(&document).unwrap()).unwrap();

    let error = validate_workflow_input(
        WorkflowInputKind::MergeClusterOutcome,
        &outcome_path,
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn grouped_outcome_rejects_keep_separate_and_merge_contradiction() {
    let workspace = Workspace::new("grouped-outcome-contradiction");
    let clock = SystemClock::default();
    let candidates_path = workspace.path("merge-candidates.json");
    let candidates = json!({
        "schemaVersion": 1,
        "clusters": [
            {"findingIds": ["A", "B"]},
            {"findingIds": ["A", "B", "C"]}
        ]
    });
    fs::write(&candidates_path, serde_json::to_vec(&candidates).unwrap()).unwrap();
    let indexed_findings = ["A", "B", "C"]
        .into_iter()
        .map(|id| {
            json!({
                "id": id,
                "reviewerId": "reviewer",
                "focusArea": "correctness",
                "title": id,
                "description": "Problem",
                "recommendedAction": "Fix",
                "anchorPath": "src/lib.rs",
                "impactedPaths": ["src/lib.rs"]
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        workspace.path("finding-index.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "findings": indexed_findings
        }))
        .unwrap(),
    )
    .unwrap();
    write_adjudication_assignment(&workspace, &candidates_path, &[0, 1]);
    let outcome_path = workspace.path("merge-outcome.json");
    fs::write(
        &outcome_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "mergeCandidatesPath": candidates_path,
            "mergeCandidatesSha256": bytes_hash(&serde_json::to_vec(&candidates).unwrap()),
            "clusterIndices": [0, 1],
            "outcomes": [
                {
                    "decision": "keep-separate",
                    "clusterIndices": [0],
                    "findingIds": ["A", "B"],
                    "reason": "The first cluster is distinct"
                },
                {
                    "decision": "merge",
                    "clusterIndices": [1],
                    "sourceFindingIds": ["A", "B", "C"],
                    "findingPath": "merged.json"
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let error = validate_workflow_input(
        WorkflowInputKind::MergeClusterOutcome,
        &outcome_path,
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn merge_outcome_requires_cluster_support_and_connectivity() {
    let workspace = Workspace::new("invalid-multi-cluster-merge");
    let clock = SystemClock::default();
    let (candidates_path, candidates) = merge_candidates(&workspace);
    let outcome_path = workspace.path("merge-outcome.json");
    let undercontributing = json!({
        "schemaVersion": 1,
        "mergeCandidatesPath": candidates_path,
        "mergeCandidatesSha256": bytes_hash(&serde_json::to_vec(&candidates).unwrap()),
        "clusterIndices": [0, 1],
        "outcomes": [{
            "decision": "merge",
            "clusterIndices": [0, 1],
            "sourceFindingIds": ["A", "B"],
            "findingPath": "merged.json"
        }]
    });
    fs::write(
        &outcome_path,
        serde_json::to_vec(&undercontributing).unwrap(),
    )
    .unwrap();
    assert_eq!(
        classification(
            &validate_workflow_input(
                WorkflowInputKind::MergeClusterOutcome,
                &outcome_path,
                &clock,
            )
            .unwrap_err()
        ),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    let candidates = json!({
        "schemaVersion": 1,
        "clusters": [
            {"findingIds": ["A", "B"]},
            {"findingIds": ["C", "D"]}
        ]
    });
    fs::write(&candidates_path, serde_json::to_vec(&candidates).unwrap()).unwrap();
    fs::write(
        workspace.path("finding-index.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "findings": (["A", "B", "C", "D"].into_iter().map(|id| json!({
                "id": id,
                "reviewerId": "reviewer",
                "focusArea": "correctness",
                "title": id,
                "description": "Problem",
                "recommendedAction": "Fix",
                "anchorPath": "src/lib.rs",
                "impactedPaths": ["src/lib.rs"]
            })).collect::<Vec<_>>())
        }))
        .unwrap(),
    )
    .unwrap();
    let disconnected = json!({
        "schemaVersion": 1,
        "mergeCandidatesPath": candidates_path,
        "mergeCandidatesSha256": bytes_hash(&serde_json::to_vec(&candidates).unwrap()),
        "clusterIndices": [0, 1],
        "outcomes": [{
            "decision": "merge",
            "clusterIndices": [0, 1],
            "sourceFindingIds": ["A", "B", "C", "D"],
            "findingPath": "merged.json"
        }]
    });
    fs::write(&outcome_path, serde_json::to_vec(&disconnected).unwrap()).unwrap();
    assert_eq!(
        classification(
            &validate_workflow_input(
                WorkflowInputKind::MergeClusterOutcome,
                &outcome_path,
                &clock,
            )
            .unwrap_err()
        ),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn skipped_user_sentinel_leaves_proactor_decision_pending() {
    let workspace = Workspace::new("skipped-sentinel");
    let clock = SystemClock::default();
    let checkout = workspace.path("checkout");
    let review_state = workspace.path("review-state");
    fs::create_dir_all(&checkout).unwrap();
    fs::create_dir_all(&review_state).unwrap();
    let claim_message = workspace.path("claim-message.md");
    fs::write(&claim_message, "Review claim").unwrap();
    let journal_path = workspace.path("selection-journal.json");
    fs::write(
        &journal_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "sessionId": "session-1",
            "repositoryUrl": "https://github.com/owner/repo",
            "status": "confirmed",
            "tenant": null,
            "target": {"webUrl": "https://github.com/owner/repo/pull/7"},
            "statePath": journal_path
        }))
        .unwrap(),
    )
    .unwrap();
    let handoff_path = workspace.path("proactor-handoff.json");
    fs::write(
        &handoff_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "cycleId": "cycle-1",
            "journalPath": journal_path,
            "checkoutPath": checkout,
            "reviewStatePath": review_state,
            "repositoryUrl": "https://github.com/owner/repo",
            "targetWebUrl": "https://github.com/owner/repo/pull/7",
            "tenant": null,
            "sessionId": "session-1",
            "claimMessagePath": claim_message,
            "selectionMode": "fifo",
            "loopMode": "oneShot",
            "loopInstructionPath": null
        }))
        .unwrap(),
    )
    .unwrap();
    let decisions = review_state.join("proactor-decisions");
    fs::create_dir_all(&decisions).unwrap();
    let presentation_path = decisions.join("decision-1.presentation.md");
    fs::write(&presentation_path, "## Decision\n\nChoose an answer.").unwrap();
    let prompt_path = decisions.join("decision-1.prompt.json");
    let prompt = json!({
        "schemaVersion": 1,
        "cycleId": "cycle-1",
        "decisionId": "decision-1",
        "handoffPath": handoff_path,
        "handoffSha256": bytes_hash(&fs::read(&handoff_path).unwrap()),
        "stage": "audit",
        "presentationPath": presentation_path,
        "presentationSha256": bytes_hash(&fs::read(&presentation_path).unwrap()),
        "question": "Choose an answer.",
        "choices": ["Approve"],
        "allowFreeform": true
    });
    fs::write(&prompt_path, serde_json::to_vec(&prompt).unwrap()).unwrap();
    validate_workflow_input(WorkflowInputKind::ProactorUserPrompt, &prompt_path, &clock).unwrap();

    let response_path = decisions.join("decision-1.response.json");
    fs::write(
        &response_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "cycleId": "cycle-1",
            "decisionId": "decision-1",
            "promptPath": prompt_path,
            "promptSha256": bytes_hash(&fs::read(&prompt_path).unwrap()),
            "presentationSha256": prompt["presentationSha256"],
            "answer": "  [Skipped by user]  "
        }))
        .unwrap(),
    )
    .unwrap();
    let error = validate_workflow_input(
        WorkflowInputKind::ProactorUserResponse,
        &response_path,
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let state: Value =
        serde_json::from_slice(&fs::read(decisions.join("state.json")).unwrap()).unwrap();
    assert_eq!(state["pending"]["decisionId"], "decision-1");
    assert_eq!(state["consumed"], json!([]));
}
