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
#[cfg(windows)]
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::Value;
use ss_ai_review_workflow::focus_area_consumer::load_verified_user_focus_areas;
use ss_ai_review_workflow::focus_area_generation;
use ss_ai_review_workflow::focus_area_map::{MapOperation, update as update_map};
use ss_ai_review_workflow::instruction_sources::{
    InstructionSourceMode, InstructionSourceOptions, InstructionSourceSnapshot,
    RepositoryInstructionSources, SNAPSHOT_RECORD_FILE, read_instruction_source_snapshot,
    snapshot_instruction_sources,
};
use ss_ai_review_workflow::learning::{
    self, ApprovedLearningChange, ApprovedLearningPlan, LearningProposal, LearningProposals,
    LearningSourceKind,
};
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_runtime::{Clock, LockMode, NativeProcess, ResourceLock, classification};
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
use tempfile::{Builder, TempDir};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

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

    assert_eq!(snapshot.mode, InstructionSourceMode::UserInstructionsOnly);
    assert_eq!(snapshot.external_file_count, 1);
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
    let snapshot = read_instruction_source_snapshot(session, &NoWait).unwrap();
    let identity = {
        let _lock = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &NoWait,
        )
        .unwrap();
        let identity = focus_area_generation::bind_restore_locked(
            session,
            Path::new(&snapshot.source_directory),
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

fn has_snapshot_transaction_directories(session: &Path) -> bool {
    fs::read_dir(session)
        .unwrap()
        .map(Result::unwrap)
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("instruction-set-source.")
        })
}

/// Retains a Windows directory handle across snapshot refreshes.
#[cfg(windows)]
struct DirectoryHandle {
    _file: fs::File,
}

/// Opens a directory with either strict deny-delete or watcher-compatible sharing.
#[cfg(windows)]
fn open_directory_handle(path: &Path, watcher: bool) -> DirectoryHandle {
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .share_mode(if watcher {
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        } else {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        })
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    DirectoryHandle {
        _file: options.open(path).unwrap(),
    }
}

#[cfg(windows)]
#[test]
fn source_refresh_allows_deny_delete_handles_on_session_and_prior_revision() {
    let workspace = Workspace::new("deny-delete-handles");
    let first = workspace.snapshot(None).unwrap();
    let session = workspace.0.join("session");
    let _session_handle = open_directory_handle(&session, false);
    let _revision_handle = open_directory_handle(Path::new(&first.source_directory), false);

    let second = workspace.snapshot(None).unwrap();

    assert_ne!(first.revision_id, second.revision_id);
    assert!(Path::new(&first.source_directory).is_dir());
    assert!(Path::new(&second.source_directory).is_dir());
}

