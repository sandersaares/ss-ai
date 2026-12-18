//! Exercises the immutable semantic-filter matrix and its concurrency fences.
#![allow(
    clippy::indexing_slicing,
    clippy::assertions_on_result_states,
    reason = "The integration fixtures use fixed records and assert invalid states"
)]

use std::cell::Cell;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::sync::mpsc;
use std::sync::mpsc::{Receiver, Sender};
use std::thread;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_review_context::bytes_hash;
use ss_ai_review_workflow::dispatch_ledger::{self, DispatchPool};
use ss_ai_review_workflow::review_filter::{self, CreateOptions};
use ss_ai_review_workflow::review_work;
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_review_workflow::worker_input::{self, AssignmentOptions};
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, NativeProcess, ResourceLock, SystemClock, fail,
};
use tempfile::{Builder, TempDir};

/// Keeps every mutable fixture outside the worktree and removes it after the test.
struct Workspace(
    PathBuf,
    #[expect(
        dead_code,
        reason = "The directory remains owned until the fixture is dropped"
    )]
    TempDir,
);

impl Workspace {
    fn new(name: &str) -> Self {
        let temp = Builder::new()
            .prefix(&format!("ss-ai-review-filter-{name}-"))
            .tempdir()
            .unwrap();
        prepare_source(
            &PrepareSourceOptions {
                worktree_root_override: None,
                session_state: temp.path(),
                kind: SourceCheckoutKind::DirectorySnapshot,
                origin_repository_root: None,
                source_root: Some(temp.path()),
                pinned_commit: None,
                head_commit: None,
                diff_capture_path: None,
                reuse_existing: false,
                refresh: false,
            },
            &NativeProcess::new(temp.path()),
            &SystemClock::default(),
        )
        .unwrap();
        Self(temp.path().to_owned(), temp)
    }

    fn write_json(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        path
    }
}

/// Uses scheduler handoff rather than real time when a retained lock contends.
#[derive(Default)]
struct YieldClock;

impl Clock for YieldClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        thread::yield_now();
        Ok(())
    }
}

/// Stops a contender at its first observed lock conflict for controlled release.
struct GateClock {
    worker: usize,
    events: Sender<GateEvent>,
    release: Receiver<()>,
    reported: Cell<bool>,
}

/// Identifies both the blocked and terminal states of a gated worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GateEvent {
    Contended(usize),
    Exited(usize),
}

/// Reports worker termination even if its operation returns early or panics.
struct GateExitGuard {
    worker: usize,
    events: Sender<GateEvent>,
}

impl Drop for GateExitGuard {
    fn drop(&mut self) {
        _ = self.events.send(GateEvent::Exited(self.worker));
    }
}

/// Reports focus-lock contention through the same channel as completion.
struct EventGateClock {
    events: Sender<&'static str>,
    release: Receiver<()>,
    reported: Cell<bool>,
}

impl Clock for EventGateClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        if self.reported.replace(true) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Contention,
                "Unexpected repeated lock contention",
            ));
        }
        self.events
            .send("contended")
            .map_err(|error| fail(ss_ai_runtime::ErrorKind::Io, error.to_string()))?;
        self.release
            .recv()
            .map_err(|error| fail(ss_ai_runtime::ErrorKind::Io, error.to_string()))
    }
}

/// Creates a directory alias without requiring Windows symbolic-link privileges.
#[cfg(any(unix, windows))]
fn link_directory(target: &Path, link: &Path) {
    #[cfg(unix)]
    symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        // Pass both paths through the environment so metacharacters remain data.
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

impl Clock for GateClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        if self.reported.replace(true) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Contention,
                "Unexpected repeated lock contention",
            ));
        }
        self.events
            .send(GateEvent::Contended(self.worker))
            .map_err(|error| fail(ss_ai_runtime::ErrorKind::Io, error.to_string()))?;
        self.release
            .recv()
            .map_err(|error| fail(ss_ai_runtime::ErrorKind::Io, error.to_string()))
    }
}

/// Waits until every gated worker has reached the retained transaction lock.
fn wait_for_contention(events: &Receiver<GateEvent>, worker_count: usize) -> Vec<usize> {
    let mut waiting = Vec::with_capacity(worker_count);
    while waiting.len() < worker_count {
        match events.recv().unwrap() {
            GateEvent::Contended(worker) => waiting.push(worker),
            GateEvent::Exited(worker) => panic!("Worker {worker} exited before contention"),
        }
    }
    waiting.sort_unstable();
    waiting
}

/// Permits one worker and observes its completion before the next can proceed.
fn finish_contention(worker: usize, release: &Sender<()>, events: &Receiver<GateEvent>) {
    release.send(()).unwrap();
    match events.recv().unwrap() {
        GateEvent::Exited(completed) => assert_eq!(completed, worker),
        GateEvent::Contended(contended) => {
            panic!("Worker {contended} reported unexpected repeated contention")
        }
    }
}

fn create_filter(workspace: &Workspace) -> Value {
    let clock = SystemClock::default();
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/focus-general.md"),
        "# General contracts\n\n## Chapter\nKeep contracts precise.\n",
    )
    .unwrap();
    let files = json!([
        {"path": workspace.0.join("A.rs"), "sizeBytes": 1, "change": "modified"},
        {"path": workspace.0.join("a.rs"), "sizeBytes": 1, "change": "modified"}
    ]);
    let inventory = workspace.write_json("inventory.json", &files);
    let groups = workspace.write_json(
        "groups.json",
        &json!([
            {"groupId":"A","files":[files[0]]},
            {"groupId":"a","files":[files[1]]}
        ]),
    );
    fs::write(workspace.0.join("scope.md"), "# Scope\n\nPinned content.\n").unwrap();
    fs::write(
        workspace.0.join("content-overview.md"),
        "# Overview\n\nTwo Rust files.\n",
    )
    .unwrap();
    review_filter::create(
        &CreateOptions {
            session_state: &workspace.0,
            scope_path: &workspace.0.join("scope.md"),
            overview_path: &workspace.0.join("content-overview.md"),
            inventory_path: &inventory,
            file_groups_path: &groups,
            focus_area_directory: &workspace.0.join("focus"),
            repository_root: &workspace.0,
            output_directory: &workspace.0.join("review-filter"),
            include_pre_existing: true,
            repository_instructions: true,
            preparation: None,
            context_path: None,
        },
        &clock,
    )
    .unwrap()
}

#[test]
fn filter_creation_requires_verified_source_before_creating_output() {
    let workspace = Workspace::new("missing-source");
    let source_path = workspace.0.join("review-source.json");
    let source = fs::read(&source_path).unwrap();
    fs::remove_file(&source_path).unwrap();
    let output = workspace.0.join("review-filter");
    assert!(
        review_filter::create(
            &CreateOptions {
                session_state: &workspace.0,
                scope_path: &workspace.0.join("scope.md"),
                overview_path: &workspace.0.join("overview.md"),
                inventory_path: &workspace.0.join("inventory.json"),
                file_groups_path: &workspace.0.join("groups.json"),
                focus_area_directory: &workspace.0.join("focus"),
                repository_root: &workspace.0,
                output_directory: &output,
                include_pre_existing: false,
                repository_instructions: false,
                preparation: None,
                context_path: None,
            },
            &SystemClock::default(),
        )
        .is_err()
    );
    assert!(!output.exists());
    fs::write(source_path, source).unwrap();
}

#[test]
fn rejected_capture_leaves_output_reusable() {
    let workspace = Workspace::new("capture-before-output");
    let output = workspace.0.join("review-filter");
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/focus-general.md"),
        "# General contracts\n",
    )
    .unwrap();
    let file = json!({
        "path": workspace.0.join("lib.rs"),
        "sizeBytes": 1,
        "change": "modified"
    });
    let inventory = workspace.write_json("inventory.json", &json!([file]));
    let groups = workspace.write_json("groups.json", &json!([{"groupId":"rules","files":[file]}]));
    fs::write(
        workspace.0.join("scope.md"),
        "# Scope\n\nhttps://github.example/owner/repo/pull/2\n",
    )
    .unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    let mut capture: Value = serde_json::from_slice(include_bytes!(
        "../../../tests/fixtures/ss-review-query-capture.json"
    ))
    .unwrap();
    capture["pullRequestUrl"] = json!("https://github.example/owner/repo/pull/1");
    capture["repositoryUrl"] = json!("https://github.example/owner/repo");
    let capture_path = workspace.write_json("capture.json", &capture);
    let scope_path = workspace.0.join("scope.md");
    let overview_path = workspace.0.join("content-overview.md");
    let focus_path = workspace.0.join("focus");
    let options = || CreateOptions {
        session_state: &workspace.0,
        scope_path: &scope_path,
        overview_path: &overview_path,
        inventory_path: &inventory,
        file_groups_path: &groups,
        focus_area_directory: &focus_path,
        repository_root: &workspace.0,
        output_directory: &output,
        include_pre_existing: false,
        repository_instructions: false,
        preparation: None,
        context_path: Some(&capture_path),
    };

    assert!(review_filter::create(&options(), &YieldClock).is_err());
    assert!(!output.exists());

    capture["pullRequestUrl"] = json!("https://github.example/owner/repo/pull/2");
    capture["pullRequest"]["id"] = json!(2);
    capture["target"]["pullRequestId"] = json!(2);
    fs::write(&capture_path, serde_json::to_vec(&capture).unwrap()).unwrap();
    review_filter::create(&options(), &YieldClock).unwrap();
    assert!(output.join("manifest.json").is_file());
}

