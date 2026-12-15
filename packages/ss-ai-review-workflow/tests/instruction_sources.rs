//! Exercises instruction snapshot publication and filesystem traversal.
#![allow(
    clippy::assertions_on_result_states,
    clippy::indexing_slicing,
    reason = "The fixtures assert fixed record shapes and expected failures"
)]
#![allow(
    clippy::create_dir,
    reason = "Each fixture directory must be new rather than reused"
)]

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

#[cfg(unix)]
use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use jiff::Timestamp;
use ohno::AppError;
use ss_ai_review_workflow::focus_area_consumer::load_verified_user_focus_areas;
use ss_ai_review_workflow::focus_area_generation;
use ss_ai_review_workflow::instruction_sources::{
    InstructionSourceOptions, InstructionSourceSnapshot, RepositoryInstructionSources,
    snapshot_instruction_sources,
};
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_runtime::{Clock, LockMode, NativeProcess, ResourceLock, classification};
use tempfile::{Builder, TempDir};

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

    fn put(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    fn snapshot(&self, list: Option<&str>) -> Result<InstructionSourceSnapshot, AppError> {
        snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: &self.0.join("session"),
                skill_root: &self.0.join("skill"),
                user_instructions_only: false,
                directory_list: list,
                base_directory: &self.0,
                repository_sources: None,
            },
            &NoWait,
        )
    }
}

#[test]
fn user_only_snapshot_omits_builtin_and_repository_sources() {
    let workspace = Workspace::new("user-only");
    workspace.put("instructions/AGENTS.md", b"rule\n");
    workspace.put("repo/AGENTS.md", b"repository\n");
    fs::remove_file(workspace.0.join("skill/focus-areas.md")).unwrap();

    let snapshot = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &workspace.0.join("user-session"),
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: true,
            directory_list: Some("instructions"),
            base_directory: &workspace.0,
            repository_sources: None,
        },
        &NoWait,
    )
    .unwrap();

    assert!(snapshot.user_instructions_only);
    assert_eq!(snapshot.external_file_count, 1);
    assert_eq!(snapshot.skill_file_count, 0);
    assert_eq!(snapshot.repository_file_count, 0);
    assert!(snapshot.repository_root.is_none());
    assert!(!Path::new(&snapshot.source_directory).join("skill").exists());
    assert!(
        !Path::new(&snapshot.source_directory)
            .join("review-repository")
            .exists()
    );
}

#[test]
fn user_only_snapshot_records_verified_empty_input() {
    let workspace = Workspace::new("user-only-empty");
    fs::remove_file(workspace.0.join("skill/focus-areas.md")).unwrap();
    let session = workspace.0.join("session");
    let snapshot = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: true,
            directory_list: None,
            base_directory: &workspace.0,
            repository_sources: None,
        },
        &NoWait,
    )
    .unwrap();

    assert_eq!(snapshot.external_file_count, 0);
    assert_eq!(fs::read_dir(&snapshot.source_directory).unwrap().count(), 0);
    assert!(session.join("focus-area-source-identity.json").is_file());
    let loaded = load_verified_user_focus_areas(&session, &NoWait).unwrap();
    assert_eq!(loaded.source_digest.len(), 64);
    assert!(loaded.focus_areas.is_empty());
}

#[test]
fn user_only_snapshot_rejects_repository_sources() {
    let workspace = Workspace::new("user-only-repository");
    workspace.put("repo/AGENTS.md", b"repository\n");
    let paths = [PathBuf::from("AGENTS.md")];
    let error = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &workspace.0.join("session"),
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: true,
            directory_list: None,
            base_directory: &workspace.0,
            repository_sources: Some(RepositoryInstructionSources {
                root: &workspace.0.join("repo"),
                paths: &paths,
            }),
        },
        &NoWait,
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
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

/// Coordinates a real lock overlap without sleeps or wall-clock deadlines.
struct PausedClock {
    observed: Sender<()>,
    release: Receiver<()>,
    paused: Cell<bool>,
}

impl Clock for PausedClock {
    fn now(&self) -> Timestamp {
        panic!("Snapshot discovery must not read the clock")
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        if !self.paused.replace(true) {
            self.observed.send(()).unwrap();
            self.release.recv().unwrap();
        }
        Ok(())
    }
}

/// Starts a preparation using a restore identity bound under the session lock.
fn begin_preparation(session: &Path) -> focus_area_generation::Generation {
    let identity = {
        let _lock = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &NoWait,
        )
        .unwrap();
        let identity = focus_area_generation::bind_restore_locked(
            session,
            &session.join("instruction-set-source"),
            None,
            &NoWait,
        )
        .unwrap();
        focus_area_generation::record_confirmed_miss_locked(session, &identity, &NoWait).unwrap();
        identity
    };
    focus_area_generation::begin(session, &identity, &NoWait).unwrap()
}

/// Checks a snapshot identity while holding the same operation lock as readers.
fn snapshot_is_current(session: &Path, identity: &str) -> bool {
    let _lock = ResourceLock::open(
        &session.join("focus-area-cache-operation"),
        LockMode::Exclusive,
        &NoWait,
    )
    .unwrap();
    focus_area_generation::verify_snapshot_locked(session, identity, &NoWait).unwrap()
}

