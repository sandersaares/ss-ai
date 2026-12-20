//! Exercises adjudicator workflow input validation through native ingestion.

use std::fs;

use serde_json::json;
use ss_ai_review_workflow::findings;
use ss_ai_review_workflow::workflow_plan;
use ss_ai_runtime::SystemClock;
use tempfile::TempDir;

#[test]
fn disjoint_merges_may_reuse_a_candidate_cluster_without_conflicting_findings() {
    let directory = TempDir::new().unwrap();
    let root = directory.path();
    let candidates = root.join("merge-candidates.json");
    fs::write(
        &candidates,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "clusters": [{ "findingIds": ["A", "B", "C", "D"] }]
        }))
        .unwrap(),
    )
    .unwrap();
    let reviewers = root.join("findings");
    fs::create_dir_all(&reviewers).unwrap();
    let reviewer_findings = ["A", "B", "C", "D"]
        .into_iter()
        .map(|id| {
            json!({
                "schemaVersion": 1,
                "id": id,
                "sourceFindingIds": [id],
                "origin": "reviewer",
                "title": format!("Issue {id}"),
                "description": "Description",
                "reasoning": "Reasoning",
                "consequence": "Consequence",
                "recommendedAction": "Fix",
                "anchor": { "kind": "file", "path": format!("src/{id}.rs") }
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        reviewers.join("reviewer.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "kind": "reviewer",
            "reviewerId": "reviewer-1",
            "focusArea": "focus.md",
            "findings": reviewer_findings,
            "removed": []
        }))
        .unwrap(),
    )
    .unwrap();
    let clock = SystemClock::default();
    findings::build_index(&reviewers, &root.join("finding-index.json"), &clock).unwrap();
    let attempt = root.join("attempt");
    fs::create_dir_all(&attempt).unwrap();
    let draft_path = attempt.join("outcome.json");
    let reviewer_path = reviewers.join("reviewer.json");
    fs::write(
        attempt.join("assignment.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 5,
            "phase": "adjudicate",
            "resume": false,
            "sourceRoot": root,
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "outputPath": attempt.join("attempt-1.json"),
            "diagnosticsPath": root.join("input-diagnostics.json"),
            "contextPath": null,
            "candidatesPath": candidates,
            "clusterIndices": [0],
            "componentId": "component-001",
            "grouped": false,
            "oversizedComponent": false,
            "componentClusterCount": 1,
            "componentFindingCount": 4,
            "requiresCoordinatorReconciliation": false,
            "findingArtifactPaths": {
                "A": reviewer_path,
                "B": reviewer_path,
                "C": reviewer_path,
                "D": reviewer_path
            },
            "documents": [
                {
                    "id": "prompt",
                    "path": root.join("prompt.md"),
                    "sha256": "A".repeat(64),
                    "sizeBytes": 1,
                    "lineCount": 1
                },
                {
                    "id": "scope",
                    "path": root.join("scope.md"),
                    "sha256": "B".repeat(64),
                    "sizeBytes": 1,
                    "lineCount": 1
                },
                {
                    "id": "workflowData",
                    "path": root.join("workflow-data.md"),
                    "sha256": "C".repeat(64),
                    "sizeBytes": 1,
                    "lineCount": 1
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let merge_ab = root.join("merge-ab.json");
    let merge_cd = root.join("merge-cd.json");
    for (path, first, second) in [(&merge_ab, "A", "B"), (&merge_cd, "C", "D")] {
        fs::write(
            path,
            serde_json::to_vec(&json!({
                "title": "Merged concern",
                "description": "Shared concern.",
                "reasoning": "The findings have the same cause.",
                "consequence": "The issue remains.",
                "recommendedAction": "Fix the shared cause.",
                "anchor": { "path": format!("src/{first}.rs") },
                "impactedLocations": [{ "path": format!("src/{second}.rs") }]
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let valid = json!({
        "outcomes": [
            {
                "decision": "merge",
                "clusterIndices": [0],
                "sourceFindingIds": ["A", "B"],
                "findingPath": merge_ab
            },
            {
                "decision": "merge",
                "clusterIndices": [0],
                "sourceFindingIds": ["C", "D"],
                "findingPath": merge_cd
            }
        ]
    });
    fs::write(&draft_path, serde_json::to_vec(&valid).unwrap()).unwrap();
    let plan = root.join("merge-plan.json");
    workflow_plan::initialize(workflow_plan::PlanKind::MergePlan, &plan, &clock).unwrap();
    let result = findings::ingest_adjudicator_drafts(
        &candidates,
        &plan,
        &root.join("pending-reconciliation.json"),
        std::slice::from_ref(&draft_path),
        false,
        &clock,
    )
    .unwrap();
    assert_eq!(result.get("autoIngestedCount").unwrap(), 1);
    let plan = workflow_plan::read(workflow_plan::PlanKind::MergePlan, &plan, &clock).unwrap();
    assert_eq!(plan.items().len(), 2);

    for (name, outcomes, diagnostic) in [
        (
            "overlapping-source",
            json!([
                {
                    "decision": "merge",
                    "clusterIndices": [0],
                    "sourceFindingIds": ["A", "B"],
                    "findingPath": merge_ab
                },
                {
                    "decision": "merge",
                    "clusterIndices": [0],
                    "sourceFindingIds": ["A", "C"],
                    "findingPath": root.join("merge-ac.json")
                }
            ]),
            "finding 'A' is claimed more than once",
        ),
        (
            "merge-and-separate",
            json!([
                {
                    "decision": "merge",
                    "clusterIndices": [0],
                    "sourceFindingIds": ["A", "B"],
                    "findingPath": merge_ab
                },
                {
                    "decision": "keep-separate",
                    "clusterIndices": [0],
                    "reason": "Keep the cluster independent."
                }
            ]),
            "clusterIndex 0 is claimed more than once",
        ),
    ] {
        if name == "overlapping-source" {
            fs::write(root.join("merge-ac.json"), fs::read(&merge_ab).unwrap()).unwrap();
        }
        fs::write(
            &draft_path,
            serde_json::to_vec(&json!({ "outcomes": outcomes })).unwrap(),
        )
        .unwrap();
        let plan = root.join(format!("{name}-plan.json"));
        workflow_plan::initialize(workflow_plan::PlanKind::MergePlan, &plan, &clock).unwrap();
        let error = findings::ingest_adjudicator_drafts(
            &candidates,
            &plan,
            &root.join(format!("{name}-pending.json")),
            std::slice::from_ref(&draft_path),
            false,
            &clock,
        )
        .unwrap_err();
        assert!(
            format!("{error:?}").contains(diagnostic),
            "{name}: {error:?}"
        );
    }
}
