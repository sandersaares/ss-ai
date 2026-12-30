//! Exercises coordinator-owned source preparation against isolated real Git repositories.
#![allow(
    clippy::assertions_on_result_states,
    clippy::indexing_slicing,
    reason = "Failure assertions are the contract under test for invalid source states"
)]

use std::fs;
#[cfg(windows)]
use std::fs::OpenOptions;
use std::io::{self, Write as _};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::Value;
use ss_ai_git::worktree_remove_stale_registration;
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, ReviewSourceRecord, SourceCheckoutKind, SourceCheckoutState,
    cleanup_source, prepare_source, prune_abandoned_worktrees, verify_source,
};
use ss_ai_runtime::{
    Clock, LockMode, NativeProcess, Process, ProcessOutput, ResourceLock, SystemClock,
    classification,
};
use tempfile::Builder;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

/// Owns an isolated origin and session outside the worktree.
struct Fixture {
    root: tempfile::TempDir,
    origin: PathBuf,
    session: PathBuf,
    worktrees: PathBuf,
    commits: Vec<String>,
    process: NativeProcess,
}

/// Supplies deterministic timestamps for owner schema assertions.
#[derive(Clone, Copy, Debug)]
struct FixedClock;

/// Recorded executable name, argument vector, and standard input bytes for one process invocation.
type RecordedCommand = (String, Vec<String>, Vec<u8>);

/// Records process commands while retaining real Git behavior for partial clones.
struct RecordingProcess {
    process: NativeProcess,
    commands: Mutex<Vec<RecordedCommand>>,
}

impl RecordingProcess {
    /// Runs one real command and retains its argument vector for later assertions.
    fn new(root: &Path) -> Self {
        Self {
            process: NativeProcess::new(root),
            commands: Mutex::new(Vec::new()),
        }
    }
}

impl Process for RecordingProcess {
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        self.commands.lock().unwrap().push((
            program.to_owned(),
            arguments.to_vec(),
            input.to_vec(),
        ));
        self.process.execute(program, arguments, input)
    }
}

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        "2026-12-17T19:09:38Z".parse().unwrap()
    }

    fn wait(&self, _duration: Duration) -> Result<(), ohno::AppError> {
        Ok(())
    }
}

/// Pauses one operation at each observed lock-contention boundary.
struct ControlledLockClock {
    /// Publishes that the worker is waiting to retry lock acquisition.
    waiting: Sender<()>,
    /// Releases exactly one worker lock retry.
    resume: Receiver<()>,
}

impl Clock for ControlledLockClock {
    fn now(&self) -> Timestamp {
        FixedClock.now()
    }

    fn wait(&self, _duration: Duration) -> Result<(), ohno::AppError> {
        self.waiting.send(()).unwrap();
        self.resume.recv().unwrap();
        Ok(())
    }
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
        let worktrees = root.path().join("worktrees");
        fs::create_dir_all(&origin).unwrap();
        fs::create_dir_all(&session).unwrap();
        fs::create_dir_all(&worktrees).unwrap();
        fs::remove_dir(&origin).unwrap();
        let bundle = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("source-checkout.bundle");
        git(
            root.path(),
            &[
                "clone",
                "--quiet",
                bundle.to_str().unwrap(),
                origin.to_str().unwrap(),
            ],
        );
        let first = read_ref(&origin, "refs/tags/base");
        let second = read_ref(&origin, "refs/heads/main");
        let process = NativeProcess::new(root.path());
        Self {
            root,
            origin,
            session,
            worktrees,
            commits: vec![first, second],
            process,
        }
    }

    /// Builds pinned-source options while keeping all unrelated fields absent.
    fn pinned<'a>(&'a self, commit: &'a str) -> PrepareSourceOptions<'a> {
        PrepareSourceOptions {
            worktree_root_override: Some(&self.worktrees),
            session_state: &self.session,
            kind: SourceCheckoutKind::PinnedCommit,
            origin_repository_root: Some(&self.origin),
            source_root: None,
            pinned_commit: Some(commit),
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        }
    }

    /// Selects the bundle's submodule commit and returns its object ID.
    fn add_submodule_commit(&mut self) -> String {
        let commit = read_ref(&self.origin, "refs/remotes/origin/submodule");
        fs::write(self.origin.join(".git/refs/heads/main"), &commit).unwrap();
        git(&self.origin, &["reset", "--quiet", "--hard", "main"]);
        self.commits.push(commit.clone());
        commit
    }

    /// Adds an ignore rule for local environment configuration.
    fn add_gitignore_commit(&mut self) -> String {
        let commit = fast_import_append(
            &self.origin,
            self.commits.last().unwrap(),
            "ignore env",
            &[(".gitignore", b".env\n")],
            &[],
        );
        self.commits.push(commit.clone());
        commit
    }

    /// Adds a commit that begins tracking the otherwise ignored environment file.
    fn add_tracked_env_commit(&mut self) -> String {
        let commit = fast_import_append(
            &self.origin,
            self.commits.last().unwrap(),
            "track env",
            &[(".env", b"tracked\n")],
            &[],
        );
        self.commits.push(commit.clone());
        commit
    }

    /// Creates a real file-protocol partial clone whose blobs remain on the origin until read.
    fn partial_clone(&self) -> PathBuf {
        git(&self.origin, &["config", "uploadpack.allowFilter", "true"]);
        git(
            &self.origin,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        let partial = self.root.path().join("partial-origin");
        git(
            self.root.path(),
            &[
                "clone",
                "--quiet",
                "--no-local",
                "--filter=blob:none",
                "--no-checkout",
                self.origin.to_string_lossy().as_ref(),
                partial.to_string_lossy().as_ref(),
            ],
        );
        assert_eq!(
            git_stdout(&partial, &["config", "remote.origin.partialclonefilter"]),
            "blob:none"
        );
        partial
    }
}