#[test]
fn incompatible_session_records_prevent_snapshot_invalidation() {
    for (name, incompatible) in [
        ("generation-version", "focus-area-generation.json"),
        ("source-version", "focus-area-source-identity.json"),
        ("cache-version", "focus-area-cache-identity.json"),
    ] {
        let workspace = Workspace::new(name);
        let snapshot = workspace.snapshot(None).unwrap();
        let session = workspace.0.join("session");
        begin_preparation(&session);
        let records = [
            "focus-area-generation.json",
            "focus-area-source-identity.json",
            "focus-area-cache-identity.json",
        ];
        let cache_identity = session.join("focus-area-cache-identity.json");
        if !cache_identity.exists() {
            // Seed a current record so setup succeeds before the test advances its schema.
            fs::write(&cache_identity, br#"{"schemaVersion":3,"key":null}"#).unwrap();
        }
        let path = session.join(incompatible);
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record["schemaVersion"] = serde_json::json!(record["schemaVersion"].as_u64().unwrap() + 1);
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        let before_records: Vec<_> = records
            .iter()
            .map(|record| fs::read(session.join(record)).unwrap())
            .collect();
        let guidance = Path::new(&snapshot.source_directory).join("skill/focus-areas.md");
        let before_guidance = fs::read(&guidance).unwrap();

        let error = workspace.snapshot(None).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        for (record, before) in records.iter().zip(before_records) {
            assert_eq!(fs::read(session.join(record)).unwrap(), before);
        }
        assert_eq!(fs::read(guidance).unwrap(), before_guidance);
    }
}

#[test]
fn incompatible_review_source_preserves_preparation_state() {
    let workspace = Workspace::new("incompatible-review-source");
    workspace.put("repository/AGENTS.md", b"repository\n");
    workspace.snapshot(None).unwrap();
    let session = workspace.0.join("session");
    let repository = workspace.0.join("repository");
    let mut review_source = prepare_source(
        &PrepareSourceOptions {
            session_state: &session,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(&repository),
            pinned_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(&workspace.0),
        &NoWait,
    )
    .unwrap();
    begin_preparation(&session);
    let generation_path = session.join("focus-area-generation.json");
    let snapshot_path = session.join("instruction-source-snapshot.json");
    let generation_before = fs::read(&generation_path).unwrap();
    let snapshot_before = fs::read(&snapshot_path).unwrap();
    review_source.schema_version = 999;
    fs::write(
        session.join("review-source.json"),
        serde_json::to_vec(&review_source).unwrap(),
    )
    .unwrap();
    let paths = [PathBuf::from("AGENTS.md")];

    let error = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: false,
            directory_list: None,
            base_directory: &workspace.0,
            repository_sources: Some(RepositoryInstructionSources {
                root: &repository,
                paths: &paths,
            }),
        },
        &NoWait,
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(generation_path).unwrap(), generation_before);
    assert_eq!(fs::read(snapshot_path).unwrap(), snapshot_before);
}

#[test]
fn missing_review_source_checkout_retires_previous_snapshot() {
    let workspace = Workspace::new("missing-review-source-checkout");
    workspace.put("repository/AGENTS.md", b"repository\n");
    workspace.snapshot(None).unwrap();
    let session = workspace.0.join("session");
    let repository = workspace.0.join("repository");
    prepare_source(
        &PrepareSourceOptions {
            session_state: &session,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(&repository),
            pinned_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(&workspace.0),
        &NoWait,
    )
    .unwrap();
    let generation = begin_preparation(&session);
    let generation_path = session.join("focus-area-generation.json");
    let generation_before = fs::read(&generation_path).unwrap();
    let snapshot_path = session.join("instruction-source-snapshot.json");
    assert!(snapshot_path.is_file());
    fs::remove_dir_all(&repository).unwrap();
    let paths = [PathBuf::from("AGENTS.md")];

    snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: false,
            directory_list: None,
            base_directory: &workspace.0,
            repository_sources: Some(RepositoryInstructionSources {
                root: &repository,
                paths: &paths,
            }),
        },
        &NoWait,
    )
    .unwrap_err();

    assert!(!snapshot_path.exists());
    assert_ne!(fs::read(generation_path).unwrap(), generation_before);
    let error =
        focus_area_generation::publish(&session, &generation.generation_id, &NoWait).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
}

