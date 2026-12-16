//! Exercises coordinator-owned source preparation against isolated real Git repositories.
#![allow(
    clippy::assertions_on_result_states,
    clippy::indexing_slicing,
    reason = "Failure assertions are the contract under test for invalid source states"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use ss_ai_git::worktree_remove_stale_registration;
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, ReviewSourceRecord, SourceCheckoutKind, SourceCheckoutState,
    cleanup_source, prepare_source, verify_source,
};
use ss_ai_runtime::{LockMode, NativeProcess, ResourceLock, SystemClock};
use tempfile::Builder;

/// Owns an isolated origin and session outside the worktree.
struct Fixture {
    root: tempfile::TempDir,
    origin: PathBuf,
    session: PathBuf,
    commits: Vec<String>,
    process: NativeProcess,
}

impl Fixture {
    /// Creates two commits so refresh and pinned-id tests exercise distinct objects.
    fn new() -> Self {
        let root = Builder::new()
            .prefix("ss-ai-source-checkout-")
            .tempdir()
            .unwrap();
        let origin = root.path().join("origin");
        let session = root.path().join("session");
        fs::create_dir_all(&origin).unwrap();
        fs::create_dir_all(&session).unwrap();
        git(&origin, &["init", "--quiet"]);
        git(&origin, &["config", "user.email", "tests@example.invalid"]);
        git(&origin, &["config", "user.name", "Tests"]);
        fs::write(origin.join("tracked.txt"), "one\n").unwrap();
        git(&origin, &["add", "tracked.txt"]);
        git(&origin, &["commit", "--quiet", "-m", "one"]);
        let first = git_stdout(&origin, &["rev-parse", "HEAD"]);
        fs::write(origin.join("tracked.txt"), "two\n").unwrap();
        git(&origin, &["add", "tracked.txt"]);
        git(&origin, &["commit", "--quiet", "-m", "two"]);
        let second = git_stdout(&origin, &["rev-parse", "HEAD"]);
        let process = NativeProcess::new(root.path());
        Self {
            root,
            origin,
            session,
            commits: vec![first, second],
            process,
        }
    }

    /// Builds pinned-source options while keeping all unrelated fields absent.
    fn pinned<'a>(&'a self, commit: &'a str) -> PrepareSourceOptions<'a> {
        PrepareSourceOptions {
            session_state: &self.session,
            kind: SourceCheckoutKind::PinnedCommit,
            origin_repository_root: Some(&self.origin),
            source_root: None,
            pinned_commit: Some(commit),
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        }
    }

    /// Adds an initialized submodule and returns the containing origin commit.
    fn add_submodule_commit(&mut self) -> String {
        let module = self.root.path().join("module");
        fs::create_dir_all(&module).unwrap();
        git(&module, &["init", "--quiet"]);
        git(&module, &["config", "user.email", "tests@example.invalid"]);
        git(&module, &["config", "user.name", "Tests"]);
        fs::write(module.join("module.txt"), "module\n").unwrap();
        git(&module, &["add", "module.txt"]);
        git(&module, &["commit", "--quiet", "-m", "module"]);
        let module = module.to_string_lossy().into_owned();
        git(
            &self.origin,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                &module,
                "vendor/module",
            ],
        );
        git(&self.origin, &["commit", "--quiet", "-m", "add submodule"]);
        let commit = git_stdout(&self.origin, &["rev-parse", "HEAD"]);
        self.commits.push(commit.clone());
        commit
    }

    /// Adds an ignore rule for local environment configuration.
    fn add_gitignore_commit(&mut self) -> String {
        fs::write(self.origin.join(".gitignore"), ".env\n").unwrap();
        git(&self.origin, &["add", ".gitignore"]);
        git(&self.origin, &["commit", "--quiet", "-m", "ignore env"]);
        let commit = git_stdout(&self.origin, &["rev-parse", "HEAD"]);
        self.commits.push(commit.clone());
        commit
    }

    /// Adds a commit that begins tracking the otherwise ignored environment file.
    fn add_tracked_env_commit(&mut self) -> String {
        fs::write(self.origin.join(".env"), "tracked\n").unwrap();
        git(&self.origin, &["add", "--force", ".env"]);
        git(&self.origin, &["commit", "--quiet", "-m", "track env"]);
        let commit = git_stdout(&self.origin, &["rev-parse", "HEAD"]);
        self.commits.push(commit.clone());
        commit
    }
}

fn git(repository: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .status()
        .unwrap();
    assert!(status.success(), "git {arguments:?} failed");
}

fn git_stdout(repository: &Path, arguments: &[&str]) -> String {
    String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(arguments)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned()
}

