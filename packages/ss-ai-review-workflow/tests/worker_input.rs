//! Exercises worker assignment publication and bounded shared reads.
#![allow(
    clippy::indexing_slicing,
    clippy::assertions_on_result_states,
    reason = "The fixtures use fixed record shapes and assert failures"
)]

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::num::{NonZeroU64, NonZeroUsize};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_context::{bytes_hash, read_diagnostics};
use ss_ai_review_workflow::audit::add_shard_decisions;
use ss_ai_review_workflow::classification_shards;
use ss_ai_review_workflow::dispatch_ledger::{self, DispatchBinding, DispatchPool, DispatchState};
use ss_ai_review_workflow::focus_area_generation;
use ss_ai_review_workflow::focus_area_leaf::{
    self, CategorizationChapterSpec, ChapterCategorizationAssignment, FocusAreaLeafBatchStage,
    PrepareFocusAreaLeafBatchOptions,
};
use ss_ai_review_workflow::focus_area_skeleton::KnownReferenceAlternative;
use ss_ai_review_workflow::focus_area_source::Span;
use ss_ai_review_workflow::instruction_sources::{
    InstructionSourceOptions, RepositoryInstructionSources, snapshot_instruction_sources,
};
use ss_ai_review_workflow::review_work;
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_review_workflow::worker_input::{
    AssignmentOptions, OUTPUT_LIMIT, PrepareAdjudicatorAssignmentsOptions,
    PrepareNextClassificationShardsOptions, PrepareNextReviewersOptions,
    PrepareNextWriteupsOptions, PrepareWriteupAssignmentsOptions, ValidatedOutcome,
    create_assignment, create_assignment_with_expectations, prepare_adjudicator_assignments,
    prepare_next_classification_shards, prepare_next_reviewers, prepare_next_writeups,
    prepare_writeup_assignments, read_document, read_document_with_limit, read_documents,
};
use ss_ai_review_workflow::{findings, review_test_support, workflow_plan};
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, NativeProcess, ResourceLock, SystemClock, classification,
    fail,
};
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

impl Workspace {
    fn new_without_source(name: &str) -> Self {
        let directory = Builder::new()
            .prefix(&format!("ss-ai-worker-input-{name}-"))
            .tempdir()
            .unwrap();
        Self(directory.path().to_owned(), directory)
    }

    fn new(name: &str) -> Self {
        let workspace = Self::new_without_source(name);
        prepare_source(
            &PrepareSourceOptions {
                worktree_root_override: None,
                session_state: &workspace.0,
                kind: SourceCheckoutKind::DirectorySnapshot,
                origin_repository_root: None,
                source_root: Some(&workspace.0),
                pinned_commit: None,
                head_commit: None,
                diff_capture_path: None,
                reuse_existing: false,
                refresh: false,
            },
            &NativeProcess::new(&workspace.0),
            &SystemClock::default(),
        )
        .unwrap();
        workspace
    }

    fn put(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        path
    }
}

/// Holds a complete minimal adjudication input set for grouping tests.
struct AdjudicationFixture {
    skill: PathBuf,
    scope: PathBuf,
    candidates: PathBuf,
    reviewers: PathBuf,
}

/// Creates one valid reviewer artifact containing every candidate finding.
fn adjudication_fixture(workspace: &Workspace, clusters: &[Vec<&str>]) -> AdjudicationFixture {
    let skill = workspace.0.join("skill");
    fs::create_dir_all(skill.join("data-guides")).unwrap();
    fs::create_dir_all(skill.join("pwsh-calls")).unwrap();
    fs::write(skill.join("adjudicate-cluster.md"), "# Adjudicate\n").unwrap();
    fs::write(
        skill.join("pwsh-calls/read-cluster-findings.md"),
        "# Read cluster\n\n& {{SS_AI_EXECUTABLE}} workflow read-cluster-findings\n",
    )
    .unwrap();
    fs::write(skill.join("error-recovery.md"), "Recover exactly.\n").unwrap();
    fs::write(skill.join("workflow-data.md"), "# Workflow\n").unwrap();
    fs::write(skill.join("data-guides/finding-plans.md"), "# Plans\n").unwrap();
    let scope = workspace.put("scope.md", "# Scope\n");
    let candidates = workspace.put(
        "merge-candidates.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "clusters": clusters
                .iter()
                .map(|finding_ids| json!({"findingIds": finding_ids}))
                .collect::<Vec<_>>()
        }))
        .unwrap(),
    );
    let ids = clusters.iter().flatten().copied().collect::<BTreeSet<_>>();
    let findings = ids
        .into_iter()
        .map(|id| {
            json!({
                "schemaVersion":1,
                "id":id,
                "sourceFindingIds":[id],
                "origin":"reviewer",
                "title":format!("Issue {id}"),
                "description":"Description",
                "reasoning":"Reasoning",
                "consequence":"Consequence",
                "recommendedAction":"Fix",
                "anchor":{"kind":"file","path":format!("src/{id}.rs")}
            })
        })
        .collect::<Vec<_>>();
    let reviewers = workspace.0.join("findings");
    fs::create_dir_all(&reviewers).unwrap();
    fs::write(
        reviewers.join("reviewer.json"),
        serde_json::to_vec(&json!({
            "schemaVersion":3,
            "kind":"reviewer",
            "reviewerId":"reviewer-1",
            "focusArea":"focus.md",
            "findings":findings,
            "removed":[],
            "writeupReceipts":[]
        }))
        .unwrap(),
    )
    .unwrap();
    findings::build_index(
        &reviewers,
        &workspace.0.join("finding-index.json"),
        &BatchClock,
    )
    .unwrap();
    AdjudicationFixture {
        skill,
        scope,
        candidates,
        reviewers,
    }
}

/// Prepares all adjudication units from one fixture.
fn prepare_adjudication_fixture(
    workspace: &Workspace,
    fixture: &AdjudicationFixture,
    selected: &[usize],
) -> Result<Value, AppError> {
    prepare_adjudicator_assignments(
        &PrepareAdjudicatorAssignmentsOptions {
            candidates_path: &fixture.candidates,
            reviewer_directory: &fixture.reviewers,
            session_state: &workspace.0,
            scope_path: Some(&fixture.scope),
            output_directory: &workspace.0.join("attempts"),
            skill_root: &fixture.skill,
            executable: &test_executable(workspace),
            manifest_path: None,
            context_path: None,
            cluster_indices: selected,
            repository_instructions: true,
            include_pre_existing: false,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
}

/// Allows contention retries without real-time sleeps.
struct TestClock;

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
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

/// Supplies a distinct timestamp for write-once activity checks.
struct ActivityClock(Timestamp);

impl Clock for ActivityClock {
    fn now(&self) -> Timestamp {
        self.0
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        thread::yield_now();
        Ok(())
    }
}

/// Verifies batch width at a short temp root without depending on the host OS.
fn assert_short_temp_root_budget_split(budget_result: &Value, workspace: &Path) {
    let first_item = &budget_result["items"][0];
    let single_item_response = json!({
        "manifestPath": budget_result["manifestPath"],
        "queuePath": budget_result["queuePath"],
        "items": [first_item],
        "claimedCount": 1,
        "remainingCount": 2,
        "exhausted": false,
        "truncatedByBudget": false,
        "source": budget_result["source"]
    });
    let two_item_response = json!({
        "manifestPath": budget_result["manifestPath"],
        "queuePath": budget_result["queuePath"],
        "items": [first_item, first_item],
        "claimedCount": 2,
        "remainingCount": 1,
        "exhausted": false,
        "truncatedByBudget": false,
        "source": budget_result["source"]
    });
    let serialized_workspace = serde_json::to_string(workspace).unwrap();
    let serialized_workspace = serialized_workspace
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap();
    let short_root_size = |response: &Value| {
        serde_json::to_string(response)
            .unwrap()
            .replace(serialized_workspace, "/tmp/ss-ai-review-budget")
            .len()
            .saturating_add(1)
    };
    let single_item_bytes = short_root_size(&single_item_response);
    let two_item_bytes = short_root_size(&two_item_response);
    assert!(single_item_bytes < 4 * 1024);
    assert!(two_item_bytes > single_item_bytes);
}

/// Materializes a bounded worker result when its inline envelope names a spill.
fn materialize_worker_result(result: &Value) -> Value {
    if result["delivery"] == "file" {
        return serde_json::from_slice(&fs::read(result["path"].as_str().unwrap()).unwrap())
            .unwrap();
    }
    result.clone()
}

/// Creates a readable path whose serialized metadata fills the minimum output budget.
fn long_document_path(workspace: &Workspace, name: &str) -> PathBuf {
    // The path stays below Linux PATH_MAX while leaving enough fixed JSON fields
    // around it to exceed the worker's 4096-byte inline limit on every host.
    const TARGET_PATH_BYTES: usize = 3_950;
    // Short components avoid NAME_MAX constraints while keeping fixture creation bounded.
    const COMPONENT_BYTES: usize = 180;

    let mut directory = workspace.0.clone();
    let final_path_bytes = |directory: &PathBuf| {
        directory
            .to_string_lossy()
            .len()
            .saturating_add(1)
            .saturating_add(name.len())
    };
    while TARGET_PATH_BYTES.saturating_sub(final_path_bytes(&directory))
        > COMPONENT_BYTES.saturating_add(1)
    {
        directory.push("p".repeat(COMPONENT_BYTES));
        fs::create_dir_all(&directory).unwrap();
    }
    let remaining = TARGET_PATH_BYTES.saturating_sub(final_path_bytes(&directory));
    if remaining > 1 {
        directory.push("p".repeat(remaining.saturating_sub(1)));
        fs::create_dir_all(&directory).unwrap();
    }
    directory.join(name)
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

/// Prepares one active classification shard and its immutable assignment inputs.
fn auto_approve_fixture(workspace: &Workspace) -> (PathBuf, PathBuf, PathBuf) {
    let decisions = workspace.0.join("auto-approve-decisions.json");
    auto_approve_fixture_with_decisions(workspace, &decisions)
}

/// Prepares an active classification shard bound to the selected journal path.
fn auto_approve_fixture_with_decisions(
    workspace: &Workspace,
    decisions: &Path,
) -> (PathBuf, PathBuf, PathBuf) {
    auto_approve_fixture_with_finding_count(workspace, decisions, 1)
}

/// Prepares one active shard containing the requested number of policy findings.
fn auto_approve_fixture_with_finding_count(
    workspace: &Workspace,
    decisions: &Path,
    finding_count: usize,
) -> (PathBuf, PathBuf, PathBuf) {
    let source = workspace.put("auto-approve-source.rs", "fn main() {}");
    let file = json!({"path":source,"sizeBytes":12,"change":"modified"});
    let inventory = workspace.put(
        "auto-approve-inventory.json",
        serde_json::to_vec(&json!([file])).unwrap(),
    );
    let groups = workspace.put(
        "auto-approve-groups.json",
        serde_json::to_vec(&json!([{"groupId":"group-001","files":[file]}])).unwrap(),
    );
    let focus = workspace.0.join("auto-approve-focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("policy.md"), "# Policy\n\nReview the code.").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.0.join("auto-approve-review-work"),
        None,
        None,
        NonZeroUsize::MIN,
        &BatchClock,
    )
    .unwrap();
    let manifest = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let manifest_value: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    let scope = PathBuf::from(manifest_value["scopePath"].as_str().unwrap());
    let findings: Vec<_> = (1..=finding_count)
        .map(|index| {
            let id = format!("F-{index}");
            json!({
                "schemaVersion": 1,
                "id": id,
                "sourceFindingIds": [],
                "origin": "reviewer",
                "title": "Title",
                "description": "Description",
                "reasoning": "Reasoning",
                "consequence": "Consequence",
                "recommendedAction": "Action",
                "references": [],
                "impactedLocations": [],
                "anchor": {"kind": "file", "path": "auto-approve-source.rs"}
            })
        })
        .collect();
    let artifact = workspace.put(
        "auto-approve-findings.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": findings,
            "removed": []
        }))
        .unwrap(),
    );
    let output = workspace.0.join("auto-approve-classification");
    fs::create_dir_all(&output).unwrap();
    classification_shards::prepare(
        &workspace.0,
        &artifact,
        decisions,
        &manifest,
        &scope,
        None,
        &output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &BatchClock,
    )
    .unwrap();
    (manifest, scope, output.join("pass-001/manifest.json"))
}

#[test]
fn auto_approve_assignment_and_commit_create_a_nested_journal_path() {
    let workspace = Workspace::new("auto-approve-nested-journal");
    let decisions = workspace
        .0
        .join("missing")
        .join("nested")
        .join("decisions.json");
    let (manifest, scope, shard_manifest) =
        auto_approve_fixture_with_decisions(&workspace, &decisions);
    assert!(!decisions.parent().unwrap().exists());
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let result = create_assignment(
        &AssignmentOptions {
            phase: "autoApprove",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("nested-journal-attempt"),
            skill_root: &skill,
            executable: &executable,
            manifest_path: Some(&manifest),
            shard_manifest_path: Some(&shard_manifest),
            shard_id: Some("shard-001"),
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap();
    let assignment: Value =
        serde_json::from_slice(&fs::read(result["assignmentPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(assignment["shardId"], "shard-001");

    let shard: Value = serde_json::from_slice(&fs::read(&shard_manifest).unwrap()).unwrap();
    let staging = Path::new(shard["shards"][0]["stagingDecisionPath"].as_str().unwrap());
    let draft = workspace.put(
        "nested-journal-draft.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "decisions": [{
                "findingId": "F-1",
                "decision": "auto-approved",
                "reason": "Matched policy"
            }]
        }))
        .unwrap(),
    );
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        staging,
        &draft,
        Some(&shard_manifest),
        Some("shard-001"),
        false,
        &BatchClock,
    )
    .unwrap();
    let attempt_key = result["attemptName"].as_str().unwrap();
    let committed = dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        attempt_key,
        DispatchState::Completed,
        None,
        &BatchClock,
    )
    .unwrap();
    assert_eq!(committed["ingestion"]["recorded"], json!(["F-1"]));
    assert!(decisions.is_file());
}

#[test]
fn retired_classification_attempt_ingests_its_immutable_claim_after_pass_rotation() {
    let workspace = Workspace::new("retired-classification-ingestion");
    let decisions = workspace.0.join("retired-decisions.json");
    let (manifest, scope, old_shard_manifest) =
        auto_approve_fixture_with_decisions(&workspace, &decisions);
    let result = create_assignment(
        &AssignmentOptions {
            phase: "autoApprove",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("retired-attempt"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest),
            shard_manifest_path: Some(&old_shard_manifest),
            shard_id: Some("shard-001"),
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap();
    let old_manifest: Value =
        serde_json::from_slice(&fs::read(&old_shard_manifest).unwrap()).unwrap();
    let staging = Path::new(
        old_manifest["shards"][0]["stagingDecisionPath"]
            .as_str()
            .unwrap(),
    );
    let draft = workspace.put(
        "retired-draft.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "decisions": [{
                "findingId": "F-1",
                "decision": "auto-approved",
                "reason": "Matched policy"
            }]
        }))
        .unwrap(),
    );
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        staging,
        &draft,
        Some(&old_shard_manifest),
        Some("shard-001"),
        false,
        &BatchClock,
    )
    .unwrap();
    let attempt_key = result["attemptName"].as_str().unwrap();
    let ledger_path = old_shard_manifest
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
    attempt["terminalAtUtc"] = json!("2026-01-01T00:00:00Z");
    attempt["terminalReason"] = json!("Worker terminated before pass retirement");
    attempt["termination"] = json!({"outcome":"completed","recorded":[]});
    fs::write(&ledger_path, serde_json::to_vec_pretty(&ledger).unwrap()).unwrap();
    let prepared = classification_shards::prepare(
        &workspace.0,
        &workspace.0.join("auto-approve-findings.json"),
        &decisions,
        &manifest,
        &scope,
        None,
        &workspace.0.join("auto-approve-classification"),
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &BatchClock,
    )
    .unwrap();
    let active_manifest = workspace
        .0
        .join("auto-approve-classification")
        .join(prepared["passId"].as_str().unwrap())
        .join("manifest.json");
    let mut ledger: Value = serde_json::from_slice(&fs::read(&ledger_path).unwrap()).unwrap();
    let attempt = ledger["attempts"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|attempt| attempt["attemptKey"] == attempt_key)
        .unwrap();
    // Model a terminated worker whose reservation survived pass retirement.
    attempt["state"] = json!("claimed");
    attempt["terminalAtUtc"] = Value::Null;
    attempt["terminalReason"] = Value::Null;
    fs::write(&ledger_path, serde_json::to_vec_pretty(&ledger).unwrap()).unwrap();

    let resolved = dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &active_manifest,
        attempt_key,
        DispatchState::Completed,
        None,
        &BatchClock,
    )
    .unwrap();

    assert_eq!(resolved["ingestion"]["recorded"], json!(["F-1"]));
    assert_eq!(resolved["occupiedSlots"], 0);
}

#[test]
fn classification_staging_is_ingested_only_after_confirmed_termination() {
    let workspace = Workspace::new("classification-termination-ingestion");
    let decisions = workspace.0.join("termination-decisions.json");
    let (manifest, scope, shard_manifest) =
        auto_approve_fixture_with_decisions(&workspace, &decisions);
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let result = create_assignment(
        &AssignmentOptions {
            phase: "autoApprove",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("termination-attempt"),
            skill_root: &skill,
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest),
            shard_manifest_path: Some(&shard_manifest),
            shard_id: Some("shard-001"),
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap();
    let shard: Value = serde_json::from_slice(&fs::read(&shard_manifest).unwrap()).unwrap();
    let staging = Path::new(shard["shards"][0]["stagingDecisionPath"].as_str().unwrap());
    let draft = workspace.put(
        "termination-plan.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "decisions": [{
                "findingId": "F-1",
                "decision": "auto-approved",
                "reason": "Matched policy"
            }]
        }))
        .unwrap(),
    );
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        staging,
        &draft,
        Some(&shard_manifest),
        Some("shard-001"),
        false,
        &BatchClock,
    )
    .unwrap();
    assert!(!decisions.exists());

    let attempt_key = result["attemptName"].as_str().unwrap();
    dispatch_ledger::bind(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        result["claimBatchId"].as_str().unwrap(),
        result["receiptSha256"].as_str().unwrap(),
        &[DispatchBinding {
            attempt_key: attempt_key.to_owned(),
            agent_id: "agent-termination".to_owned(),
            runtime_name: Some(attempt_key.to_owned()),
        }],
        None,
        &BatchClock,
    )
    .unwrap();
    assert!(!decisions.exists());
    dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        attempt_key,
        DispatchState::Uncertain,
        Some("agent-termination"),
        &BatchClock,
    )
    .unwrap();
    assert!(!decisions.exists());

    let resolved = dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        attempt_key,
        DispatchState::Completed,
        Some("agent-termination"),
        &BatchClock,
    )
    .unwrap();
    assert_eq!(resolved["ingestion"]["recorded"], json!(["F-1"]));
    let journal: Value = serde_json::from_slice(&fs::read(&decisions).unwrap()).unwrap();
    assert_eq!(journal["decisions"].as_array().unwrap().len(), 1);

    dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        attempt_key,
        DispatchState::Completed,
        Some("agent-termination"),
        &BatchClock,
    )
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&decisions).unwrap()).unwrap()["decisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn failed_classification_attempt_commits_only_new_partial_decisions() {
    let workspace = Workspace::new("classification-partial-termination");
    let decisions = workspace.0.join("partial-decisions.json");
    let (manifest, scope, shard_manifest) =
        auto_approve_fixture_with_finding_count(&workspace, &decisions, 2);
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let result = create_assignment(
        &AssignmentOptions {
            phase: "autoApprove",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("partial-attempt"),
            skill_root: &skill,
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest),
            shard_manifest_path: Some(&shard_manifest),
            shard_id: Some("shard-001"),
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap();
    let shard: Value = serde_json::from_slice(&fs::read(&shard_manifest).unwrap()).unwrap();
    let staging = Path::new(shard["shards"][0]["stagingDecisionPath"].as_str().unwrap());
    let draft = workspace.put(
        "partial-plan.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "decisions": [{
                "findingId": "F-1",
                "decision": "auto-approved",
                "reason": "Matched policy before interruption"
            }]
        }))
        .unwrap(),
    );
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        staging,
        &draft,
        Some(&shard_manifest),
        Some("shard-001"),
        true,
        &BatchClock,
    )
    .unwrap();
    let attempt_key = result["attemptName"].as_str().unwrap();
    let resolved = dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        attempt_key,
        DispatchState::Failed,
        None,
        &BatchClock,
    )
    .unwrap();
    assert_eq!(resolved["ingestion"]["recorded"], json!(["F-1"]));
    assert_eq!(resolved["ingestion"]["replayed"], json!([]));
    let journal: Value = serde_json::from_slice(&fs::read(&decisions).unwrap()).unwrap();
    assert_eq!(journal["decisions"].as_array().unwrap().len(), 1);
    assert_eq!(journal["decisions"][0]["findingId"], "F-1");
}

#[test]
fn shard_decisions_reject_bound_and_uncertain_attempts() {
    for uncertain in [false, true] {
        let workspace = Workspace::new(if uncertain {
            "classification-direct-uncertain"
        } else {
            "classification-direct-bound"
        });
        let (manifest, scope, shard_manifest) = auto_approve_fixture(&workspace);
        let result = create_assignment(
            &AssignmentOptions {
                phase: "autoApprove",
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &workspace.0.join("direct-attempt"),
                skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
                executable: &test_executable(&workspace),
                manifest_path: Some(&manifest),
                shard_manifest_path: Some(&shard_manifest),
                shard_id: Some("shard-001"),
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &BatchClock,
        )
        .unwrap();
        let attempt_key = result["attemptName"].as_str().unwrap();
        dispatch_ledger::bind(
            DispatchPool::ClassificationShards,
            &shard_manifest,
            result["claimBatchId"].as_str().unwrap(),
            result["receiptSha256"].as_str().unwrap(),
            &[DispatchBinding {
                attempt_key: attempt_key.to_owned(),
                agent_id: "agent-direct-gate".to_owned(),
                runtime_name: Some(attempt_key.to_owned()),
            }],
            None,
            &BatchClock,
        )
        .unwrap();
        if uncertain {
            dispatch_ledger::resolve(
                DispatchPool::ClassificationShards,
                &shard_manifest,
                attempt_key,
                DispatchState::Uncertain,
                Some("agent-direct-gate"),
                &BatchClock,
            )
            .unwrap();
        }
        let shard: Value = serde_json::from_slice(&fs::read(&shard_manifest).unwrap()).unwrap();
        let staging = PathBuf::from(shard["shards"][0]["stagingDecisionPath"].as_str().unwrap());
        let draft = workspace.put(
            "direct-gate-plan.json",
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "decisions": [{
                    "findingId": "F-1",
                    "decision": "auto-approved",
                    "reason": "Policy match"
                }]
            }))
            .unwrap(),
        );
        workflow_plan::write_from_draft(
            workflow_plan::PlanKind::Decisions,
            &staging,
            &draft,
            Some(&shard_manifest),
            Some("shard-001"),
            false,
            &BatchClock,
        )
        .unwrap();

        let error = add_shard_decisions(
            Path::new(shard["decisionsPath"].as_str().unwrap()),
            &staging,
            &shard_manifest,
            "shard-001",
            false,
            "2026-02-01T00:00:00Z",
            &BatchClock,
        )
        .unwrap_err();

        assert!(error.to_string().contains("confirmed attempt termination"));
    }
}