#[test]
fn records_roots_and_exact_bytes_and_replaces_removed_sources() {
    let workspace = Workspace::new("bytes");
    let content = b"\xef\xbb\xbf# \xc3\xa4\r\n";
    workspace.put("one/.github/instructions/custom.instructions.md", content);
    workspace.put("one/AGENTS.md", b"agents");
    workspace.put("one/ignored.md", b"ignored");
    workspace.put("two/AGENTS.md", b"agents");
    let result = workspace.snapshot(Some(" one, ,two,one ")).unwrap();
    let record = serde_json::to_value(&result).unwrap();
    assert_eq!(record["schemaVersion"], 1);
    assert_eq!(record["externalFileCount"], 3);
    assert_eq!(record["roots"].as_array().unwrap().len(), 2);
    assert_eq!(
        result.roots[0].path,
        workspace.0.join("one").to_str().unwrap()
    );
    assert!(result.roots[0].prefix.starts_with("external/"));
    assert_ne!(result.roots[0].prefix, result.roots[1].prefix);
    assert_eq!(result.roots[0].file_count, 2);
    let source = Path::new(&result.source_directory);
    assert_eq!(
        fs::read(source.join("skill/focus-areas.md")).unwrap(),
        b"\xef\xbb\xbfskill\r\n"
    );
    assert_eq!(
        fs::read(
            source
                .join(&result.roots[0].prefix)
                .join(".github/instructions/custom.instructions.md")
        )
        .unwrap(),
        content
    );
    let empty = workspace.snapshot(Some(" , ")).unwrap();
    assert!(empty.roots.is_empty());
    assert_eq!(empty.external_file_count, 0);
    assert!(!source.join(&result.roots[0].prefix).exists());
}

#[test]
fn failures_preserve_published_snapshot() {
    let workspace = Workspace::new("failure");
    workspace.put("instructions/AGENTS.md", b"original");
    let before = workspace.snapshot(Some("instructions")).unwrap();
    let published = Path::new(&before.source_directory)
        .join(&before.roots[0].prefix)
        .join("AGENTS.md");
    assert!(workspace.snapshot(Some("missing")).is_err());
    assert!(workspace.snapshot(Some("skill/focus-areas.md")).is_err());
    fs::remove_file(workspace.0.join("skill/focus-areas.md")).unwrap();
    assert!(workspace.snapshot(Some("instructions")).is_err());
    assert_eq!(fs::read(published).unwrap(), b"original");
}

#[test]
fn invalid_base_and_skill_paths_cannot_replace_the_previous_snapshot() {
    let workspace = Workspace::new("invalid-inputs");
    workspace.put("instructions/AGENTS.md", b"original");
    let before = workspace.snapshot(Some("instructions")).unwrap();
    let session = workspace.0.join("session");
    let skill = workspace.0.join("skill");
    let relative = Path::new("relative");
    for (base, skill_root) in [
        (relative, skill.as_path()),
        (workspace.0.as_path(), relative),
    ] {
        let error = snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: &session,
                skill_root,
                user_instructions_only: false,
                directory_list: Some("instructions"),
                base_directory: base,
                repository_sources: None,
            },
            &NoWait,
        );
        assert!(error.is_err());
    }
    let published = Path::new(&before.source_directory)
        .join(&before.roots[0].prefix)
        .join("AGENTS.md");
    assert_eq!(fs::read(published).unwrap(), b"original");
}

#[test]
fn snapshot_identity_changes_and_failures_invalidate_previous_identities() {
    let workspace = Workspace::new("snapshot-identity");
    workspace.put("instructions/AGENTS.md", b"unchanged");
    let session = workspace.0.join("session");
    let first = workspace.snapshot(Some("instructions")).unwrap();
    assert!(snapshot_is_current(&session, &first.snapshot_identity));
    let second = workspace.snapshot(Some("instructions")).unwrap();
    assert_ne!(first.snapshot_identity, second.snapshot_identity);
    assert!(
        fs::read_dir(&session)
            .unwrap()
            .map(Result::unwrap)
            .any(|entry| entry.file_name().to_string_lossy().ends_with(".previous"))
    );
    assert!(!snapshot_is_current(&session, &first.snapshot_identity));
    assert!(snapshot_is_current(&session, &second.snapshot_identity));
    workspace.snapshot(Some("missing")).unwrap_err();
    assert!(!snapshot_is_current(&session, &second.snapshot_identity));
}

#[cfg(unix)]
#[test]
fn identity_binding_failure_restores_the_previous_snapshot() {
    let workspace = Workspace::new("identity-bind-failure");
    workspace.put("safe/AGENTS.md", b"original");
    workspace.put("unsupported/bad\\name.instructions.md", b"replacement");
    let session = workspace.0.join("session");
    let previous = workspace.snapshot(Some("safe")).unwrap();
    workspace.snapshot(Some("unsupported")).unwrap_err();
    let original = Path::new(&previous.source_directory)
        .join(&previous.roots[0].prefix)
        .join("AGENTS.md");
    assert_eq!(fs::read(original).unwrap(), b"original");
    assert!(!snapshot_is_current(&session, &previous.snapshot_identity));
}