/// Runs Git against a metadata directory so tests remain independent of its reference storage format.
fn git_dir_stdout(git_dir: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git --git-dir {} {arguments:?} failed: {}",
        git_dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn pinned_source_creates_detached_clean_worktree_and_reuses_it_idempotently() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let worktree = fixture.session.join("source-worktree");
    assert_eq!(
        Path::new(&record.source_root),
        fs::canonicalize(&worktree).unwrap()
    );
    assert!(record.managed_worktree);
    assert_eq!(record.state, SourceCheckoutState::Ready);
    assert_eq!(
        git_stdout(&worktree, &["rev-parse", "HEAD"]),
        fixture.commits[0]
    );
    assert!(git_stdout(&worktree, &["status", "--porcelain"]).is_empty());
    let repeated = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    assert_eq!(repeated, record);
}

#[test]
fn uppercase_pinned_commit_is_stored_and_verified_as_lowercase() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let uppercase = fixture.commits[0].to_ascii_uppercase();

    let record = prepare_source(&fixture.pinned(&uppercase), &fixture.process, &clock).unwrap();

    assert_eq!(
        record.pinned_commit.as_deref(),
        Some(fixture.commits[0].as_str())
    );
    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap();
}

#[test]
fn verified_source_retains_the_shared_authority_lock() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let verified = verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap();
    let record_path = fixture.session.join("review-source.json");

    assert!(
        ResourceLock::try_open(&record_path, LockMode::Exclusive)
            .unwrap()
            .is_none()
    );
    drop(verified);
    assert!(
        ResourceLock::try_open(&record_path, LockMode::Exclusive)
            .unwrap()
            .is_some()
    );
}

#[test]
fn locked_stale_worktree_registration_is_refused_and_preserved() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let worktree = fixture.session.join("source-worktree");
    let registrations = fixture.origin.join(".git").join("worktrees");
    let registration = fs::read_dir(&registrations)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(registration.join("locked"), "review in progress\n").unwrap();
    fs::remove_dir_all(&worktree).unwrap();

    worktree_remove_stale_registration(
        &fixture.process,
        &fixture.origin,
        &worktree,
        &[&fixture.commits[0]],
    )
    .unwrap_err();

    assert!(registration.is_dir());
    assert!(registration.join("locked").is_file());
    assert!(registration.join("gitdir").is_file());
}

#[test]
fn reuse_existing_uses_only_a_clean_matching_origin_and_otherwise_falls_back() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut options = fixture.pinned(fixture.commits[1].as_str());
    options.reuse_existing = true;
    let reused = prepare_source(&options, &fixture.process, &clock).unwrap();
    assert!(!reused.managed_worktree);
    assert_eq!(
        Path::new(&reused.source_root),
        fs::canonicalize(&fixture.origin).unwrap()
    );

    fs::remove_file(fixture.session.join("review-source.json")).unwrap();
    git(
        &fixture.origin,
        &["checkout", "--quiet", "--detach", &fixture.commits[0]],
    );
    let mismatch = prepare_source(&options, &fixture.process, &clock).unwrap();
    assert!(mismatch.managed_worktree);

    cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();
    fs::remove_file(fixture.session.join("review-source.json")).unwrap();
    git(
        &fixture.origin,
        &["checkout", "--quiet", "--detach", &fixture.commits[1]],
    );
    fs::write(fixture.origin.join("dirty.txt"), "dirty\n").unwrap();
    let dirty = prepare_source(&options, &fixture.process, &clock).unwrap();
    assert!(dirty.managed_worktree);
}

#[test]
fn reuse_existing_allows_an_ignored_file_in_the_origin() {
    let mut fixture = Fixture::new();
    let clock = SystemClock::default();
    let ignored_at = fixture.add_gitignore_commit();
    fs::write(fixture.origin.join(".env"), "local\n").unwrap();
    let mut options = fixture.pinned(&ignored_at);
    options.reuse_existing = true;

    let record = prepare_source(&options, &fixture.process, &clock).unwrap();

    assert!(!record.managed_worktree);
    assert_eq!(
        fs::read_to_string(fixture.origin.join(".env")).unwrap(),
        "local\n"
    );
}

#[test]
fn uppercase_pinned_commit_reuses_matching_clean_origin() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let uppercase = fixture.commits[1].to_ascii_uppercase();
    let mut options = fixture.pinned(&uppercase);
    options.reuse_existing = true;

    let record = prepare_source(&options, &fixture.process, &clock).unwrap();

    assert!(!record.managed_worktree);
    assert_eq!(
        Path::new(&record.source_root),
        fs::canonicalize(&fixture.origin).unwrap()
    );
    assert_eq!(
        record.pinned_commit.as_deref(),
        Some(fixture.commits[1].as_str())
    );
}