/// Initializes one small repository for path-boundary tests.
fn initialize_repository(path: &Path) -> String {
    fs::create_dir_all(path).unwrap();
    fast_import_repository(
        path,
        &[(
            "refs/heads/main",
            None,
            "tracked",
            &[("tracked.txt", b"tracked\n")],
        )],
    )[0]
    .clone()
}

type ImportedFile<'a> = (&'a str, &'a [u8]);
type ImportedCommit<'a> = (&'a str, Option<&'a str>, &'a str, &'a [ImportedFile<'a>]);

/// Creates a complete fixture history with two processes instead of recording every commit.
fn fast_import_repository<const N: usize>(
    repository: &Path,
    commits: &[ImportedCommit<'_>; N],
) -> [String; N] {
    git(
        repository,
        &["-c", "init.defaultBranch=main", "init", "--quiet"],
    );
    let marks_path = repository.join(".git").join("fixture-fast-import-marks");
    let mut export_marks = std::ffi::OsString::from("--export-marks=");
    export_marks.push(&marks_path);
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["fast-import", "--quiet"])
        .arg(export_marks)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = child.stdin.take().unwrap();
    for (index, (reference, parent, message, files)) in commits.iter().enumerate() {
        let mark = index.checked_add(1).unwrap();
        writeln!(stream, "commit {reference}").unwrap();
        writeln!(stream, "mark :{mark}").unwrap();
        writeln!(
            stream,
            "author Tests <tests@example.invalid> 1760000000 +0000"
        )
        .unwrap();
        writeln!(
            stream,
            "committer Tests <tests@example.invalid> 1760000000 +0000"
        )
        .unwrap();
        writeln!(stream, "data {}", message.len()).unwrap();
        stream.write_all(message.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        if let Some(parent) = parent {
            writeln!(stream, "from {parent}").unwrap();
        }
        for (path, contents) in *files {
            writeln!(stream, "M 100644 inline {path}").unwrap();
            writeln!(stream, "data {}", contents.len()).unwrap();
            stream.write_all(contents).unwrap();
            stream.write_all(b"\n").unwrap();
        }
        stream.write_all(b"\n").unwrap();
    }
    stream.write_all(b"done\n").unwrap();
    drop(stream);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git fast-import failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(
        repository,
        &["reset", "--quiet", "--hard", "refs/heads/main"],
    );
    let marks = fs::read_to_string(marks_path).unwrap();
    let values = marks
        .lines()
        .map(|line| line.split_once(' ').unwrap().1.to_owned())
        .collect::<Vec<_>>();
    std::array::from_fn(|index| values[index].clone())
}

/// Appends one fixture commit while updating the checked-out main branch.
fn fast_import_append(
    repository: &Path,
    parent: &str,
    message: &str,
    additions: &[ImportedFile<'_>],
    deletions: &[&str],
) -> String {
    let marks_path = repository
        .join(".git")
        .join("fixture-fast-import-append-marks");
    let mut export_marks = std::ffi::OsString::from("--export-marks=");
    export_marks.push(&marks_path);
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["fast-import", "--quiet"])
        .arg(export_marks)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = child.stdin.take().unwrap();
    writeln!(stream, "commit refs/heads/main").unwrap();
    writeln!(stream, "mark :1").unwrap();
    writeln!(
        stream,
        "author Tests <tests@example.invalid> 1760000000 +0000"
    )
    .unwrap();
    writeln!(
        stream,
        "committer Tests <tests@example.invalid> 1760000000 +0000"
    )
    .unwrap();
    writeln!(stream, "data {}", message.len()).unwrap();
    stream.write_all(message.as_bytes()).unwrap();
    stream.write_all(b"\n").unwrap();
    writeln!(stream, "from {parent}").unwrap();
    for (path, contents) in additions {
        writeln!(stream, "M 100644 inline {path}").unwrap();
        writeln!(stream, "data {}", contents.len()).unwrap();
        stream.write_all(contents).unwrap();
        stream.write_all(b"\n").unwrap();
    }
    for path in deletions {
        writeln!(stream, "D {path}").unwrap();
    }
    stream.write_all(b"\ndone\n").unwrap();
    drop(stream);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git fast-import failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(
        repository,
        &["reset", "--quiet", "--hard", "refs/heads/main"],
    );
    fs::read_to_string(marks_path)
        .unwrap()
        .split_once(' ')
        .unwrap()
        .1
        .trim()
        .to_owned()
}

fn git(repository: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .env("GIT_AUTHOR_NAME", "Tests")
        .env("GIT_AUTHOR_EMAIL", "tests@example.invalid")
        .env("GIT_COMMITTER_NAME", "Tests")
        .env("GIT_COMMITTER_EMAIL", "tests@example.invalid")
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

/// Reads a ref from a newly cloned fixture without spawning Git for each revision.
fn read_ref(repository: &Path, reference: &str) -> String {
    let loose = repository.join(".git").join(reference);
    if loose.exists() {
        return fs::read_to_string(loose).unwrap().trim().to_owned();
    }
    fs::read_to_string(repository.join(".git").join("packed-refs"))
        .unwrap()
        .lines()
        .find_map(|line| {
            let (object, name) = line.split_once(' ')?;
            (name == reference).then(|| object.to_owned())
        })
        .unwrap()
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
    let worktree = PathBuf::from(&record.source_root);
    assert_eq!(
        Path::new(&record.source_root),
        fs::canonicalize(&worktree).unwrap()
    );
    assert!(record.managed_worktree);
    assert!(
        Path::new(&record.source_root).starts_with(fs::canonicalize(&fixture.worktrees).unwrap())
    );
    assert!(!fixture.session.join("source-worktree").exists());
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
fn partial_clone_existing_state_review_succeeds_without_base_prefetch() {
    let fixture = Fixture::new();
    git(
        &fixture.origin,
        &["config", "remote.origin.promisor", "true"],
    );

    let record = prepare_source(
        &fixture.pinned(fixture.commits[1].as_str()),
        &fixture.process,
        &SystemClock::default(),
    )
    .unwrap();

    assert_eq!(record.state, SourceCheckoutState::Ready);
}

#[test]
fn partial_clone_change_review_prefetches_base_to_head_diff_blobs() {
    let fixture = Fixture::new();
    git(
        &fixture.origin,
        &["config", "remote.origin.promisor", "true"],
    );
    let process = RecordingProcess::new(fixture.root.path());
    let mut options = fixture.pinned(fixture.commits[1].as_str());
    options.base_commit = Some(fixture.commits[0].as_str());

    prepare_source(&options, &process, &SystemClock::default()).unwrap();

    let commands = process.commands.lock().unwrap();
    assert!(commands.iter().any(|(_, arguments, _)| {
        arguments.iter().any(|argument| argument == "diff-tree")
            && arguments
                .iter()
                .any(|argument| argument == fixture.commits[0].as_str())
            && arguments
                .iter()
                .any(|argument| argument == fixture.commits[1].as_str())
    }));
}

#[test]
fn partial_clone_avoids_promisor_fetch_when_all_diff_blobs_are_local() {
    let fixture = Fixture::new();
    let partial = fixture.partial_clone();
    git(&partial, &["checkout", "--quiet", &fixture.commits[0]]);
    git(&partial, &["checkout", "--quiet", &fixture.commits[1]]);
    let process = RecordingProcess::new(fixture.root.path());
    let mut options = fixture.pinned(fixture.commits[1].as_str());
    options.origin_repository_root = Some(&partial);
    options.base_commit = Some(fixture.commits[0].as_str());

    prepare_source(&options, &process, &SystemClock::default()).unwrap();

    let commands = process.commands.lock().unwrap();
    assert!(!commands.iter().any(|(_, arguments, _)| {
        arguments
            .iter()
            .any(|argument| argument == "--batch-check=%(objectname)")
    }));
}

#[test]
fn partial_clone_fetches_only_diff_blobs_missing_locally() {
    let fixture = Fixture::new();
    let partial = fixture.partial_clone();
    git(&partial, &["checkout", "--quiet", &fixture.commits[0]]);
    let missing_blob = git_stdout(
        &partial,
        &["rev-parse", &format!("{}:tracked.txt", fixture.commits[1])],
    );
    let process = RecordingProcess::new(fixture.root.path());
    let mut options = fixture.pinned(fixture.commits[1].as_str());
    options.origin_repository_root = Some(&partial);
    options.base_commit = Some(fixture.commits[0].as_str());

    prepare_source(&options, &process, &SystemClock::default()).unwrap();

    let commands = process.commands.lock().unwrap();
    let fetch_inputs = commands
        .iter()
        .filter(|(_, arguments, _)| {
            arguments
                .iter()
                .any(|argument| argument == "--batch-check=%(objectname)")
        })
        .map(|(_, _, input)| String::from_utf8(input.clone()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(fetch_inputs, [format!("{missing_blob}\n")]);
}

#[test]
fn partial_clone_missing_pinned_commit_has_actionable_error() {
    let fixture = Fixture::new();
    let partial = fixture.partial_clone();
    let missing = "f".repeat(40);
    let mut options = fixture.pinned(&missing);
    options.origin_repository_root = Some(&partial);

    let error = prepare_source(&options, &fixture.process, &SystemClock::default()).unwrap_err();
    let message = error.to_string();

    assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Io);
    assert!(message.contains(&missing));
    assert!(message.contains(partial.to_string_lossy().as_ref()));
    assert!(message.contains("partial clone: true"));
    assert!(message.contains("fetch origin"));
}

#[test]
fn partial_clone_missing_base_commit_has_actionable_error() {
    let fixture = Fixture::new();
    let partial = fixture.partial_clone();
    let missing = "e".repeat(40);
    let mut options = fixture.pinned(fixture.commits[1].as_str());
    options.origin_repository_root = Some(&partial);
    options.base_commit = Some(&missing);

    let error = prepare_source(&options, &fixture.process, &SystemClock::default()).unwrap_err();
    let message = error.to_string();

    assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Io);
    assert!(message.contains(&missing));
    assert!(message.contains(partial.to_string_lossy().as_ref()));
    assert!(message.contains("partial clone: true"));
    assert!(message.contains("fetch origin"));
}

#[test]
fn complete_clone_still_verifies_an_explicit_base_commit() {
    let fixture = Fixture::new();
    let missing = "d".repeat(40);
    let mut options = fixture.pinned(fixture.commits[1].as_str());
    options.base_commit = Some(&missing);

    let error = prepare_source(&options, &fixture.process, &SystemClock::default()).unwrap_err();
    let message = error.to_string();

    assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Io);
    assert!(message.contains(&missing));
    assert!(message.contains("partial clone: false"));
    assert!(message.contains("fetch origin"));
}

#[test]
fn owner_marker_uses_the_injected_clock_for_created_at() {
    let fixture = Fixture::new();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &FixedClock,
    )
    .unwrap();
    let owner: Value =
        serde_json::from_slice(&fs::read(owner_path(&fixture, &record)).unwrap()).unwrap();

    assert_eq!(owner["schemaVersion"], 1);
    assert_eq!(owner["createdAt"], "2026-12-17T19:09:38Z");
}

#[test]
fn rejects_worktree_roots_inside_session_including_canonical_aliases() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    for worktree_root in [fixture.session.clone(), fixture.session.join("child")] {
        let mut options = fixture.pinned(fixture.commits[0].as_str());
        options.worktree_root_override = Some(&worktree_root);

        let error = prepare_source(&options, &fixture.process, &clock).unwrap_err();

        assert!(error.to_string().contains("session state"));
        assert!(!fixture.session.join("review-source.json").exists());
        assert!(!fixture.session.join("review-source.json.lock").exists());
    }
}