#[test]
fn filter_status_is_read_only_and_reports_unclaimed_queue_items() {
    let workspace = Workspace::new("status-read-only");
    let clock = SystemClock::default();
    let created = create_filter(&workspace);
    let manifest_path = Path::new(created["manifestPath"].as_str().unwrap());
    let queue_path = Path::new(created["queuePath"].as_str().unwrap());
    let manifest_before = fs::read(manifest_path).unwrap();
    let queue_before = fs::read(queue_path).unwrap();

    let status = review_filter::status(manifest_path, &clock).unwrap();

    assert_eq!(status["phase"], "filter");
    assert_eq!(status["sealed"], false);
    assert_eq!(status["counts"]["queued"], 2);
    assert_eq!(status["allComplete"], false);
    assert_eq!(fs::read(manifest_path).unwrap(), manifest_before);
    assert_eq!(fs::read(queue_path).unwrap(), queue_before);

    let mut unknown_queue: Value = serde_json::from_slice(&queue_before).unwrap();
    let decision_path = unknown_queue["items"][0]["decisionPath"].clone();
    unknown_queue["items"].as_array_mut().unwrap().push(json!({
        "groupId":"unexpected-group",
        "fileCount":1,
        "decisionPath":decision_path
    }));
    fs::write(queue_path, serde_json::to_vec(&unknown_queue).unwrap()).unwrap();
    let unknown = review_filter::status(manifest_path, &clock).unwrap();
    assert!(
        unknown["queuedGroupIds"]
            .as_array()
            .unwrap()
            .contains(&json!("unexpected-group"))
    );
    assert_eq!(unknown["allComplete"], false);
}

#[test]
fn filter_creation_rejects_duplicate_normalized_inventory_paths() {
    let workspace = Workspace::new("normalized-inventory-duplicate");
    let clock = YieldClock;
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/focus-general.md"),
        "# General contracts\n",
    )
    .unwrap();
    let root = workspace.0.to_str().unwrap();
    let (first_path, second_path) = if cfg!(windows) {
        (
            format!("{root}\\repo\\a.rs"),
            format!("{root}\\repo\\.\\a.rs"),
        )
    } else {
        (format!("{root}/repo/a.rs"), format!("{root}/repo/./a.rs"))
    };
    let first = json!({"path":first_path,"sizeBytes":1,"change":"modified"});
    let second = json!({"path":second_path,"sizeBytes":1,"change":"modified"});
    let inventory = workspace.write_json("inventory.json", &json!([first, second]));
    let groups = workspace.write_json(
        "groups.json",
        &json!([{"groupId":"rules","files":[first, second]}]),
    );
    fs::write(workspace.0.join("scope.md"), "# Scope\n").unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    let output = workspace.0.join("review-filter");
    let error = review_filter::create(
        &CreateOptions {
            session_state: &workspace.0,
            scope_path: &workspace.0.join("scope.md"),
            overview_path: &workspace.0.join("content-overview.md"),
            inventory_path: &inventory,
            file_groups_path: &groups,
            focus_area_directory: &workspace.0.join("focus"),
            repository_root: &workspace.0,
            output_directory: &output,
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &clock,
    )
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("Inventory entry [1] repeats path")
    );
    assert!(!output.exists());
}

#[test]
fn filter_creation_rejects_inventory_paths_outside_verified_source() {
    let workspace = Workspace::new("outside-source");
    let outside = Builder::new()
        .prefix("ss-ai-review-filter-outside-")
        .tempdir()
        .unwrap();
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/focus-general.md"),
        "# General contracts\n",
    )
    .unwrap();
    let file = json!({
        "path": outside.path().join("outside.rs"),
        "sizeBytes": 1,
        "change": "modified"
    });
    let inventory = workspace.write_json("inventory.json", &json!([file]));
    let groups = workspace.write_json(
        "groups.json",
        &json!([{"groupId":"outside","files":[file]}]),
    );
    fs::write(workspace.0.join("scope.md"), "# Scope\n").unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    let output = workspace.0.join("review-filter");

    let error = review_filter::create(
        &CreateOptions {
            session_state: &workspace.0,
            scope_path: &workspace.0.join("scope.md"),
            overview_path: &workspace.0.join("content-overview.md"),
            inventory_path: &inventory,
            file_groups_path: &groups,
            focus_area_directory: &workspace.0.join("focus"),
            repository_root: &workspace.0,
            output_directory: &output,
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &YieldClock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("outside the review source root"));
    assert!(!output.join("manifest.json").exists());
}

#[test]
fn filter_creation_accepts_deleted_inventory_paths_within_source() {
    let workspace = Workspace::new("deleted-source-file");
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/focus-general.md"),
        "# General contracts\n",
    )
    .unwrap();
    let deleted_path = workspace.0.join("removed/deleted.rs");
    assert!(!deleted_path.exists());
    let file = json!({
        "path": deleted_path,
        "sizeBytes": 1,
        "change": "deleted"
    });
    let inventory = workspace.write_json("inventory.json", &json!([file]));
    let groups = workspace.write_json(
        "groups.json",
        &json!([{"groupId":"deleted","files":[file]}]),
    );
    fs::write(workspace.0.join("scope.md"), "# Scope\n").unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    let output = workspace.0.join("review-filter");

    let created = review_filter::create(
        &CreateOptions {
            session_state: &workspace.0,
            scope_path: &workspace.0.join("scope.md"),
            overview_path: &workspace.0.join("content-overview.md"),
            inventory_path: &inventory,
            file_groups_path: &groups,
            focus_area_directory: &workspace.0.join("focus"),
            repository_root: &workspace.0,
            output_directory: &output,
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &YieldClock,
    )
    .unwrap();

    assert!(Path::new(created["manifestPath"].as_str().unwrap()).exists());
}

#[test]
fn filter_creation_accepts_deleted_path_below_replacement_file() {
    let workspace = Workspace::new("directory-to-file");
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/focus-general.md"),
        "# General contracts\n",
    )
    .unwrap();
    fs::write(workspace.0.join("component"), b"replacement file").unwrap();
    let replacement = json!({
        "path": workspace.0.join("component"),
        "sizeBytes": 16,
        "change": "new"
    });
    let deleted = json!({
        "path": workspace.0.join("component/removed.rs"),
        "sizeBytes": 0,
        "change": "deleted"
    });
    let inventory = workspace.write_json("inventory.json", &json!([replacement, deleted]));
    let groups = workspace.write_json(
        "groups.json",
        &json!([{"groupId":"replacement","files":[replacement, deleted]}]),
    );
    fs::write(workspace.0.join("scope.md"), "# Scope\n").unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    let output = workspace.0.join("review-filter");

    review_filter::create(
        &CreateOptions {
            session_state: &workspace.0,
            scope_path: &workspace.0.join("scope.md"),
            overview_path: &workspace.0.join("content-overview.md"),
            inventory_path: &inventory,
            file_groups_path: &groups,
            focus_area_directory: &workspace.0.join("focus"),
            repository_root: &workspace.0,
            output_directory: &output,
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &YieldClock,
    )
    .unwrap();

    assert!(output.join("manifest.json").exists());
}

fn decision(_manifest: &Value, group_id: &str, reason: &str) -> Value {
    json!({
        "schemaVersion": 2,
        "groupId": group_id,
        "inspectedFileContents": false,
        "decisions": [{
            "focusAreaId": "focus-001",
            "relevant": true,
            "reason": reason
        }]
    })
}