#[test]
fn managed_preparation_rejects_gitlinks_before_publishing_state() {
    let mut fixture = Fixture::new();
    let clock = SystemClock::default();
    let submodule_commit = fixture.add_submodule_commit();
    let managed = fixture.session.join("source-worktree");

    let error =
        prepare_source(&fixture.pinned(&submodule_commit), &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("--reuse-existing"));
    assert!(!managed.exists());
    assert!(!fixture.session.join("review-source.json").exists());

    let mut reuse = fixture.pinned(&submodule_commit);
    reuse.reuse_existing = true;
    let record = prepare_source(&reuse, &fixture.process, &clock).unwrap();
    assert!(!record.managed_worktree);
    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap();
}

#[test]
fn managed_refresh_rejects_gitlinks_without_abandoning_ready_source() {
    let mut fixture = Fixture::new();
    let clock = SystemClock::default();
    let initial = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let record_path = fixture.session.join("review-source.json");
    let original = fs::read(&record_path).unwrap();
    let submodule_commit = fixture.add_submodule_commit();
    let mut refresh = fixture.pinned(&submodule_commit);
    refresh.refresh = true;

    let error = prepare_source(&refresh, &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("--reuse-existing"));
    assert_eq!(fs::read(&record_path).unwrap(), original);
    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap();

    let mut non_submodule_refresh = fixture.pinned(fixture.commits[1].as_str());
    non_submodule_refresh.refresh = true;
    let refreshed = prepare_source(&non_submodule_refresh, &fixture.process, &clock).unwrap();
    assert_eq!(
        refreshed.pinned_commit.as_deref(),
        Some(fixture.commits[1].as_str())
    );
    assert_eq!(refreshed.generation, initial.generation + 1);
}

#[test]
fn reused_origin_refresh_rejects_gitlinks_before_managed_conversion() {
    let mut fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut reused = fixture.pinned(fixture.commits[1].as_str());
    reused.reuse_existing = true;
    let initial = prepare_source(&reused, &fixture.process, &clock).unwrap();
    assert!(!initial.managed_worktree);
    let record_path = fixture.session.join("review-source.json");
    let original = fs::read(&record_path).unwrap();
    let submodule_commit = fixture.add_submodule_commit();
    git(
        &fixture.origin,
        &["submodule", "deinit", "--force", "--all"],
    );
    git(
        &fixture.origin,
        &[
            "checkout",
            "--quiet",
            "--detach",
            fixture.commits[1].as_str(),
        ],
    );
    assert!(git_stdout(&fixture.origin, &["status", "--porcelain"]).is_empty());
    let mut refresh = fixture.pinned(&submodule_commit);
    refresh.refresh = true;
    refresh.reuse_existing = true;

    let error = prepare_source(&refresh, &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("--reuse-existing"));
    assert_eq!(fs::read(&record_path).unwrap(), original);
    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap();
}

