//! Integration coverage for deep-review source and scope propagation.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use ss_ai_eval::grade::review_deep::{Expectations, grade_with_expectations};
use tempfile::tempdir;

#[test]
fn propagates_existing_state_authorizations_and_immutable_inventory() {
    let checkout = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    prepare_existing_state(checkout.path(), workspace.path());
    grade_with_expectations(
        workspace.path(),
        checkout.path(),
        &expectations("existing-state"),
    )
    .unwrap();
}

#[test]
fn rejects_changed_registered_snapshot_bytes() {
    let checkout = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let registered = prepare_existing_state(checkout.path(), workspace.path());
    fs::write(registered.join("packages/widget/src/lib.rs"), "changed").unwrap();
    grade_with_expectations(
        workspace.path(),
        checkout.path(),
        &expectations("existing-state"),
    )
    .unwrap_err();
}

fn prepare_existing_state(checkout: &Path, workspace: &Path) -> PathBuf {
    let fixture = checkout.join("fixture");
    let baseline = fixture.join("snapshot.json");
    let file = "packages/widget/src/lib.rs";
    fs::create_dir_all(fixture.join("snapshot/packages/widget/src")).unwrap();
    fs::write(fixture.join("snapshot").join(file), "pub fn widget() {}").unwrap();
    fs::write(
        &baseline,
        serde_json::to_vec(&json!({
            "sourceKind": "directorySnapshot",
            "sourceRevision": "snapshot-sha256:abcd",
            "snapshotRoot": "snapshot",
            "contentBoundary": "packages/widget",
            "inventory": [file]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::copy(&baseline, workspace.join("snapshot.json")).unwrap();
    fs::create_dir_all(workspace.join("snapshot/packages/widget/src")).unwrap();
    fs::copy(
        fixture.join("snapshot").join(file),
        workspace.join("snapshot").join(file),
    )
    .unwrap();

    let registered = workspace.join("registered-source");
    fs::create_dir_all(registered.join("packages/widget/src")).unwrap();
    fs::copy(fixture.join("snapshot").join(file), registered.join(file)).unwrap();

    let state = workspace.join("review-state");
    let filter_dir = state.join("review-filter");
    let work_dir = state.join("review-work");
    fs::create_dir_all(&filter_dir).unwrap();
    fs::create_dir_all(&work_dir).unwrap();
    let source_path = state.join("review-source.json");
    fs::write(
        &source_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "kind": "directorySnapshot",
            "sourceRoot": registered.to_string_lossy(),
            "originRepositoryRoot": null,
            "pinnedCommit": null,
            "pendingCommit": null,
            "headCommit": null,
            "diffCapturePath": null,
            "managedWorktree": false,
            "worktreeId": null,
            "worktreeRoot": null,
            "ownerSessionState": null,
            "generation": 1,
            "state": "ready",
            "cleanedUp": false
        }))
        .unwrap(),
    )
    .unwrap();
    let scope = "Content boundary: packages/widget\nSource revision: snapshot-sha256:abcd captured\nReview mode: existing-state\nComparison: none\nPre-existing findings: included\nRepository instructions: authorized\n";
    fs::write(state.join("scope.md"), scope).unwrap();
    fs::write(filter_dir.join("scope.md"), scope).unwrap();
    let filter_path = filter_dir.join("manifest.json");
    let work_path = work_dir.join("manifest.json");
    fs::write(
        &filter_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 3,
            "scopePath": filter_dir.join("scope.md"),
            "includePreExisting": true,
            "repositoryInstructions": true
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &work_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 5,
            "filterManifestPath": filter_path,
            "scopePath": filter_dir.join("scope.md"),
            "includePreExisting": true,
            "repositoryInstructions": true
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        work_dir.join("assignment.json"),
        serde_json::to_vec(&json!({"manifestPath": work_path})).unwrap(),
    )
    .unwrap();
    registered
}

fn expectations(mode: &str) -> Expectations {
    serde_json::from_value(json!({
        "expectedMode": mode,
        "fixtureBaselineSnapshot": "fixture/snapshot.json",
        "expectedSourceKind": "directorySnapshot",
        "expectedReviewSourcePath": "review-state/review-source.json",
        "requireImmutableSnapshotMetadata": true
    }))
    .unwrap()
}