#[test]
fn rejects_unresolved_worktree_parent_components_before_containment() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let unresolved = fixture
        .worktrees
        .join("nonexistent")
        .join("..")
        .join(fixture.session.file_name().unwrap())
        .join("cache");
    let mut options = fixture.pinned(fixture.commits[0].as_str());
    options.worktree_root_override = Some(&unresolved);

    let error = prepare_source(&options, &fixture.process, &clock).unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(!fixture.session.join("review-source.json").exists());
}

fn assert_managed_worktree_rejects_session_local_origin(scenario: &str) {
    let fixture = Fixture::new();
    let (session, origin, commit) = match scenario {
        "origin-is-session" => {
            let session = fixture.session.clone();
            let commit = initialize_repository(&session);
            (session.clone(), session, commit)
        }
        "origin-inside-session" => {
            let origin = fixture.session.join("origin");
            let commit = initialize_repository(&origin);
            (fixture.session.clone(), origin, commit)
        }
        "session-inside-origin-git" => {
            let session = fixture.origin.join(".git").join("session-state");
            fs::create_dir_all(&session).unwrap();
            (session, fixture.origin.clone(), fixture.commits[0].clone())
        }
        _ => unreachable!("scenario is selected from the literal matrix"),
    };
    let options = PrepareSourceOptions {
        session_state: &session,
        worktree_root_override: Some(&fixture.worktrees),
        kind: SourceCheckoutKind::PinnedCommit,
        origin_repository_root: Some(&origin),
        source_root: None,
        pinned_commit: Some(&commit),
        base_commit: None,
        head_commit: None,
        diff_capture_path: None,
        reuse_existing: false,
        refresh: false,
    };
    let error = prepare_source(&options, &fixture.process, &SystemClock::default()).unwrap_err();
    assert!(error.to_string().contains("session state"), "{scenario}");
    assert!(fs::read_dir(&fixture.worktrees).unwrap().next().is_none());
}