#[test]
fn verify_source_accepts_uppercase_expected_commit() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    prepare_source(
        &fixture.pinned(&fixture.commits[0]),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let uppercase = fixture.commits[0].to_ascii_uppercase();
    let record_path = fixture.session.join("review-source.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    value["pinnedCommit"] = serde_json::json!(uppercase);
    fs::write(&record_path, serde_json::to_vec(&value).unwrap()).unwrap();

    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap();
    verify_source(
        &fixture.session,
        Some(&fixture.commits[0]),
        None,
        &fixture.process,
        &clock,
    )
    .unwrap();
    let verified = verify_source(
        &fixture.session,
        Some(&uppercase),
        None,
        &fixture.process,
        &clock,
    )
    .unwrap();
    assert_eq!(
        verified.pinned_commit.as_deref(),
        Some(fixture.commits[0].as_str())
    );
}

#[test]
fn verify_source_normalizes_uppercase_snapshot_head_commit() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let source = fixture.root.path().join("snapshot");
    fs::create_dir_all(&source).unwrap();
    prepare_source(
        &PrepareSourceOptions {
            session_state: &fixture.session,
            kind: SourceCheckoutKind::WorkingTreeSnapshot,
            origin_repository_root: Some(&fixture.origin),
            source_root: Some(&source),
            pinned_commit: None,
            head_commit: Some(fixture.commits[0].as_str()),
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &fixture.process,
        &clock,
    )
    .unwrap();
    let record_path = fixture.session.join("review-source.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    value["headCommit"] = serde_json::json!(fixture.commits[0].to_ascii_uppercase());
    fs::write(&record_path, serde_json::to_vec(&value).unwrap()).unwrap();

    let verified = verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap();

    assert_eq!(
        verified.head_commit.as_deref(),
        Some(fixture.commits[0].as_str())
    );
}

#[test]
fn cleanup_removes_managed_checkout_with_uninitialized_submodule() {
    let mut fixture = Fixture::new();
    let clock = SystemClock::default();
    let submodule_commit = fixture.add_submodule_commit();
    let mut record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let worktree = Path::new(&record.source_root);
    git(
        worktree,
        &["checkout", "--quiet", "--detach", &submodule_commit],
    );
    record.pinned_commit = Some(submodule_commit);
    fs::write(
        fixture.session.join("review-source.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    assert!(!worktree.join("vendor").join("module").join(".git").exists());

    let cleaned = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();

    assert_eq!(cleaned.state, SourceCheckoutState::Cleaned);
    assert!(!worktree.exists());
}

#[test]
fn cleanup_rejects_unexpected_clean_head_and_preserves_worktree() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let worktree = Path::new(&record.source_root);
    fs::write(worktree.join("local.txt"), "local\n").unwrap();
    git(worktree, &["add", "local.txt"]);
    git(worktree, &["commit", "--quiet", "-m", "local"]);
    let unexpected_head = git_stdout(worktree, &["rev-parse", "HEAD"]);
    let record_path = fixture.session.join("review-source.json");
    let original = fs::read(&record_path).unwrap();

    let error = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("HEAD"));
    assert_eq!(fs::read(record_path).unwrap(), original);
    assert!(worktree.exists());
    assert_eq!(
        git_stdout(worktree, &["rev-parse", "HEAD"]),
        unexpected_head
    );
}

#[test]
fn cleanup_rejects_ignored_file_and_preserves_managed_worktree() {
    let mut fixture = Fixture::new();
    let clock = SystemClock::default();
    let ignored_at = fixture.add_gitignore_commit();
    let record = prepare_source(&fixture.pinned(&ignored_at), &fixture.process, &clock).unwrap();
    let worktree = Path::new(&record.source_root);
    let env = worktree.join(".env");
    fs::write(&env, "local\n").unwrap();

    let error = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("dirty"));
    assert!(worktree.exists());
    assert_eq!(fs::read_to_string(env).unwrap(), "local\n");
}

#[test]
fn cleanup_rejects_unauthorized_stale_worktree_head_and_preserves_registration() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let worktree = Path::new(&record.source_root);
    fs::write(worktree.join("local.txt"), "local\n").unwrap();
    git(worktree, &["add", "local.txt"]);
    git(worktree, &["commit", "--quiet", "-m", "unexpected local"]);
    let unexpected_head = git_stdout(worktree, &["rev-parse", "HEAD"]);
    let registration = fs::read_dir(fixture.origin.join(".git/worktrees"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::remove_dir_all(worktree).unwrap();

    let error = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("not authorized"));
    assert!(registration.is_dir());
    assert!(registration.join("gitdir").is_file());
    assert!(registration.join("HEAD").is_file());
    assert_eq!(
        git_dir_stdout(
            &registration,
            &["reflog", "show", "-n", "1", "--format=%H", "HEAD"],
        ),
        unexpected_head
    );
}

#[test]
fn cleanup_rejects_non_detached_stale_worktree_and_preserves_registration() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let worktree = Path::new(&record.source_root);
    git(
        worktree,
        &["checkout", "--quiet", "-b", "stale-source-branch"],
    );
    let registration = fs::read_dir(fixture.origin.join(".git/worktrees"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::remove_dir_all(worktree).unwrap();

    let error = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("not detached"));
    assert!(registration.is_dir());
    assert!(registration.join("gitdir").is_file());
    assert!(registration.join("HEAD").is_file());
    assert_eq!(
        git_dir_stdout(
            &registration,
            &["reflog", "show", "-n", "1", "--format=%H", "HEAD"],
        ),
        fixture.commits[0]
    );
}

#[test]
fn preparing_recovery_rejects_stale_head_that_differs_from_announced_commit() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let worktree = Path::new(&record.source_root);
    git(
        worktree,
        &["checkout", "--quiet", "--detach", &fixture.commits[1]],
    );
    let registration = fs::read_dir(fixture.origin.join(".git/worktrees"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::remove_dir_all(worktree).unwrap();
    record.state = SourceCheckoutState::Preparing;
    fs::write(
        fixture.session.join("review-source.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let error = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("not authorized"));
    assert!(registration.is_dir());
    assert!(registration.join("gitdir").is_file());
    assert!(registration.join("HEAD").is_file());
    assert_eq!(
        git_dir_stdout(
            &registration,
            &["reflog", "show", "-n", "1", "--format=%H", "HEAD"],
        ),
        fixture.commits[1]
    );
}

#[test]
fn verify_rejects_missing_identity_dirty_checkout_and_cleanup() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap_err();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let source = Path::new(&record.source_root);
    verify_source(
        &fixture.session,
        Some(fixture.commits[1].as_str()),
        None,
        &fixture.process,
        &clock,
    )
    .unwrap_err();
    verify_source(
        &fixture.session,
        None,
        Some(record.generation + 1),
        &fixture.process,
        &clock,
    )
    .unwrap_err();
    git(
        source,
        &["checkout", "--quiet", "--detach", &fixture.commits[1]],
    );
    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap_err();
    git(
        source,
        &["checkout", "--quiet", "--detach", &fixture.commits[0]],
    );
    fs::write(source.join("dirty.txt"), "dirty\n").unwrap();
    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap_err();
    fs::remove_file(source.join("dirty.txt")).unwrap();
    cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();
    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap_err();
    cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();
}

#[test]
fn refresh_updates_managed_checkout_and_rejects_dirty_worktree() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let initial = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let mut refresh = fixture.pinned(fixture.commits[1].as_str());
    refresh.refresh = true;
    let refreshed = prepare_source(&refresh, &fixture.process, &clock).unwrap();
    assert_eq!(refreshed.generation, initial.generation + 1);
    assert_eq!(
        refreshed.pinned_commit.as_deref(),
        Some(fixture.commits[1].as_str())
    );
    assert_eq!(
        Path::new(&refreshed.source_root),
        Path::new(&initial.source_root)
    );
    fs::write(
        Path::new(&refreshed.source_root).join("dirty.txt"),
        "dirty\n",
    )
    .unwrap();
    let mut dirty_refresh = fixture.pinned(fixture.commits[0].as_str());
    dirty_refresh.refresh = true;
    let error = prepare_source(&dirty_refresh, &fixture.process, &clock).unwrap_err();
    assert!(error.to_string().contains("dirty"));
}

#[test]
fn refresh_rejects_ignored_file_before_switching_to_tracked_file() {
    let mut fixture = Fixture::new();
    let clock = SystemClock::default();
    let ignored_at = fixture.add_gitignore_commit();
    let tracked_env_at = fixture.add_tracked_env_commit();
    let record = prepare_source(&fixture.pinned(&ignored_at), &fixture.process, &clock).unwrap();
    let worktree = Path::new(&record.source_root);
    let env = worktree.join(".env");
    fs::write(&env, "local\n").unwrap();
    let mut refresh = fixture.pinned(&tracked_env_at);
    refresh.refresh = true;

    let error = prepare_source(&refresh, &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("dirty"));
    assert_eq!(git_stdout(worktree, &["rev-parse", "HEAD"]), ignored_at);
    assert_eq!(fs::read_to_string(env).unwrap(), "local\n");
}

#[test]
fn refresh_rejects_unexpected_clean_third_commit_without_switching_head() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let worktree = Path::new(&record.source_root);
    fs::write(worktree.join("local.txt"), "local\n").unwrap();
    git(worktree, &["add", "local.txt"]);
    git(worktree, &["commit", "--quiet", "-m", "local"]);
    let unexpected_head = git_stdout(worktree, &["rev-parse", "HEAD"]);
    let mut refresh = fixture.pinned(fixture.commits[1].as_str());
    refresh.refresh = true;

    let error = prepare_source(&refresh, &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("HEAD"));
    assert_eq!(
        git_stdout(worktree, &["rev-parse", "HEAD"]),
        unexpected_head
    );
}

#[test]
fn crash_recovery_and_ambiguous_directory_keep_user_files() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    record.state = SourceCheckoutState::Refreshing;
    record.pending_commit = Some(fixture.commits[1].clone());
    fs::write(
        fixture.session.join("review-source.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let mut refresh = fixture.pinned(fixture.commits[1].as_str());
    refresh.refresh = true;
    let refreshed = prepare_source(&refresh, &fixture.process, &clock).unwrap();
    assert_eq!(refreshed.state, SourceCheckoutState::Ready);
    assert_eq!(refreshed.generation, 2);

    cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();
    fs::remove_file(fixture.session.join("review-source.json")).unwrap();
    let ambiguous = fixture.session.join("source-worktree");
    fs::create_dir_all(&ambiguous).unwrap();
    let sentinel = ambiguous.join("user-owned.txt");
    fs::write(&sentinel, "keep\n").unwrap();
    prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap_err();
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "keep\n");
}

#[test]
fn incompatible_schema_is_rejected_without_changing_stored_bytes() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let path = fixture.session.join("review-source.json");
    let bytes = br#"{"schemaVersion":999}"#.to_vec();
    fs::write(&path, &bytes).unwrap();
    prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap_err();
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn cleanup_prunes_registration_when_the_managed_directory_is_already_gone() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    fs::remove_dir_all(Path::new(&record.source_root)).unwrap();
    let cleaned = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();
    assert_eq!(cleaned.state, SourceCheckoutState::Cleaned);
    assert!(cleaned.cleaned_up);
    assert!(
        !git_stdout(&fixture.origin, &["worktree", "list", "--porcelain"])
            .contains("source-worktree")
    );
}

