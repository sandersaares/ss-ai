//! Exercises instruction snapshots that require a real Git repository.
//!
//! These tests use a separate integration test binary so a Git subprocess cannot inherit lock
//! descriptors held by unrelated instruction-source tests. Within this binary, the fixture mutex
//! serializes Git subprocess creation because on Linux `fork()` temporarily duplicates open `flock`
//! descriptors until `execve()` processes `O_CLOEXEC`; that inheritance can otherwise cause a
//! parallel `NoWait` test to observe transient `WouldBlock` contention.
#![allow(
    clippy::assertions_on_result_states,
    reason = "The fixtures assert expected failures"
)]
#![allow(
    clippy::create_dir,
    reason = "Each fixture directory must be new rather than reused"
)]

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use ss_ai_review_workflow::instruction_sources::{
    InstructionSourceOptions, RepositoryInstructionSources,
    snapshot_instruction_sources_with_digest,
};
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_runtime::{Clock, NativeProcess, classification};
use tempfile::{Builder, TempDir};

/// Serializes process creation with the nonblocking fixture locks held by these tests.
static GIT_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Isolates mutable fixture state from checkout activity.
struct Workspace(
    PathBuf,
    #[expect(
        dead_code,
        reason = "The temporary directory is retained only for its drop cleanup"
    )]
    TempDir,
);

impl Workspace {
    /// Creates an isolated fixture with the required built-in skill source.
    fn new(name: &str) -> Self {
        // Keep frequently replaced records away from checkout watchers and indexers.
        let directory = Builder::new()
            .prefix(&format!("ss-ai-instruction-sources-{name}-"))
            .tempdir()
            .unwrap();
        let path = directory.path().to_owned();
        fs::create_dir(path.join("skill")).unwrap();
        fs::write(path.join("skill/focus-areas.md"), b"\xef\xbb\xbfskill\r\n").unwrap();
        Self(path, directory)
    }

    /// Writes one fixture path, creating its parent directories.
    fn put(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }
}

/// Fails immediately if a fixture unexpectedly encounters lock contention.
struct NoWait;

impl Clock for NoWait {
    fn now(&self) -> Timestamp {
        panic!("Snapshot discovery must not read the clock")
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Unexpected contention in instruction fixture")
    }
}

/// Supplies the owner allocation timestamp without using wall-clock time.
struct PreparationClock;

impl Clock for PreparationClock {
    fn now(&self) -> Timestamp {
        "2026-12-17T19:09:38Z".parse().unwrap()
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Unexpected contention in instruction fixture")
    }
}

