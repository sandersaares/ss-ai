//! Integration coverage for durable local audit operations.
#![allow(
    clippy::assertions_on_result_states,
    clippy::indexing_slicing,
    reason = "Tests use fixed fixture shapes and assert operation failures directly"
)]

#[cfg(windows)]
use std::cell::RefCell;
use std::fs;
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json, to_vec};
use ss_ai_review_workflow::audit::{
    add_decision, add_decisions, add_feedback, add_shard_decisions, get_feedback, last_decision,
    poll_classification, prepare_classification_shards, read_decisions, set_merge_approval,
    set_merge_approval_from_files, test_merge_approval,
};
use ss_ai_review_workflow::dispatch_ledger::{ClaimItem, DispatchPool};
use ss_ai_review_workflow::workflow_plan::DecisionValue;
use ss_ai_review_workflow::{
    classification_shards, dispatch_ledger, review_test_support, workflow_plan,
};
use ss_ai_runtime::{Clock, FileTransaction, SystemClock, caused_by, classification, fail};
use tempfile::{Builder, TempDir};

/// Keeps non-concurrent tests independent of wall time and contention delays.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::Contention,
            "Unexpected lock contention",
        ))
    }
}

/// Opens the freshly created pass directory while publication is contending.
#[cfg(windows)]
struct PublicationHandleClock<'a> {
    pass: &'a Path,
    share_delete: bool,
    handles: RefCell<Vec<fs::File>>,
}

#[cfg(windows)]
impl Clock for PublicationHandleClock<'_> {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        let mut handles = self.handles.borrow_mut();
        if handles.is_empty() {
            handles.push(open_directory_handle(self.pass, self.share_delete));
        }
        Ok(())
    }
}

/// Reports worker progress through the same ordered contention channel.
#[derive(Debug)]
enum ControlledContentionEvent {
    Waiting(usize),
    Complete(usize, Result<(), String>),
}

/// Lets a test release a real lock after one deterministic contention signal.
struct ControlledContentionClock {
    /// Distinguishes this worker when several operations contend together.
    index: usize,
    /// One-shot notification consumed by the parent test thread.
    contended: Sender<ControlledContentionEvent>,
    /// Parent-controlled permission to retry.
    retry: Mutex<Receiver<()>>,
}

impl Clock for ControlledContentionClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        self.contended
            .send(ControlledContentionEvent::Waiting(self.index))
            .map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot signal controlled contention",
                    error,
                )
            })?;
        self.retry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv()
            .map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot receive controlled retry permission",
                    error,
                )
                .into()
            })
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires native file locks and threads")]
fn classification_preparation_and_commit_wait_for_controlled_locks() {
    let workspace = Workspace::new("classification-contention");
    let clock = SystemClock::default();
    let (review_manifest, scope) = shard_fixture(&workspace, &clock);
    let artifact = workspace.put(
        "findings.json",
        &json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":[finding("F-1","a.rs")],
            "removed":[]
        }),
    );
    let decisions = workspace.path("audit-decisions.json");
    let output = workspace.path("classification");
    fs::create_dir_all(&output).unwrap();

    let active = FileTransaction::open(&output.join("active-pass.json"), &clock).unwrap();
    let (contended_tx, contended_rx) = mpsc::channel();
    let (retry_tx, retry_rx) = mpsc::channel();
    let prepared = std::thread::spawn({
        let decisions = decisions.clone();
        let output = output.clone();
        move || {
            let clock = ControlledContentionClock {
                index: 0,
                contended: contended_tx,
                retry: Mutex::new(retry_rx),
            };
            classification_shards::prepare(
                scope.parent().unwrap().parent().unwrap(),
                &artifact,
                &decisions,
                &review_manifest,
                &scope,
                None,
                &output,
                NonZeroUsize::new(20).unwrap(),
                NonZeroUsize::new(65_536).unwrap(),
                &clock,
            )
        }
    });
    contended_rx.recv().unwrap();
    drop(active);
    retry_tx.send(()).unwrap();
    let prepared = prepared.join().unwrap().unwrap();
    let manifest = output.join("pass-001").join("manifest.json");
    confirm_shard_terminated(&manifest, "shard-001", &clock);
    let staging = PathBuf::from(
        prepared["shards"][0]["stagingDecisionPath"]
            .as_str()
            .unwrap(),
    );
    let draft = workspace.path("draft.json");
    fs::write(
        &draft,
        to_vec(&json!({
            "schemaVersion":1,
            "decisions":[{"findingId":"F-1","decision":"needs-audit","reason":"Review required"}]
        }))
        .unwrap(),
    )
    .unwrap();
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        &staging,
        &draft,
        Some(&manifest),
        Some("shard-001"),
        false,
        &clock,
    )
    .unwrap();

    let journal = FileTransaction::open(&decisions, &clock).unwrap();
    let (contended_tx, contended_rx) = mpsc::channel();
    let (retry_tx, retry_rx) = mpsc::channel();
    let committed = std::thread::spawn({
        move || {
            let clock = ControlledContentionClock {
                index: 0,
                contended: contended_tx,
                retry: Mutex::new(retry_rx),
            };
            add_shard_decisions(
                &decisions,
                &staging,
                &manifest,
                "shard-001",
                false,
                "2026-02-01T00:00:00Z",
                &clock,
            )
        }
    });
    contended_rx.recv().unwrap();
    drop(journal);
    retry_tx.send(()).unwrap();
    assert_eq!(
        committed.join().unwrap().unwrap()["recorded"],
        json!(["F-1"])
    );
}