fn assignment(workspace: &Workspace, group_id: &str) -> PathBuf {
    let manifest: Value =
        serde_json::from_slice(&fs::read(workspace.0.join("review-filter/manifest.json")).unwrap())
            .unwrap();
    let attempt = workspace.0.join(format!("attempt-{group_id}"));
    fs::create_dir_all(&attempt).unwrap();
    let prompt = attempt.join("prompt.md");
    let workflow_data = attempt.join("workflow-data.md");
    fs::write(&prompt, "# Filter prompt\n").unwrap();
    fs::write(&workflow_data, "# Filter workflow data\n").unwrap();
    let document = |id: &str, path: &Path| {
        let bytes = fs::read(path).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        json!({
            "id": id,
            "path": path,
            "sha256": bytes_hash(&bytes),
            "sizeBytes": bytes.len(),
            "lineCount": text
                .chars()
                .filter(|character| *character == '\n')
                .count()
                .saturating_add(1)
        })
    };
    workspace.write_json(
        &format!("attempt-{group_id}/assignment.json"),
        &json!({
            "schemaVersion": 4,
            "phase": "filter",
            "resume": false,
            "sourceRoot": manifest["repositoryRoot"],
            "sourceGeneration": manifest["sourceGeneration"],
            "pinnedCommit": null,
            "diagnosticsPath": attempt.join("input-diagnostics.json"),
            "contextPath": null,
            "groupId": group_id,
            "manifestPath": workspace.0.join("review-filter/manifest.json"),
            "documents": [
                document("prompt", &prompt),
                document("scope", Path::new(manifest["scopePath"].as_str().unwrap())),
                document("workflowData", &workflow_data),
                document("focusAreaCatalog", Path::new(manifest["catalogPath"].as_str().unwrap())),
                document("overview", Path::new(manifest["overviewPath"].as_str().unwrap()))
            ]
        }),
    )
}

fn drain_queue(path: &Path) {
    let clock = SystemClock::default();
    loop {
        if review_work::next(path, &clock).unwrap()["exhausted"] == true {
            return;
        }
    }
}