#[test]
fn managed_worktree_rejects_origin_used_as_session() {
    assert_managed_worktree_rejects_session_local_origin("origin-is-session");
}

#[test]
fn managed_worktree_rejects_origin_inside_session() {
    assert_managed_worktree_rejects_session_local_origin("origin-inside-session");
}

#[test]
fn managed_worktree_rejects_session_inside_origin_git() {
    assert_managed_worktree_rejects_session_local_origin("session-inside-origin-git");
}

#[test]
fn refresh_converts_reused_origin_to_managed_external_worktree() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut reused = fixture.pinned(fixture.commits[1].as_str());
    reused.reuse_existing = true;
    let initial = prepare_source(&reused, &fixture.process, &clock).unwrap();
    assert!(!initial.managed_worktree);
    git(
        &fixture.origin,
        &["checkout", "--quiet", "--detach", &fixture.commits[0]],
    );
    let mut refresh = fixture.pinned(fixture.commits[0].as_str());
    refresh.refresh = true;

    let refreshed = prepare_source(&refresh, &fixture.process, &clock).unwrap();

    assert!(refreshed.managed_worktree);
    assert!(
        Path::new(&refreshed.source_root)
            .starts_with(fs::canonicalize(&fixture.worktrees).unwrap())
    );
    assert_eq!(
        git_stdout(&fixture.origin, &["rev-parse", "HEAD"]),
        fixture.commits[0]
    );
}