#[cfg(windows)]
#[test]
fn source_refresh_preserves_watcher_compatible_directory_identities() {
    let workspace = Workspace::new("watcher-handles");
    let first = workspace.snapshot(None).unwrap();
    let session = workspace.0.join("session");
    let _session_handle = open_directory_handle(&session, true);
    let _revision_handle = open_directory_handle(Path::new(&first.source_directory), true);

    let second = workspace.snapshot(None).unwrap();

    assert_ne!(first.source_directory, second.source_directory);
    assert!(Path::new(&first.source_directory).is_dir());
    assert_eq!(
        fs::canonicalize(Path::new(&first.source_directory)).unwrap(),
        Path::new(&first.source_directory)
    );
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
            fs::write(&cache_identity, br#"{"schemaVersion":4,"key":null}"#).unwrap();
        }
        let path = session.join(incompatible);
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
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
fn incompatible_generation_seal_preserves_source_identity_during_snapshot_refresh() {
    let workspace = Workspace::new("incompatible-generation-seal");
    let session = workspace.0.join("session");
    workspace.snapshot(None).unwrap();
    let generation = begin_preparation(&session);
    let identity_path = session.join("focus-area-source-identity.json");
    let identity_before = fs::read(&identity_path).unwrap();
    fs::write(
        Path::new(&generation.session_state).join("generation-seal.json"),
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "generationId": generation.generation_id,
            "sealed": true,
            "publicationRevisionId": null
        }))
        .unwrap(),
    )
    .unwrap();

    let error = workspace.snapshot(None).unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(identity_path).unwrap(), identity_before);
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
            worktree_root_override: None,
            session_state: &session,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(&repository),
            pinned_commit: None,
            base_commit: None,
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
    let previous_snapshot = workspace.snapshot(None).unwrap();
    let session = workspace.0.join("session");
    let repository = workspace.0.join("repository");
    prepare_source(
        &PrepareSourceOptions {
            worktree_root_override: None,
            session_state: &session,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(&repository),
            pinned_commit: None,
            base_commit: None,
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

    assert!(snapshot_path.is_file());
    assert!(!snapshot_is_current(
        &session,
        &previous_snapshot.snapshot_identity
    ));
    assert_ne!(fs::read(generation_path).unwrap(), generation_before);
    let error =
        focus_area_generation::publish(&session, &generation.generation_id, &NoWait).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
}

#[test]
fn incompatible_snapshot_record_prevents_refresh_mutation() {
    let workspace = Workspace::new("snapshot-preflight");
    workspace.snapshot(None).unwrap();
    let session = workspace.0.join("session");
    let snapshot_path = session.join(SNAPSHOT_RECORD_FILE);
    let mut snapshot: Value = serde_json::from_slice(&fs::read(&snapshot_path).unwrap()).unwrap();
    snapshot["schemaVersion"] = serde_json::json!(3);
    fs::write(&snapshot_path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    let active_path = session.join(".focus-area-active.json");
    fs::write(&active_path, b"active sentinel").unwrap();
    let before_snapshot = fs::read(&snapshot_path).unwrap();
    let before_active = fs::read(&active_path).unwrap();

    let error = workspace.snapshot(None).unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&snapshot_path).unwrap(), before_snapshot);
    assert_eq!(fs::read(&active_path).unwrap(), before_active);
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
    let persisted =
        read_instruction_source_snapshot(&workspace.0.join("session"), &NoWait).unwrap();
    assert_eq!(persisted.snapshot_identity, result.snapshot_identity);
    assert_eq!(
        fs::read(workspace.0.join("session").join(SNAPSHOT_RECORD_FILE)).unwrap(),
        serde_json::to_vec(&result).unwrap()
    );
    let record = serde_json::to_value(&result).unwrap();
    assert_eq!(record["schemaVersion"], 2);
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
    assert!(source.join(&result.roots[0].prefix).exists());
    assert!(
        !Path::new(&empty.source_directory)
            .join(&result.roots[0].prefix)
            .exists()
    );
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
    assert_ne!(first.revision_id, second.revision_id);
    assert_ne!(first.source_directory, second.source_directory);
    assert!(Path::new(&first.source_directory).is_dir());
    assert!(!has_snapshot_transaction_directories(&session));
    assert!(!snapshot_is_current(&session, &first.snapshot_identity));
    assert!(snapshot_is_current(&session, &second.snapshot_identity));
    workspace.snapshot(Some("missing")).unwrap_err();
    assert!(!snapshot_is_current(&session, &second.snapshot_identity));
    assert!(session.join(SNAPSHOT_RECORD_FILE).is_file());
}

#[test]
fn snapshot_record_without_committed_identity_cannot_resurrect_a_revision() {
    let workspace = Workspace::new("uncommitted-snapshot-record");
    let session = workspace.0.join("session");
    let previous = workspace.snapshot(None).unwrap();
    let revision = "b1c2d3e4";
    let source = session.join("is").join(revision);
    fs::create_dir(&source).unwrap();
    fs::create_dir(source.join("skill")).unwrap();
    fs::write(source.join("skill/focus-areas.md"), b"orphan\n").unwrap();
    {
        let _lock = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &NoWait,
        )
        .unwrap();
        focus_area_generation::invalidate_snapshot_locked(&session, &NoWait).unwrap();
    }
    let uncommitted = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "snapshotIdentity": "epoch-orphan",
        "revisionId": revision,
        "sourceRelativeDir": format!("is/{revision}"),
        "sourceDirectory": fs::canonicalize(&source).unwrap(),
        "mode": "AllInstructions",
        "roots": [],
        "externalFileCount": 0,
        "repositoryFileCount": 0
    }))
    .unwrap();
    fs::write(session.join(SNAPSHOT_RECORD_FILE), uncommitted).unwrap();

    assert!(source.is_dir());
    assert!(!snapshot_is_current(&session, &previous.snapshot_identity));
    assert!(!snapshot_is_current(&session, "epoch-orphan"));
    assert!(
        ss_ai_review_workflow::instruction_sources::resolve_active_source_dir(&session, &NoWait)
            .is_err()
    );
    assert!(read_instruction_source_snapshot(&session, &NoWait).is_err());
}

