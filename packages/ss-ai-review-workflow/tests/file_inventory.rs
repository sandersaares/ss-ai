//! Integration coverage for deterministic file inventory publication.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use ss_ai_git::{GitFileChangeStatus, diff_name_status_with_sizes, is_partial_clone};
use ss_ai_review_workflow::file_inventory::{
    BuildFileInventoryOptions, GroupFileInventoryOptions, InventoryBuildMode, build_file_inventory,
    group_file_inventory,
};
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_runtime::{NativeProcess, SystemClock};
use tempfile::Builder;

fn git(repository: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn git_name_status_reports_endpoint_sizes_and_rename() {
    let directory = Builder::new().prefix("inventory-git-").tempdir().unwrap();
    git(directory.path(), &["init"]);
    git(
        directory.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(directory.path(), &["config", "user.name", "Test"]);
    fs::write(directory.path().join("deleted file.txt"), b"12345").unwrap();
    fs::write(directory.path().join("old name.txt"), b"old").unwrap();
    git(directory.path(), &["add", "."]);
    git(directory.path(), &["commit", "-m", "base"]);
    let base = git(directory.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_owned();

    fs::remove_file(directory.path().join("deleted file.txt")).unwrap();
    fs::rename(
        directory.path().join("old name.txt"),
        directory.path().join("new name.txt"),
    )
    .unwrap();
    fs::write(directory.path().join("added.txt"), b"added").unwrap();
    git(directory.path(), &["add", "-A"]);
    git(directory.path(), &["commit", "-m", "head"]);
    let head = git(directory.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_owned();

    let entries = diff_name_status_with_sizes(
        &NativeProcess::new(directory.path()),
        directory.path(),
        &base,
        &head,
        &[Path::new(".").to_path_buf()],
    )
    .unwrap();
    let deleted = entries
        .iter()
        .find(|entry| entry.path == "deleted file.txt")
        .unwrap();
    assert_eq!(deleted.status, GitFileChangeStatus::Deleted);
    assert_eq!(deleted.pre_size_bytes, Some(5));
    let renamed = entries
        .iter()
        .find(|entry| entry.status == GitFileChangeStatus::Renamed)
        .unwrap();
    assert_eq!(renamed.old_path.as_deref(), Some("old name.txt"));
    assert_eq!(renamed.post_size_bytes, Some(3));
}

#[test]
fn partial_clone_detection_uses_promisor_configuration() {
    let directory = Builder::new().prefix("partial-clone-").tempdir().unwrap();
    git(directory.path(), &["init"]);
    let process = NativeProcess::new(directory.path());
    assert!(!is_partial_clone(&process, directory.path()).unwrap());
    git(
        directory.path(),
        &["config", "remote.origin.promisor", "true"],
    );
    assert!(is_partial_clone(&process, directory.path()).unwrap());
}

#[test]
fn existing_state_inventory_skips_git_and_rejects_replacement() {
    let directory = Builder::new().prefix("inventory-state-").tempdir().unwrap();
    let source = directory.path().join("source");
    let session = directory.path().join("session");
    fs::create_dir_all(source.join(".git")).unwrap();
    fs::create_dir_all(&session).unwrap();
    fs::write(source.join(".git/config"), b"ignored").unwrap();
    fs::write(source.join("alpha.txt"), b"alpha").unwrap();
    let clock = SystemClock::default();
    prepare_source(
        &PrepareSourceOptions {
            session_state: &session,
            worktree_root_override: None,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(&source),
            pinned_commit: None,
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(directory.path()),
        &clock,
    )
    .unwrap();
    let output = session.join("file-inventory.json");
    let options = BuildFileInventoryOptions {
        session_state: &session,
        mode: InventoryBuildMode::ExistingState,
        base_commit: None,
        head_commit: None,
        include_paths: &[],
        output_path: &output,
        expected_commit: None,
        expected_generation: None,
        replace: false,
    };
    build_file_inventory(&options, &NativeProcess::new(directory.path()), &clock).unwrap();
    let records: Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
    assert_eq!(records.as_array().unwrap().len(), 1);
    _ = build_file_inventory(&options, &NativeProcess::new(directory.path()), &clock).unwrap_err();
}

#[test]
fn working_tree_snapshot_supports_only_existing_state_inventory() {
    let directory = Builder::new()
        .prefix("inventory-working-tree-")
        .tempdir()
        .unwrap();
    let source = directory.path().join("source");
    let origin = directory.path().join("origin");
    let session = directory.path().join("session");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(&session).unwrap();
    fs::write(source.join("captured.txt"), b"captured").unwrap();
    let commit = "a".repeat(40);
    let clock = SystemClock::default();
    let process = NativeProcess::new(directory.path());
    prepare_source(
        &PrepareSourceOptions {
            session_state: &session,
            worktree_root_override: None,
            kind: SourceCheckoutKind::WorkingTreeSnapshot,
            origin_repository_root: Some(&origin),
            source_root: Some(&source),
            pinned_commit: None,
            base_commit: None,
            head_commit: Some(&commit),
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &process,
        &clock,
    )
    .unwrap();
    let change_output = session.join("change-inventory.json");
    let error = build_file_inventory(
        &BuildFileInventoryOptions {
            session_state: &session,
            mode: InventoryBuildMode::Change,
            base_commit: Some(&commit),
            head_commit: Some(&commit),
            include_paths: &[],
            output_path: &change_output,
            expected_commit: None,
            expected_generation: None,
            replace: false,
        },
        &process,
        &clock,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("set-review-input --kind inventory")
    );
    assert!(!change_output.exists());

    let existing_output = session.join("existing-inventory.json");
    build_file_inventory(
        &BuildFileInventoryOptions {
            session_state: &session,
            mode: InventoryBuildMode::ExistingState,
            base_commit: None,
            head_commit: None,
            include_paths: &[],
            output_path: &existing_output,
            expected_commit: None,
            expected_generation: None,
            replace: false,
        },
        &process,
        &clock,
    )
    .unwrap();
    let records: Value = serde_json::from_slice(&fs::read(existing_output).unwrap()).unwrap();
    assert_eq!(records.as_array().unwrap().len(), 1);
}

#[test]
fn grouping_preserves_oversized_singletons_and_coverage() {
    let directory = Builder::new().prefix("inventory-group-").tempdir().unwrap();
    let inventory = directory.path().join("file-inventory.json");
    let output = directory.path().join("file-inventory-grouped.json");
    let source = directory.path().join("source");
    fs::create_dir_all(source.join("large")).unwrap();
    fs::write(source.join("large/huge.bin"), vec![0; 100_001]).unwrap();
    fs::write(source.join("small.txt"), b"x").unwrap();
    let records = serde_json::json!([
        {"path": source.join("large/huge.bin"), "sizeBytes": 100001, "change": "modified"},
        {"path": source.join("small.txt"), "sizeBytes": 1, "change": "modified"}
    ]);
    fs::write(&inventory, serde_json::to_vec(&records).unwrap()).unwrap();
    group_file_inventory(
        &GroupFileInventoryOptions {
            inventory_path: &inventory,
            output_path: &output,
            max_files: 20,
            max_bytes: 100_000,
            replace: false,
        },
        &SystemClock::default(),
    )
    .unwrap();
    let groups: Value = serde_json::from_slice(&fs::read(output).unwrap()).unwrap();
    assert_eq!(groups.as_array().unwrap().len(), 2);
    assert!(groups.as_array().unwrap().iter().any(|group| {
        let files = group["files"].as_array().unwrap();
        files.len() == 1
            && files.first().and_then(|file| file["sizeBytes"].as_u64()) == Some(100_001)
    }));
}