#[test]
#[cfg(unix)]
fn shard_commit_publishes_through_a_journal_alias_to_its_target() {
    let workspace = Workspace::new("classification-journal-alias");
    let clock = FixedClock;
    let prepared = prepare_single_shard(&workspace, &clock);
    confirm_shard_terminated(&prepared.manifest, "shard-001", &clock);
    fs::write(
        &prepared.decisions,
        to_vec(&json!({"schemaVersion":1,"decisions":[]})).unwrap(),
    )
    .unwrap();
    let journal_alias = workspace.path("journal-alias.json");
    symlink(&prepared.decisions, &journal_alias).unwrap();
    write_single_shard_plan(
        &workspace,
        &prepared,
        &json!({"findingId":"F-1","decision":"needs-audit","reason":"Review required"}),
        &clock,
    );
    add_shard_decisions(
        &journal_alias,
        &prepared.staging,
        &prepared.manifest,
        "shard-001",
        false,
        "2026-02-01T00:00:00Z",
        &clock,
    )
    .unwrap();

    assert!(
        fs::symlink_metadata(&journal_alias)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        read_decisions(&prepared.decisions, &clock).unwrap()["decisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn classification_preparation_rejects_absent_pass_output_aliases() {
    for output_name in ["manifest.json", "shard-001.json"] {
        let workspace = Workspace::new(&format!("classification-alias-{output_name}"));
        let clock = FixedClock;
        let (review_manifest, scope) = shard_fixture(&workspace, &clock);
        let artifact = workspace.put(
            "findings.json",
            &json!({
                "schemaVersion":1,
                "kind":"consolidated",
                "findings":[finding("F-1","a.rs")],
                "removed":[]
            }),
        );
        let output = workspace.path("classification");
        fs::create_dir_all(&output).unwrap();
        let pass_directory = output.join("pass-001");
        let decisions = pass_directory.join(output_name);

        let result = classification_shards::prepare(
            scope.parent().unwrap().parent().unwrap(),
            &artifact,
            &decisions,
            &review_manifest,
            &scope,
            None,
            &output,
            NonZeroUsize::new(20).unwrap(),
            NonZeroUsize::new(65_536).unwrap(),
            &clock,
        );

        assert!(result.is_err(), "{output_name}");
        assert!(!output.join("active-pass.json").exists(), "{output_name}");
        assert!(
            !pass_directory.join("manifest.json").exists(),
            "{output_name}"
        );
        assert!(
            !pass_directory.join("shard-001.json").exists(),
            "{output_name}"
        );
    }
}

#[test]
fn classification_preparation_rejects_mixed_case_absent_pass_output_aliases() {
    for output_name in ["MANIFEST.JSON", "SHARD-001.JSON"] {
        let workspace = Workspace::new(&format!("classification-case-alias-{output_name}"));
        if !directory_is_case_insensitive(workspace.0.path()) {
            continue;
        }
        let clock = FixedClock;
        let (review_manifest, scope) = shard_fixture(&workspace, &clock);
        let artifact = workspace.put(
            "findings.json",
            &json!({
                "schemaVersion":1,
                "kind":"consolidated",
                "findings":[finding("F-1","a.rs")],
                "removed":[]
            }),
        );
        let output = workspace.path(&format!("classification-{output_name}"));
        fs::create_dir_all(&output).unwrap();
        let pass_directory = output.join("pass-001");
        let decisions = pass_directory.join(output_name);

        let result = classification_shards::prepare(
            scope.parent().unwrap().parent().unwrap(),
            &artifact,
            &decisions,
            &review_manifest,
            &scope,
            None,
            &output,
            NonZeroUsize::new(20).unwrap(),
            NonZeroUsize::new(65_536).unwrap(),
            &clock,
        );

        assert!(result.is_err(), "{output_name}");
        assert!(!output.join("active-pass.json").exists(), "{output_name}");
        assert!(
            !pass_directory.join("manifest.json").exists(),
            "{output_name}"
        );
        assert!(
            !pass_directory.join("shard-001.json").exists(),
            "{output_name}"
        );
    }
}

#[test]
fn shard_commit_rejects_source_refresh_after_preparation() {
    let workspace = Workspace::new("classification-source-refresh");
    let clock = FixedClock;
    let prepared = prepare_single_shard(&workspace, &clock);
    confirm_shard_terminated(&prepared.manifest, "shard-001", &clock);
    write_single_shard_plan(
        &workspace,
        &prepared,
        &json!({"findingId":"F-1","decision":"needs-audit","reason":"Review required"}),
        &clock,
    );
    let source_path = prepared
        .scope
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("review-source.json");
    let mut source: Value = serde_json::from_slice(&fs::read(&source_path).unwrap()).unwrap();
    source["generation"] = json!(2);
    fs::write(&source_path, to_vec(&source).unwrap()).unwrap();

    assert!(
        add_shard_decisions(
            &prepared.decisions,
            &prepared.staging,
            &prepared.manifest,
            "shard-001",
            false,
            "2026-02-01T00:00:00Z",
            &clock,
        )
        .is_err()
    );
    assert!(!prepared.decisions.exists());
}

/// Detects case-insensitive lookup in the actual temporary directory.
fn directory_is_case_insensitive(path: &Path) -> bool {
    let probe = path.join("case-probe");
    fs::write(&probe, b"probe").unwrap();
    path.join("CASE-PROBE").try_exists().unwrap()
}

#[test]
fn shard_commit_rejects_a_missing_dispatch_ledger() {
    let workspace = Workspace::new("classification-missing-ledger");
    let clock = FixedClock;
    let prepared = prepare_single_shard(&workspace, &clock);
    write_single_shard_plan(
        &workspace,
        &prepared,
        &json!({"findingId":"F-1","decision":"needs-audit","reason":"Review required"}),
        &clock,
    );
    fs::remove_file(prepared.output.join("dispatch-ledger.json")).unwrap();

    let error = add_shard_decisions(
        &prepared.decisions,
        &prepared.staging,
        &prepared.manifest,
        "shard-001",
        false,
        "2026-02-01T00:00:00Z",
        &clock,
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
}

#[test]
fn shard_commit_rejects_incompatible_dispatch_ledgers_without_changing_files() {
    for incompatible_field in ["schemaVersion", "poolKind"] {
        let workspace = Workspace::new(&format!("classification-{incompatible_field}"));
        let clock = FixedClock;
        let prepared = prepare_single_shard(&workspace, &clock);
        confirm_shard_terminated(&prepared.manifest, "shard-001", &clock);
        write_single_shard_plan(
            &workspace,
            &prepared,
            &json!({"findingId":"F-1","decision":"needs-audit","reason":"Review required"}),
            &clock,
        );
        let initial_journal = to_vec(&json!({"schemaVersion":1,"decisions":[]})).unwrap();
        fs::write(&prepared.decisions, &initial_journal).unwrap();
        let ledger_path = prepared.output.join("dispatch-ledger.json");
        let mut ledger: Value = serde_json::from_slice(&fs::read(&ledger_path).unwrap()).unwrap();
        match incompatible_field {
            "schemaVersion" => ledger["schemaVersion"] = json!(1),
            "poolKind" => ledger["poolKind"] = json!("writeups"),
            _ => unreachable!(),
        }
        fs::write(&ledger_path, to_vec(&ledger).unwrap()).unwrap();
        let initial_ledger = fs::read(&ledger_path).unwrap();

        let error = add_shard_decisions(
            &prepared.decisions,
            &prepared.staging,
            &prepared.manifest,
            "shard-001",
            false,
            "2026-02-01T00:00:00Z",
            &clock,
        )
        .unwrap_err();

        assert_eq!(
            classification(&error),
            if incompatible_field == "schemaVersion" {
                ss_ai_runtime::ErrorKind::InvalidInput
            } else {
                ss_ai_runtime::ErrorKind::InvalidState
            },
            "{incompatible_field}"
        );
        assert_eq!(
            fs::read(&prepared.decisions).unwrap(),
            initial_journal,
            "{incompatible_field}"
        );
        assert_eq!(
            fs::read(&ledger_path).unwrap(),
            initial_ledger,
            "{incompatible_field}"
        );
    }
}

#[test]
fn classification_preparation_rejects_mismatched_scope_without_activation() {
    let workspace = Workspace::new("classification-scope-mismatch");
    let clock = FixedClock;
    let (review_manifest, scope) = shard_fixture(&workspace, &clock);
    let mismatched_scope = workspace.path("other-scope.md");
    fs::write(&mismatched_scope, "# Different scope\n").unwrap();
    let artifact = workspace.put(
        "findings.json",
        &json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":[finding("F-1","a.rs")],
            "removed":[]
        }),
    );
    let output = workspace.path("classification");
    fs::create_dir_all(&output).unwrap();

    let error = prepare_classification_shards(
        scope.parent().unwrap().parent().unwrap(),
        &artifact,
        &workspace.path("audit-decisions.json"),
        &review_manifest,
        &mismatched_scope,
        None,
        &output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("scope conflicts"));
    assert!(!output.join("active-pass.json").exists());
}

#[test]
fn classification_first_pass_recovers_from_ledger_published_before_activation() {
    let workspace = Workspace::new("classification-interrupted-first-pass");
    let clock = FixedClock;
    let prepared = prepare_single_shard(&workspace, &clock);
    let active_path = prepared.output.join("active-pass.json");
    let ledger_path = prepared.output.join("dispatch-ledger.json");
    let pass_directory = prepared.output.join("pass-001");

    fs::remove_file(&active_path).unwrap();
    assert!(ledger_path.is_file());

    let retried = classification_shards::prepare(
        prepared.scope.parent().unwrap().parent().unwrap(),
        &prepared.artifact,
        &prepared.decisions,
        &prepared.review_manifest,
        &prepared.scope,
        None,
        &prepared.output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap();
    let retried_manifest = PathBuf::from(retried["shards"][0]["shardInputPath"].as_str().unwrap())
        .parent()
        .unwrap()
        .join("manifest.json");
    let active: Value = serde_json::from_slice(&fs::read(&active_path).unwrap()).unwrap();
    let ledger: Value = serde_json::from_slice(&fs::read(&ledger_path).unwrap()).unwrap();
    assert_eq!(active["manifestPath"], json!(retried_manifest));
    assert_eq!(ledger["authorityPath"], json!(retried_manifest));
    assert_eq!(ledger["passId"], json!("pass-002"));
    assert_eq!(ledger["batches"], json!([]));
    assert!(pass_directory.is_dir());

    fs::remove_file(&ledger_path).unwrap();
    let error = classification_shards::prepare(
        prepared.scope.parent().unwrap().parent().unwrap(),
        &prepared.artifact,
        &prepared.decisions,
        &prepared.review_manifest,
        &prepared.scope,
        None,
        &prepared.output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    assert!(!ledger_path.exists());
}

#[test]
fn classification_retry_advances_past_a_retained_unpublished_pass() {
    let workspace = Workspace::new("classification-retained-pass");
    let clock = FixedClock;
    let prepared = prepare_single_shard(&workspace, &clock);
    let orphan = prepared.output.join("pass-002");
    fs::create_dir_all(&orphan).unwrap();
    let initial_active = fs::read(prepared.output.join("active-pass.json")).unwrap();
    let initial_ledger = fs::read(prepared.output.join("dispatch-ledger.json")).unwrap();
    let prior_active: Value = serde_json::from_slice(&initial_active).unwrap();
    let prior_ledger: Value = serde_json::from_slice(&initial_ledger).unwrap();
    assert_eq!(prior_active["passId"], "pass-001");
    assert_eq!(prior_ledger["passId"], "pass-001");

    let retried = classification_shards::prepare(
        prepared.scope.parent().unwrap().parent().unwrap(),
        &prepared.artifact,
        &prepared.decisions,
        &prepared.review_manifest,
        &prepared.scope,
        None,
        &prepared.output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap();

    assert_eq!(retried["passId"], "pass-003");
    assert!(orphan.is_dir());
    let active: Value =
        serde_json::from_slice(&fs::read(prepared.output.join("active-pass.json")).unwrap())
            .unwrap();
    let ledger: Value =
        serde_json::from_slice(&fs::read(prepared.output.join("dispatch-ledger.json")).unwrap())
            .unwrap();
    assert_eq!(active["passId"], "pass-003");
    assert_eq!(ledger["passId"], "pass-003");
    assert_ne!(
        initial_active,
        fs::read(prepared.output.join("active-pass.json")).unwrap()
    );
    assert_ne!(
        initial_ledger,
        fs::read(prepared.output.join("dispatch-ledger.json")).unwrap()
    );
}

#[test]
fn classification_ledger_reconciliation_completes_post_activation_failure() {
    let workspace = Workspace::new("classification-post-activation");
    let clock = FixedClock;
    let prepared = prepare_single_shard(&workspace, &clock);
    let ledger_path = prepared.output.join("dispatch-ledger.json");
    let prior_ledger = fs::read(&ledger_path).unwrap();
    let second = classification_shards::prepare(
        prepared.scope.parent().unwrap().parent().unwrap(),
        &prepared.artifact,
        &prepared.decisions,
        &prepared.review_manifest,
        &prepared.scope,
        None,
        &prepared.output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap();
    let second_manifest = prepared.output.join("pass-002").join("manifest.json");
    fs::write(&ledger_path, prior_ledger).unwrap();

    let reconciled = dispatch_ledger::open_reconciled(
        DispatchPool::ClassificationShards,
        &second_manifest,
        &[],
        &clock,
    )
    .unwrap();

    assert_eq!(second["passId"], "pass-002");
    assert_eq!(reconciled.pass_id.as_deref(), Some("pass-002"));
    assert!(prepared.output.join("pass-002").is_dir());
}

#[cfg(windows)]
#[test]
fn classification_retry_tolerates_deny_delete_and_watcher_directory_handles() {
    for share_delete in [false, true] {
        let workspace = Workspace::new(&format!("classification-open-handle-{share_delete}"));
        let clock = FixedClock;
        let prepared = prepare_single_shard(&workspace, &clock);
        let pass = prepared.output.join("pass-001");
        let output_handle = open_directory_handle(&prepared.output, share_delete);
        let pass_handle = open_directory_handle(&pass, share_delete);
        fs::remove_file(prepared.output.join("active-pass.json")).unwrap();

        let retried = classification_shards::prepare(
            prepared.scope.parent().unwrap().parent().unwrap(),
            &prepared.artifact,
            &prepared.decisions,
            &prepared.review_manifest,
            &prepared.scope,
            None,
            &prepared.output,
            NonZeroUsize::new(20).unwrap(),
            NonZeroUsize::new(65_536).unwrap(),
            &clock,
        )
        .unwrap();

        assert_eq!(retried["passId"], "pass-002");
        assert!(pass.is_dir());
        drop(pass_handle);
        drop(output_handle);
    }
}

#[cfg(windows)]
#[test]
fn failed_classification_publication_preserves_open_directories() {
    for share_delete in [false, true] {
        let workspace = Workspace::new(&format!("classification-failed-open-{share_delete}"));
        let (review_manifest, scope) = shard_fixture(&workspace, &FixedClock);
        let artifact = workspace.put(
            "findings.json",
            &json!({
                "schemaVersion":1,
                "kind":"consolidated",
                "findings":[finding("F-1","a.rs")],
                "removed":[]
            }),
        );
        let output = workspace.path("classification");
        fs::create_dir_all(&output).unwrap();
        let ledger_path = output.join("dispatch-ledger.json");
        let ledger_owner = FileTransaction::open(&ledger_path, &FixedClock).unwrap();
        let pass = output.join("pass-001");
        let output_handle = open_directory_handle(&output, share_delete);
        let clock = PublicationHandleClock {
            pass: &pass,
            share_delete,
            handles: RefCell::new(Vec::new()),
        };

        let error = classification_shards::prepare(
            scope.parent().unwrap().parent().unwrap(),
            &artifact,
            &workspace.path("audit-decisions.json"),
            &review_manifest,
            &scope,
            None,
            &output,
            NonZeroUsize::new(20).unwrap(),
            NonZeroUsize::new(65_536).unwrap(),
            &clock,
        )
        .unwrap_err();

        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Contention);
        assert!(!output.join("active-pass.json").exists());
        assert!(output.is_dir());
        assert!(pass.is_dir());
        assert!(pass.join("manifest.json").is_file());
        assert!(!clock.handles.borrow().is_empty());
        drop(ledger_owner);
        drop(output_handle);
    }
}

#[cfg(windows)]
fn open_directory_handle(path: &Path, share_delete: bool) -> fs::File {
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    let share_mode = if share_delete {
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    } else {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    };
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .share_mode(share_mode)
        .open(path)
        .unwrap()
}

/// Keeps each integration test's files in an OS-managed temporary directory outside the checkout.
struct Workspace(TempDir);

impl Workspace {
    fn new(name: &str) -> Self {
        Self(
            Builder::new()
                .prefix(&format!("ss-ai-audit-{name}-"))
                .tempdir()
                .unwrap(),
        )
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn put(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, to_vec(value).unwrap()).unwrap();
        path
    }
}

/// Builds the capture evidence needed for commit-bound decisions.
fn capture(commit: &str, self_authored: bool) -> Value {
    json!({
        "schemaVersion": 4, "platform": "gitHub",
        "repositoryUrl": "https://example.test/repo",
        "pullRequestUrl": "https://example.test/pr/1",
        "pullRequest": { "title": "Title", "description": "Body",
            "reviewedSourceCommit": commit, "reviewedMergeBaseCommit": "a".repeat(40),
            "isAuthoredBySelf": self_authored },
        "reviewers": [], "revisions": [], "threads": []
    })
}

/// Supplies complete stored findings rather than authored drafts.
fn finding(id: &str, path: &str) -> Value {
    json!({"schemaVersion": 1, "id": id, "sourceFindingIds": [], "origin": "reviewer",
        "title":"Title", "description":"Description", "reasoning":"Reasoning",
        "consequence":"Consequence", "recommendedAction":"Action",
        "references":[], "impactedLocations":[], "anchor":{"kind":"file","path":path}})
}

/// Creates the same versioned decision plan accepted by the plan authoring API.
#[expect(
    clippy::needless_pass_by_value,
    reason = "Callers construct each one-use plan inline"
)]
fn plan(workspace: &Workspace, entries: Value) -> PathBuf {
    workspace.put(
        "plan.json",
        &json!({"schemaVersion": 1, "decisions": entries}),
    )
}

/// Builds the real Phase 2 matrix needed by immutable Phase 5 input binding.
fn shard_fixture(workspace: &Workspace, clock: &dyn Clock) -> (PathBuf, PathBuf) {
    let files = json!([
        {"path":workspace.path("a.rs"),"sizeBytes":1,"change":"modified"},
        {"path":workspace.path("b.rs"),"sizeBytes":1,"change":"modified"}
    ]);
    let inventory = workspace.put("inventory.json", &files);
    let groups = workspace.put(
        "groups.json",
        &json!([{"groupId":"g-1","files":[files[0]]},{"groupId":"g-2","files":[files[1]]}]),
    );
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("policy.md"), "# Policy\n").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("review-work"),
        None,
        None,
        NonZeroUsize::new(1).unwrap(),
        clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let scope_path = PathBuf::from(manifest["scopePath"].as_str().unwrap());
    (manifest_path, scope_path)
}

/// Retains every path needed to exercise one prepared classification pass.
struct PreparedShard {
    artifact: PathBuf,
    decisions: PathBuf,
    review_manifest: PathBuf,
    scope: PathBuf,
    output: PathBuf,
    manifest: PathBuf,
    staging: PathBuf,
}

/// Gives one shard an externally confirmed terminal owner for direct commit tests.
fn confirm_shard_terminated(manifest: &Path, shard_id: &str, clock: &dyn Clock) {
    let pass: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    let pass_id = pass["passId"].as_str().unwrap();
    let attempt_key = format!("{pass_id}-{shard_id}-attempt-001");
    _ = dispatch_ledger::commit_claim_batch(
        DispatchPool::ClassificationShards,
        manifest,
        &[ClaimItem {
            attempt_key: attempt_key.clone(),
            work_item_key: format!("{pass_id}:{shard_id}"),
            assignment_path: manifest.to_string_lossy().into_owned(),
        }],
        &[],
        Some(1),
        clock,
    )
    .unwrap();
    let ledger_path = manifest
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("dispatch-ledger.json");
    let mut ledger: Value = serde_json::from_slice(&fs::read(&ledger_path).unwrap()).unwrap();
    let attempt = ledger["attempts"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|attempt| attempt["attemptKey"] == attempt_key)
        .unwrap();
    attempt["state"] = json!("completed");
    attempt["terminalAtUtc"] = json!("2026-02-01T00:00:00Z");
    attempt["terminalReason"] = json!("Confirmed terminal test attempt");
    attempt["termination"] = json!({
        "outcome": "completed",
        "recorded": []
    });
    fs::write(&ledger_path, serde_json::to_vec_pretty(&ledger).unwrap()).unwrap();
}

/// Prepares a single-finding pass from complete immutable review inputs.
fn prepare_single_shard(workspace: &Workspace, clock: &dyn Clock) -> PreparedShard {
    let (review_manifest, scope) = shard_fixture(workspace, clock);
    let artifact = workspace.put(
        "findings.json",
        &json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":[finding("F-1","a.rs")],
            "removed":[]
        }),
    );
    let decisions = workspace.path("audit-decisions.json");
    let output = workspace.path("classification");
    fs::create_dir_all(&output).unwrap();
    let prepared = classification_shards::prepare(
        scope.parent().unwrap().parent().unwrap(),
        &artifact,
        &decisions,
        &review_manifest,
        &scope,
        None,
        &output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        clock,
    )
    .unwrap();
    let manifest = output.join("pass-001").join("manifest.json");
    let staging = PathBuf::from(
        prepared["shards"][0]["stagingDecisionPath"]
            .as_str()
            .unwrap(),
    );
    PreparedShard {
        artifact,
        decisions,
        review_manifest,
        scope,
        output,
        manifest,
        staging,
    }
}