#[test]
fn snapshot_modes_skip_git_head_checks_and_cleanup_preserves_user_files() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let source = fixture.root.path().join("snapshot");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("user-owned.txt"), "keep\n").unwrap();
    let diff = fixture.root.path().join("captured.diff");
    fs::write(&diff, "diff\n").unwrap();
    let working = prepare_source(
        &PrepareSourceOptions {
            session_state: &fixture.session,
            kind: SourceCheckoutKind::WorkingTreeSnapshot,
            origin_repository_root: Some(&fixture.origin),
            source_root: Some(&source),
            pinned_commit: None,
            head_commit: Some(fixture.commits[0].as_str()),
            diff_capture_path: Some(&diff),
            reuse_existing: false,
            refresh: false,
        },
        &fixture.process,
        &clock,
    )
    .unwrap();
    assert!(!working.managed_worktree);
    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap();
    cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();
    assert_eq!(
        fs::read_to_string(source.join("user-owned.txt")).unwrap(),
        "keep\n"
    );
    fs::remove_file(fixture.session.join("review-source.json")).unwrap();

    let directory = prepare_source(
        &PrepareSourceOptions {
            session_state: &fixture.session,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(&source),
            pinned_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &fixture.process,
        &clock,
    )
    .unwrap();
    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap();
    cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();
    assert!(source.exists());
    assert_eq!(directory.state, SourceCheckoutState::Ready);
}