#[test]
fn snapshot_record_rejects_unknown_fields_and_wrong_identity_schema() {
    let workspace = Workspace::new("snapshot-record-validation");
    workspace.snapshot(None).unwrap();
    let path = workspace.0.join("session").join(SNAPSHOT_RECORD_FILE);
    let valid: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();

    let mut unknown = valid.clone();
    unknown["legacySourceMappings"] = serde_json::json!({});
    fs::write(&path, serde_json::to_vec(&unknown).unwrap()).unwrap();
    assert!(read_instruction_source_snapshot(&workspace.0.join("session"), &NoWait).is_err());

    let mut wrong_version = valid;
    wrong_version["schemaVersion"] = serde_json::json!(3);
    fs::write(&path, serde_json::to_vec(&wrong_version).unwrap()).unwrap();
    assert!(read_instruction_source_snapshot(&workspace.0.join("session"), &NoWait).is_err());
}

#[test]
fn malformed_snapshot_record_is_classified_as_invalid_input() {
    let workspace = Workspace::new("malformed-snapshot-record");
    let session = workspace.0.join("session");
    fs::create_dir_all(&session).unwrap();
    fs::write(session.join(SNAPSHOT_RECORD_FILE), b"{malformed").unwrap();

    let error = read_instruction_source_snapshot(&session, &NoWait).unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        error
            .to_string()
            .contains("Invalid instruction source snapshot record")
    );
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
    assert!(session.join(SNAPSHOT_RECORD_FILE).is_file());
    assert!(!has_snapshot_transaction_directories(&session));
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
    let identity: Value = serde_json::from_slice(
        &fs::read(workspace.0.join("session/focus-area-source-identity.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(identity["schemaVersion"], 4);
    assert_eq!(identity["roots"].as_array().unwrap().len(), 0);
    assert_eq!(identity["repositoryRoot"]["prefix"], repository.prefix);
    assert!(snapshot_is_current(
        &workspace.0.join("session"),
        &result.snapshot_identity
    ));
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

#[cfg(windows)]
#[test]
fn repository_provenance_normalizes_nested_relative_path_separators() {
    let workspace = Workspace::new("repository-separator-provenance");
    workspace.put(
        "repository/.github/instructions/custom.instructions.md",
        b"instructions",
    );
    let repository = workspace.0.join("repository");
    let relative = PathBuf::from(".github/instructions/custom.instructions.md");
    let paths = [relative];
    let snapshot = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &workspace.0.join("session"),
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
    .unwrap();
    let proposals_path = workspace.0.join("session/learning-proposals.json");
    let proposals = LearningProposals {
        schema_version: 1,
        session_state: workspace.0.join("session").to_string_lossy().into_owned(),
        source_snapshot_path: workspace
            .0
            .join("session")
            .join(SNAPSHOT_RECORD_FILE)
            .to_string_lossy()
            .into_owned(),
        snapshot_identity: snapshot.snapshot_identity,
        reviewed_repository_path: None,
        skill_repository_path: None,
        proposals: vec![LearningProposal {
            proposal_id: "nested-repository-instruction".to_owned(),
            target_repository: Some(repository.to_string_lossy().into_owned()),
            target_file_path: repository
                .join(".github/instructions/custom.instructions.md")
                .to_string_lossy()
                .into_owned(),
            source_kind: LearningSourceKind::AuthorizedRepoInstructions,
            causal_rationale: "The instruction influenced the review.".to_owned(),
            minimal_edit: "Clarify the instruction.".to_owned(),
        }],
    };
    fs::write(&proposals_path, serde_json::to_vec(&proposals).unwrap()).unwrap();

    learning::validate_learning_proposals(&proposals_path, &NoWait).unwrap();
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
fn snapshot_refresh_seals_and_rejects_writes_to_the_superseded_generation() {
    let workspace = Workspace::new("generation-seal");
    workspace.put("instructions/AGENTS.md", b"original");
    let session = workspace.0.join("session");
    workspace.snapshot(Some("instructions")).unwrap();
    let superseded = begin_preparation(&session);
    let preparation = Path::new(&superseded.session_state);
    let seal = preparation.join("generation-seal.json");
    assert!(preparation.is_dir());
    assert!(!seal.exists());

    workspace.snapshot(Some("instructions")).unwrap();

    assert!(seal.is_file());
    let active: Value =
        serde_json::from_slice(&fs::read(session.join("focus-area-generation.json")).unwrap())
            .unwrap();
    assert!(active["generationId"].is_null());
    let error = update_map(
        preparation,
        &preparation.join("focus-area-map.json"),
        MapOperation::Append(
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 2,
                "categories": [],
                "chapters": []
            }))
            .unwrap(),
        ),
        &NoWait,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );

    let replacement = begin_preparation(&session);
    assert_ne!(replacement.generation_id, superseded.generation_id);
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
fn learning_authorizes_linked_instruction_repository_from_persisted_snapshot() {
    let workspace = Workspace::new("linked-learning");
    let configured_root = workspace.0.join("configured instructions");
    let instruction_repository = workspace.0.join("instruction repository");
    let unrelated_repository = workspace.0.join("unrelated repository");
    fs::create_dir_all(&configured_root).unwrap();
    fs::create_dir_all(instruction_repository.join(".git")).unwrap();
    fs::create_dir_all(unrelated_repository.join(".git")).unwrap();
    let original = instruction_repository.join("AGENTS.md");
    fs::write(&original, "Keep instructions actionable.\n").unwrap();
    fs::write(unrelated_repository.join("AGENTS.md"), "Unrelated.\n").unwrap();
    link_directory(
        &instruction_repository,
        &configured_root.join("linked repository"),
    );

    let snapshot = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &workspace.0.join("session"),
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: true,
            directory_list: Some(configured_root.to_str().unwrap()),
            base_directory: &workspace.0,
            repository_sources: None,
        },
        &NoWait,
    )
    .unwrap();
    let proposals_path = workspace.0.join("session/learning-proposals.json");
    let proposals = LearningProposals {
        schema_version: 1,
        session_state: workspace.0.join("session").to_string_lossy().into_owned(),
        source_snapshot_path: workspace
            .0
            .join("session")
            .join(SNAPSHOT_RECORD_FILE)
            .to_string_lossy()
            .into_owned(),
        snapshot_identity: snapshot.snapshot_identity,
        reviewed_repository_path: None,
        skill_repository_path: None,
        proposals: vec![LearningProposal {
            proposal_id: "linked-instruction".to_owned(),
            target_repository: Some(instruction_repository.to_string_lossy().into_owned()),
            target_file_path: original.to_string_lossy().into_owned(),
            source_kind: LearningSourceKind::UserInstructions,
            causal_rationale: "The linked instruction caused the review outcome.".to_owned(),
            minimal_edit: "Clarify the expected behavior.".to_owned(),
        }],
    };
    let mut proposal_document = serde_json::to_value(&proposals).unwrap();
    proposal_document["proposals"][0]["sourcePath"] = Value::String(
        Path::new(&snapshot.source_directory)
            .join(&snapshot.roots[0].prefix)
            .join("linked repository/AGENTS.md")
            .to_string_lossy()
            .into_owned(),
    );
    fs::write(
        &proposals_path,
        serde_json::to_vec(&proposal_document).unwrap(),
    )
    .unwrap();
    let validated = learning::validate_learning_proposals(&proposals_path, &NoWait).unwrap();
    let proposal = &validated.proposals.proposals[0];
    let plan_path = workspace.0.join("session/approved-learning-plan.json");
    let mut plan = ApprovedLearningPlan {
        schema_version: 1,
        proposals_path: proposals_path.to_string_lossy().into_owned(),
        proposals_sha256: validated.proposals_sha256,
        approved: vec![ApprovedLearningChange {
            proposal_id: proposal.proposal_id.clone(),
            proposal_sha256: validated.proposal_sha256[0].1.clone(),
            target_repository: instruction_repository.to_string_lossy().into_owned(),
            target_file_path: original.to_string_lossy().into_owned(),
            approved_edit: proposal.minimal_edit.clone(),
            user_adjusted: false,
            user_adjustment_summary: None,
        }],
    };
    fs::write(&plan_path, serde_json::to_vec(&plan).unwrap()).unwrap();
    assert!(learning::validate_learning_plan(&plan_path, &NoWait).is_ok());

    plan.approved[0].target_repository = unrelated_repository.to_string_lossy().into_owned();
    plan.approved[0].target_file_path = unrelated_repository
        .join("AGENTS.md")
        .to_string_lossy()
        .into_owned();
    plan.approved[0].user_adjusted = true;
    plan.approved[0].user_adjustment_summary =
        Some("The user selected an unrelated repository.".to_owned());
    fs::write(&plan_path, serde_json::to_vec(&plan).unwrap()).unwrap();
    assert!(learning::validate_learning_plan(&plan_path, &NoWait).is_err());
}

