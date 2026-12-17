//! Exercises source-checkout commands through the native CLI boundary.
#![allow(
    clippy::assertions_on_result_states,
    clippy::indexing_slicing,
    reason = "CLI success and failure are the behavior under test"
)]

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::Builder;

fn run(arguments: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .arg("workflow")
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Runs one CLI operation with repository selectors inherited from another checkout.
fn run_with_git_overrides(arguments: &[&str], repository: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .arg("workflow")
        .args(arguments)
        .env("GIT_DIR", repository.join(".git"))
        .env("GIT_WORK_TREE", repository)
        .env("GIT_INDEX_FILE", repository.join(".git/index"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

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
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
#[cfg_attr(miri, ignore = "requires native CLI and Git subprocesses")]
fn prepare_verify_and_cleanup_source_emit_the_durable_record() {
    let root = Builder::new()
        .prefix("ss-ai-source-cli-")
        .tempdir()
        .unwrap();
    let origin = root.path().join("origin");
    let session = root.path().join("session");
    let worktree_root = root.path().join("worktrees");
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(&session).unwrap();
    git(&origin, &["init", "--quiet"]);
    git(&origin, &["config", "user.email", "tests@example.invalid"]);
    git(&origin, &["config", "user.name", "Tests"]);
    fs::write(origin.join("source.rs"), "fn main() {}\n").unwrap();
    git(&origin, &["add", "source.rs"]);
    git(&origin, &["commit", "--quiet", "-m", "fixture"]);
    let commit = git(&origin, &["rev-parse", "HEAD"]);
    let origin_text = origin.to_string_lossy();
    let session_text = session.to_string_lossy();
    let worktree_root_text = worktree_root.to_string_lossy();

    let prepared = run(&[
        "prepare-source",
        "--session-state",
        &session_text,
        "--worktree-root",
        &worktree_root_text,
        "--kind",
        "pinnedCommit",
        "--origin-repository-root",
        &origin_text,
        "--commit",
        &commit,
    ]);
    assert_eq!(prepared["schemaVersion"], 2);
    assert_eq!(prepared["kind"], "pinnedCommit");
    assert_eq!(prepared["pinnedCommit"], commit);
    assert_eq!(prepared["generation"], 1);
    assert_eq!(prepared["state"], "ready");

    let verified = run(&[
        "verify-source",
        "--session-state",
        &session_text,
        "--expected-commit",
        &commit,
        "--expected-generation",
        "1",
    ]);
    assert_eq!(verified, prepared);

    let cleaned = run(&["cleanup-source", "--session-state", &session_text]);
    assert_eq!(cleaned["state"], "cleaned");
    assert_eq!(cleaned["cleanedUp"], true);
    assert!(worktree_root.exists());
    assert!(
        prepared["sourceRoot"]
            .as_str()
            .unwrap()
            .starts_with(fs::canonicalize(&worktree_root).unwrap().to_str().unwrap())
    );
    assert!(!session.join("source-worktree").exists());
}

#[test]
#[cfg_attr(miri, ignore = "requires native CLI and Git subprocesses")]
fn source_commands_ignore_inherited_repository_and_index_overrides() {
    let root = Builder::new()
        .prefix("ss-ai-source-cli-overrides-")
        .tempdir()
        .unwrap();
    let origin = root.path().join("origin");
    let override_repository = root.path().join("override");
    let session = root.path().join("session");
    let worktree_root = root.path().join("worktrees");
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(&override_repository).unwrap();
    fs::create_dir_all(&session).unwrap();

    for (repository, source, message) in [
        (&origin, "fn target() {}\n", "target"),
        (
            &override_repository,
            "fn unrelated() {}\n",
            "unrelated checkout",
        ),
    ] {
        git(repository, &["init", "--quiet"]);
        git(
            repository,
            &["config", "user.email", "tests@example.invalid"],
        );
        git(repository, &["config", "user.name", "Tests"]);
        fs::write(repository.join("source.rs"), source).unwrap();
        git(repository, &["add", "source.rs"]);
        git(repository, &["commit", "--quiet", "-m", message]);
    }

    let commit = git(&origin, &["rev-parse", "HEAD"]);
    let override_commit = git(&override_repository, &["rev-parse", "HEAD"]);
    assert_ne!(commit, override_commit);
    let origin_text = origin.to_string_lossy();
    let session_text = session.to_string_lossy();
    let worktree_root_text = worktree_root.to_string_lossy();
    let prepared = run_with_git_overrides(
        &[
            "prepare-source",
            "--session-state",
            &session_text,
            "--worktree-root",
            &worktree_root_text,
            "--kind",
            "pinnedCommit",
            "--origin-repository-root",
            &origin_text,
            "--commit",
            &commit,
        ],
        &override_repository,
    );
    assert_eq!(prepared["pinnedCommit"], commit);

    let verified = run_with_git_overrides(
        &[
            "verify-source",
            "--session-state",
            &session_text,
            "--expected-commit",
            &commit,
        ],
        &override_repository,
    );
    assert_eq!(verified, prepared);
}