#[test]
fn stages_explicit_repository_files_without_discovering_other_sources() {
    let workspace = Workspace::new("repository-files");
    workspace.put(
        "repository/.github/instructions/custom.instructions.md",
        b"\xef\xbb\xbfexact\r\n",
    );
    workspace.put("repository/AGENTS.md", b"not selected");
    let paths = [PathBuf::from(".github/instructions/custom.instructions.md")];
    let result = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &workspace.0.join("session"),
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: false,
            directory_list: None,
            base_directory: &workspace.0,
            repository_sources: Some(RepositoryInstructionSources {
                root: &workspace.0.join("repository"),
                paths: &paths,
            }),
        },
        &NoWait,
    )
    .unwrap();
    let snapshot = Path::new(&result.source_directory);
    let repository = result.repository_root.as_ref().unwrap();
    assert_eq!(
        repository.path,
        workspace.0.join("repository").to_str().unwrap()
    );
    assert_eq!(repository.file_count, 1);
    assert_eq!(
        fs::read(snapshot.join(&repository.prefix).join(&paths[0])).unwrap(),
        b"\xef\xbb\xbfexact\r\n"
    );
    assert!(!snapshot.join(&repository.prefix).join("AGENTS.md").exists());
    assert_eq!(result.external_file_count, 0);
    let identity: serde_json::Value = serde_json::from_slice(
        &fs::read(workspace.0.join("session/focus-area-source-identity.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(identity["schemaVersion"], 2);
    assert_eq!(identity["roots"].as_array().unwrap().len(), 0);
    assert_eq!(identity["repositoryRoot"]["prefix"], repository.prefix);
    assert!(snapshot_is_current(
        &workspace.0.join("session"),
        &result.snapshot_identity
    ));
}

#[test]
fn permits_only_verified_repository_files_inside_session_state() {
    let workspace = Workspace::new("managed-repository-files");
    let origin = workspace.0.join("origin");
    let session = workspace.0.join("session");
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(&session).unwrap();
    git(&origin, &["init", "--quiet"]);
    git(&origin, &["config", "user.email", "tests@example.invalid"]);
    git(&origin, &["config", "user.name", "Tests"]);
    workspace.put(
        "origin/.github/instructions/review.instructions.md",
        b"repository guidance\n",
    );
    workspace.put("origin/tracked.txt", b"first\n");
    git(&origin, &["add", "."]);
    git(&origin, &["commit", "--quiet", "-m", "first"]);
    let first_commit = git_stdout(&origin, &["rev-parse", "HEAD"]);
    workspace.put("origin/tracked.txt", b"second\n");
    git(&origin, &["add", "tracked.txt"]);
    git(&origin, &["commit", "--quiet", "-m", "second"]);
    let pinned_commit = git_stdout(&origin, &["rev-parse", "HEAD"]);
    let process = NativeProcess::new(&workspace.0);
    let record = prepare_source(
        &PrepareSourceOptions {
            session_state: &session,
            kind: SourceCheckoutKind::PinnedCommit,
            origin_repository_root: Some(&origin),
            source_root: None,
            pinned_commit: Some(&pinned_commit),
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &process,
        &NoWait,
    )
    .unwrap();
    assert!(record.managed_worktree);
    let source_root = session.join("source-worktree");
    assert_eq!(
        fs::canonicalize(&source_root).unwrap(),
        Path::new(&record.source_root)
    );
    let selected = [PathBuf::from(".github/instructions/review.instructions.md")];
    let snapshot = || {
        snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: &session,
                skill_root: &workspace.0.join("skill"),
                user_instructions_only: false,
                directory_list: None,
                base_directory: &workspace.0,
                repository_sources: Some(RepositoryInstructionSources {
                    root: &source_root,
                    paths: &selected,
                }),
            },
            &NoWait,
        )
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
    let sibling_error = snapshot_instruction_sources(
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
    .unwrap_err();
    assert_eq!(
        classification(&sibling_error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    workspace.put(
        "session/source-worktree/tracked.txt",
        b"dirty repository\n",
    );
    assert_eq!(
        classification(&snapshot().unwrap_err()),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    git(&source_root, &["checkout", "--", "tracked.txt"]);
    git(
        &source_root,
        &["checkout", "--quiet", "--detach", &first_commit],
    );
    assert_eq!(
        classification(&snapshot().unwrap_err()),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn rejects_repository_root_other_than_the_verified_source_root() {
    let workspace = Workspace::new("verified-repository-root");
    let origin = workspace.0.join("origin");
    let session = workspace.0.join("session");
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(&session).unwrap();
    git(&origin, &["init", "--quiet"]);
    git(&origin, &["config", "user.email", "tests@example.invalid"]);
    git(&origin, &["config", "user.name", "Tests"]);
    workspace.put("origin/AGENTS.md", b"pinned guidance\n");
    git(&origin, &["add", "AGENTS.md"]);
    git(&origin, &["commit", "--quiet", "-m", "fixture"]);
    let commit = git_stdout(&origin, &["rev-parse", "HEAD"]);
    let record = prepare_source(
        &PrepareSourceOptions {
            session_state: &session,
            kind: SourceCheckoutKind::PinnedCommit,
            origin_repository_root: Some(&origin),
            source_root: None,
            pinned_commit: Some(&commit),
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(&workspace.0),
        &NoWait,
    )
    .unwrap();
    let selected = [PathBuf::from("AGENTS.md")];
    let snapshot = |root: &Path| {
        snapshot_instruction_sources(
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
        .status()
        .unwrap();
    assert!(status.success(), "git {arguments:?} failed");
}

/// Reads one deterministic textual Git fixture result.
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

#[test]
fn repository_selection_order_does_not_change_source_provenance() {
    let workspace = Workspace::new("repository-order");
    workspace.put("repository/AGENTS.md", b"first");
    workspace.put("repository/nested/AGENTS.md", b"second");
    let root = workspace.0.join("repository");
    let snapshot = |paths: &[PathBuf]| {
        snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: &workspace.0.join("session"),
                skill_root: &workspace.0.join("skill"),
                user_instructions_only: false,
                directory_list: None,
                base_directory: &workspace.0,
                repository_sources: Some(RepositoryInstructionSources { root: &root, paths }),
            },
            &NoWait,
        )
        .unwrap()
    };
    let paths = [
        PathBuf::from("AGENTS.md"),
        PathBuf::from("nested/AGENTS.md"),
    ];
    let first = snapshot(&paths);
    let second = snapshot(&[paths[1].clone(), paths[0].clone()]);
    assert_eq!(
        first.repository_root.unwrap().prefix,
        second.repository_root.unwrap().prefix
    );
}

#[test]
fn rejects_ambiguous_and_escaping_repository_paths() {
    let workspace = Workspace::new("repository-invalid");
    workspace.put("repository/AGENTS.md", b"selected");
    let root = workspace.0.join("repository");
    let duplicate = [PathBuf::from("AGENTS.md"), PathBuf::from("AGENTS.md")];
    let parent = [PathBuf::from("../skill/focus-areas.md")];
    let empty = [PathBuf::new()];
    let ambiguous = [PathBuf::from("./AGENTS.md")];
    let absolute = [workspace.0.join("skill/focus-areas.md")];
    let session = workspace.0.join("session");
    for paths in [
        &[][..],
        &duplicate[..],
        &parent[..],
        &empty[..],
        &ambiguous[..],
        &absolute[..],
    ] {
        let previous = workspace.snapshot(None).unwrap();
        snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: &session,
                skill_root: &workspace.0.join("skill"),
                user_instructions_only: false,
                directory_list: None,
                base_directory: &workspace.0,
                repository_sources: Some(RepositoryInstructionSources { root: &root, paths }),
            },
            &NoWait,
        )
        .unwrap_err();
        assert!(!snapshot_is_current(&session, &previous.snapshot_identity));
    }
}

#[cfg(unix)]
#[test]
fn rejects_repository_symlinks_outside_the_root() {
    let workspace = Workspace::new("repository-link-escape");
    workspace.put("repository/AGENTS.md", b"selected");
    symlink(
        workspace.0.join("skill/focus-areas.md"),
        workspace.0.join("repository/escape.md"),
    )
    .unwrap();
    let paths = [PathBuf::from("escape.md")];
    snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &workspace.0.join("session"),
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: false,
            directory_list: None,
            base_directory: &workspace.0,
            repository_sources: Some(RepositoryInstructionSources {
                root: &workspace.0.join("repository"),
                paths: &paths,
            }),
        },
        &NoWait,
    )
    .unwrap_err();
}

#[test]
fn each_snapshot_attempt_invalidates_the_active_generation() {
    let workspace = Workspace::new("generation-invalidation");
    workspace.put("instructions/AGENTS.md", b"original");
    let session = workspace.0.join("session");
    workspace.snapshot(Some("instructions")).unwrap();

    let generation = begin_preparation(&session);
    workspace.snapshot(Some("instructions")).unwrap();
    let error =
        focus_area_generation::publish(&session, &generation.generation_id, &NoWait).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );

    let generation = begin_preparation(&session);
    workspace.snapshot(Some("missing")).unwrap_err();
    let error =
        focus_area_generation::publish(&session, &generation.generation_id, &NoWait).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );

    let active = workspace.snapshot(Some("instructions")).unwrap();
    let generation = begin_preparation(&session);
    workspace.put("repo/AGENTS.md", b"repository");
    let paths = [PathBuf::from("AGENTS.md")];
    let error = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: true,
            directory_list: Some("instructions"),
            base_directory: &workspace.0,
            repository_sources: Some(RepositoryInstructionSources {
                root: &workspace.0.join("repo"),
                paths: &paths,
            }),
        },
        &NoWait,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(!snapshot_is_current(&session, &active.snapshot_identity));
    let error =
        focus_area_generation::publish(&session, &generation.generation_id, &NoWait).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );

    workspace.snapshot(Some("instructions")).unwrap();
    let generation = begin_preparation(&session);
    snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: false,
            directory_list: Some("instructions"),
            base_directory: Path::new("relative"),
            repository_sources: None,
        },
        &NoWait,
    )
    .unwrap_err();
    let error =
        focus_area_generation::publish(&session, &generation.generation_id, &NoWait).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );

    workspace.snapshot(Some("instructions")).unwrap();
    let generation = begin_preparation(&session);
    snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: Path::new("relative"),
            user_instructions_only: false,
            directory_list: Some("instructions"),
            base_directory: &workspace.0,
            repository_sources: None,
        },
        &NoWait,
    )
    .unwrap_err();
    let error =
        focus_area_generation::publish(&session, &generation.generation_id, &NoWait).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );

    workspace.snapshot(Some("instructions")).unwrap();
    let generation = begin_preparation(&session);
    fs::remove_file(workspace.0.join("skill/focus-areas.md")).unwrap();
    workspace.snapshot(Some("instructions")).unwrap_err();
    let error =
        focus_area_generation::publish(&session, &generation.generation_id, &NoWait).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
}