#[test]
fn malformed_preparing_record_reconciles_without_deleting_registration() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut record: Value = serde_json::from_slice(
        &fs::read(fixture.session.join("missing-review-source.json")).unwrap_or_else(|_| {
            let record = prepare_source(
                &fixture.pinned(fixture.commits[0].as_str()),
                &fixture.process,
                &clock,
            )
            .unwrap();
            serde_json::to_vec(&record).unwrap()
        }),
    )
    .unwrap();
    record["state"] = serde_json::json!("preparing");
    fs::write(
        fixture.session.join("review-source.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let recovered = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    assert_eq!(recovered.state, SourceCheckoutState::Ready);
}

#[test]
fn preparing_recovery_rejects_differing_clean_head_without_switching_it() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let worktree = Path::new(&record.source_root);
    fs::write(worktree.join("local.txt"), "local\n").unwrap();
    git(worktree, &["add", "local.txt"]);
    git(worktree, &["commit", "--quiet", "-m", "local"]);
    let unexpected_head = git_stdout(worktree, &["rev-parse", "HEAD"]);
    record.pinned_commit = Some(fixture.commits[1].clone());
    record.state = SourceCheckoutState::Preparing;
    fs::write(
        fixture.session.join("review-source.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let error = prepare_source(
        &fixture.pinned(fixture.commits[1].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("HEAD"));
    assert_eq!(
        git_stdout(worktree, &["rev-parse", "HEAD"]),
        unexpected_head
    );
}

#[test]
fn initial_preparation_rejects_an_existing_registered_worktree_without_recovery_record() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let worktree = fixture.session.join("source-worktree");
    git(
        &fixture.origin,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            worktree.to_str().unwrap(),
            fixture.commits[0].as_str(),
        ],
    );

    prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap_err();

    assert!(worktree.exists());
    assert!(
        git_stdout(&fixture.origin, &["worktree", "list", "--porcelain"])
            .contains("source-worktree")
    );
}