#[test]
fn shard_decisions_use_latest_attempt_and_reject_abandoned_attempts() {
    for abandoned in [false, true] {
        let workspace = Workspace::new(if abandoned {
            "classification-direct-abandoned"
        } else {
            "classification-replacement-bound"
        });
        let (manifest, scope, shard_manifest) = auto_approve_fixture(&workspace);
        let options = AssignmentOptions {
            phase: "autoApprove",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("initial-attempt"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest),
            shard_manifest_path: Some(&shard_manifest),
            shard_id: Some("shard-001"),
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        };
        let initial = create_assignment(&options, &BatchClock).unwrap();
        let initial_attempt = initial["attemptName"].as_str().unwrap();
        dispatch_ledger::resolve(
            DispatchPool::ClassificationShards,
            &shard_manifest,
            initial_attempt,
            if abandoned {
                DispatchState::Abandoned
            } else {
                DispatchState::Failed
            },
            None,
            &BatchClock,
        )
        .unwrap();
        if !abandoned {
            let replacement = create_assignment(
                &AssignmentOptions {
                    output_directory: &workspace.0.join("replacement-attempt"),
                    ..options
                },
                &BatchClock,
            )
            .unwrap();
            let replacement_attempt = replacement["attemptName"].as_str().unwrap();
            dispatch_ledger::bind(
                DispatchPool::ClassificationShards,
                &shard_manifest,
                replacement["claimBatchId"].as_str().unwrap(),
                replacement["receiptSha256"].as_str().unwrap(),
                &[DispatchBinding {
                    attempt_key: replacement_attempt.to_owned(),
                    agent_id: "agent-replacement-bound".to_owned(),
                    runtime_name: Some(replacement_attempt.to_owned()),
                }],
                None,
                &BatchClock,
            )
            .unwrap();
        }
        let shard: Value = serde_json::from_slice(&fs::read(&shard_manifest).unwrap()).unwrap();
        let staging = PathBuf::from(shard["shards"][0]["stagingDecisionPath"].as_str().unwrap());
        let draft = workspace.put(
            "replacement-gate-plan.json",
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "decisions": [{
                    "findingId": "F-1",
                    "decision": "auto-approved",
                    "reason": "Policy match"
                }]
            }))
            .unwrap(),
        );
        workflow_plan::write_from_draft(
            workflow_plan::PlanKind::Decisions,
            &staging,
            &draft,
            Some(&shard_manifest),
            Some("shard-001"),
            false,
            &BatchClock,
        )
        .unwrap();

        let error = add_shard_decisions(
            Path::new(shard["decisionsPath"].as_str().unwrap()),
            &staging,
            &shard_manifest,
            "shard-001",
            false,
            "2026-02-01T00:00:00Z",
            &BatchClock,
        )
        .unwrap_err();
        assert!(error.to_string().contains("confirmed attempt termination"));
    }
}

#[test]
fn classification_replacement_records_progress_on_its_exact_attempt() {
    let workspace = Workspace::new("classification-replacement-progress");
    let (manifest, scope, shard_manifest) = auto_approve_fixture(&workspace);
    let options = AssignmentOptions {
        phase: "autoApprove",
        session_state: &workspace.0,
        scope_path: Some(&scope),
        output_directory: &workspace.0.join("initial-attempt"),
        skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
        executable: &test_executable(&workspace),
        manifest_path: Some(&manifest),
        shard_manifest_path: Some(&shard_manifest),
        shard_id: Some("shard-001"),
        reviewer_id: None,
        writeup_id: None,
        filter_manifest_path: None,
        group_id: None,
        candidates_path: None,
        cluster_index: None,
        reviewer_directory: None,
        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };
    let initial = create_assignment(&options, &BatchClock).unwrap();
    let initial_attempt = initial["attemptName"].as_str().unwrap();
    dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        initial_attempt,
        DispatchState::Failed,
        None,
        &BatchClock,
    )
    .unwrap();
    let replacement = create_assignment(
        &AssignmentOptions {
            output_directory: &workspace.0.join("replacement-attempt"),
            ..options
        },
        &BatchClock,
    )
    .unwrap();
    let replacement_attempt = replacement["attemptName"].as_str().unwrap();
    let shard: Value = serde_json::from_slice(&fs::read(&shard_manifest).unwrap()).unwrap();
    let staging = PathBuf::from(shard["shards"][0]["stagingDecisionPath"].as_str().unwrap());
    let draft = workspace.put(
        "replacement-progress-plan.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "decisions": [{
                "findingId": "F-1",
                "decision": "auto-approved",
                "reason": "Policy match"
            }]
        }))
        .unwrap(),
    );
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        &staging,
        &draft,
        Some(&shard_manifest),
        Some("shard-001"),
        false,
        &BatchClock,
    )
    .unwrap();
    dispatch_ledger::bind(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        replacement["claimBatchId"].as_str().unwrap(),
        replacement["receiptSha256"].as_str().unwrap(),
        &[DispatchBinding {
            attempt_key: replacement_attempt.to_owned(),
            agent_id: "agent-replacement-progress".to_owned(),
            runtime_name: Some(replacement_attempt.to_owned()),
        }],
        None,
        &BatchClock,
    )
    .unwrap();

    dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        replacement_attempt,
        DispatchState::Completed,
        Some("agent-replacement-progress"),
        &BatchClock,
    )
    .unwrap();

    let ledger: Value = serde_json::from_slice(
        &fs::read(
            shard_manifest
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("dispatch-ledger.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let attempts = ledger["attempts"].as_array().unwrap();
    let initial = attempts
        .iter()
        .find(|attempt| attempt["attemptKey"] == initial_attempt)
        .unwrap();
    let replacement = attempts
        .iter()
        .find(|attempt| attempt["attemptKey"] == replacement_attempt)
        .unwrap();
    assert_eq!(initial["termination"]["recorded"], json!([]));
    assert_eq!(replacement["termination"]["recorded"], json!(["F-1"]));
}

#[test]
fn classification_attempt_recovery_preserves_recorded_progress_after_journal_commit() {
    let workspace = Workspace::new("classification-recorded-recovery");
    let (manifest, scope, shard_manifest) = auto_approve_fixture(&workspace);
    let result = create_assignment(
        &AssignmentOptions {
            phase: "autoApprove",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("recovery-attempt"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest),
            shard_manifest_path: Some(&shard_manifest),
            shard_id: Some("shard-001"),
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap();
    let shard: Value = serde_json::from_slice(&fs::read(&shard_manifest).unwrap()).unwrap();
    let staging = PathBuf::from(shard["shards"][0]["stagingDecisionPath"].as_str().unwrap());
    let draft = workspace.put(
        "recovery-plan.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "decisions": [{
                "findingId": "F-1",
                "decision": "auto-approved",
                "reason": "Policy match"
            }]
        }))
        .unwrap(),
    );
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        &staging,
        &draft,
        Some(&shard_manifest),
        Some("shard-001"),
        false,
        &BatchClock,
    )
    .unwrap();
    let attempt_key = result["attemptName"].as_str().unwrap();
    dispatch_ledger::bind(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        result["claimBatchId"].as_str().unwrap(),
        result["receiptSha256"].as_str().unwrap(),
        &[DispatchBinding {
            attempt_key: attempt_key.to_owned(),
            agent_id: "agent-recovery".to_owned(),
            runtime_name: Some(attempt_key.to_owned()),
        }],
        None,
        &BatchClock,
    )
    .unwrap();
    let completed = dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        attempt_key,
        DispatchState::Completed,
        Some("agent-recovery"),
        &BatchClock,
    )
    .unwrap();
    assert_eq!(completed["ingestion"]["recorded"], json!(["F-1"]));
    let idempotent = dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        attempt_key,
        DispatchState::Completed,
        Some("agent-recovery"),
        &BatchClock,
    )
    .unwrap();
    assert_eq!(idempotent["idempotent"], true);
    assert_eq!(idempotent["ingestion"]["recorded"], json!(["F-1"]));

    let ledger_path = shard_manifest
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
    attempt["state"] = json!("bound");
    attempt["terminalAtUtc"] = Value::Null;
    attempt["terminalReason"] = Value::Null;
    fs::write(&ledger_path, serde_json::to_vec_pretty(&ledger).unwrap()).unwrap();

    let recovered = dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        attempt_key,
        DispatchState::Completed,
        Some("agent-recovery"),
        &BatchClock,
    )
    .unwrap();

    assert_eq!(recovered["ingestion"]["recorded"], json!(["F-1"]));
}