#[test]
fn nested_session_is_excluded_across_repeated_snapshots() {
    let workspace = Workspace::new("nested-session");
    let source = workspace.put("guidance.instructions.md", b"guidance");
    let first = workspace.snapshot(Some(".")).unwrap();
    assert_eq!(first.external_file_count, 1);
    let second = workspace.snapshot(Some(".")).unwrap();
    assert_eq!(second.external_file_count, 1);
    fs::remove_file(source).unwrap();
    assert_eq!(
        workspace.snapshot(Some(".")).unwrap().external_file_count,
        0
    );
    assert_eq!(
        workspace.snapshot(Some(".")).unwrap().external_file_count,
        0
    );
}

/// Creates directory links without requiring Windows symbolic-link privileges.
#[cfg(any(unix, windows))]
fn link_directory(target: &Path, link: &Path) {
    #[cfg(unix)]
    symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        // Environment expansion keeps paths with spaces and shell metacharacters
        // inside quotes without interpreting their contents as command syntax.
        let output = Command::new("cmd")
            .args(["/D", "/S", "/V:OFF", "/C"])
            .env("SS_AI_TEST_LINK", link)
            .env("SS_AI_TEST_TARGET", target)
            .raw_arg("\"mklink /J \"%SS_AI_TEST_LINK%\" \"%SS_AI_TEST_TARGET%\"\"")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Cannot create junction: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Removes the link itself without deleting its target.
#[cfg(any(unix, windows))]
fn remove_directory_link(link: &Path) {
    #[cfg(unix)]
    fs::remove_file(link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(link).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn nested_directory_retarget_changes_source_provenance() {
    // Equal instruction bytes isolate origin-sensitive reuse. On Unix both
    // files also resolve to one target, while their parents have different
    // referenced guidance; source_prefix must therefore include the parent.
    let workspace = Workspace::new("nested-origin");
    let root = workspace.0.join("root");
    let common = workspace.put("root/shared/source.txt", b"See docs/rules.md\n");
    for (name, guidance) in [
        ("first", b"first".as_slice()),
        ("second", b"second".as_slice()),
    ] {
        workspace.put(&format!("root/{name}/docs/rules.md"), guidance);
        let instruction = root.join(name).join("AGENTS.md");
        #[cfg(unix)]
        symlink(&common, &instruction).unwrap();
        #[cfg(windows)]
        fs::copy(&common, &instruction).unwrap();
    }
    let alias = root.join("nested");
    link_directory(&root.join("first"), &alias);
    let paths = [PathBuf::from("nested/AGENTS.md")];
    let selected = || {
        snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: &workspace.0.join("selected-session"),
                skill_root: &workspace.0.join("skill"),
                user_instructions_only: false,
                directory_list: None,
                base_directory: &workspace.0,
                repository_sources: Some(RepositoryInstructionSources {
                    root: &root,
                    paths: &paths,
                }),
            },
            &NoWait,
        )
        .unwrap()
    };
    let external_before = workspace.snapshot(Some("root")).unwrap();
    let selected_before = selected();
    remove_directory_link(&alias);
    link_directory(&root.join("second"), &alias);
    let external_after = workspace.snapshot(Some("root")).unwrap();
    let selected_after = selected();
    assert_eq!(external_before.roots[0].path, external_after.roots[0].path);
    assert_ne!(
        external_before.roots[0].prefix,
        external_after.roots[0].prefix
    );
    let before = selected_before.repository_root.as_ref().unwrap();
    let after = selected_after.repository_root.as_ref().unwrap();
    assert_eq!(before.path, after.path);
    assert_ne!(before.prefix, after.prefix);
    remove_directory_link(&alias);
}

#[cfg(unix)]
#[test]
fn instruction_file_retarget_changes_source_provenance() {
    let workspace = Workspace::new("file-origin");
    workspace.put("root/first/source.txt", b"See docs/rules.md\n");
    workspace.put("root/second/source.txt", b"See docs/rules.md\n");
    workspace.put("root/first/docs/rules.md", b"first");
    workspace.put("root/second/docs/rules.md", b"second");
    let root = workspace.0.join("root");
    let alias = root.join("AGENTS.md");
    symlink(root.join("first/source.txt"), &alias).unwrap();
    let paths = [PathBuf::from("AGENTS.md")];
    let selected = || {
        snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: &workspace.0.join("selected-session"),
                skill_root: &workspace.0.join("skill"),
                user_instructions_only: false,
                directory_list: None,
                base_directory: &workspace.0,
                repository_sources: Some(RepositoryInstructionSources {
                    root: &root,
                    paths: &paths,
                }),
            },
            &NoWait,
        )
        .unwrap()
    };
    let external_before = workspace.snapshot(Some("root")).unwrap();
    let selected_before = selected();
    fs::remove_file(&alias).unwrap();
    symlink(root.join("second/source.txt"), &alias).unwrap();
    let external_after = workspace.snapshot(Some("root")).unwrap();
    let selected_after = selected();
    assert_ne!(
        external_before.roots[0].prefix,
        external_after.roots[0].prefix
    );
    assert_ne!(
        selected_before.repository_root.unwrap().prefix,
        selected_after.repository_root.unwrap().prefix
    );
}

