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

    let prepared = run(&[
        "prepare-source",
        "--session-state",
        &session_text,
        "--kind",
        "pinnedCommit",
        "--origin-repository-root",
        &origin_text,
        "--commit",
        &commit,
    ]);
    assert_eq!(prepared["schemaVersion"], 1);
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
    assert!(!session.join("source-worktree").exists());
}