#[cfg(any(unix, windows))]
#[test]
fn learning_plan_rejects_retargeted_repository_authorizations() {
    for source_kind in [
        LearningSourceKind::ReviewedRepo,
        LearningSourceKind::Skill,
        LearningSourceKind::AuthorizedRepoInstructions,
    ] {
        let workspace = Workspace::new("retargeted-learning");
        let session = workspace.0.join("session");
        let skill = workspace.0.join("skill");
        let first_repository = workspace.0.join("first-repository");
        let second_repository = workspace.0.join("second-repository");
        let alias = workspace.0.join("repository-alias");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("focus-areas.md"), b"fixture\n").unwrap();
        for repository in [&first_repository, &second_repository] {
            fs::create_dir_all(repository.join(".git")).unwrap();
            fs::write(repository.join("AGENTS.md"), b"Keep findings actionable.\n").unwrap();
        }
        link_directory(&first_repository, &alias);

        let selected_paths = [PathBuf::from("AGENTS.md")];
        let repository_sources = (source_kind == LearningSourceKind::AuthorizedRepoInstructions)
            .then_some(RepositoryInstructionSources {
                root: &alias,
                paths: &selected_paths,
            });
        let snapshot = snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: &session,
                skill_root: &skill,
                user_instructions_only: false,
                directory_list: None,
                base_directory: &workspace.0,
                repository_sources,
            },
            &NoWait,
        )
        .unwrap();
        let proposals = LearningProposals {
            schema_version: 1,
            session_state: session.to_string_lossy().into_owned(),
            source_snapshot_path: session
                .join(SNAPSHOT_RECORD_FILE)
                .to_string_lossy()
                .into_owned(),
            snapshot_identity: snapshot.snapshot_identity,
            reviewed_repository_path: (source_kind == LearningSourceKind::ReviewedRepo)
                .then(|| alias.to_string_lossy().into_owned()),
            skill_repository_path: (source_kind == LearningSourceKind::Skill)
                .then(|| alias.to_string_lossy().into_owned()),
            proposals: vec![LearningProposal {
                proposal_id: "retargeted-repository".to_owned(),
                target_repository: Some(alias.to_string_lossy().into_owned()),
                target_file_path: alias.join("AGENTS.md").to_string_lossy().into_owned(),
                source_kind,
                causal_rationale: "The repository guidance caused the review outcome.".to_owned(),
                minimal_edit: "Clarify the expected assertion.".to_owned(),
            }],
        };
        let proposals_path = session.join("learning-proposals.json");
        fs::write(&proposals_path, serde_json::to_vec(&proposals).unwrap()).unwrap();
        let validated = learning::validate_learning_proposals(&proposals_path, &NoWait).unwrap();
        let plan_path = session.join("approved-learning-plan.json");
        let proposal = &validated.proposals.proposals[0];
        let plan = ApprovedLearningPlan {
            schema_version: 1,
            proposals_path: proposals_path.to_string_lossy().into_owned(),
            proposals_sha256: validated.proposals_sha256,
            approved: vec![ApprovedLearningChange {
                proposal_id: proposal.proposal_id.clone(),
                proposal_sha256: validated.proposal_sha256[0].1.clone(),
                target_repository: proposal.target_repository.clone().unwrap(),
                target_file_path: proposal.target_file_path.clone(),
                approved_edit: proposal.minimal_edit.clone(),
                user_adjusted: false,
                user_adjustment_summary: None,
            }],
        };
        fs::write(&plan_path, serde_json::to_vec(&plan).unwrap()).unwrap();
        assert!(learning::validate_learning_plan(&plan_path, &NoWait).is_ok());

        remove_directory_link(&alias);
        link_directory(&second_repository, &alias);
        assert!(learning::validate_learning_plan(&plan_path, &NoWait).is_err());
    }
}

