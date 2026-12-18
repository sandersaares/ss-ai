//! End-to-end checks for post-anchor commit history emitted by real Git.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ss_ai_git::post_anchor_commit_paths;
use ss_ai_runtime::NativeProcess;

/// Owns an OS-temp fixture directory until the process test completes.
struct Repository {
    path: PathBuf,
}

impl Repository {
    /// Creates a uniquely named fixture outside the read-only checkout.
    #[expect(
        clippy::create_dir,
        reason = "creating one new directory distinguishes a unique fixture from a prior collision"
    )]
    fn new() -> Self {
        for sequence in 0..1000 {
            let path = std::env::temp_dir().join(format!(
                "ss-ai-git-post-anchor-{}-{sequence}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("could not create test repository: {error}"),
            }
        }
        panic!("could not allocate a unique test repository");
    }
}

impl Drop for Repository {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).unwrap();
    }
}

/// Runs one deterministic Git fixture operation and returns its trimmed output.
fn git(repository: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repository)
        .args(arguments)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn merge_commit_is_reported_once_with_changes_from_both_parents() {
    let repository = Repository::new();
    let root = &repository.path;
    git(root, &["init", "--quiet", "--initial-branch=main"]);
    fs::write(root.join("base.txt"), "base\n").unwrap();
    git(root, &["add", "base.txt"]);
    git(root, &["commit", "--quiet", "-m", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);

    git(root, &["checkout", "--quiet", "-b", "right"]);
    fs::write(root.join("right.txt"), "right\n").unwrap();
    git(root, &["add", "right.txt"]);
    git(root, &["commit", "--quiet", "-m", "right"]);

    git(root, &["checkout", "--quiet", "-b", "left", &base]);
    fs::write(root.join("left.txt"), "left\n").unwrap();
    git(root, &["add", "left.txt"]);
    git(root, &["commit", "--quiet", "-m", "left"]);

    git(
        root,
        &["merge", "--quiet", "--no-ff", "right", "-m", "merge"],
    );
    let merge = git(root, &["rev-parse", "HEAD"]);
    let commits = post_anchor_commit_paths(&NativeProcess::new(root), root, &base, &merge).unwrap();
    let merge_commit = commits
        .iter()
        .filter(|commit| commit.commit_id == merge)
        .collect::<Vec<_>>();

    assert_eq!(merge_commit.len(), 1);
    let [merge_commit] = merge_commit.as_slice() else {
        panic!("the merge commit count changed after assertion");
    };
    assert_eq!(
        merge_commit.parent_commit_ids.len(),
        2,
        "the fixture merge must have two parents"
    );
    assert_eq!(merge_commit.changed_paths, ["left.txt", "right.txt"]);
}