/// Publishes the decision plan owned by a prepared test shard.
fn write_single_shard_plan(
    workspace: &Workspace,
    prepared: &PreparedShard,
    decision: &Value,
    clock: &dyn Clock,
) {
    let draft = workspace.path("draft.json");
    fs::write(
        &draft,
        to_vec(&json!({
            "schemaVersion":1,
            "decisions":[decision]
        }))
        .unwrap(),
    )
    .unwrap();
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        &prepared.staging,
        &draft,
        Some(&prepared.manifest),
        Some("shard-001"),
        false,
        clock,
    )
    .unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "requires native file locks and threads")]
fn classification_preparation_observes_commit_while_active_pass_is_locked() {
    let workspace = Workspace::new("classification-retirement-race");
    let clock = SystemClock::default();
    let prepared = prepare_single_shard(&workspace, &clock);
    confirm_shard_terminated(&prepared.manifest, "shard-001", &clock);
    write_single_shard_plan(
        &workspace,
        &prepared,
        &json!({"findingId":"F-1","decision":"needs-audit","reason":"Review required"}),
        &clock,
    );
    // The commit acquires active-pass and then contends on the held journal.
    let journal = FileTransaction::open(&prepared.decisions, &clock).unwrap();
    let (commit_contended_tx, commit_contended_rx) = mpsc::channel();
    let (commit_retry_tx, commit_retry_rx) = mpsc::channel();
    let commit = std::thread::spawn({
        let decisions = prepared.decisions.clone();
        let staging = prepared.staging.clone();
        let manifest = prepared.manifest.clone();
        move || {
            let clock = ControlledContentionClock {
                index: 0,
                contended: commit_contended_tx,
                retry: Mutex::new(commit_retry_rx),
            };
            add_shard_decisions(
                &decisions,
                &staging,
                &manifest,
                "shard-001",
                false,
                "2026-02-01T00:00:00Z",
                &clock,
            )
        }
    });
    commit_contended_rx.recv().unwrap();

    let (prepare_contended_tx, prepare_contended_rx) = mpsc::channel();
    let (prepare_retry_tx, prepare_retry_rx) = mpsc::channel();
    let prepare = std::thread::spawn({
        let artifact = prepared.artifact.clone();
        let decisions = prepared.decisions.clone();
        let review_manifest = prepared.review_manifest.clone();
        let scope = prepared.scope.clone();
        let output = prepared.output.clone();
        move || {
            let clock = ControlledContentionClock {
                index: 0,
                contended: prepare_contended_tx,
                retry: Mutex::new(prepare_retry_rx),
            };
            classification_shards::prepare(
                scope.parent().unwrap().parent().unwrap(),
                &artifact,
                &decisions,
                &review_manifest,
                &scope,
                None,
                &output,
                NonZeroUsize::new(20).unwrap(),
                NonZeroUsize::new(65_536).unwrap(),
                &clock,
            )
        }
    });
    prepare_contended_rx.recv().unwrap();

    drop(journal);
    prepare_retry_tx.send(()).unwrap();
    // A journal-first implementation can now read the pre-commit journal and
    // reach active-pass contention again. The required ordering retries the
    // still-held active-pass lock without observing stale eligibility.
    prepare_contended_rx.recv().unwrap();

    commit_retry_tx.send(()).unwrap();
    assert_eq!(commit.join().unwrap().unwrap()["recorded"], json!(["F-1"]));
    prepare_retry_tx.send(()).unwrap();
    let prepared_again = prepare.join().unwrap().unwrap();

    assert_eq!(prepared_again["passId"], "pass-002");
    assert_eq!(prepared_again["isComplete"], true);
    assert_eq!(prepared_again["remainingCount"], 0);
    assert_eq!(prepared_again["shards"], json!([]));
    assert_eq!(prepared_again["auditFindingIds"], json!(["F-1"]));
}