#[test]
fn failed_classification_attempt_rejects_corrupt_staging_and_retires_pass() {
    let workspace = Workspace::new("classification-corrupt-failure");
    let decisions = workspace.0.join("corrupt-decisions.json");
    let (manifest, scope, shard_manifest) =
        auto_approve_fixture_with_decisions(&workspace, &decisions);
    let result = prepare_next_classification_shards(
        &PrepareNextClassificationShardsOptions {
            shard_manifest_path: &shard_manifest,
            session_state: &workspace.0,
            output_directory: &workspace.0.join("corrupt-attempts"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            count: Some(NonZeroUsize::MIN),
            max_bytes: OUTPUT_LIMIT,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    let shard: Value = serde_json::from_slice(&fs::read(&shard_manifest).unwrap()).unwrap();
    fs::write(
        Path::new(shard["shards"][0]["stagingDecisionPath"].as_str().unwrap()),
        b"{corrupt",
    )
    .unwrap();
    let attempt_key = result["items"][0]["attemptName"].as_str().unwrap();

    let resolved = dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        attempt_key,
        DispatchState::Failed,
        None,
        &BatchClock,
    )
    .unwrap();

    assert_eq!(resolved["state"], "failed");
    assert_eq!(resolved["occupiedSlots"], 0);
    let ledger: Value = serde_json::from_slice(
        &fs::read(
            shard_manifest
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("dispatch-ledger.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let attempt = ledger["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|attempt| attempt["attemptKey"] == attempt_key)
        .unwrap();
    assert_eq!(attempt["state"], "failed");
    assert!(attempt["ingestionDiagnostic"].as_str().is_some());
    let retired = classification_shards::prepare(
        &workspace.0,
        &workspace.0.join("auto-approve-findings.json"),
        &decisions,
        &manifest,
        &scope,
        None,
        &workspace.0.join("auto-approve-classification"),
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &BatchClock,
    )
    .unwrap();
    assert_eq!(retired["passId"], "pass-002");
}

#[test]
fn classification_claim_names_include_pass_identity_across_nonempty_passes() {
    let workspace = Workspace::new("classification-pass-attempt-names");
    let decisions = workspace.0.join("multi-pass-decisions.json");
    let (manifest, scope, shard_manifest) =
        auto_approve_fixture_with_finding_count(&workspace, &decisions, 2);
    let first = prepare_next_classification_shards(
        &PrepareNextClassificationShardsOptions {
            shard_manifest_path: &shard_manifest,
            session_state: &workspace.0,
            output_directory: &workspace.0.join("multi-pass-attempts"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            count: Some(NonZeroUsize::MIN),
            max_bytes: OUTPUT_LIMIT,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    let shard: Value = serde_json::from_slice(&fs::read(&shard_manifest).unwrap()).unwrap();
    let staging = PathBuf::from(shard["shards"][0]["stagingDecisionPath"].as_str().unwrap());
    let draft = workspace.put(
        "multi-pass-partial.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "decisions": [{
                "findingId": "F-1",
                "decision": "auto-approved",
                "reason": "Policy match"
            }]
        }))
        .unwrap(),
    );
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        &staging,
        &draft,
        Some(&shard_manifest),
        Some("shard-001"),
        true,
        &BatchClock,
    )
    .unwrap();
    dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        first["items"][0]["attemptName"].as_str().unwrap(),
        DispatchState::Failed,
        None,
        &BatchClock,
    )
    .unwrap();
    classification_shards::prepare(
        &workspace.0,
        &workspace.0.join("auto-approve-findings.json"),
        &decisions,
        &manifest,
        &scope,
        None,
        &workspace.0.join("auto-approve-classification"),
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &BatchClock,
    )
    .unwrap();
    let pass2_manifest = workspace
        .0
        .join("auto-approve-classification/pass-002/manifest.json");
    let second = prepare_next_classification_shards(
        &PrepareNextClassificationShardsOptions {
            shard_manifest_path: &pass2_manifest,
            session_state: &workspace.0,
            output_directory: &workspace.0.join("multi-pass-attempts"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            count: Some(NonZeroUsize::MIN),
            max_bytes: OUTPUT_LIMIT,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();

    assert_eq!(
        first["items"][0]["attemptName"],
        "pass-001-shard-001-attempt-001"
    );
    assert_eq!(
        second["items"][0]["attemptName"],
        "pass-002-shard-001-attempt-001"
    );
}

#[test]
fn classification_budget_rejection_does_not_commit_claims() {
    let workspace = Workspace::new("classification-budget-rollback");
    let (_manifest, _scope, shard_manifest) = auto_approve_fixture(&workspace);
    let output_directory = workspace.0.join("budget-attempts");
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let mut executable = workspace.0.clone();
    for _ in 0..20 {
        executable.push("x".repeat(200));
    }
    let options = PrepareNextClassificationShardsOptions {
        shard_manifest_path: &shard_manifest,
        session_state: &workspace.0,
        output_directory: &output_directory,
        skill_root: &skill,
        executable: &executable,
        count: Some(NonZeroUsize::MIN),
        max_bytes: OUTPUT_LIMIT,
        expected_commit: None,
        expected_generation: None,
    };
    let prepared = prepare_next_classification_shards(&options, &BatchClock).unwrap();
    let boundary = serde_json::to_vec(&prepared)
        .unwrap()
        .len()
        .saturating_add(1);
    let retry_workspace = Workspace::new("classification-budget-rollback");
    let (_retry_manifest, _retry_scope, retry_shard_manifest) =
        auto_approve_fixture(&retry_workspace);
    let retry_output = retry_workspace.0.join("budget-attempts");
    let mut retry_executable = retry_workspace.0.clone();
    for _ in 0..20 {
        retry_executable.push("x".repeat(200));
    }
    let rejected = prepare_next_classification_shards(
        &PrepareNextClassificationShardsOptions {
            shard_manifest_path: &retry_shard_manifest,
            session_state: &retry_workspace.0,
            output_directory: &retry_output,
            skill_root: &skill,
            executable: &retry_executable,
            count: Some(NonZeroUsize::MIN),
            max_bytes: boundary.saturating_sub(1),
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap_err();
    assert!(rejected.to_string().contains("max-bytes"), "{rejected}");
    let ledger = dispatch_ledger::open_reconciled(
        DispatchPool::ClassificationShards,
        &retry_shard_manifest,
        &[],
        &BatchClock,
    )
    .unwrap();
    assert!(ledger.attempts.is_empty());
    assert_eq!(dispatch_ledger::capacity(&ledger)["occupiedSlots"], 0);
    assert!(
        fs::read_dir(&retry_output).is_err()
            || fs::read_dir(&retry_output).unwrap().all(|entry| !entry
                .unwrap()
                .file_type()
                .unwrap()
                .is_dir())
    );
}

#[test]
fn next_classification_batch_claims_bounded_unstarted_shards() {
    let workspace = Workspace::new("classification-next-batch");
    let decisions = workspace.0.join("next-decisions.json");
    let (_manifest, _scope, shard_manifest) =
        auto_approve_fixture_with_finding_count(&workspace, &decisions, 2);
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let result = prepare_next_classification_shards(
        &PrepareNextClassificationShardsOptions {
            shard_manifest_path: &shard_manifest,
            session_state: &workspace.0,
            output_directory: &workspace.0.join("next-classification-attempts"),
            skill_root: &skill,
            executable: &test_executable(&workspace),
            count: Some(NonZeroUsize::MIN),
            max_bytes: OUTPUT_LIMIT,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    assert_eq!(result["claimedCount"], 1);
    assert_eq!(result["passId"], "pass-001");
    assert_eq!(result["occupiedSlots"], 1);
    assert_eq!(result["availableSlots"], 15);
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_eq!(result["items"][0]["shardId"], "shard-001");

    let error = prepare_next_classification_shards(
        &PrepareNextClassificationShardsOptions {
            shard_manifest_path: &shard_manifest,
            session_state: &workspace.0,
            output_directory: &workspace.0.join("next-classification-attempts"),
            skill_root: &skill,
            executable: &test_executable(&workspace),
            count: Some(NonZeroUsize::MIN),
            max_bytes: OUTPUT_LIMIT,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
}

#[test]
fn classification_preparation_uses_refreshed_active_source_authority() {
    for direct in [false, true] {
        let workspace = Workspace::new(if direct {
            "classification-direct-source-refresh"
        } else {
            "classification-batch-source-refresh"
        });
        let (manifest_path, scope_path, shard_manifest_path) = auto_approve_fixture(&workspace);
        let historical_manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(historical_manifest["sourceGeneration"], json!(1));

        let source_path = workspace.0.join("review-source.json");
        let mut source: Value = serde_json::from_slice(&fs::read(&source_path).unwrap()).unwrap();
        source["generation"] = json!(2);
        fs::write(&source_path, serde_json::to_vec_pretty(&source).unwrap()).unwrap();

        let mut shard_manifest: Value =
            serde_json::from_slice(&fs::read(&shard_manifest_path).unwrap()).unwrap();
        shard_manifest["source"]["sourceGeneration"] = json!(2);
        let shard_manifest_bytes = serde_json::to_vec_pretty(&shard_manifest).unwrap();
        fs::write(&shard_manifest_path, &shard_manifest_bytes).unwrap();
        let active_path = shard_manifest_path
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("active-pass.json");
        let mut active: Value = serde_json::from_slice(&fs::read(&active_path).unwrap()).unwrap();
        active["manifestSha256"] = json!(bytes_hash(&shard_manifest_bytes));
        fs::write(&active_path, serde_json::to_vec_pretty(&active).unwrap()).unwrap();

        let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
        if direct {
            let result = create_assignment(
                &AssignmentOptions {
                    phase: "autoApprove",
                    session_state: &workspace.0,
                    scope_path: Some(&scope_path),
                    output_directory: &workspace.0.join("refreshed-direct-attempt"),
                    skill_root: &skill,
                    executable: &test_executable(&workspace),
                    manifest_path: Some(&manifest_path),
                    shard_manifest_path: Some(&shard_manifest_path),
                    shard_id: Some("shard-001"),
                    reviewer_id: None,
                    writeup_id: None,
                    filter_manifest_path: None,
                    group_id: None,
                    candidates_path: None,
                    cluster_index: None,
                    reviewer_directory: None,
                    context_path: None,
                    continuation_path: None,
                    resume: false,
                    repository_instructions: false,
                    include_pre_existing: false,
                },
                &BatchClock,
            )
            .unwrap();
            assert!(result["attemptName"].as_str().is_some());
        } else {
            let result = prepare_next_classification_shards(
                &PrepareNextClassificationShardsOptions {
                    shard_manifest_path: &shard_manifest_path,
                    session_state: &workspace.0,
                    output_directory: &workspace.0.join("refreshed-batch-attempts"),
                    skill_root: &skill,
                    executable: &test_executable(&workspace),
                    count: Some(NonZeroUsize::MIN),
                    max_bytes: OUTPUT_LIMIT,
                    expected_commit: None,
                    expected_generation: Some(2),
                },
                &BatchClock,
            )
            .unwrap();
            assert_eq!(result["claimedCount"], 1);
        }

        let retained: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(retained["sourceGeneration"], json!(1));
    }
}

#[test]
fn classification_replacement_advances_past_a_retained_attempt_ordinal_gap() {
    let workspace = Workspace::new("classification-replacement-ordinal-gap");
    let (manifest, scope, shard_manifest) = auto_approve_fixture(&workspace);
    let output_directory = workspace.0.join("ordinal-gap-attempts");
    fs::create_dir_all(output_directory.join("pass-001-shard-001-attempt-001")).unwrap();
    let prepared = prepare_next_classification_shards(
        &PrepareNextClassificationShardsOptions {
            shard_manifest_path: &shard_manifest,
            session_state: &workspace.0,
            output_directory: &output_directory,
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            count: Some(NonZeroUsize::MIN),
            max_bytes: OUTPUT_LIMIT,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    let initial_attempt = prepared["items"][0]["attemptName"].as_str().unwrap();
    assert_eq!(initial_attempt, "pass-001-shard-001-attempt-002");
    dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        initial_attempt,
        DispatchState::Failed,
        None,
        &BatchClock,
    )
    .unwrap();

    let replacement = create_assignment(
        &AssignmentOptions {
            phase: "autoApprove",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("ordinal-gap-replacement"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest),
            shard_manifest_path: Some(&shard_manifest),
            shard_id: Some("shard-001"),
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap();
    assert_eq!(replacement["attemptName"], "pass-001-shard-001-attempt-003");
    dispatch_ledger::bind(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        replacement["claimBatchId"].as_str().unwrap(),
        replacement["receiptSha256"].as_str().unwrap(),
        &[DispatchBinding {
            attempt_key: replacement["attemptName"].as_str().unwrap().to_owned(),
            agent_id: "agent-ordinal-gap".to_owned(),
            runtime_name: Some(replacement["attemptName"].as_str().unwrap().to_owned()),
        }],
        None,
        &BatchClock,
    )
    .unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "requires native file locks and threads")]
fn classification_claim_waits_for_the_active_pass_before_reserving() {
    let workspace = Workspace::new("classification-claim-lock-order");
    let (_manifest, _scope, shard_manifest) = auto_approve_fixture(&workspace);
    let active_path = shard_manifest
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("active-pass.json");
    let active = FileTransaction::open(&active_path, &BatchClock).unwrap();
    let (events, event_reader) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let worker = thread::spawn({
        let session = workspace.0.clone();
        let output = workspace.0.join("lock-order-attempts");
        move || {
            prepare_next_classification_shards(
                &PrepareNextClassificationShardsOptions {
                    shard_manifest_path: &shard_manifest,
                    session_state: &session,
                    output_directory: &output,
                    skill_root: &skill,
                    executable: &executable,
                    count: Some(NonZeroUsize::MIN),
                    max_bytes: OUTPUT_LIMIT,
                    expected_commit: None,
                    expected_generation: None,
                },
                &ContendedClock {
                    id: "classification claim",
                    events,
                    release: wait,
                    reported: Cell::new(false),
                },
            )
        }
    });
    assert!(matches!(
        event_reader.recv().unwrap(),
        ReadEvent::Waiting("classification claim")
    ));
    drop(active);
    release.send(()).unwrap();
    let claimed = worker.join().unwrap().unwrap();
    assert_eq!(claimed["claimedCount"], 1);
}

#[test]
fn auto_approve_assignments_require_active_shard_bindings() {
    let workspace = Workspace::new("auto-approve-shards");
    let (manifest, scope, shard_manifest) = auto_approve_fixture(&workspace);
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let options = AssignmentOptions {
        phase: "autoApprove",
        session_state: &workspace.0,
        scope_path: Some(&scope),
        output_directory: &workspace.0.join("auto-approve-attempt"),
        skill_root: &skill,
        executable: &executable,
        manifest_path: Some(&manifest),
        shard_manifest_path: Some(&shard_manifest),
        shard_id: Some("shard-001"),
        reviewer_id: None,
        writeup_id: None,
        filter_manifest_path: None,
        group_id: None,
        candidates_path: None,
        cluster_index: None,
        reviewer_directory: None,
        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };
    let result = create_assignment(&options, &BatchClock).unwrap();
    let assignment: Value =
        serde_json::from_slice(&fs::read(result["assignmentPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(assignment["shardId"], "shard-001");
    assert_eq!(
        Path::new(assignment["shardManifestPath"].as_str().unwrap()),
        fs::canonicalize(&shard_manifest).unwrap()
    );
    let prompt = collect(
        Path::new(result["assignmentPath"].as_str().unwrap()),
        "prompt",
    );
    assert!(prompt.contains(&format!(
        "MANIFEST_PATH: {}",
        assignment["manifestPath"].as_str().unwrap()
    )));
    assert!(prompt.contains("SHARD_ID: shard-001"));
    assert!(prompt.contains("STAGING_DECISION_PATH:"));
    assert!(prompt.contains("SHARD_MAX_LINE_BYTES:"));
    assert!(
        result["dispatchPrompt"]
            .as_str()
            .unwrap()
            .contains("(shard-001)")
    );

    let missing = AssignmentOptions {
        shard_manifest_path: None,
        shard_id: None,
        ..options
    };
    assert!(create_assignment(&missing, &BatchClock).is_err());

    let foreign_phase = AssignmentOptions {
        phase: "references",
        manifest_path: None,
        ..options
    };
    assert!(create_assignment(&foreign_phase, &BatchClock).is_err());

    let unknown_shard = AssignmentOptions {
        shard_id: Some("shard-999"),
        ..options
    };
    assert!(create_assignment(&unknown_shard, &BatchClock).is_err());

    let authorization_mismatch = AssignmentOptions {
        include_pre_existing: true,
        ..options
    };
    assert!(create_assignment(&authorization_mismatch, &BatchClock).is_err());

    let capture_path = workspace.put(
        "unexpected-context.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "platform": "gitHub",
            "repositoryUrl": "https://example.test/repo",
            "pullRequestUrl": "https://example.test/pr/1",
            "pullRequest": {
                "title": "Title",
                "description": "Body",
                "reviewedSourceCommit": "a".repeat(40),
                "reviewedMergeBaseCommit": "b".repeat(40),
                "isAuthoredBySelf": false
            },
            "reviewers": [],
            "revisions": [],
            "threads": []
        }))
        .unwrap(),
    );
    let unexpected_context = AssignmentOptions {
        context_path: Some(&capture_path),
        ..options
    };
    assert!(create_assignment(&unexpected_context, &BatchClock).is_err());

    let copied_manifest = workspace.0.join("copied-review-work-manifest.json");
    fs::copy(&manifest, &copied_manifest).unwrap();
    let mismatched_manifest = AssignmentOptions {
        manifest_path: Some(&copied_manifest),
        ..options
    };
    assert!(create_assignment(&mismatched_manifest, &BatchClock).is_err());

    let classification_output = workspace.0.join("auto-approve-classification");
    dispatch_ledger::resolve(
        DispatchPool::ClassificationShards,
        &shard_manifest,
        result["attemptName"].as_str().unwrap(),
        DispatchState::Failed,
        None,
        &BatchClock,
    )
    .unwrap();
    classification_shards::prepare(
        &workspace.0,
        &workspace.0.join("auto-approve-findings.json"),
        &workspace.0.join("auto-approve-decisions.json"),
        &manifest,
        &scope,
        None,
        &classification_output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &BatchClock,
    )
    .unwrap();
    let retired_pass = AssignmentOptions {
        output_directory: &workspace.0.join("retired-auto-approve-attempt"),
        ..options
    };
    assert!(create_assignment(&retired_pass, &BatchClock).is_err());

    let source_path = workspace.0.join("review-source.json");
    let mut source: Value = serde_json::from_slice(&fs::read(&source_path).unwrap()).unwrap();
    source["generation"] = json!(2);
    fs::write(&source_path, serde_json::to_vec(&source).unwrap()).unwrap();
    assert!(create_assignment(&options, &BatchClock).is_err());
}

#[test]
fn adjudicate_rejects_shard_selector_options_before_input_processing() {
    let workspace = Workspace::new("adjudicate-shard-selectors");
    let scope = workspace.put("scope.md", "scope");
    let shard_manifest = workspace.0.join("shard-manifest.json");
    let options = AssignmentOptions {
        phase: "adjudicate",
        session_state: &workspace.0,
        scope_path: Some(&scope),
        output_directory: &workspace.0.join("attempt"),
        skill_root: Path::new("."),
        executable: Path::new("."),
        manifest_path: None,
        shard_manifest_path: None,
        shard_id: None,
        reviewer_id: None,
        writeup_id: None,
        filter_manifest_path: None,
        group_id: None,
        candidates_path: None,
        cluster_index: None,
        reviewer_directory: None,
        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };

    for (shard_manifest_path, shard_id) in [
        (Some(shard_manifest.as_path()), Some("shard-001")),
        (Some(shard_manifest.as_path()), None),
        (None, Some("shard-001")),
    ] {
        let error = create_assignment(
            &AssignmentOptions {
                shard_manifest_path,
                shard_id,
                output_directory: &workspace.0.join(format!(
                    "attempt-{}-{}",
                    shard_manifest_path.is_some(),
                    shard_id.is_some()
                )),
                ..options
            },
            &TestClock,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("required only for auto-approval")
        );
    }
}

#[test]
fn assignment_reader_rejects_malformed_shard_id() {
    let workspace = Workspace::new("malformed-assignment-shard-id");
    let (manifest, scope, shard_manifest) = auto_approve_fixture(&workspace);
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let result = create_assignment(
        &AssignmentOptions {
            phase: "autoApprove",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("attempt"),
            skill_root: &skill,
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest),
            shard_manifest_path: Some(&shard_manifest),
            shard_id: Some("shard-001"),
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap();
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let mut record: Value = serde_json::from_slice(&fs::read(assignment).unwrap()).unwrap();
    record["shardId"] = json!("shard-0001");
    fs::write(assignment, serde_json::to_vec(&record).unwrap()).unwrap();

    assert!(read_document(assignment, "prompt", 0, &TestClock).is_err());
}

/// Creates one complete review work item with a pending writeup.
fn pending_writeup_fixture(workspace: &Workspace) -> (PathBuf, Value, PathBuf, String) {
    use std::num::NonZeroUsize;

    let source = workspace.put("source.rs", "fn main() {}");
    let file = json!({"path":source,"sizeBytes":12,"change":"modified"});
    let inventory = workspace.put(
        "inventory.json",
        serde_json::to_vec(&json!([file])).unwrap(),
    );
    let groups = workspace.put(
        "groups.json",
        serde_json::to_vec(&json!([{"groupId":"group-001","files":[file]}])).unwrap(),
    );
    let focus = workspace.0.join("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("focus.md"), "# Focus\n\nReview the code.").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.0.join("work"),
        None,
        Some(&workspace.0.join("artifacts")),
        NonZeroUsize::MIN,
        &BatchClock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let reviewer = manifest["reviewers"][0].clone();
    let reviewer_id = reviewer["reviewerId"].as_str().unwrap();
    let writeup_id = format!("{reviewer_id}-W1");
    let queue_path = PathBuf::from(reviewer["fileGroupQueuePath"].as_str().unwrap());
    fs::write(
        &queue_path,
        serde_json::to_vec(&json!({
            "schemaVersion":7,
            "kind":"fileGroups",
            "items":[],
            "inProgress":null,
            "completedGroupIds":reviewer["assignedGroupIds"],
            "assignedGroupIds":reviewer["assignedGroupIds"],
            "assessments":[{
                "groupId":"group-001",
                "path":source,
                "disposition":"reviewed",
                "scope":"",
                "reason":""
            }],
            "failure":null,
            "batchReceipts":[],
            "pendingWriteups":[{
                "writeupId":writeup_id,
                "groupId":"group-001",
                "assessment":"A pending finding.",
                "status":"pending",
                "findingId":null,
                "originalAssessmentSha256":"A".repeat(64)
            }],
            "repairWriteupIds":[writeup_id],
            "detectionStatus":"complete"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        manifest["focusAreaQueuePath"].as_str().unwrap(),
        serde_json::to_vec(&json!({
            "schemaVersion":2,
            "kind":"focusAreas",
            "items":[],
            "claimed":[]
        }))
        .unwrap(),
    )
    .unwrap();
    (manifest_path, manifest, queue_path, writeup_id)
}

/// Creates the confirmed-miss preparation needed by an initial focus-area owner.
fn focus_preparation(workspace: &Workspace, confirm_miss: bool) -> String {
    focus_preparation_with_user_scope(workspace, confirm_miss, false)
}

/// Creates a confirmed-miss preparation with a caller-selected snapshot scope.
fn focus_preparation_with_user_scope(
    workspace: &Workspace,
    confirm_miss: bool,
    user_instructions_only: bool,
) -> String {
    let source = workspace.0.join("is/aaaaaaaa");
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
            "aaaaaaaa",
            "is/aaaaaaaa",
            external.as_slice(),
            repository.as_ref(),
            &TestClock,
            |identity| {
                Ok(serde_json::to_vec(&json!({
                    "schemaVersion": 2,
                    "snapshotIdentity": identity,
                    "revisionId": "aaaaaaaa",
                    "sourceRelativeDir": "is/aaaaaaaa",
                    "sourceDirectory": fs::canonicalize(&source).unwrap(),
                    "mode": if user_instructions_only {
                        "UserInstructionsOnly"
                    } else {
                        "AllInstructions"
                    },
                    "roots": external.as_slice(),
                    "externalFileCount": external.as_ref().map_or(0, |root| root.file_count),
                    "repositoryRoot": repository,
                    "repositoryFileCount": repository.as_ref().map_or(0, |root| root.file_count),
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

#[test]
fn status_summary_uses_camel_case_item_id() {
    let document = json!({
        "kind": "statusSummary",
        "stage": "scopeVerificationFinalizer",
        "outcome": "verifiedClean",
        "itemId": "group-1"
    });
    let parsed: ValidatedOutcome = serde_json::from_value(document).unwrap();
    assert_eq!(serde_json::to_value(parsed).unwrap()["itemId"], "group-1");

    let error = serde_json::from_value::<ValidatedOutcome>(json!({
        "kind": "statusSummary",
        "stage": "scopeVerificationFinalizer",
        "outcome": "verifiedClean",
        "item_id": "group-1"
    }))
    .unwrap_err();
    assert!(error.to_string().contains("unknown field"));

    let batch = serde_json::from_value::<ValidatedOutcome>(json!({
        "kind": "leafBatch",
        "batchManifestPath": "/state/batch.manifest.json",
        "batchManifestSha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "generationId": "generation-1",
        "stage": "scopeVerificationShard",
        "outcome": "completed",
        "completedCount": 2,
        "needsRepairCount": 1
    }))
    .unwrap();
    let batch = serde_json::to_value(batch).unwrap();
    assert_eq!(batch["batchManifestPath"], "/state/batch.manifest.json");
    assert_eq!(batch["completedCount"], 2);
}

#[test]
fn leaf_batch_continuation_rejects_undrained_dispatch_journal() {
    let workspace = Workspace::new("leaf-batch-undrained-continuation");
    let scope = workspace.put("scope.md", "Review the repository.");
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = std::env::current_exe().unwrap();
    let (preparation_identity, generation) = active_focus_generation(&workspace);
    let state = Path::new(&generation.session_state);
    fs::create_dir_all(state.join("focus-area-parts")).unwrap();
    fs::create_dir_all(state.join("instruction-set-raw")).unwrap();
    fs::create_dir_all(state.join("instruction-set-source")).unwrap();
    fs::write(
        state.join("instruction-set-source/guide.md"),
        "# Guide\n\nKeep this.\n",
    )
    .unwrap();
    fs::write(
        state.join("instruction-set-raw/guide.md"),
        "# Guide\n\nKeep this.\n",
    )
    .unwrap();
    fs::write(
        state.join("focus-area-expansion-status.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "state": "Unknown",
            "references": [{
                "id": "ref-1",
                "uri": "file:///guide.md",
                "referrers": [{
                    "parentId": null,
                    "source": {
                        "root": "instruction-set-source",
                        "path": "guide.md",
                        "startLine": 1,
                        "endLine": 1
                    },
                    "scope": "whole document",
                    "declarations": []
                }],
                "state": "Pending",
                "outputs": [],
                "error": null
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let assignment_path = workspace.put(
        "leaf.assignment.json",
        serde_json::to_vec(&ChapterCategorizationAssignment {
            schema_version: 2,
            skill_root: skill.to_string_lossy().into_owned(),
            executable: executable.to_string_lossy().into_owned(),
            error_recovery_path: skill
                .join("error-recovery.md")
                .to_string_lossy()
                .into_owned(),
            generation_id: generation.generation_id.clone(),
            preparation_state: state.to_string_lossy().into_owned(),
            worker_id: "worker-1".to_owned(),
            output_part_path: state
                .join("focus-area-parts/worker-1.json")
                .to_string_lossy()
                .into_owned(),
            source_snapshot_path: state
                .join("instruction-source-snapshot.json")
                .to_string_lossy()
                .into_owned(),
            expansion_manifest_path: state
                .join("focus-area-expansion-status.json")
                .to_string_lossy()
                .into_owned(),
            format_guide_path: skill
                .join("focus-area-format.md")
                .to_string_lossy()
                .into_owned(),
            map_schema_path: skill
                .join("schemas/focus-area-map.schema.json")
                .to_string_lossy()
                .into_owned(),
            validate_map_recipe_path: skill
                .join("pwsh-calls/validate-focus-area-map.md")
                .to_string_lossy()
                .into_owned(),
            chapters: vec![CategorizationChapterSpec {
                chapter_id: "chapter-1".to_owned(),
                source_path: "guide.md".to_owned(),
                start_line: NonZeroU64::MIN,
                end_line: NonZeroU64::new(3).unwrap(),
                content_span: Span {
                    root: "instruction-set-raw".to_owned(),
                    path: "guide.md".to_owned(),
                    start_line: 1,
                    end_line: 3,
                },
                canonical_sources: Some(vec![Span {
                    root: "instruction-set-source".to_owned(),
                    path: "guide.md".to_owned(),
                    start_line: 1,
                    end_line: 3,
                }]),
                requires_explicit_source_mapping: false,
                frontmatter_span: None,
                structural_preamble_span: None,
                extracted_apply_to_globs: Vec::new(),
                necessary_path_scope_candidate: None,
                known_reference_alternatives: vec![KnownReferenceAlternative {
                    origins: vec!["file:///guide.md".to_owned()],
                    declarations: Vec::new(),
                    scope: "whole document".to_owned(),
                }],
                expanded_only: false,
            }],
        })
        .unwrap(),
    );
    let paths = workspace.put(
        "leaf-batch-paths.json",
        serde_json::to_vec(&json!([assignment_path.to_string_lossy()])).unwrap(),
    );
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: state,
            stage: FocusAreaLeafBatchStage::ChapterCategorization,
            skill_root: &skill,
            executable: &executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &TestClock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    let manifest_bytes = fs::read(&manifest_path).unwrap();
    let intent = focus_area_leaf::record_focus_area_leaf_dispatch(
        state,
        &manifest_path,
        "worker-1",
        "intent",
        None,
        None,
        None,
        &TestClock,
    )
    .unwrap();
    let token = intent["attemptToken"].as_str().unwrap();
    let continuation_value = json!({
        "schemaVersion": 2,
        "preparationIdentity": preparation_identity,
        "generationId": generation.generation_id,
        "preparationState": generation.session_state,
        "sourceSnapshotPath": state.join("instruction-source-snapshot.json"),
        "continuationStage": "chapterCategorization",
        "validatedOutcome": {
            "kind": "leafBatch",
            "batchManifestPath": manifest_path,
            "batchManifestSha256": bytes_hash(&manifest_bytes),
            "generationId": generation.generation_id,
            "stage": "chapterCategorization",
            "outcome": "completed",
            "completedCount": 0,
            "needsRepairCount": 0
        }
    });
    let continuation = workspace.put(
        "drained-continuation.json",
        serde_json::to_vec(&continuation_value).unwrap(),
    );
    let error = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "focusAreas",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("undrained-replacement"),
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: Some(&continuation),
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("ownership has not drained"));

    focus_area_leaf::record_focus_area_leaf_dispatch(
        state,
        &manifest_path,
        "worker-1",
        "acknowledge",
        Some(token),
        Some("agent-1"),
        None,
        &TestClock,
    )
    .unwrap();
    focus_area_leaf::record_focus_area_leaf_dispatch(
        state,
        &manifest_path,
        "worker-1",
        "resolve",
        Some(token),
        Some("agent-1"),
        Some("completed"),
        &TestClock,
    )
    .unwrap();
    let mut incomplete_continuation = continuation_value;
    incomplete_continuation["validatedOutcome"]["completedCount"] = json!(1);
    let incomplete_continuation = workspace.put(
        "incomplete-continuation.json",
        serde_json::to_vec(&incomplete_continuation).unwrap(),
    );
    assert!(
        create_assignment(
            &AssignmentOptions {
                shard_manifest_path: None,
                shard_id: None,
                phase: "focusAreas",
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &workspace.0.join("read-only-replacement"),
                skill_root: &skill,
                executable: &executable,
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
                context_path: None,
                continuation_path: Some(&incomplete_continuation),
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &TestClock,
        )
        .is_err()
    );
    fs::write(
        state.join("focus-area-parts/worker-1.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "categories": [{
                "id": "category-1",
                "title": "Category 1"
            }],
            "chapters": [{
                "id": "chapter-1",
                "categoryId": "category-1",
                "content": {
                    "root": "instruction-set-raw",
                    "path": "guide.md",
                    "startLine": 1,
                    "endLine": 3
                },
                "sources": [{
                    "root": "instruction-set-source",
                    "path": "guide.md",
                    "startLine": 1,
                    "endLine": 3
                }],
                "applicability": [{
                    "effectiveScope": "whole document",
                    "declarations": [],
                    "origins": [],
                    "uncertainties": []
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let replacement = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "focusAreas",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("valid-replacement"),
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: Some(&incomplete_continuation),
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();
    assert!(Path::new(replacement["assignmentPath"].as_str().unwrap()).exists());
    let dispatch_path = manifest_path.with_file_name(
        manifest_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace(".manifest.json", ".dispatch.json"),
    );
    let dispatch: Value = serde_json::from_slice(&fs::read(dispatch_path).unwrap()).unwrap();
    assert_eq!(dispatch["items"][0]["state"], "completed");
}

/// Uses the actual skill tree while keeping every output in the test workspace.
fn create(workspace: &Workspace, phase: &str, scope: &Path) -> Value {
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(workspace);
    create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,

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

/// Creates a Stage 2 assignment with explicit source expectations.
fn create_stage_two_assignment(
    workspace: &Workspace,
    output_name: &str,
    continuation_path: Option<&Path>,
    repository_instructions: bool,
    expected_commit: Option<&str>,
    expected_generation: Option<u64>,
) -> Result<Value, AppError> {
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(workspace);
    create_assignment_with_expectations(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "focusAreasStage2",
            session_state: &workspace.0,
            scope_path: None,
            output_directory: &workspace.0.join(output_name),
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path,
            resume: false,
            repository_instructions,
            include_pre_existing: false,
        },
        expected_commit,
        expected_generation,
        &TestClock,
    )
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
    let reader = if cfg!(windows) {
        format!(
            "& '{}' workflow worker-document --assignment-path '{}' --all",
            executable_text.replace('\'', "''"),
            path.replace('\'', "''")
        )
    } else {
        format!(
            "'{}' workflow worker-document --assignment-path '{}' --all",
            executable_text.replace('\'', "'\\''"),
            path.replace('\'', "'\\''")
        )
    };
    assert!(dispatch.lines().any(|line| line == reader));
    assert_eq!(dispatch.lines().count(), 3);
    assert!(dispatch.contains("--all"));
    assert!(!dispatch.contains("#Requires -Version 7.6"));
    assert!(!dispatch.contains("Set-StrictMode"));
    assert!(dispatch.contains("complete: true"));
    assert!(dispatch.contains("execute prompt.md"));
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
    assert!(prompt.contains("read-spill --path <descriptor.path> --offset <offset>"));
    assert!(prompt.contains("Read ordinary files with native view tools"));
    assert!(prompt.contains("Review orchestration, publication, and human decision gates"));
    assert!(prompt.contains("Internal nested work uses the runtime task tool only"));
    assert!(prompt.contains("Never call create_session"));
    assert!(!prompt.contains("NESTED_TASK_DISPATCH_REQUIRED"));
    assert!(prompt.contains(&format!("SS_AI_EXECUTABLE: {executable_text}")));
    assert!(!prompt.contains("{{SKILL_ROOT}}"));
}

#[test]
fn worker_document_records_first_activity_once() {
    let workspace = Workspace::new("first-activity");
    let scope = workspace.put("scope.md", "scope");
    let result = create(&workspace, "fileGroups", &scope);
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let first = "2026-12-16T12:00:00Z".parse().unwrap();
    let later = "2026-12-16T12:05:00Z".parse().unwrap();
    read_documents(assignment, None, 0, OUTPUT_LIMIT, &ActivityClock(first)).unwrap();
    read_documents(assignment, None, 0, OUTPUT_LIMIT, &ActivityClock(later)).unwrap();
    let diagnostics = read_diagnostics(
        &workspace.0.join("attempt O'Brien/input-diagnostics.json"),
        &TestClock,
    )
    .unwrap();
    assert_eq!(diagnostics["firstActivityAtUtc"], "2026-12-16T12:00:00Z");
    assert_eq!(diagnostics["counts"]["documentReadCalls"], 2);
}

#[test]
fn writeup_assignment_quotes_shell_paths_and_binds_context() {
    let workspace = Workspace::new("writeup quoting O'Brien");
    let (manifest_path, mut manifest, queue_path, writeup_id) = pending_writeup_fixture(&workspace);
    let reviewer_id = manifest["reviewers"][0]["reviewerId"]
        .as_str()
        .unwrap()
        .to_owned();
    let scope = PathBuf::from(manifest["scopePath"].as_str().unwrap());
    let queue = workspace.0.join("review queue O'Brien.json");
    fs::rename(queue_path, &queue).unwrap();
    manifest["reviewers"][0]["fileGroupQueuePath"] = json!(queue);
    let artifact_path = PathBuf::from(manifest["reviewers"][0]["artifactPath"].as_str().unwrap());
    let artifact = workspace.0.join("finding artifact O'Brien.json");
    fs::rename(artifact_path, &artifact).unwrap();
    manifest["reviewers"][0]["artifactPath"] = json!(artifact);
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let context = workspace.put(
        "PR context O'Brien.json",
        include_bytes!("../../../tests/fixtures/ss-review-query-capture.json"),
    );
    let executable = workspace.0.join("bin O'Brien").join("ss-ai");
    let result = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "writeup",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("writeup output O'Brien"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &executable,
            manifest_path: Some(&manifest_path),
            reviewer_id: Some(&reviewer_id),
            writeup_id: Some(&writeup_id),
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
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
fn writeup_assignment_rejects_duplicate_workflow_data_documents() {
    let workspace = Workspace::new("duplicate-workflow-data");
    let (manifest_path, manifest, _queue_path, writeup_id) = pending_writeup_fixture(&workspace);
    let reviewer_id = manifest["reviewers"][0]["reviewerId"].as_str().unwrap();
    let result = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "writeup",
            session_state: &workspace.0,
            scope_path: Some(Path::new(manifest["scopePath"].as_str().unwrap())),
            output_directory: &workspace.0.join("writeup-attempt"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest_path),
            reviewer_id: Some(reviewer_id),
            writeup_id: Some(&writeup_id),
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();
    let assignment_path = Path::new(result["assignmentPath"].as_str().unwrap());
    let mut assignment: Value =
        serde_json::from_slice(&fs::read(assignment_path).unwrap()).unwrap();
    let documents = assignment["documents"].as_array_mut().unwrap();
    let mut workflow_data = documents
        .iter()
        .find(|document| document["id"] == "prompt")
        .unwrap()
        .clone();
    workflow_data["id"] = json!("workflowData");
    // Workflow data remains optional for writeups, including when present exactly once.
    documents.push(workflow_data.clone());
    fs::write(assignment_path, serde_json::to_vec(&assignment).unwrap()).unwrap();
    assert!(read_document(assignment_path, "workflowData", 0, &TestClock).is_ok());

    let documents = assignment["documents"].as_array_mut().unwrap();
    documents.push(workflow_data);
    fs::write(assignment_path, serde_json::to_vec(&assignment).unwrap()).unwrap();
    assert!(read_document(assignment_path, "workflowData", 0, &TestClock).is_err());
}

/// Materializes the durable queues required before direct reviewer reservation.
fn prepare_direct_reviewer_queues(manifest_path: &Path) {
    let manifest: Value = serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
    let reviewer = &manifest["reviewers"][0];
    let groups: Vec<Value> =
        serde_json::from_slice(&fs::read(manifest["fileGroupsPath"].as_str().unwrap()).unwrap())
            .unwrap();
    fs::write(
        manifest["focusAreaQueuePath"].as_str().unwrap(),
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "kind": "focusAreas",
            "items": [{"reviewerId": reviewer["reviewerId"]}],
            "claimed": []
        }))
        .unwrap(),
    )
    .unwrap();
    let assigned = reviewer["assignedGroupIds"]
        .as_array()
        .unwrap()
        .iter()
        .collect::<HashSet<_>>();
    let items = groups
        .into_iter()
        .filter(|group| assigned.contains(&group["groupId"]))
        .collect::<Vec<_>>();
    fs::write(
        reviewer["fileGroupQueuePath"].as_str().unwrap(),
        serde_json::to_vec(&json!({
            "schemaVersion": 7,
            "kind": "fileGroups",
            "detectionStatus": "open",
            "assignedGroupIds": reviewer["assignedGroupIds"],
            "items": items,
            "inProgress": null,
            "completedGroupIds": [],
            "assessments": [],
            "failure": null,
            "batchReceipts": [],
            "pendingWriteups": [],
            "repairWriteupIds": []
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn schema_version_two_assignment_is_strictly_rejected() {
    let workspace = Workspace::new("schema-v2");
    let scope = workspace.put("scope.md", "scope");
    let created = create(&workspace, "references", &scope);
    let assignment_path = PathBuf::from(created["assignmentPath"].as_str().unwrap());
    let mut assignment: Value =
        serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
    assignment["schemaVersion"] = json!(2);
    let incompatible = serde_json::to_vec(&assignment).unwrap();
    fs::write(&assignment_path, &incompatible).unwrap();

    assert!(read_document(&assignment_path, "prompt", 0, &TestClock).is_err());
    assert_eq!(fs::read(&assignment_path).unwrap(), incompatible);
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
        "repositoryRoot": fs::canonicalize(&workspace.0).unwrap(),
        "sourceGeneration": 1,
        "reviewers": [{
            "reviewerId": "focus-001", "focusAreaId": "focus-001",
            "focusArea": focus, "shardIndex": 1, "shardCount": 1,
            "assignedGroupIds": ["group-001", "group-002"],
            "fileGroupQueuePath": queue, "dispatch": "review", "artifactPath": artifact
        }]
    });
    let manifest = workspace.put("manifest.json", serde_json::to_vec(&manifest).unwrap());
    prepare_direct_reviewer_queues(&manifest);
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let common = fs::read_to_string(skill.join("workflow-data.md")).unwrap();
    let guides = [
        "data-guides/file-groups.md",
        "data-guides/focus-areas.md",
        "data-guides/review-coverage.md",
    ];
    let source = workspace.0.join("is/aaaaaaaa");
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
            "aaaaaaaa",
            "is/aaaaaaaa",
            &[],
            None,
            &TestClock,
            |identity| {
                Ok(serde_json::to_vec(&json!({
                    "schemaVersion": 2,
                    "snapshotIdentity": identity,
                    "revisionId": "aaaaaaaa",
                    "sourceRelativeDir": "is/aaaaaaaa",
                    "sourceDirectory": fs::canonicalize(&source).unwrap(),
                    "mode": "UserInstructionsOnly",
                    "roots": [],
                    "externalFileCount": 0,
                    "repositoryFileCount": 0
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
                shard_manifest_path: None,
                shard_id: None,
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
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,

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
        assert!(dispatch.lines().count() <= 6, "{phase}");
        assert!(dispatch.contains("--all"), "{phase}");
        assert!(
            !dispatch.contains("NESTED_TASK_DISPATCH_REQUIRED"),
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
            assert!(!dispatch.contains("write_agent"));
            assert!(!dispatch.contains("ss-review-prep-nested"));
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
        "schemaVersion":3,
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
            "repositoryRoot": fs::canonicalize(&workspace.0).unwrap(),
            "sourceGeneration": 1,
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
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,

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

    assert!(dispatch.lines().count() <= 6);
    let prompt = collect(
        Path::new(result["assignmentPath"].as_str().unwrap()),
        "prompt",
    );
    assert!(prompt.contains("Retain first recovery paragraph."));
    assert!(prompt.contains("A corrected local read may be retried."));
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
            "repositoryRoot": fs::canonicalize(&workspace.0).unwrap(),
            "sourceGeneration": 1,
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
    prepare_direct_reviewer_queues(&manifest);
    fs::rename(
        &mutable_overview,
        workspace.0.join("moved-mutable-overview.md"),
    )
    .unwrap();

    let result = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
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
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,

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
        !result["dispatchPrompt"]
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
    let source = workspace.0.join("is/aaaaaaaa");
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
            "aaaaaaaa",
            "is/aaaaaaaa",
            std::slice::from_ref(&external),
            Some(&repository),
            &TestClock,
            |identity| {
                Ok(serde_json::to_vec(&json!({
                    "schemaVersion": 2,
                    "snapshotIdentity": identity,
                    "revisionId": "aaaaaaaa",
                    "sourceRelativeDir": "is/aaaaaaaa",
                    "sourceDirectory": fs::canonicalize(&source).unwrap(),
                    "mode": "AllInstructions",
                    "roots": [external],
                    "externalFileCount": external.file_count,
                    "repositoryRoot": repository,
                    "repositoryFileCount": repository.file_count,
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
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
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
            "schemaVersion": 2,
            "preparationIdentity": preparation_identity,
            "generationId": generation.generation_id,
            "preparationState": continuation_state,
            "sourceSnapshotPath": continuation_state.join("instruction-source-snapshot.json"),
            "continuationStage": "publication",
            "validatedOutcome": {
                "kind": "statusSummary",
                "stage": "publication",
                "outcome": "completed",
                "itemId": "publication"
            }
        }))
        .unwrap(),
    );
    let result = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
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
    assert!(prompt.contains("Do not copy ready item IDs"));
    assert!(prompt.contains("continuationGate"));
    assert!(prompt.contains("batch manifest path and SHA-256 digest"));
    assert!(prompt.contains("pages validate-focus-area-leaf-batch from that manifest"));
    assert!(!prompt.contains("synchronous continuation gate"));
    assert!(dispatch.contains("Bounded 'focusAreas' task"));
    assert!(dispatch.lines().count() <= 6);
    assert!(!dispatch.contains("NESTED_TASK_DISPATCH_REQUIRED"));
    assert!(!dispatch.contains("synchronous continuation gate"));
    for retained in [
        preparation_identity.as_str(),
        generation.generation_id.as_str(),
        continuation_state.to_str().unwrap(),
        "publication",
        "\"outcome\": \"completed\"",
    ] {
        assert!(prompt.contains(retained), "{retained}");
    }
    assert!(prompt.contains(
        "Consume validatedOutcome and resume directly at continuationStage in preparationState"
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
        prepare_source(
            &PrepareSourceOptions {
                worktree_root_override: None,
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
            &NativeProcess::new(&session),
            &TestClock,
        )
        .unwrap();
        let preparation = {
            let _operation = ResourceLock::open(
                &session.join("focus-area-cache-operation"),
                LockMode::Exclusive,
                &TestClock,
            )
            .unwrap();
            let identity = focus_area_generation::bind_restore_locked(
                &session,
                Path::new(&first.source_directory),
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
                shard_manifest_path: None,
                shard_id: None,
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
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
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
    let source = workspace.0.join("is/aaaaaaaa");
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
            "aaaaaaaa",
            "is/aaaaaaaa",
            &[],
            None,
            &TestClock,
            |identity| {
                Ok(serde_json::to_vec(&json!({
                    "schemaVersion": 2,
                    "snapshotIdentity": identity,
                    "revisionId": "aaaaaaaa",
                    "sourceRelativeDir": "is/aaaaaaaa",
                    "sourceDirectory": fs::canonicalize(&source).unwrap(),
                    "mode": "UserInstructionsOnly",
                    "roots": [],
                    "externalFileCount": 0,
                    "repositoryFileCount": 0
                }))?)
            },
        )
        .unwrap();
        focus_area_generation::bind_restore_locked(&workspace.0, &source, None, &TestClock).unwrap()
    };
    let active_path = workspace.0.join("focus-area-generation.json");
    let mut active: Value = serde_json::from_slice(&fs::read(&active_path).unwrap()).unwrap();
    active["restoreStatus"] = json!("hit");
    active["publicationRevisionId"] = json!("c-01234567");
    active["publicationRelativeDir"] = json!("fa/c-01234567");
    active["hitReceipt"] = json!("0".repeat(64));
    fs::write(active_path, serde_json::to_vec(&active).unwrap()).unwrap();

    let assignment_error = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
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
        "schemaVersion": 2,
        "preparationIdentity": preparation_identity,
        "generationId": generation.generation_id,
        "preparationState": generation.session_state,
        "sourceSnapshotPath": Path::new(&generation.session_state).join("instruction-source-snapshot.json"),
        "continuationStage": "publication",
        "validatedOutcome": {
            "kind": "statusSummary",
            "stage": "publication",
            "outcome": "completed",
            "itemId": "publication"
        }
    });
    let invalid_states = [
        {
            let mut state = valid.clone();
            state["schemaVersion"] = json!(1);
            state
        },
        {
            let mut state = valid.clone();
            state.as_object_mut().unwrap().remove("generationId");
            state
        },
        json!({
            "schemaVersion": 2,
            "preparationIdentity": " ",
            "generationId": generation.generation_id,
            "preparationState": generation.session_state,
            "sourceSnapshotPath": Path::new(&generation.session_state).join("instruction-source-snapshot.json"),
            "continuationStage": "publication",
            "validatedOutcome": {"kind":"statusSummary","stage":"publication","outcome":"completed","itemId":"publication"}
        }),
        json!({
            "schemaVersion": 2,
            "preparationIdentity": preparation_identity,
            "generationId": generation.generation_id,
            "preparationState": "relative-preparation-state",
            "sourceSnapshotPath": Path::new(&generation.session_state).join("instruction-source-snapshot.json"),
            "continuationStage": "publication",
            "validatedOutcome": {"kind":"statusSummary","stage":"publication","outcome":"completed","itemId":"publication"}
        }),
        json!({
            "schemaVersion": 2,
            "preparationIdentity": preparation_identity,
            "generationId": generation.generation_id,
            "preparationState": generation.session_state,
            "sourceSnapshotPath": Path::new(&generation.session_state).join("instruction-source-snapshot.json"),
            "continuationStage": "publication",
            "validatedOutcome": " "
        }),
        {
            let mut state = valid.clone();
            state["sourceMappings"] = json!({});
            state
        },
        {
            let mut state = valid;
            state["validatedOutcome"]["itemId"] = json!("x".repeat(129));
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
                    shard_manifest_path: None,
                    shard_id: None,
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
                    candidates_path: None,
                    cluster_index: None,
                    reviewer_directory: None,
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
    assert_eq!(valid["schemaVersion"], 4);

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
    let source = workspace.0.join("is/aaaaaaaa");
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
                shard_manifest_path: None,
                shard_id: None,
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
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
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
                shard_manifest_path: None,
                shard_id: None,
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
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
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
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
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
    assert_eq!(assignment["schemaVersion"], 4);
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
    assert!(
        result["dispatchPrompt"]
            .as_str()
            .unwrap()
            .contains("Bounded 'focusAreasStage2' task")
    );
    assert!(
        !result["dispatchPrompt"]
            .as_str()
            .unwrap()
            .contains("spawn subagents")
    );
}

#[test]
fn user_only_stage_two_accepts_initial_assignment_without_review_source() {
    let workspace = Workspace::new_without_source("stage-two-user-only-cold-miss");
    let source = workspace.0.join("instruction-set-source/external/example");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("user.instructions.md"),
        "Use the configured guidance.\n",
    )
    .unwrap();
    focus_preparation_with_user_scope(&workspace, true, true);

    let result =
        create_stage_two_assignment(&workspace, "user-only-initial", None, false, None, None)
            .unwrap();
    assert!(result["source"].is_null());
    let assignment_path = Path::new(result["assignmentPath"].as_str().unwrap());
    let assignment: Value = serde_json::from_slice(&fs::read(assignment_path).unwrap()).unwrap();
    assert!(assignment["sourceRoot"].is_null());
    assert!(assignment["sourceGeneration"].is_null());
    assert!(assignment["pinnedCommit"].is_null());
    let prompt = collect(assignment_path, "prompt");
    assert!(!prompt.contains("SOURCE_ROOT:"));
    assert!(!prompt.contains("SOURCE_GENERATION:"));
    assert!(prompt.contains(
        "No repository source checkout is attached to this user-instructions-only assignment."
    ));
}

#[test]
fn user_only_stage_two_continuation_accepts_assignment_without_review_source() {
    let workspace = Workspace::new_without_source("stage-two-user-only-continuation");
    let source = workspace.0.join("instruction-set-source/external/example");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("user.instructions.md"),
        "Use the configured guidance.\n",
    )
    .unwrap();
    let identity = focus_preparation_with_user_scope(&workspace, true, true);
    let generation = focus_area_generation::begin(&workspace.0, &identity, &TestClock).unwrap();
    let continuation = workspace.put(
        "stage-two-user-only-continuation.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "preparationIdentity": identity,
            "generationId": generation.generation_id,
            "preparationState": generation.session_state,
            "sourceSnapshotPath": Path::new(&generation.session_state)
                .join("instruction-source-snapshot.json"),
            "continuationStage": "publication",
            "validatedOutcome": {
                "kind": "statusSummary",
                "stage": "publication",
                "outcome": "completed",
                "itemId": "publication"
            }
        }))
        .unwrap(),
    );

    let result = create_stage_two_assignment(
        &workspace,
        "user-only-recovered",
        Some(&continuation),
        false,
        None,
        None,
    )
    .unwrap();
    assert!(result["source"].is_null());
    _ = collect(
        Path::new(result["assignmentPath"].as_str().unwrap()),
        "prompt",
    );
}

#[test]
fn stage_two_without_source_rejects_non_user_only_snapshot() {
    let workspace = Workspace::new("stage-two-missing-source-boundaries");
    focus_preparation(&workspace, true);
    fs::remove_file(workspace.0.join("review-source.json")).unwrap();

    let error = create_stage_two_assignment(&workspace, "non-user-only", None, false, None, None)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Review source record is missing")
    );
}

#[test]
fn stage_two_user_only_without_source_rejects_source_expectations() {
    let workspace = Workspace::new_without_source("stage-two-user-only-source-expectations");
    let source = workspace.0.join("instruction-set-source/external/example");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("user.instructions.md"), "User guidance.\n").unwrap();
    focus_preparation_with_user_scope(&workspace, true, true);

    create_stage_two_assignment(
        &workspace,
        "eligible-without-source",
        None,
        false,
        None,
        None,
    )
    .unwrap();
    for (name, commit, generation) in [
        ("expected-commit", Some("a".repeat(40)), None),
        ("expected-generation", None, Some(1)),
    ] {
        let error = create_stage_two_assignment(
            &workspace,
            name,
            None,
            false,
            commit.as_deref(),
            generation,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Review source record is missing")
        );
    }
}

#[test]
fn stage_two_user_only_without_source_rejects_repository_instructions() {
    let workspace = Workspace::new_without_source("stage-two-repository-instructions");
    let source = workspace.0.join("instruction-set-source/external/example");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("user.instructions.md"), "User guidance.\n").unwrap();
    focus_preparation_with_user_scope(&workspace, true, true);

    create_stage_two_assignment(
        &workspace,
        "eligible-without-repository-instructions",
        None,
        false,
        None,
        None,
    )
    .unwrap();
    let error = create_stage_two_assignment(
        &workspace,
        "repository-instructions",
        None,
        true,
        None,
        None,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Review source record is missing")
    );
}

#[test]
fn stage_two_user_only_with_source_rejects_mismatched_source_expectations() {
    let workspace = Workspace::new("stage-two-source-expectation-mismatch");
    let source = workspace.0.join("instruction-set-source/external/example");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("user.instructions.md"), "User guidance.\n").unwrap();
    focus_preparation_with_user_scope(&workspace, true, true);

    create_stage_two_assignment(&workspace, "present-source", None, false, None, None).unwrap();
    let commit_error = create_stage_two_assignment(
        &workspace,
        "mismatched-commit",
        None,
        false,
        Some(&"a".repeat(40)),
        None,
    )
    .unwrap_err();
    assert!(
        commit_error
            .to_string()
            .contains("Review source does not match the expected commit")
    );
    let generation_error = create_stage_two_assignment(
        &workspace,
        "mismatched-generation",
        None,
        false,
        None,
        Some(2),
    )
    .unwrap_err();
    assert!(
        generation_error
            .to_string()
            .contains("Review source does not match the expected generation")
    );
}

#[test]
fn stage_two_preserves_present_source_and_rejects_corrupt_source() {
    let workspace = Workspace::new("stage-two-present-source");
    let source = workspace.0.join("instruction-set-source/external/example");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("user.instructions.md"), "User guidance.\n").unwrap();
    focus_preparation_with_user_scope(&workspace, true, true);

    let result =
        create_stage_two_assignment(&workspace, "present-source", None, false, None, None).unwrap();
    let assignment: Value =
        serde_json::from_slice(&fs::read(result["assignmentPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert!(assignment["sourceRoot"].is_string());
    assert_eq!(assignment["sourceGeneration"], 1);

    fs::write(workspace.0.join("review-source.json"), "{ invalid").unwrap();
    let error = create_stage_two_assignment(&workspace, "corrupt-source", None, false, None, None)
        .unwrap_err();
    assert!(
        !error
            .to_string()
            .contains("Review source record is missing")
    );
}

#[test]
fn persisted_assignment_rejects_partial_or_phase_ineligible_null_source() {
    let workspace = Workspace::new_without_source("assignment-null-source-validation");
    focus_preparation_with_user_scope(&workspace, true, true);
    let result =
        create_stage_two_assignment(&workspace, "nullable-source", None, false, None, None)
            .unwrap();
    let assignment_path = Path::new(result["assignmentPath"].as_str().unwrap());
    let valid: Value = serde_json::from_slice(&fs::read(assignment_path).unwrap()).unwrap();
    for invalid in [
        {
            let mut value = valid.clone();
            value["sourceGeneration"] = json!(1);
            value
        },
        {
            let mut value = valid.clone();
            value["sourceRoot"] = json!(workspace.0);
            value["sourceGeneration"] = Value::Null;
            value
        },
        {
            let mut value = valid;
            value["pinnedCommit"] = json!("a".repeat(40));
            value
        },
    ] {
        fs::write(assignment_path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(read_document(assignment_path, "prompt", 0, &TestClock).is_err());
    }

    let sourced_workspace = Workspace::new("assignment-null-source-phase");
    let scope = sourced_workspace.put("scope.md", "Review scope.");
    let reference = create(&sourced_workspace, "references", &scope);
    let reference_path = Path::new(reference["assignmentPath"].as_str().unwrap());
    let mut all_null: Value = serde_json::from_slice(&fs::read(reference_path).unwrap()).unwrap();
    all_null["sourceRoot"] = Value::Null;
    all_null["sourceGeneration"] = Value::Null;
    all_null["pinnedCommit"] = Value::Null;
    fs::write(reference_path, serde_json::to_vec(&all_null).unwrap()).unwrap();
    assert!(read_document(reference_path, "prompt", 0, &TestClock).is_err());
}

#[test]
fn focus_preparation_continuation_must_match_active_generation() {
    let workspace = Workspace::new("continuation-binding");
    let scope = workspace.put("scope.md", "Review the repository.");
    let (preparation_identity, generation) = active_focus_generation(&workspace);
    let other_state = workspace.0.join("other-preparation");
    fs::create_dir_all(&other_state).unwrap();
    let valid = json!({
        "schemaVersion": 2,
        "preparationIdentity": preparation_identity,
        "generationId": generation.generation_id,
        "preparationState": generation.session_state,
        "sourceSnapshotPath": Path::new(&generation.session_state).join("instruction-source-snapshot.json"),
        "continuationStage": "publication",
        "validatedOutcome": {"kind":"statusSummary","stage":"publication","outcome":"completed","itemId":"publication"}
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
                shard_manifest_path: None,
                shard_id: None,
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
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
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

    let continuation = workspace.put(
        "stage-two-continuation.json",
        serde_json::to_vec(&valid).unwrap(),
    );
    let recovered = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "focusAreasStage2",
            session_state: &workspace.0,
            scope_path: None,
            output_directory: &workspace.0.join("stage-two-recovered"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: Some(&continuation),
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();
    let assignment: Value =
        serde_json::from_slice(&fs::read(recovered["assignmentPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(
        assignment["continuationPath"],
        fs::canonicalize(continuation).unwrap().to_str().unwrap()
    );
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
            "schemaVersion": 2,
            "preparationIdentity": "preparation-1",
            "generationId": "generation-1",
            "preparationState": preparation,
            "sourceSnapshotPath": preparation.join("instruction-source-snapshot.json"),
            "continuationStage": "publication",
            "validatedOutcome": {"kind":"statusSummary","stage":"publication","outcome":"completed","itemId":"publication"}
        }))
        .unwrap(),
    );
    let error = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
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
            "validatedOutcome": {"verdict": "clean"}
        }))
        .unwrap(),
    );
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    assert!(
        create_assignment(
            &AssignmentOptions {
                shard_manifest_path: None,
                shard_id: None,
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
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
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
            "path": document["path"], "sizeBytes": document["sizeBytes"],
            "lineCount": document["lineCount"],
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
    let scope_path = workspace.0.join("scope.md");
    let envelope = json!({
        "documentId": "scope", "sha256": "A".repeat(64), "contentOffset": 0,
        "path": scope_path, "sizeBytes": 0, "lineCount": 1,
        "content": "", "contentLength": 0, "nextOffset": null, "complete": true
    });
    let base = serde_json::to_vec(&envelope).unwrap().len();
    let length = (1..OUTPUT_LIMIT)
        .find(|length| {
            base + length + 2 * (length.to_string().len() - 1) + newline_len == OUTPUT_LIMIT
        })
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
    let prompt_text = "Use the complete references scope.";
    let prompt = workspace.put("prompt.md", prompt_text);
    let expected_scope = format!("{}🙂{}", "a".repeat(25_000), "z".repeat(30_000));
    let scope = workspace.put("scope.md", &expected_scope);
    let attempt = workspace.0.join("attempt O'Brien");
    fs::create_dir_all(&attempt).unwrap();
    let diagnostics = attempt.join("input-diagnostics.json");
    let assignment = workspace.put(
        "attempt O'Brien/assignment.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "phase": "references",
            "resume": false,
            "sourceRoot": workspace.0,
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "diagnosticsPath": diagnostics,
            "contextPath": null,
            "documents": [
                {
                    "id": "prompt",
                    "path": prompt,
                    "sha256": bytes_hash(prompt_text.as_bytes()),
                    "sizeBytes": prompt_text.len(),
                    "lineCount": 1
                },
                {
                    "id": "scope",
                    "path": scope,
                    "sha256": bytes_hash(expected_scope.as_bytes()),
                    "sizeBytes": expected_scope.len(),
                    "lineCount": 1
                }
            ]
        }))
        .unwrap(),
    );
    let assignment_path = assignment.as_path();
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
    assert_eq!(
        fallback["documentManifest"].as_array().unwrap().len(),
        assignment["documents"].as_array().unwrap().len()
    );
    assert!(fallback["documents"][0].get("path").is_some());
    assert!(fallback["documents"][0].get("sizeBytes").is_some());
    assert!(fallback["documents"][0].get("lineCount").is_some());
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
                "path":workspace.0.join("prompt.md"),
                "sizeBytes":length,
                "lineCount":1,
                "contentOffset":0,
                "content":"a".repeat(*length),
                "contentLength":length,
                "complete":true
            });
            let first_page = json!({
                "documents":[first],
                "documentManifest":[
                    {"documentId":"prompt","path":workspace.0.join("prompt.md"),"sizeBytes":length,"lineCount":1,"sha256":hash},
                    {"documentId":"scope","path":workspace.0.join("scope.md"),"sizeBytes":1,"lineCount":1,"sha256":hash}
                ],
                "nextDocumentId":"scope",
                "nextOffset":0,
                "complete":false
            });
            let second = json!({
                "documentId":"scope",
                "sha256":hash,
                "path":workspace.0.join("scope.md"),
                "sizeBytes":1,
                "lineCount":1,
                "contentOffset":0,
                "content":"x",
                "contentLength":1,
                "complete":true
            });
            let both = json!({
                "documents":[first, second],
                "documentManifest":[
                    {"documentId":"prompt","path":workspace.0.join("prompt.md"),"sizeBytes":length,"lineCount":1,"sha256":hash},
                    {"documentId":"scope","path":workspace.0.join("scope.md"),"sizeBytes":1,"lineCount":1,"sha256":hash}
                ],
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
            "schemaVersion":4,
            "phase":"references",
            "resume":false,
            "sourceRoot":workspace.0,
            "sourceGeneration":1,
            "pinnedCommit":null,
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
fn packed_initial_read_spills_when_long_manifest_prevents_content() {
    const BUDGET: usize = 4 * 1024;
    let workspace = Workspace::new("packed-long-manifest");
    let root = workspace.0.join("r".repeat(240)).join("s".repeat(240));
    fs::create_dir_all(&root).unwrap();
    let ids = [
        "prompt",
        "scope",
        "workflowData",
        "references",
        "focusArea",
        "overview",
        "queryRecipe",
    ];
    let documents: Vec<_> = ids
        .iter()
        .map(|id| {
            let content = format!("content for {id}");
            let path = root.join(format!("{id}.md"));
            fs::write(&path, &content).unwrap();
            json!({
                "id": id,
                "path": path,
                "sha256": bytes_hash(content.as_bytes()),
                "sizeBytes": content.len(),
                "lineCount": 1
            })
        })
        .collect();
    let assignment = workspace.put(
        "assignment.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "phase": "review",
            "resume": false,
            "sourceRoot": workspace.0,
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "diagnosticsPath": workspace.0.join("input-diagnostics.json"),
            "contextPath": workspace.0.join("pr-context.json"),
            "manifestPath": workspace.0.join("manifest.json"),
            "reviewerId": "focus-001",
            "progressPath": workspace.0.join("progress.md"),
            "documents": documents
        }))
        .unwrap(),
    );

    let descriptor = read_documents(&assignment, None, 0, BUDGET, &TestClock).unwrap();
    assert_eq!(descriptor["delivery"], "file");
    assert!(
        serde_json::to_vec(&descriptor).unwrap().len() + if cfg!(windows) { 2 } else { 1 }
            <= BUDGET
    );
    let initial: Value =
        serde_json::from_slice(&fs::read(descriptor["path"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(initial["documentManifest"].as_array().unwrap().len(), 7);
    assert_eq!(initial["documents"].as_array().unwrap().len(), 1);
    assert_eq!(initial["documents"][0]["content"], "c");
    assert_eq!(initial["nextDocumentId"], "prompt");
    assert_eq!(initial["nextOffset"], 1);

    let next = read_documents(&assignment, Some("prompt"), 1, BUDGET, &TestClock).unwrap();
    assert!(next["documentManifest"].is_null());
    assert!(!next["documents"][0]["content"].as_str().unwrap().is_empty());
}

#[test]
fn packed_continuation_spills_when_path_metadata_prevents_content() {
    const BUDGET: usize = 4 * 1024;
    let workspace = Workspace::new("packed-continuation-long-path");
    let content = "alpha🙂omega";
    let path = long_document_path(&workspace, "prompt.md");
    fs::write(&path, content).unwrap();
    let scope = workspace.put("scope.md", "scope");
    let assignment = workspace.put(
        "assignment.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "phase": "references",
            "resume": false,
            "sourceRoot": workspace.0,
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "diagnosticsPath": workspace.0.join("input-diagnostics.json"),
            "contextPath": null,
            "documents": [
                {
                    "id": "prompt",
                    "path": path,
                    "sha256": bytes_hash(content.as_bytes()),
                    "sizeBytes": content.len(),
                    "lineCount": 1
                },
                {
                    "id": "scope",
                    "path": scope,
                    "sha256": bytes_hash(b"scope"),
                    "sizeBytes": 5,
                    "lineCount": 1
                }
            ]
        }))
        .unwrap(),
    );

    let initial_result = read_documents(&assignment, None, 0, BUDGET, &TestClock).unwrap();
    assert_eq!(initial_result["delivery"], "file");
    assert!(
        serde_json::to_vec(&initial_result).unwrap().len() + if cfg!(windows) { 2 } else { 1 }
            <= BUDGET
    );
    let initial = materialize_worker_result(&initial_result);
    assert_eq!(initial["documents"][0]["contentOffset"], 0);
    assert_eq!(initial["documents"][0]["content"], "a");
    assert_eq!(initial["nextDocumentId"], "prompt");
    assert_eq!(initial["nextOffset"], 1);
    assert_eq!(initial["complete"], false);

    let mut reconstructed = initial["documents"][0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut next_offset = 1_usize;
    for _ in 0..content.chars().count() {
        let result =
            read_documents(&assignment, Some("prompt"), next_offset, BUDGET, &TestClock).unwrap();
        assert_eq!(result["delivery"], "file");
        assert!(
            serde_json::to_vec(&result).unwrap().len() + if cfg!(windows) { 2 } else { 1 }
                <= BUDGET
        );
        let page = materialize_worker_result(&result);
        let document = &page["documents"][0];
        assert_eq!(document["contentOffset"], json!(next_offset));
        let fragment = document["content"].as_str().unwrap();
        assert!(!fragment.is_empty());
        next_offset = next_offset
            .checked_add(fragment.encode_utf16().count())
            .unwrap();
        reconstructed.push_str(fragment);
        if document["complete"] == true {
            assert_eq!(page["nextDocumentId"], "scope");
            assert_eq!(page["nextOffset"], 0);
            assert_eq!(page["complete"], false);
            break;
        }
        assert_eq!(page["nextDocumentId"], "prompt");
        assert_eq!(page["nextOffset"], json!(next_offset));
    }
    assert_eq!(reconstructed, content);
    assert_eq!(next_offset, content.encode_utf16().count());
}

#[test]
fn packed_spilled_continuation_completes_the_final_document() {
    const BUDGET: usize = 4 * 1024;
    let workspace = Workspace::new("packed-final-document-long-path");
    let content = "final🙂document";
    let prompt = workspace.put("prompt.md", "prompt");
    let path = long_document_path(&workspace, "scope.md");
    fs::write(&path, content).unwrap();
    let assignment = workspace.put(
        "assignment.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "phase": "references",
            "resume": false,
            "sourceRoot": workspace.0,
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "diagnosticsPath": workspace.0.join("input-diagnostics.json"),
            "contextPath": null,
            "documents": [
                {
                    "id": "prompt",
                    "path": prompt,
                    "sha256": bytes_hash(b"prompt"),
                    "sizeBytes": 6,
                    "lineCount": 1
                },
                {
                    "id": "scope",
                    "path": path,
                    "sha256": bytes_hash(content.as_bytes()),
                    "sizeBytes": content.len(),
                    "lineCount": 1
                }
            ]
        }))
        .unwrap(),
    );

    let expected = BTreeMap::from([
        ("prompt".to_owned(), "prompt".to_owned()),
        ("scope".to_owned(), content.to_owned()),
    ]);
    let mut reconstructed = BTreeMap::new();
    let mut offsets = BTreeMap::new();
    let mut next_id = None;
    let mut next_offset = 0_usize;
    let mut saw_spilled_final_completion = false;
    for _ in 0..100 {
        let result = read_documents(
            &assignment,
            next_id.as_deref(),
            next_offset,
            BUDGET,
            &TestClock,
        )
        .unwrap();
        assert!(
            serde_json::to_vec(&result).unwrap().len() + if cfg!(windows) { 2 } else { 1 }
                <= BUDGET
        );
        let page = materialize_worker_result(&result);
        for document in page["documents"].as_array().unwrap() {
            let id = document["documentId"].as_str().unwrap();
            let offset = usize::try_from(document["contentOffset"].as_u64().unwrap()).unwrap();
            assert_eq!(offset, *offsets.get(id).unwrap_or(&0));
            let fragment = document["content"].as_str().unwrap();
            reconstructed
                .entry(id.to_owned())
                .or_insert_with(String::new)
                .push_str(fragment);
            offsets.insert(id.to_owned(), offset + fragment.encode_utf16().count());
            if document["complete"] == true {
                assert_eq!(reconstructed[id], expected[id]);
                if id == "scope" {
                    assert_eq!(result["delivery"], "file");
                    assert_eq!(page["complete"], true);
                    saw_spilled_final_completion = true;
                }
            }
        }
        if page["complete"] == true {
            break;
        }
        next_id = page["nextDocumentId"].as_str().map(str::to_owned);
        next_offset = usize::try_from(page["nextOffset"].as_u64().unwrap()).unwrap();
    }
    assert!(saw_spilled_final_completion);
    assert_eq!(reconstructed, expected);
}

#[test]
fn single_document_reload_spills_when_path_metadata_prevents_content() {
    const BUDGET: usize = 4 * 1024;
    let workspace = Workspace::new("single-continuation-long-path");
    let content = "single🙂document";
    let path = long_document_path(&workspace, "scope.md");
    fs::write(&path, content).unwrap();
    let prompt = workspace.put("prompt.md", "prompt");
    let assignment = workspace.put(
        "assignment.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "phase": "references",
            "resume": false,
            "sourceRoot": workspace.0,
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "diagnosticsPath": workspace.0.join("input-diagnostics.json"),
            "contextPath": null,
            "documents": [
                {
                    "id": "prompt",
                    "path": prompt,
                    "sha256": bytes_hash(b"prompt"),
                    "sizeBytes": 6,
                    "lineCount": 1
                },
                {
                    "id": "scope",
                    "path": path,
                    "sha256": bytes_hash(content.as_bytes()),
                    "sizeBytes": content.len(),
                    "lineCount": 1
                }
            ]
        }))
        .unwrap(),
    );

    let mut reconstructed = String::new();
    let mut offset = 0_usize;
    for _ in 0..content.chars().count() {
        let result =
            read_document_with_limit(&assignment, "scope", offset, BUDGET, &TestClock).unwrap();
        assert_eq!(result["delivery"], "file");
        assert!(
            serde_json::to_vec(&result).unwrap().len() + if cfg!(windows) { 2 } else { 1 }
                <= BUDGET
        );
        let page = materialize_worker_result(&result);
        assert_eq!(page["contentOffset"], json!(offset));
        let fragment = page["content"].as_str().unwrap();
        assert!(!fragment.is_empty());
        offset = offset.checked_add(fragment.encode_utf16().count()).unwrap();
        reconstructed.push_str(fragment);
        if page["complete"] == true {
            assert!(page["nextOffset"].is_null());
            break;
        }
        assert_eq!(page["nextOffset"], json!(offset));
    }
    assert_eq!(reconstructed, content);
    assert_eq!(offset, content.encode_utf16().count());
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
        shard_manifest_path: None,
        shard_id: None,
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
        candidates_path: None,
        cluster_index: None,
        reviewer_directory: None,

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
                shard_manifest_path: None,
                shard_id: None,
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
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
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
        shard_manifest_path: None,
        shard_id: None,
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
        candidates_path: None,
        cluster_index: None,
        reviewer_directory: None,

        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };
    assert!(create_assignment(&options, &TestClock).is_err());
    assert!(!workspace.0.join("attempt/assignment.json").exists());
}

#[cfg(windows)]
#[test]
fn failed_assignment_rollback_preserves_open_attempt_directories() {
    for share_delete in [false, true] {
        let workspace = Workspace::new(&format!("rollback-open-{share_delete}"));
        let scope = workspace.put("scope.md", "scope");
        let output = workspace.0.join("attempt");
        fs::create_dir_all(&output).unwrap();
        let diagnostics = output.join("input-diagnostics.json");
        fs::write(&diagnostics, b"{").unwrap();
        let parent_handle = open_directory_handle(&workspace.0, share_delete);
        let attempt_handle = open_directory_handle(&output, share_delete);

        let result = create_assignment(
            &AssignmentOptions {
                shard_manifest_path: None,
                shard_id: None,
                phase: "references",
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &output,
                skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
                executable: &test_executable(&workspace),
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &TestClock,
        );

        assert!(result.is_err());
        assert!(workspace.0.is_dir());
        assert!(output.is_dir());
        assert_eq!(fs::read(&diagnostics).unwrap(), b"{");
        assert!(!output.join("assignment.json").exists());
        drop(attempt_handle);
        drop(parent_handle);
    }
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
                shard_manifest_path: None,
                shard_id: None,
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
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,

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
            assert!(result["dispatchPrompt"].as_str().unwrap().contains("--all"));
            let prompt = collect(&output.join("assignment.json"), "prompt");
            assert!(prompt.contains(&format!("\n{expected}\n")));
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
        "repositoryRoot": fs::canonicalize(&workspace.0).unwrap(),
        "sourceGeneration": 1,
        "reviewers": [{
            "reviewerId": "focus-001", "focusAreaId": "focus-001",
            "focusArea": focus, "shardIndex": 1, "shardCount": 1,
            "assignedGroupIds": ["group-001", "group-002"],
            "fileGroupQueuePath": queue, "dispatch": "review", "artifactPath": artifact
        }]
    });
    let manifest_path = workspace.put("manifest.json", serde_json::to_vec(&manifest).unwrap());
    prepare_direct_reviewer_queues(&manifest_path);
    let original_queue = fs::read(&queue).unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let attempt = workspace.0.join("review-attempt");
    let options = AssignmentOptions {
        shard_manifest_path: None,
        shard_id: None,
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
        candidates_path: None,
        cluster_index: None,
        reviewer_directory: None,

        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };
    let result = create_assignment(&options, &TestClock).unwrap();
    let bypass_error = create_assignment(
        &AssignmentOptions {
            output_directory: &workspace.0.join("review-bypass-attempt"),
            ..options
        },
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&bypass_error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let record: Value = serde_json::from_slice(&fs::read(assignment).unwrap()).unwrap();
    assert_eq!(record["resume"], true);
    let prompt = collect(assignment, "prompt");
    let status = read_documents(assignment, None, 0, OUTPUT_LIMIT, &TestClock).unwrap();
    assert_eq!(status["fileStatus"]["progressExists"], false);
    let progress = workspace.0.join("review-progress/focus-001.md");
    fs::create_dir_all(progress.parent().unwrap()).unwrap();
    fs::write(&progress, "checkpoint").unwrap();
    let status = read_documents(assignment, None, 0, OUTPUT_LIMIT, &TestClock).unwrap();
    assert_eq!(status["fileStatus"]["progressExists"], true);
    assert!(prompt.lines().any(|line| line == "RESUME_FLAG: --resume"));
    assert!(!prompt.contains("RESUME_FLAG: -Resume"));
    assert!(!prompt.contains("Shard context:"));
    assert_eq!(
        result["source"],
        json!({
            "sourceRoot": record["sourceRoot"],
            "pinnedCommit": null,
            "generation": 1
        })
    );
    assert!(
        !result["dispatchPrompt"]
            .as_str()
            .unwrap()
            .contains("SOURCE_ROOT:")
    );
    assert_eq!(fs::read(&queue).unwrap(), original_queue);
    assert_eq!(fs::read(&artifact).unwrap(), b"prepared findings");

    let drifted_scope = workspace.put("drifted-scope.md", "scope");
    for (name, changed_scope, repository_instructions, include_pre_existing) in [
        ("scope-drift", drifted_scope.as_path(), false, false),
        ("repository-drift", scope.as_path(), true, false),
        ("pre-existing-drift", scope.as_path(), false, true),
    ] {
        let rejected = AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            scope_path: Some(changed_scope),
            output_directory: &workspace.0.join(name),
            repository_instructions,
            include_pre_existing,
            ..options
        };
        assert!(create_assignment(&rejected, &TestClock).is_err(), "{name}");
    }
    manifest["sourceGeneration"] = json!(2);
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let source_drift = AssignmentOptions {
        shard_manifest_path: None,
        shard_id: None,
        output_directory: &workspace.0.join("source-drift"),
        ..options
    };
    create_assignment(&source_drift, &TestClock).unwrap_err();
    manifest["sourceGeneration"] = json!(1);
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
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
    fs::remove_file(workspace.0.join("dispatch-ledger.json")).unwrap();
    prepare_direct_reviewer_queues(&manifest_path);
    let sharded_queue = fs::read(&queue).unwrap();
    let sharded_attempt = workspace.0.join("sharded-review-attempt");
    let sharded_options = AssignmentOptions {
        shard_manifest_path: None,
        shard_id: None,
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
        shard_manifest_path: None,
        shard_id: None,
        output_directory: &excluded_attempt,
        ..options
    };
    assert!(create_assignment(&excluded, &TestClock).is_err());
    assert!(!excluded_attempt.join("assignment.json").exists());
    assert_eq!(fs::read(queue).unwrap(), sharded_queue);
    assert_eq!(fs::read(artifact).unwrap(), b"prepared findings");
}

#[test]
fn targeted_writeup_replacement_supersedes_batch_claim() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("targeted-writeup-replacement");
    let (manifest_path, manifest, _queue_path, writeup_id) = pending_writeup_fixture(&workspace);
    let reviewer_id = manifest["reviewers"][0]["reviewerId"].as_str().unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let attempts = workspace.0.join("attempts");
    let initial = prepare_next_writeups(
        &PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &test_executable(&workspace),
            count: NonZeroUsize::MIN,
            cursor: None,
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    let initial_attempt = initial["items"][0]["attemptDirectory"].as_str().unwrap();
    let replayed = prepare_next_writeups(
        &PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &test_executable(&workspace),
            count: NonZeroUsize::MIN,
            cursor: None,
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    assert_eq!(replayed["items"][0]["attemptDirectory"], initial_attempt);
    dispatch_ledger::bind(
        DispatchPool::Writeups,
        &manifest_path,
        initial["claimBatchId"].as_str().unwrap(),
        initial["receiptSha256"].as_str().unwrap(),
        &[DispatchBinding {
            attempt_key: initial["items"][0]["attemptName"]
                .as_str()
                .unwrap()
                .to_owned(),
            agent_id: "agent-writeup".to_owned(),
            runtime_name: None,
        }],
        None,
        &BatchClock,
    )
    .unwrap();
    let bound = prepare_next_writeups(
        &PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &test_executable(&workspace),
            count: NonZeroUsize::MIN,
            cursor: None,
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    assert!(bound["items"].as_array().unwrap().is_empty());
    _ = dispatch_ledger::resolve(
        DispatchPool::Writeups,
        &manifest_path,
        initial["items"][0]["attemptName"].as_str().unwrap(),
        DispatchState::Failed,
        Some("agent-writeup"),
        &BatchClock,
    )
    .unwrap();

    let replacement = attempts.join("targeted-replacement");
    let replacement_result = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "writeup",
            session_state: &workspace.0,
            scope_path: Some(Path::new(manifest["scopePath"].as_str().unwrap())),
            output_directory: &replacement,
            skill_root: &skill,
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest_path),
            reviewer_id: Some(reviewer_id),
            writeup_id: Some(&writeup_id),
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap();

    let claims: Value = serde_json::from_slice(
        &fs::read(manifest_path.with_file_name("writeup-dispatch-claims.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(claims["claims"].as_array().unwrap().len(), 1);
    assert_ne!(claims["claims"][0]["attemptDirectory"], initial_attempt);
    assert_eq!(
        claims["claims"][0]["attemptDirectory"],
        replacement.to_str().unwrap()
    );
    assert_eq!(
        claims["claims"][0]["assignmentPath"],
        replacement_result["assignmentPath"]
    );
    assert_eq!(
        claims["claims"][0]["dispatchPrompt"],
        replacement_result["dispatchPrompt"]
    );
    let pending = review_work::list_pending_writeups_for_manifest(
        &manifest_path,
        None,
        None,
        NonZeroUsize::MIN.get(),
        &BatchClock,
    )
    .unwrap();
    assert_eq!(
        claims["claims"][0]["groupId"],
        pending["items"][0]["groupId"]
    );
    assert_eq!(
        claims["claims"][0]["queuePath"],
        pending["items"][0]["queuePath"]
    );
    assert_eq!(
        claims["claims"][0]["artifactPath"],
        pending["items"][0]["artifactPath"]
    );

    let retried = prepare_next_writeups(
        &PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &test_executable(&workspace),
            count: NonZeroUsize::MIN,
            cursor: None,
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    assert_eq!(
        retried["items"][0]["attemptDirectory"],
        replacement.to_str().unwrap()
    );
    assert_eq!(
        retried["items"][0]["assignmentPath"],
        replacement.join("assignment.json").to_str().unwrap()
    );
}

#[test]
fn writeup_preparation_filters_claimed_items_before_selecting_the_next_page() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("writeup-pagination-after-claims");
    let (manifest_path, manifest, queue_path, first_writeup_id) =
        pending_writeup_fixture(&workspace);
    let mut queue: Value = serde_json::from_slice(&fs::read(&queue_path).unwrap()).unwrap();
    let second_writeup_id = format!(
        "{}-W2",
        manifest["reviewers"][0]["reviewerId"].as_str().unwrap()
    );
    queue["pendingWriteups"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "writeupId": second_writeup_id,
            "groupId": "group-001",
            "assessment": "Another pending finding.",
            "status": "pending",
            "findingId": null,
            "originalAssessmentSha256": "B".repeat(64)
        }));
    queue["repairWriteupIds"] = json!([first_writeup_id, second_writeup_id]);
    fs::write(&queue_path, serde_json::to_vec(&queue).unwrap()).unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let attempts = workspace.0.join("attempts");
    let options = PrepareNextWriteupsOptions {
        manifest_path: &manifest_path,
        session_state: &workspace.0,
        output_directory: &attempts,
        skill_root: &skill,
        executable: &test_executable(&workspace),
        count: NonZeroUsize::MIN,
        cursor: None,
        context_path: None,
        max_bytes: 64 * 1024,
        expected_commit: None,
        expected_generation: None,
    };
    let first = prepare_next_writeups(&options, &BatchClock).unwrap();
    assert_eq!(first["items"][0]["writeupId"], first_writeup_id);
    dispatch_ledger::bind(
        DispatchPool::Writeups,
        &manifest_path,
        first["claimBatchId"].as_str().unwrap(),
        first["receiptSha256"].as_str().unwrap(),
        &[DispatchBinding {
            attempt_key: first["items"][0]["attemptName"]
                .as_str()
                .unwrap()
                .to_owned(),
            agent_id: "agent-first".to_owned(),
            runtime_name: None,
        }],
        None,
        &BatchClock,
    )
    .unwrap();

    let second = prepare_next_writeups(&options, &BatchClock).unwrap();
    assert_eq!(second["items"][0]["writeupId"], second_writeup_id);
}

#[test]
fn stale_writeup_claim_replay_is_rejected_after_source_refresh() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("stale-writeup-claim-refresh");
    let (manifest_path, mut manifest, _queue_path, _writeup_id) =
        pending_writeup_fixture(&workspace);
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let attempts = workspace.0.join("attempts");
    let options = PrepareNextWriteupsOptions {
        manifest_path: &manifest_path,
        session_state: &workspace.0,
        output_directory: &attempts,
        skill_root: &skill,
        executable: &test_executable(&workspace),
        count: NonZeroUsize::MIN,
        cursor: None,
        context_path: None,
        max_bytes: 64 * 1024,
        expected_commit: None,
        expected_generation: None,
    };
    prepare_next_writeups(&options, &BatchClock).unwrap();
    let claims_path = manifest_path.with_file_name("writeup-dispatch-claims.json");
    let claims_before = fs::read(&claims_path).unwrap();
    let attempt_entry_count = fs::read_dir(&attempts).unwrap().count();

    let source_path = workspace.0.join("review-source.json");
    let mut source: Value = serde_json::from_slice(&fs::read(&source_path).unwrap()).unwrap();
    source["generation"] = json!(2);
    fs::write(&source_path, serde_json::to_vec(&source).unwrap()).unwrap();
    manifest["sourceGeneration"] = json!(2);
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

    let error = prepare_next_writeups(&options, &BatchClock).unwrap_err();

    assert!(error.to_string().contains("no longer matches"));
    assert_eq!(fs::read(claims_path).unwrap(), claims_before);
    assert_eq!(fs::read_dir(attempts).unwrap().count(), attempt_entry_count);
}

#[test]
fn writeup_preparation_rejects_source_expectation_before_claims() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("writeup-claims-lock-order");
    let (manifest_path, _manifest, _queue_path, _writeup_id) = pending_writeup_fixture(&workspace);
    let claims_path = manifest_path.with_file_name("writeup-dispatch-claims.json");
    let claims_before = b"claims must remain unread";
    fs::write(&claims_path, claims_before).unwrap();
    let source_path = workspace.0.join("review-source.json");
    let _source_lock =
        ResourceLock::open_existing_parent(&source_path, LockMode::Shared, &BatchClock).unwrap();

    let error = prepare_next_writeups(
        &PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &workspace.0.join("attempts"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            count: NonZeroUsize::MIN,
            cursor: None,
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: Some(2),
        },
        &BatchClock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("expected generation"));
    assert_eq!(fs::read(&claims_path).unwrap(), claims_before);
}

#[test]
fn writeup_preparation_rejects_stale_manifest_before_locked_queue() {
    let workspace = Workspace::new("writeup-stale-manifest-lock-order");
    let (manifest_path, mut manifest, _queue_path, writeup_id) =
        pending_writeup_fixture(&workspace);
    let reviewer_id = manifest["reviewers"][0]["reviewerId"]
        .as_str()
        .unwrap()
        .to_owned();
    manifest["repositoryRoot"] = json!(workspace.0.join("stale-source"));
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let dispatch_queue = PathBuf::from(manifest["focusAreaQueuePath"].as_str().unwrap());
    let _queue_lock = FileTransaction::open(&dispatch_queue, &TestClock).unwrap();

    let error = prepare_writeup_assignments(
        &PrepareWriteupAssignmentsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &workspace.0.join("attempts"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            items: &[(reviewer_id, writeup_id)],
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &TestClock,
    )
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("repository root differs from the verified review source")
    );
}

#[test]
fn batch_writeup_replacement_supersedes_rolling_claim_atomically() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("batch-writeup-replacement");
    let (manifest_path, manifest, _queue_path, writeup_id) = pending_writeup_fixture(&workspace);
    let reviewer_id = manifest["reviewers"][0]["reviewerId"].as_str().unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let attempts = workspace.0.join("attempts");
    let initial = prepare_next_writeups(
        &PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &test_executable(&workspace),
            count: NonZeroUsize::MIN,
            cursor: None,
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    let initial_attempt = initial["items"][0]["attemptDirectory"].as_str().unwrap();
    _ = dispatch_ledger::resolve(
        DispatchPool::Writeups,
        &manifest_path,
        initial["items"][0]["attemptName"].as_str().unwrap(),
        DispatchState::Failed,
        None,
        &BatchClock,
    )
    .unwrap();
    let replacements = attempts.clone();
    let prepared = prepare_writeup_assignments(
        &PrepareWriteupAssignmentsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &replacements,
            skill_root: &skill,
            executable: &test_executable(&workspace),
            items: &[(reviewer_id.to_owned(), writeup_id.clone())],
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    let replacement_attempt = prepared["prepared"][0]["attemptDirectory"]
        .as_str()
        .unwrap();
    assert_ne!(replacement_attempt, initial_attempt);
    let retried = prepare_next_writeups(
        &PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &test_executable(&workspace),
            count: NonZeroUsize::MIN,
            cursor: None,
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    assert_eq!(retried["items"][0]["attemptDirectory"], replacement_attempt);

    _ = dispatch_ledger::resolve(
        DispatchPool::Writeups,
        &manifest_path,
        prepared["prepared"][0]["attemptName"].as_str().unwrap(),
        DispatchState::Failed,
        None,
        &BatchClock,
    )
    .unwrap();
    let attempt_count_before_budget = fs::read_dir(&replacements)
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_dir())
        .count();
    let oversized_executable = workspace.0.join("x".repeat(5_000));
    let oversized = prepare_writeup_assignments(
        &PrepareWriteupAssignmentsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &replacements,
            skill_root: &skill,
            executable: &oversized_executable,
            items: &[(reviewer_id.to_owned(), writeup_id)],
            context_path: None,
            max_bytes: 4 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap_err();
    assert!(oversized.to_string().contains("max-bytes"));
    let claims: Value = serde_json::from_slice(
        &fs::read(manifest_path.with_file_name("writeup-dispatch-claims.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(claims["claims"][0]["attemptDirectory"], replacement_attempt);
    assert_eq!(
        fs::read_dir(&replacements)
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_dir())
            .count(),
        attempt_count_before_budget
    );
}

#[test]
fn direct_reviewer_assignment_cannot_bypass_a_full_pool() {
    let workspace = Workspace::new("direct-review-full-pool");
    let files = (0..17)
        .map(|index| {
            json!({
                "path": workspace.0.join(format!("source-{index}.rs")),
                "sizeBytes": 1,
                "change": "modified"
            })
        })
        .collect::<Vec<_>>();
    let inventory = workspace.put("inventory.json", serde_json::to_vec(&files).unwrap());
    let groups = files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            json!({
                "groupId": format!("group-{index:03}"),
                "files": [file]
            })
        })
        .collect::<Vec<_>>();
    let groups = workspace.put("groups.json", serde_json::to_vec(&groups).unwrap());
    let focus = workspace.0.join("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "# Focus\n\nReview contracts.").unwrap();
    fs::write(workspace.0.join("references.md"), "# References\n").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.0.join("work"),
        None,
        Some(&workspace.0.join("artifacts")),
        NonZeroUsize::MIN,
        &BatchClock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let attempts = workspace.0.join("attempts");
    let occupied = prepare_next_reviewers(
        &PrepareNextReviewersOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &executable,
            count: Some(NonZeroUsize::new(16).unwrap()),
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    assert_eq!(occupied["occupiedSlots"], 16);
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let queue: Value = serde_json::from_slice(
        &fs::read(manifest["focusAreaQueuePath"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    let pending_reviewer = queue["items"][0]["reviewerId"].as_str().unwrap();
    let output = workspace.0.join("direct-overflow");
    let error = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "review",
            session_state: &workspace.0,
            scope_path: Some(Path::new(manifest["scopePath"].as_str().unwrap())),
            output_directory: &output,
            skill_root: &skill,
            executable: &executable,
            manifest_path: Some(&manifest_path),
            reviewer_id: Some(pending_reviewer),
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    assert!(!output.join("assignment.json").exists());
}

#[test]
fn reviewer_replacement_preview_rejects_terminal_attempt_basename_reuse() {
    let workspace = Workspace::new("replacement-attempt-collision");
    let source = workspace.0.join("source.rs");
    let inventory = workspace.put(
        "inventory.json",
        serde_json::to_vec(&json!([{
            "path": source,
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
                "path": source,
                "sizeBytes": 1,
                "change": "modified"
            }]
        }]))
        .unwrap(),
    );
    let focus = workspace.0.join("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "# Focus\n\nReview contracts.").unwrap();
    fs::write(workspace.0.join("references.md"), "# References\n").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.0.join("work"),
        None,
        Some(&workspace.0.join("artifacts")),
        NonZeroUsize::MIN,
        &BatchClock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let queue_path = PathBuf::from(manifest["focusAreaQueuePath"].as_str().unwrap());
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let attempts = workspace.0.join("attempts");
    let initial = prepare_next_reviewers(
        &PrepareNextReviewersOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &executable,
            count: Some(NonZeroUsize::MIN),
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    let initial_name = initial["items"][0]["attemptName"].as_str().unwrap();
    let initial_directory =
        PathBuf::from(initial["items"][0]["attemptDirectory"].as_str().unwrap());
    let initial_basename = initial_directory.file_name().unwrap().to_owned();
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest_path,
        initial_name,
        DispatchState::Failed,
        None,
        &BatchClock,
    )
    .unwrap();

    let reviewer_id = manifest["reviewers"][0]["reviewerId"].as_str().unwrap();
    let scope_path = Path::new(manifest["scopePath"].as_str().unwrap());
    let first_replacement = attempts.join("first-parent").join("replacement");
    fs::create_dir_all(&first_replacement).unwrap();
    let first = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "review",
            session_state: &workspace.0,
            scope_path: Some(scope_path),
            output_directory: &first_replacement,
            skill_root: &skill,
            executable: &executable,
            manifest_path: Some(&manifest_path),
            reviewer_id: Some(reviewer_id),
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: true,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap();
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest_path,
        first["attemptName"].as_str().unwrap(),
        DispatchState::Failed,
        None,
        &BatchClock,
    )
    .unwrap();

    let queue_before = fs::read(&queue_path).unwrap();
    let collision = attempts.join("fresh-parent").join(initial_basename);
    fs::create_dir_all(&collision).unwrap();
    let error = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "review",
            session_state: &workspace.0,
            scope_path: Some(scope_path),
            output_directory: &collision,
            skill_root: &skill,
            executable: &executable,
            manifest_path: Some(&manifest_path),
            reviewer_id: Some(reviewer_id),
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: true,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &BatchClock,
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    assert_eq!(fs::read(&queue_path).unwrap(), queue_before);
    assert!(!collision.join("assignment.json").exists());
}

#[test]
fn writeup_prompts_bind_diagnostics_for_single_and_rolling_builders() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("writeup-diagnostics-prompts");
    let (manifest_path, manifest, _queue_path, writeup_id) = pending_writeup_fixture(&workspace);
    let reviewer_id = manifest["reviewers"][0]["reviewerId"].as_str().unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let single_directory = workspace.0.join("single-writeup");
    let single = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "writeup",
            session_state: &workspace.0,
            scope_path: Some(Path::new(manifest["scopePath"].as_str().unwrap())),
            output_directory: &single_directory,
            skill_root: &skill,
            executable: &executable,
            manifest_path: Some(&manifest_path),
            reviewer_id: Some(reviewer_id),
            writeup_id: Some(&writeup_id),
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: manifest["repositoryInstructions"] == true,
            include_pre_existing: manifest["includePreExisting"] == true,
        },
        &BatchClock,
    )
    .unwrap();
    let single_prompt = collect(
        Path::new(single["assignmentPath"].as_str().unwrap()),
        "prompt",
    );
    assert!(single_prompt.contains("PowerShell: & "));
    assert!(single_prompt.contains("Bash: "));
    assert_eq!(single_prompt.matches("--diagnostics-path").count(), 2);

    let rolling_workspace = Workspace::new("rolling-writeup-diagnostics-prompts");
    let (rolling_manifest, _rolling_data, _rolling_queue, _rolling_writeup) =
        pending_writeup_fixture(&rolling_workspace);
    let rolling_skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let rolling = prepare_next_writeups(
        &PrepareNextWriteupsOptions {
            manifest_path: &rolling_manifest,
            session_state: &rolling_workspace.0,
            output_directory: &rolling_workspace.0.join("rolling-writeups"),
            skill_root: &rolling_skill,
            executable: &test_executable(&rolling_workspace),
            count: NonZeroUsize::MIN,
            cursor: None,
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap();
    let rolling_prompt = collect(
        Path::new(rolling["items"][0]["assignmentPath"].as_str().unwrap()),
        "prompt",
    );
    assert!(rolling_prompt.contains("PowerShell: & "));
    assert!(rolling_prompt.contains("Bash: "));
    assert_eq!(rolling_prompt.matches("--diagnostics-path").count(), 2);
}

#[test]
fn direct_writeup_assignment_enforces_manifest_barrier_and_authorization() {
    let workspace = Workspace::new("direct-writeup-barrier");
    let (manifest_path, manifest, queue_path, writeup_id) = pending_writeup_fixture(&workspace);
    let reviewer_id = manifest["reviewers"][0]["reviewerId"].as_str().unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = test_executable(&workspace);
    let options = AssignmentOptions {
        shard_manifest_path: None,
        shard_id: None,
        phase: "writeup",
        session_state: &workspace.0,
        scope_path: Some(Path::new(manifest["scopePath"].as_str().unwrap())),
        output_directory: &workspace.0.join("barrier-attempt"),
        skill_root: &skill,
        executable: &executable,
        manifest_path: Some(&manifest_path),
        reviewer_id: Some(reviewer_id),
        writeup_id: Some(&writeup_id),
        filter_manifest_path: None,
        group_id: None,
        candidates_path: None,
        cluster_index: None,
        reviewer_directory: None,
        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };
    let mut queue: Value = serde_json::from_slice(&fs::read(&queue_path).unwrap()).unwrap();
    queue["detectionStatus"] = json!("open");
    fs::write(&queue_path, serde_json::to_vec(&queue).unwrap()).unwrap();
    let error = create_assignment(&options, &BatchClock).unwrap_err();
    assert!(error.to_string().contains("detection"));
    assert!(!options.output_directory.join("assignment.json").exists());

    queue["detectionStatus"] = json!("complete");
    fs::write(&queue_path, serde_json::to_vec(&queue).unwrap()).unwrap();
    let authorization = AssignmentOptions {
        shard_manifest_path: None,
        shard_id: None,
        output_directory: &workspace.0.join("authorization-attempt"),
        repository_instructions: true,
        ..options
    };
    let error = create_assignment(&authorization, &BatchClock).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("authorization conflicts with the manifest")
    );
    assert!(
        !authorization
            .output_directory
            .join("assignment.json")
            .exists()
    );
}

#[test]
fn empty_writeup_page_rejects_response_over_max_bytes() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("empty-writeup-budget");
    let (source_manifest_path, _manifest, queue_path, _writeup_id) =
        pending_writeup_fixture(&workspace);
    let mut queue: Value = serde_json::from_slice(&fs::read(&queue_path).unwrap()).unwrap();
    queue["pendingWriteups"] = json!([]);
    queue["repairWriteupIds"] = json!([]);
    fs::write(&queue_path, serde_json::to_vec(&queue).unwrap()).unwrap();
    // JSON escaping expands these paths beyond the response budget without
    // approaching PATH_MAX. Unix permits backslashes in names; Windows path
    // separators provide the equivalent expansion in serialized JSON.
    #[cfg(unix)]
    let (target_path_bytes, component) = (2_100, "\\".repeat(100));
    #[cfg(windows)]
    let (target_path_bytes, component) = (3_200, "p".to_owned());
    let mut long_directory = workspace.0.clone();
    while long_directory
        .as_os_str()
        .len()
        .saturating_add(component.len().saturating_add(1))
        < target_path_bytes
    {
        long_directory.push(&component);
        fs::create_dir_all(&long_directory).unwrap();
    }
    assert!(
        long_directory
            .components()
            .all(|part| part.as_os_str().len() <= 120)
    );
    let manifest_path = long_directory.join("manifest.json");
    fs::copy(&source_manifest_path, &manifest_path).unwrap();
    assert!(manifest_path.as_os_str().len() < 3_500);

    let error = prepare_next_writeups(
        &PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &workspace.0.join("attempts"),
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            count: NonZeroUsize::MIN,
            cursor: None,
            context_path: None,
            max_bytes: 4 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("max-bytes"));
    assert!(
        fs::read_dir(workspace.0.join("attempts")).is_err()
            || fs::read_dir(workspace.0.join("attempts"))
                .unwrap()
                .next()
                .is_none()
    );
}

#[test]
fn writeup_staging_probe_failure_does_not_publish_assignment() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("writeup-probe-failure");
    let clock = BatchClock;
    let source = workspace.0.join("source.rs");
    let file = json!({"path":source,"sizeBytes":1,"change":"modified"});
    let inventory = workspace.put(
        "inventory.json",
        serde_json::to_vec(&json!([file])).unwrap(),
    );
    let groups = workspace.put(
        "groups.json",
        serde_json::to_vec(&json!([{"groupId":"group-001","files":[file]}])).unwrap(),
    );
    let focus = workspace.0.join("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("focus.md"), "# Focus\n\nReview the code.").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.0.join("work"),
        None,
        Some(&workspace.0.join("artifacts")),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let reviewer = &manifest["reviewers"][0];
    let reviewer_id = reviewer["reviewerId"].as_str().unwrap();
    let queue_path = PathBuf::from(reviewer["fileGroupQueuePath"].as_str().unwrap());
    let assigned = reviewer["assignedGroupIds"].clone();
    let writeup_id = format!("{reviewer_id}-W1");
    let queue = json!({
        "schemaVersion":7,
        "kind":"fileGroups",
        "items":[],
        "inProgress":null,
        "completedGroupIds":assigned,
        "assignedGroupIds":reviewer["assignedGroupIds"],
        "assessments":[{
            "groupId":"group-001",
            "path":source,
            "disposition":"reviewed",
            "scope":"",
            "reason":""
        }],
        "failure":null,
        "batchReceipts":[],
        "pendingWriteups":[{
            "writeupId":writeup_id,
            "groupId":"group-001",
            "assessment":"A pending finding.",
            "status":"pending",
            "findingId":null,
            "originalAssessmentSha256":"A".repeat(64)
        }],
        "repairWriteupIds":[writeup_id],
        "detectionStatus":"complete"
    });
    fs::write(&queue_path, serde_json::to_vec(&queue).unwrap()).unwrap();
    let dispatch_path = PathBuf::from(manifest["focusAreaQueuePath"].as_str().unwrap());
    fs::write(
        dispatch_path,
        serde_json::to_vec(&json!({
            "schemaVersion":2,
            "kind":"focusAreas",
            "items":[],
            "claimed":[]
        }))
        .unwrap(),
    )
    .unwrap();

    let output = workspace.0.join("writeup-attempt");
    let staging_path = output.join("finding.json");
    fs::create_dir_all(&staging_path).unwrap();
    let scope = PathBuf::from(manifest["scopePath"].as_str().unwrap());
    let error = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "writeup",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &output,
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest_path),
            reviewer_id: Some(reviewer_id),
            writeup_id: Some(&writeup_id),
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &clock,
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("Observed file path is not a regular file"),
        "{message}"
    );
    assert!(
        message.contains(staging_path.to_str().unwrap()),
        "{message}"
    );
    assert!(!message.contains("Group lacks an assessment"), "{message}");
    assert!(!output.join("assignment.json").exists());
    assert!(!output.join("prompt.md").exists());
}

#[test]
fn oversized_first_writeup_assignment_is_rejected() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("oversized-writeup-batch");
    let clock = BatchClock;
    let source = workspace.0.join("source.rs");
    let file = json!({"path":source,"sizeBytes":1,"change":"modified"});
    let inventory = workspace.put(
        "inventory.json",
        serde_json::to_vec(&json!([file])).unwrap(),
    );
    let groups = workspace.put(
        "groups.json",
        serde_json::to_vec(&json!([{"groupId":"group-001","files":[file]}])).unwrap(),
    );
    let focus = workspace.0.join("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("focus.md"), "# Focus\n\nReview the code.").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.0.join("work"),
        None,
        Some(&workspace.0.join("artifacts")),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let reviewer = &manifest["reviewers"][0];
    let reviewer_id = reviewer["reviewerId"].as_str().unwrap();
    let writeup_id = format!("{reviewer_id}-W1");
    let queue_path = PathBuf::from(reviewer["fileGroupQueuePath"].as_str().unwrap());
    let queue = json!({
        "schemaVersion":7,
        "kind":"fileGroups",
        "items":[],
        "inProgress":null,
        "completedGroupIds":reviewer["assignedGroupIds"],
        "assignedGroupIds":reviewer["assignedGroupIds"],
        "assessments":[{
            "groupId":"group-001",
            "path":source,
            "disposition":"reviewed",
            "scope":"",
            "reason":""
        }],
        "failure":null,
        "batchReceipts":[],
        "pendingWriteups":[{
            "writeupId":writeup_id,
            "groupId":"group-001",
            "assessment":"A pending finding.",
            "status":"pending",
            "findingId":null,
            "originalAssessmentSha256":"A".repeat(64)
        }],
        "repairWriteupIds":[writeup_id],
        "detectionStatus":"complete"
    });
    fs::write(queue_path, serde_json::to_vec(&queue).unwrap()).unwrap();
    let dispatch_path = PathBuf::from(manifest["focusAreaQueuePath"].as_str().unwrap());
    fs::write(
        dispatch_path,
        serde_json::to_vec(&json!({
            "schemaVersion":2,
            "kind":"focusAreas",
            "items":[],
            "claimed":[]
        }))
        .unwrap(),
    )
    .unwrap();

    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let executable = workspace.0.join("x".repeat(5_000));
    let error = prepare_writeup_assignments(
        &PrepareWriteupAssignmentsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &workspace.0.join("attempts"),
            skill_root: &skill,
            executable: &executable,
            items: &[(reviewer_id.to_owned(), writeup_id)],
            context_path: None,
            max_bytes: 4 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("max-bytes"));
    assert!(
        fs::read_dir(workspace.0.join("attempts"))
            .unwrap()
            .all(|entry| !entry.unwrap().file_type().unwrap().is_dir())
    );
}

#[test]
fn adjudicator_preparation_keeps_disjoint_clusters_separate() {
    let workspace = Workspace::new("adjudicator-disjoint-components");
    let fixture = adjudication_fixture(
        &workspace,
        &[vec!["A", "B"], vec!["C", "D"], vec!["E", "F"]],
    );

    let result = prepare_adjudication_fixture(&workspace, &fixture, &[]).unwrap();
    let prepared = result["prepared"].as_array().unwrap();

    assert_eq!(prepared.len(), 3);
    assert_eq!(prepared[0]["clusterIndices"], json!([0]));
    assert_eq!(prepared[1]["clusterIndices"], json!([1]));
    assert_eq!(prepared[2]["clusterIndices"], json!([2]));
    assert!(
        prepared
            .iter()
            .all(|entry| entry["requiresCoordinatorReconciliation"] == false)
    );
}

#[test]
fn adjudicator_preparation_groups_bounded_overlapping_component() {
    let workspace = Workspace::new("adjudicator-bounded-component");
    let fixture = adjudication_fixture(
        &workspace,
        &[
            vec!["C0-A", "C0-B"],
            vec!["C1-A", "C1-B"],
            vec!["C2-A", "C2-B"],
            vec!["C3-A", "C3-B"],
            vec!["C4-A", "C4-B"],
            vec!["C5-A", "C5-B"],
            vec!["C6-A", "C6-B"],
            vec!["C7-A", "C7-B"],
            vec!["C8-A", "shared-8-9"],
            vec!["shared-8-9", "shared-9-10"],
            vec!["shared-9-10", "C10-B"],
        ],
    );

    let result = prepare_adjudication_fixture(&workspace, &fixture, &[8, 9, 10]).unwrap();
    let prepared = result["prepared"].as_array().unwrap();

    assert_eq!(prepared.len(), 1);
    assert_eq!(prepared[0]["clusterIndices"], json!([8, 9, 10]));
    assert_eq!(prepared[0]["findingIds"].as_array().unwrap().len(), 4);
    assert_eq!(prepared[0]["componentId"], "component-009");
    assert_eq!(prepared[0]["grouped"], true);
    assert_eq!(prepared[0]["oversizedComponent"], false);
}

#[test]
fn adjudicator_preparation_falls_back_for_oversized_component() {
    let workspace = Workspace::new("adjudicator-oversized-component");
    let fixture = adjudication_fixture(
        &workspace,
        &[
            vec!["shared", "A1", "A2", "A3"],
            vec!["shared", "B1", "B2", "B3"],
            vec!["shared", "C1", "C2", "C3"],
            vec!["shared", "D1", "D2", "D3"],
            vec!["shared", "E1", "E2", "E3"],
            vec!["shared", "F1", "F2", "F3"],
        ],
    );

    let result = prepare_adjudication_fixture(&workspace, &fixture, &[]).unwrap();
    let prepared = result["prepared"].as_array().unwrap();

    assert_eq!(prepared.len(), 6);
    assert!(prepared.iter().all(|entry| {
        entry["componentId"] == "component-001"
            && entry["requiresCoordinatorReconciliation"] == true
            && entry["oversizedComponent"] == true
            && entry["clusterIndices"].as_array().unwrap().len() == 1
    }));

    let workspace = Workspace::new("adjudicator-too-many-clusters");
    let fixture = adjudication_fixture(
        &workspace,
        &[
            vec!["A", "B"],
            vec!["B", "C"],
            vec!["C", "D"],
            vec!["D", "E"],
            vec!["E", "F"],
            vec!["F", "G"],
            vec!["G", "H"],
        ],
    );
    let result = prepare_adjudication_fixture(&workspace, &fixture, &[]).unwrap();
    let prepared = result["prepared"].as_array().unwrap();

    assert_eq!(prepared.len(), 7);
    assert!(prepared.iter().all(|entry| {
        entry["componentId"] == "component-001"
            && entry["requiresCoordinatorReconciliation"] == true
            && entry["oversizedComponent"] == true
    }));
}

#[test]
fn adjudicator_preparation_rejects_partial_and_oversized_selections() {
    let workspace = Workspace::new("adjudicator-invalid-components");
    let fixture = adjudication_fixture(&workspace, &[vec!["A", "shared"], vec!["shared", "B"]]);

    let partial = prepare_adjudication_fixture(&workspace, &fixture, &[0]).unwrap_err();
    assert_eq!(
        classification(&partial),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(partial.to_string().contains("full authorized component"));

    let out_of_scope = prepare_adjudication_fixture(&workspace, &fixture, &[9]).unwrap_err();
    assert_eq!(
        classification(&out_of_scope),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    let workspace = Workspace::new("adjudicator-oversized-cluster");
    let oversized_ids = (1..=13)
        .map(|index| format!("F{index}"))
        .collect::<Vec<_>>();
    let oversized_refs = oversized_ids.iter().map(String::as_str).collect::<Vec<_>>();
    let fixture = adjudication_fixture(&workspace, &[oversized_refs]);

    let error = prepare_adjudication_fixture(&workspace, &fixture, &[]).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("partition oversized clusters"));
}

#[test]
fn adjudicator_assignment_binds_cluster_and_resolves_finding_artifacts() {
    let workspace = Workspace::new("adjudicator-assignment");
    let skill = workspace.0.join("skill");
    fs::create_dir_all(skill.join("data-guides")).unwrap();
    fs::create_dir_all(skill.join("pwsh-calls")).unwrap();
    fs::write(skill.join("adjudicate-cluster.md"), "# Adjudicate\n").unwrap();
    fs::write(
        skill.join("pwsh-calls/read-cluster-findings.md"),
        "# Read cluster\n\n& {{SS_AI_EXECUTABLE}} workflow read-cluster-findings\n",
    )
    .unwrap();
    fs::write(skill.join("error-recovery.md"), "Recover exactly.\n").unwrap();
    fs::write(skill.join("workflow-data.md"), "# Workflow\n").unwrap();
    fs::write(skill.join("data-guides/finding-plans.md"), "# Plans\n").unwrap();
    let scope = workspace.put("scope.md", "# Scope\n");
    let candidates = workspace.put(
        "merge-candidates.json",
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "clusters": [{"findingIds":["finding-1","finding-2"]}]
        }))
        .unwrap(),
    );
    let reviewers = workspace.0.join("findings");
    fs::create_dir_all(&reviewers).unwrap();
    fs::write(
        reviewers.join("reviewer.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 3,
            "kind": "reviewer",
            "reviewerId": "reviewer-1",
            "focusArea": "focus.md",
            "findings": [
                {
                    "schemaVersion": 1,
                    "id": "finding-1",
                    "sourceFindingIds": ["finding-1"],
                    "origin": "reviewer",
                    "title": "First issue",
                    "description": "First description",
                    "reasoning": "First reasoning",
                    "consequence": "First consequence",
                    "recommendedAction": "Fix the first issue",
                    "anchor": {"kind":"file","path":"first.rs"}
                },
                {
                    "schemaVersion": 1,
                    "id": "finding-2",
                    "sourceFindingIds": ["finding-2"],
                    "origin": "reviewer",
                    "title": "Second issue",
                    "description": "Second description",
                    "reasoning": "Second reasoning",
                    "consequence": "Second consequence",
                    "recommendedAction": "Fix the second issue",
                    "anchor": {"kind":"file","path":"second.rs"}
                }
            ],
            "removed": [],
            "writeupReceipts": []
        }))
        .unwrap(),
    )
    .unwrap();
    let output = workspace.0.join("cluster-attempt");
    let executable = test_executable(&workspace);

    let result = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "adjudicate",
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
            candidates_path: Some(&candidates),
            cluster_index: Some(0),
            reviewer_directory: Some(&reviewers),
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: true,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap();

    assert_eq!(result["phase"], "adjudicate");
    assert_eq!(result["clusterIndices"], json!([0]));
    assert_eq!(result["findingIds"], json!(["finding-1", "finding-2"]));
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let prompt = collect(assignment, "prompt");
    assert!(prompt.contains("SKILL_ROOT:"));
    assert!(prompt.contains("CLUSTER_INDICES: 0"));
    assert!(prompt.contains("- finding-1 ->"));
    assert!(prompt.contains("- finding-2 ->"));
    assert!(prompt.contains("OUTCOME_DRAFT_PATH:"));
    assert!(prompt.contains(&format!(
        "MERGE_CANDIDATES_SHA256: {}",
        bytes_hash(&fs::read(&candidates).unwrap())
    )));
    let quoted_executable = format!("'{}'", executable.to_str().unwrap().replace('\'', "''"));
    assert!(prompt.contains(&format!(
        "& {quoted_executable} workflow read-cluster-findings"
    )));
    assert!(!prompt.contains("Get-Command ss-ai"));
    let workflow = collect(assignment, "workflowData");
    assert!(workflow.contains("# Plans"));

    for (name, cluster) in [
        ("duplicate-cluster", json!(["finding-1", "finding-1"])),
        ("singleton-cluster", json!(["finding-1"])),
    ] {
        let invalid_candidates = workspace.put(
            &format!("{name}.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "clusters": [{"findingIds": cluster}]
            }))
            .unwrap(),
        );
        assert!(
            create_assignment(
                &AssignmentOptions {
                    shard_manifest_path: None,
                    shard_id: None,
                    phase: "adjudicate",
                    session_state: &workspace.0,
                    scope_path: Some(&scope),
                    output_directory: &workspace.0.join(name),
                    skill_root: &skill,
                    executable: &executable,
                    manifest_path: None,
                    reviewer_id: None,
                    writeup_id: None,
                    filter_manifest_path: None,
                    group_id: None,
                    candidates_path: Some(&invalid_candidates),
                    cluster_index: Some(0),
                    reviewer_directory: Some(&reviewers),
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
    }

    fs::write(
        reviewers.join("reviewer.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 3,
            "kind": "reviewer",
            "reviewerId": "reviewer-1",
            "focusArea": "focus.md",
            "findings": [],
            "removed": [],
            "writeupReceipts": [],
            "unexpected": true
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(
        create_assignment(
            &AssignmentOptions {
                shard_manifest_path: None,
                shard_id: None,
                phase: "adjudicate",
                session_state: &workspace.0,
                scope_path: Some(&scope),
                output_directory: &workspace.0.join("incompatible-artifact"),
                skill_root: &skill,
                executable: &executable,
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: None,
                group_id: None,
                candidates_path: Some(&candidates),
                cluster_index: Some(0),
                reviewer_directory: Some(&reviewers),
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
}

#[test]
fn adjudicator_draft_ingestion_auto_ingests_clean_components_and_rejects_wrong_authority() {
    let workspace = Workspace::new("adjudicator-ingestion");
    let fixture = adjudication_fixture(&workspace, &[vec!["A", "B"], vec!["C", "D"]]);
    let prepared = prepare_adjudication_fixture(&workspace, &fixture, &[]).unwrap();
    let plan_path = workspace.0.join("merge-plan.json");
    workflow_plan::initialize(workflow_plan::PlanKind::MergePlan, &plan_path, &BatchClock).unwrap();
    let candidate_bytes = fs::read(&fixture.candidates).unwrap();
    let candidate_hash = bytes_hash(&candidate_bytes);
    let clusters = [vec!["A", "B"], vec!["C", "D"]];
    let mut drafts = Vec::new();
    for assignment in prepared["prepared"].as_array().unwrap() {
        let outcome_path = PathBuf::from(assignment["outcomeDraftPath"].as_str().unwrap());
        let cluster_indices = assignment["clusterIndices"].as_array().unwrap();
        let outcomes = cluster_indices
            .iter()
            .map(|index| {
                let index = usize::try_from(index.as_u64().unwrap()).unwrap();
                json!({
                    "decision": "keep-separate",
                    "clusterIndices": [index],
                    "findingIds": clusters[index],
                    "reason": "The concerns are independent."
                })
            })
            .collect::<Vec<_>>();
        fs::write(
            &outcome_path,
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "mergeCandidatesPath": fixture.candidates,
                "mergeCandidatesSha256": candidate_hash,
                "clusterIndices": cluster_indices,
                "outcomes": outcomes
            }))
            .unwrap(),
        )
        .unwrap();
        drafts.push(outcome_path);
    }
    let pending_path = workspace.0.join("pending-reconciliation.json");
    let result = findings::ingest_adjudicator_drafts(
        &fixture.candidates,
        &plan_path,
        &pending_path,
        &drafts,
        false,
        &BatchClock,
    )
    .unwrap();
    assert_eq!(result["autoIngestedCount"], 2);
    assert_eq!(result["bufferedConflictCount"], 0);
    let plan =
        workflow_plan::read(workflow_plan::PlanKind::MergePlan, &plan_path, &BatchClock).unwrap();
    assert_eq!(plan.items().len(), 2);
    let replay = findings::ingest_adjudicator_drafts(
        &fixture.candidates,
        &plan_path,
        &pending_path,
        &drafts,
        false,
        &BatchClock,
    )
    .unwrap();
    assert_eq!(replay["autoIngestedCount"], 0);

    let unauthorized: Value = serde_json::from_slice(&fs::read(&drafts[0]).unwrap()).unwrap();
    let mut unauthorized = unauthorized;
    unauthorized["clusterIndices"] = json!([1]);
    unauthorized["outcomes"][0]["clusterIndices"] = json!([1]);
    unauthorized["outcomes"][0]["findingIds"] = json!(clusters[1]);
    fs::write(&drafts[0], serde_json::to_vec(&unauthorized).unwrap()).unwrap();
    let error = findings::ingest_adjudicator_drafts(
        &fixture.candidates,
        &plan_path,
        &workspace.0.join("unauthorized-pending.json"),
        std::slice::from_ref(&drafts[0]),
        false,
        &BatchClock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn adjudicator_draft_ingestion_buffers_oversized_component() {
    let workspace = Workspace::new("adjudicator-buffering");
    let clusters = [
        vec!["A", "B"],
        vec!["A", "C"],
        vec!["A", "D"],
        vec!["A", "E"],
        vec!["A", "F"],
        vec!["A", "G"],
        vec!["A", "H"],
    ];
    let fixture = adjudication_fixture(&workspace, &clusters);
    let prepared = prepare_adjudication_fixture(&workspace, &fixture, &[]).unwrap();
    let assignment = &prepared["prepared"][0];
    assert_eq!(assignment["requiresCoordinatorReconciliation"], true);
    let candidate_hash = bytes_hash(&fs::read(&fixture.candidates).unwrap());
    let mut draft_paths = Vec::new();
    for (cluster_index, assignment) in prepared["prepared"].as_array().unwrap().iter().enumerate() {
        let draft_path = PathBuf::from(assignment["outcomeDraftPath"].as_str().unwrap());
        fs::write(
            &draft_path,
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "mergeCandidatesPath": fixture.candidates,
                "mergeCandidatesSha256": candidate_hash,
                "clusterIndices": [cluster_index],
                "outcomes": [{
                    "decision": "keep-separate",
                    "clusterIndices": [cluster_index],
                    "findingIds": clusters[cluster_index],
                    "reason": "The whole component needs coordinator review."
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        draft_paths.push(draft_path);
    }
    let plan_path = workspace.0.join("merge-plan.json");
    workflow_plan::initialize(workflow_plan::PlanKind::MergePlan, &plan_path, &BatchClock).unwrap();
    let pending_path = workspace.0.join("pending-reconciliation.json");
    let result = findings::ingest_adjudicator_drafts(
        &fixture.candidates,
        &plan_path,
        &pending_path,
        &draft_paths[..2],
        false,
        &BatchClock,
    )
    .unwrap();
    assert_eq!(result["autoIngestedCount"], 0);
    assert_eq!(result["bufferedConflictCount"], 2);
    let result = findings::ingest_adjudicator_drafts(
        &fixture.candidates,
        &plan_path,
        &pending_path,
        &draft_paths[2..],
        false,
        &BatchClock,
    )
    .unwrap();
    assert_eq!(result["bufferedConflictCount"], clusters.len());
    let plan =
        workflow_plan::read(workflow_plan::PlanKind::MergePlan, &plan_path, &BatchClock).unwrap();
    assert!(plan.items().is_empty());
    let pending: Value = serde_json::from_slice(&fs::read(&pending_path).unwrap()).unwrap();
    assert_eq!(
        pending["bufferedDrafts"][0]["requiresCoordinatorReconciliation"],
        true
    );
    assert_eq!(
        pending["bufferedDrafts"][0]["crossDraftFindingOverlap"],
        true
    );

    let merged_path = workspace.0.join("coordinator-merged-finding.json");
    fs::write(
        &merged_path,
        serde_json::to_vec(&json!({
            "title": "Merged component",
            "description": "The component shares one root cause.",
            "reasoning": "All findings overlap through the same issue.",
            "consequence": "The issue remains.",
            "recommendedAction": "Fix the shared cause.",
            "references": [],
            "impactedLocations": [
                {"path": "src/A.rs"}, {"path": "src/B.rs"}, {"path": "src/C.rs"},
                {"path": "src/D.rs"}, {"path": "src/E.rs"}, {"path": "src/F.rs"},
                {"path": "src/G.rs"}, {"path": "src/H.rs"}
            ],
            "anchor": {"kind": "file", "path": "src/A.rs"}
        }))
        .unwrap(),
    )
    .unwrap();
    let component_indices = (0..clusters.len()).collect::<Vec<_>>();
    let component_draft = PathBuf::from(
        prepared["prepared"][0]["outcomeDraftPath"]
            .as_str()
            .unwrap(),
    );
    let complete_reconciliation = json!({
        "schemaVersion": 1,
        "mergeCandidatesPath": fixture.candidates,
        "mergeCandidatesSha256": candidate_hash,
        "clusterIndices": component_indices,
        "outcomes": [{
            "decision": "merge",
            "clusterIndices": component_indices,
            "sourceFindingIds": ["A", "B", "C", "D", "E", "F", "G", "H"],
            "findingPath": merged_path
        }]
    });
    fs::write(
        &component_draft,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "mergeCandidatesPath": fixture.candidates,
            "mergeCandidatesSha256": candidate_hash,
            "clusterIndices": [0, 1],
            "outcomes": [{
                "decision": "merge",
                "clusterIndices": [0, 1],
                "sourceFindingIds": ["A", "B", "C"],
                "findingPath": merged_path
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let partial_error = findings::ingest_adjudicator_drafts(
        &fixture.candidates,
        &plan_path,
        &pending_path,
        std::slice::from_ref(&component_draft),
        true,
        &BatchClock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&partial_error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    fs::write(
        &component_draft,
        serde_json::to_vec(&complete_reconciliation).unwrap(),
    )
    .unwrap();
    let reconciled = findings::ingest_adjudicator_drafts(
        &fixture.candidates,
        &plan_path,
        &pending_path,
        std::slice::from_ref(&component_draft),
        true,
        &BatchClock,
    )
    .unwrap();
    assert_eq!(reconciled["autoIngestedCount"], 1);
    assert_eq!(reconciled["bufferedConflictCount"], 0);
    let pending: Value = serde_json::from_slice(&fs::read(pending_path).unwrap()).unwrap();
    assert!(pending["bufferedDrafts"].as_array().unwrap().is_empty());
    let plan =
        workflow_plan::read(workflow_plan::PlanKind::MergePlan, &plan_path, &BatchClock).unwrap();
    assert_eq!(plan.items().len(), 1);
}

#[test]
fn adjudicator_draft_ingestion_rejects_mixed_merge_destinations() {
    let workspace = Workspace::new("adjudicator-destination");
    let fixture = adjudication_fixture(&workspace, &[vec!["A", "B"]]);
    let reviewer_path = fixture.reviewers.join("reviewer.json");
    let mut reviewer: Value = serde_json::from_slice(&fs::read(&reviewer_path).unwrap()).unwrap();
    reviewer["findings"][0]["followUp"] = json!({
        "threadId": "thread-1",
        "commentId": "comment-1"
    });
    fs::write(&reviewer_path, serde_json::to_vec(&reviewer).unwrap()).unwrap();
    let prepared = prepare_adjudication_fixture(&workspace, &fixture, &[]).unwrap();
    let assignment = &prepared["prepared"][0];
    let merged_path = workspace.0.join("merged-finding.json");
    fs::write(
        &merged_path,
        serde_json::to_vec(&json!({
            "title": "Merged concern",
            "description": "Shared concern.",
            "reasoning": "Both findings share a cause.",
            "consequence": "The issue remains.",
            "recommendedAction": "Fix the shared cause.",
            "references": [],
            "impactedLocations": [
                {"path": "src/A.rs"},
                {"path": "src/B.rs"}
            ],
            "anchor": {"kind": "file", "path": "src/A.rs"}
        }))
        .unwrap(),
    )
    .unwrap();
    let draft_path = PathBuf::from(assignment["outcomeDraftPath"].as_str().unwrap());
    fs::write(
        &draft_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "mergeCandidatesPath": fixture.candidates,
            "mergeCandidatesSha256": bytes_hash(&fs::read(&fixture.candidates).unwrap()),
            "clusterIndices": [0],
            "outcomes": [{
                "decision": "merge",
                "clusterIndices": [0],
                "sourceFindingIds": ["A", "B"],
                "findingPath": merged_path
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let plan_path = workspace.0.join("merge-plan.json");
    workflow_plan::initialize(workflow_plan::PlanKind::MergePlan, &plan_path, &BatchClock).unwrap();
    let error = findings::ingest_adjudicator_drafts(
        &fixture.candidates,
        &plan_path,
        &workspace.0.join("pending-reconciliation.json"),
        std::slice::from_ref(&draft_path),
        false,
        &BatchClock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn oversized_first_adjudicator_assignment_is_rejected() {
    let workspace = Workspace::new("oversized-adjudicator-batch");
    let skill = workspace.0.join("skill");
    fs::create_dir_all(skill.join("data-guides")).unwrap();
    fs::create_dir_all(skill.join("pwsh-calls")).unwrap();
    fs::write(skill.join("adjudicate-cluster.md"), "# Adjudicate\n").unwrap();
    fs::write(
        skill.join("pwsh-calls/read-cluster-findings.md"),
        "# Read cluster\n",
    )
    .unwrap();
    fs::write(skill.join("error-recovery.md"), "Recover exactly.\n").unwrap();
    fs::write(skill.join("workflow-data.md"), "# Workflow\n").unwrap();
    fs::write(skill.join("data-guides/finding-plans.md"), "# Plans\n").unwrap();
    let scope = workspace.put("scope.md", "# Scope\n");
    let candidates = workspace.put(
        "merge-candidates.json",
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "clusters":[{"findingIds":["finding-1","finding-2"]}]
        }))
        .unwrap(),
    );
    let reviewers = workspace.0.join("findings");
    fs::create_dir_all(&reviewers).unwrap();
    fs::write(
        reviewers.join("reviewer.json"),
        serde_json::to_vec(&json!({
            "schemaVersion":3,
            "kind":"reviewer",
            "reviewerId":"reviewer-1",
            "focusArea":"focus.md",
            "findings":[
                {
                    "schemaVersion":1,
                    "id":"finding-1",
                    "sourceFindingIds":["finding-1"],
                    "origin":"reviewer",
                    "title":"First issue",
                    "description":"Description",
                    "reasoning":"Reasoning",
                    "consequence":"Consequence",
                    "recommendedAction":"Fix",
                    "anchor":{"kind":"file","path":"first.rs"}
                },
                {
                    "schemaVersion":1,
                    "id":"finding-2",
                    "sourceFindingIds":["finding-2"],
                    "origin":"reviewer",
                    "title":"Second issue",
                    "description":"Description",
                    "reasoning":"Reasoning",
                    "consequence":"Consequence",
                    "recommendedAction":"Fix",
                    "anchor":{"kind":"file","path":"second.rs"}
                }
            ],
            "removed":[],
            "writeupReceipts":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let executable = workspace.0.join("x".repeat(5_000));
    let error = prepare_adjudicator_assignments(
        &PrepareAdjudicatorAssignmentsOptions {
            candidates_path: &candidates,
            reviewer_directory: &reviewers,
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("attempts"),
            skill_root: &skill,
            executable: &executable,
            manifest_path: None,
            context_path: None,
            cluster_indices: &[0],
            repository_instructions: true,
            include_pre_existing: false,
            max_bytes: 4 * 1024,
            expected_commit: None,
            expected_generation: None,
        },
        &BatchClock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("max-bytes"));
    assert!(
        fs::read_dir(workspace.0.join("attempts"))
            .unwrap()
            .all(|entry| !entry.unwrap().file_type().unwrap().is_dir())
    );
}

#[test]
fn manifest_adjudication_accepts_initialized_excluded_reviewer_artifacts() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("mixed-manifest-adjudication");
    let clock = BatchClock;
    let source = workspace.0.join("source.rs");
    let file = json!({"path":source,"sizeBytes":1,"change":"modified"});
    let inventory = workspace.put(
        "inventory.json",
        serde_json::to_vec(&json!([file])).unwrap(),
    );
    let groups = workspace.put(
        "groups.json",
        serde_json::to_vec(&json!([{"groupId":"group-001","files":[file]}])).unwrap(),
    );
    let focus = workspace.0.join("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("active.md"), "# Active\n\nReview the code.").unwrap();
    fs::write(focus.join("excluded.md"), "# Excluded\n\nReview the docs.").unwrap();
    let initial = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.0.join("initial-work"),
        None,
        Some(&workspace.0.join("initial-artifacts")),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(initial["manifestPath"].as_str().unwrap());
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let excluded_reviewer = manifest["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|reviewer| {
            Path::new(reviewer["focusArea"].as_str().unwrap()).file_name()
                == Some(OsStr::new("excluded.md"))
        })
        .unwrap();
    let excluded_focus_id = excluded_reviewer["focusAreaId"]
        .as_str()
        .unwrap()
        .to_owned();
    let filter_decisions_path = PathBuf::from(manifest["filterDecisionsPath"].as_str().unwrap());
    let mut filter_decisions: Value =
        serde_json::from_slice(&fs::read(&filter_decisions_path).unwrap()).unwrap();
    let excluded_decision = filter_decisions["groups"][0]["decisions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|decision| decision["focusAreaId"] == excluded_focus_id)
        .unwrap();
    excluded_decision["relevant"] = json!(false);
    let exclusion_reason = excluded_decision["reason"].clone();
    fs::write(
        filter_decisions_path,
        serde_json::to_vec(&filter_decisions).unwrap(),
    )
    .unwrap();
    let excluded_position = manifest["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .position(|reviewer| reviewer["focusAreaId"] == excluded_focus_id)
        .unwrap();
    manifest["reviewers"][excluded_position]["dispatch"] = json!("excluded");
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let excluded = &manifest["reviewers"][excluded_position];
    let excluded_queue_path = PathBuf::from(excluded["fileGroupQueuePath"].as_str().unwrap());
    let mut excluded_queue: Value =
        serde_json::from_slice(&fs::read(&excluded_queue_path).unwrap()).unwrap();
    excluded_queue["items"] = json!([]);
    excluded_queue["inProgress"] = Value::Null;
    excluded_queue["completedGroupIds"] = excluded["assignedGroupIds"].clone();
    excluded_queue["detectionStatus"] = json!("complete");
    let exclusion_scope =
        format!("Semantic relevance filter (precursor matrix): Excluded ({excluded_focus_id})");
    excluded_queue["assessments"] = json!([{
        "groupId":"group-001",
        "path":source,
        "disposition":"excluded",
        "scope":exclusion_scope,
        "reason":exclusion_reason
    }]);
    fs::write(
        &excluded_queue_path,
        serde_json::to_vec(&excluded_queue).unwrap(),
    )
    .unwrap();
    let active = manifest["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|reviewer| {
            Path::new(reviewer["focusArea"].as_str().unwrap()).file_name()
                == Some(OsStr::new("active.md"))
        })
        .unwrap();
    assert_eq!(active["dispatch"], "review");
    assert_eq!(excluded["dispatch"], "excluded");

    let active_queue_path = PathBuf::from(active["fileGroupQueuePath"].as_str().unwrap());
    let mut active_queue: Value =
        serde_json::from_slice(&fs::read(&active_queue_path).unwrap()).unwrap();
    active_queue["items"] = json!([]);
    active_queue["inProgress"] = Value::Null;
    active_queue["completedGroupIds"] = active["assignedGroupIds"].clone();
    active_queue["assessments"] = json!([{
        "groupId":"group-001",
        "path":source,
        "disposition":"reviewed",
        "scope":"",
        "reason":""
    }]);
    active_queue["detectionStatus"] = json!("complete");
    fs::write(
        &active_queue_path,
        serde_json::to_vec(&active_queue).unwrap(),
    )
    .unwrap();
    let artifact_path = PathBuf::from(active["artifactPath"].as_str().unwrap());
    fs::write(
        artifact_path,
        serde_json::to_vec(&json!({
            "schemaVersion":3,
            "kind":"reviewer",
            "reviewerId":active["reviewerId"],
            "focusArea":active["focusArea"],
            "findings":[
                {
                    "schemaVersion":1,
                    "id":"finding-1",
                    "sourceFindingIds":["finding-1"],
                    "origin":"reviewer",
                    "title":"First issue",
                    "description":"Description",
                    "reasoning":"Reasoning",
                    "consequence":"Consequence",
                    "recommendedAction":"Fix it",
                    "anchor":{"kind":"file","path":"source.rs"}
                },
                {
                    "schemaVersion":1,
                    "id":"finding-2",
                    "sourceFindingIds":["finding-2"],
                    "origin":"reviewer",
                    "title":"Second issue",
                    "description":"Description",
                    "reasoning":"Reasoning",
                    "consequence":"Consequence",
                    "recommendedAction":"Fix it",
                    "anchor":{"kind":"file","path":"source.rs"}
                }
            ],
            "removed":[],
            "writeupReceipts":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let dispatch_path = PathBuf::from(manifest["focusAreaQueuePath"].as_str().unwrap());
    fs::write(
        dispatch_path,
        serde_json::to_vec(&json!({
            "schemaVersion":2,
            "kind":"focusAreas",
            "items":[],
            "claimed":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let candidates = workspace.put(
        "candidates.json",
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "clusters":[{"findingIds":["finding-1","finding-2"]}]
        }))
        .unwrap(),
    );
    let scope = PathBuf::from(manifest["scopePath"].as_str().unwrap());
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    review_work::list_pending_writeups_for_manifest(
        &manifest_path,
        Some(&[active["reviewerId"].as_str().unwrap().to_owned()]),
        None,
        10,
        &clock,
    )
    .unwrap();

    let result = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "adjudicate",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &workspace.0.join("adjudication-attempt"),
            skill_root: &skill,
            executable: &test_executable(&workspace),
            manifest_path: Some(&manifest_path),
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: Some(&candidates),
            cluster_index: Some(0),
            reviewer_directory: Some(&workspace.0.join("initial-artifacts")),
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &clock,
    )
    .unwrap();

    assert_eq!(result["phase"], "adjudicate");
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
fn missing_nullable_pinned_commit_is_not_a_valid_assignment() {
    let workspace = Workspace::new("missing-pinned-commit");
    let scope = workspace.put("scope.md", "scope");
    let result = create(&workspace, "references", &scope);
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let mut record: Value = serde_json::from_slice(&fs::read(assignment).unwrap()).unwrap();

    assert!(record["pinnedCommit"].is_null());
    record.as_object_mut().unwrap().remove("pinnedCommit");
    fs::write(assignment, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(read_document(assignment, "scope", 0, &TestClock).is_err());
    assert!(read_documents(assignment, None, 0, OUTPUT_LIMIT, &TestClock).is_err());

    record["pinnedCommit"] = Value::Null;
    fs::write(assignment, serde_json::to_vec(&record).unwrap()).unwrap();
    let page = read_document(assignment, "scope", 0, &TestClock).unwrap();
    assert_eq!(page["content"], "scope");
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
    let transaction = FileTransaction::open(&diagnostics, &TestClock).unwrap();
    drop(transaction);
}

/// A non-file diagnostics lock fails immediately without consuming the record.
#[test]
fn diagnostics_lock_directory_prevents_reading_without_mutation() {
    let workspace = Workspace::new("diagnostics-lock-directory");
    let scope = workspace.put("scope.md", "scope");
    let result = create(&workspace, "references", &scope);
    let assignment = Path::new(result["assignmentPath"].as_str().unwrap());
    let diagnostics = workspace.0.join("attempt O'Brien/input-diagnostics.json");
    let original = fs::read(&diagnostics).unwrap();
    let lock_path = format!("{}.lock", diagnostics.display());
    fs::remove_file(&lock_path).unwrap();
    #[expect(
        clippy::create_dir,
        reason = "A real directory is the unavailable lock path under test"
    )]
    fs::create_dir(lock_path).unwrap();

    assert!(read_document(assignment, "scope", 0, &TestClock).is_err());
    assert_eq!(fs::read(&diagnostics).unwrap(), original);
}

#[test]
fn skill_root_must_be_explicit_and_absolute() {
    let workspace = Workspace::new("skill-root");
    let scope = workspace.put("scope.md", "scope");
    let executable = test_executable(&workspace);
    let options = AssignmentOptions {
        shard_manifest_path: None,
        shard_id: None,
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
        candidates_path: None,
        cluster_index: None,
        reviewer_directory: None,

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
fn worker_assignment_requires_verified_source_before_publication() {
    let workspace = Workspace::new("missing-source-assignment");
    let scope = workspace.put("scope.md", "scope");
    let source_path = workspace.0.join("review-source.json");
    fs::remove_file(source_path).unwrap();
    let output = workspace.0.join("blocked-attempt");
    let error = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "references",
            session_state: &workspace.0,
            scope_path: Some(&scope),
            output_directory: &output,
            skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            executable: &test_executable(&workspace),
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &TestClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("source record is missing"));
    assert!(!output.exists());
}

#[test]
fn worker_assignment_enforces_expected_source_before_publication() {
    let workspace = Workspace::new("expected-source-assignment");
    let scope = workspace.put("scope.md", "scope");
    let output = workspace.0.join("blocked-expectation-attempt");
    let options = AssignmentOptions {
        shard_manifest_path: None,
        shard_id: None,
        phase: "references",
        session_state: &workspace.0,
        scope_path: Some(&scope),
        output_directory: &output,
        skill_root: &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
        executable: &test_executable(&workspace),
        manifest_path: None,
        reviewer_id: None,
        writeup_id: None,
        filter_manifest_path: None,
        group_id: None,
        candidates_path: None,
        cluster_index: None,
        reviewer_directory: None,
        context_path: None,
        continuation_path: None,
        resume: false,
        repository_instructions: false,
        include_pre_existing: false,
    };
    create_assignment_with_expectations(&options, None, Some(2), &TestClock).unwrap_err();
    assert!(!output.exists());

    let output = workspace.0.join("accepted-expectation-attempt");
    let options = AssignmentOptions {
        output_directory: &output,
        ..options
    };
    let result = create_assignment_with_expectations(&options, None, Some(1), &TestClock).unwrap();
    assert_eq!(result["source"]["generation"], 1);
    assert_eq!(result["source"]["pinnedCommit"], Value::Null);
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
        shard_manifest_path: None,
        shard_id: None,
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
        candidates_path: None,
        cluster_index: None,
        reviewer_directory: None,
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
        shard_manifest_path: None,
        shard_id: None,
        output_directory: &new_output,
        ..options
    };
    assert!(create_assignment(&options, clock).is_err());
    assert!(!new_output.exists());
}

#[test]
#[expect(
    clippy::cognitive_complexity,
    reason = "The integration test validates the complete batched preparation transaction and rollback matrix"
)]
fn prepares_reviewers_atomically_and_updates_replacement_claims() {
    use std::num::NonZeroUsize;

    let workspace = Workspace::new("budget");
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
    // Apostrophes are legal path characters but double when PowerShell quotes an
    // assignment path. Four short nested segments therefore place the cutoff
    // independently of the OS temp-directory length while remaining below
    // Windows MAX_PATH and the per-segment filesystem limit.
    let attempts = workspace
        .0
        .join("''''''''''''''''''''''''")
        .join("''''''''''''''''''''''''")
        .join("''''''''''''''''''''''''")
        .join("''''''''''''''''''''''''");
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let queue_path = PathBuf::from(manifest["focusAreaQueuePath"].as_str().unwrap());
    let original_queue = fs::read(&queue_path).unwrap();
    let source_path = workspace.0.join("review-source.json");
    let source = fs::read(&source_path).unwrap();
    fs::remove_file(&source_path).unwrap();
    assert!(
        prepare_next_reviewers(
            &PrepareNextReviewersOptions {
                manifest_path: &manifest_path,
                session_state: &workspace.0,
                output_directory: &attempts,
                skill_root: &skill,
                executable: &executable,
                count: NonZeroUsize::new(2),
                context_path: None,
                max_bytes: 64 * 1024,
                expected_commit: None,
                expected_generation: None,
            },
            &clock,
        )
        .is_err()
    );
    assert_eq!(fs::read(&queue_path).unwrap(), original_queue);
    assert!(!attempts.exists());
    fs::write(source_path, source).unwrap();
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
                count: NonZeroUsize::new(2),
                context_path: None,
                max_bytes: 64 * 1024,
                expected_commit: None,
                expected_generation: None,
            },
            &clock,
        )
        .is_err()
    );
    assert_eq!(
        fs::read(&queue_path).unwrap(),
        serde_json::to_vec(&broken_queue).unwrap()
    );
    let orphan = attempts.join("focus-001-p01-attempt-001");
    assert!(orphan.is_dir());
    for name in [
        "assignment.json",
        "prompt.md",
        "workflow-data.md",
        "input-diagnostics.json",
    ] {
        assert!(!orphan.join(name).exists(), "{name}");
    }

    fs::write(&queue_path, &original_queue).unwrap();
    let budget_result = prepare_next_reviewers(
        &PrepareNextReviewersOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &executable,
            count: NonZeroUsize::new(total_reviewers),
            context_path: None,
            max_bytes: 4 * 1024,
            expected_commit: None,
            expected_generation: None,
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
    assert_eq!(
        fs::read_dir(&attempts)
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_dir())
            .count(),
        budget_claimed.saturating_add(1)
    );
    assert_short_temp_root_budget_split(&budget_result, &workspace.0);
    let expected_unclaimed = serde_json::from_slice::<Value>(&original_queue).unwrap()["items"]
        [budget_claimed]["reviewerId"]
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&queue_path).unwrap()).unwrap()["items"][0]["reviewerId"],
        expected_unclaimed
    );
    for item in budget_result["items"].as_array().unwrap() {
        dispatch_ledger::resolve(
            DispatchPool::Reviewers,
            &manifest_path,
            item["attemptName"].as_str().unwrap(),
            DispatchState::Abandoned,
            None,
            &clock,
        )
        .unwrap();
    }
    let result = prepare_next_reviewers(
        &PrepareNextReviewersOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &attempts,
            skill_root: &skill,
            executable: &executable,
            count: Some(NonZeroUsize::MIN),
            context_path: None,
            max_bytes: 64 * 1024,
            expected_commit: None,
            expected_generation: None,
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
        "focus-001-p01-attempt-002"
    );
    assert!(Path::new(queue["claimed"][0]["attemptDirectory"].as_str().unwrap()).is_absolute());

    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest_path,
        result["items"][0]["attemptName"].as_str().unwrap(),
        DispatchState::Failed,
        None,
        &clock,
    )
    .unwrap();
    let race_a = attempts.join("race").join("replacement-a");
    let race_b = attempts.join("race").join("replacement-b");
    fs::create_dir_all(&race_a).unwrap();
    fs::create_dir_all(&race_b).unwrap();
    let queue_owner = FileTransaction::open_existing_parent(&queue_path, &clock).unwrap();
    let (events, event_reader) = mpsc::channel();
    let (release_a, wait_a) = mpsc::channel();
    let (release_b, wait_b) = mpsc::channel();
    let scope_path = PathBuf::from(
        serde_json::from_slice::<Value>(&fs::read(&manifest_path).unwrap()).unwrap()["scopePath"]
            .as_str()
            .unwrap(),
    );
    thread::scope(|scope| {
        let session = workspace.0.as_path();
        let manifest_path = manifest_path.as_path();
        let skill = skill.as_path();
        let executable = executable.as_path();
        let scope_path = scope_path.as_path();
        let run = |id, output, release| {
            let events = events.clone();
            scope.spawn(move || {
                create_assignment(
                    &AssignmentOptions {
                        shard_manifest_path: None,
                        shard_id: None,
                        phase: "review",
                        session_state: session,
                        scope_path: Some(scope_path),
                        output_directory: output,
                        skill_root: skill,
                        executable,
                        manifest_path: Some(manifest_path),
                        reviewer_id: Some("focus-001-p01"),
                        writeup_id: None,
                        filter_manifest_path: None,
                        group_id: None,
                        candidates_path: None,
                        cluster_index: None,
                        reviewer_directory: None,
                        context_path: None,
                        continuation_path: None,
                        resume: true,
                        repository_instructions: false,
                        include_pre_existing: false,
                    },
                    &ContendedClock {
                        id,
                        events,
                        release,
                        reported: Cell::new(false),
                    },
                )
            })
        };
        let first = run("first replacement", &race_a, wait_a);
        let second = run("second replacement", &race_b, wait_b);
        let mut waiting = BTreeSet::new();
        for _ in 0..2 {
            match event_reader.recv().unwrap() {
                ReadEvent::Waiting(id) => {
                    assert!(waiting.insert(id));
                }
                ReadEvent::Complete(id, _) => panic!("Unexpected completion from {id}"),
            }
        }
        drop(queue_owner);
        release_a.send(()).unwrap();
        let first_result = first.join().unwrap();
        assert!(first_result.is_ok());
        release_b.send(()).unwrap();
        let second_error = second.join().unwrap().unwrap_err();
        assert_eq!(
            classification(&second_error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
        dispatch_ledger::resolve(
            DispatchPool::Reviewers,
            manifest_path,
            first_result.unwrap()["attemptName"].as_str().unwrap(),
            DispatchState::Abandoned,
            None,
            &clock,
        )
        .unwrap();
    });
    let queue_before_pending_replacement = fs::read(&queue_path).unwrap();
    let pending_reviewer = serde_json::from_slice::<Value>(&queue_before_pending_replacement)
        .unwrap()["items"][0]["reviewerId"]
        .as_str()
        .unwrap()
        .to_owned();
    let pending_replacement = attempts.join("pending").join("retry");
    let pending_error = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "review",
            session_state: &workspace.0,
            scope_path:
                Some(
                    Path::new(
                        serde_json::from_slice::<Value>(&fs::read(&manifest_path).unwrap())
                            .unwrap()["scopePath"]
                            .as_str()
                            .unwrap(),
                    ),
                ),
            output_directory: &pending_replacement,
            skill_root: &skill,
            executable: &executable,
            manifest_path: Some(&manifest_path),
            reviewer_id: Some(&pending_reviewer),
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: true,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&pending_error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    assert_eq!(
        fs::read(&queue_path).unwrap(),
        queue_before_pending_replacement
    );
    assert!(!pending_replacement.exists());
    let replacement = attempts.join("A").join("retry");
    fs::create_dir_all(&replacement).unwrap();
    let scope = PathBuf::from(
        serde_json::from_slice::<Value>(&fs::read(&manifest_path).unwrap()).unwrap()["scopePath"]
            .as_str()
            .unwrap(),
    );
    let replacement_result = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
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
                shard_manifest_path: None,
                shard_id: None,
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
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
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
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest_path,
        "focus-001-p01-retry",
        DispatchState::Abandoned,
        None,
        &clock,
    )
    .unwrap();

    let second_result = create_assignment(
        &AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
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
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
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
                shard_manifest_path: None,
                shard_id: None,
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
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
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