#[test]
fn cleanup_retires_interrupted_managed_preparation_and_refresh() {
    for state in [
        SourceCheckoutState::Preparing,
        SourceCheckoutState::Refreshing,
    ] {
        let fixture = Fixture::new();
        let clock = SystemClock::default();
        let mut record = prepare_source(
            &fixture.pinned(fixture.commits[0].as_str()),
            &fixture.process,
            &clock,
        )
        .unwrap();
        record.state = state;
        record.pending_commit =
            (state == SourceCheckoutState::Refreshing).then(|| fixture.commits[1].clone());
        fs::write(
            fixture.session.join("review-source.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();

        let cleaned = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();

        assert_eq!(cleaned.state, SourceCheckoutState::Cleaned);
        assert!(cleaned.cleaned_up);
        assert!(cleaned.pending_commit.is_none());
        assert!(!Path::new(&record.source_root).exists());
    }
}

#[test]
fn cleanup_retry_preserves_pending_refresh_commit() {
    for state in [
        SourceCheckoutState::Refreshing,
        SourceCheckoutState::Cleaning,
    ] {
        let fixture = Fixture::new();
        let clock = SystemClock::default();
        let mut record = prepare_source(
            &fixture.pinned(fixture.commits[0].as_str()),
            &fixture.process,
            &clock,
        )
        .unwrap();
        let worktree = Path::new(&record.source_root);
        git(
            worktree,
            &[
                "checkout",
                "--quiet",
                "--detach",
                fixture.commits[1].as_str(),
            ],
        );
        record.state = state;
        record.pending_commit = Some(fixture.commits[1].clone());
        let record_path = fixture.session.join("review-source.json");
        fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        let dirty = worktree.join("dirty.txt");
        fs::write(&dirty, "dirty\n").unwrap();

        let first = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap_err();

        assert!(first.to_string().contains("dirty"));
        let interrupted: ReviewSourceRecord =
            serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
        assert_eq!(interrupted.state, SourceCheckoutState::Cleaning);
        assert_eq!(
            interrupted.pending_commit.as_deref(),
            Some(fixture.commits[1].as_str())
        );

        fs::remove_file(dirty).unwrap();
        let cleaned = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();
        assert_eq!(cleaned.state, SourceCheckoutState::Cleaned);
        assert!(cleaned.cleaned_up);
        assert!(cleaned.pending_commit.is_none());
        assert!(!worktree.exists());
    }
}

#[test]
fn interrupted_reused_origin_conversion_recovers_during_refresh_and_cleanup() {
    for recover_with_cleanup in [false, true] {
        let fixture = Fixture::new();
        let clock = SystemClock::default();
        let mut reused_options = fixture.pinned(fixture.commits[1].as_str());
        reused_options.reuse_existing = true;
        let mut record = prepare_source(&reused_options, &fixture.process, &clock).unwrap();
        assert!(!record.managed_worktree);

        let managed = fixture.session.join("source-worktree");
        let canonical_managed = fs::canonicalize(&fixture.session)
            .unwrap()
            .join("source-worktree");
        // Removing the directory after Git registers it reproduces interruption
        // after worktree_add has published only administrative state.
        git(
            &fixture.origin,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                managed.to_str().unwrap(),
                fixture.commits[0].as_str(),
            ],
        );
        fs::remove_dir_all(&managed).unwrap();
        record.source_root = canonical_managed.to_string_lossy().into_owned();
        record.managed_worktree = true;
        record.state = SourceCheckoutState::Refreshing;
        record.pending_commit = Some(fixture.commits[0].clone());
        fs::write(
            fixture.session.join("review-source.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();

        if recover_with_cleanup {
            let cleaned = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();
            assert_eq!(cleaned.state, SourceCheckoutState::Cleaned);
            assert!(cleaned.cleaned_up);
            assert!(cleaned.pending_commit.is_none());
            assert!(!managed.exists());
        } else {
            let mut refresh = fixture.pinned(fixture.commits[0].as_str());
            refresh.refresh = true;
            let refreshed = prepare_source(&refresh, &fixture.process, &clock).unwrap();
            assert!(refreshed.managed_worktree);
            assert_eq!(refreshed.state, SourceCheckoutState::Ready);
            assert_eq!(
                refreshed.pinned_commit.as_deref(),
                Some(fixture.commits[0].as_str())
            );
            assert_eq!(
                git_stdout(&managed, &["rev-parse", "HEAD"]),
                fixture.commits[0]
            );
        }

        assert_eq!(
            git_stdout(&fixture.origin, &["rev-parse", "HEAD"]),
            fixture.commits[1]
        );
        assert!(
            !git_stdout(&fixture.origin, &["worktree", "list", "--porcelain"]).contains("prunable")
        );
    }
}

#[test]
fn malformed_managed_path_cannot_refresh_or_remove_another_checkout() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    record.source_root = fs::canonicalize(&fixture.origin)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let record_path = fixture.session.join("review-source.json");
    let malformed = serde_json::to_vec(&record).unwrap();
    fs::write(&record_path, &malformed).unwrap();
    let mut refresh = fixture.pinned(fixture.commits[1].as_str());
    refresh.refresh = true;

    prepare_source(&refresh, &fixture.process, &clock).unwrap_err();
    cleanup_source(&fixture.session, &fixture.process, &clock).unwrap_err();

    assert_eq!(fs::read(&record_path).unwrap(), malformed);
    assert!(fixture.origin.exists());
    assert_eq!(
        git_stdout(&fixture.origin, &["rev-parse", "HEAD"]),
        fixture.commits[1]
    );
}

#[test]
fn independent_clone_cannot_replace_a_present_managed_worktree() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let managed = fixture.session.join("source-worktree");
    let record_path = fixture.session.join("review-source.json");
    let record_before = fs::read(&record_path).unwrap();
    fs::remove_dir_all(&managed).unwrap();
    git(
        fixture.root.path(),
        &[
            "clone",
            "--quiet",
            fixture.origin.to_str().unwrap(),
            managed.to_str().unwrap(),
        ],
    );
    git(
        &managed,
        &[
            "checkout",
            "--quiet",
            "--detach",
            fixture.commits[0].as_str(),
        ],
    );
    let git_dir_before = fs::canonicalize(managed.join(".git")).unwrap();
    let worktree_contents_before = fs::read(managed.join("tracked.txt")).unwrap();

    verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap_err();
    let mut refresh = fixture.pinned(fixture.commits[1].as_str());
    refresh.refresh = true;
    prepare_source(&refresh, &fixture.process, &clock).unwrap_err();
    cleanup_source(&fixture.session, &fixture.process, &clock).unwrap_err();

    assert_eq!(fs::read(record_path).unwrap(), record_before);
    assert_eq!(
        fs::canonicalize(managed.join(".git")).unwrap(),
        git_dir_before
    );
    assert_eq!(
        fs::read(managed.join("tracked.txt")).unwrap(),
        worktree_contents_before
    );
    assert_eq!(
        git_stdout(&managed, &["rev-parse", "HEAD"]),
        fixture.commits[0]
    );
}

#[test]
fn independent_clone_cannot_replace_interrupted_preparation() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let managed = fixture.session.join("source-worktree");
    record.state = SourceCheckoutState::Preparing;
    let record_path = fixture.session.join("review-source.json");
    let record_bytes = serde_json::to_vec(&record).unwrap();
    fs::write(&record_path, &record_bytes).unwrap();
    fs::remove_dir_all(&managed).unwrap();
    git(
        fixture.root.path(),
        &[
            "clone",
            "--quiet",
            fixture.origin.to_str().unwrap(),
            managed.to_str().unwrap(),
        ],
    );
    git(
        &managed,
        &[
            "checkout",
            "--quiet",
            "--detach",
            fixture.commits[0].as_str(),
        ],
    );
    let git_dir_before = fs::canonicalize(managed.join(".git")).unwrap();
    let worktree_contents_before = fs::read(managed.join("tracked.txt")).unwrap();

    prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap_err();

    assert_eq!(fs::read(record_path).unwrap(), record_bytes);
    assert_eq!(
        fs::canonicalize(managed.join(".git")).unwrap(),
        git_dir_before
    );
    assert_eq!(
        fs::read(managed.join("tracked.txt")).unwrap(),
        worktree_contents_before
    );
    assert_eq!(
        git_stdout(&managed, &["rev-parse", "HEAD"]),
        fixture.commits[0]
    );
}