/// Replays must agree with every historical verdict and reason for the finding.
#[test]
fn shard_commit_rejects_history_wide_conflicts() {
    for conflict in [
        json!({"decision":"auto-approved","reason":"Earlier policy match"}),
        json!({"decision":"needs-audit","reason":"Earlier audit reason"}),
    ] {
        let workspace = Workspace::new("classification-history-conflict");
        let clock = FixedClock;
        let prepared = prepare_single_shard(&workspace, &clock);
        write_single_shard_plan(
            &workspace,
            &prepared,
            &json!({"findingId":"F-1","decision":"needs-audit","reason":"Current audit reason"}),
            &clock,
        );
        fs::write(
            &prepared.decisions,
            to_vec(&json!({
                "schemaVersion":1,
                "decisions":[
                    {
                        "findingId":"F-1",
                        "decision":conflict["decision"],
                        "reason":conflict["reason"],
                        "recordedUtc":"2026-01-01T00:00:00Z"
                    },
                    {
                        "findingId":"F-1",
                        "decision":"needs-audit",
                        "reason":"Current audit reason",
                        "recordedUtc":"2026-01-02T00:00:00Z"
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let before = fs::read(&prepared.decisions).unwrap();

        assert!(
            add_shard_decisions(
                &prepared.decisions,
                &prepared.staging,
                &prepared.manifest,
                "shard-001",
                false,
                "2026-02-01T00:00:00Z",
                &clock,
            )
            .is_err()
        );
        assert_eq!(fs::read(&prepared.decisions).unwrap(), before);
    }
}

/// A changed shard payload cannot commit under its original manifest digest.
#[test]
fn shard_commit_rejects_payload_drift() {
    let workspace = Workspace::new("classification-payload-drift");
    let clock = FixedClock;
    let prepared = prepare_single_shard(&workspace, &clock);
    write_single_shard_plan(
        &workspace,
        &prepared,
        &json!({"findingId":"F-1","decision":"needs-audit","reason":"Audit required"}),
        &clock,
    );
    let manifest: Value = serde_json::from_slice(&fs::read(&prepared.manifest).unwrap()).unwrap();
    let shard_path = PathBuf::from(manifest["shards"][0]["shardInputPath"].as_str().unwrap());
    let mut shard: Value = serde_json::from_slice(&fs::read(&shard_path).unwrap()).unwrap();
    shard["findings"][0]["title"] = json!("Changed payload");
    fs::write(&shard_path, to_vec(&shard).unwrap()).unwrap();

    assert!(
        add_shard_decisions(
            &prepared.decisions,
            &prepared.staging,
            &prepared.manifest,
            "shard-001",
            false,
            "2026-02-01T00:00:00Z",
            &clock,
        )
        .is_err()
    );
    assert!(!prepared.decisions.exists());
}

#[test]
fn classification_shards_share_poll_eligibility_and_commit_replays() {
    let workspace = Workspace::new("classification-shards");
    let clock = SystemClock::default();
    let (review_manifest, scope) = shard_fixture(&workspace, &clock);
    let review = serde_json::from_slice::<Value>(&fs::read(&review_manifest).unwrap()).unwrap();
    fs::write(
        &scope,
        to_vec(&json!({"text":"This input is arbitrary bytes for the byte binding"})).unwrap(),
    )
    .unwrap();
    let artifact = workspace.put(
        "findings.json",
        &json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":[
                finding("F-1","a.rs"),
                finding("F-2","a.rs"),
                finding("F-3","b.rs")
            ],
            "removed":[]
        }),
    );
    let decisions = workspace.path("audit-decisions.json");
    fs::write(
        &decisions,
        to_vec(&json!({
            "schemaVersion":1,
            "decisions":[
                {"findingId":"F-1","decision":"auto-approved","reason":"Policy","recordedUtc":"2026-01-01T00:00:00Z"},
                {"findingId":"F-2","decision":"needs-audit","reason":"Audit","recordedUtc":"2026-01-01T00:00:00Z"}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let output = workspace.path("classification");
    fs::create_dir_all(output.join("pass-001")).unwrap();
    let prepared = classification_shards::prepare(
        scope.parent().unwrap().parent().unwrap(),
        &artifact,
        &decisions,
        &review_manifest,
        &scope,
        None,
        &output,
        NonZeroUsize::new(1).unwrap(),
        NonZeroUsize::new(1).unwrap(),
        &clock,
    )
    .unwrap();
    assert_eq!(prepared["passId"], "pass-002");
    assert_eq!(prepared["remainingCount"], 1);
    assert_eq!(prepared["auditFindingIds"], json!(["F-2", "F-3"]));
    assert_eq!(prepared["usedFocusAreaPaths"].as_array().unwrap().len(), 1);
    let shard = &prepared["shards"][0];
    assert_eq!(shard["oversizedSingleton"], true);
    assert_eq!(
        poll_classification(&artifact, &decisions, &clock).unwrap()["auditFindingIds"],
        prepared["auditFindingIds"]
    );

    let manifest_path = output.join("pass-002").join("manifest.json");
    confirm_shard_terminated(&manifest_path, "shard-001", &clock);
    let staging = PathBuf::from(shard["stagingDecisionPath"].as_str().unwrap());
    let draft = workspace.path("draft.json");
    fs::write(
        &draft,
        to_vec(&json!({
            "schemaVersion":1,
            "decisions":[
                {"findingId":"F-3","decision":"auto-approved","reason":"Matched policy"}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        &staging,
        &draft,
        Some(&manifest_path),
        Some("shard-001"),
        false,
        &clock,
    )
    .unwrap();
    let committed = add_shard_decisions(
        &decisions,
        &staging,
        &manifest_path,
        "shard-001",
        false,
        "2026-02-01T00:00:00Z",
        &clock,
    )
    .unwrap();
    assert_eq!(committed["recorded"], json!(["F-3"]));
    let replayed = add_shard_decisions(
        &decisions,
        &staging,
        &manifest_path,
        "shard-001",
        false,
        "2026-02-02T00:00:00Z",
        &clock,
    )
    .unwrap();
    assert_eq!(replayed["recorded"], json!([]));
    assert_eq!(replayed["replayed"], json!(["F-3"]));

    let focus_path = review["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["dispatch"] == "review")
        .unwrap()["focusArea"]
        .as_str()
        .unwrap();
    fs::write(focus_path, "# Changed\n").unwrap();
    assert!(
        add_shard_decisions(
            &decisions,
            &staging,
            &manifest_path,
            "shard-001",
            false,
            "2026-02-03T00:00:00Z",
            &clock,
        )
        .is_err()
    );
    fs::write(focus_path, "# Policy\n").unwrap();
    let retired = classification_shards::prepare(
        scope.parent().unwrap().parent().unwrap(),
        &artifact,
        &decisions,
        &review_manifest,
        &scope,
        None,
        &output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap();
    assert_eq!(retired["passId"], "pass-003");
    assert_eq!(retired["isComplete"], true);
    assert!(
        add_shard_decisions(
            &decisions,
            &staging,
            &manifest_path,
            "shard-001",
            false,
            "2026-02-04T00:00:00Z",
            &clock,
        )
        .is_err()
    );
}

/// A stopped worker can commit its completed subset, but cannot reuse the retired pass.
#[test]
fn partial_shard_commit_retires_only_after_durable_subset_publication() {
    let workspace = Workspace::new("classification-partial-subset");
    let clock = SystemClock::default();
    let (review_manifest, scope) = shard_fixture(&workspace, &clock);
    let artifact = workspace.put(
        "findings.json",
        &json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":[finding("F-1","a.rs"),finding("F-2","b.rs")],
            "removed":[]
        }),
    );
    let decisions = workspace.path("audit-decisions.json");
    let output = workspace.path("classification");
    fs::create_dir_all(&output).unwrap();
    let prepared = classification_shards::prepare(
        scope.parent().unwrap().parent().unwrap(),
        &artifact,
        &decisions,
        &review_manifest,
        &scope,
        None,
        &output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap();
    let manifest = output.join("pass-001").join("manifest.json");
    confirm_shard_terminated(&manifest, "shard-001", &clock);
    let staging = PathBuf::from(
        prepared["shards"][0]["stagingDecisionPath"]
            .as_str()
            .unwrap(),
    );
    let draft = workspace.path("partial-draft.json");
    fs::write(
        &draft,
        to_vec(&json!({
            "schemaVersion":1,
            "decisions":[{
                "findingId":"F-1",
                "decision":"auto-approved",
                "reason":"Exact policy match"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        &staging,
        &draft,
        Some(&manifest),
        Some("shard-001"),
        true,
        &clock,
    )
    .unwrap();
    let committed = add_shard_decisions(
        &decisions,
        &staging,
        &manifest,
        "shard-001",
        true,
        "2026-02-01T00:00:00Z",
        &clock,
    )
    .unwrap();
    assert_eq!(committed["partialSubset"], true);
    assert_eq!(committed["recorded"], json!(["F-1"]));

    let next = classification_shards::prepare(
        scope.parent().unwrap().parent().unwrap(),
        &artifact,
        &decisions,
        &review_manifest,
        &scope,
        None,
        &output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap();
    assert_ne!(next["passId"], prepared["passId"]);
    assert_eq!(
        next["shards"][0]["findingIds"],
        json!(["F-2"]),
        "only the uncommitted finding may enter the replacement pass"
    );
    assert!(
        add_shard_decisions(
            &decisions,
            &staging,
            &manifest,
            "shard-001",
            true,
            "2026-02-01T00:00:01Z",
            &clock,
        )
        .is_err()
    );
}

/// Produces BOM-marked Unicode encodings accepted at the file boundary.
fn encoded(text: &str) -> Vec<Vec<u8>> {
    let mut utf8 = vec![0xef, 0xbb, 0xbf];
    utf8.extend_from_slice(text.as_bytes());
    let mut utf16_le = vec![0xff, 0xfe];
    let mut utf16_be = vec![0xfe, 0xff];
    for word in text.encode_utf16() {
        utf16_le.extend_from_slice(&word.to_le_bytes());
        utf16_be.extend_from_slice(&word.to_be_bytes());
    }
    let mut utf32_le = vec![0xff, 0xfe, 0x00, 0x00];
    let mut utf32_be = vec![0x00, 0x00, 0xfe, 0xff];
    for character in text.chars() {
        utf32_le.extend_from_slice(&u32::from(character).to_le_bytes());
        utf32_be.extend_from_slice(&u32::from(character).to_be_bytes());
    }
    vec![utf8, utf16_le, utf16_be, utf32_le, utf32_be]
}

#[test]
fn decisions_validate_complete_batches_and_preserve_verbatim_feedback() {
    let workspace = Workspace::new("decisions");
    let path = workspace.path("decisions.json");
    let clock = SystemClock::default();
    let timestamp = "2026-01-01T00:00:00Z";
    let input = plan(
        &workspace,
        json!([{"findingId":"F-1","decision":"needs-audit"}]),
    );
    let result = add_decisions(&path, &input, None, true, timestamp, &clock).unwrap();
    assert_eq!(result["recorded"], json!(["F-1"]));
    let before = fs::read(&path).unwrap();
    for entries in [
        json!([{"findingId":"F-2","decision":"auto-approved"},{"findingId":"F-3","decision":"approved"}]),
        json!([{"findingId":"F-2","decision":"auto-approved"},{"findingId":"F-2","decision":"needs-audit"}]),
        json!([{"findingId":"F-2","decision":"auto-approved","feedback":"user words"}]),
        json!([{"findingId":"F-2","decision":"invalid"}]),
    ] {
        let input = plan(&workspace, entries);
        assert!(add_decisions(&path, &input, None, true, timestamp, &clock).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    let input = plan(
        &workspace,
        json!([{"findingId":"F-1","decision":"approved",
        "feedback":"  Exact words\nnext line  "}]),
    );
    assert!(add_decisions(&path, &input, None, false, "bad timestamp", &clock).is_err());
    add_decisions(&path, &input, None, false, timestamp, &clock).unwrap();
    let document = read_decisions(&path, &clock).unwrap();
    assert_eq!(
        last_decision(&document, "F-1").unwrap(),
        Some(DecisionValue::Approved)
    );
    assert_eq!(
        document["decisions"][1]["feedback"],
        "  Exact words\nnext line  "
    );
    assert_eq!(last_decision(&document, "F-2").unwrap(), None);
    fs::write(
        &path,
        br#"{"schemaVersion":1,"decisions":[],"decisions":[]}"#,
    )
    .unwrap();
    assert!(add_decisions(&path, &input, None, false, timestamp, &clock).is_err());
    assert!(read_decisions(&path, &clock).is_err());
}

/// Single authored decisions are canonicalized before policy checks and persistence.
#[test]
fn individual_decision_normalization_keeps_plans_and_journals_strict() {
    let workspace = Workspace::new("individual-decisions");
    let path = workspace.path("decisions.json");
    let clock = FixedClock;
    let timestamp = "2026-01-01T00:00:00Z";
    for (index, input, expected, verdict, policy) in [
        ("1", "APPROVED", "approved", DecisionValue::Approved, false),
        (
            "2",
            " Auto-Approved ",
            "auto-approved",
            DecisionValue::AutoApproved,
            true,
        ),
        (
            "3",
            "NEEDS-AUDIT",
            "needs-audit",
            DecisionValue::NeedsAudit,
            true,
        ),
        (
            "4",
            " ReJeCtEd ",
            "rejected",
            DecisionValue::Rejected,
            false,
        ),
        ("5", "DROPPED", "dropped", DecisionValue::Dropped, false),
    ] {
        let item = workspace.put(
            "item.json",
            &json!({"findingId":index,"decision":input,"reason":"Reason"}),
        );
        add_decision(&path, &item, None, policy, timestamp, &clock).unwrap();
        let journal = read_decisions(&path, &clock).unwrap();
        assert_eq!(last_decision(&journal, index).unwrap(), Some(verdict));
        assert_eq!(
            journal["decisions"].as_array().unwrap().last().unwrap()["decision"],
            expected
        );
    }

    let before = fs::read(&path).unwrap();
    for value in ["APPROVED", "rejected", "unknown"] {
        let item = workspace.put("item.json", &json!({"findingId":"6","decision":value}));
        let _error = add_decision(&path, &item, None, true, timestamp, &clock).unwrap_err();
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    let item = workspace.path("item.json");
    fs::write(
        &item,
        br#"{"findingId":"6","decision":"approved","decision":"rejected"}"#,
    )
    .unwrap();
    assert!(add_decision(&path, &item, None, false, timestamp, &clock).is_err());
    assert!(add_decision(&path, &path, None, false, timestamp, &clock).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    let plan = plan(&workspace, json!([{"findingId":"6","decision":"APPROVED"}]));
    assert!(add_decisions(&path, &plan, None, false, timestamp, &clock).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);

    let noncanonical = workspace.put(
        "noncanonical.json",
        &json!({"schemaVersion":1,"decisions":[
            {"findingId":"1","decision":"APPROVED","recordedUtc":timestamp}]}),
    );
    assert!(read_decisions(&noncanonical, &clock).is_err());
}

#[test]
fn blank_optional_text_is_omitted_only_after_feedback_authority_checks() {
    let workspace = Workspace::new("blank-decision-text");
    let journal = workspace.path("decisions.json");
    let feedback = workspace.put("feedback.json", &json!({"schemaVersion":1,"feedback":[]}));
    let timestamp = "2026-01-01T00:00:00Z";
    let clock = SystemClock::default();
    let item = workspace.put(
        "item.json",
        &json!({"findingId":"F-1","decision":"approved","reason":" \n","feedback":" "}),
    );

    let error =
        add_decision(&journal, &item, Some(&feedback), false, timestamp, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(!journal.exists());
    add_decision(&journal, &item, None, false, timestamp, &clock).unwrap();
    assert_eq!(
        read_decisions(&journal, &clock).unwrap()["decisions"][0],
        json!({"findingId":"F-1","decision":"approved","recordedUtc":timestamp})
    );
    let input = plan(
        &workspace,
        json!([{"findingId":"F-2","decision":"needs-audit","reason":" ","feedback":" "}]),
    );
    add_decisions(&journal, &input, None, true, timestamp, &clock).unwrap();
    assert_eq!(
        read_decisions(&journal, &clock).unwrap()["decisions"][1],
        json!({"findingId":"F-2","decision":"needs-audit","recordedUtc":timestamp})
    );

    let before = fs::read(&journal).unwrap();
    let input = plan(
        &workspace,
        json!([{"findingId":"F-3","decision":"auto-approved","feedback":"user words"}]),
    );
    assert!(add_decisions(&journal, &input, None, true, timestamp, &clock).is_err());
    assert_eq!(fs::read(&journal).unwrap(), before);
}

#[test]
fn invalid_journal_entries_reject_appends_without_losing_history() {
    let workspace = Workspace::new("invalid-decision-journal");
    let journal = workspace.path("decisions.json");
    let input = plan(
        &workspace,
        json!([{"findingId":"F-2","decision":"approved"}]),
    );
    let clock = SystemClock::default();
    let timestamp = "2026-01-01T00:00:00Z";
    for record in [
        json!({"findingId":"F-1","decision":"approved","recordedUtc":"bad"}),
        json!({"findingId":"F-1","decision":"APPROVED","recordedUtc":timestamp}),
        json!({"findingId":"F-1","decision":"approved","recordedUtc":timestamp,"feedback":null}),
        json!({"findingId":"F-1","decision":"approved","recordedUtc":timestamp,"extra":true}),
    ] {
        let document = json!({"schemaVersion":1,"decisions":[record]});
        fs::write(&journal, to_vec(&document).unwrap()).unwrap();
        let before = fs::read(&journal).unwrap();
        assert!(read_decisions(&journal, &clock).is_err());
        assert!(add_decisions(&journal, &input, None, false, timestamp, &clock).is_err());
        assert_eq!(fs::read(&journal).unwrap(), before);
    }
}

#[test]
fn empty_decision_batches_leave_existing_and_missing_journals_untouched() {
    let workspace = Workspace::new("empty-decisions");
    let journal = workspace.path("decisions.json");
    let lock = workspace.path("decisions.json.lock");
    let input = plan(&workspace, json!([]));
    let clock = SystemClock::default();
    let timestamp = "2026-01-01T00:00:00Z";

    for policy in [false, true] {
        assert!(add_decisions(&journal, &input, None, policy, timestamp, &clock).is_err());
        assert!(!journal.exists());
        assert!(!lock.exists());
    }

    let original = br#"{"schemaVersion":1,"decisions":[]}"#;
    fs::write(&journal, original).unwrap();
    for policy in [false, true] {
        assert!(add_decisions(&journal, &input, None, policy, timestamp, &clock).is_err());
        assert_eq!(fs::read(&journal).unwrap(), original);
        assert!(!lock.exists());
    }
}

#[test]
fn feedback_is_verbatim_idempotent_and_does_not_create_verdicts() {
    let workspace = Workspace::new("feedback");
    let artifact = workspace.put(
        "findings.json",
        &json!({"schemaVersion":1,
        "kind":"consolidated", "findings":[finding("F-1","src/lib.rs")], "removed":[]}),
    );
    let path = workspace.path("feedback.json");
    let text_path = workspace.path("text.txt");
    fs::write(&text_path, "  First\nline  ").unwrap();
    let clock = SystemClock::default();
    add_feedback(&path, &artifact, "response-1", "F-1", &text_path, &clock).unwrap();
    let before = fs::read(&path).unwrap();
    add_feedback(&path, &artifact, "response-1", "F-1", &text_path, &clock).unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
    fs::write(&text_path, "different").unwrap();
    assert!(add_feedback(&path, &artifact, "response-1", "F-1", &text_path, &clock).is_err());
    assert!(
        add_feedback(
            &path,
            &artifact,
            "response-2",
            "missing",
            &text_path,
            &clock
        )
        .is_err()
    );
    assert!(add_feedback(&path, &artifact, "bad id", "F-1", &text_path, &clock).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(
        get_feedback(&path, "F-1", &clock).unwrap(),
        "  First\nline  "
    );
    let journal = workspace.path("decisions.json");
    let input = plan(
        &workspace,
        json!([{"findingId":"F-1","decision":"approved"}]),
    );
    add_decisions(
        &journal,
        &input,
        Some(&path),
        false,
        "2026-01-01T00:00:00Z",
        &clock,
    )
    .unwrap();
    assert_eq!(
        read_decisions(&journal, &clock).unwrap()["decisions"][0]["feedback"],
        "  First\nline  "
    );
    assert!(
        add_decisions(
            &journal,
            &input,
            Some(&path),
            true,
            "2026-01-01T00:00:00Z",
            &clock
        )
        .is_err()
    );
    let before = fs::read(&journal).unwrap();
    assert!(
        add_decisions(
            &journal,
            &journal,
            None,
            false,
            "2026-01-01T00:00:00Z",
            &clock
        )
        .is_err()
    );
    assert_eq!(fs::read(&journal).unwrap(), before);
    fs::write(&path, br#"{"schemaVersion":1,"feedback":[{"responseId":"x","findingId":"F-1","text":"a"},{"responseId":"x","findingId":"F-1","text":"a"}]}"#).unwrap();
    assert!(get_feedback(&path, "F-1", &clock).is_err());
}

#[test]
fn feedback_text_preserves_bom_encoded_prose() {
    let workspace = Workspace::new("feedback-encodings");
    let artifact = workspace.put(
        "findings.json",
        &json!({"schemaVersion":1, "kind":"consolidated",
            "findings":[finding("F-1","src/lib.rs")], "removed":[]}),
    );
    let text_path = workspace.path("text.txt");
    let clock = SystemClock::default();
    let text = "\u{feff}  first 😀\r\nsecond  ";
    for (index, bytes) in encoded(text).iter().enumerate() {
        fs::write(&text_path, bytes).unwrap();
        let feedback = workspace.path(&format!("feedback-{index}.json"));
        add_feedback(&feedback, &artifact, "response", "F-1", &text_path, &clock).unwrap();
        assert_eq!(get_feedback(&feedback, "F-1", &clock).unwrap(), text);
    }
    fs::write(&text_path, b"words \xff").unwrap();
    let feedback = workspace.path("feedback-lossy.json");
    add_feedback(&feedback, &artifact, "response", "F-1", &text_path, &clock).unwrap();
    assert_eq!(
        get_feedback(&feedback, "F-1", &clock).unwrap(),
        "words \u{fffd}"
    );
}

#[test]
fn bom_marked_audit_records_preserve_duplicate_key_validation() {
    let workspace = Workspace::new("audit-record-encodings");
    let journal = workspace.path("decisions.json");
    let feedback = workspace.path("feedback.json");
    let clock = SystemClock::default();
    let journal_text = r#"{"schemaVersion":1,"decisions":[{"findingId":"F-1","decision":"approved","recordedUtc":"2026-01-01T00:00:00Z"}]}"#;
    let feedback_text = r#"{"schemaVersion":1,"feedback":[{"responseId":"response","findingId":"F-1","text":"  words 😀  "}]}"#;
    for (journal_bytes, feedback_bytes) in encoded(journal_text).iter().zip(encoded(feedback_text))
    {
        fs::write(&journal, journal_bytes).unwrap();
        fs::write(&feedback, feedback_bytes).unwrap();
        assert_eq!(
            last_decision(&read_decisions(&journal, &clock).unwrap(), "F-1").unwrap(),
            Some(DecisionValue::Approved)
        );
        assert_eq!(
            get_feedback(&feedback, "F-1", &clock).unwrap(),
            "  words 😀  "
        );
    }
    let duplicate = r#"{"schemaVersion":1,"feedback":[],"Feedback":[]}"#;
    for bytes in encoded(duplicate) {
        fs::write(&feedback, bytes).unwrap();
        assert!(get_feedback(&feedback, "F-1", &clock).is_err());
    }
}

/// Stored audit feedback rejects malformed string bytes before an append can
/// rewrite the existing record.
#[test]
fn malformed_feedback_record_is_not_rewritten() {
    let workspace = Workspace::new("malformed-feedback-encoding");
    let artifact = workspace.put(
        "findings.json",
        &json!({"schemaVersion":1, "kind":"consolidated",
            "findings":[finding("F-1","src/lib.rs")], "removed":[]}),
    );
    let feedback = workspace.path("feedback.json");
    let text_path = workspace.path("text.txt");
    fs::write(&text_path, "new feedback").unwrap();
    let record = r#"{"schemaVersion":1,"feedback":[{"responseId":"response","findingId":"F-1","text":"Z"}]}"#;
    let replacements: [(&[u8], &[u8]); 5] = [
        (b"Z", &[0xff]),
        (&[b'Z', 0], &[0x00, 0xd8]),
        (&[0, b'Z'], &[0xd8, 0x00]),
        (&[b'Z', 0, 0, 0], &[0x00, 0xd8, 0, 0]),
        (&[0, 0, 0, b'Z'], &[0, 0, 0xd8, 0x00]),
    ];
    for (mut bytes, (needle, replacement)) in encoded(record).into_iter().zip(replacements) {
        let offset = bytes
            .windows(needle.len())
            .position(|part| part == needle)
            .unwrap();
        bytes[offset..offset + needle.len()].copy_from_slice(replacement);
        fs::write(&feedback, &bytes).unwrap();
        let error = add_feedback(
            &feedback,
            &artifact,
            "another",
            "F-1",
            &text_path,
            &SystemClock::default(),
        )
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        assert_eq!(fs::read(&feedback).unwrap(), bytes);
    }
}

#[test]
fn bom_marked_audit_inputs_are_read_during_transactions() {
    let workspace = Workspace::new("audit-input-encodings");
    let clock = SystemClock::default();
    let artifact = workspace.path("findings.json");
    let input = workspace.path("plan.json");
    let journal = workspace.path("journal.json");
    let feedback = workspace.path("feedback.json");
    let merge = workspace.path("merge.json");
    let text_path = workspace.path("text.txt");
    fs::write(&text_path, "reply").unwrap();
    let findings = json!({"schemaVersion":1, "kind":"consolidated",
        "findings":[finding("F-1","src/lib.rs")], "removed":[]})
    .to_string();
    let plan = r#"{"schemaVersion":1,"decisions":[{"findingId":"F-1","decision":"approved"}]}"#;
    let decisions = r#"{"schemaVersion":1,"decisions":[]}"#;
    let responses = r#"{"schemaVersion":1,"feedback":[]}"#;
    let commit = "b".repeat(40);
    let merge_decision = json!({"schemaVersion":1,"pullRequestUrl":"https://example.test/pr/1",
        "approveMerge":true,"approvedSourceCommit":commit})
    .to_string();

    for ((((findings, plan), decisions), responses), merge_decision) in encoded(&findings)
        .iter()
        .zip(encoded(plan))
        .zip(encoded(decisions))
        .zip(encoded(responses))
        .zip(encoded(&merge_decision))
    {
        fs::write(&artifact, findings).unwrap();
        fs::write(&input, plan).unwrap();
        fs::write(&journal, decisions).unwrap();
        fs::write(&feedback, responses).unwrap();
        fs::write(&merge, merge_decision).unwrap();
        add_feedback(&feedback, &artifact, "response", "F-1", &text_path, &clock).unwrap();
        add_decisions(
            &journal,
            &input,
            Some(&feedback),
            false,
            "2026-01-01T00:00:00Z",
            &clock,
        )
        .unwrap();
        assert_eq!(
            read_decisions(&journal, &clock).unwrap()["decisions"][0]["feedback"],
            "reply"
        );
        assert!(test_merge_approval(&merge, "https://example.test/pr/1", &commit, &clock).unwrap());
    }
}

#[test]
fn polling_is_non_consuming_and_respects_the_last_decision() {
    let workspace = Workspace::new("poll");
    let artifact = workspace.put("findings.json", &json!({"schemaVersion":1,
        "kind":"consolidated", "findings":[finding("F-1","a.rs"),finding("F-2","b.rs")], "removed":[]}));
    let journal = workspace.path("decisions.json");
    let clock = SystemClock::default();
    let first = poll_classification(&artifact, &journal, &clock).unwrap();
    assert_eq!(first["remainingCount"], 2);
    assert_eq!(first["finding"]["id"], "F-1");
    assert_eq!(
        poll_classification(&artifact, &journal, &clock).unwrap(),
        first
    );
    let input = plan(
        &workspace,
        json!([{"findingId":"F-1","decision":"needs-audit"},
        {"findingId":"F-2","decision":"auto-approved"}]),
    );
    add_decisions(&journal, &input, None, true, "2026-01-01T00:00:00Z", &clock).unwrap();
    let done = poll_classification(&artifact, &journal, &clock).unwrap();
    assert_eq!(done["isComplete"], true);
    assert!(done["finding"].is_null());
    assert_eq!(done["auditFindingIds"], json!(["F-1"]));
    fs::write(&journal, b"{}").unwrap();
    assert!(poll_classification(&artifact, &journal, &clock).is_err());
}

#[test]
fn rejected_audit_inputs_identify_the_invalid_verdict() {
    let workspace = Workspace::new("diagnostics");
    let journal = workspace.path("decisions.json");
    let clock = SystemClock::default();
    let input = plan(
        &workspace,
        json!([{"findingId":"F1","decision":"approved"},
            {"findingId":"F2","decision":"deferred"}]),
    );
    let error = add_decisions(
        &journal,
        &input,
        None,
        false,
        "2026-01-01T00:00:00Z",
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(!journal.exists());
    let artifact = workspace.put(
        "findings.json",
        &json!({"schemaVersion":1, "kind":"consolidated",
            "findings":[finding("F1","a.rs")], "removed":[]}),
    );
    fs::write(
        &journal,
        br#"{"schemaVersion":1,"decisions":[{"findingId":"F1","decision":"maybe"}]}"#,
    )
    .unwrap();
    let error = poll_classification(&artifact, &journal, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let error = poll_classification(&workspace.path("missing.json"), &journal, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn merge_decisions_bind_commits_and_only_carry_existing_approvals() {
    let workspace = Workspace::new("merge");
    let first = "b".repeat(40);
    let second = "c".repeat(40);
    let old = workspace.put("old.json", &capture(&first, false));
    let new = workspace.put("new.json", &capture(&second, false));
    let self_authored = workspace.put("self.json", &capture(&second, true));
    let mut other_capture = capture(&second, false);
    other_capture["pullRequestUrl"] = json!("https://example.test/pr/2");
    let other = workspace.put("other.json", &other_capture);
    let record = workspace.path("approval.json");
    let clock = SystemClock::default();
    assert_eq!(
        set_merge_approval(&record, &new, false, Some(&old), true, &clock).unwrap(),
        json!({"status":"NoApproval", "sourceCommit": second})
    );
    assert!(!record.exists());
    assert!(set_merge_approval(&record, &self_authored, true, None, false, &clock).is_err());
    set_merge_approval(&record, &old, true, None, false, &clock).unwrap();
    let before = fs::read(&record).unwrap();
    assert!(set_merge_approval(&record, &other, false, None, false, &clock).is_err());
    assert!(set_merge_approval(&record, &new, false, Some(&other), true, &clock).is_err());
    assert_eq!(fs::read(&record).unwrap(), before);
    assert!(test_merge_approval(&record, "https://example.test/pr/1", &second, &clock).is_err());
    assert_eq!(
        set_merge_approval(&record, &new, false, Some(&old), true, &clock).unwrap(),
        json!({"status":"Recorded", "sourceCommit": second})
    );
    assert_eq!(
        set_merge_approval(&record, &new, false, Some(&old), true, &clock).unwrap(),
        json!({"status":"Recorded", "sourceCommit": second})
    );
    assert!(set_merge_approval(&record, &self_authored, false, Some(&old), true, &clock).is_err());
    assert!(test_merge_approval(&record, "https://example.test/pr/1", &second, &clock).unwrap());
    set_merge_approval(&record, &new, false, None, false, &clock).unwrap();
    assert!(!test_merge_approval(&record, "https://example.test/pr/1", &first, &clock).unwrap());
    assert_eq!(
        set_merge_approval(&record, &new, false, Some(&old), true, &clock).unwrap(),
        json!({"status":"NoApproval", "sourceCommit": second})
    );
}

#[test]
fn in_memory_merge_contexts_use_the_same_binding_and_authority_checks() {
    let workspace = Workspace::new("merge-context-values");
    let first = "a".repeat(40);
    let second = "b".repeat(40);
    let context = |commit: &str, authored: Value| {
        json!({"schemaVersion":4, "pullRequestUrl":"https://example.test/pr/1",
            "pullRequest":{"reviewedSourceCommit":commit, "isAuthoredBySelf":authored}})
    };
    let old = workspace.put("old.json", &context(&first, json!(false)));
    let new = workspace.put("new.json", &context(&second, json!(false)));
    let self_authored = workspace.put("self.json", &context(&second, json!(true)));
    let record = workspace.path("approval.json");
    let clock = SystemClock::default();
    assert_eq!(
        set_merge_approval_from_files(&record, &new, false, Some(&old), true, &clock).unwrap(),
        json!({"status":"NoApproval", "sourceCommit": second})
    );
    set_merge_approval_from_files(&record, &old, true, None, false, &clock).unwrap();
    assert!(
        set_merge_approval_from_files(&record, &self_authored, false, Some(&old), true, &clock)
            .is_err()
    );
    assert_eq!(
        set_merge_approval_from_files(&record, &new, false, Some(&old), true, &clock).unwrap(),
        json!({"status":"Recorded", "sourceCommit": second})
    );
    fs::write(&new, br#"{"pullRequestUrl":"a","pullRequestUrl":"b"}"#).unwrap();
    assert!(set_merge_approval_from_files(&record, &new, false, None, false, &clock).is_err());
}

#[test]
fn in_memory_merge_contexts_reject_unsupported_versions_before_writing() {
    let workspace = Workspace::new("merge-context-versions");
    let first = "a".repeat(40);
    let second = "b".repeat(40);
    let context = |commit: &str| {
        json!({"schemaVersion":4, "pullRequestUrl":"https://example.test/pr/1",
            "pullRequest":{"reviewedSourceCommit":commit, "isAuthoredBySelf":false}})
    };
    let old = workspace.put("old.json", &context(&first));
    let new = workspace.put("new.json", &context(&second));
    let mut invalid_current = context(&second);
    invalid_current["schemaVersion"] = json!(2);
    let invalid_current = workspace.put("invalid-current.json", &invalid_current);
    let mut invalid_previous = context(&first);
    invalid_previous["schemaVersion"] = json!(2);
    let invalid_previous = workspace.put("invalid-previous.json", &invalid_previous);
    let record = workspace.path("approval.json");
    let clock = SystemClock::default();

    set_merge_approval_from_files(&record, &old, true, None, false, &clock).unwrap();
    let before = fs::read(&record).unwrap();

    assert!(
        set_merge_approval_from_files(&record, &invalid_current, true, None, false, &clock)
            .is_err()
    );
    assert_eq!(fs::read(&record).unwrap(), before);
    assert!(
        set_merge_approval_from_files(&record, &new, false, Some(&invalid_previous), true, &clock)
            .is_err()
    );
    assert_eq!(fs::read(&record).unwrap(), before);
}

#[test]
fn malformed_merge_decision_identifies_schema_failure() {
    let workspace = Workspace::new("merge-schema");
    let path = workspace.put(
        "approval.json",
        &json!({"schemaVersion": 1, "pullRequestUrl": "https://example.test/pr/1",
            "approveMerge": "false", "approvedSourceCommit": "a".repeat(40)}),
    );
    let error = test_merge_approval(
        &path,
        "https://example.test/pr/1",
        &"a".repeat(40),
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires threads and file locks")]
fn ordered_concurrent_audit_updates_preserve_every_identifier_and_response() {
    for mode in ["feedback", "decision"] {
        let workspace = Workspace::new(&format!("ordered-{mode}"));
        let artifact = workspace.put(
            "findings.json",
            &json!({"schemaVersion":1,"kind":"consolidated",
                "findings":[finding("F-1","src/lib.rs"), finding("F-2","src/lib.rs"),
                    finding("F-3","src/lib.rs")],"removed":[]}),
        );
        let record = workspace.path("record.json");
        let clock = SystemClock::default();
        let held = FileTransaction::open(&record, &clock).unwrap();
        let (contended, waits) = mpsc::channel();
        std::thread::scope(|scope| {
            let mut retries = Vec::new();
            let mut workers = Vec::new();
            for index in 0..3 {
                let (retry, release) = mpsc::channel();
                retries.push(retry);
                let worker_clock = ControlledContentionClock {
                    index,
                    contended: contended.clone(),
                    retry: Mutex::new(release),
                };
                let completed = contended.clone();
                let record = record.clone();
                let artifact = artifact.clone();
                let input = if mode == "feedback" {
                    let response = ["first", "second", "third"][index];
                    workspace.path(&format!("{response}.txt"))
                } else {
                    workspace.path(&format!("plan-{index}.json"))
                };
                if mode == "feedback" {
                    fs::write(&input, ["first", "second", "third"][index]).unwrap();
                } else {
                    fs::write(
                        &input,
                        to_vec(&json!({"schemaVersion":1,"decisions":[{
                            "findingId":format!("F-{}", index + 1),
                            "decision":"needs-audit",
                            "reason":"Ordered concurrent input"
                        }]}))
                        .unwrap(),
                    )
                    .unwrap();
                }
                workers.push(scope.spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if mode == "feedback" {
                            add_feedback(
                                &record,
                                &artifact,
                                ["first", "second", "third"][index],
                                "F-1",
                                &input,
                                &worker_clock,
                            )
                        } else {
                            add_decisions(
                                &record,
                                &input,
                                None,
                                false,
                                "2026-10-08T00:00:00Z",
                                &worker_clock,
                            )
                            .map(|_| ())
                        }
                    }));
                    let completion = match result {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(error)) => Err(error.to_string()),
                        Err(_) => Err("Worker panicked".into()),
                    };
                    completed
                        .send(ControlledContentionEvent::Complete(index, completion))
                        .expect("The coordinator receives worker completion");
                }));
            }
            let mut waiting = Vec::new();
            while waiting.len() < 3 {
                match waits.recv().unwrap() {
                    ControlledContentionEvent::Waiting(index) => waiting.push(index),
                    ControlledContentionEvent::Complete(index, result) => {
                        panic!("Worker {index} completed before contention: {result:?}")
                    }
                }
            }
            waiting.sort_unstable();
            drop(held);
            for index in waiting {
                retries[index].send(()).unwrap();
                match waits.recv().unwrap() {
                    ControlledContentionEvent::Complete(completed, result)
                        if completed == index =>
                    {
                        result.unwrap();
                    }
                    event => panic!("Unexpected completion order: {event:?}"),
                }
            }
            for worker in workers {
                worker.join().unwrap();
            }
        });

        let document: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        if mode == "feedback" {
            assert_eq!(
                document["feedback"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|feedback| feedback["responseId"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["first", "second", "third"]
            );
            assert_eq!(
                document["feedback"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|feedback| feedback["text"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["first", "second", "third"]
            );
        } else {
            assert_eq!(
                document["decisions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|decision| decision["findingId"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["F-1", "F-2", "F-3"]
            );
        }
    }
}