#[test]
fn preparing_recovery_converts_unmanaged_origin_to_managed_worktree() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut reused = fixture.pinned(fixture.commits[1].as_str());
    reused.reuse_existing = true;
    let mut record = prepare_source(&reused, &fixture.process, &clock).unwrap();
    record.state = SourceCheckoutState::Preparing;
    fs::write(
        fixture.session.join("review-source.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    git(
        &fixture.origin,
        &["checkout", "--quiet", "--detach", &fixture.commits[0]],
    );

    let recovered = prepare_source(
        &fixture.pinned(fixture.commits[1].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();

    assert!(recovered.managed_worktree);
    assert_eq!(recovered.state, SourceCheckoutState::Ready);
    assert!(
        Path::new(&recovered.source_root)
            .starts_with(fs::canonicalize(&fixture.worktrees).unwrap())
    );
}

#[test]
fn pruning_recovers_after_cleaned_record_but_before_owner_marker_removal() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let owner_path = fixture.worktrees.join(format!(
        "{}.owner.json",
        record.worktree_id.as_deref().unwrap()
    ));
    let owner_bytes = fs::read(&owner_path).unwrap();
    cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();
    fs::write(&owner_path, owner_bytes).unwrap();

    let receipt = prune_abandoned_worktrees(&fixture.worktrees, &fixture.process, &clock).unwrap();

    assert_eq!(receipt.removed.len(), 1);
    assert!(!owner_path.exists());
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
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let worktree = PathBuf::from(&record.source_root);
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
    let managed = fixture.worktrees.clone();

    let error =
        prepare_source(&fixture.pinned(&submodule_commit), &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("--reuse-existing"));
    assert!(fs::read_dir(&managed).unwrap().next().is_none());
    assert!(!fixture.session.join("review-source.json").exists());
}

#[test]
fn initialized_origin_can_reuse_source_with_gitlinks() {
    let mut fixture = Fixture::new();
    let clock = SystemClock::default();
    let submodule_commit = fixture.add_submodule_commit();
    let module_bundle = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("source-checkout-module.bundle");
    let config_path = fixture.origin.join(".git").join("config");
    let mut config = fs::read_to_string(&config_path).unwrap();
    std::fmt::Write::write_fmt(
        &mut config,
        format_args!(
            "\n[submodule \"vendor/module\"]\n\turl = {}\n",
            module_bundle.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    fs::write(config_path, config).unwrap();
    git(
        &fixture.origin,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--quiet",
        ],
    );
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
fn managed_refresh_rejects_incompatible_owner_before_announcing_refresh() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let record_path = fixture.session.join("review-source.json");
    let record_before = fs::read(&record_path).unwrap();
    let owner_path = owner_path(&fixture, &record);
    let mut owner: Value = serde_json::from_slice(&fs::read(&owner_path).unwrap()).unwrap();
    owner["schemaVersion"] = serde_json::json!(2);
    fs::write(&owner_path, serde_json::to_vec(&owner).unwrap()).unwrap();
    let mut refresh = fixture.pinned(fixture.commits[1].as_str());
    refresh.refresh = true;

    let error = prepare_source(&refresh, &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("owner schema version"));
    assert_eq!(fs::read(&record_path).unwrap(), record_before);
    let unchanged: ReviewSourceRecord =
        serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    assert_eq!(unchanged.state, SourceCheckoutState::Ready);
    assert!(unchanged.pending_commit.is_none());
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
            worktree_root_override: Some(&fixture.worktrees),
            session_state: &fixture.session,
            kind: SourceCheckoutKind::WorkingTreeSnapshot,
            origin_repository_root: Some(&fixture.origin),
            source_root: Some(&source),
            pinned_commit: None,
            base_commit: None,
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
fn cleanup_rejects_stale_owner_authorization_absent_from_source_record() {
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
        &["checkout", "--quiet", "--detach", &fixture.commits[1]],
    );
    let marker = owner_path(&fixture, &record);
    let mut owner: Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
    owner["authorizedCommits"] = serde_json::json!([fixture.commits[1]]);
    fs::write(&marker, serde_json::to_vec(&owner).unwrap()).unwrap();

    let error = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap_err();

    assert!(error.to_string().contains("recorded commits"));
    assert!(worktree.exists());
    assert!(marker.exists());
    assert_eq!(
        git_stdout(worktree, &["rev-parse", "HEAD"]),
        fixture.commits[1]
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
    let replacement = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "keep\n");
    assert!(
        Path::new(&replacement.source_root)
            .starts_with(fs::canonicalize(&fixture.worktrees).unwrap())
    );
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
            worktree_root_override: Some(&fixture.worktrees),
            session_state: &fixture.session,
            kind: SourceCheckoutKind::WorkingTreeSnapshot,
            origin_repository_root: Some(&fixture.origin),
            source_root: Some(&source),
            pinned_commit: None,
            base_commit: None,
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
            worktree_root_override: Some(&fixture.worktrees),
            session_state: &fixture.session,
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
fn initial_preparation_preserves_unrelated_session_local_registration() {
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

    let prepared = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();

    assert!(worktree.exists());
    assert!(
        Path::new(&prepared.source_root).starts_with(fs::canonicalize(&fixture.worktrees).unwrap())
    );
    assert!(
        git_stdout(&fixture.origin, &["worktree", "list", "--porcelain"])
            .contains("source-worktree")
    );
}

fn assert_cleanup_retires_interrupted_managed_state(state: SourceCheckoutState) {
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

#[test]
fn cleanup_retires_interrupted_managed_preparation() {
    assert_cleanup_retires_interrupted_managed_state(SourceCheckoutState::Preparing);
}

#[test]
fn cleanup_retires_interrupted_managed_refresh() {
    assert_cleanup_retires_interrupted_managed_state(SourceCheckoutState::Refreshing);
}

fn assert_cleanup_retry_preserves_pending_refresh_commit(state: SourceCheckoutState) {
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

#[test]
fn cleanup_retry_from_refresh_preserves_pending_commit() {
    assert_cleanup_retry_preserves_pending_refresh_commit(SourceCheckoutState::Refreshing);
}

#[test]
fn cleanup_retry_from_cleaning_preserves_pending_commit() {
    assert_cleanup_retry_preserves_pending_refresh_commit(SourceCheckoutState::Cleaning);
}

fn assert_interrupted_reused_origin_conversion_recovers(recover_with_cleanup: bool) {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut reused_options = fixture.pinned(fixture.commits[1].as_str());
    reused_options.reuse_existing = true;
    let mut record = prepare_source(&reused_options, &fixture.process, &clock).unwrap();
    assert!(!record.managed_worktree);

    let id = format!("w-000000000000000{}", usize::from(recover_with_cleanup));
    let canonical_worktree_root = fs::canonicalize(&fixture.worktrees).unwrap();
    let managed_input = fixture.worktrees.join(&id);
    let managed = canonical_worktree_root.join(&id);
    let owner_path = fixture.worktrees.join(format!("{id}.owner.json"));
    // Removing the directory after Git registers it reproduces interruption
    // after worktree_add has published only administrative state.
    git(
        &fixture.origin,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            managed_input.to_str().unwrap(),
            fixture.commits[0].as_str(),
        ],
    );
    fs::remove_dir_all(&managed_input).unwrap();
    record.source_root = managed.to_string_lossy().into_owned();
    record.managed_worktree = true;
    record.worktree_id = Some(id.clone());
    record.worktree_root = Some(canonical_worktree_root.to_string_lossy().into_owned());
    record.owner_session_state = Some(
        fs::canonicalize(&fixture.session)
            .unwrap()
            .to_string_lossy()
            .into_owned(),
    );
    record.state = SourceCheckoutState::Refreshing;
    record.pending_commit = Some(fixture.commits[0].clone());
    fs::write(
        owner_path,
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "createdAt": "2026-12-17T19:09:38Z",
            "worktreeId": id,
            "worktreePath": managed,
            "ownerSessionState": fs::canonicalize(&fixture.session).unwrap(),
            "originRepositoryRoot": fs::canonicalize(&fixture.origin).unwrap(),
            "authorizedCommits": [fixture.commits[1], fixture.commits[0]]
        }))
        .unwrap(),
    )
    .unwrap();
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

#[test]
fn interrupted_reused_origin_conversion_recovers_during_refresh() {
    assert_interrupted_reused_origin_conversion_recovers(false);
}

#[test]
fn interrupted_reused_origin_conversion_recovers_during_cleanup() {
    assert_interrupted_reused_origin_conversion_recovers(true);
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
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let managed = fixture
        .worktrees
        .join(record.worktree_id.as_deref().unwrap());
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
    let managed = fixture
        .worktrees
        .join(record.worktree_id.as_deref().unwrap());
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
    assert!(!worktrees.contains(record.worktree_id.as_deref().unwrap()));
}

/// Marks a prepared managed source abandoned without altering its worktree or marker.
fn mark_source_cleaned(fixture: &Fixture, record: &mut ReviewSourceRecord) {
    record.state = SourceCheckoutState::Cleaned;
    record.cleaned_up = true;
    record.pending_commit = None;
    fs::write(
        fixture.session.join("review-source.json"),
        serde_json::to_vec(record).unwrap(),
    )
    .unwrap();
}

/// Returns the owner marker paired with one prepared managed source.
fn owner_path(fixture: &Fixture, record: &ReviewSourceRecord) -> PathBuf {
    fixture.worktrees.join(format!(
        "{}.owner.json",
        record.worktree_id.as_deref().unwrap()
    ))
}

/// Retains a directory handle that denies directory deletion on Windows.
#[cfg(windows)]
struct DirectoryHandle {
    /// Retained handle that blocks delete sharing until guard drop.
    _file: fs::File,
}

/// Opens one Windows directory without allowing delete sharing.
#[cfg(windows)]
fn open_directory_handle_deny_delete(path: &Path) -> DirectoryHandle {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .unwrap();
    DirectoryHandle { _file: file }
}

#[test]
fn prune_removes_abandoned_clean_worktree_and_preserves_live_owner() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();

    let live = prune_abandoned_worktrees(&fixture.worktrees, &fixture.process, &clock).unwrap();
    assert!(live.removed.is_empty());
    assert!(!live.skipped_live.is_empty());
    assert!(Path::new(&record.source_root).exists());

    mark_source_cleaned(&fixture, &mut record);
    let pruned = prune_abandoned_worktrees(&fixture.worktrees, &fixture.process, &clock).unwrap();

    assert_eq!(pruned.removed.len(), 1);
    assert!(pruned.manual_cleanup_required.is_empty());
    assert!(!Path::new(&record.source_root).exists());
    assert!(!owner_path(&fixture, &record).exists());
}

fn assert_prune_preserves_worktree(scenario: &str) {
    let mut fixture = Fixture::new();
    let clock = SystemClock::default();
    let ignored_commit = (scenario == "dirty-ignored").then(|| fixture.add_gitignore_commit());
    let commit = ignored_commit
        .as_deref()
        .unwrap_or(fixture.commits[0].as_str());
    let mut record = prepare_source(&fixture.pinned(commit), &fixture.process, &clock).unwrap();
    let worktree = PathBuf::from(&record.source_root);
    match scenario {
        "missing-origin" => fs::remove_dir_all(&fixture.origin).unwrap(),
        "dirty-ignored" => fs::write(worktree.join(".env"), "local\n").unwrap(),
        "non-detached" => git(&worktree, &["checkout", "--quiet", "-b", "not-detached"]),
        "unauthorized" => {
            fs::write(worktree.join("unexpected.txt"), "unexpected\n").unwrap();
            git(&worktree, &["add", "unexpected.txt"]);
            git(&worktree, &["commit", "--quiet", "-m", "unauthorized"]);
        }
        _ => unreachable!("scenario is selected from the literal matrix"),
    }
    mark_source_cleaned(&fixture, &mut record);
    let receipt = prune_abandoned_worktrees(&fixture.worktrees, &fixture.process, &clock).unwrap();
    assert!(receipt.removed.is_empty(), "{scenario}");
    assert_eq!(receipt.manual_cleanup_required.len(), 1, "{scenario}");
    assert!(owner_path(&fixture, &record).exists(), "{scenario}");
    assert!(worktree.exists(), "{scenario}");
}

#[test]
fn prune_preserves_worktree_with_missing_origin() {
    assert_prune_preserves_worktree("missing-origin");
}

#[test]
fn prune_preserves_dirty_worktree_with_ignored_file() {
    assert_prune_preserves_worktree("dirty-ignored");
}

#[test]
fn prune_preserves_non_detached_worktree() {
    assert_prune_preserves_worktree("non-detached");
}

#[test]
fn prune_preserves_unauthorized_worktree() {
    assert_prune_preserves_worktree("unauthorized");
}

#[test]
fn prune_reports_malformed_markers_and_preserves_the_marker() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let marker = owner_path(&fixture, &record);
    fs::write(&marker, b"{not-json").unwrap();

    let receipt = prune_abandoned_worktrees(&fixture.worktrees, &fixture.process, &clock).unwrap();

    assert!(receipt.removed.is_empty());
    assert_eq!(receipt.manual_cleanup_required.len(), 1);
    assert!(marker.exists());
    assert!(Path::new(&record.source_root).exists());
}