#[cfg(unix)]
#[test]
fn resolved_non_unicode_origins_preserve_unicode_source_paths() {
    let workspace = Workspace::new("non-unicode-origin");
    let root = workspace.0.join("root");
    let target = root.join(OsString::from_vec(b"target-\xff".to_vec()));
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("AGENTS.md"), "guidance").unwrap();
    symlink(&target, root.join("nested")).unwrap();
    let external = workspace.snapshot(Some("root/nested")).unwrap();
    assert_eq!(external.external_file_count, 1);
    let paths = [PathBuf::from("nested/AGENTS.md")];
    let selected = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &workspace.0.join("selected-session"),
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: false,
            directory_list: None,
            base_directory: &workspace.0,
            repository_sources: Some(RepositoryInstructionSources {
                root: &root,
                paths: &paths,
            }),
        },
        &NoWait,
    )
    .unwrap();
    assert_eq!(selected.repository_root.unwrap().file_count, 1);
}

#[cfg(any(unix, windows))]
#[test]
fn follows_filesystem_root_links_and_preserves_configured_aliases() {
    let workspace = Workspace::new("root-links");
    workspace.put("root/AGENTS.md", b"root bytes");
    workspace.put("outside/nested.instructions.md", b"linked bytes");
    fs::create_dir(workspace.0.join("session")).unwrap();

    let filesystem_root: PathBuf = workspace
        .0
        .components()
        .take_while(|part| {
            matches!(
                part,
                std::path::Component::Prefix(_) | std::path::Component::RootDir
            )
        })
        .collect();
    assert!(filesystem_root.is_absolute());
    let root_link = workspace.0.join("filesystem-root");
    link_directory(&filesystem_root, &root_link);
    let alias = root_link.join(workspace.0.strip_prefix(&filesystem_root).unwrap());
    let configured = alias.join("root");
    let outside_link = workspace.0.join("root/linked");
    let session_link = workspace.0.join("root/session-alias");
    link_directory(&workspace.0.join("outside"), &outside_link);
    link_directory(&workspace.0.join("session"), &session_link);

    let configured_text = configured.to_str().unwrap();
    let first = workspace.snapshot(Some(configured_text)).unwrap();
    assert_eq!(first.roots[0].path, configured_text);
    assert_eq!(first.external_file_count, 2);
    let snapshot = Path::new(&first.source_directory).join(&first.roots[0].prefix);
    assert_eq!(fs::read(snapshot.join("AGENTS.md")).unwrap(), b"root bytes");
    assert_eq!(
        fs::read(snapshot.join("linked/nested.instructions.md")).unwrap(),
        b"linked bytes"
    );
    assert_eq!(
        workspace
            .snapshot(Some(configured_text))
            .unwrap()
            .external_file_count,
        2
    );

    let cycle = workspace.0.join("root/cycle");
    link_directory(&workspace.0.join("root"), &cycle);
    let error = workspace.snapshot(Some(configured_text)).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    remove_directory_link(&cycle);
    remove_directory_link(&session_link);
    remove_directory_link(&outside_link);
    remove_directory_link(&root_link);
}