#[test]
fn creation_snapshots_inputs_and_uses_collision_free_decision_paths() {
    let workspace = Workspace::new("snapshot");
    let result = create_filter(&workspace);
    let manifest: Value =
        serde_json::from_slice(&fs::read(result["manifestPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(manifest["includePreExisting"], true);
    assert_eq!(manifest["repositoryInstructions"], true);
    assert_eq!(manifest["groups"][0]["groupId"], "A");
    assert_eq!(manifest["groups"][1]["groupId"], "a");
    assert_ne!(
        manifest["groups"][0]["decisionPath"],
        manifest["groups"][1]["decisionPath"]
    );
    assert!(
        manifest["groups"][0]["decisionPath"]
            .as_str()
            .unwrap()
            .ends_with("decision-0001.json")
    );
    let catalog = fs::read_to_string(manifest["catalogPath"].as_str().unwrap()).unwrap();
    assert!(
        catalog
            .replace('\\', "/")
            .contains("review-filter/focus-areas/focus-general.md")
    );
    assert!(catalog.contains("No explicit restriction"));
    assert!(catalog.contains("Path criteria: None (semantic / unrestricted)"));
}

#[cfg(any(unix, windows))]
#[test]
fn filter_creation_uses_target_lock_through_focus_directory_alias() {
    let workspace = Workspace::new("aliased-focus-lock");
    let clock = SystemClock::default();
    _ = create_filter(&workspace);
    fs::remove_dir_all(workspace.0.join("review-filter")).unwrap();
    let focus = workspace.0.join("focus");
    let alias = workspace.0.join("focus-alias");
    link_directory(&focus, &alias);
    let held = ResourceLock::open(&focus, LockMode::Exclusive, &clock).unwrap();
    let backup = workspace.0.join("focus-backup");
    fs::rename(&focus, &backup).unwrap();
    let (events_tx, events_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let output = workspace.0.join("review-filter");
    thread::scope(|scope| {
        let worker = scope.spawn(move || {
            // The drop guard releases the parent even if creation panics before
            // it reports completion. No second sender remains in the parent.
            let _finished = EventFinishGuard(events_tx);
            review_filter::create(
                &CreateOptions {
                    session_state: &workspace.0,
                    scope_path: &workspace.0.join("scope.md"),
                    overview_path: &workspace.0.join("content-overview.md"),
                    inventory_path: &workspace.0.join("inventory.json"),
                    file_groups_path: &workspace.0.join("groups.json"),
                    focus_area_directory: &alias,
                    repository_root: &workspace.0,
                    output_directory: &output,
                    include_pre_existing: false,
                    repository_instructions: false,
                    preparation: None,
                    context_path: None,
                },
                &EventGateClock {
                    events: _finished.0.clone(),
                    release: release_rx,
                    reported: Cell::new(false),
                },
            )
        });
        assert_eq!(events_rx.recv().unwrap(), "contended");
        fs::rename(&backup, &focus).unwrap();
        drop(held);
        release_tx.send(()).unwrap();
        worker.join().unwrap().unwrap();
    });
}

/// Signals worker termination through the event channel during unwinding.
struct EventFinishGuard(Sender<&'static str>);

impl Drop for EventFinishGuard {
    fn drop(&mut self) {
        _ = self.0.send("finished");
    }
}

#[test]
fn catalog_preserves_every_embedded_applicability_alternative() {
    let workspace = Workspace::new("catalog");
    let content = "# Rules\n\n## Script contracts\n\nKeep contracts stable.\n\n<!-- ss-review scope metadata -->\n";
    let span = json!({
        "root":"instruction-set-raw",
        "path":"rules.md",
        "startLine":1,
        "endLine":1
    });
    let alternative = |scope, origin: &str, uncertainty: Option<&str>| {
        let mut value = json!({
            "effectiveScope":scope,
            "necessaryPathScope":{"base":"scripts","include":["**/*.ps1"]},
            "declarations":[span],
            "origins":[origin],
            "uncertainties": uncertainty.map_or_else(
                || json!([]),
                |reason| json!([{"reason":reason,"evidence":[span]}])
            )
        });
        if uncertainty.is_none() {
            value["pathScope"] = json!({"base":"scripts","include":["**/*.ps1"]});
        }
        value
    };
    let metadata = json!({
        "schemaVersion":2,
        "contentSha256":format!("{:X}", Sha256::digest(content.as_bytes())),
        "map":{
            "schemaVersion":2,
            "categories":[{"id":"scripts","title":"Scripts"}],
            "chapters":[{
                "id":"script-contracts",
                "categoryId":"scripts",
                "content":span,
                "sources":[span],
                "applicability":[
                    alternative("Direct script rules", "direct", None),
                    alternative("Rules reached through references", "parent -> child", Some("Context may vary"))
                ]
            }]
        }
    });
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/focus-scripts.md"),
        format!(
            "<!-- ss-review applicability {} -->\n{}",
            STANDARD.encode(serde_json::to_vec(&metadata).unwrap()),
            content
        ),
    )
    .unwrap();
    let source = workspace.write_json(
        "inventory.json",
        &json!([{
            "path":workspace.0.join("script.ps1"),
            "sizeBytes":1,
            "change":"modified"
        }]),
    );
    let groups = workspace.write_json(
        "groups.json",
        &json!([{
            "groupId":"scripts",
            "files":[{
                "path":workspace.0.join("script.ps1"),
                "sizeBytes":1,
                "change":"modified"
            }]
        }]),
    );
    fs::write(workspace.0.join("scope.md"), "# Scope\n").unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    let created = review_filter::create(
        &CreateOptions {
            session_state: &workspace.0,
            scope_path: &workspace.0.join("scope.md"),
            overview_path: &workspace.0.join("content-overview.md"),
            inventory_path: &source,
            file_groups_path: &groups,
            focus_area_directory: &workspace.0.join("focus"),
            repository_root: &workspace.0,
            output_directory: &workspace.0.join("review-filter"),
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &YieldClock,
    )
    .unwrap();
    let catalog = fs::read_to_string(created["catalogPath"].as_str().unwrap()).unwrap();
    assert!(catalog.contains("Direct script rules"));
    assert!(catalog.contains("Rules reached through references"));
    assert!(catalog.contains("scripts: **/*.ps1"));
    assert!(catalog.contains("parent -> child"));
    assert!(catalog.contains("Context may vary"));
    assert!(catalog.contains("Script contracts"));
}

#[test]
fn concurrent_queue_claims_are_distinct_and_interrupted_claims_block_sealing() {
    let workspace = Workspace::new("queue");
    let result = create_filter(&workspace);
    let queue = PathBuf::from(result["queuePath"].as_str().unwrap());
    let held = FileTransaction::open(&queue, &YieldClock).unwrap();
    let (events_tx, events_rx) = mpsc::channel();
    let mut releases = Vec::new();
    let mut workers = Vec::new();
    for worker in 0..2 {
        let (release, receiver) = mpsc::channel();
        releases.push(release);
        workers.push(thread::spawn({
            let queue = queue.clone();
            let events = events_tx.clone();
            move || {
                let _exit = GateExitGuard {
                    worker,
                    events: events.clone(),
                };
                review_work::next(
                    &queue,
                    &GateClock {
                        worker,
                        events,
                        release: receiver,
                        reported: Cell::new(false),
                    },
                )
            }
        }));
    }
    assert_eq!(wait_for_contention(&events_rx, 2), [0, 1]);
    drop(held);

    // The queue transaction covers the complete claim. Releasing one worker
    // until it completes prevents a retry from colliding with the other claim.
    finish_contention(0, &releases[0], &events_rx);
    let mut workers = workers.into_iter();
    let first = workers.next().unwrap().join().unwrap().unwrap();
    finish_contention(1, &releases[1], &events_rx);
    let second = workers.next().unwrap().join().unwrap().unwrap();
    assert_ne!(first["item"]["groupId"], second["item"]["groupId"]);
    assert_eq!(
        review_work::next(&queue, &YieldClock).unwrap()["exhausted"],
        true
    );
    let report = review_filter::validate(
        Path::new(result["manifestPath"].as_str().unwrap()),
        true,
        &YieldClock,
    )
    .unwrap();
    assert_eq!(report["isValid"], false);
    assert_eq!(report["missingGroupIds"].as_array().unwrap().len(), 2);
}

#[test]
fn competing_identical_writes_are_idempotent_and_conflicts_are_rejected() {
    let workspace = Workspace::new("contention");
    let result = create_filter(&workspace);
    let manifest_path = PathBuf::from(result["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    drain_queue(Path::new(result["queuePath"].as_str().unwrap()));
    let assignment = assignment(&workspace, "A");
    let first = workspace.write_json("decision-first.json", &decision(&manifest, "A", "same"));
    let second = workspace.write_json("decision-second.json", &decision(&manifest, "A", "same"));
    let held = ResourceLock::open(
        &workspace.0.join("review-filter/seal"),
        LockMode::Exclusive,
        &YieldClock,
    )
    .unwrap();
    let (events_tx, events_rx) = mpsc::channel();
    let mut releases = Vec::new();
    let mut workers = Vec::new();
    for (worker, draft) in [first, second].into_iter().enumerate() {
        let (release, receiver) = mpsc::channel();
        releases.push(release);
        workers.push(thread::spawn({
            let manifest_path = manifest_path.clone();
            let assignment = assignment.clone();
            let events = events_tx.clone();
            move || {
                let _exit = GateExitGuard {
                    worker,
                    events: events.clone(),
                };
                review_filter::record_decision(
                    &manifest_path,
                    &draft,
                    Some(&assignment),
                    false,
                    None,
                    &GateClock {
                        worker,
                        events,
                        release: receiver,
                        reported: Cell::new(false),
                    },
                )
            }
        }));
    }
    assert_eq!(wait_for_contention(&events_rx, 2), [0, 1]);
    drop(held);

    // The first completed writer establishes the decision. The second observes
    // the same bytes and reports an idempotent replay.
    finish_contention(0, &releases[0], &events_rx);
    let mut workers = workers.into_iter();
    let first = workers.next().unwrap().join().unwrap().unwrap();
    finish_contention(1, &releases[1], &events_rx);
    let second = workers.next().unwrap().join().unwrap().unwrap();
    assert!(!first.already_recorded);
    assert!(second.already_recorded);
    assert!(
        serde_json::from_slice::<Value>(
            &fs::read(workspace.0.join("attempt-A/input-diagnostics.json")).unwrap()
        )
        .unwrap()["completedAtUtc"]
            .as_str()
            .is_some()
    );

    let conflict = workspace.write_json(
        "decision-conflict.json",
        &decision(&manifest, "A", "different"),
    );
    let error = review_filter::record_decision(
        &manifest_path,
        &conflict,
        Some(&assignment),
        false,
        None,
        &YieldClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("conflicting filter decision"));
}

#[test]
fn filter_completion_rejects_another_attempt_assignment_diagnostics_path() {
    let workspace = Workspace::new("foreign-attempt-diagnostics");
    let created = create_filter(&workspace);
    let manifest_path = PathBuf::from(created["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    drain_queue(Path::new(created["queuePath"].as_str().unwrap()));
    let assignment_path = assignment(&workspace, "A");
    let mut assignment_value: Value =
        serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
    let foreign = workspace.0.join("foreign-attempt");
    fs::create_dir_all(&foreign).unwrap();
    let diagnostics_path = foreign.join("input-diagnostics.json");
    let mut foreign_assignment = assignment_value.clone();
    foreign_assignment["groupId"] = json!("a");
    foreign_assignment["diagnosticsPath"] = json!(diagnostics_path);
    workspace.write_json("foreign-attempt/assignment.json", &foreign_assignment);
    assignment_value["diagnosticsPath"] = json!(foreign.join("input-diagnostics.json"));
    fs::write(
        &assignment_path,
        serde_json::to_vec(&assignment_value).unwrap(),
    )
    .unwrap();
    let decision_path =
        workspace.write_json("decision.json", &decision(&manifest, "A", "Review both"));

    let error = review_filter::record_decision(
        &manifest_path,
        &decision_path,
        Some(&assignment_path),
        false,
        None,
        &YieldClock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("filter group"), "{error}");
    assert!(!Path::new(manifest["groups"][0]["decisionPath"].as_str().unwrap()).exists());
}

#[test]
fn malformed_attempt_diagnostics_do_not_fail_a_committed_filter_decision() {
    let workspace = Workspace::new("malformed-filter-diagnostics");
    let result = create_filter(&workspace);
    let manifest_path = Path::new(result["manifestPath"].as_str().unwrap()).to_path_buf();
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let assignment = assignment(&workspace, "A");
    let diagnostics: Value = serde_json::from_slice(&fs::read(&assignment).unwrap()).unwrap();
    let diagnostics_path = Path::new(diagnostics["diagnosticsPath"].as_str().unwrap());
    fs::write(diagnostics_path, b"{").unwrap();
    let draft = workspace.write_json(
        "filter-decision.json",
        &decision(&manifest, "A", "evidence"),
    );

    let receipt = review_filter::record_decision(
        &manifest_path,
        &draft,
        Some(&assignment),
        false,
        None,
        &SystemClock::default(),
    )
    .unwrap();
    assert!(receipt.diagnostics_error.is_some());
    assert!(Path::new(manifest["groups"][0]["decisionPath"].as_str().unwrap()).is_file());

    let replay = review_filter::record_decision(
        &manifest_path,
        &draft,
        Some(&assignment),
        false,
        None,
        &SystemClock::default(),
    )
    .unwrap();
    assert!(replay.already_recorded);
    assert!(replay.diagnostics_error.is_some());
}

#[test]
fn repair_and_writes_stop_at_the_immutable_seal() {
    let workspace = Workspace::new("seal");
    let result = create_filter(&workspace);
    let manifest_path = PathBuf::from(result["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    drain_queue(Path::new(result["queuePath"].as_str().unwrap()));
    for group_id in ["A", "a"] {
        let draft = workspace.write_json(
            &format!("draft-{group_id}.json"),
            &decision(&manifest, group_id, "selected"),
        );
        review_filter::record_decision(
            &manifest_path,
            &draft,
            Some(&assignment(&workspace, group_id)),
            false,
            None,
            &YieldClock,
        )
        .unwrap();
    }

    let repair = workspace.write_json(
        "repair.json",
        &decision(&manifest, "A", "coordinator repair"),
    );
    review_filter::record_decision(&manifest_path, &repair, None, true, Some("A"), &YieldClock)
        .unwrap();
    let sealed = review_filter::validate(&manifest_path, true, &YieldClock).unwrap();
    assert_eq!(sealed["isValid"], true);
    assert_eq!(sealed["selectedPairCount"], 2);
    assert_eq!(sealed["excludedPairCount"], 0);
    assert_eq!(sealed["zeroMatchGroupIds"], json!([]));
    assert_eq!(sealed["zeroMatchFocusAreaIds"], json!([]));
    assert!(
        review_filter::record_decision(
            &manifest_path,
            &repair,
            None,
            true,
            Some("A"),
            &YieldClock,
        )
        .is_err()
    );
}

#[test]
fn sealed_payload_must_match_recorded_group_decisions() {
    for mutated_field in ["relevant", "reason"] {
        let workspace = Workspace::new(mutated_field);
        let result = create_filter(&workspace);
        let manifest_path = PathBuf::from(result["manifestPath"].as_str().unwrap());
        let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        drain_queue(Path::new(result["queuePath"].as_str().unwrap()));
        for group_id in ["A", "a"] {
            let draft = workspace.write_json(
                &format!("recorded-{group_id}.json"),
                &decision(&manifest, group_id, "The group matches the focus area."),
            );
            review_filter::record_decision(
                &manifest_path,
                &draft,
                Some(&assignment(&workspace, group_id)),
                false,
                None,
                &YieldClock,
            )
            .unwrap();
        }
        review_filter::validate(&manifest_path, true, &YieldClock).unwrap();

        let sealed_path = workspace.0.join("review-filter/sealed-decisions.json");
        let mut sealed: Value = serde_json::from_slice(&fs::read(&sealed_path).unwrap()).unwrap();
        match mutated_field {
            "relevant" => sealed["groups"][0]["decisions"][0]["relevant"] = json!(false),
            "reason" => {
                sealed["groups"][0]["decisions"][0]["reason"] = json!("Tampered explanation.");
            }
            _ => unreachable!(),
        }
        fs::write(&sealed_path, serde_json::to_vec(&sealed).unwrap()).unwrap();

        for seal in [false, true] {
            let error = review_filter::validate(&manifest_path, seal, &YieldClock)
                .expect_err("validation must reject tampered sealed decisions");
            assert!(
                error
                    .to_string()
                    .contains("differ from recorded filter decisions"),
                "{error}"
            );
        }
        assert!(
            review_filter::load_sealed_decisions(&manifest_path, &YieldClock).is_err(),
            "{mutated_field}"
        );

        let artifacts = workspace.0.join("artifacts");
        fs::create_dir_all(&artifacts).unwrap();
        assert!(
            review_work::create_from_filter(
                &manifest_path,
                &artifacts,
                &workspace.0.join("work"),
                std::num::NonZeroUsize::MIN,
                &YieldClock,
            )
            .is_err(),
            "{mutated_field}"
        );
    }
}

#[test]
fn repair_cannot_interleave_with_sealing_under_the_shared_fence() {
    exercise_repair_seal_order(RepairSealOrder::RepairFirst);
    exercise_repair_seal_order(RepairSealOrder::SealFirst);
}

/// Selects which operation proceeds first after both contend on the seal fence.
#[derive(Clone, Copy)]
enum RepairSealOrder {
    RepairFirst,
    SealFirst,
}

/// Exercises one fully serialized ordering of repair and sealing.
fn exercise_repair_seal_order(order: RepairSealOrder) {
    let name = match order {
        RepairSealOrder::RepairFirst => "repair-race-repair-first",
        RepairSealOrder::SealFirst => "repair-race-seal-first",
    };
    let workspace = Workspace::new(name);
    let result = create_filter(&workspace);
    let manifest_path = PathBuf::from(result["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    drain_queue(Path::new(result["queuePath"].as_str().unwrap()));
    for group_id in ["A", "a"] {
        let draft = workspace.write_json(
            &format!("race-draft-{group_id}.json"),
            &decision(&manifest, group_id, "original"),
        );
        review_filter::record_decision(
            &manifest_path,
            &draft,
            Some(&assignment(&workspace, group_id)),
            false,
            None,
            &YieldClock,
        )
        .unwrap();
    }
    let repair_path =
        workspace.write_json("race-repair.json", &decision(&manifest, "A", "repaired"));
    let held = ResourceLock::open(
        &workspace.0.join("review-filter/seal"),
        LockMode::Exclusive,
        &YieldClock,
    )
    .unwrap();
    let (events_tx, events_rx) = mpsc::channel();
    let (release_repair_tx, release_repair_rx) = mpsc::channel();
    let (release_seal_tx, release_seal_rx) = mpsc::channel();
    let repair_handle = {
        let manifest_path = manifest_path.clone();
        let events = events_tx.clone();
        thread::spawn(move || {
            let _exit = GateExitGuard {
                worker: 0,
                events: events.clone(),
            };
            review_filter::record_decision(
                &manifest_path,
                &repair_path,
                None,
                true,
                Some("A"),
                &GateClock {
                    worker: 0,
                    events,
                    release: release_repair_rx,
                    reported: Cell::new(false),
                },
            )
        })
    };
    let seal_handle = {
        let events = events_tx;
        thread::spawn(move || {
            let _exit = GateExitGuard {
                worker: 1,
                events: events.clone(),
            };
            review_filter::validate(
                &manifest_path,
                true,
                &GateClock {
                    worker: 1,
                    events,
                    release: release_seal_rx,
                    reported: Cell::new(false),
                },
            )
        })
    };
    assert_eq!(wait_for_contention(&events_rx, 2), [0, 1]);
    drop(held);

    let (repair, seal) = match order {
        RepairSealOrder::RepairFirst => {
            finish_contention(0, &release_repair_tx, &events_rx);
            let repair = repair_handle.join().unwrap();
            finish_contention(1, &release_seal_tx, &events_rx);
            let seal = seal_handle.join().unwrap();
            (repair, seal)
        }
        RepairSealOrder::SealFirst => {
            finish_contention(1, &release_seal_tx, &events_rx);
            let seal = seal_handle.join().unwrap();
            finish_contention(0, &release_repair_tx, &events_rx);
            let repair = repair_handle.join().unwrap();
            (repair, seal)
        }
    };

    seal.unwrap();
    let sealed: Value = serde_json::from_slice(
        &fs::read(workspace.0.join("review-filter/sealed-decisions.json")).unwrap(),
    )
    .unwrap();
    let reason = sealed["groups"][0]["decisions"][0]["reason"]
        .as_str()
        .unwrap();
    match order {
        RepairSealOrder::RepairFirst => {
            repair.unwrap();
            assert_eq!(reason, "repaired");
        }
        RepairSealOrder::SealFirst => {
            let error = repair.expect_err("repair must reject an existing seal");
            assert_eq!(
                ss_ai_runtime::classification(&error),
                ss_ai_runtime::ErrorKind::InvalidInput
            );
            assert!(error.to_string().contains("Filter decisions are sealed"));
            assert_eq!(reason, "original");
        }
    }
}

#[test]
fn all_pruned_filter_produces_valid_zero_dispatch_review_work() {
    let workspace = Workspace::new("all-pruned-work");
    let result = create_filter(&workspace);
    let manifest_path = PathBuf::from(result["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    drain_queue(Path::new(result["queuePath"].as_str().unwrap()));
    for group_id in ["A", "a"] {
        let mut draft = decision(&manifest, group_id, "The group is outside this focus area.");
        draft["decisions"][0]["relevant"] = json!(false);
        let draft = workspace.write_json(&format!("excluded-{group_id}.json"), &draft);
        review_filter::record_decision(
            &manifest_path,
            &draft,
            Some(&assignment(&workspace, group_id)),
            false,
            None,
            &YieldClock,
        )
        .unwrap();
    }
    review_filter::validate(&manifest_path, true, &YieldClock).unwrap();
    fs::create_dir_all(workspace.0.join("artifacts")).unwrap();
    let receipt = review_work::create_from_filter(
        &manifest_path,
        &workspace.0.join("artifacts"),
        &workspace.0.join("work"),
        std::num::NonZeroUsize::MIN,
        &YieldClock,
    )
    .unwrap();
    assert_eq!(receipt["dispatchCount"], 0);
    assert_eq!(receipt["excludedReviewerCount"], 1);
    assert_eq!(receipt["fileCount"], 2);
    let dispatch: Value =
        serde_json::from_slice(&fs::read(receipt["focusAreaQueuePath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert!(dispatch["items"].as_array().unwrap().is_empty());
    assert_eq!(
        review_work::validate(
            Path::new(receipt["manifestPath"].as_str().unwrap()),
            &workspace.0.join("artifacts"),
            &YieldClock,
        )
        .unwrap()["isValid"],
        true
    );
    let status = review_work::writeup_status(
        Path::new(receipt["manifestPath"].as_str().unwrap()),
        &YieldClock,
    )
    .unwrap();
    assert_eq!(status["allComplete"], true);
    let detection = review_work::detection_status(
        Path::new(receipt["manifestPath"].as_str().unwrap()),
        &YieldClock,
    )
    .unwrap();
    assert_eq!(detection["counts"]["excluded"], 1);
    assert_eq!(detection["allComplete"], true);

    let work_manifest: Value =
        serde_json::from_slice(&fs::read(receipt["manifestPath"].as_str().unwrap()).unwrap())
            .unwrap();
    let excluded = &work_manifest["reviewers"][0];
    let artifact_path = Path::new(excluded["artifactPath"].as_str().unwrap());
    let artifact_bytes = fs::read(artifact_path).unwrap();
    fs::remove_file(artifact_path).unwrap();
    let missing_detection = review_work::detection_status(
        Path::new(receipt["manifestPath"].as_str().unwrap()),
        &YieldClock,
    )
    .unwrap();
    assert_eq!(missing_detection["allComplete"], false);
    assert!(
        missing_detection["incompleteReviewers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["reviewerId"] == excluded["reviewerId"])
    );
    let missing = review_work::writeup_status(
        Path::new(receipt["manifestPath"].as_str().unwrap()),
        &YieldClock,
    )
    .unwrap();
    assert_eq!(missing["allComplete"], false);
    assert!(
        missing["incompleteDetectionReviewerIds"]
            .as_array()
            .unwrap()
            .contains(&excluded["reviewerId"])
    );
    fs::write(artifact_path, artifact_bytes).unwrap();

    let dispatch_path = Path::new(receipt["focusAreaQueuePath"].as_str().unwrap());
    let dispatch_bytes = fs::read(dispatch_path).unwrap();
    let mut dispatch: Value = serde_json::from_slice(&dispatch_bytes).unwrap();
    dispatch["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"reviewerId":excluded["reviewerId"]}));
    fs::write(dispatch_path, serde_json::to_vec(&dispatch).unwrap()).unwrap();
    let queued = review_work::writeup_status(
        Path::new(receipt["manifestPath"].as_str().unwrap()),
        &YieldClock,
    )
    .unwrap();
    assert_eq!(queued["allComplete"], false);
    assert!(
        queued["incompleteDetectionReviewerIds"]
            .as_array()
            .unwrap()
            .contains(&excluded["reviewerId"])
    );
}

#[test]
fn filter_assignment_inherits_bound_scope_authorization_and_group() {
    let workspace = Workspace::new("assignment");
    let result = create_filter(&workspace);
    let manifest_path = PathBuf::from(result["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let attempt = workspace.0.join("attempt");
    fs::create_dir_all(&attempt).unwrap();
    let created = worker_input::create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "filter",
            session_state: &workspace.0,
            scope_path: Some(Path::new(manifest["scopePath"].as_str().unwrap())),
            output_directory: &attempt,
            skill_root: &skill,
            executable: &workspace.0.join("ss-ai.exe"),
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: Some(&manifest_path),
            group_id: Some("A"),
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: true,
            include_pre_existing: true,
        },
        &YieldClock,
    )
    .unwrap();
    let assignment_path = Path::new(created["assignmentPath"].as_str().unwrap());
    let assignment: Value = serde_json::from_slice(&fs::read(assignment_path).unwrap()).unwrap();
    assert_eq!(assignment["phase"], "filter");
    assert_eq!(assignment["groupId"], "A");
    let dispatch = created["dispatchPrompt"].as_str().unwrap();
    assert_eq!(dispatch.lines().count(), 3);
    assert!(dispatch.contains("--all"));
    assert!(!dispatch.contains("SKILL_ROOT: "));
    assert!(dispatch.contains("complete: true"));
    assert!(!dispatch.contains("NESTED_TASK_DISPATCH_REQUIRED"));
    let ids: Vec<_> = assignment["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|document| document["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "prompt",
            "scope",
            "workflowData",
            "focusAreaCatalog",
            "overview"
        ]
    );
    assert!(
        worker_input::read_document(assignment_path, "focusAreaCatalog", 0, &YieldClock,).unwrap()
            ["content"]
            .as_str()
            .unwrap()
            .contains("General contracts")
    );
    let prompt = worker_input::read_document(assignment_path, "prompt", 0, &YieldClock).unwrap();
    assert!(prompt["content"].as_str().unwrap().contains("SKILL_ROOT: "));
    assert!(
        prompt["content"]
            .as_str()
            .unwrap()
            .contains("Compare the assigned group against every focus area")
    );
    assert!(
        !prompt["content"]
            .as_str()
            .unwrap()
            .contains("NESTED_TASK_DISPATCH_REQUIRED")
    );
    for owner_directive in [
        "NESTED_TASK_DISPATCH_REQUIRED",
        "write_agent",
        "ss-review-prep-nested",
        "leaf replacement",
    ] {
        assert!(
            !prompt["content"]
                .as_str()
                .unwrap()
                .contains(owner_directive),
            "{owner_directive}"
        );
    }
    let workflow_data =
        worker_input::read_document(assignment_path, "workflowData", 0, &YieldClock).unwrap();
    assert!(
        workflow_data["content"]
            .as_str()
            .unwrap()
            .contains("# Semantic filter decisions")
    );

    let conflicting_attempt = workspace.0.join("conflicting-attempt");
    fs::create_dir_all(&conflicting_attempt).unwrap();
    assert!(
        worker_input::create_assignment(
            &AssignmentOptions {
                shard_manifest_path: None,
                shard_id: None,
                phase: "filter",
                session_state: &workspace.0,
                scope_path: Some(Path::new(manifest["scopePath"].as_str().unwrap())),
                output_directory: &conflicting_attempt,
                skill_root: &skill,
                executable: &workspace.0.join("ss-ai.exe"),
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: Some(&manifest_path),
                group_id: Some("a"),
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: true,
            },
            &YieldClock,
        )
        .is_err()
    );
}

#[test]
fn assignment_binding_rejects_cross_run_and_missing_documents() {
    let source = Workspace::new("assignment-source");
    let source_result = create_filter(&source);
    let target = Workspace::new("assignment-target");
    let target_result = create_filter(&target);
    let target_path = PathBuf::from(target_result["manifestPath"].as_str().unwrap());
    let target_manifest: Value = serde_json::from_slice(&fs::read(&target_path).unwrap()).unwrap();
    let draft = target.write_json(
        "cross-run-decision.json",
        &decision(&target_manifest, "A", "selected"),
    );
    assert!(
        review_filter::record_decision(
            &target_path,
            &draft,
            Some(&assignment(&source, "A")),
            false,
            None,
            &YieldClock,
        )
        .is_err()
    );

    let incomplete = assignment(&target, "A");
    let mut value: Value = serde_json::from_slice(&fs::read(&incomplete).unwrap()).unwrap();
    value["documents"]
        .as_array_mut()
        .unwrap()
        .retain(|document| document["id"] != "overview");
    fs::write(&incomplete, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(
        review_filter::record_decision(
            &target_path,
            &draft,
            Some(&incomplete),
            false,
            None,
            &YieldClock,
        )
        .is_err()
    );

    let invalid_metadata = assignment(&target, "A");
    let mut value: Value = serde_json::from_slice(&fs::read(&invalid_metadata).unwrap()).unwrap();
    let json_path = target.0.join("workflow-data.json");
    fs::write(&json_path, "{}\n").unwrap();
    let document = value["documents"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|document| document["id"] == "workflowData")
        .unwrap();
    let bytes = fs::read(&json_path).unwrap();
    document["path"] = json!(json_path);
    document["sha256"] = json!(bytes_hash(&bytes));
    document["sizeBytes"] = json!(bytes.len());
    document["lineCount"] = json!(2);
    fs::write(&invalid_metadata, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(
        review_filter::record_decision(
            &target_path,
            &draft,
            Some(&invalid_metadata),
            false,
            None,
            &YieldClock,
        )
        .is_err()
    );
    assert!(Path::new(source_result["manifestPath"].as_str().unwrap()).exists());
}

#[test]
fn replacement_rejects_a_missing_existing_decision() {
    let workspace = Workspace::new("replace-missing");
    let result = create_filter(&workspace);
    let manifest_path = PathBuf::from(result["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let draft = workspace.write_json(
        "missing-repair.json",
        &decision(&manifest, "A", "replacement"),
    );
    assert!(
        review_filter::record_decision(&manifest_path, &draft, None, true, Some("A"), &YieldClock,)
            .is_err()
    );
}

#[test]
fn malformed_existing_seal_reports_a_validation_error() {
    let workspace = Workspace::new("malformed-seal");
    let result = create_filter(&workspace);
    let manifest_path = PathBuf::from(result["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let malformed = json!({
        "schemaVersion": 2,
        "focusAreas": [{
            "focusAreaId": "focus-001",
            "fileName": "focus-general.md"
        }],
        "groups": [{
            "groupId": "A",
            "files": manifest["groups"][0]["files"],
            "inspectedFileContents": false
        }]
    });
    fs::write(
        manifest["sealedDecisionsPath"].as_str().unwrap(),
        serde_json::to_vec(&malformed).unwrap(),
    )
    .unwrap();
    assert!(review_filter::validate(&manifest_path, true, &YieldClock).is_err());
}

#[test]
fn bom_focus_area_is_valid_for_review_handoff() {
    let workspace = Workspace::new("bom-focus");
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    let text = "# General contracts\n\n## Chapter\nKeep contracts precise.\n";
    let bytes = [b"\xef\xbb\xbf".as_slice(), text.as_bytes()].concat();
    fs::write(workspace.0.join("focus/focus-general.md"), &bytes).unwrap();
    let file = json!({"path":workspace.0.join("A.rs"),"sizeBytes":1,"change":"modified"});
    let inventory = workspace.write_json("inventory.json", &json!([file]));
    let groups = workspace.write_json("groups.json", &json!([{"groupId":"A","files":[file]}]));
    fs::write(workspace.0.join("scope.md"), "# Scope\n").unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    let created = review_filter::create(
        &CreateOptions {
            session_state: &workspace.0,
            scope_path: &workspace.0.join("scope.md"),
            overview_path: &workspace.0.join("content-overview.md"),
            inventory_path: &inventory,
            file_groups_path: &groups,
            focus_area_directory: &workspace.0.join("focus"),
            repository_root: &workspace.0,
            output_directory: &workspace.0.join("review-filter"),
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &YieldClock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(created["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    drain_queue(Path::new(created["queuePath"].as_str().unwrap()));
    let draft = workspace.write_json("bom-decision.json", &decision(&manifest, "A", "selected"));
    review_filter::record_decision(
        &manifest_path,
        &draft,
        Some(&assignment(&workspace, "A")),
        false,
        None,
        &YieldClock,
    )
    .unwrap();
    review_filter::validate(&manifest_path, true, &YieldClock).unwrap();
    fs::create_dir_all(workspace.0.join("artifacts")).unwrap();
    let work = review_work::create_from_filter(
        &manifest_path,
        &workspace.0.join("artifacts"),
        &workspace.0.join("work"),
        std::num::NonZeroUsize::MIN,
        &YieldClock,
    )
    .unwrap();
    let _: Value =
        serde_json::from_slice(&fs::read(work["manifestPath"].as_str().unwrap()).unwrap()).unwrap();
}

#[test]
fn catalog_keeps_mixed_heading_and_headingless_chapters_aligned() {
    let workspace = Workspace::new("mixed-headings");
    let content = "# Focus category\n\n\
        # Level one\n\n<!-- ss-review scope metadata -->\n<!-- end ss-review scope metadata -->\nOne.\n\n\
        ## Level two\n\n<!-- ss-review scope metadata -->\n<!-- end ss-review scope metadata -->\nTwo.\n\n\
        Setext heading\n==============\n\n<!-- ss-review scope metadata -->\n<!-- end ss-review scope metadata -->\nThree.\n\n\
        ## Internal detail\n\nStill part of three.\n\n\
        <!-- ss-review scope metadata -->\n<!-- end ss-review scope metadata -->\nFour.\n";
    let span = json!({
        "root":"instruction-set-raw",
        "path":"rules.md",
        "startLine":1,
        "endLine":1
    });
    let chapters: Vec<_> = ["one", "two", "three", "four"]
        .into_iter()
        .map(|id| {
            json!({
                "id":id,
                "categoryId":"rules",
                "content":span,
                "sources":[span],
                "applicability":[{
                    "effectiveScope":"Applicable",
                    "declarations":[span],
                    "origins":[],
                    "uncertainties":[]
                }]
            })
        })
        .collect();
    let metadata = json!({
        "schemaVersion":2,
        "contentSha256":format!("{:X}", Sha256::digest(content.as_bytes())),
        "map":{
            "schemaVersion":2,
            "categories":[{"id":"rules","title":"Focus category"}],
            "chapters":chapters
        }
    });
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/focus-rules.md"),
        format!(
            "<!-- ss-review applicability {} -->\n{}",
            STANDARD.encode(serde_json::to_vec(&metadata).unwrap()),
            content
        ),
    )
    .unwrap();
    let file = json!({"path":workspace.0.join("rule.rs"),"sizeBytes":1,"change":"modified"});
    let inventory = workspace.write_json("inventory.json", &json!([file]));
    let groups = workspace.write_json("groups.json", &json!([{"groupId":"rules","files":[file]}]));
    fs::write(workspace.0.join("scope.md"), "# Scope\n").unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    let result = review_filter::create(
        &CreateOptions {
            session_state: &workspace.0,
            scope_path: &workspace.0.join("scope.md"),
            overview_path: &workspace.0.join("content-overview.md"),
            inventory_path: &inventory,
            file_groups_path: &groups,
            focus_area_directory: &workspace.0.join("focus"),
            repository_root: &workspace.0,
            output_directory: &workspace.0.join("review-filter"),
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &YieldClock,
    )
    .unwrap();
    let catalog = fs::read_to_string(result["catalogPath"].as_str().unwrap()).unwrap();
    let level_one = catalog.find("### Chapter: Level one").unwrap();
    let level_two = catalog.find("### Chapter: Level two").unwrap();
    let setext = catalog.find("### Chapter: Setext heading").unwrap();
    let headingless = catalog.find("### Chapter: four").unwrap();
    assert!(level_one < level_two && level_two < setext && setext < headingless);
}

#[test]
fn catalog_does_not_reuse_trailing_subheading_for_headingless_chapter() {
    let workspace = Workspace::new("trailing-subheading");
    let content = "# Focus category\n\n\
        ## Chapter one\n\n\
        <!-- ss-review scope metadata -->\n<!-- end ss-review scope metadata -->\n\
        One.\n\n### Subheading\n\n\n\
        <!-- ss-review scope metadata -->\n<!-- end ss-review scope metadata -->\nTwo.\n";
    let span = json!({
        "root":"instruction-set-raw",
        "path":"rules.md",
        "startLine":1,
        "endLine":1
    });
    let chapters: Vec<_> = ["one", "two"]
        .into_iter()
        .map(|id| {
            json!({
                "id":id,
                "categoryId":"rules",
                "content":span,
                "sources":[span],
                "applicability":[{
                    "effectiveScope":"Applicable",
                    "declarations":[span],
                    "origins":[],
                    "uncertainties":[]
                }]
            })
        })
        .collect();
    let metadata = json!({
        "schemaVersion":2,
        "contentSha256":format!("{:X}", Sha256::digest(content.as_bytes())),
        "map":{
            "schemaVersion":2,
            "categories":[{"id":"rules","title":"Focus category"}],
            "chapters":chapters
        }
    });
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/focus-rules.md"),
        format!(
            "<!-- ss-review applicability {} -->\n{}",
            STANDARD.encode(serde_json::to_vec(&metadata).unwrap()),
            content
        ),
    )
    .unwrap();
    let file = json!({"path":workspace.0.join("rule.rs"),"sizeBytes":1,"change":"modified"});
    let inventory = workspace.write_json("inventory.json", &json!([file]));
    let groups = workspace.write_json("groups.json", &json!([{"groupId":"rules","files":[file]}]));
    fs::write(workspace.0.join("scope.md"), "# Scope\n").unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    let result = review_filter::create(
        &CreateOptions {
            session_state: &workspace.0,
            scope_path: &workspace.0.join("scope.md"),
            overview_path: &workspace.0.join("content-overview.md"),
            inventory_path: &inventory,
            file_groups_path: &groups,
            focus_area_directory: &workspace.0.join("focus"),
            repository_root: &workspace.0,
            output_directory: &workspace.0.join("review-filter"),
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &YieldClock,
    )
    .unwrap();
    let catalog = fs::read_to_string(result["catalogPath"].as_str().unwrap()).unwrap();

    assert!(catalog.contains("### Chapter: Chapter one"));
    assert!(catalog.contains("### Chapter: two"));
    assert!(!catalog.contains("### Chapter: Subheading"));
}

#[test]
fn catalog_does_not_reuse_subheading_between_headingless_chapters() {
    let workspace = Workspace::new("headingless-subheading");
    let content = "# Focus category\n\n\
        <!-- ss-review scope metadata -->\n<!-- end ss-review scope metadata -->\n\
        One.\n\n### Subheading\n\n\n\
        <!-- ss-review scope metadata -->\n<!-- end ss-review scope metadata -->\nTwo.\n";
    let span = json!({
        "root":"instruction-set-raw",
        "path":"rules.md",
        "startLine":1,
        "endLine":1
    });
    let chapters: Vec<_> = ["one", "two"]
        .into_iter()
        .map(|id| {
            json!({
                "id":id,
                "categoryId":"rules",
                "content":span,
                "sources":[span],
                "applicability":[{
                    "effectiveScope":"Applicable",
                    "declarations":[span],
                    "origins":[],
                    "uncertainties":[]
                }]
            })
        })
        .collect();
    let metadata = json!({
        "schemaVersion":2,
        "contentSha256":format!("{:X}", Sha256::digest(content.as_bytes())),
        "map":{
            "schemaVersion":2,
            "categories":[{"id":"rules","title":"Focus category"}],
            "chapters":chapters
        }
    });
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/focus-rules.md"),
        format!(
            "<!-- ss-review applicability {} -->\n{}",
            STANDARD.encode(serde_json::to_vec(&metadata).unwrap()),
            content
        ),
    )
    .unwrap();
    let file = json!({"path":workspace.0.join("rule.rs"),"sizeBytes":1,"change":"modified"});
    let inventory = workspace.write_json("inventory.json", &json!([file]));
    let groups = workspace.write_json("groups.json", &json!([{"groupId":"rules","files":[file]}]));
    fs::write(workspace.0.join("scope.md"), "# Scope\n").unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    let result = review_filter::create(
        &CreateOptions {
            session_state: &workspace.0,
            scope_path: &workspace.0.join("scope.md"),
            overview_path: &workspace.0.join("content-overview.md"),
            inventory_path: &inventory,
            file_groups_path: &groups,
            focus_area_directory: &workspace.0.join("focus"),
            repository_root: &workspace.0,
            output_directory: &workspace.0.join("review-filter"),
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &YieldClock,
    )
    .unwrap();
    let catalog = fs::read_to_string(result["catalogPath"].as_str().unwrap()).unwrap();

    assert!(catalog.contains("### Chapter: one"));
    assert!(catalog.contains("### Chapter: two"));
    assert!(!catalog.contains("### Chapter: Subheading"));
}

#[test]
fn filter_creation_rejects_oversized_groups_before_publication() {
    let workspace = Workspace::new("oversized");
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(workspace.0.join("focus/area.md"), "# Focus\n").unwrap();
    fs::write(workspace.0.join("scope.md"), "# Scope\n").unwrap();
    fs::write(workspace.0.join("content-overview.md"), "# Overview\n").unwrap();
    for files in [
        json!([
            {"path":workspace.0.join("large.rs"),"sizeBytes":100000,"change":"modified"},
            {"path":workspace.0.join("small.rs"),"sizeBytes":1,"change":"modified"}
        ]),
        Value::Array(
            (0..21)
                .map(|index| {
                    json!({"path":workspace.0.join(format!("file-{index}.rs")),"sizeBytes":1,"change":"modified"})
                })
                .collect(),
        ),
    ] {
        let inventory = workspace.write_json("inventory.json", &files);
        let groups = workspace.write_json(
            "groups.json",
            &json!([{"groupId":"oversized","files":files}]),
        );
        assert!(
            review_filter::create(
                &CreateOptions {
                    session_state: &workspace.0,
                    scope_path: &workspace.0.join("scope.md"),
                    overview_path: &workspace.0.join("content-overview.md"),
                    inventory_path: &inventory,
                    file_groups_path: &groups,
                    focus_area_directory: &workspace.0.join("focus"),
                    repository_root: &workspace.0,
                    output_directory: &workspace.0.join("review-filter"),
                    include_pre_existing: false,
                    repository_instructions: false,
                    preparation: None,
                    context_path: None,
                },
                &YieldClock,
            )
            .is_err()
        );
        assert!(!workspace.0.join("review-filter").exists());
    }
}

#[test]
fn prepares_filter_groups_and_replaces_the_claim_without_redequeue() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("prepare-filter-groups");
    let created = create_filter(&workspace);
    let manifest_path = PathBuf::from(created["manifestPath"].as_str().unwrap());
    let attempts = workspace.0.join("filter-attempts");
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let queue_path = PathBuf::from(created["queuePath"].as_str().unwrap());
    let original_queue = fs::read(&queue_path).unwrap();
    let source_path = workspace.0.join("review-source.json");
    let source = fs::read(&source_path).unwrap();
    fs::remove_file(&source_path).unwrap();
    assert!(
        worker_input::prepare_next_filter_groups(
            &worker_input::PrepareNextFilterGroupsOptions {
                filter_manifest_path: &manifest_path,
                session_state: &workspace.0,
                output_directory: &attempts,
                skill_root: &skill,
                executable: &workspace.0.join("ss-ai"),
                count: NonZeroUsize::new(1).unwrap(),
                context_path: None,
                max_bytes: 64 * 1024,
                expected_commit: None,
                expected_generation: Some(1),
            },
            &YieldClock,
        )
        .is_err()
    );
    assert_eq!(fs::read(&queue_path).unwrap(), original_queue);
    assert!(!attempts.exists());
    fs::write(source_path, source).unwrap();
    assert!(
        worker_input::prepare_next_filter_groups(
            &worker_input::PrepareNextFilterGroupsOptions {
                filter_manifest_path: &manifest_path,
                session_state: &workspace.0,
                output_directory: &attempts,
                skill_root: &skill,
                executable: &workspace.0.join("ss-ai"),
                count: NonZeroUsize::new(1).unwrap(),
                context_path: None,
                max_bytes: 64 * 1024,
                expected_commit: None,
                expected_generation: Some(2),
            },
            &YieldClock,
        )
        .is_err()
    );
    assert_eq!(fs::read(&queue_path).unwrap(), original_queue);
    assert!(!attempts.exists());
    let mut mismatched_queue: Value = serde_json::from_slice(&original_queue).unwrap();
    mismatched_queue["items"][0]["decisionPath"] = json!(
        workspace
            .0
            .join("review-filter/decisions/wrong-decision.json")
            .to_string_lossy()
    );
    fs::write(&queue_path, serde_json::to_vec(&mismatched_queue).unwrap()).unwrap();
    assert!(
        worker_input::prepare_next_filter_groups(
            &worker_input::PrepareNextFilterGroupsOptions {
                filter_manifest_path: &manifest_path,
                session_state: &workspace.0,
                output_directory: &attempts,
                skill_root: &skill,
                executable: &workspace.0.join("ss-ai"),
                count: NonZeroUsize::new(1).unwrap(),
                context_path: None,
                max_bytes: 64 * 1024,
                expected_commit: None,
                expected_generation: Some(1),
            },
            &YieldClock,
        )
        .is_err()
    );
    assert_eq!(
        fs::read(&queue_path).unwrap(),
        serde_json::to_vec(&mismatched_queue).unwrap()
    );
    assert!(!attempts.exists());
    fs::write(&queue_path, &original_queue).unwrap();

    let result = worker_input::prepare_next_filter_groups(
        &worker_input::PrepareNextFilterGroupsOptions {
            filter_manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &workspace.0.join("ss-ai"),
            count: NonZeroUsize::new(1).unwrap(),
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: Some(1),
        },
        &YieldClock,
    )
    .unwrap();
    assert_eq!(result["source"]["generation"], 1);
    assert_eq!(result["claimedCount"], 1);
    assert_eq!(result["remainingCount"], 1);
    assert!(result["claimBatchId"].as_str().is_some());
    assert!(result["receiptSha256"].as_str().is_some());
    assert_prepared_filter_files_exist(&result);
    assert!(
        !result["items"][0]["dispatchPrompt"]
            .as_str()
            .unwrap()
            .contains("NESTED_TASK_DISPATCH_REQUIRED")
    );
    let queue: Value = serde_json::from_slice(&fs::read(&queue_path).unwrap()).unwrap();
    assert_eq!(queue["schemaVersion"], 2);
    assert_eq!(queue["claimed"][0]["attemptName"], "A-attempt-001");
    _ = dispatch_ledger::resolve(
        DispatchPool::FilterGroups,
        &manifest_path,
        "A-attempt-001",
        dispatch_ledger::DispatchState::Failed,
        None,
        &YieldClock,
    )
    .unwrap();

    let replacement = attempts.join("A-attempt-002");
    fs::create_dir_all(&replacement).unwrap();
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    worker_input::create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "filter",
            session_state: &workspace.0,
            scope_path: Some(Path::new(manifest["scopePath"].as_str().unwrap())),
            output_directory: &replacement,
            skill_root: &skill,
            executable: &workspace.0.join("ss-ai"),
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: Some(&manifest_path),
            group_id: Some("A"),
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: true,
            include_pre_existing: true,
        },
        &YieldClock,
    )
    .unwrap();
    let queue: Value = serde_json::from_slice(&fs::read(&queue_path).unwrap()).unwrap();
    assert_eq!(queue["claimed"].as_array().unwrap().len(), 1);
    assert_eq!(queue["claimed"][0]["attemptName"], "A-attempt-002");
    let validation =
        dispatch_ledger::validate(DispatchPool::FilterGroups, &manifest_path, &YieldClock).unwrap();
    assert_eq!(validation["occupiedSlots"], 1);
    assert_eq!(validation["unboundCount"], 1);

    fs::write(manifest["sealedDecisionsPath"].as_str().unwrap(), b"{}\n").unwrap();
    assert!(
        worker_input::prepare_next_filter_groups(
            &worker_input::PrepareNextFilterGroupsOptions {
                filter_manifest_path: &manifest_path,
                session_state: &workspace.0,
                output_directory: &workspace.0.join("sealed-attempts"),
                skill_root: &skill,
                executable: &workspace.0.join("ss-ai"),
                count: NonZeroUsize::MIN,
                context_path: None,
                max_bytes: 16 * 1024,
                expected_commit: None,
                expected_generation: None,
            },
            &YieldClock,
        )
        .is_err()
    );
    assert_direct_filter_assignment_rejected_after_seal(
        &workspace,
        &manifest,
        &manifest_path,
        &skill,
    );
}

fn assert_prepared_filter_files_exist(result: &Value) {
    let attempt_directory = Path::new(result["items"][0]["attemptDirectory"].as_str().unwrap());
    assert!(attempt_directory.is_dir());
    assert!(attempt_directory.join("assignment.json").is_file());
    assert!(attempt_directory.join("prompt.md").is_file());
    assert!(attempt_directory.join("workflow-data.md").is_file());
}

fn assert_direct_filter_assignment_rejected_after_seal(
    workspace: &Workspace,
    manifest: &Value,
    manifest_path: &Path,
    skill: &Path,
) {
    assert!(
        worker_input::create_assignment(
            &AssignmentOptions {
                shard_manifest_path: None,
                shard_id: None,
                phase: "filter",
                session_state: &workspace.0,
                scope_path: Some(Path::new(manifest["scopePath"].as_str().unwrap())),
                output_directory: &workspace.0.join("sealed-direct-attempt"),
                skill_root: skill,
                executable: &workspace.0.join("ss-ai"),
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: Some(manifest_path),
                group_id: Some("A"),
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: true,
                include_pre_existing: true,
            },
            &YieldClock,
        )
        .is_err()
    );
}