#[test]
fn prune_rejects_misnamed_owner_marker_without_removing_worktree() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let mut record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let marker = owner_path(&fixture, &record);
    let misnamed = fixture.worktrees.join("w-aaaaaaaaaaaaaaaa.owner.json");
    fs::rename(&marker, &misnamed).unwrap();
    mark_source_cleaned(&fixture, &mut record);

    let receipt = prune_abandoned_worktrees(&fixture.worktrees, &fixture.process, &clock).unwrap();

    assert!(receipt.removed.is_empty());
    assert_eq!(receipt.manual_cleanup_required.len(), 1);
    assert!(misnamed.exists());
    assert!(Path::new(&record.source_root).exists());
}

#[test]
fn prune_and_cleanup_use_source_then_owner_lock_order() {
    let fixture = Fixture::new();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &SystemClock::default(),
    )
    .unwrap();
    let record_path = fixture.session.join("review-source.json");
    let marker_path = owner_path(&fixture, &record);
    fs::write(Path::new(&record.source_root).join("dirty.txt"), "dirty\n").unwrap();
    let held_owner = ResourceLock::open_existing_parent(
        &marker_path,
        LockMode::Exclusive,
        &SystemClock::default(),
    )
    .unwrap();

    let (cleanup_waiting, cleanup_waited) = channel();
    let (cleanup_resume, cleanup_resumed) = channel();
    let cleanup = thread::spawn({
        let root = fixture.root.path().to_path_buf();
        let session = fixture.session.clone();
        move || {
            cleanup_source(
                &session,
                &NativeProcess::new(&root),
                &ControlledLockClock {
                    waiting: cleanup_waiting,
                    resume: cleanup_resumed,
                },
            )
        }
    });
    cleanup_waited.recv().unwrap();
    assert!(
        ResourceLock::try_open(&record_path, LockMode::Exclusive)
            .unwrap()
            .is_none()
    );

    let (prune_waiting, prune_waited) = channel();
    let (prune_resume, prune_resumed) = channel();
    let prune = thread::spawn({
        let root = fixture.root.path().to_path_buf();
        let worktrees = fixture.worktrees;
        move || {
            prune_abandoned_worktrees(
                &worktrees,
                &NativeProcess::new(&root),
                &ControlledLockClock {
                    waiting: prune_waiting,
                    resume: prune_resumed,
                },
            )
        }
    });
    prune_waited.recv().unwrap();

    drop(held_owner);
    prune_resume.send(()).unwrap();
    prune_waited.recv().unwrap();
    cleanup_resume.send(()).unwrap();
    let cleanup_error = cleanup.join().unwrap().unwrap_err();
    prune_resume.send(()).unwrap();
    let pruned = prune.join().unwrap().unwrap();

    assert!(cleanup_error.to_string().contains("dirty"));
    assert!(pruned.removed.is_empty());
    assert!(!pruned.skipped_live.is_empty());
    assert!(Path::new(&record.source_root).exists());
}