#[cfg(windows)]
#[test]
fn snapshots_verbatim_drive_paths_without_losing_root_spelling() {
    let workspace = Workspace::new("verbatim-drive");
    workspace.put("root/AGENTS.md", b"verbatim bytes");
    let configured = fs::canonicalize(workspace.0.join("root")).unwrap();
    assert!(matches!(
        configured.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_))
    ));
    let text = configured.to_str().unwrap();
    let result = workspace.snapshot(Some(text)).unwrap();
    assert_eq!(result.roots[0].path, text);
    assert_eq!(result.external_file_count, 1);
    assert_eq!(
        fs::read(
            Path::new(&result.source_directory)
                .join(&result.roots[0].prefix)
                .join("AGENTS.md")
        )
        .unwrap(),
        b"verbatim bytes"
    );
}

/// Exercises bounded retries without waiting for real time to pass.
#[cfg(windows)]
struct ImmediateClock;

#[cfg(windows)]
impl Clock for ImmediateClock {
    fn now(&self) -> Timestamp {
        panic!("Snapshot discovery must not read the clock")
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        Ok(())
    }
}

#[cfg(windows)]
#[test]
fn locked_source_reaches_bounded_read_retry_without_replacing_snapshot() {
    let workspace = Workspace::new("locked-source");
    let source = workspace.put("root/AGENTS.md", b"original");
    let previous = workspace.snapshot(Some("root")).unwrap();
    let locked = fs::OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(&source)
        .unwrap();
    let error = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &workspace.0.join("session"),
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: false,
            directory_list: Some("root"),
            base_directory: &workspace.0,
            repository_sources: None,
        },
        &ImmediateClock,
    )
    .unwrap_err();
    assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Contention);
    drop(locked);
    assert_eq!(
        fs::read(
            Path::new(&previous.source_directory)
                .join(&previous.roots[0].prefix)
                .join("AGENTS.md")
        )
        .unwrap(),
        b"original"
    );
}

