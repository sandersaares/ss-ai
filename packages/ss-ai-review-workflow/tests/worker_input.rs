//! Exercises worker assignment publication and bounded shared reads.
#![allow(
    clippy::indexing_slicing,
    clippy::assertions_on_result_states,
    reason = "The fixtures use fixed record shapes and assert failures"
)]

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_context::{bytes_hash, read_diagnostics};
use ss_ai_review_workflow::focus_area_generation;
use ss_ai_review_workflow::instruction_sources::{
    InstructionSourceOptions, RepositoryInstructionSources, snapshot_instruction_sources,
};
use ss_ai_review_workflow::review_test_support;
use ss_ai_review_workflow::worker_input::{
    AssignmentOptions, OUTPUT_LIMIT, PrepareNextReviewersOptions, create_assignment,
    prepare_next_reviewers, read_document, read_documents,
};
use ss_ai_runtime::{Clock, FileTransaction, LockMode, ResourceLock, classification, fail};
use tempfile::{Builder, TempDir};

/// Keeps each test's files in an OS-managed temporary directory outside the checkout.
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
        let directory = Builder::new()
            .prefix(&format!("ss-ai-worker-input-{name}-"))
            .tempdir()
            .unwrap();
        Self(directory.path().to_owned(), directory)
    }

    fn put(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        path
    }
}

/// Allows contention retries without real-time sleeps.
struct TestClock;

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        panic!("Worker input must not use the wall clock")
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        thread::yield_now();
        Ok(())
    }
}

/// Supplies deterministic claim timestamps for batch preparation tests.
struct BatchClock;

impl Clock for BatchClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        thread::yield_now();
        Ok(())
    }
}

/// Reports contention and completion through the same ordered channel.
enum ReadEvent {
    Waiting(&'static str),
    Complete(
        &'static str,
        Result<Value, (ss_ai_runtime::ErrorKind, String)>,
    ),
}

/// Stops each concurrent reader at its first observed lock conflict.
struct ContendedClock {
    id: &'static str,
    events: Sender<ReadEvent>,
    release: Receiver<()>,
    reported: Cell<bool>,
}

impl Clock for ContendedClock {
    fn now(&self) -> Timestamp {
        panic!("Worker input must not use the wall clock")
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        if self.reported.replace(true) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Contention,
                "Unexpected repeated lock contention",
            ));
        }
        self.events
            .send(ReadEvent::Waiting(self.id))
            .map_err(|error| fail(ss_ai_runtime::ErrorKind::Io, error.to_string()))?;
        self.release
            .recv()
            .map_err(|error| fail(ss_ai_runtime::ErrorKind::Io, error.to_string()))?;
        Ok(())
    }
}

/// Uses the actual skill tree while keeping every output in the test workspace.
fn test_executable(workspace: &Workspace) -> PathBuf {
    workspace.0.join("cargo O'Brien").join("ss-ai")
}