#[test]
fn permits_only_verified_repository_files_inside_session_state() {
    let _git_test_guard = GIT_TEST_LOCK.lock().unwrap();
    let workspace = Workspace::new("managed-repository-files");
    let origin = workspace.0.join("origin");
    let session = workspace.0.join("session");
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(&session).unwrap();
    let [first_commit, pinned_commit] = fast_import_repository(
        &origin,
        &[
            (
                "refs/heads/main",
                None,
                "first",
                &[
                    (
                        ".github/instructions/review.instructions.md",
                        b"repository guidance\n".as_slice(),
                    ),
                    ("tracked.txt", b"first\n".as_slice()),
                ],
            ),
            (
                "refs/heads/main",
                Some(":1"),
                "second",
                &[("tracked.txt", b"second\n".as_slice())],
            ),
        ],
    );
    let process = NativeProcess::new(&workspace.0);
    let worktree_root = workspace.0.join("worktrees");
    let record = prepare_source(
        &PrepareSourceOptions {
            worktree_root_override: Some(&worktree_root),
            session_state: &session,
            kind: SourceCheckoutKind::PinnedCommit,
            origin_repository_root: Some(&origin),
            source_root: None,
            pinned_commit: Some(&pinned_commit),
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &process,
        &PreparationClock,
    )
    .unwrap();
    assert!(record.managed_worktree);
    let source_root = Path::new(&record.source_root);
    assert!(source_root.starts_with(fs::canonicalize(&worktree_root).unwrap()));
    assert_eq!(fs::canonicalize(source_root).unwrap(), source_root);
    let selected = [PathBuf::from(".github/instructions/review.instructions.md")];
    let snapshot = || {
        snapshot_instruction_sources_with_digest(
            &InstructionSourceOptions {
                session_state: &session,
                skill_root: &workspace.0.join("skill"),
                user_instructions_only: false,
                directory_list: None,
                base_directory: &workspace.0,
                repository_sources: Some(RepositoryInstructionSources {
                    root: source_root,
                    paths: &selected,
                }),
            },
            &NoWait,
        )
        .map(|(snapshot, _)| snapshot)
    };

    let result = snapshot().unwrap();
    let repository = result.repository_root.as_ref().unwrap();
    assert_eq!(repository.file_count, 1);
    assert_eq!(
        fs::read(
            Path::new(&result.source_directory)
                .join(&repository.prefix)
                .join(&selected[0])
        )
        .unwrap(),
        fs::read(source_root.join(&selected[0])).unwrap()
    );

    workspace.put(
        "session/generated-session-artifact.md",
        b"not repository guidance",
    );
    let sibling = [PathBuf::from("generated-session-artifact.md")];
    let sibling_error = snapshot_instruction_sources_with_digest(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: false,
            directory_list: None,
            base_directory: &workspace.0,
            repository_sources: Some(RepositoryInstructionSources {
                root: &session,
                paths: &sibling,
            }),
        },
        &NoWait,
    )
    .map(|(snapshot, _)| snapshot)
    .unwrap_err();
    assert_eq!(
        classification(&sibling_error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    fs::write(source_root.join("tracked.txt"), b"dirty repository\n").unwrap();
    assert_eq!(
        classification(&snapshot().unwrap_err()),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    git(source_root, &["checkout", "--", "tracked.txt"]);
    git(
        source_root,
        &["checkout", "--quiet", "--detach", &first_commit],
    );
    assert_eq!(
        classification(&snapshot().unwrap_err()),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn rejects_repository_root_other_than_the_verified_source_root() {
    let _git_test_guard = GIT_TEST_LOCK.lock().unwrap();
    let workspace = Workspace::new("verified-repository-root");
    let origin = workspace.0.join("origin");
    let session = workspace.0.join("session");
    let worktree_root = workspace.0.join("worktrees");
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(&session).unwrap();
    let [commit] = fast_import_repository(
        &origin,
        &[(
            "refs/heads/main",
            None,
            "fixture",
            &[("AGENTS.md", b"pinned guidance\n".as_slice())],
        )],
    );
    let record = prepare_source(
        &PrepareSourceOptions {
            worktree_root_override: Some(&worktree_root),
            session_state: &session,
            kind: SourceCheckoutKind::PinnedCommit,
            origin_repository_root: Some(&origin),
            source_root: None,
            pinned_commit: Some(&commit),
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(&workspace.0),
        &PreparationClock,
    )
    .unwrap();
    let selected = [PathBuf::from("AGENTS.md")];
    let snapshot = |root: &Path| {
        snapshot_instruction_sources_with_digest(
            &InstructionSourceOptions {
                session_state: &session,
                skill_root: &workspace.0.join("skill"),
                user_instructions_only: false,
                directory_list: None,
                base_directory: &workspace.0,
                repository_sources: Some(RepositoryInstructionSources {
                    root,
                    paths: &selected,
                }),
            },
            &NoWait,
        )
        .map(|(snapshot, _)| snapshot)
    };

    let error = snapshot(&origin).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        error
            .to_string()
            .contains("does not match the verified review source root")
    );

    let source_root = Path::new(&record.source_root);
    let result = snapshot(source_root).unwrap();
    assert_eq!(
        Path::new(&result.repository_root.unwrap().path),
        source_root
    );
}

/// Runs one deterministic Git fixture operation and requires it to complete.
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

type ImportedFile<'a> = (&'a str, &'a [u8]);
type ImportedCommit<'a> = (&'a str, Option<&'a str>, &'a str, &'a [ImportedFile<'a>]);

/// Builds an entire fixture history in one Git process.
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
    std::array::from_fn(|index| values.get(index).unwrap().clone())
}