#[cfg(unix)]
#[test]
fn follows_links_excludes_session_aliases_and_detects_cycles() {
    let workspace = Workspace::new("links");
    workspace.put("root/instructions/AGENTS.md", b"actual");
    fs::create_dir(workspace.0.join("external")).unwrap();
    workspace.put("external/custom.instructions.md", b"linked");
    symlink(
        workspace.0.join("external"),
        workspace.0.join("root/linked"),
    )
    .unwrap();
    let first = workspace.snapshot(Some("root")).unwrap();
    assert_eq!(first.external_file_count, 2);
    assert_eq!(
        fs::read(
            Path::new(&first.source_directory)
                .join(&first.roots[0].prefix)
                .join("linked/custom.instructions.md")
        )
        .unwrap(),
        b"linked"
    );
    symlink(
        workspace.0.join("session/instruction-set-source/missing"),
        workspace.0.join("root/old-session"),
    )
    .unwrap();
    assert_eq!(
        workspace
            .snapshot(Some("root"))
            .unwrap()
            .external_file_count,
        2
    );
    symlink(workspace.0.join("root"), workspace.0.join("root/cycle")).unwrap();
    let error = workspace.snapshot(Some("root")).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    fs::remove_file(workspace.0.join("root/cycle")).unwrap();
    symlink(
        workspace.0.join("absent"),
        workspace.0.join("root/dangling"),
    )
    .unwrap();
    assert!(workspace.snapshot(Some("root")).is_err());
    assert_eq!(
        fs::read(
            Path::new(&first.source_directory)
                .join(&first.roots[0].prefix)
                .join("linked/custom.instructions.md")
        )
        .unwrap(),
        b"linked"
    );
}

#[cfg(unix)]
#[test]
fn follows_links_before_resolving_parent_components() {
    let workspace = Workspace::new("link-parent");
    workspace.put("outside/nested/placeholder", b"");
    workspace.put("outside/AGENTS.md", b"outside");
    fs::create_dir(workspace.0.join("root")).unwrap();
    symlink(
        workspace.0.join("outside/nested"),
        workspace.0.join("root/nested-alias"),
    )
    .unwrap();
    symlink("nested-alias/..", workspace.0.join("root/parent-alias")).unwrap();
    workspace.put("root/child/AGENTS.md", b"child");
    symlink("child", workspace.0.join("root/repeated-alias")).unwrap();
    symlink(
        "repeated-alias/../repeated-alias",
        workspace.0.join("root/repeated-path"),
    )
    .unwrap();
    let result = workspace.snapshot(Some("root")).unwrap();
    let copied = Path::new(&result.source_directory)
        .join(&result.roots[0].prefix)
        .join("parent-alias/AGENTS.md");
    assert_eq!(fs::read(copied).unwrap(), b"outside");
    let repeated = Path::new(&result.source_directory)
        .join(&result.roots[0].prefix)
        .join("repeated-path/AGENTS.md");
    assert_eq!(fs::read(repeated).unwrap(), b"child");
}

#[cfg(unix)]
#[test]
fn reports_a_direct_link_cycle_without_waiting() {
    let workspace = Workspace::new("direct-cycle");
    fs::create_dir(workspace.0.join("root")).unwrap();
    symlink("cycle", workspace.0.join("root/cycle")).unwrap();
    let error = workspace.snapshot(Some("root")).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn holds_exclusive_cache_lock_during_snapshot() {
    let workspace = Workspace::new("lock");
    let session = workspace.0.join("session");
    let lock_path = session.join("focus-area-cache-operation");
    let reader = ResourceLock::open(&lock_path, LockMode::Shared, &NoWait).unwrap();
    let (observed_tx, observed_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    thread::scope(move |scope| {
        let worker = scope.spawn(move || {
            let clock = PausedClock {
                observed: observed_tx,
                release: release_rx,
                paused: Cell::new(false),
            };
            snapshot_instruction_sources(
                &InstructionSourceOptions {
                    session_state: &workspace.0.join("session"),
                    skill_root: &workspace.0.join("skill"),
                    user_instructions_only: false,
                    directory_list: None,
                    base_directory: &workspace.0,
                    repository_sources: None,
                },
                &clock,
            )
        });
        observed_rx.recv().unwrap();
        assert!(!session.join("instruction-set-source").exists());
        drop(reader);
        release_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().unwrap().external_file_count, 0);
        assert!(lock_path.with_extension("lock").exists());
    });
}