#[test]
fn prune_removes_worktree_when_owner_session_is_missing() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let record = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    fs::rename(
        &fixture.session,
        fixture.root.path().join("retired-session"),
    )
    .unwrap();

    let receipt = prune_abandoned_worktrees(&fixture.worktrees, &fixture.process, &clock).unwrap();

    assert_eq!(receipt.removed.len(), 1);
    assert!(receipt.manual_cleanup_required.is_empty());
    assert!(!Path::new(&record.source_root).exists());
    assert!(!owner_path(&fixture, &record).exists());
}

#[test]
#[cfg(windows)]
fn session_directory_handle_remains_open_across_prepare_refresh_and_cleanup() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let _session_handle = open_directory_handle_deny_delete(&fixture.session);

    let prepared = prepare_source(
        &fixture.pinned(fixture.commits[0].as_str()),
        &fixture.process,
        &clock,
    )
    .unwrap();
    let mut refresh = fixture.pinned(fixture.commits[1].as_str());
    refresh.refresh = true;
    let refreshed = prepare_source(&refresh, &fixture.process, &clock).unwrap();
    let cleaned = cleanup_source(&fixture.session, &fixture.process, &clock).unwrap();

    assert_eq!(prepared.state, SourceCheckoutState::Ready);
    assert_eq!(refreshed.state, SourceCheckoutState::Ready);
    assert_eq!(cleaned.state, SourceCheckoutState::Cleaned);
}