#[test]
fn learning_skips_empty_roots_before_authorizing_a_populated_root() {
    let workspace = Workspace::new("empty-root-learning");
    fs::create_dir_all(workspace.0.join("empty")).unwrap();
    let repository = workspace.0.join("repository");
    fs::create_dir_all(repository.join(".git")).unwrap();
    let original = workspace.put("repository/AGENTS.md", b"Keep instructions actionable.\n");
    let snapshot = workspace.snapshot(Some("empty,repository")).unwrap();
    assert_eq!(snapshot.roots[0].file_count, 0);
    assert_eq!(snapshot.roots[1].file_count, 1);

    let proposals_path = workspace.0.join("session/learning-proposals.json");
    let proposals = LearningProposals {
        schema_version: 1,
        session_state: workspace.0.join("session").to_string_lossy().into_owned(),
        source_snapshot_path: workspace
            .0
            .join("session")
            .join(SNAPSHOT_RECORD_FILE)
            .to_string_lossy()
            .into_owned(),
        snapshot_identity: snapshot.snapshot_identity,
        reviewed_repository_path: None,
        skill_repository_path: None,
        proposals: vec![LearningProposal {
            proposal_id: "empty-root".to_owned(),
            target_repository: Some(repository.to_string_lossy().into_owned()),
            target_file_path: original.to_string_lossy().into_owned(),
            source_kind: LearningSourceKind::UserInstructions,
            causal_rationale: "The persisted populated root caused the outcome.".to_owned(),
            minimal_edit: "Make the expected behavior explicit.".to_owned(),
        }],
    };
    fs::write(&proposals_path, serde_json::to_vec(&proposals).unwrap()).unwrap();
    let validated = learning::validate_learning_proposals(&proposals_path, &NoWait).unwrap();
    let proposal = &validated.proposals.proposals[0];
    let plan_path = workspace.0.join("session/approved-learning-plan.json");
    let plan = ApprovedLearningPlan {
        schema_version: 1,
        proposals_path: proposals_path.to_string_lossy().into_owned(),
        proposals_sha256: validated.proposals_sha256,
        approved: vec![ApprovedLearningChange {
            proposal_id: proposal.proposal_id.clone(),
            proposal_sha256: validated.proposal_sha256[0].1.clone(),
            target_repository: repository.to_string_lossy().into_owned(),
            target_file_path: original.to_string_lossy().into_owned(),
            approved_edit: proposal.minimal_edit.clone(),
            user_adjusted: false,
            user_adjustment_summary: None,
        }],
    };
    fs::write(&plan_path, serde_json::to_vec(&plan).unwrap()).unwrap();

    learning::validate_learning_plan(&plan_path, &NoWait).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn learning_rejects_a_link_retargeted_to_an_identical_repository() {
    let workspace = Workspace::new("retargeted-learning");
    let configured_root = workspace.0.join("configured instructions");
    let first_repository = workspace.0.join("first repository");
    let second_repository = workspace.0.join("second repository");
    fs::create_dir_all(&configured_root).unwrap();
    fs::create_dir_all(first_repository.join(".git")).unwrap();
    fs::create_dir_all(second_repository.join(".git")).unwrap();
    let content = b"Keep instructions actionable.\n";
    let first = first_repository.join("AGENTS.md");
    let second = second_repository.join("AGENTS.md");
    fs::write(&first, content).unwrap();
    fs::write(&second, content).unwrap();
    let link = configured_root.join("linked repository");
    link_directory(&first_repository, &link);
    let snapshot = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &workspace.0.join("session"),
            skill_root: &workspace.0.join("skill"),
            user_instructions_only: true,
            directory_list: Some(configured_root.to_str().unwrap()),
            base_directory: &workspace.0,
            repository_sources: None,
        },
        &NoWait,
    )
    .unwrap();

    let proposals_path = workspace.0.join("session/learning-proposals.json");
    let proposals = LearningProposals {
        schema_version: 1,
        session_state: workspace.0.join("session").to_string_lossy().into_owned(),
        source_snapshot_path: workspace
            .0
            .join("session")
            .join(SNAPSHOT_RECORD_FILE)
            .to_string_lossy()
            .into_owned(),
        snapshot_identity: snapshot.snapshot_identity,
        reviewed_repository_path: None,
        skill_repository_path: None,
        proposals: vec![LearningProposal {
            proposal_id: "retargeted-instruction".to_owned(),
            target_repository: Some(first_repository.to_string_lossy().into_owned()),
            target_file_path: first.to_string_lossy().into_owned(),
            source_kind: LearningSourceKind::UserInstructions,
            causal_rationale: "The linked instruction caused the review outcome.".to_owned(),
            minimal_edit: "Clarify the expected behavior.".to_owned(),
        }],
    };
    let mut proposal_document = serde_json::to_value(&proposals).unwrap();
    proposal_document["proposals"][0]["sourcePath"] = Value::String(
        Path::new(&snapshot.source_directory)
            .join(&snapshot.roots[0].prefix)
            .join("linked repository/AGENTS.md")
            .to_string_lossy()
            .into_owned(),
    );
    fs::write(
        &proposals_path,
        serde_json::to_vec(&proposal_document).unwrap(),
    )
    .unwrap();
    let validated = learning::validate_learning_proposals(&proposals_path, &NoWait).unwrap();
    let proposal = &validated.proposals.proposals[0];
    remove_directory_link(&link);
    link_directory(&second_repository, &link);
    let plan_path = workspace.0.join("session/approved-learning-plan.json");
    let plan = ApprovedLearningPlan {
        schema_version: 1,
        proposals_path: proposals_path.to_string_lossy().into_owned(),
        proposals_sha256: validated.proposals_sha256,
        approved: vec![ApprovedLearningChange {
            proposal_id: proposal.proposal_id.clone(),
            proposal_sha256: validated.proposal_sha256[0].1.clone(),
            target_repository: second_repository.to_string_lossy().into_owned(),
            target_file_path: second.to_string_lossy().into_owned(),
            approved_edit: proposal.minimal_edit.clone(),
            user_adjusted: true,
            user_adjustment_summary: Some(
                "The user selected the retargeted instruction repository.".to_owned(),
            ),
        }],
    };
    fs::write(&plan_path, serde_json::to_vec(&plan).unwrap()).unwrap();

    let error = learning::validate_learning_plan(&plan_path, &NoWait).unwrap_err();
    assert!(
        error.to_string().contains("provenance"),
        "unexpected error: {error}"
    );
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
        Path::new(&first.source_directory).join("missing"),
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
        assert!(!session.join("is").exists());
        drop(reader);
        release_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().unwrap().external_file_count, 0);
        assert!(lock_path.with_extension("lock").exists());
    });
}