/// Creates the confirmed-miss preparation needed by an initial focus-area owner.
fn focus_preparation(workspace: &Workspace, confirm_miss: bool) -> String {
    let source = workspace.0.join("instruction-set-source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    {
        let _operation = ResourceLock::open(
            &workspace.0.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &TestClock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(&workspace.0, &TestClock).unwrap();
        focus_area_generation::invalidate_snapshot_locked(&workspace.0, &TestClock).unwrap();
        let external = source.join("external/example").is_dir().then(|| {
            ss_ai_review_workflow::instruction_sources::InstructionSourceRoot {
                path: workspace.0.join("instructions").display().to_string(),
                prefix: "external/example".to_owned(),
                file_count: 1,
            }
        });
        let repository = source.join("review-repository/example").is_dir().then(|| {
            ss_ai_review_workflow::instruction_sources::InstructionSourceRoot {
                path: workspace.0.join("repository").display().to_string(),
                prefix: "review-repository/example".to_owned(),
                file_count: 1,
            }
        });
        let snapshot = focus_area_generation::bind_snapshot_locked(
            &workspace.0,
            external.as_slice(),
            repository.as_ref(),
            &TestClock,
            |identity| {
                Ok(serde_json::to_vec(&json!({
                    "schemaVersion": 1,
                    "sourceDirectory": source,
                    "roots": external.as_slice(),
                    "externalFileCount": external.as_ref().map_or(0, |root| root.file_count),
                    "skillFileCount": 0,
                    "repositoryRoot": repository,
                    "repositoryFileCount": repository.as_ref().map_or(0, |root| root.file_count),
                    "userInstructionsOnly": false,
                    "snapshotIdentity": identity
                }))?)
            },
        )
        .unwrap();
        assert!(!snapshot.is_empty());
        let identity =
            focus_area_generation::bind_restore_locked(&workspace.0, &source, None, &TestClock)
                .unwrap();
        if confirm_miss {
            focus_area_generation::record_confirmed_miss_locked(
                &workspace.0,
                &identity,
                &TestClock,
            )
            .unwrap();
        }
        identity
    }
}

/// Starts one active generation for continuation replacement tests.
fn active_focus_generation(workspace: &Workspace) -> (String, focus_area_generation::Generation) {
    let identity = focus_preparation(workspace, true);
    let generation = focus_area_generation::begin(&workspace.0, &identity, &TestClock).unwrap();
    (identity, generation)
}

/// Uses the actual skill tree while keeping every output in the test workspace.
fn create(workspace: &Workspace, phase: &str, scope: &Path) -> Value {
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(workspace);
    create_assignment(
        &AssignmentOptions {
            phase,
            session_state: &workspace.0,
            scope_path: Some(scope),
            output_directory: &workspace.0.join("attempt O'Brien"),
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,

            filter_manifest_path: None,

            group_id: None,

            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap()
}

/// Exhausts pages with an operation bound and checks encoded output size.
fn collect(path: &Path, id: &str) -> String {
    let mut result = String::new();
    let mut offset = 0;
    for _ in 0..100 {
        let page = read_document(path, id, offset, &TestClock).unwrap();
        let output = format!("{}\n", serde_json::to_string(&page).unwrap());
        assert!(output.len() <= OUTPUT_LIMIT);
        assert_eq!(page["contentOffset"], offset);
        result.push_str(page["content"].as_str().unwrap());
        if page["complete"] == true {
            assert!(page["nextOffset"].is_null());
            return result;
        }
        let next = usize::try_from(page["nextOffset"].as_u64().unwrap()).unwrap();
        assert!(next > offset);
        offset = next;
    }
    panic!("Document exceeded bounded fixture page count")
}

#[test]
fn exact_unicode_pages_and_native_dispatch() {
    let workspace = Workspace::new("unicode");
    let expected = format!(
        "{}{}{}",
        "quoted \"\\\n🙂".repeat(2200),
        "x".repeat(25000),
        "😀"
    );
    let scope = workspace.put("scope.md", &expected);
    let result = create(&workspace, "fileGroups", &scope);
    let assignment_path = Path::new(result["assignmentPath"].as_str().unwrap());
    let dispatch = result["dispatchPrompt"].as_str().unwrap();
    let executable = test_executable(&workspace);
    let executable_text = executable.to_str().unwrap();
    let path = assignment_path.to_str().unwrap();
    let powershell_reader = format!(
        "PowerShell: & '{}' workflow worker-document --assignment-path '{}' --all",
        executable_text.replace('\'', "''"),
        path.replace('\'', "''")
    );
    let bash_reader = format!(
        "Bash: '{}' workflow worker-document --assignment-path '{}' --all",
        executable_text.replace('\'', "'\\''"),
        path.replace('\'', "'\\''")
    );
    assert!(dispatch.lines().any(|line| line == powershell_reader));
    assert!(dispatch.lines().any(|line| line == bash_reader));
    assert!(dispatch.contains(
        "invoke the resolved ss-ai executable with `read-spill --path <descriptor.path> --offset <offset>`"
    ));
    assert!(dispatch.lines().any(|line| line == "Read ordinary files with view (use view_range for large files), grep, or glob. Write JSON with whichever native file-writing tool is available (create or apply_patch using *** Add File) and pass --*-path arguments; never use shell file I/O or inline JSON escaping."));
    assert!(!dispatch.contains("#Requires -Version 7.6"));
    assert!(!dispatch.contains("Set-StrictMode"));
    assert!(dispatch.contains("16384 bytes (16 KiB)"));
    assert!(dispatch.contains("delivery\":\"file"));
    assert!(
        dispatch.find("Apply this recovery policy").unwrap()
            < dispatch.find("workflow worker-document").unwrap()
    );
    assert!(
        dispatch.find("smaller --max-bytes").unwrap()
            > dispatch.find("workflow worker-document").unwrap()
    );
    assert_eq!(collect(assignment_path, "scope"), expected);
    let data = collect(assignment_path, "workflowData");
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let expected_data = format!(
        "{}\n\n{}",
        fs::read_to_string(skill.join("workflow-data.md")).unwrap(),
        fs::read_to_string(skill.join("data-guides/file-groups.md")).unwrap()
    )
    .replace("\r\n", "\n");
    assert_eq!(data, expected_data);
    let prompt = collect(assignment_path, "prompt");
    assert!(prompt.contains("Review orchestration, publication, and human decision gates"));
    assert!(prompt.contains("Internal nested work uses the runtime task tool only"));
    assert!(prompt.contains("Never call create_session"));
    assert!(!prompt.contains("NESTED_TASK_DISPATCH_REQUIRED"));
    assert!(prompt.contains(&format!("SS_AI_EXECUTABLE: {executable_text}")));
    assert!(!prompt.contains("{{SKILL_ROOT}}"));
}

#[test]
fn writeup_assignment_quotes_shell_paths_and_binds_context() {
    let workspace = Workspace::new("writeup quoting O'Brien");
    let scope = workspace.put("scope.md", "Review this change.");
    let focus = workspace.put("focus.md", "Check behavior.");
    let inventory = workspace.put(
        "inventory.json",
        serde_json::to_vec(&json!([{
            "path": workspace.0.join("source.rs"),
            "sizeBytes": 1,
            "change": "modified"
        }]))
        .unwrap(),
    );
    let groups = workspace.put(
        "groups.json",
        serde_json::to_vec(&json!([{
            "groupId": "group-001",
            "files": [{
                "path": workspace.0.join("source.rs"),
                "sizeBytes": 1,
                "change": "modified"
            }]
        }]))
        .unwrap(),
    );
    let queue = workspace.0.join("review queue O'Brien.json");
    ss_ai_review_workflow::review_work::initialize_queue(
        &inventory, &groups, &queue, false, &TestClock,
    )
    .unwrap();
    let artifact = workspace.put(
        "finding artifact O'Brien.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 3,
            "kind": "reviewer",
            "reviewerId": "reviewer-001",
            "focusArea": focus,
            "findings": [],
            "writeupReceipts": []
        }))
        .unwrap(),
    );
    let mut queue_value: Value = serde_json::from_slice(&fs::read(&queue).unwrap()).unwrap();
    queue_value["detectionStatus"] = json!("complete");
    queue_value["items"] = json!([]);
    queue_value["completedGroupIds"] = json!(["group-001"]);
    queue_value["batchReceipts"] = json!([{
        "groupId": "group-001",
        "sha256": "00".repeat(32),
        "artifactPath": artifact,
        "findingIds": [],
        "writeupIds": ["writeup-001"]
    }]);
    queue_value["pendingWriteups"] = json!([{
        "writeupId": "writeup-001",
        "groupId": "group-001",
        "assessment": "The pending assessment.",
        "status": "pending",
        "findingId": null
    }]);
    fs::write(&queue, serde_json::to_vec(&queue_value).unwrap()).unwrap();
    let filter_decisions = workspace.put(
        "filter decisions.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "focusAreas": [{
                "focusAreaId": "focus-001",
                "fileName": "focus.md"
            }],
            "groups": [{
                "groupId": "group-001",
                "files": [{
                    "path": workspace.0.join("source.rs"),
                    "sizeBytes": 1,
                    "change": "modified"
                }],
                "inspectedFileContents": false,
                "decisions": [{
                    "focusAreaId": "focus-001",
                    "relevant": true,
                    "reason": "Selected."
                }]
            }]
        }))
        .unwrap(),
    );
    let overview = workspace.put("content overview.md", "Review overview.");
    let manifest = workspace.put(
        "manifest O'Brien.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "inventoryPath": inventory,
            "fileGroupsPath": groups,
            "focusAreaQueuePath": workspace.0.join("focus queue.json"),
            "filterManifestPath": workspace.0.join("filter manifest.json"),
            "filterDecisionsPath": filter_decisions,
            "scopePath": scope,
            "overviewPath": overview,
            "includePreExisting": false,
            "repositoryInstructions": false,
            "repositoryRoot": workspace.0,
            "reviewers": [{
                "reviewerId": "reviewer-001",
                "focusAreaId": "focus-001",
                "focusArea": focus,
                "shardIndex": 1,
                "shardCount": 1,
                "assignedGroupIds": ["group-001"],
                "fileGroupQueuePath": queue,
                "dispatch": "review",
                "artifactPath": artifact
            }]
        }))
        .unwrap(),
    );
    let context = workspace.put(
        "PR context O'Brien.json",
        include_bytes!("../../../tests/fixtures/ss-review-query-capture.json"),
    );
    let executable = workspace.0.join("bin O'Brien").join("ss-ai");
    let result = create_assignment(
        &AssignmentOptions {
            phase: "writeup",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("writeup output O'Brien"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &executable,
            manifest_path: Some(&manifest),
            reviewer_id: Some("reviewer-001"),
            writeup_id: Some("writeup-001"),
            filter_manifest_path: None,
            group_id: None,
            context_path: Some(&context),
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();
    let prompt = collect(
        Path::new(result["assignmentPath"].as_str().unwrap()),
        "prompt",
    );
    let powershell_executable = executable.to_string_lossy().replace('\'', "''");
    let bash_executable = executable.to_string_lossy().replace('\'', "'\\''");
    let powershell_context = context.to_string_lossy().replace('\'', "''");
    let bash_context = context.to_string_lossy().replace('\'', "'\\''");

    assert!(prompt.contains(&format!(
        "PowerShell: & '{powershell_executable}' workflow get-pending-writeup"
    )));
    assert!(prompt.contains(&format!(
        "Bash: '{bash_executable}' workflow get-pending-writeup"
    )));
    assert!(prompt.contains(&format!(
        "PowerShell: & '{powershell_executable}' workflow add-finding"
    )));
    assert!(prompt.contains(&format!("Bash: '{bash_executable}' workflow add-finding")));
    assert!(prompt.contains(&format!("--context-path '{powershell_context}'")));
    assert!(prompt.contains(&format!("--context-path '{bash_context}'")));
}

#[test]
#[expect(
    clippy::cognitive_complexity,
    reason = "The matrix test compares every phase against the same assignment contract"
)]
fn each_phase_registers_only_its_required_workflow_guidance() {
    let workspace = Workspace::new("phase-guidance");
    let scope = workspace.put("scope.md", "Review the assigned scope.");
    workspace.put("references.md", "references");
    workspace.put("content-overview.md", "overview");
    let focus = workspace.put("focus.md", "focus guidance");
    let queue = workspace.put("queue.json", "prepared queue");
    let artifact = workspace.put("artifact.json", "prepared findings");
    let files = json!([
        {
            "path": workspace.0.join("source.rs"),
            "sizeBytes": 1,
            "change": "modified"
        },
        {
            "path": workspace.0.join("other.rs"),
            "sizeBytes": 1,
            "change": "modified"
        }
    ]);
    workspace.put("inventory.json", serde_json::to_vec(&files).unwrap());
    workspace.put(
        "groups.json",
        serde_json::to_vec(&json!([
            {"groupId":"group-001","files":[files[0]]},
            {"groupId":"group-002","files":[files[1]]}
        ]))
        .unwrap(),
    );
    let filter_decisions = json!({
        "schemaVersion": 2,
        "focusAreas": [{
            "focusAreaId": "focus-001",
            "fileName": "focus.md"
        }],
        "groups": [
            {"groupId":"group-001","files":[files[0]],"inspectedFileContents":false,
             "decisions":[{"focusAreaId":"focus-001","relevant":true,"reason":"Selected."}]},
            {"groupId":"group-002","files":[files[1]],"inspectedFileContents":false,
             "decisions":[{"focusAreaId":"focus-001","relevant":true,"reason":"Selected."}]}
        ]
    });
    let filter_path = workspace.put(
        "filter-decisions.json",
        serde_json::to_vec(&filter_decisions).unwrap(),
    );
    let manifest = json!({
        "schemaVersion": 4,
        "inventoryPath": workspace.0.join("inventory.json"),
        "fileGroupsPath": workspace.0.join("groups.json"),
        "focusAreaQueuePath": workspace.0.join("focus-queue.json"),
        "filterManifestPath": workspace.0.join("filter-manifest.json"),
        "filterDecisionsPath": filter_path,
        "scopePath": scope,
        "overviewPath": workspace.0.join("content-overview.md"),
        "includePreExisting": false,
        "repositoryInstructions": false,
        "repositoryRoot": workspace.0,
        "reviewers": [{
            "reviewerId": "focus-001", "focusAreaId": "focus-001",
            "focusArea": focus, "shardIndex": 1, "shardCount": 1,
            "assignedGroupIds": ["group-001", "group-002"],
            "fileGroupQueuePath": queue, "dispatch": "review", "artifactPath": artifact
        }]
    });
    let manifest = workspace.put("manifest.json", serde_json::to_vec(&manifest).unwrap());
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let common = fs::read_to_string(skill.join("workflow-data.md")).unwrap();
    let guides = [
        "data-guides/file-groups.md",
        "data-guides/focus-areas.md",
        "data-guides/review-coverage.md",
    ];
    let source = workspace.0.join("instruction-set-source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    {
        let _operation = ResourceLock::open(
            &workspace.0.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &TestClock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(&workspace.0, &TestClock).unwrap();
        focus_area_generation::invalidate_snapshot_locked(&workspace.0, &TestClock).unwrap();
        focus_area_generation::bind_snapshot_locked(
            &workspace.0,
            &[],
            None,
            &TestClock,
            |identity| {
                Ok(serde_json::to_vec(&json!({
                    "schemaVersion": 1,
                    "sourceDirectory": source,
                    "roots": [],
                    "externalFileCount": 0,
                    "skillFileCount": 0,
                    "repositoryFileCount": 0,
                    "userInstructionsOnly": true,
                    "snapshotIdentity": identity
                }))?)
            },
        )
        .unwrap();
        let identity =
            focus_area_generation::bind_restore_locked(&workspace.0, &source, None, &TestClock)
                .unwrap();
        focus_area_generation::record_confirmed_miss_locked(&workspace.0, &identity, &TestClock)
            .unwrap();
    }

    for (phase, guide, expected_ids) in [
        ("references", None, &["prompt", "scope"][..]),
        ("overview", None, &["prompt", "scope", "references"][..]),
        (
            "fileGroups",
            Some(guides[0]),
            &["prompt", "scope", "workflowData"][..],
        ),
        (
            "focusAreas",
            Some(guides[1]),
            &["prompt", "scope", "workflowData"][..],
        ),
        (
            "review",
            Some(guides[2]),
            &[
                "prompt",
                "scope",
                "workflowData",
                "references",
                "focusArea",
                "overview",
            ][..],
        ),
    ] {
        let is_review = phase == "review";
        let executable = test_executable(&workspace);
        let result = create_assignment(
            &AssignmentOptions {
                phase,
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &workspace.0.join(format!("attempt-{phase}")),
                skill_root: &skill,
                executable: &executable,
                manifest_path: is_review.then_some(manifest.as_path()),
                reviewer_id: is_review.then_some("focus-001"),
                writeup_id: None,

                filter_manifest_path: None,

                group_id: None,

                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &TestClock,
        )
        .unwrap();
        let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
        let record: Value = serde_json::from_slice(&fs::read(assignment).unwrap()).unwrap();
        let dispatch = result["dispatchPrompt"].as_str().unwrap();
        if phase != "review" {
            assert!(
                dispatch.contains("Never use create_session, app project/chat sessions"),
                "{phase}"
            );
        } else {
            assert!(dispatch.contains("Recovery before first read"));
            assert!(dispatch.contains("Never spawn subagents or create app sessions"));
        }
        assert_eq!(
            dispatch.contains("NESTED_TASK_DISPATCH_REQUIRED"),
            phase == "focusAreas",
            "{phase}"
        );
        let ids: BTreeSet<_> = record["documents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|document| document["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected_ids.iter().copied().collect(), "{phase}");
        if let Some(guide) = guide {
            let selected = fs::read_to_string(skill.join(guide)).unwrap();
            let expected = format!("{common}\n\n{selected}").replace("\r\n", "\n");
            let data = collect(assignment, "workflowData");
            assert_eq!(data, expected, "{phase}");
            for other in guides.into_iter().filter(|other| *other != guide) {
                let irrelevant = fs::read_to_string(skill.join(other))
                    .unwrap()
                    .replace("\r\n", "\n");
                assert!(!data.contains(&irrelevant), "{phase} included {other}");
            }
        } else {
            assert!(read_document(assignment, "workflowData", 0, &TestClock).is_err());
        }
        let prompt = collect(assignment, "prompt");
        assert!(
            prompt.contains("Internal nested work uses the runtime task tool only"),
            "{phase}"
        );
        assert_eq!(
            prompt.contains("If the task tool or any required spawn setting is unavailable"),
            phase == "focusAreas",
            "{phase}"
        );
        if phase == "review" {
            assert!(prompt.contains("Do not create an app project/chat session"));
            assert!(!prompt.contains("finding-writeup.md"));
            assert!(!prompt.contains("NESTED_TASK_DISPATCH_REQUIRED"));
        }
        if phase == "focusAreas" {
            assert!(prompt.contains("Do not create an app project/chat session"));
            assert!(prompt.contains("NESTED_TASK_DISPATCH_REQUIRED"));
            assert!(prompt.contains("write_agent"));
            assert!(prompt.contains("ss-review-prep-nested"));
            assert!(prompt.replace('\n', " ").contains("leaf replacement"));
            assert!(dispatch.contains("write_agent"));
            assert!(dispatch.contains("ss-review-prep-nested"));
        } else if matches!(phase, "references" | "fileGroups" | "overview") {
            for owner_directive in [
                "NESTED_TASK_DISPATCH_REQUIRED",
                "write_agent",
                "ss-review-prep-nested",
                "replacement leaf",
            ] {
                assert!(
                    !prompt.contains(owner_directive),
                    "{phase}: {owner_directive}"
                );
                assert!(
                    !dispatch.contains(owner_directive),
                    "{phase}: {owner_directive}"
                );
            }
        }
    }
}

#[test]
fn review_dispatch_normalizes_crlf_in_recovery_policy() {
    let workspace = Workspace::new("crlf-recovery");
    let scope = workspace.put("scope.md", "Review the assigned scope.");
    workspace.put("references.md", "references");
    workspace.put("content-overview.md", "overview");
    let focus = workspace.put("focus.md", "focus guidance");
    let queue = workspace.put("queue.json", "prepared queue");
    let artifact = workspace.put("artifact.json", "prepared findings");
    let files = json!([
        {
            "path": workspace.0.join("source.rs"),
            "sizeBytes": 1,
            "change": "modified"
        }
    ]);
    workspace.put("inventory.json", serde_json::to_vec(&files).unwrap());
    workspace.put(
        "groups.json",
        serde_json::to_vec(&json!([
            {"groupId":"group-001","files":[files[0]]}
        ]))
        .unwrap(),
    );
    let filter = json!({
        "schemaVersion":2,
        "focusAreas":[{"focusAreaId":"focus-001","fileName":"focus.md"}],
        "groups":[{"groupId":"group-001","files":[files[0]],"inspectedFileContents":false,
            "decisions":[{"focusAreaId":"focus-001","relevant":true,"reason":"Selected."}]}]
    });
    let filter_path = workspace.put(
        "filter-decisions.json",
        serde_json::to_vec(&filter).unwrap(),
    );
    let _manifest = workspace.put(
        "manifest.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "inventoryPath": workspace.0.join("inventory.json"),
            "fileGroupsPath": workspace.0.join("groups.json"),
            "focusAreaQueuePath": workspace.0.join("focus-queue.json"),
            "filterManifestPath": workspace.0.join("filter-manifest.json"),
            "filterDecisionsPath": filter_path,
            "scopePath": scope,
            "overviewPath": workspace.0.join("content-overview.md"),
            "includePreExisting": false,
            "repositoryInstructions": false,
            "repositoryRoot": workspace.0,
            "reviewers": [{
                "reviewerId": "focus-001",
                "focusAreaId": "focus-001",
                "shardIndex": 1,
                "shardCount": 1,
                "assignedGroupIds": ["group-001"],
                "focusArea": focus,
                "fileGroupQueuePath": queue,
                "dispatch": "review",
                "artifactPath": artifact
            }]
        }))
        .unwrap(),
    );
    let skill = workspace.0.join("skill");
    let skill_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    fs::create_dir_all(skill.join("data-guides")).unwrap();
    fs::copy(
        skill_source.join("prepare-references.md"),
        skill.join("prepare-references.md"),
    )
    .unwrap();
    fs::write(
        skill.join("error-recovery.md"),
        "Retain first recovery paragraph.\r\n\r\n\
         A corrected local read may be retried.\r\n\r\n\
         Retain final recovery paragraph.\r\n",
    )
    .unwrap();
    let executable = test_executable(&workspace);
    let result = create_assignment(
        &AssignmentOptions {
            phase: "references",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("attempt-crlf"),
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,

            filter_manifest_path: None,

            group_id: None,

            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();
    let dispatch = result["dispatchPrompt"].as_str().unwrap();

    assert!(dispatch.contains("Apply this recovery policy"));
    assert!(dispatch.contains("Retain first recovery paragraph."));
    assert!(dispatch.contains("A corrected local read may be retried."));
    assert!(
        dispatch.find("Apply this recovery policy").unwrap()
            < dispatch.find("worker-document").unwrap()
    );
}

#[test]
fn review_assignment_uses_sealed_snapshot_overview() {
    let workspace = Workspace::new("sealed-overview");
    let scope = workspace.put("scope.md", "Review the assigned scope.");
    workspace.put("references.md", "references");
    let mutable_overview = workspace.put("content-overview.md", "mutable overview");
    let sealed_overview = workspace.put("sealed-overview.md", "sealed overview");
    let focus = workspace.put("focus.md", "focus guidance");
    let queue = workspace.put("queue.json", "prepared queue");
    let artifact = workspace.put("artifact.json", "prepared findings");
    let files = json!([{
        "path": workspace.0.join("source.rs"),
        "sizeBytes": 1,
        "change": "modified"
    }]);
    let inventory = workspace.put("inventory.json", serde_json::to_vec(&files).unwrap());
    let groups = workspace.put(
        "groups.json",
        serde_json::to_vec(&json!([{
            "groupId": "group-001",
            "files": [files[0]]
        }]))
        .unwrap(),
    );
    let filter = json!({
        "schemaVersion": 2,
        "focusAreas": [{
            "focusAreaId": "focus-001",
            "fileName": "focus.md"
        }],
        "groups": [{
            "groupId": "group-001",
            "files": [files[0]],
            "inspectedFileContents": false,
            "decisions": [{
                "focusAreaId": "focus-001",
                "relevant": true,
                "reason": "Selected."
            }]
        }]
    });
    let filter_path = workspace.put(
        "filter-decisions.json",
        serde_json::to_vec(&filter).unwrap(),
    );
    let manifest = workspace.put(
        "manifest.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "inventoryPath": inventory,
            "fileGroupsPath": groups,
            "focusAreaQueuePath": workspace.0.join("focus-queue.json"),
            "filterManifestPath": workspace.0.join("filter-manifest.json"),
            "filterDecisionsPath": filter_path,
            "scopePath": scope,
            "overviewPath": sealed_overview,
            "includePreExisting": false,
            "repositoryInstructions": false,
            "reviewers": [{
                "reviewerId": "focus-001",
                "focusAreaId": "focus-001",
                "focusArea": focus,
                "shardIndex": 1,
                "shardCount": 1,
                "assignedGroupIds": ["group-001"],
                "fileGroupQueuePath": queue,
                "dispatch": "review",
                "artifactPath": artifact
            }]
        }))
        .unwrap(),
    );
    fs::rename(
        &mutable_overview,
        workspace.0.join("moved-mutable-overview.md"),
    )
    .unwrap();

    let result = create_assignment(
        &AssignmentOptions {
            phase: "review",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("review-attempt"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest),
            reviewer_id: Some("focus-001"),
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let record: Value = serde_json::from_slice(&fs::read(assignment).unwrap()).unwrap();
    let overview_document = record["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|document| document["id"] == "overview")
        .unwrap();
    assert_eq!(overview_document["path"], sealed_overview.to_str().unwrap());
    assert_eq!(collect(assignment, "overview"), "sealed overview");
    assert!(collect(assignment, "prompt").contains(sealed_overview.to_str().unwrap()));
}

#[test]
fn pull_request_assignment_registers_native_query_recipe() {
    let workspace = Workspace::new("query-recipe");
    let scope = workspace.put("scope.md", "Review the pull request.");
    let capture = workspace.put(
        "capture.json",
        include_bytes!("../../../tests/fixtures/ss-review-query-capture.json"),
    );
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let result = create_assignment(
        &AssignmentOptions {
            phase: "references",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("attempt"),
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,

            filter_manifest_path: None,

            group_id: None,

            context_path: Some(&capture),
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let recipe = collect(assignment, "queryRecipe");
    assert!(recipe.contains("ss-ai context prepare"));
    assert!(recipe.contains("ss-ai context read-saved"));
    assert!(!recipe.contains(".ps1"));
    assert!(
        result["dispatchPrompt"]
            .as_str()
            .unwrap()
            .contains("Calling shell contract")
    );
}

#[test]
#[expect(
    clippy::cognitive_complexity,
    reason = "The replacement matrix verifies prompt, dispatch, and persisted continuation bindings"
)]
fn focus_preparation_assignment_preserves_validated_replacement_state() {
    let workspace = Workspace::new("repository-mapping");
    let scope = workspace.put("scope.md", "Review the repository.");
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let source = workspace.0.join("instruction-set-source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    let external = ss_ai_review_workflow::instruction_sources::InstructionSourceRoot {
        path: workspace.0.join("instructions").display().to_string(),
        prefix: "external/example".to_owned(),
        file_count: 1,
    };
    let repository = ss_ai_review_workflow::instruction_sources::InstructionSourceRoot {
        path: workspace.0.join("repository").display().to_string(),
        prefix: "review-repository/example".to_owned(),
        file_count: 1,
    };
    fs::create_dir_all(source.join(&external.prefix)).unwrap();
    fs::write(
        source
            .join(&external.prefix)
            .join("external.instructions.md"),
        "external",
    )
    .unwrap();
    fs::create_dir_all(source.join(&repository.prefix)).unwrap();
    fs::write(
        source
            .join(&repository.prefix)
            .join("repository.instructions.md"),
        "repository",
    )
    .unwrap();
    let initial_identity = {
        let _operation = ResourceLock::open(
            &workspace.0.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &TestClock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(&workspace.0, &TestClock).unwrap();
        focus_area_generation::invalidate_snapshot_locked(&workspace.0, &TestClock).unwrap();
        let snapshot = focus_area_generation::bind_snapshot_locked(
            &workspace.0,
            std::slice::from_ref(&external),
            Some(&repository),
            &TestClock,
            |identity| {
                Ok(serde_json::to_vec(&json!({
                    "schemaVersion": 1,
                    "sourceDirectory": source,
                    "roots": [external],
                    "externalFileCount": external.file_count,
                    "skillFileCount": 0,
                    "repositoryRoot": repository,
                    "repositoryFileCount": repository.file_count,
                    "userInstructionsOnly": false,
                    "snapshotIdentity": identity
                }))?)
            },
        )
        .unwrap();
        assert!(!snapshot.is_empty());
        let identity =
            focus_area_generation::bind_restore_locked(&workspace.0, &source, None, &TestClock)
                .unwrap();
        focus_area_generation::record_confirmed_miss_locked(&workspace.0, &identity, &TestClock)
            .unwrap();
        identity
    };
    let initial = create_assignment(
        &AssignmentOptions {
            phase: "focusAreas",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("initial"),
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: true,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();
    let initial_prompt = collect(
        Path::new(initial["assignmentPath"].as_str().unwrap()),
        "prompt",
    );
    assert!(initial_prompt.contains(&format!("PREPARATION_IDENTITY: {initial_identity}")));
    assert!(initial_prompt.contains("SOURCE_DIRECTORY:"));
    assert!(initial_prompt.contains(&external.prefix));
    assert!(initial_prompt.contains(&repository.prefix));
    assert!(initial_prompt.contains("Stage 1 snapshot-instructions and restore-focus-area-cache"));
    assert!(initial_prompt.contains("begin-focus-area-generation --session-state SESSION_STATE"));
    focus_area_generation::begin(&workspace.0, &initial_identity, &TestClock).unwrap();

    let (preparation_identity, generation) = active_focus_generation(&workspace);
    let continuation_state = PathBuf::from(&generation.session_state);
    let continuation = workspace.put(
        "continuation.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "preparationIdentity": preparation_identity,
            "generationId": generation.generation_id,
            "preparationState": continuation_state,
            "sourceSnapshotPath": continuation_state.join("instruction-source-snapshot.json"),
            "continuationStage": "scopeVerificationFinalizer",
            "validatedLeafResult": {
                "kind": "statusSummary",
                "stage": "scopeVerificationFinalizer",
                "outcome": "verifiedClean"
            }
        }))
        .unwrap(),
    );
    let result = create_assignment(
        &AssignmentOptions {
            phase: "focusAreas",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("replacement"),
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,

            filter_manifest_path: None,

            group_id: None,

            context_path: None,
            continuation_path: Some(&continuation),
            resume: false,
            repository_instructions: true,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let prompt = collect(assignment, "prompt");
    let dispatch = result["dispatchPrompt"].as_str().unwrap();
    assert!(prompt.contains("Repository instruction authorization: authorized."));
    assert!(prompt.contains("sourceSnapshotPath"));
    assert!(prompt.contains("Do not create an app project/chat session"));
    assert!(prompt.contains("NESTED_TASK_DISPATCH_REQUIRED"));
    assert!(prompt.contains("focusAreas assignment is owned by ss-review-prep-nested"));
    assert!(prompt.contains("agent_type: \"ss-review-prep\""));
    assert!(prompt.contains("orchestrator-only envelope"));
    assert!(prompt.contains("verbatim leaf prompt"));
    assert!(prompt.contains("continuationGate"));
    assert!(!prompt.contains("synchronous continuation gate"));
    assert!(dispatch.contains("ss-review-prep-nested Phase 1 focusAreas"));
    assert!(dispatch.contains("agent_type: \"ss-review-prep\""));
    assert!(dispatch.contains("orchestrator-only envelope"));
    assert!(dispatch.contains("verbatim leaf prompt"));
    assert!(dispatch.contains("continuationGate"));
    assert!(dispatch.contains("mode: \"background\""));
    assert!(!dispatch.contains("synchronous continuation gate"));
    for retained in [
        preparation_identity.as_str(),
        generation.generation_id.as_str(),
        continuation_state.to_str().unwrap(),
        "scopeVerificationFinalizer",
        "\"outcome\": \"verifiedClean\"",
    ] {
        assert!(prompt.contains(retained), "{retained}");
    }
    assert!(prompt.contains(
        "Consume validatedLeafResult and resume directly at continuationStage in preparationState"
    ));
    assert!(prompt.contains("Do not rerun Stage 1 discovery or cache restore"));
    assert!(prompt.contains("do not execute begin-focus-area-generation"));
    let record: Value = serde_json::from_slice(&fs::read(assignment).unwrap()).unwrap();
    assert_eq!(
        Path::new(record["continuationPath"].as_str().unwrap()),
        fs::canonicalize(&continuation).unwrap()
    );
}

#[test]
fn stale_materialized_source_roots_are_rejected_then_rebuilt() {
    for (namespace, mutation) in [
        ("external", "add"),
        ("external", "remove"),
        ("review-repository", "add"),
        ("review-repository", "remove"),
    ] {
        let name = format!("{namespace}-{mutation}");
        let workspace = Workspace::new(&name);
        let scope = workspace.put("scope.md", "Review the repository.");
        let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
        let external = workspace.0.join("instructions");
        let repository = workspace.0.join("repository");
        fs::create_dir_all(&external).unwrap();
        fs::create_dir_all(&repository).unwrap();
        fs::write(external.join("external.instructions.md"), "external").unwrap();
        fs::write(repository.join("AGENTS.md"), "repository").unwrap();
        let repository_paths = [PathBuf::from("AGENTS.md")];
        let session = workspace.0.join("session");
        let options = InstructionSourceOptions {
            session_state: &session,
            skill_root: &skill,
            user_instructions_only: false,
            directory_list: Some("instructions"),
            base_directory: &workspace.0,
            repository_sources: Some(RepositoryInstructionSources {
                root: &repository,
                paths: &repository_paths,
            }),
        };
        let first = snapshot_instruction_sources(&options, &TestClock).unwrap();
        let preparation = {
            let _operation = ResourceLock::open(
                &session.join("focus-area-cache-operation"),
                LockMode::Exclusive,
                &TestClock,
            )
            .unwrap();
            let identity = focus_area_generation::bind_restore_locked(
                &session,
                &session.join("instruction-set-source"),
                None,
                &TestClock,
            )
            .unwrap();
            focus_area_generation::record_confirmed_miss_locked(&session, &identity, &TestClock)
                .unwrap();
            identity
        };

        let root = if namespace == "external" {
            &first.roots[0]
        } else {
            first.repository_root.as_ref().unwrap()
        };
        let materialized = Path::new(&first.source_directory).join(&root.prefix);
        let changed_file = materialized.join("unexpected.instructions.md");
        if mutation == "add" {
            fs::write(&changed_file, "unexpected").unwrap();
        } else if namespace == "external" {
            fs::remove_file(materialized.join("external.instructions.md")).unwrap();
        } else {
            fs::remove_file(materialized.join("AGENTS.md")).unwrap();
        }

        let assignment_error = create_assignment(
            &AssignmentOptions {
                phase: "focusAreas",
                session_state: &session,
                scope_path: Some(&scope),
                output_directory: &workspace.0.join("stale-assignment"),
                skill_root: &skill,
                executable: &test_executable(&workspace),
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: true,
                include_pre_existing: false,
            },
            &TestClock,
        )
        .unwrap_err();
        assert_eq!(
            classification(&assignment_error),
            ss_ai_runtime::ErrorKind::InvalidState,
            "{name}: {assignment_error}"
        );
        let begin_error =
            focus_area_generation::begin(&session, &preparation, &TestClock).unwrap_err();
        assert_eq!(
            classification(&begin_error),
            ss_ai_runtime::ErrorKind::InvalidState,
            "{name}: {begin_error}"
        );

        let rebuilt = snapshot_instruction_sources(&options, &TestClock).unwrap();
        assert_ne!(rebuilt.snapshot_identity, first.snapshot_identity);
        assert!(
            focus_area_generation::verify_snapshot_locked(
                &session,
                &rebuilt.snapshot_identity,
                &TestClock,
            )
            .unwrap()
        );
        assert_eq!(rebuilt.external_file_count, 1);
        assert_eq!(rebuilt.repository_file_count, 1);
    }
}

#[test]
fn focus_preparation_cache_hit_rejects_initial_assignment_and_generation() {
    let workspace = Workspace::new("cache-hit-gate");
    let scope = workspace.put("scope.md", "Review the repository.");
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let source = workspace.0.join("instruction-set-source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    let identity = {
        let _operation = ResourceLock::open(
            &workspace.0.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &TestClock,
        )
        .unwrap();
        focus_area_generation::bind_snapshot_locked(
            &workspace.0,
            &[],
            None,
            &TestClock,
            |identity| {
                Ok(serde_json::to_vec(&json!({
                    "schemaVersion": 1,
                    "sourceDirectory": source,
                    "roots": [],
                    "externalFileCount": 0,
                    "skillFileCount": 0,
                    "repositoryFileCount": 0,
                    "userInstructionsOnly": true,
                    "snapshotIdentity": identity
                }))?)
            },
        )
        .unwrap();
        focus_area_generation::bind_restore_locked(&workspace.0, &source, None, &TestClock).unwrap()
    };
    let active_path = workspace.0.join("focus-area-generation.json");
    let mut active: Value = serde_json::from_slice(&fs::read(&active_path).unwrap()).unwrap();
    active["restoreStatus"] = json!("hit");
    active["hitReceipt"] = json!("0".repeat(64));
    fs::write(active_path, serde_json::to_vec(&active).unwrap()).unwrap();

    let assignment_error = create_assignment(
        &AssignmentOptions {
            phase: "focusAreas",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("attempt"),
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&assignment_error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    let generation_error =
        focus_area_generation::begin(&workspace.0, &identity, &TestClock).unwrap_err();
    assert_eq!(
        classification(&generation_error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
}

#[test]
fn focus_preparation_rejects_invalid_continuation_state() {
    let workspace = Workspace::new("invalid-continuation");
    let scope = workspace.put("scope.md", "Review the repository.");
    let (preparation_identity, generation) = active_focus_generation(&workspace);
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let valid = json!({
        "schemaVersion": 1,
        "preparationIdentity": preparation_identity,
        "generationId": generation.generation_id,
        "preparationState": generation.session_state,
        "sourceSnapshotPath": Path::new(&generation.session_state).join("instruction-source-snapshot.json"),
        "continuationStage": "scopeVerificationFinalizer",
        "validatedLeafResult": {
            "kind": "statusSummary",
            "stage": "scopeVerificationFinalizer",
            "outcome": "verifiedClean"
        }
    });
    let invalid_states = [
        {
            let mut state = valid.clone();
            state.as_object_mut().unwrap().remove("generationId");
            state
        },
        json!({
            "schemaVersion": 1,
            "preparationIdentity": " ",
            "generationId": generation.generation_id,
            "preparationState": generation.session_state,
            "sourceSnapshotPath": Path::new(&generation.session_state).join("instruction-source-snapshot.json"),
            "continuationStage": "scopeVerificationFinalizer",
            "validatedLeafResult": {"kind":"statusSummary","stage":"scopeVerificationFinalizer","outcome":"verifiedClean"}
        }),
        json!({
            "schemaVersion": 1,
            "preparationIdentity": preparation_identity,
            "generationId": generation.generation_id,
            "preparationState": "relative-preparation-state",
            "sourceSnapshotPath": Path::new(&generation.session_state).join("instruction-source-snapshot.json"),
            "continuationStage": "scopeVerificationFinalizer",
            "validatedLeafResult": {"kind":"statusSummary","stage":"scopeVerificationFinalizer","outcome":"verifiedClean"}
        }),
        json!({
            "schemaVersion": 1,
            "preparationIdentity": preparation_identity,
            "generationId": generation.generation_id,
            "preparationState": generation.session_state,
            "sourceSnapshotPath": Path::new(&generation.session_state).join("instruction-source-snapshot.json"),
            "continuationStage": "scopeVerificationFinalizer",
            "validatedLeafResult": " "
        }),
        {
            let mut state = valid.clone();
            state["sourceMappings"] = json!({});
            state
        },
        {
            let mut state = valid;
            state["validatedLeafResult"]["itemId"] = json!("x".repeat(129));
            state
        },
    ];
    for (index, state) in invalid_states.iter().enumerate() {
        let continuation = workspace.put(
            &format!("invalid-continuation-{index}.json"),
            serde_json::to_vec(state).unwrap(),
        );
        assert!(
            create_assignment(
                &AssignmentOptions {
                    phase: "focusAreas",
                    session_state: &workspace.0,
                    scope_path: Some(&scope),
                    output_directory: &workspace.0.join(format!("invalid-{index}")),
                    skill_root: &skill,
                    executable: &executable,
                    manifest_path: None,
                    reviewer_id: None,
                    writeup_id: None,
                    filter_manifest_path: None,
                    group_id: None,
                    context_path: None,
                    continuation_path: Some(&continuation),
                    resume: false,
                    repository_instructions: false,
                    include_pre_existing: false,
                },
                &TestClock,
            )
            .is_err()
        );
    }
}

#[test]
fn persisted_worker_assignment_rejects_v2_and_unknown_fields() {
    let workspace = Workspace::new("assignment-version");
    let scope = workspace.put("scope.md", "Review scope.");
    let result = create(&workspace, "references", &scope);
    let path = Path::new(result["assignmentPath"].as_str().unwrap());
    let valid: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(valid["schemaVersion"], 3);

    for name in ["v2", "unknown"] {
        let mut invalid = valid.clone();
        match name {
            "v2" => invalid["schemaVersion"] = json!(2),
            "unknown" => invalid["legacy"] = json!(true),
            _ => unreachable!(),
        }
        let invalid_path = workspace.put(
            &format!("{name}.json"),
            serde_json::to_vec(&invalid).unwrap(),
        );
        assert!(read_document(&invalid_path, "prompt", 0, &TestClock).is_err());
    }
}

#[test]
fn focus_area_stage_two_requires_confirmed_miss_and_binds_initial_snapshot() {
    let workspace = Workspace::new("stage-two");
    let source = workspace.0.join("instruction-set-source");
    let repository_source = source.join("review-repository/example");
    fs::create_dir_all(&repository_source).unwrap();
    fs::write(
        repository_source.join("repository.instructions.md"),
        "repository instructions",
    )
    .unwrap();
    let identity = focus_preparation(&workspace, false);
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let unconfirmed = workspace.0.join("unconfirmed");
    assert!(
        create_assignment(
            &AssignmentOptions {
                phase: "focusAreasStage2",
                session_state: &workspace.0,
                scope_path: None,
                output_directory: &unconfirmed,
                skill_root: &skill,
                executable: &executable,
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: true,
                include_pre_existing: false,
            },
            &TestClock,
        )
        .is_err()
    );
    {
        let _operation = ResourceLock::open(
            &workspace.0.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &TestClock,
        )
        .unwrap();
        focus_area_generation::record_confirmed_miss_locked(&workspace.0, &identity, &TestClock)
            .unwrap();
    }
    let unauthorized = workspace.0.join("unauthorized");
    assert!(
        create_assignment(
            &AssignmentOptions {
                phase: "focusAreasStage2",
                session_state: &workspace.0,
                scope_path: None,
                output_directory: &unauthorized,
                skill_root: &skill,
                executable: &executable,
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &TestClock,
        )
        .is_err()
    );
    let authorized = workspace.0.join("authorized");
    let result = create_assignment(
        &AssignmentOptions {
            phase: "focusAreasStage2",
            session_state: &workspace.0,
            scope_path: None,
            output_directory: &authorized,
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: true,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();
    let assignment: Value =
        serde_json::from_slice(&fs::read(result["assignmentPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(assignment["schemaVersion"], 3);
    assert_eq!(
        assignment["sourceSnapshotPath"],
        workspace
            .0
            .join("instruction-source-snapshot.json")
            .to_str()
            .unwrap()
    );
    assert!(
        !assignment["documents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|document| document["id"] == "scope")
    );
    let prompt = collect(
        Path::new(result["assignmentPath"].as_str().unwrap()),
        "prompt",
    );
    assert!(prompt.contains(&format!("PREPARATION_IDENTITY: {identity}")));
    assert!(prompt.contains("SOURCE_DIRECTORY:"));
    assert!(prompt.contains("SOURCE_SNAPSHOT_PATH:"));
    assert!(!prompt.contains("SOURCE_ROOTS:"));
    assert!(prompt.contains("review-repository/example"));
}

#[test]
fn focus_preparation_continuation_must_match_active_generation() {
    let workspace = Workspace::new("continuation-binding");
    let scope = workspace.put("scope.md", "Review the repository.");
    let (preparation_identity, generation) = active_focus_generation(&workspace);
    let other_state = workspace.0.join("other-preparation");
    fs::create_dir_all(&other_state).unwrap();
    let valid = json!({
        "schemaVersion": 1,
        "preparationIdentity": preparation_identity,
        "generationId": generation.generation_id,
        "preparationState": generation.session_state,
        "sourceSnapshotPath": Path::new(&generation.session_state).join("instruction-source-snapshot.json"),
        "continuationStage": "scopeVerificationFinalizer",
        "validatedLeafResult": {"kind":"statusSummary","stage":"scopeVerificationFinalizer","outcome":"verifiedClean"}
    });
    for (name, defect, field, value) in [
        (
            "generation",
            "generationId",
            "generationId",
            json!("generation-stale"),
        ),
        (
            "identity",
            "preparationIdentity",
            "preparationIdentity",
            json!("preparation-stale"),
        ),
        (
            "directory",
            "preparationState",
            "preparationState",
            json!(other_state),
        ),
    ] {
        let mut continuation = valid.clone();
        continuation[field] = value;
        let continuation = workspace.put(
            &format!("stale-{name}.json"),
            serde_json::to_vec(&continuation).unwrap(),
        );
        let error = create_assignment(
            &AssignmentOptions {
                phase: "focusAreas",
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &workspace.0.join(format!("stale-{name}")),
                skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
                executable: &test_executable(&workspace),
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                context_path: None,
                continuation_path: Some(&continuation),
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &TestClock,
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains(defect), "{name}: {message}");
    }
}

#[test]
fn focus_preparation_continuation_requires_an_active_generation() {
    let workspace = Workspace::new("continuation-no-generation");
    let scope = workspace.put("scope.md", "Review the repository.");
    let preparation = workspace.0.join("preparation-state");
    fs::create_dir_all(&preparation).unwrap();
    let continuation = workspace.put(
        "continuation.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "preparationIdentity": "preparation-1",
            "generationId": "generation-1",
            "preparationState": preparation,
            "sourceSnapshotPath": preparation.join("instruction-source-snapshot.json"),
            "continuationStage": "scopeVerificationFinalizer",
            "validatedLeafResult": {"kind":"statusSummary","stage":"scopeVerificationFinalizer","outcome":"verifiedClean"}
        }))
        .unwrap(),
    );
    let error = create_assignment(
        &AssignmentOptions {
            phase: "focusAreas",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("replacement"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            context_path: None,
            continuation_path: Some(&continuation),
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("not active"));
}

#[test]
fn non_focus_phase_rejects_continuation_state() {
    let workspace = Workspace::new("non-focus-continuation");
    let scope = workspace.put("scope.md", "Review the repository.");
    let continuation = workspace.put(
        "continuation.json",
        serde_json::to_vec(&json!({
            "preparationIdentity": "preparation-identity-1",
            "generationId": "generation-1",
            "preparationState": workspace.0,
            "continuationStage": "verify-generated-scope",
            "validatedLeafResult": {"verdict": "clean"}
        }))
        .unwrap(),
    );
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    assert!(
        create_assignment(
            &AssignmentOptions {
                phase: "references",
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &workspace.0.join("invalid-phase"),
                skill_root: &skill,
                executable: &test_executable(&workspace),
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                context_path: None,
                continuation_path: Some(&continuation),
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &TestClock,
        )
        .is_err()
    );
}

/// Computes the largest fitting page directly, independently of the search.
#[expect(
    clippy::arithmetic_side_effects,
    clippy::string_slice,
    reason = "The bounded fixture uses character boundaries and small positive counts"
)]
fn assert_largest_page(path: &Path, text: &str, offset: usize) {
    // PowerShell emits its host newline when relaying the native result.
    let newline_len = if cfg!(windows) { "\r\n" } else { "\n" }.len();
    let assignment: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let document = assignment["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|document| document["id"] == "scope")
        .unwrap();
    let length = text.encode_utf16().count();
    let start = text
        .char_indices()
        .scan(0, |units, (index, character)| {
            let current = *units;
            *units += character.len_utf16();
            Some((current, index))
        })
        .find(|(units, _)| *units == offset)
        .unwrap()
        .1;
    let mut next = offset;
    let mut expected = None;
    let mut encoded_content = 0;
    for (index, character) in text[start..].char_indices() {
        next += character.len_utf16();
        let end = start + index + character.len_utf8();
        let complete = next == length;
        encoded_content += serde_json::to_string(&character).unwrap().len() - 2;
        let envelope = json!({
            "documentId": "scope", "sha256": document["sha256"],
            "contentOffset": offset, "content": "",
            "contentLength": length,
            "nextOffset": if complete { None } else { Some(next) }, "complete": complete
        });
        if serde_json::to_vec(&envelope).unwrap().len() + encoded_content + newline_len
            <= OUTPUT_LIMIT
        {
            expected = Some((end, next, complete));
        }
        // The raw suffix already exceeds the entire output budget.
        if end - start > OUTPUT_LIMIT {
            break;
        }
    }
    let page = read_document(path, "scope", offset, &TestClock).unwrap();
    let (end, next, complete) = expected.unwrap();
    assert_eq!(page["documentId"], "scope");
    assert_eq!(page["sha256"], document["sha256"]);
    assert_eq!(page["contentOffset"], offset);
    assert_eq!(page["content"], &text[start..end]);
    assert_eq!(page["contentLength"], length);
    assert_eq!(
        page["nextOffset"],
        json!(if complete { None } else { Some(next) })
    );
    assert_eq!(page["complete"], complete);
    assert!(serde_json::to_vec(&page).unwrap().len() + newline_len <= OUTPUT_LIMIT);
}

#[test]
fn bounded_pages_match_the_largest_encoded_candidate() {
    let workspace = Workspace::new("largest-pages");
    let text = format!(
        "{}🙂{}{}",
        "a".repeat(17_000),
        "\"\\\n".repeat(10_000),
        "z".repeat(1_000_000)
    );
    let scope = workspace.put("scope.md", &text);
    let result = create(&workspace, "references", &scope);
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    // Sample the supplementary character, escaped-to-ASCII transition, and
    // final character; their UTF-16 offsets also exercise encoded-byte sizing.
    for offset in [
        0,
        16_999,
        17_000,
        17_002,
        47_002,
        text.encode_utf16().count() - 1,
    ] {
        assert_largest_page(assignment, &text, offset);
    }
    assert!(read_document(assignment, "scope", 17_001, &TestClock).is_err());
    assert!(read_document(assignment, "scope", text.encode_utf16().count(), &TestClock).is_err());
    assert!(read_document(assignment, "scope", usize::MAX, &TestClock).is_err());
}

#[test]
#[expect(
    clippy::string_slice,
    reason = "The boundary fixture contains only ASCII characters"
)]
fn exact_output_limit_includes_the_final_newline() {
    let workspace = Workspace::new("exact-limit");
    // Match the platform newline used by the PowerShell compatibility executable.
    let newline_len = if cfg!(windows) { "\r\n" } else { "\n" }.len();
    // Find the complete ASCII page whose JSON envelope leaves exactly the budget.
    let envelope = json!({
        "documentId": "scope", "sha256": "A".repeat(64), "contentOffset": 0,
        "content": "", "contentLength": 0, "nextOffset": null, "complete": true
    });
    let base = serde_json::to_vec(&envelope).unwrap().len();
    let length = (1..OUTPUT_LIMIT)
        .find(|length| base + length + length.to_string().len() - 1 + newline_len == OUTPUT_LIMIT)
        .unwrap();
    let text = "a".repeat(length);
    let scope = workspace.put("scope.md", &text);
    let result = create(&workspace, "references", &scope);
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let page = read_document(assignment, "scope", 0, &TestClock).unwrap();
    assert_eq!(
        serde_json::to_vec(&page).unwrap().len() + newline_len,
        OUTPUT_LIMIT
    );
    assert_eq!(page["content"], text);
    assert_eq!(page["complete"], true);
    // The continuation metadata can make the penultimate page larger than completion.
    let mut previous = page;
    previous["content"] = json!(&text[..length - 1]);
    previous["nextOffset"] = json!(length - 1);
    previous["complete"] = json!(false);
    assert!(serde_json::to_vec(&previous).unwrap().len() + newline_len > OUTPUT_LIMIT);
}

#[test]
fn packed_reads_span_documents_preserve_utf16_and_observe_diagnostics() {
    let workspace = Workspace::new("packed");
    let expected_scope = format!("{}🙂{}", "a".repeat(25_000), "z".repeat(30_000));
    let scope = workspace.put("scope.md", &expected_scope);
    let result = create(&workspace, "references", &scope);
    let assignment_path = Path::new(result["assignmentPath"].as_str().unwrap());
    let assignment: Value = serde_json::from_slice(&fs::read(assignment_path).unwrap()).unwrap();
    let expected: BTreeMap<_, _> = assignment["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|document| {
            (
                document["id"].as_str().unwrap().to_owned(),
                fs::read_to_string(document["path"].as_str().unwrap()).unwrap(),
            )
        })
        .collect();

    let fallback = read_documents(assignment_path, None, 0, 4 * 1024, &TestClock).unwrap();
    assert!(
        serde_json::to_vec(&fallback).unwrap().len() + if cfg!(windows) { 2 } else { 1 }
            <= 4 * 1024
    );
    let default_cursor =
        read_documents(assignment_path, None, 0, OUTPUT_LIMIT, &TestClock).unwrap();
    assert!(
        default_cursor["documents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| { item["content"].as_str().unwrap().len() })
            .sum::<usize>()
            > fallback["documents"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["content"].as_str().unwrap().len())
                .sum::<usize>()
    );

    let mut reconstructed: BTreeMap<String, String> = BTreeMap::new();
    let mut offsets: BTreeMap<String, usize> = BTreeMap::new();
    let mut next_id: Option<String> = None;
    let mut next_offset = 0;
    let mut pages = 0_usize;
    let mut saw_mixed_page = false;
    loop {
        pages = pages.saturating_add(1);
        assert!(pages < 20, "packed reads must make bounded progress");
        let page = read_documents(
            assignment_path,
            next_id.as_deref(),
            next_offset,
            OUTPUT_LIMIT,
            &TestClock,
        )
        .unwrap();
        let documents = page["documents"].as_array().unwrap();
        saw_mixed_page |= documents.len() > 1;
        for document in documents {
            let id = document["documentId"].as_str().unwrap();
            let offset = usize::try_from(document["contentOffset"].as_u64().unwrap()).unwrap();
            assert_eq!(offset, *offsets.get(id).unwrap_or(&0));
            let content = document["content"].as_str().unwrap();
            reconstructed
                .entry(id.to_owned())
                .or_default()
                .push_str(content);
            offsets.insert(id.to_owned(), offset + content.encode_utf16().count());
            if document["complete"] == true {
                assert_eq!(reconstructed[id], expected[id]);
            }
        }
        assert!(
            serde_json::to_vec(&page).unwrap().len() + if cfg!(windows) { 2 } else { 1 }
                <= OUTPUT_LIMIT
        );
        if page["complete"] == true {
            break;
        }
        next_id = page["nextDocumentId"].as_str().map(str::to_owned);
        next_offset = usize::try_from(page["nextOffset"].as_u64().unwrap()).unwrap();
    }
    assert!(saw_mixed_page);
    assert_eq!(reconstructed, expected);
    let counts = read_diagnostics(
        &workspace.0.join("attempt O'Brien/input-diagnostics.json"),
        &TestClock,
    )
    .unwrap();
    assert_eq!(counts["counts"]["documentReadCalls"], pages + 2);
    assert_eq!(counts["counts"]["firstReadFailures"], 0);
}

#[test]
fn packed_reads_advance_when_the_next_document_character_cannot_fit() {
    const BUDGET: usize = 4 * 1024;
    let workspace = Workspace::new("packed-next-document");
    let newline = if cfg!(windows) { 2 } else { 1 };
    let hash = "A".repeat(64);
    let length = (1..BUDGET)
        .find(|length| {
            let first = json!({
                "documentId":"prompt",
                "sha256":hash,
                "contentOffset":0,
                "content":"a".repeat(*length),
                "contentLength":length,
                "complete":true
            });
            let first_page = json!({
                "documents":[first],
                "nextDocumentId":"scope",
                "nextOffset":0,
                "complete":false
            });
            let second = json!({
                "documentId":"scope",
                "sha256":hash,
                "contentOffset":0,
                "content":"x",
                "contentLength":1,
                "complete":true
            });
            let both = json!({
                "documents":[first, second],
                "nextDocumentId":null,
                "nextOffset":null,
                "complete":true
            });
            serde_json::to_vec(&first_page).unwrap().len() + newline <= BUDGET
                && serde_json::to_vec(&both).unwrap().len() + newline > BUDGET
        })
        .unwrap();
    let prompt = workspace.put("prompt.md", "a".repeat(length));
    let scope = workspace.put("scope.md", "x");
    let diagnostics = workspace.0.join("input-diagnostics.json");
    let assignment = workspace.put(
        "assignment.json",
        serde_json::to_vec(&json!({
            "schemaVersion":3,
            "phase":"references",
            "resume":false,
            "diagnosticsPath":diagnostics,
            "contextPath":null,
            "documents":[
                {
                    "id":"prompt",
                    "path":prompt,
                    "sha256":bytes_hash(&"a".repeat(length).into_bytes()),
                    "sizeBytes":length,
                    "lineCount":1
                },
                {
                    "id":"scope",
                    "path":scope,
                    "sha256":bytes_hash(b"x"),
                    "sizeBytes":1,
                    "lineCount":1
                }
            ]
        }))
        .unwrap(),
    );
    let page = read_documents(&assignment, None, 0, BUDGET, &TestClock).unwrap();
    assert_eq!(page["documents"].as_array().unwrap().len(), 1);
    assert_eq!(page["documents"][0]["complete"], true);
    assert_eq!(page["nextDocumentId"], "scope");
    assert_eq!(page["nextOffset"], 0);
    let page = read_documents(&assignment, Some("scope"), 0, BUDGET, &TestClock).unwrap();
    assert_eq!(page["documents"][0]["content"], "x");
    assert_eq!(page["complete"], true);
}

#[test]
fn invalid_document_counts_are_rejected_without_changing_the_wire_format() {
    let workspace = Workspace::new("metadata");
    let scope = workspace.put("scope.md", "one\ntwo");
    let result = create(&workspace, "references", &scope);
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let record: Value = serde_json::from_slice(&fs::read(assignment).unwrap()).unwrap();
    assert_eq!(record["documents"][1]["sizeBytes"], 7);
    assert_eq!(record["documents"][1]["lineCount"], 2);
    for key in ["sizeBytes", "lineCount"] {
        for invalid in [json!(0), json!(-1), json!(null), json!("1")] {
            let mut modified = record.clone();
            modified["documents"][1][key] = invalid;
            fs::write(assignment, serde_json::to_vec(&modified).unwrap()).unwrap();
            assert!(
                read_document(assignment, "scope", 0, &TestClock).is_err(),
                "{key}"
            );
        }
    }
    fs::write(assignment, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(collect(assignment, "scope"), "one\ntwo");
}

#[test]
fn invalid_offsets_changed_bytes_and_attempt_reuse_fail() {
    let workspace = Workspace::new("invalid");
    let scope = workspace.put("scope.md", "a😀z");
    let result = create(&workspace, "references", &scope);
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    assert!(read_document(assignment, "scope", 2, &TestClock).is_err());
    assert!(read_document(assignment, "scope", 4, &TestClock).is_err());
    fs::write(&scope, "a😀x").unwrap();
    assert!(read_document(assignment, "scope", 0, &TestClock).is_err());
    let counts = read_diagnostics(
        &workspace.0.join("attempt O'Brien/input-diagnostics.json"),
        &TestClock,
    )
    .unwrap();
    assert_eq!(counts["counts"]["documentReadCalls"], 3);
    assert_eq!(counts["counts"]["firstReadFailures"], 1);
    let old = fs::read(assignment).unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let options = AssignmentOptions {
        phase: "references",
        session_state: &workspace.0,
        scope_path: Some(&scope),
        output_directory: &workspace.0.join("attempt O'Brien"),
        skill_root: &skill,
        executable: &executable,
        manifest_path: None,
        reviewer_id: None,
        writeup_id: None,

        filter_manifest_path: None,

        group_id: None,

        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };
    assert!(create_assignment(&options, &TestClock).is_err());
    assert_eq!(old, fs::read(assignment).unwrap());
    let counts = read_diagnostics(
        &workspace.0.join("attempt O'Brien/input-diagnostics.json"),
        &TestClock,
    )
    .unwrap();
    assert_eq!(counts["counts"]["repeatedSetupCalls"], 1);
}

#[test]
#[cfg_attr(miri, ignore = "requires a separate process and real file locks")]
#[cfg_attr(mutants, ignore = "the handshake requires all readers to progress")]
fn concurrent_reads_preserve_diagnostics() {
    // Other tests launch processes; isolate lock owners from their fork/exec windows.
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "concurrent_reads_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

#[test]
#[ignore = "launched by the isolated concurrent read test"]
#[cfg_attr(miri, ignore = "requires real file locks")]
#[cfg_attr(mutants, ignore = "the handshake requires all readers to progress")]
fn concurrent_reads_child() {
    let workspace = Workspace::new("concurrent");
    let scope = workspace.put("scope.md", "shared scope");
    let result = create(&workspace, "fileGroups", &scope);
    let path = PathBuf::from(result["assignmentPath"].as_str().unwrap());
    let ids = ["scope", "prompt", "workflowData", "missing"];
    let diagnostics = workspace.0.join("attempt O'Brien/input-diagnostics.json");
    let lock = FileTransaction::open(&diagnostics, &TestClock).unwrap();
    let (events, received) = mpsc::channel();
    let mut releases = Vec::new();
    let mut waiting = Vec::new();
    let mut completed = Vec::new();
    thread::scope(|scope| {
        for id in ids {
            let (release, gate) = mpsc::channel();
            releases.push((id, release));
            let events = events.clone();
            let path = &path;
            scope.spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let clock = ContendedClock {
                        id,
                        events: events.clone(),
                        release: gate,
                        reported: Cell::new(false),
                    };
                    read_document(path, id, 0, &clock)
                        .map_err(|error| (classification(&error), error.to_string()))
                }))
                .unwrap_or_else(|_| {
                    Err((
                        ss_ai_runtime::ErrorKind::Service,
                        "Reader panicked".to_owned(),
                    ))
                });
                events.send(ReadEvent::Complete(id, result)).unwrap();
            });
        }
        drop(events);
        for _ in ids {
            match received.recv().unwrap() {
                ReadEvent::Waiting(id) => waiting.push(id),
                ReadEvent::Complete(id, result) => completed.push((id, result)),
            }
        }
        drop(lock);

        // All readers overlap while blocked on the same lock. Permit each retry
        // after the preceding reader finishes so the fake clock cannot exhaust
        // retries while another reader is descheduled inside its transaction.
        for (id, release) in releases {
            if waiting.contains(&id) && release.send(()).is_ok() {
                match received.recv().unwrap() {
                    ReadEvent::Complete(id, result) => completed.push((id, result)),
                    ReadEvent::Waiting(id) => panic!("Unexpected second wait from {id}"),
                }
            }
        }
    });
    waiting.sort_unstable();
    assert_eq!(waiting, ["missing", "prompt", "scope", "workflowData"]);
    assert_eq!(completed.len(), ids.len());
    for (id, result) in completed {
        if id == "missing" {
            let (category, _) = result.unwrap_err();
            assert_eq!(category, ss_ai_runtime::ErrorKind::InvalidInput);
        } else {
            result.unwrap();
        }
    }
    let counts = read_diagnostics(&diagnostics, &TestClock).unwrap();
    assert_eq!(counts["counts"]["documentReadCalls"], ids.len());
    assert_eq!(counts["counts"]["firstReadFailures"], 1);
}

#[test]
#[cfg_attr(miri, ignore = "requires a separate process and real file locks")]
#[cfg_attr(
    mutants,
    ignore = "the handshake requires both preparations to progress"
)]
fn concurrent_phase_one_preparations_serialize_without_rollback_deletion() {
    // The preparation lock outlives the assignment operation, so process
    // isolation keeps unrelated test subprocesses from inheriting its handle.
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "concurrent_phase_one_preparations_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

#[test]
#[ignore = "launched by the isolated concurrent preparation test"]
#[cfg_attr(miri, ignore = "requires real file locks")]
#[cfg_attr(
    mutants,
    ignore = "the handshake requires both preparations to progress"
)]
fn concurrent_phase_one_preparations_child() {
    let workspace = Workspace::new("concurrent-preparation");
    let scope = workspace.put("scope.md", "shared scope");
    let output = workspace.0.join("attempt O'Brien");
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);

    thread::scope(|thread_scope| {
        let initial_lock = ResourceLock::open(&output, LockMode::Exclusive, &TestClock).unwrap();
        let (events, received) = mpsc::channel();
        let (release_first_tx, first_gate_rx) = mpsc::channel();
        let (release_second_tx, second_gate_rx) = mpsc::channel();

        for (id, gate) in [("first", first_gate_rx), ("second", second_gate_rx)] {
            let events = events.clone();
            let options = AssignmentOptions {
                phase: "fileGroups",
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &output,
                skill_root: &skill,
                executable: &executable,
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            };
            thread_scope.spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let clock = ContendedClock {
                        id,
                        events: events.clone(),
                        release: gate,
                        reported: Cell::new(false),
                    };
                    create_assignment(&options, &clock)
                        .map_err(|error| (classification(&error), error.to_string()))
                }))
                .unwrap_or_else(|_| {
                    Err((
                        ss_ai_runtime::ErrorKind::Service,
                        "Preparation panicked".to_owned(),
                    ))
                });
                events.send(ReadEvent::Complete(id, result)).unwrap();
            });
        }
        drop(events);

        let mut waiting = BTreeSet::new();
        for _ in 0..2 {
            match received.recv().unwrap() {
                ReadEvent::Waiting(id) => {
                    waiting.insert(id);
                }
                ReadEvent::Complete(id, result) => {
                    panic!("Preparation {id} completed before release: {result:?}");
                }
            }
        }
        assert_eq!(waiting, BTreeSet::from(["first", "second"]));
        assert!(!output.exists());
        drop(initial_lock);

        release_first_tx.send(()).unwrap();
        match received.recv().unwrap() {
            ReadEvent::Complete(id, result) => {
                assert_eq!(id, "first");
                result.unwrap();
            }
            ReadEvent::Waiting(id) => panic!("Unexpected second wait from {id}"),
        }

        release_second_tx.send(()).unwrap();
        match received.recv().unwrap() {
            ReadEvent::Complete(id, result) => {
                assert_eq!(id, "second");
                let (category, message) = result.unwrap_err();
                assert_eq!(category, ss_ai_runtime::ErrorKind::InvalidInput);
                assert!(message.contains("Assignment already exists"));
            }
            ReadEvent::Waiting(id) => panic!("Unexpected second wait from {id}"),
        }
    });

    for path in [
        output.join("assignment.json"),
        output.join("prompt.md"),
        output.join("workflow-data.md"),
        output.join("input-diagnostics.json"),
        workspace.0.join("attempt O'Brien.lock"),
        output.join("assignment.json.lock"),
        output.join("input-diagnostics.json.lock"),
    ] {
        assert!(path.exists(), "{}", path.display());
    }
    let assignment = output.join("assignment.json");
    read_document(&assignment, "scope", 0, &TestClock).unwrap();
    let diagnostics = read_diagnostics(&output.join("input-diagnostics.json"), &TestClock).unwrap();
    assert_eq!(diagnostics["counts"]["setupCalls"], 1);
    assert_eq!(diagnostics["counts"]["repeatedSetupCalls"], 1);
}

#[test]
fn invalid_utf8_is_rejected_before_publication() {
    let workspace = Workspace::new("invalid-utf8");
    let scope = workspace.put("scope.md", [0xff]);
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let options = AssignmentOptions {
        phase: "references",
        session_state: &workspace.0,
        scope_path: Some(&scope),
        output_directory: &workspace.0.join("attempt"),
        skill_root: &skill,
        executable: &executable,
        manifest_path: None,
        reviewer_id: None,
        writeup_id: None,

        filter_manifest_path: None,

        group_id: None,

        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };
    assert!(create_assignment(&options, &TestClock).is_err());
    assert!(!workspace.0.join("attempt/assignment.json").exists());
}

#[test]
fn guidance_removes_only_one_utf8_bom_and_rejects_malformed_bytes() {
    let workspace = Workspace::new("guidance-bom");
    let scope = workspace.put("scope.md", "scope");
    let skill = workspace.0.join("skill");
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("prepare-references.md"), "template").unwrap();
    for (name, bytes, expected) in [
        ("plain", &b"policy"[..], Some("policy")),
        ("bom", &b"\xef\xbb\xbfpolicy"[..], Some("policy")),
        (
            "double",
            &b"\xef\xbb\xbf\xef\xbb\xbfpolicy"[..],
            Some("\u{feff}policy"),
        ),
        ("invalid", &b"\xef\xbb\xbf\xff"[..], None),
    ] {
        fs::write(skill.join("error-recovery.md"), bytes).unwrap();
        let output = workspace.0.join(name);
        let executable = test_executable(&workspace);
        let result = create_assignment(
            &AssignmentOptions {
                phase: "references",
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &output,
                skill_root: &skill,
                executable: &executable,
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,

                filter_manifest_path: None,

                group_id: None,

                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &TestClock,
        );
        if let Some(expected) = expected {
            let result = result.unwrap();
            let dispatch = result["dispatchPrompt"].as_str().unwrap();
            assert!(dispatch.contains(&format!("\n{expected}\n")));
        } else {
            assert!(result.is_err());
            assert!(!output.join("assignment.json").exists());
        }
    }
}

#[test]
fn review_resumes_prepared_work_and_rejects_excluded_dispatch() {
    let workspace = Workspace::new("review");
    let scope = workspace.put("scope.md", "scope");
    workspace.put("references.md", "references");
    workspace.put("content-overview.md", "overview");
    let focus = workspace.put("focus.md", "focus guidance");
    let queue = workspace.put("queue.json", "prepared queue");
    let artifact = workspace.put("artifact.json", "prepared findings");
    let files = json!([
        {
            "path": workspace.0.join("source.rs"),
            "sizeBytes": 1,
            "change": "modified"
        },
        {
            "path": workspace.0.join("other.rs"),
            "sizeBytes": 1,
            "change": "modified"
        }
    ]);
    workspace.put("inventory.json", serde_json::to_vec(&files).unwrap());
    workspace.put(
        "groups.json",
        serde_json::to_vec(&json!([
            {"groupId":"group-001","files":[files[0]]},
            {"groupId":"group-002","files":[files[1]]}
        ]))
        .unwrap(),
    );
    let filter = json!({
        "schemaVersion":2,
        "focusAreas":[{"focusAreaId":"focus-001","fileName":"focus.md"}],
        "groups":[
            {"groupId":"group-001","files":[files[0]],"inspectedFileContents":false,
             "decisions":[{"focusAreaId":"focus-001","relevant":true,"reason":"Selected."}]},
            {"groupId":"group-002","files":[files[1]],"inspectedFileContents":false,
             "decisions":[{"focusAreaId":"focus-001","relevant":true,"reason":"Selected."}]}
        ]
    });
    let filter_path = workspace.put(
        "filter-decisions.json",
        serde_json::to_vec(&filter).unwrap(),
    );
    let mut manifest = json!({
        "schemaVersion": 4,
        "inventoryPath": workspace.0.join("inventory.json"),
        "fileGroupsPath": workspace.0.join("groups.json"),
        "focusAreaQueuePath": workspace.0.join("focus-queue.json"),
        "filterManifestPath": workspace.0.join("filter-manifest.json"),
        "filterDecisionsPath": filter_path,
        "scopePath": scope,
        "overviewPath": workspace.0.join("content-overview.md"),
        "includePreExisting": false,
        "repositoryInstructions": false,
        "repositoryRoot": workspace.0,
        "reviewers": [{
            "reviewerId": "focus-001", "focusAreaId": "focus-001",
            "focusArea": focus, "shardIndex": 1, "shardCount": 1,
            "assignedGroupIds": ["group-001", "group-002"],
            "fileGroupQueuePath": queue, "dispatch": "review", "artifactPath": artifact
        }]
    });
    let manifest_path = workspace.put("manifest.json", serde_json::to_vec(&manifest).unwrap());
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let attempt = workspace.0.join("review-attempt");
    let options = AssignmentOptions {
        phase: "review",
        session_state: &workspace.0,
        scope_path: Some(&scope),
        output_directory: &attempt,
        skill_root: &skill,
        executable: &executable,
        manifest_path: Some(&manifest_path),
        reviewer_id: Some("focus-001"),
        writeup_id: None,

        filter_manifest_path: None,

        group_id: None,

        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };
    let result = create_assignment(&options, &TestClock).unwrap();
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let record: Value = serde_json::from_slice(&fs::read(assignment).unwrap()).unwrap();
    assert_eq!(record["resume"], true);
    let prompt = collect(assignment, "prompt");
    assert!(prompt.lines().any(|line| line == "RESUME_FLAG: --resume"));
    assert!(!prompt.contains("RESUME_FLAG: -Resume"));
    assert!(!prompt.contains("Shard context:"));
    assert_eq!(fs::read(&queue).unwrap(), b"prepared queue");
    assert_eq!(fs::read(&artifact).unwrap(), b"prepared findings");

    let drifted_scope = workspace.put("drifted-scope.md", "scope");
    for (name, changed_scope, repository_instructions, include_pre_existing) in [
        ("scope-drift", drifted_scope.as_path(), false, false),
        ("repository-drift", scope.as_path(), true, false),
        ("pre-existing-drift", scope.as_path(), false, true),
    ] {
        let rejected = AssignmentOptions {
            scope_path: Some(changed_scope),
            output_directory: &workspace.0.join(name),
            repository_instructions,
            include_pre_existing,
            ..options
        };
        assert!(create_assignment(&rejected, &TestClock).is_err(), "{name}");
    }
    let queue2 = workspace.put("queue-2.json", "second prepared queue");
    let artifact2 = workspace.put("artifact-2.json", "second prepared findings");
    let mut sharded = manifest.clone();
    sharded["reviewers"][0]["reviewerId"] = json!("focus-001-p01");
    sharded["reviewers"][0]["shardCount"] = json!(2);
    sharded["reviewers"][0]["assignedGroupIds"] = json!(["group-001"]);
    let mut second = sharded["reviewers"][0].clone();
    second["reviewerId"] = json!("focus-001-p02");
    second["shardIndex"] = json!(2);
    second["assignedGroupIds"] = json!(["group-002"]);
    second["fileGroupQueuePath"] = json!(queue2);
    second["artifactPath"] = json!(artifact2);
    sharded["reviewers"].as_array_mut().unwrap().push(second);
    fs::write(&manifest_path, serde_json::to_vec(&sharded).unwrap()).unwrap();
    let sharded_attempt = workspace.0.join("sharded-review-attempt");
    let sharded_options = AssignmentOptions {
        output_directory: &sharded_attempt,
        reviewer_id: Some("focus-001-p01"),
        writeup_id: None,
        ..options
    };
    let sharded_result = create_assignment(&sharded_options, &TestClock).unwrap();
    let sharded_assignment = Path::new(sharded_result["assignmentPath"].as_str().unwrap());
    let sharded_prompt = collect(sharded_assignment, "prompt");
    assert!(
        sharded_prompt.contains(
            "Shard context: 1/2; this worker reviews only its private queue's 1 assigned groups."
        ),
        "{sharded_prompt}"
    );
    assert!(sharded_prompt.contains("full inventory, overview, and references"));

    manifest["reviewers"][0]["dispatch"] = json!("excluded");
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let excluded_attempt = workspace.0.join("excluded-attempt");
    let excluded = AssignmentOptions {
        output_directory: &excluded_attempt,
        ..options
    };
    assert!(create_assignment(&excluded, &TestClock).is_err());
    assert!(!excluded_attempt.join("assignment.json").exists());
    assert_eq!(fs::read(queue).unwrap(), b"prepared queue");
    assert_eq!(fs::read(artifact).unwrap(), b"prepared findings");
}

#[test]
fn malformed_assignment_roles_are_not_read() {
    let workspace = Workspace::new("roles");
    let scope = workspace.put("scope.md", "scope");
    let result = create(&workspace, "fileGroups", &scope);
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let mut record: Value = serde_json::from_slice(&fs::read(assignment).unwrap()).unwrap();
    record["documents"]
        .as_array_mut()
        .unwrap()
        .retain(|document| document["id"] != "workflowData");
    fs::write(assignment, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(read_document(assignment, "scope", 0, &TestClock).is_err());
}

#[test]
fn missing_nullable_context_is_not_a_valid_assignment() {
    let workspace = Workspace::new("missing-context");
    let scope = workspace.put("scope.md", "scope");
    let result = create(&workspace, "references", &scope);
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let mut record: Value = serde_json::from_slice(&fs::read(assignment).unwrap()).unwrap();
    record.as_object_mut().unwrap().remove("contextPath");
    fs::write(assignment, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(read_document(assignment, "scope", 0, &TestClock).is_err());
}

#[test]
fn malformed_diagnostics_prevent_reading() {
    let workspace = Workspace::new("bad-diagnostics");
    let scope = workspace.put("scope.md", "scope");
    let result = create(&workspace, "references", &scope);
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let diagnostics = workspace.0.join("attempt O'Brien/input-diagnostics.json");
    fs::write(&diagnostics, "{}").unwrap();
    assert!(read_document(assignment, "scope", 0, &TestClock).is_err());
    assert_eq!(fs::read(&diagnostics).unwrap(), b"{}");
}

#[test]
fn skill_root_must_be_explicit_and_absolute() {
    let workspace = Workspace::new("skill-root");
    let scope = workspace.put("scope.md", "scope");
    let executable = test_executable(&workspace);
    let options = AssignmentOptions {
        phase: "references",
        session_state: &workspace.0,
        scope_path: Some(&scope),
        output_directory: &workspace.0.join("attempt"),
        skill_root: Path::new("skills/ss-review"),
        executable: &executable,
        manifest_path: None,
        reviewer_id: None,
        writeup_id: None,

        filter_manifest_path: None,

        group_id: None,

        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };
    assert!(create_assignment(&options, &TestClock).is_err());
    assert!(!workspace.0.join("attempt/assignment.json").exists());
}

/// Verifies replacement failure cleanup against both caller-owned and fresh directories.
fn assert_replacement_failure_cleanup(
    session: &Path,
    scope: &Path,
    manifest_path: &Path,
    attempts: &Path,
    skill: &Path,
    executable: &Path,
    clock: &dyn Clock,
) {
    let broken_skill = session.join("broken-skill");
    fs::create_dir_all(broken_skill.join("data-guides")).unwrap();
    for relative in [
        "review.md",
        "error-recovery.md",
        "data-guides/review-coverage.md",
    ] {
        fs::copy(skill.join(relative), broken_skill.join(relative)).unwrap();
    }
    let existing_output = attempts.join("rollback-existing").join("replacement");
    fs::create_dir_all(&existing_output).unwrap();
    let existing_marker = existing_output.join("keep.txt");
    fs::write(&existing_marker, "caller data").unwrap();
    let existing_workflow_data = existing_output.join("workflow-data.md");
    fs::write(&existing_workflow_data, "caller workflow data").unwrap();
    let options = AssignmentOptions {
        phase: "review",
        session_state: session,
        scope_path: Some(scope),
        output_directory: &existing_output,
        skill_root: &broken_skill,
        executable,
        manifest_path: Some(manifest_path),
        reviewer_id: Some("focus-001-p01"),
        writeup_id: None,
        filter_manifest_path: None,
        group_id: None,
        context_path: None,
        continuation_path: None,
        resume: true,
        repository_instructions: false,
        include_pre_existing: false,
    };
    assert!(create_assignment(&options, clock).is_err());
    assert_eq!(fs::read_to_string(&existing_marker).unwrap(), "caller data");
    assert_eq!(
        fs::read_to_string(&existing_workflow_data).unwrap(),
        "caller workflow data"
    );
    assert!(!existing_output.join("prompt.md").exists());
    assert!(!existing_output.join("assignment.json").exists());

    let new_output = attempts.join("rollback-new").join("replacement");
    let options = AssignmentOptions {
        output_directory: &new_output,
        ..options
    };
    assert!(create_assignment(&options, clock).is_err());
    assert!(!new_output.exists());
}

#[test]
fn prepares_reviewers_atomically_and_updates_replacement_claims() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("prepare-reviewers");
    let clock = BatchClock;
    // Use enough reviewers that a 4 KiB response budget always truncates even on short Unix temp paths.
    let total_reviewers = 6;
    let files: Vec<_> = (0..total_reviewers)
        .map(|index| {
            json!({
                "path": workspace.0.join(format!("source-{index}.rs")),
                "sizeBytes": 1,
                "change": "modified"
            })
        })
        .collect();
    let inventory = workspace.put("inventory.json", serde_json::to_vec(&files).unwrap());
    let groups: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            json!({
                "groupId": format!("group-{index:03}"),
                "files": [file]
            })
        })
        .collect();
    let groups = workspace.put("groups.json", serde_json::to_vec(&groups).unwrap());
    fs::create_dir_all(workspace.0.join("focus")).unwrap();
    fs::write(
        workspace.0.join("focus/area.md"),
        "# Focus\n\nReview contracts.",
    )
    .unwrap();
    fs::write(workspace.0.join("references.md"), "# References\n").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &workspace.0.join("focus"),
        &workspace.0.join("work"),
        None,
        Some(&workspace.0.join("artifacts")),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let attempts = workspace.0.join("review-attempts");
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let queue_path = PathBuf::from(manifest["focusAreaQueuePath"].as_str().unwrap());
    let original_queue = fs::read(&queue_path).unwrap();
    let mut broken_queue: Value = serde_json::from_slice(&original_queue).unwrap();
    broken_queue["items"]
        .as_array_mut()
        .unwrap()
        .insert(1, json!({"reviewerId": "missing-reviewer"}));
    fs::write(&queue_path, serde_json::to_vec(&broken_queue).unwrap()).unwrap();
    assert!(
        prepare_next_reviewers(
            &PrepareNextReviewersOptions {
                manifest_path: &manifest_path,
                session_state: &workspace.0,
                output_directory: &attempts,
                skill_root: &skill,
                executable: &executable,
                count: NonZeroUsize::new(2).unwrap(),
                context_path: None,
                max_bytes: 64 * 1024,
            },
            &clock,
        )
        .is_err()
    );
    assert_eq!(
        fs::read(&queue_path).unwrap(),
        serde_json::to_vec(&broken_queue).unwrap()
    );
    assert!(fs::read_dir(&attempts).is_ok_and(|mut entries| {
        entries.all(|entry| !entry.unwrap().file_type().unwrap().is_dir())
    }));

    fs::write(&queue_path, &original_queue).unwrap();
    let budget_result = prepare_next_reviewers(
        &PrepareNextReviewersOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &executable,
            count: NonZeroUsize::new(total_reviewers).unwrap(),
            context_path: None,
            max_bytes: 4 * 1024,
        },
        &clock,
    )
    .unwrap();
    let budget_claimed = usize::try_from(budget_result["claimedCount"].as_u64().unwrap()).unwrap();
    assert!(budget_claimed >= 1 && budget_claimed < total_reviewers);
    assert_eq!(
        budget_result["remainingCount"],
        total_reviewers - budget_claimed
    );
    assert_eq!(budget_result["truncatedByBudget"], true);
    let expected_unclaimed = serde_json::from_slice::<Value>(&original_queue).unwrap()["items"]
        [budget_claimed]["reviewerId"]
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&queue_path).unwrap()).unwrap()["items"][0]["reviewerId"],
        expected_unclaimed
    );
    let result = prepare_next_reviewers(
        &PrepareNextReviewersOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &executable,
            count: NonZeroUsize::MIN,
            context_path: None,
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(result["claimedCount"], 1);
    assert_eq!(
        result["remainingCount"],
        total_reviewers - budget_claimed - 1
    );
    assert!(
        !budget_result["items"][0]["dispatchPrompt"]
            .as_str()
            .unwrap()
            .contains("NESTED_TASK_DISPATCH_REQUIRED")
    );
    let queue: Value = serde_json::from_slice(&fs::read(&queue_path).unwrap()).unwrap();
    assert_eq!(queue["schemaVersion"], 2);
    assert_eq!(
        queue["claimed"].as_array().unwrap().len(),
        budget_claimed + 1
    );
    assert_eq!(
        queue["claimed"][0]["attemptName"],
        "focus-001-p01-attempt-001"
    );
    assert!(Path::new(queue["claimed"][0]["attemptDirectory"].as_str().unwrap()).is_absolute());

    let replacement = attempts.join("A").join("retry");
    fs::create_dir_all(&replacement).unwrap();
    let scope = PathBuf::from(
        serde_json::from_slice::<Value>(&fs::read(&manifest_path).unwrap()).unwrap()["scopePath"]
            .as_str()
            .unwrap(),
    );
    let replacement_result = create_assignment(
        &AssignmentOptions {
            phase: "review",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &replacement,
            skill_root: &skill,
            executable: &executable,
            manifest_path: Some(&manifest_path),
            reviewer_id: Some("focus-001-p01"),
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            context_path: None,
            continuation_path: None,
            resume: true,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &clock,
    )
    .unwrap();
    let updated: Value = serde_json::from_slice(&fs::read(&queue_path).unwrap()).unwrap();
    assert_eq!(
        updated["claimed"].as_array().unwrap().len(),
        budget_claimed + 1
    );
    assert_eq!(updated["claimed"][0]["attemptName"], "focus-001-p01-retry");
    assert_eq!(replacement_result["attemptName"], "focus-001-p01-retry");

    let second_replacement = attempts.join("B").join("retry");
    fs::create_dir_all(&second_replacement).unwrap();
    let pre_existing = second_replacement.join("keep.txt");
    fs::write(&pre_existing, "caller data").unwrap();
    assert!(
        create_assignment(
            &AssignmentOptions {
                phase: "review",
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &second_replacement,
                skill_root: &skill,
                executable: &executable,
                manifest_path: Some(&manifest_path),
                reviewer_id: Some("focus-001-p01"),
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                context_path: None,
                continuation_path: None,
                resume: true,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &clock,
        )
        .is_err()
    );
    assert_eq!(fs::read_to_string(&pre_existing).unwrap(), "caller data");
    let unchanged: Value = serde_json::from_slice(&fs::read(&queue_path).unwrap()).unwrap();
    assert_eq!(
        unchanged["claimed"][0]["attemptName"],
        "focus-001-p01-retry"
    );

    let second_result = create_assignment(
        &AssignmentOptions {
            phase: "review",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &second_replacement,
            skill_root: &skill,
            executable: &executable,
            manifest_path: Some(&manifest_path),
            reviewer_id: Some("focus-001-p02"),
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            context_path: None,
            continuation_path: None,
            resume: true,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(second_result["attemptName"], "focus-001-p02-retry");
    assert_eq!(fs::read_to_string(&pre_existing).unwrap(), "caller data");

    assert_replacement_failure_cleanup(
        &workspace.0,
        &scope,
        &manifest_path,
        &attempts,
        &skill,
        &executable,
        &clock,
    );

    let mut invalid_queue: Value = serde_json::from_slice(&fs::read(&queue_path).unwrap()).unwrap();
    invalid_queue["schemaVersion"] = json!(1);
    fs::write(&queue_path, serde_json::to_vec(&invalid_queue).unwrap()).unwrap();
    let invalid_replacement = attempts.join("invalid").join("retry");
    fs::create_dir_all(&invalid_replacement).unwrap();
    assert!(
        create_assignment(
            &AssignmentOptions {
                phase: "review",
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &invalid_replacement,
                skill_root: &skill,
                executable: &executable,
                manifest_path: Some(&manifest_path),
                reviewer_id: Some("focus-001-p01"),
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                context_path: None,
                continuation_path: None,
                resume: true,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &clock,
        )
        .is_err()
    );
    assert!(!invalid_replacement.join("assignment.json").exists());
}