#[test]
fn stale_managed_cleanup_preserves_other_worktree_registration() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let unrelated = fixture.root.path().join("unrelated-worktree");
    git(
        &fixture.origin,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            unrelated.to_str().unwrap(),
            fixture.commits[0].as_str(),
        ],
    );
    fs::remove_dir_all(&unrelated).unwrap();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    fs::remove_dir_all(Path::new(&record.source_root)).unwrap();

    cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();

    let worktrees = git_stdout(&fixture.origin, &["worktree", "list", "--porcelain"]);
    assert!(worktrees.contains("unrelated-worktree"));
    assert!(!worktrees.contains("source-worktree"));
}

#[test]
fn source_record_rejects_omitted_nullable_fields() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let value = serde_json::to_value(record).unwrap();
    for field in [
        "originRepositoryRoot",
        "pinnedCommit",
        "pendingCommit",
        "headCommit",
        "diffCapturePath",
    ] {
        let mut omitted = value.clone();
        omitted.as_object_mut().unwrap().remove(field);
        fs::write(
            fixture.session.join("review-source.json"),
            serde_json::to_vec(&omitted).unwrap(),
        )
        .unwrap();
        let error =
            verify_source(&fixture.session, None, None, &fixture.process, &clock).unwrap_err();
        assert!(error.to_string().contains(field));
    }
}
