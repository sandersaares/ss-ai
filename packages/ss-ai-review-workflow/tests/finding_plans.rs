//! Exercises persistent finding and plan operations together.
#![allow(
    clippy::assertions_on_result_states,
    clippy::indexing_slicing,
    reason = "Tests use fixed fixture shapes and assert operation failures directly"
)]

use std::cell::RefCell;
use std::fs;
use std::num::NonZeroUsize;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_workflow::{
    findings, focus_area_expansion, focus_area_generation, focus_area_map, focus_area_source,
    focus_cache, instruction_sources, review_work, worker_input, workflow_plan,
};
use ss_ai_runtime::{Clock, FileTransaction, SystemClock, fail};
use tempfile::{Builder, TempDir};

/// Keeps test files in an OS-managed temporary directory outside the checkout.
struct TestDirectory(TempDir);

impl TestDirectory {
    fn new(name: &str) -> Self {
        Self(
            Builder::new()
                .prefix(&format!("ss-ai-finding-plans-{name}-"))
                .tempdir()
                .unwrap(),
        )
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
}

/// Builds a complete stored record for consolidated removal contract tests.
fn stored_consolidated_finding(id: &str, origin: &str, source_ids: &[&str]) -> Value {
    json!({
        "schemaVersion": 1,
        "id": id,
        "sourceFindingIds": source_ids,
        "origin": origin,
        "title": format!("Problem {id}"),
        "description": "Description",
        "reasoning": "Reasoning",
        "consequence": "Consequence",
        "recommendedAction": "Fix",
        "anchor": {"kind": "file", "path": "src/lib.rs"}
    })
}

#[test]
fn subsumed_removal_accepts_sources_named_by_surviving_synthesis_finding() {
    let directory = TestDirectory::new("subsumed-removal");
    let artifact = directory.path("findings.json");
    let authored = directory.path("synthesis.json");
    fs::write(
        &artifact,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [
                stored_consolidated_finding("F1", "reviewer", &[]),
                stored_consolidated_finding("F2", "reviewer", &[])
            ],
            "removed": []
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &authored,
        serde_json::to_vec(&json!({
            "title": "Shared boundary problem",
            "description": "Both sources share a boundary failure.",
            "reasoning": "The same missing invariant explains both claims.",
            "consequence": "The review misses one systemic correction.",
            "recommendedAction": "Restore the shared invariant.",
            "anchor": {"path": "src/lib.rs"}
        }))
        .unwrap(),
    )
    .unwrap();
    let clock = FixedClock;
    let replacement = findings::add(
        &artifact,
        &authored,
        "synthesis",
        &["F1".into(), "F2".into()],
        &clock,
    )
    .unwrap();

    findings::remove_with_requirement(
        &artifact,
        &[
            ("F1".into(), "Fully subsumed".into()),
            ("F2".into(), "Fully subsumed".into()),
        ],
        findings::RemovalRequirement::SubsumedBySynthesis,
        &clock,
    )
    .unwrap();

    let result = findings::read_artifact(&artifact, &clock).unwrap();
    assert_eq!(result["findings"].as_array().unwrap().len(), 1);
    assert_eq!(result["findings"][0]["id"], replacement);
    assert_eq!(result["removed"].as_array().unwrap().len(), 2);
}

#[test]
fn subsumed_removal_rejects_unsubsumed_finding_without_mutating_artifact() {
    let directory = TestDirectory::new("unsubsumed-removal");
    let artifact = directory.path("findings.json");
    fs::write(
        &artifact,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [
                stored_consolidated_finding("F1", "reviewer", &[]),
                stored_consolidated_finding("F2", "reviewer", &["F1"])
            ],
            "removed": []
        }))
        .unwrap(),
    )
    .unwrap();
    let before = fs::read(&artifact).unwrap();

    let error = findings::remove_with_requirement(
        &artifact,
        &[("F1".into(), "Guidance conflict".into())],
        findings::RemovalRequirement::SubsumedBySynthesis,
        &FixedClock,
    )
    .unwrap_err();

    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("F1"), "{error}");
    assert_eq!(fs::read(&artifact).unwrap(), before);
}

#[test]
fn subsumed_removal_rejects_removing_the_replacing_synthesis_finding_in_same_batch() {
    let directory = TestDirectory::new("subsumed-replacement-removal");
    let artifact = directory.path("findings.json");
    fs::write(
        &artifact,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [
                stored_consolidated_finding("F1", "reviewer", &[]),
                stored_consolidated_finding("F3", "synthesis", &["F1"])
            ],
            "removed": []
        }))
        .unwrap(),
    )
    .unwrap();
    let before = fs::read(&artifact).unwrap();

    let error = findings::remove_with_requirement(
        &artifact,
        &[
            ("F1".into(), "Fully subsumed".into()),
            ("F3".into(), "Remove replacement".into()),
        ],
        findings::RemovalRequirement::SubsumedBySynthesis,
        &FixedClock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("F1"), "{error}");
    assert_eq!(fs::read(&artifact).unwrap(), before);
}

#[test]
fn subsumed_removal_allows_partial_subsumption_when_subset_of_sources_removed() {
    let directory = TestDirectory::new("partial-subsumed-removal");
    let artifact = directory.path("findings.json");
    fs::write(
        &artifact,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [
                stored_consolidated_finding("F1", "reviewer", &[]),
                stored_consolidated_finding("F2", "reviewer", &[]),
                stored_consolidated_finding("F3", "synthesis", &["F1", "F2"])
            ],
            "removed": []
        }))
        .unwrap(),
    )
    .unwrap();

    findings::remove_with_requirement(
        &artifact,
        &[("F1".into(), "Covered by synthesis".into())],
        findings::RemovalRequirement::SubsumedBySynthesis,
        &FixedClock,
    )
    .unwrap();

    let result = findings::read_artifact(&artifact, &FixedClock).unwrap();
    let ids = result["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| finding["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["F2", "F3"]);
}

/// Holds the paths used by an oversized adjudication reconciliation fixture.
struct ReconciliationFixture {
    /// Owns every fixture file for the test's duration.
    _directory: TestDirectory,
    /// Authoritative immutable candidate plan.
    candidates_path: PathBuf,
    /// Merge plan receiving reconciled outcomes.
    plan_path: PathBuf,
    /// Durable pending and completed reconciliation state.
    pending_path: PathBuf,
    /// Draft path owned by one assignment in the component.
    reconciled_draft_path: PathBuf,
}

/// Creates a buffered oversized component with one coordinator draft ready.
fn reconciliation_fixture(name: &str) -> ReconciliationFixture {
    let directory = TestDirectory::new(name);
    let clusters = [
        vec!["A", "B"],
        vec!["A", "C"],
        vec!["A", "D"],
        vec!["A", "E"],
        vec!["A", "F"],
        vec!["A", "G"],
        vec!["A", "H"],
    ];
    let candidates_path = directory.path("merge-candidates.json");
    fs::write(
        &candidates_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "clusters": clusters
                .iter()
                .map(|finding_ids| json!({ "findingIds": finding_ids }))
                .collect::<Vec<_>>()
        }))
        .unwrap(),
    )
    .unwrap();
    let reviewer_directory = directory.path("reviewers");
    fs::create_dir_all(&reviewer_directory).unwrap();
    let reviewer_findings = ["A", "B", "C", "D", "E", "F", "G", "H"]
        .into_iter()
        .map(|id| {
            json!({
                "schemaVersion": 1,
                "id": id,
                "sourceFindingIds": [id],
                "origin": "reviewer",
                "title": format!("Issue {id}"),
                "description": "Description",
                "reasoning": "Reasoning",
                "consequence": "Consequence",
                "recommendedAction": "Fix",
                "anchor": { "kind": "file", "path": format!("src/{id}.rs") }
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        reviewer_directory.join("reviewer.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 3,
            "kind": "reviewer",
            "reviewerId": "reviewer-1",
            "focusArea": "focus.md",
            "findings": reviewer_findings,
            "removed": [],
            "writeupReceipts": []
        }))
        .unwrap(),
    )
    .unwrap();
    findings::build_index(
        &reviewer_directory,
        &directory.path("finding-index.json"),
        &SystemClock::default(),
    )
    .unwrap();

    let mut draft_paths = Vec::new();
    for cluster_index in 0..clusters.len() {
        let attempt_directory = directory.path(&format!("attempt-{cluster_index}"));
        fs::create_dir_all(&attempt_directory).unwrap();
        let draft_path = attempt_directory.join("outcome.json");
        fs::write(
            attempt_directory.join("assignment.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": 4,
                "phase": "adjudicate",
                "resume": false,
                "sourceRoot": directory.0.path(),
                "sourceGeneration": 1,
                "pinnedCommit": null,
                "diagnosticsPath": directory.path("input-diagnostics.json"),
                "contextPath": null,
                "candidatesPath": candidates_path,
                "clusterIndices": [cluster_index],
                "componentId": "component-001",
                "grouped": false,
                "oversizedComponent": true,
                "componentClusterCount": clusters.len(),
                "componentFindingCount": 8,
                "requiresCoordinatorReconciliation": true,
                "documents": [
                    {
                        "id": "prompt",
                        "path": directory.path("prompt.md"),
                        "sha256": "A".repeat(64),
                        "sizeBytes": 1,
                        "lineCount": 1
                    },
                    {
                        "id": "scope",
                        "path": directory.path("scope.md"),
                        "sha256": "B".repeat(64),
                        "sizeBytes": 1,
                        "lineCount": 1
                    },
                    {
                        "id": "workflowData",
                        "path": directory.path("workflow-data.md"),
                        "sha256": "C".repeat(64),
                        "sizeBytes": 1,
                        "lineCount": 1
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            &draft_path,
            serde_json::to_vec(&json!({
                "outcomes": [{
                    "decision": "keep-separate",
                    "clusterIndices": [cluster_index],
                    "reason": "The concerns require component reconciliation."
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        draft_paths.push(draft_path);
    }
    let plan_path = directory.path("merge-plan.json");
    workflow_plan::initialize(
        workflow_plan::PlanKind::MergePlan,
        &plan_path,
        &SystemClock::default(),
    )
    .unwrap();
    let pending_path = directory.path("pending-reconciliation.json");
    let buffered = findings::ingest_adjudicator_drafts(
        &candidates_path,
        &plan_path,
        &pending_path,
        &draft_paths,
        false,
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(buffered["bufferedConflictCount"], clusters.len());

    let reconciled_draft_path = draft_paths[0].clone();
    fs::write(
        &reconciled_draft_path,
        serde_json::to_vec(&json!({
            "outcomes": clusters
                .iter()
                .enumerate()
                .map(|(cluster_index, _finding_ids)| json!({
                    "decision": "keep-separate",
                    "clusterIndices": [cluster_index],
                    "reason": "The component concerns are independent."
                }))
                .collect::<Vec<_>>()
        }))
        .unwrap(),
    )
    .unwrap();
    ReconciliationFixture {
        _directory: directory,
        candidates_path,
        plan_path,
        pending_path,
        reconciled_draft_path,
    }
}

#[test]
fn reconciled_adjudication_exact_retry_is_idempotent() {
    let fixture = reconciliation_fixture("reconciled-retry");
    let committed = findings::ingest_adjudicator_drafts(
        &fixture.candidates_path,
        &fixture.plan_path,
        &fixture.pending_path,
        std::slice::from_ref(&fixture.reconciled_draft_path),
        true,
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(committed["autoIngestedCount"], 1);
    assert_eq!(committed["bufferedConflictCount"], 0);
    assert_eq!(committed["pendingCount"], 0);

    let replayed = findings::ingest_adjudicator_drafts(
        &fixture.candidates_path,
        &fixture.plan_path,
        &fixture.pending_path,
        std::slice::from_ref(&fixture.reconciled_draft_path),
        true,
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(replayed["autoIngestedCount"], 0);
    assert_eq!(replayed["bufferedConflictCount"], 0);
    assert_eq!(replayed["pendingCount"], 0);
    let plan = workflow_plan::read(
        workflow_plan::PlanKind::MergePlan,
        &fixture.plan_path,
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(plan.items().len(), 7);
    let pending: Value = serde_json::from_slice(&fs::read(&fixture.pending_path).unwrap()).unwrap();
    assert!(pending["bufferedDrafts"].as_array().unwrap().is_empty());
    assert_eq!(pending["reconciledComponents"].as_array().unwrap().len(), 1);
}

#[test]
fn reconciled_adjudication_modified_retry_fails_closed() {
    let fixture = reconciliation_fixture("reconciled-conflict");
    findings::ingest_adjudicator_drafts(
        &fixture.candidates_path,
        &fixture.plan_path,
        &fixture.pending_path,
        std::slice::from_ref(&fixture.reconciled_draft_path),
        true,
        &SystemClock::default(),
    )
    .unwrap();
    let mut modified: Value =
        serde_json::from_slice(&fs::read(&fixture.reconciled_draft_path).unwrap()).unwrap();
    modified["outcomes"][0]["reason"] = json!("A conflicting coordinator judgment.");
    fs::write(
        &fixture.reconciled_draft_path,
        serde_json::to_vec(&modified).unwrap(),
    )
    .unwrap();

    let error = findings::ingest_adjudicator_drafts(
        &fixture.candidates_path,
        &fixture.plan_path,
        &fixture.pending_path,
        std::slice::from_ref(&fixture.reconciled_draft_path),
        true,
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let plan = workflow_plan::read(
        workflow_plan::PlanKind::MergePlan,
        &fixture.plan_path,
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(plan.items().len(), 7);
}

/// Marks a Windows fixture entry as hidden so directory filtering sees real attributes.
#[cfg(windows)]
fn set_hidden(path: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};

    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `SetFileAttributesW` reads the null-terminated UTF-16 path and
    // retains no pointer after returning.
    let result = unsafe { SetFileAttributesW(path.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
    assert_ne!(result, 0, "failed to mark {} hidden", path.len());
}

/// Publishes a fresh test writeup so reviewer append contract coverage uses the
/// same receipt-bearing path as production workers.
fn add_reviewer(
    artifact: &Path,
    finding: &Path,
    origin: &str,
    source_ids: &[String],
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let document = findings::read_artifact(artifact, clock)?;
    let reviewer = document["reviewerId"]
        .as_str()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Missing reviewer ID",
            )
        })?
        .to_owned();
    let queue_path = reviewer_queue_path(artifact)?;
    let mut queue = if queue_path.exists() {
        serde_json::from_slice::<Value>(&fs::read(&queue_path)?)?
    } else {
        json!({
            "schemaVersion":7,"kind":"fileGroups","detectionStatus":"complete",
            "assignedGroupIds":["group"],"items":[],"inProgress":null,
            "completedGroupIds":["group"],"assessments":[],
            "failure":null,"batchReceipts":[],"pendingWriteups":[],
            "repairWriteupIds":[]
        })
    };
    let ordinal = queue["repairWriteupIds"]
        .as_array()
        .map(Vec::len)
        .unwrap_or_default()
        .saturating_add(1);
    let writeup_id = format!("{reviewer}-W{ordinal}");
    queue["repairWriteupIds"]
        .as_array_mut()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing repair IDs"))?
        .push(json!(writeup_id));
    queue["pendingWriteups"]
        .as_array_mut()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Missing writeups"))?
        .push(json!({
            "writeupId":writeup_id,
            "groupId":"group",
            "assessment":"Fixture writeup",
            "status":"pending",
            "findingId":null,
            "originalAssessmentSha256":"A".repeat(64)
        }));
    fs::write(&queue_path, serde_json::to_vec(&queue)?)?;
    findings::add_writeup(
        artifact,
        &queue_path,
        &writeup_id,
        finding,
        None,
        origin,
        source_ids,
        clock,
    )
}

/// Derives the sidecar queue used by test reviewer writeups.
fn reviewer_queue_path(artifact: &Path) -> Result<PathBuf, AppError> {
    let artifact_parent = artifact.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Missing artifact parent",
        )
    })?;
    let queue_parent = if artifact_parent
        .file_name()
        .is_some_and(|name| name == "reviewers")
    {
        artifact_parent.parent().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Missing reviewer directory parent",
            )
        })?
    } else {
        artifact_parent
    };
    Ok(queue_parent.join(format!(
        ".{}.queue",
        artifact
            .file_stem()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("reviewer")
    )))
}

#[test]
fn plan_write_validates_shard_draft_before_publication() {
    let directory = TestDirectory::new("plan-write-shard");
    let staging = directory.path("staged.json");
    let draft = directory.path("draft.json");
    let manifest = directory.path("manifest.json");
    fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "schemaVersion":2,
            "passId":"pass-001",
            "activePassPath":directory.path("active-pass.json"),
            "decisionsPath":directory.path("audit-decisions.json"),
            "sessionState":directory.path("session"),
            "source":{
                "kind":"directorySnapshot",
                "sourceRoot":directory.path("source"),
                "sourceGeneration":1,
                "pinnedCommit":null
            },
            "inputs":{
                "artifact":{"path":directory.path("findings.json"),"sha256":"A".repeat(64)},
                "reviewWorkManifest":{"path":directory.path("work.json"),"sha256":"B".repeat(64)},
                "historicalScope":{"path":directory.path("historical-scope.md"),"sha256":"B".repeat(64)},
                "scope":{"path":directory.path("scope.md"),"sha256":"C".repeat(64)},
                "context":null,
                "focusAreas":[]
            },
            "usedFocusAreaPaths":[],
            "maxItems":20,
            "maxBytes":65536,
            "isComplete":false,
            "remainingCount":2,
            "auditFindingIds":["F-1","F-2"],
            "shards":[{
                "shardId":"shard-001",
                "findingIds":["F-1","F-2"],
                "byteSize":1,
                "maxLineBytes":1,
                "sha256":"D".repeat(64),
                "oversizedSingleton":false,
                "shardInputPath":directory.path("shard-001.json"),
                "stagingDecisionPath":staging
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &draft,
        r#"{"decisions":[{"findingId":"F-1","decision":"auto-approved","reason":"   "},{"findingId":"F-2","decision":"needs-audit","reason":"Trace unavailable"}]}"#,
    )
    .unwrap();
    let clock = SystemClock::default();
    assert!(
        workflow_plan::write_from_draft(
            workflow_plan::PlanKind::Decisions,
            &staging,
            &draft,
            Some(&manifest),
            Some("shard-001"),
            false,
            &clock,
        )
        .is_err()
    );
    assert!(!staging.exists());

    let valid =
        r#"{"decisions":[{"findingId":"F-1","decision":"auto-approved","reason":"Policy match"}]}"#;
    let mut encoded = vec![0xff, 0xfe];
    encoded.extend(valid.encode_utf16().flat_map(u16::to_le_bytes));
    fs::write(&draft, encoded).unwrap();
    assert_eq!(
        workflow_plan::write_from_draft(
            workflow_plan::PlanKind::Decisions,
            &staging,
            &draft,
            Some(&manifest),
            Some("shard-001"),
            true,
            &clock,
        )
        .unwrap(),
        1
    );
    assert!(staging.exists());
    assert_eq!(
        workflow_plan::write_from_draft(
            workflow_plan::PlanKind::Decisions,
            &staging,
            &draft,
            Some(&manifest),
            Some("shard-001"),
            true,
            &clock,
        )
        .unwrap(),
        1
    );
}

#[test]
fn plan_write_rejects_foreign_shard_finding_before_publication() {
    let directory = TestDirectory::new("plan-write-foreign-shard");
    let manifest = shard_manifest(&directory);
    let manifest_path = directory.path("manifest.json");
    let staging = directory.path("staging.json");
    let draft = directory.path("draft.json");
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    fs::write(
        &draft,
        r#"{"decisions":[{"findingId":"FOREIGN","decision":"needs-audit","reason":"Audit"}]}"#,
    )
    .unwrap();
    assert!(!staging.exists());
    assert!(
        workflow_plan::write_from_draft(
            workflow_plan::PlanKind::Decisions,
            &staging,
            &draft,
            Some(&manifest_path),
            Some("shard-001"),
            false,
            &SystemClock::default(),
        )
        .is_err()
    );
    assert!(!staging.exists());
}

#[test]
fn plan_write_creates_only_a_validated_destination_parent() {
    let directory = TestDirectory::new("plan-write-missing-parent");
    let draft = directory.path("draft.json");
    let destination_parent = directory.path("nested");
    let destination = destination_parent.join("decisions.json");
    fs::write(
        &draft,
        r#"{"schemaVersion":1,"decisions":[{"findingId":"F-1","decision":"needs-audit","reason":"First"},{"findingId":"F-1","decision":"auto-approved","reason":"Second"}]}"#,
    )
    .unwrap();

    assert!(
        workflow_plan::write_from_draft(
            workflow_plan::PlanKind::Decisions,
            &destination,
            &draft,
            None,
            None,
            false,
            &SystemClock::default(),
        )
        .is_err()
    );
    assert!(!destination_parent.exists());

    fs::write(
        &draft,
        r#"{"schemaVersion":1,"decisions":[{"findingId":"F-1","decision":"needs-audit","reason":"Review required"}]}"#,
    )
    .unwrap();
    assert_eq!(
        workflow_plan::write_from_draft(
            workflow_plan::PlanKind::Decisions,
            &destination,
            &draft,
            None,
            None,
            false,
            &SystemClock::default(),
        )
        .unwrap(),
        1
    );
    assert!(destination.exists());
}

#[test]
fn plan_write_rejects_duplicate_candidate_clusters_before_publication() {
    let directory = TestDirectory::new("plan-write-duplicate-clusters");
    let draft = directory.path("draft.json");
    let duplicates = directory.path("duplicates.json");
    fs::write(
        &draft,
        r#"{"schemaVersion":1,"clusters":[{"findingIds":["a","b"]},{"findingIds":["b","a"]}]}"#,
    )
    .unwrap();

    assert!(
        workflow_plan::write_from_draft(
            workflow_plan::PlanKind::MergeCandidates,
            &duplicates,
            &draft,
            None,
            None,
            false,
            &SystemClock::default(),
        )
        .is_err()
    );
    assert!(!duplicates.exists());

    let overlapping = directory.path("overlapping.json");
    fs::write(
        &draft,
        r#"{"schemaVersion":1,"clusters":[{"findingIds":["a","b"]},{"findingIds":["a","c"]}]}"#,
    )
    .unwrap();
    assert_eq!(
        workflow_plan::write_from_draft(
            workflow_plan::PlanKind::MergeCandidates,
            &overlapping,
            &draft,
            None,
            None,
            false,
            &SystemClock::default(),
        )
        .unwrap(),
        2
    );

    let appended = directory.path("appended.json");
    workflow_plan::initialize(
        workflow_plan::PlanKind::MergeCandidates,
        &appended,
        &SystemClock::default(),
    )
    .unwrap();
    fs::write(&draft, r#"{"findingIds":["a","b"]}"#).unwrap();
    workflow_plan::append(
        workflow_plan::PlanKind::MergeCandidates,
        &appended,
        &draft,
        None,
        &SystemClock::default(),
    )
    .unwrap();
    fs::write(&draft, r#"{"findingIds":["b","a"]}"#).unwrap();
    assert!(
        workflow_plan::append(
            workflow_plan::PlanKind::MergeCandidates,
            &appended,
            &draft,
            None,
            &SystemClock::default(),
        )
        .is_err()
    );
    fs::write(&draft, r#"{"findingIds":["a","c"]}"#).unwrap();
    workflow_plan::append(
        workflow_plan::PlanKind::MergeCandidates,
        &appended,
        &draft,
        None,
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(
        workflow_plan::read(
            workflow_plan::PlanKind::MergeCandidates,
            &appended,
            &SystemClock::default(),
        )
        .unwrap()
        .items()
        .len(),
        2
    );
}

/// Builds the closed shard-manifest shape shared by malformed-record tests.
fn shard_manifest(directory: &TestDirectory) -> Value {
    json!({
        "schemaVersion":2,
        "passId":"pass-001",
        "activePassPath":directory.path("active-pass.json"),
        "decisionsPath":directory.path("audit-decisions.json"),
        "sessionState":directory.path("session"),
        "source":{
            "kind":"directorySnapshot",
            "sourceRoot":directory.path("source"),
            "sourceGeneration":1,
            "pinnedCommit":null
        },
        "inputs":{
            "artifact":{"path":directory.path("findings.json"),"sha256":"A".repeat(64)},
            "reviewWorkManifest":{"path":directory.path("work.json"),"sha256":"B".repeat(64)},
            "historicalScope":{"path":directory.path("historical-scope.md"),"sha256":"B".repeat(64)},
            "scope":{"path":directory.path("scope.md"),"sha256":"C".repeat(64)},
            "context":null,
            "focusAreas":[]
        },
        "usedFocusAreaPaths":[],
        "maxItems":20,
        "maxBytes":65_536,
        "isComplete":false,
        "remainingCount":1,
        "auditFindingIds":["F-1"],
        "shards":[{
            "shardId":"shard-001",
            "findingIds":["F-1"],
            "byteSize":1,
            "maxLineBytes":1,
            "sha256":"D".repeat(64),
            "oversizedSingleton":false,
            "shardInputPath":directory.path("shard-001.json"),
            "stagingDecisionPath":directory.path("staging.json")
        }]
    })
}

/// Exercises manifest validation through the public plan-publication boundary.
fn plan_write_rejects_manifest(
    directory: &TestDirectory,
    manifest: &Value,
    shard_id: &str,
) -> bool {
    let manifest_path = directory.path("manifest.json");
    let draft_path = directory.path("draft.json");
    fs::write(&manifest_path, serde_json::to_vec(manifest).unwrap()).unwrap();
    fs::write(
        &draft_path,
        r#"{"decisions":[{"findingId":"F-1","decision":"needs-audit","reason":"Audit required"}]}"#,
    )
    .unwrap();
    workflow_plan::write_from_draft(
        workflow_plan::PlanKind::Decisions,
        &directory.path("staging.json"),
        &draft_path,
        Some(&manifest_path),
        Some(shard_id),
        false,
        &SystemClock::default(),
    )
    .is_err()
}

/// Omitted optional input properties do not satisfy the required manifest field.
#[test]
fn shard_manifest_requires_context_field() {
    let directory = TestDirectory::new("manifest-missing-context");
    let mut manifest = shard_manifest(&directory);
    manifest["inputs"]
        .as_object_mut()
        .unwrap()
        .remove("context");

    assert!(plan_write_rejects_manifest(
        &directory,
        &manifest,
        "shard-001"
    ));
}

/// Leading and trailing whitespace cannot enter policy reasons.
#[test]
fn shard_plan_rejects_untrimmed_reasons() {
    for reason in [" Policy match", "Policy match "] {
        let directory = TestDirectory::new("manifest-untrimmed-reason");
        let manifest = shard_manifest(&directory);
        let manifest_path = directory.path("manifest.json");
        let draft_path = directory.path("draft.json");
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        fs::write(
            &draft_path,
            serde_json::to_vec(&json!({
                "decisions":[{"findingId":"F-1","decision":"needs-audit","reason":reason}]
            }))
            .unwrap(),
        )
        .unwrap();

        assert!(
            workflow_plan::write_from_draft(
                workflow_plan::PlanKind::Decisions,
                &directory.path("staging.json"),
                &draft_path,
                Some(&manifest_path),
                Some("shard-001"),
                false,
                &SystemClock::default(),
            )
            .is_err()
        );
    }
}

/// Creates complete, empty Phase 3 inputs for consolidation-only fixtures.
fn empty_merge_inputs(directory: &TestDirectory) -> (PathBuf, PathBuf) {
    let candidates = directory.path("candidates.json");
    let plan = directory.path("plan.json");
    fs::write(&candidates, r#"{"schemaVersion":1,"clusters":[]}"#).unwrap();
    fs::write(&plan, r#"{"schemaVersion":2,"outcomes":[]}"#).unwrap();
    (candidates, plan)
}

/// A reviewer-stage identifier must not consume the authored-title allowance.
#[test]
fn reviewer_title_at_authored_limit_consolidates_with_canonical_id() {
    let directory = TestDirectory::new("reviewer-title-limit");
    let clock = FixedClock;
    let reviewers = directory.path("reviewers");
    fs::create_dir_all(&reviewers).unwrap();
    let artifact = reviewers.join("reviewer.json");
    let authored = directory.path("finding.json");
    let title = "a".repeat(240);
    fs::write(
        &authored,
        serde_json::to_vec(&json!({
            "title":title,
            "description":"Description",
            "reasoning":"Reasoning",
            "consequence":"Consequence",
            "recommendedAction":"Fix",
            "anchor":{"path":"src/lib.rs"}
        }))
        .unwrap(),
    )
    .unwrap();
    findings::initialize(&artifact, "focus-001-p01", "correctness", false, &clock).unwrap();

    let reviewer_id = add_reviewer(&artifact, &authored, "reviewer", &[], &clock).unwrap();
    assert_eq!(reviewer_id, "focus-001-p01-1");
    let reviewer = findings::read_artifact(&artifact, &clock).unwrap();
    assert_eq!(reviewer["findings"][0]["title"], title);

    let (candidates, plan) = empty_merge_inputs(&directory);
    let output = directory.path("consolidated.json");
    let consolidated =
        findings::consolidate(&reviewers, &candidates, &plan, &output, &clock).unwrap();
    assert_eq!(consolidated["findings"][0]["id"], "F1");
    assert_eq!(consolidated["findings"][0]["title"], title);
}

/// Reads arbitrary persisted IDs and their validated finding content by cluster.
#[test]
fn cluster_finding_reader_uses_artifact_contents_not_filenames() {
    let directory = TestDirectory::new("read-cluster");
    let clock = SystemClock::default();
    let reviewers = directory.path("reviewers");
    fs::create_dir_all(&reviewers).unwrap();
    let artifact = reviewers.join("arbitrary-name.json");
    let finding = directory.path("finding.json");
    fs::write(
        &finding,
        serde_json::to_vec(&json!({
            "title":"Problem", "description":"What fails", "reasoning":"Why",
            "consequence":"Impact", "recommendedAction":"Fix",
            "anchor":{"path":"src/lib.rs"}
        }))
        .unwrap(),
    )
    .unwrap();
    findings::initialize(&artifact, "reviewer-x", "logical-focus", false, &clock).unwrap();
    let persisted_id = add_reviewer(&artifact, &finding, "reviewer", &[], &clock).unwrap();
    let second_id = add_reviewer(&artifact, &finding, "reviewer", &[], &clock).unwrap();
    let candidates = directory.path("candidates.json");
    fs::write(
        &candidates,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "clusters": [{"findingIds": [persisted_id, second_id]}]
        }))
        .unwrap(),
    )
    .unwrap();

    let result = findings::read_cluster(&reviewers, Some(&candidates), &[0], &[], &clock).unwrap();
    assert_eq!(
        result["requestedFindingIds"],
        json!([persisted_id, second_id])
    );
    assert_eq!(result["findings"][0]["finding"]["id"], persisted_id);
    assert_eq!(result["findings"][0]["artifactPath"], json!(artifact));
}

/// Reads overlapping clusters as one deterministically deduplicated union.
#[test]
fn cluster_finding_reader_deduplicates_multiple_clusters() {
    let directory = TestDirectory::new("read-overlapping-clusters");
    let clock = SystemClock::default();
    let reviewers = directory.path("reviewers");
    fs::create_dir_all(&reviewers).unwrap();
    let finding = directory.path("finding.json");
    fs::write(
        &finding,
        serde_json::to_vec(&json!({
            "title":"Problem", "description":"What fails", "reasoning":"Why",
            "consequence":"Impact", "recommendedAction":"Fix",
            "anchor":{"path":"src/lib.rs"}
        }))
        .unwrap(),
    )
    .unwrap();
    let artifact = reviewers.join("reviewer.json");
    findings::initialize(&artifact, "reviewer-x", "logical-focus", false, &clock).unwrap();
    let first = add_reviewer(&artifact, &finding, "reviewer", &[], &clock).unwrap();
    let second = add_reviewer(&artifact, &finding, "reviewer", &[], &clock).unwrap();
    let third = add_reviewer(&artifact, &finding, "reviewer", &[], &clock).unwrap();
    let candidates = directory.path("candidates.json");
    fs::write(
        &candidates,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "clusters": [
                {"findingIds": [first, second]},
                {"findingIds": [second, third]}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let result =
        findings::read_cluster(&reviewers, Some(&candidates), &[1, 0], &[], &clock).unwrap();

    assert_eq!(result["clusterIndices"], json!([1, 0]));
    assert_eq!(
        result["clusterMembership"],
        json!([
            {"clusterIndex": 1, "findingIds": [second, third]},
            {"clusterIndex": 0, "findingIds": [first, second]}
        ])
    );
    assert_eq!(result["requestedFindingIds"], json!([first, second, third]));
    assert_eq!(result["findingCount"], 3);
}

/// Preserves directory-wide validation when selecting a finding from another artifact.
#[test]
fn cluster_finding_reader_validates_unselected_artifacts() {
    let directory = TestDirectory::new("read-cluster-validation");
    let clock = SystemClock::default();
    let reviewers = directory.path("reviewers");
    fs::create_dir_all(&reviewers).unwrap();
    let finding = directory.path("finding.json");
    fs::write(
        &finding,
        serde_json::to_vec(&json!({
            "title":"Problem", "description":"What fails", "reasoning":"Why",
            "consequence":"Impact", "recommendedAction":"Fix",
            "anchor":{"path":"src/lib.rs"}
        }))
        .unwrap(),
    )
    .unwrap();
    let selected_artifact = reviewers.join("selected.json");
    findings::initialize(
        &selected_artifact,
        "selected-reviewer",
        "logical-focus",
        false,
        &clock,
    )
    .unwrap();
    let selected_id = add_reviewer(&selected_artifact, &finding, "reviewer", &[], &clock).unwrap();
    let unrequested_id =
        add_reviewer(&selected_artifact, &finding, "reviewer", &[], &clock).unwrap();
    let other_artifact = reviewers.join("other.json");
    findings::initialize(
        &other_artifact,
        "other-reviewer",
        "logical-focus",
        false,
        &clock,
    )
    .unwrap();
    add_reviewer(&other_artifact, &finding, "reviewer", &[], &clock).unwrap();
    let valid_other = fs::read(&other_artifact).unwrap();

    let mut malformed: Value = serde_json::from_slice(&valid_other).unwrap();
    malformed["findings"][0]
        .as_object_mut()
        .unwrap()
        .remove("title");
    fs::write(&other_artifact, serde_json::to_vec(&malformed).unwrap()).unwrap();
    let malformed_error = findings::read_cluster(
        &reviewers,
        None,
        &[],
        std::slice::from_ref(&selected_id),
        &clock,
    )
    .unwrap_err();
    assert!(malformed_error.to_string().contains("other.json"));
    fs::write(&other_artifact, &valid_other).unwrap();

    let mut duplicate: Value = serde_json::from_slice(&valid_other).unwrap();
    duplicate["findings"][0]["id"] = json!(unrequested_id);
    fs::write(&other_artifact, serde_json::to_vec(&duplicate).unwrap()).unwrap();
    let duplicate_error = findings::read_cluster(
        &reviewers,
        None,
        &[],
        std::slice::from_ref(&selected_id),
        &clock,
    )
    .unwrap_err();
    assert!(
        duplicate_error
            .to_string()
            .contains("Duplicate finding identifier")
    );
}

/// Lists removed findings by page and resolves only indexed source provenance.
#[test]
fn removed_finding_reader_reports_pagination_and_source_resolution() {
    let directory = TestDirectory::new("removed-findings");
    let clock = SystemClock::default();
    let stored = json!({
        "schemaVersion":1, "id":"F12", "origin":"synthesis",
        "sourceFindingIds":["reviewer-x-1","F10"],
        "title":"Problem", "description":"What fails", "reasoning":"Why",
        "consequence":"Impact", "recommendedAction":"Fix",
        "anchor":{"kind":"file","path":"src/lib.rs"}
    });
    let artifact = directory.path("findings.json");
    fs::write(
        &artifact,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":[],
            "removed":[
                {"finding":stored,"reason":"superseded","removedUtc":"2026-01-01T00:00:00Z"},
                {"finding":{
                    "schemaVersion":1, "id":"F13", "origin":"reviewer",
                    "sourceFindingIds":[], "title":"Other",
                    "description":"Description", "reasoning":"Reason",
                    "consequence":"Impact", "recommendedAction":"Fix",
                    "anchor":{"kind":"file","path":"src/other.rs"}
                },"reason":"false positive","removedUtc":"2026-01-02T00:00:00Z"}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let index = directory.path("finding-index.json");
    fs::write(
        &index,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "findings":[{
                "id":"reviewer-x-1", "reviewerId":"reviewer-x",
                "focusArea":"logical-focus", "title":"Problem",
                "description":"What fails", "recommendedAction":"Fix",
                "anchorPath":"src/lib.rs", "impactedPaths":[]
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let first = findings::list_removed(
        &artifact,
        Some(&index),
        0,
        NonZeroUsize::new(1).unwrap(),
        &clock,
    )
    .unwrap();
    assert_eq!(first["totalRemovedCount"], 2);
    assert_eq!(first["returnedCount"], 1);
    assert_eq!(first["nextAfter"], 1);
    assert_eq!(first["items"][0]["sources"][0]["sourceId"], "reviewer-x-1");
    assert_eq!(first["items"][0]["unresolvedSourceIds"], json!(["F10"]));
    assert_eq!(first["items"][0]["origin"], "synthesis");

    let second =
        findings::list_removed(&artifact, None, 1, NonZeroUsize::new(1).unwrap(), &clock).unwrap();
    assert_eq!(second["complete"], true);
    assert!(second["items"][0].get("sources").is_none());
}

/// Keeps directory-wide validation errors actionable for each reviewer artifact.
#[test]
fn reviewer_validation_errors_identify_artifact_path() {
    let directory = TestDirectory::new("validation-path");
    let clock = SystemClock::default();
    let reviewers = directory.path("reviewers");
    #[expect(
        clippy::create_dir,
        reason = "A collision must fail rather than reuse test files"
    )]
    fs::create_dir(&reviewers).unwrap();
    let artifact = reviewers.join("reviewer.json");
    let finding = directory.path("finding.json");
    fs::write(
        &finding,
        serde_json::to_vec(&json!({
            "title":"Problem", "description":"What fails", "reasoning":"Why",
            "consequence":"Impact", "recommendedAction":"Fix",
            "anchor":{"path":"src/lib.rs"}
        }))
        .unwrap(),
    )
    .unwrap();
    findings::initialize(&artifact, "reviewer", "correctness", false, &clock).unwrap();
    add_reviewer(&artifact, &finding, "reviewer", &[], &clock).unwrap();

    let mut reviewer: Value = serde_json::from_slice(&fs::read(&artifact).unwrap()).unwrap();
    reviewer["findings"][0]
        .as_object_mut()
        .unwrap()
        .remove("title");
    fs::write(&artifact, serde_json::to_vec(&reviewer).unwrap()).unwrap();

    let index_error =
        findings::build_index(&reviewers, &directory.path("index.json"), &clock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&index_error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    let (candidates, plan) = empty_merge_inputs(&directory);
    let consolidation_error = findings::consolidate(
        &reviewers,
        &candidates,
        &plan,
        &directory.path("consolidated.json"),
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&consolidation_error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

/// Public workflow records must remain usable across panic-catching boundaries.
#[test]
fn public_records_are_unwind_safe() {
    fn assert_traits<T: UnwindSafe + RefUnwindSafe>() {}

    assert_traits::<findings::InitializationResult>();
    assert_traits::<findings::IndexResult>();
    assert_traits::<findings::ConsolidationResult>();
    assert_traits::<focus_area_expansion::Referrer>();
    assert_traits::<focus_area_expansion::ReferenceInput>();
    assert_traits::<focus_area_expansion::ReferenceResult>();
    assert_traits::<focus_area_expansion::ReferenceOutput>();
    assert_traits::<focus_area_expansion::OutputSpan>();
    assert_traits::<focus_area_expansion::Expansion>();
    assert_traits::<focus_area_expansion::Operation>();
    assert_traits::<focus_area_generation::Generation>();
    assert_traits::<focus_area_generation::CacheConfig>();
    assert_traits::<focus_area_map::ValidatedMap>();
    assert_traits::<focus_area_map::MapOperation>();
    assert_traits::<focus_area_source::Span>();
    assert_traits::<focus_area_source::SourceSnapshot>();
    assert_traits::<focus_cache::CacheOptions<'static>>();
    assert_traits::<focus_cache::CacheResult>();
    assert_traits::<focus_cache::ArtifactValidation>();
    assert_traits::<instruction_sources::InstructionSourceOptions<'static>>();
    assert_traits::<instruction_sources::RepositoryInstructionSources<'static>>();
    assert_traits::<instruction_sources::InstructionSourceSnapshot>();
    assert_traits::<instruction_sources::InstructionSourceRoot>();
    assert_traits::<worker_input::AssignmentOptions<'static>>();
    assert_traits::<workflow_plan::PlanKind>();
    assert_traits::<workflow_plan::Cluster>();
    assert_traits::<workflow_plan::Merge>();
    assert_traits::<workflow_plan::KeepSeparate>();
    assert_traits::<workflow_plan::MergeOutcome>();
    assert_traits::<workflow_plan::Update>();
    assert_traits::<workflow_plan::Removal>();
    assert_traits::<workflow_plan::Decision>();
    assert_traits::<workflow_plan::DecisionValue>();
    assert_traits::<workflow_plan::PlanItem>();
    assert_traits::<workflow_plan::Plan>();
}

/// Failed batches leave the artifact intact while successful lifecycle and plan
/// operations preserve identity, history, and idempotent plan authoring.
#[test]
fn artifacts_and_plans_preserve_work_across_failed_batches() {
    let directory = TestDirectory::new("batch");
    let clock = SystemClock::default();
    let artifact = directory.path("reviewer.json");
    let finding = directory.path("finding.json");
    let content = json!({
        "title":"Problem", "description":"What fails", "reasoning":"Why",
        "consequence":"Impact", "recommendedAction":"Fix",
        "anchor":{"path":"src/./lib.rs","startLine":3}
    });
    fs::write(&finding, serde_json::to_vec(&content).unwrap()).unwrap();
    findings::initialize(&artifact, "reviewer", "correctness", false, &clock).unwrap();
    let first = add_reviewer(&artifact, &finding, "reviewer", &[], &clock).unwrap();
    assert!(!first.trim().is_empty());
    let record = findings::read_artifact(&artifact, &clock).unwrap();
    assert_eq!(
        record["findings"][0]["anchor"],
        json!({
            "kind":"line","path":"src/lib.rs","startLine":3,"endLine":3,"side":"right"
        })
    );

    let before = fs::read(&artifact).unwrap();
    findings::update(&artifact, &[], &clock).unwrap();
    findings::remove(&artifact, &[], &clock).unwrap();
    assert_eq!(
        findings::read_artifact(&artifact, &clock).unwrap(),
        serde_json::from_slice::<Value>(&before).unwrap()
    );
    let updates = [
        (first.clone(), finding.clone()),
        ("missing".into(), finding.clone()),
    ];
    assert!(findings::update(&artifact, &updates, &clock).is_err());
    assert_eq!(fs::read(&artifact).unwrap(), before);
    let mut rewritten = content;
    rewritten["title"] = json!("Rewritten");
    fs::write(&finding, serde_json::to_vec(&rewritten).unwrap()).unwrap();
    findings::update(&artifact, &[(first.clone(), finding.clone())], &clock).unwrap();
    let rewritten = findings::read_artifact(&artifact, &clock).unwrap();
    assert_eq!(rewritten["findings"][0]["id"], first);
    assert_eq!(rewritten["findings"][0]["origin"], "reviewer");
    assert_eq!(rewritten["findings"][0]["title"], "Rewritten");
    let before = fs::read(&artifact).unwrap();
    assert!(
        findings::remove(
            &artifact,
            &[
                (first.clone(), "Not applicable".into()),
                ("missing".into(), "Missing".into())
            ],
            &clock,
        )
        .is_err()
    );
    assert_eq!(fs::read(&artifact).unwrap(), before);
    findings::remove(
        &artifact,
        &[(first.clone(), "Not applicable".into())],
        &clock,
    )
    .unwrap();
    let second = add_reviewer(&artifact, &finding, "reviewer", &[], &clock).unwrap();
    assert!(!second.trim().is_empty());
    assert_ne!(second, first);
    let record = findings::read_artifact(&artifact, &clock).unwrap();
    assert_eq!(record["removed"][0]["finding"]["id"], first);

    let plan = directory.path("updates.json");
    let draft = directory.path("draft.json");
    fs::write(
        &draft,
        serde_json::to_vec(&json!({
            "findingId": second,
            "findingPath": "finding.json"
        }))
        .unwrap(),
    )
    .unwrap();
    workflow_plan::initialize(workflow_plan::PlanKind::Updates, &plan, &clock).unwrap();
    workflow_plan::append(
        workflow_plan::PlanKind::Updates,
        &plan,
        &draft,
        None,
        &clock,
    )
    .unwrap();
    workflow_plan::append(
        workflow_plan::PlanKind::Updates,
        &plan,
        &draft,
        None,
        &clock,
    )
    .unwrap();
    let parsed = workflow_plan::read(workflow_plan::PlanKind::Updates, &plan, &clock).unwrap();
    _ = format!("{parsed:?}");
    _ = format!(
        "{:?}",
        workflow_plan::Cluster {
            finding_ids: vec!["a-1".into(), "b-1".into()],
        }
    );
    _ = format!(
        "{:?}",
        workflow_plan::Merge {
            cluster_indices: vec![0],
            source_finding_ids: vec!["a-1".into(), "b-1".into()],
            finding_path: "merged.json".into(),
        }
    );
    assert_eq!(parsed.items().len(), 1);
    let serialized: Value = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
    assert_eq!(
        serialized["updates"][0]["findingPath"],
        finding.to_str().unwrap()
    );
    fs::write(
        &draft,
        serde_json::to_vec(&json!({
            "findingId": second,
            "findingPath": "other.json"
        }))
        .unwrap(),
    )
    .unwrap();
    let before = fs::read(&plan).unwrap();
    assert!(
        workflow_plan::append(
            workflow_plan::PlanKind::Updates,
            &plan,
            &draft,
            None,
            &clock
        )
        .is_err()
    );
    assert_eq!(fs::read(&plan).unwrap(), before);
    workflow_plan::append(
        workflow_plan::PlanKind::Updates,
        &plan,
        &draft,
        Some(0),
        &clock,
    )
    .unwrap();
}

/// Schema validation and conflict detection protect plans before publication,
/// while explicit replacement permits an intended change to a merge group.
#[test]
fn plan_schemas_reject_malformed_records_and_conflicts() {
    let directory = TestDirectory::new("schemas");
    let clock = SystemClock::default();
    let path = directory.path("plan.json");
    let draft = directory.path("draft.json");
    for (kind, field, invalid) in [
        (
            workflow_plan::PlanKind::MergeCandidates,
            "clusters",
            r#"{"findingIds":["a","a"]}"#,
        ),
        (
            workflow_plan::PlanKind::MergePlan,
            "outcomes",
            r#"{"decision":"merge","clusterIndices":[0],"sourceFindingIds":["a"],"findingPath":"f"}"#,
        ),
        (
            workflow_plan::PlanKind::Updates,
            "updates",
            r#"{"findingId":"a","findingPath":null}"#,
        ),
        (
            workflow_plan::PlanKind::Removals,
            "removals",
            r#"{"findingId":"a","reason":" "}"#,
        ),
        (
            workflow_plan::PlanKind::Decisions,
            "decisions",
            r#"{"findingId":"a","decision":"approved","reason":null}"#,
        ),
    ] {
        let version = if kind == workflow_plan::PlanKind::MergePlan {
            2
        } else {
            1
        };
        fs::write(
            &path,
            format!(r#"{{"schemaVersion":{version},"{field}":[]}}"#),
        )
        .unwrap();
        fs::write(&draft, invalid).unwrap();
        let before = fs::read(&path).unwrap();
        assert!(workflow_plan::append(kind, &path, &draft, None, &clock).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    fs::write(&path, r#"{"schemaVersion":2,"outcomes":[]}"#).unwrap();
    fs::write(
        &draft,
        r#"{"decision":"merge","clusterIndices":[0],"sourceFindingIds":["a","b"],"findingPath":"f"}"#,
    )
    .unwrap();
    workflow_plan::append(
        workflow_plan::PlanKind::MergePlan,
        &path,
        &draft,
        None,
        &clock,
    )
    .unwrap();
    fs::write(
        &draft,
        r#"{"decision":"merge","clusterIndices":[1],"sourceFindingIds":["b","c"],"findingPath":"f"}"#,
    )
    .unwrap();
    assert!(
        workflow_plan::append(
            workflow_plan::PlanKind::MergePlan,
            &path,
            &draft,
            None,
            &clock
        )
        .is_err()
    );
    assert!(
        workflow_plan::append(
            workflow_plan::PlanKind::MergePlan,
            &path,
            &draft,
            Some(0),
            &clock
        )
        .is_ok()
    );
}

/// An empty candidate plan cannot hide damaged index evidence.
#[test]
fn empty_candidate_plans_validate_the_complete_index() {
    let directory = TestDirectory::new("candidate-index");
    let clock = FixedClock;
    let candidates = directory.path("candidates.json");
    let index = directory.path("index.json");
    fs::write(&candidates, br#"{"schemaVersion":1,"clusters":[]}"#).unwrap();
    let entry = json!({"id":"g1-1","reviewerId":"g1","focusArea":"correctness",
        "title":"Problem","description":"What fails","recommendedAction":"Fix",
        "anchorPath":"src/a.rs","impactedPaths":[]});
    let valid = json!({"schemaVersion":1,"findings":[entry]});
    fs::write(&index, serde_json::to_vec(&valid).unwrap()).unwrap();
    assert_eq!(
        findings::validate_candidates(&candidates, &index, &clock).unwrap(),
        0
    );
    fs::write(&index, br#"{"schemaVersion":1,"findings":[]}"#).unwrap();
    assert_eq!(
        findings::validate_candidates(&candidates, &index, &clock).unwrap(),
        0
    );
    let mut missing_version = valid;
    missing_version
        .as_object_mut()
        .unwrap()
        .remove("schemaVersion");
    for invalid in [
        json!({}),
        missing_version,
        json!({"schemaVersion":2,"findings":[]}),
        json!({"schemaVersion":1}),
        json!({"schemaVersion":1,"findings":null}),
        json!({"schemaVersion":1,"findings":entry}),
    ] {
        fs::write(&index, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(
            findings::validate_candidates(&candidates, &index, &clock).is_err(),
            "{invalid}"
        );
    }
}

/// Candidate generation must split an individual cluster before adjudication.
#[test]
fn candidate_clusters_reject_more_than_twelve_unique_findings() {
    let directory = TestDirectory::new("oversized-candidate-cluster");
    let clock = FixedClock;
    let ids = (1..=13)
        .map(|index| format!("F{index}"))
        .collect::<Vec<_>>();
    let candidates = directory.path("candidates.json");
    fs::write(
        &candidates,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "clusters": [{"findingIds": ids}]
        }))
        .unwrap(),
    )
    .unwrap();
    let entries = ids
        .iter()
        .map(|id| {
            json!({
                "id":id,"reviewerId":"g1","focusArea":"correctness",
                "title":"Problem","description":"What fails","recommendedAction":"Fix",
                "anchorPath":"src/a.rs","impactedPaths":[]
            })
        })
        .collect::<Vec<_>>();
    let index = directory.path("index.json");
    fs::write(
        &index,
        serde_json::to_vec(&json!({"schemaVersion":1,"findings":entries})).unwrap(),
    )
    .unwrap();

    let error = findings::validate_candidates(&candidates, &index, &clock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("partition oversized clusters"));
}

/// Candidate generation rejects clusters whose thread destinations differ.
#[test]
fn candidate_clusters_require_homogeneous_publication_threads() {
    let directory = TestDirectory::new("candidate-destinations");
    let clock = FixedClock;
    let candidates = directory.path("candidates.json");
    let index = directory.path("index.json");
    let entry = |id: &str, thread: Option<&str>| {
        let mut entry = json!({
            "id":id,"reviewerId":"g1","focusArea":"correctness",
            "title":"Problem","description":"What fails","recommendedAction":"Fix",
            "anchorPath":"src/a.rs","impactedPaths":[]
        });
        if let Some(thread) = thread {
            entry["followUpThreadId"] = json!(thread);
        }
        entry
    };

    for (name, entries, valid) in [
        (
            "homogeneous new comments",
            vec![entry("g1-1", None), entry("g1-2", None)],
            true,
        ),
        (
            "homogeneous threads",
            vec![entry("g1-1", Some("T1")), entry("g1-2", Some("T1"))],
            true,
        ),
        (
            "mixed destination kinds",
            vec![entry("g1-1", None), entry("g1-2", Some("T1"))],
            false,
        ),
        (
            "different threads",
            vec![entry("g1-1", Some("T1")), entry("g1-2", Some("T2"))],
            false,
        ),
    ] {
        fs::write(
            &index,
            serde_json::to_vec(&json!({"schemaVersion":1,"findings":entries})).unwrap(),
        )
        .unwrap();
        fs::write(
            &candidates,
            br#"{"schemaVersion":1,"clusters":[{"findingIds":["g1-1","g1-2"]}]}"#,
        )
        .unwrap();
        let result = findings::validate_candidates(&candidates, &index, &clock);
        assert_eq!(result.is_ok(), valid, "{name}: {result:?}");
        if let Err(error) = result {
            assert_eq!(
                ss_ai_runtime::classification(&error),
                ss_ai_runtime::ErrorKind::InvalidInput
            );
            assert!(
                error.to_string().contains("publication destinations"),
                "{error}"
            );
        }
    }
}

/// Batch validation rejects incomplete or unrelated evidence before committing the claim.
#[test]
fn coverage_batch_rejects_each_inconsistent_draft_without_mutation() {
    let directory = TestDirectory::new("batch-invalid-drafts");
    let clock = FixedClock;
    let inventory = directory.path("inventory.json");
    let groups = directory.path("groups.json");
    let queue = directory.path("queue.json");
    let artifact = directory.path("artifact.json");
    let files = json!([
        {"path":directory.path("old"),"sizeBytes":0,"change":"deleted"},
        {"path":directory.path("new"),"sizeBytes":17,"change":"new"}
    ]);
    let group = json!([{"groupId":"group-1","files":files}]);
    fs::write(&inventory, serde_json::to_vec(&files).unwrap()).unwrap();
    fs::write(&groups, serde_json::to_vec(&group).unwrap()).unwrap();
    findings::initialize(&artifact, "g1", "correctness", false, &clock).unwrap();
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    review_work::next(&queue, &clock).unwrap();
    let batch = json!({"groupId":"group-1",
        "assessments":[
            {"groupId":"group-1","path":files[0]["path"],"disposition":"reviewed","scope":"","reason":""},
            {"groupId":"group-1","path":files[1]["path"],"disposition":"reviewed","scope":"","reason":""}
        ],"findingIds":[],"pendingFindings":[]});
    let before = fs::read(&queue).unwrap();
    let findings_before = fs::read(&artifact).unwrap();
    let mut partial = batch.clone();
    partial["assessments"].as_array_mut().unwrap().pop();
    let mut duplicate = batch.clone();
    duplicate["assessments"][1] = duplicate["assessments"][0].clone();
    let mut foreign = batch.clone();
    foreign["assessments"][0]["path"] = json!(directory.path("foreign"));
    let mut wrong_group = batch.clone();
    wrong_group["assessments"][0]["groupId"] = json!("other");
    let mut missing_finding = batch.clone();
    missing_finding["findingIds"] = json!(["g1-1"]);
    let mut unclaimed = batch;
    unclaimed["groupId"] = json!("other");
    unclaimed["assessments"] = json!([]);
    for (name, invalid) in [
        ("partial", partial),
        ("duplicate", duplicate),
        ("foreign", foreign),
        ("wrong group", wrong_group),
        ("missing finding", missing_finding),
        ("unclaimed", unclaimed),
    ] {
        assert!(
            review_work::complete_batch(&queue, &inventory, &groups, &artifact, &invalid, &clock)
                .is_err(),
            "{name}"
        );
        assert_eq!(fs::read(&queue).unwrap(), before, "{name}");
        assert_eq!(fs::read(&artifact).unwrap(), findings_before, "{name}");
    }
}

#[test]
fn artifact_rejects_unknown_fields() {
    let invalid = json!({
        "schemaVersion":3,"kind":"reviewer", "reviewerId":"R",
        "focusArea":"correctness", "findings":[],
        "writeupReceipts":[], "unexpected":true
    });
    assert!(findings::validate_artifact(&invalid).is_err());
    let mut invalid = invalid;
    invalid.as_object_mut().unwrap().remove("unexpected");
    assert!(findings::validate_artifact(&invalid).is_ok());
}

/// Completion receipts establish the reviewer evidence used by consolidation,
/// whose merged locations and provenance must also remain usable by the index.
#[test]
fn merge_preserves_locations_and_untouched_findings() {
    let directory = TestDirectory::new("merge");
    let clock = SystemClock::default();
    let reviewers = directory.path("reviewers");
    #[expect(
        clippy::create_dir,
        reason = "A collision must fail rather than reuse test files"
    )]
    fs::create_dir(&reviewers).unwrap();
    let a = reviewers.join("a.json");
    let b = reviewers.join("b.json");
    let content = |path| {
        json!({
            "title":"Problem", "description":"What fails", "reasoning":"Why",
            "consequence":"Impact", "recommendedAction":"Fix",
            "anchor":{"path":path}
        })
    };
    let authored = directory.path("finding.json");
    findings::initialize(&a, "a", "correctness", false, &clock).unwrap();
    findings::initialize(&b, "b", "safety", false, &clock).unwrap();
    let report = findings::validate_artifacts(
        &reviewers,
        &["a".into(), "b".into(), "missing".into()],
        &clock,
    )
    .unwrap();
    assert_eq!(report["isValid"], false);
    assert_eq!(report["incompleteReviewers"], json!([]));
    assert_eq!(report["missingReviewers"], json!(["missing"]));
    let mut a_content = content("a.rs");
    a_content["followUp"] = json!({"threadId":"thread","commentId":"comment"});
    let mut b_content = content("b.rs");
    b_content["followUp"] = json!({"threadId":"thread","commentId":"comment"});
    fs::write(&authored, serde_json::to_vec(&a_content).unwrap()).unwrap();
    add_reviewer(&a, &authored, "reviewer", &[], &clock).unwrap();
    fs::write(&authored, serde_json::to_vec(&b_content).unwrap()).unwrap();
    add_reviewer(&b, &authored, "reviewer", &[], &clock).unwrap();
    let output = directory.path("consolidated.json");
    let candidates = directory.path("candidates.json");
    let plan = directory.path("plan.json");
    fs::write(&candidates, br#"{"schemaVersion":1,"clusters":[]}"#).unwrap();
    fs::write(&plan, br#"{"schemaVersion":2,"outcomes":[]}"#).unwrap();
    let open = findings::consolidate(&reviewers, &candidates, &plan, &output, &clock).unwrap();
    assert_eq!(open["findings"].as_array().unwrap().len(), 2);
    fs::remove_file(&output).unwrap();
    let report =
        findings::validate_artifacts(&reviewers, &["a".into(), "b".into()], &clock).unwrap();
    assert_eq!(report["isValid"], true);
    let merged = directory.path("merged.json");
    fs::write(&merged, serde_json::to_vec(&content("a.rs")).unwrap()).unwrap();
    fs::write(
        &candidates,
        br#"{"schemaVersion":1,"clusters":[{"findingIds":["a-1","b-1"]}]}"#,
    )
    .unwrap();
    fs::write(
        &plan,
        serde_json::to_vec(&json!({
            "schemaVersion":2,"outcomes":[{"decision":"merge","clusterIndices":[0],
                "sourceFindingIds":["a-1","missing"],"findingPath":"merged.json"}]
        }))
        .unwrap(),
    )
    .unwrap();
    let _error =
        findings::consolidate(&reviewers, &candidates, &plan, &output, &clock).unwrap_err();

    assert!(!output.exists());
    fs::write(
        &plan,
        serde_json::to_vec(&json!({
            "schemaVersion":2,"outcomes":[{"decision":"merge","clusterIndices":[0],
                "sourceFindingIds":["a-1","b-1"],"findingPath":"merged.json"}]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(findings::consolidate(&reviewers, &candidates, &plan, &output, &clock).is_err());
    assert!(!output.exists());
    let mut covering = content("a.rs");
    covering["impactedLocations"] = json!([{"path":"b.rs"}]);
    covering["followUp"] = json!({"threadId":"other","commentId":"comment"});
    fs::write(&merged, serde_json::to_vec(&covering).unwrap()).unwrap();
    assert!(findings::consolidate(&reviewers, &candidates, &plan, &output, &clock).is_err());
    covering.as_object_mut().unwrap().remove("followUp");
    fs::write(&merged, serde_json::to_vec(&covering).unwrap()).unwrap();
    let result =
        findings::consolidate_result(&reviewers, &candidates, &plan, &output, &clock).unwrap();
    _ = format!("{result:?}");
    assert_eq!(
        (
            result.finding_count,
            result.merged_count,
            result.carried_over_count,
            result.candidate_cluster_count,
            result.kept_separate_count
        ),
        (1, 1, 0, 1, 0)
    );
    assert_eq!(result.output_path, output);
    let result = result.artifact;
    assert_eq!(result["findings"][0]["id"], "F1");
    assert_eq!(
        result["findings"][0]["sourceFindingIds"],
        json!(["a-1", "b-1"])
    );
    assert_eq!(
        result["findings"][0]["followUp"],
        json!({"threadId":"thread","commentId":"comment"})
    );
    fs::write(&candidates, br#"{"schemaVersion":1,"clusters":[]}"#).unwrap();
    fs::write(&plan, br#"{"schemaVersion":2,"outcomes":[]}"#).unwrap();
    let result =
        findings::consolidate_result(&reviewers, &candidates, &plan, &output, &clock).unwrap();
    assert_eq!(
        (
            result.finding_count,
            result.merged_count,
            result.carried_over_count
        ),
        (2, 0, 2)
    );

    let empty = reviewers.join("empty.json");
    findings::initialize(&empty, "empty", "correctness", false, &clock).unwrap();
    #[cfg(unix)]
    fs::write(reviewers.join(".hidden.json"), "not an artifact").unwrap();
    let index = directory.path("index.json");
    let result = findings::build_index_result(&reviewers, &index, &clock).unwrap();
    _ = format!("{result:?}");
    assert_eq!((result.artifact_count, result.finding_count), (3, 2));
    assert_eq!(result.output_path, index);
    assert_eq!(result.artifact["findings"].as_array().unwrap().len(), 2);
    let candidates = directory.path("candidates.json");
    fs::write(
        &candidates,
        r#"{"schemaVersion":1,"clusters":[{"findingIds":["a-1","b-1"]}]}"#,
    )
    .unwrap();
    assert_eq!(
        findings::validate_candidates(&candidates, &index, &clock).unwrap(),
        1
    );
    fs::write(
        &candidates,
        r#"{"schemaVersion":1,"clusters":[{"findingIds":["a-1","missing"]}]}"#,
    )
    .unwrap();
    let _error = findings::validate_candidates(&candidates, &index, &clock).unwrap_err();

    fs::write(
        &candidates,
        r#"{"schemaVersion":1,"clusters":[],"clusters":[]}"#,
    )
    .unwrap();
    assert!(findings::validate_candidates(&candidates, &index, &clock).is_err());
}

/// Consolidation validates a reply destination inherited from merged sources.
#[test]
fn consolidation_context_rejects_inherited_absent_thread() {
    let directory = TestDirectory::new("consolidation-inherited-context");
    let clock = SystemClock::default();
    let reviewers = directory.path("reviewers");
    #[expect(
        clippy::create_dir,
        reason = "A collision must fail rather than reuse test files"
    )]
    fs::create_dir(&reviewers).unwrap();
    let first = reviewers.join("first.json");
    let second = reviewers.join("second.json");
    findings::initialize(&first, "first", "correctness", false, &clock).unwrap();
    findings::initialize(&second, "second", "safety", false, &clock).unwrap();
    let authored = directory.path("authored.json");
    let source_content = |path| {
        json!({
            "title":"Problem","description":"What fails","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"path":path},
            "followUp":{"threadId":"T1","commentId":"C1"}
        })
    };
    fs::write(
        &authored,
        serde_json::to_vec(&source_content("src/first.rs")).unwrap(),
    )
    .unwrap();
    add_reviewer(&first, &authored, "reviewer", &[], &clock).unwrap();
    fs::write(
        &authored,
        serde_json::to_vec(&source_content("src/second.rs")).unwrap(),
    )
    .unwrap();
    add_reviewer(&second, &authored, "reviewer", &[], &clock).unwrap();

    let merged = directory.path("merged.json");
    fs::write(
        &merged,
        serde_json::to_vec(&json!({
            "title":"Problem","description":"What fails","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"path":"src/first.rs"},
            "impactedLocations":[{"path":"src/second.rs"}]
        }))
        .unwrap(),
    )
    .unwrap();
    let candidates = directory.path("candidates.json");
    fs::write(
        &candidates,
        br#"{"schemaVersion":1,"clusters":[{"findingIds":["first-1","second-1"]}]}"#,
    )
    .unwrap();
    let plan = directory.path("plan.json");
    fs::write(
        &plan,
        serde_json::to_vec(&json!({
            "schemaVersion":2,"outcomes":[{
                "decision":"merge","clusterIndices":[0],
                "sourceFindingIds":["first-1","second-1"],"findingPath":"merged.json"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let output = directory.path("consolidated.json");
    let consolidated =
        findings::consolidate_with_context(&reviewers, &candidates, &plan, &output, None, &clock)
            .unwrap();
    assert_eq!(
        consolidated["findings"][0]["followUp"],
        json!({"threadId":"T1","commentId":"C1"})
    );
    fs::remove_file(&output).unwrap();

    let capture = directory.path("capture.json");
    fs::write(
        &capture,
        serde_json::to_vec(&json!({
            "schemaVersion":4,"platform":"gitHub","repositoryUrl":"https://example.test/repo",
            "pullRequestUrl":"https://example.test/pr/1",
            "target":{"platform":"gitHub","pullRequestId":1},
            "pullRequest":{
                "title":"Title","description":"Body",
                "reviewedSourceCommit":"b".repeat(40),
                "reviewedMergeBaseCommit":"a".repeat(40)
            },
            "reviewers":[],"revisions":[],"threads":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let error = findings::consolidate_with_context(
        &reviewers,
        &candidates,
        &plan,
        &output,
        Some(&capture),
        &clock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("absent from capture"));
    assert!(!output.exists());
}

/// Merge consolidation accepts only exact publication destination equivalence.
#[test]
fn merge_requires_exact_publication_destination_homogeneity() {
    let cases = [
        ("existing then new", Some(("T1", "C1")), None, None, false),
        ("new then existing", None, Some(("T1", "C1")), None, false),
        (
            "new sources add follow-up",
            None,
            None,
            Some(("T1", "C1")),
            false,
        ),
        (
            "different comments",
            Some(("T1", "C1")),
            Some(("T1", "C2")),
            None,
            false,
        ),
        (
            "different threads",
            Some(("T1", "C1")),
            Some(("T2", "C1")),
            None,
            false,
        ),
        ("homogeneous new", None, None, None, true),
        (
            "homogeneous existing inherits",
            Some(("T1", "C1")),
            Some(("T1", "C1")),
            None,
            true,
        ),
    ];
    for (name, first_follow_up, second_follow_up, merged_follow_up, valid) in cases {
        let directory = TestDirectory::new("merge-destinations");
        let clock = SystemClock::default();
        let reviewers = directory.path("reviewers");
        fs::create_dir_all(&reviewers).unwrap();
        let content = |path: &str, follow_up: Option<(&str, &str)>| {
            let mut content = json!({
                "title":"Problem","description":"What fails","reasoning":"Why",
                "consequence":"Impact","recommendedAction":"Fix",
                "anchor":{"path":path}
            });
            if let Some((thread_id, comment_id)) = follow_up {
                content["followUp"] = json!({"threadId":thread_id,"commentId":comment_id});
            }
            content
        };
        let first = reviewers.join("first.json");
        let second = reviewers.join("second.json");
        let authored = directory.path("authored.json");
        findings::initialize(&first, "first", "correctness", false, &clock).unwrap();
        findings::initialize(&second, "second", "safety", false, &clock).unwrap();
        fs::write(
            &authored,
            serde_json::to_vec(&content("src/first.rs", first_follow_up)).unwrap(),
        )
        .unwrap();
        add_reviewer(&first, &authored, "reviewer", &[], &clock).unwrap();
        fs::write(
            &authored,
            serde_json::to_vec(&content("src/second.rs", second_follow_up)).unwrap(),
        )
        .unwrap();
        add_reviewer(&second, &authored, "reviewer", &[], &clock).unwrap();

        let mut merged = content("src/first.rs", merged_follow_up);
        merged["impactedLocations"] = json!([{"path":"src/second.rs"}]);
        fs::write(&authored, serde_json::to_vec(&merged).unwrap()).unwrap();
        let candidates = directory.path("candidates.json");
        let plan = directory.path("plan.json");
        let output = directory.path("consolidated.json");
        fs::write(
            &candidates,
            br#"{"schemaVersion":1,"clusters":[{"findingIds":["first-1","second-1"]}]}"#,
        )
        .unwrap();
        fs::write(
            &plan,
            br#"{"schemaVersion":2,"outcomes":[{"decision":"merge","clusterIndices":[0],"sourceFindingIds":["first-1","second-1"],"findingPath":"authored.json"}]}"#,
        )
        .unwrap();
        let result = findings::consolidate(&reviewers, &candidates, &plan, &output, &clock);
        assert_eq!(result.is_ok(), valid, "{name}: {result:?}");
        match result {
            Ok(artifact) if first_follow_up.is_some() => {
                assert_eq!(
                    artifact["findings"][0]["followUp"],
                    json!({"threadId":"T1","commentId":"C1"}),
                    "{name}"
                );
            }
            Err(error) => {
                assert_eq!(
                    ss_ai_runtime::classification(&error),
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "{name}: {error}"
                );
                assert!(!output.exists(), "{name}");
            }
            _ => {}
        }
    }
}

/// Source-backed synthesis preserves destination identity and source-free synthesis remains valid.
#[test]
fn synthesis_requires_homogeneous_sources_when_source_backed() {
    let directory = TestDirectory::new("synthesis-destinations");
    let clock = SystemClock::default();
    let artifact = directory.path("findings.json");
    let authored = directory.path("authored.json");
    let capture = directory.path("capture.json");
    let record = |id: &str, follow_up: Option<(&str, &str)>| {
        let mut record = json!({
            "schemaVersion":1,"id":id,"origin":"reviewer","sourceFindingIds":[id],
            "title":"Problem","description":"What fails","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/lib.rs"}
        });
        if let Some((thread_id, comment_id)) = follow_up {
            record["followUp"] = json!({"threadId":thread_id,"commentId":comment_id});
        }
        record
    };
    let authored_content = || {
        json!({
            "title":"Systemic problem","description":"What fails","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"path":"src/lib.rs"}
        })
    };
    let source_set = |first, second| {
        json!({
            "schemaVersion":1,"kind":"consolidated",
            "findings":[record("F1", first),record("F2", second)],"removed":[]
        })
    };
    fs::write(
        &artifact,
        serde_json::to_vec(&source_set(Some(("T1", "C1")), None)).unwrap(),
    )
    .unwrap();
    fs::write(&authored, serde_json::to_vec(&authored_content()).unwrap()).unwrap();
    let mixed = findings::add(
        &artifact,
        &authored,
        "synthesis",
        &["F1".into(), "F2".into()],
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&mixed),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    fs::write(
        &artifact,
        serde_json::to_vec(&source_set(Some(("T1", "C1")), Some(("T1", "C1")))).unwrap(),
    )
    .unwrap();
    let id = findings::add(
        &artifact,
        &authored,
        "synthesis",
        &["F1".into(), "F2".into()],
        &clock,
    )
    .unwrap();
    let result = findings::read_artifact(&artifact, &clock).unwrap();
    assert_eq!(id, "F3");
    assert_eq!(
        result["findings"][2]["followUp"],
        json!({"threadId":"T1","commentId":"C1"})
    );

    let source_free = findings::add(&artifact, &authored, "synthesis", &[], &clock).unwrap();
    assert_eq!(source_free, "F4");

    let mut capture_content = json!({
        "schemaVersion":4,"platform":"gitHub","repositoryUrl":"https://example.test/repo",
        "pullRequestUrl":"https://example.test/pr/1",
        "target":{"platform":"gitHub","pullRequestId":1},
        "pullRequest":{
            "title":"Title","description":"Body",
            "reviewedSourceCommit":"b".repeat(40),
            "reviewedMergeBaseCommit":"a".repeat(40)
        },
        "reviewers":[],"revisions":[],"threads":[]
    });
    capture_content["threads"] = json!([{
        "id":"T1","openingCommentId":"C1","kind":"text","resolution":"active",
        "isOutdated":false,"isAuthoredBySelf":false,
        "context":{"filePath":"src/lib.rs"},"decision":null,
        "url":null,"eventUtc":null,"lastUpdatedUtc":null,"comments":[]
    }]);
    fs::write(&capture, serde_json::to_vec(&capture_content).unwrap()).unwrap();
    fs::write(
        &artifact,
        serde_json::to_vec(&source_set(Some(("T1", "C1")), Some(("T1", "C1")))).unwrap(),
    )
    .unwrap();
    let inherited = findings::add_with_context(
        &artifact,
        &authored,
        Some(&capture),
        "synthesis",
        &["F1".into(), "F2".into()],
        &clock,
    )
    .unwrap();
    assert_eq!(inherited, "F3");

    capture_content["threads"] = json!([]);
    fs::write(&capture, serde_json::to_vec(&capture_content).unwrap()).unwrap();
    fs::write(
        &artifact,
        serde_json::to_vec(&source_set(Some(("T1", "C1")), Some(("T1", "C1")))).unwrap(),
    )
    .unwrap();
    let absent = findings::add_with_context(
        &artifact,
        &authored,
        Some(&capture),
        "synthesis",
        &["F1".into(), "F2".into()],
        &clock,
    )
    .unwrap_err();
    assert!(absent.to_string().contains("absent from capture"));
}

/// Detection resume is gated by journal evidence, including empty work.
#[test]
fn detection_signoff_rejects_unfinished_or_unverified_work() {
    let directory = TestDirectory::new("completion");
    let clock = SystemClock::default();
    let artifact = directory.path("reviewer.json");
    let queue = directory.path("queue.json");
    findings::initialize(&artifact, "reviewer", "correctness", false, &clock).unwrap();
    let before = fs::read(&artifact).unwrap();
    assert!(review_work::list_pending_writeups(&queue, 0, 10, &clock).is_err());
    let mut journal = json!({
        "schemaVersion":7, "kind":"fileGroups", "detectionStatus":"complete", "assignedGroupIds":["group"], "items":[], "inProgress":null,
        "completedGroupIds":["group"], "assessments":[],
        "batchReceipts":[{"groupId":"group","sha256":"A".repeat(64),
            "artifactPath":artifact.to_str().unwrap(),"findingIds":["missing"],"writeupIds":[]}],
        "pendingWriteups":[], "repairWriteupIds":[]
    });
    fs::write(&queue, serde_json::to_vec(&journal).unwrap()).unwrap();
    _ = review_work::list_pending_writeups(&queue, 0, 10, &clock).unwrap();
    assert_eq!(fs::read(&artifact).unwrap(), before);
    journal["batchReceipts"][0]["findingIds"] = json!([]);
    journal["failure"] = json!("worker failed");
    fs::write(&queue, serde_json::to_vec(&journal).unwrap()).unwrap();
    _ = review_work::list_pending_writeups(&queue, 0, 10, &clock).unwrap();
    journal["failure"] = Value::Null;
    fs::write(&queue, serde_json::to_vec(&journal).unwrap()).unwrap();
    let complete = review_work::list_pending_writeups(&queue, 0, 10, &clock).unwrap();
    assert_eq!(complete["complete"], true);
    assert_eq!(complete["items"], json!([]));
    let resumed = findings::initialize_with_queue_result(
        &artifact,
        "reviewer",
        "correctness",
        false,
        true,
        &queue,
        &clock,
    )
    .unwrap();
    _ = format!("{resumed:?}");
    assert!(resumed.resumed_existing);
    assert_eq!(resumed.artifact["schemaVersion"], 3);
    let new_artifact = directory.path("new.json");
    let new_queue = directory.path("new-queue.json");
    let created = findings::initialize_with_queue_result(
        &new_artifact,
        "new",
        "correctness",
        false,
        true,
        &new_queue,
        &clock,
    )
    .unwrap();
    assert!(!created.resumed_existing);
    assert!(
        findings::initialize_with_queue(
            &artifact,
            "other",
            "correctness",
            false,
            true,
            &queue,
            &clock,
        )
        .is_err()
    );
    let missing_artifact = directory.path("missing-reviewer.json");
    assert!(
        findings::initialize_with_queue(
            &missing_artifact,
            "reviewer",
            "correctness",
            false,
            true,
            &queue,
            &clock,
        )
        .is_err()
    );
}

#[test]
fn initialization_does_not_create_state_for_a_mistyped_queue_path() {
    let directory = TestDirectory::new("mistyped-queue");
    let clock = SystemClock::default();
    let artifact = directory.path("reviewer.json");
    let missing = directory.path("mistyped-session");
    let queue = missing.join("queue.json");

    let error = findings::initialize_with_queue_result(
        &artifact,
        "reviewer",
        "correctness",
        false,
        true,
        &queue,
        &clock,
    )
    .unwrap_err();

    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("typos"));
    assert!(!missing.exists());
    assert!(fs::read_dir(directory.0.path()).unwrap().next().is_none());
}

#[test]
fn resume_rejects_a_shared_missing_parent_before_creating_state() {
    let directory = TestDirectory::new("shared-missing-parent");
    let missing = directory.path("mistyped-session");
    let artifact = missing.join("reviewer.json");
    let queue = missing.join("queue.json");

    let error = findings::initialize_with_queue_result(
        &artifact,
        "reviewer",
        "correctness",
        false,
        true,
        &queue,
        &SystemClock::default(),
    )
    .unwrap_err();

    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("typos"));
    assert!(!missing.exists());
}

#[test]
fn initialization_rejects_an_active_journal_before_creating_artifact_state() {
    let directory = TestDirectory::new("active-mistyped-artifact");
    let clock = SystemClock::default();
    let queue = directory.path("queue.json");
    let transaction = FileTransaction::open(&queue, &clock).unwrap();
    transaction
        .write_bytes(
            &serde_json::to_vec(&json!({
                "schemaVersion":7,
                "kind":"fileGroups",
                "detectionStatus":"open",
                "assignedGroupIds":["group"],
                "items":[],
                "inProgress":null,
                "completedGroupIds":["group"],
                "assessments":[],
                "failure":null,
                "batchReceipts":[],
                "pendingWriteups":[],
                "repairWriteupIds":[]
            }))
            .unwrap(),
        )
        .unwrap();
    drop(transaction);
    let missing = directory.path("mistyped-findings");
    let artifact = missing.join("reviewer.json");
    let mut locks_before: Vec<_> = fs::read_dir(directory.0.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension() == Some(std::ffi::OsStr::new("lock")))
        .collect();
    locks_before.sort();

    let error = findings::initialize_with_queue_result(
        &artifact,
        "reviewer",
        "correctness",
        false,
        true,
        &queue,
        &clock,
    )
    .unwrap_err();

    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("typos"));
    assert!(!missing.exists());
    let mut locks_after: Vec<_> = fs::read_dir(directory.0.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension() == Some(std::ffi::OsStr::new("lock")))
        .collect();
    locks_after.sort();
    assert_eq!(locks_after, locks_before);
}

/// Concurrent allocation must observe the preceding writer's committed ID.
#[test]
fn concurrent_appends_allocate_distinct_ids() {
    let directory = TestDirectory::new("concurrent");
    let clock = SystemClock::default();
    let artifact = directory.path("reviewer.json");
    let findings = ["alpha", "beta", "gamma"]
        .into_iter()
        .map(|title| {
            let path = directory.path(&format!("{title}.json"));
            fs::write(
                &path,
                serde_json::to_vec(&json!({
                    "title":title,
                    "description":"What fails",
                    "reasoning":"Why",
                    "consequence":"Impact",
                    "recommendedAction":"Fix",
                    "anchor":{"path":"src/lib.rs"}
                }))
                .unwrap(),
            )
            .unwrap();
            path
        })
        .collect::<Vec<_>>();
    findings::initialize(&artifact, "reviewer", "correctness", false, &clock).unwrap();
    let queue = directory.path(".reviewer.queue");
    fs::write(
        &queue,
        serde_json::to_vec(&json!({
            "schemaVersion":7,"kind":"fileGroups","detectionStatus":"complete",
            "assignedGroupIds":["group"],"items":[],"inProgress":null,
            "completedGroupIds":["group"],"assessments":[],
            "failure":null,"batchReceipts":[],"pendingWriteups":[
                {
                    "writeupId":"reviewer-W1","groupId":"group",
                    "assessment":"Fixture writeup","status":"pending",
                    "findingId":null,"originalAssessmentSha256":"A".repeat(64)
                },
                {
                    "writeupId":"reviewer-W2","groupId":"group",
                    "assessment":"Fixture writeup","status":"pending",
                    "findingId":null,"originalAssessmentSha256":"A".repeat(64)
                },
                {
                    "writeupId":"reviewer-W3","groupId":"group",
                    "assessment":"Fixture writeup","status":"pending",
                    "findingId":null,"originalAssessmentSha256":"A".repeat(64)
                }
            ],
            "repairWriteupIds":["reviewer-W1","reviewer-W2","reviewer-W3"]
        }))
        .unwrap(),
    )
    .unwrap();
    let results = synchronized_writer_count(&artifact, findings.len(), {
        let artifact = artifact.clone();
        move |index, clock| {
            findings::add_writeup(
                &artifact,
                &queue,
                &format!("reviewer-W{}", index + 1),
                &findings[index],
                None,
                "reviewer",
                &[],
                clock,
            )
            .map_err(|error| error.to_string())
        }
    });
    let mut ids: Vec<_> = results.into_iter().map(Result::unwrap).collect();
    assert!(ids.iter().all(|id| !id.trim().is_empty()));
    ids.sort();
    ids.dedup();
    assert_eq!(ids, ["reviewer-1", "reviewer-2", "reviewer-3"]);
    let artifact = findings::read_artifact(&artifact, &clock).unwrap();
    let titles = artifact["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| finding["title"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(titles, ["alpha", "beta", "gamma"]);
}

/// Reports contention and completion without elapsed-time coordination.
enum UpdateEvent {
    Waiting(usize),
    Complete(usize, Result<String, String>),
}

/// Holds a worker on its first lock conflict until the test permits it.
struct UpdateClock {
    index: usize,
    events: Sender<UpdateEvent>,
    permit: RefCell<Option<Receiver<()>>>,
}

impl Clock for UpdateClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        let permit = self.permit.borrow_mut().take().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Contention,
                "Unexpected repeated lock contention",
            )
        })?;
        self.events
            .send(UpdateEvent::Waiting(self.index))
            .map_err(|error| {
                ss_ai_runtime::caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot signal contention",
                    error,
                )
            })?;
        permit.recv().map_err(|error| {
            ss_ai_runtime::caused_by(ss_ai_runtime::ErrorKind::Io, "Cannot receive permit", error)
        })?;
        Ok(())
    }
}

/// Forces both writers to encounter the retained lock, then permits each retry
/// only after the preceding writer has completed. Completion signals include
/// errors and panics, so an early failure cannot masquerade as contention.
fn synchronized_writers(
    path: &Path,
    operation: impl Fn(usize, &dyn Clock) -> Result<String, String> + Send + Sync + 'static,
) -> Vec<Result<String, String>> {
    synchronized_writer_count(path, 2, operation)
}

/// Runs a fixed number of writers through the same controlled contention sequence.
fn synchronized_writer_count(
    path: &Path,
    count: usize,
    operation: impl Fn(usize, &dyn Clock) -> Result<String, String> + Send + Sync + 'static,
) -> Vec<Result<String, String>> {
    let clock = SystemClock::default();
    let transaction = FileTransaction::open(path, &clock).unwrap();
    let (events, received) = mpsc::channel();
    let operation = std::sync::Arc::new(operation);
    let mut permits = Vec::new();
    let mut workers = Vec::new();
    for index in 0..count {
        let (permit, receiver) = mpsc::channel();
        permits.push(permit);
        workers.push(std::thread::spawn({
            let events = events.clone();
            let operation = std::sync::Arc::clone(&operation);
            move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let clock = UpdateClock {
                        index,
                        events: events.clone(),
                        permit: RefCell::new(Some(receiver)),
                    };
                    operation(index, &clock)
                }))
                .unwrap_or_else(|_| Err("Worker panicked".into()));
                events
                    .send(UpdateEvent::Complete(index, result))
                    .expect("The coordinator receives results until every worker completes");
            }
        }));
    }
    drop(events);
    let mut waiting = Vec::new();
    let mut results = Vec::new();
    for _ in 0..count {
        match received.recv() {
            Ok(UpdateEvent::Waiting(index)) => waiting.push(index),
            Ok(UpdateEvent::Complete(index, result)) => results.push((index, result)),
            Err(_) => break,
        }
    }
    drop(transaction);
    waiting.sort_unstable();
    for index in &waiting {
        if permits[*index].send(()).is_ok() {
            match received.recv() {
                Ok(UpdateEvent::Complete(index, result)) => results.push((index, result)),
                Ok(UpdateEvent::Waiting(index)) => {
                    results.push((index, Err("Unexpected repeated contention".into())));
                }
                Err(_) => break,
            }
        }
    }
    drop(permits);
    for worker in workers {
        worker.join().unwrap();
    }
    results.sort_by_key(|(index, _)| *index);
    assert_eq!(
        waiting,
        (0..count).collect::<Vec<_>>(),
        "Every worker must encounter contention"
    );
    assert_eq!(results.len(), count, "Every worker must report completion");
    assert_eq!(
        results.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
        (0..count).collect::<Vec<_>>(),
        "Each worker must report its own result"
    );
    results.into_iter().map(|(_, result)| result).collect()
}

/// Concurrent focus-area consumers each receive a distinct item or exhaustion.
#[test]
fn concurrent_focus_area_claims_are_unique_and_exhaustive() {
    let directory = TestDirectory::new("focus-claims");
    let queue = directory.path("focus.json");
    fs::write(
        &queue,
        serde_json::to_vec(&json!({"schemaVersion":2,"kind":"focusAreas",
        "items":[{"reviewerId":"a"},{"reviewerId":"b"},{"reviewerId":"c"}],"claimed":[]}))
        .unwrap(),
    )
    .unwrap();
    let mut ids = Vec::new();
    let mut exhausted = 0;
    for _ in 0..2 {
        let results = synchronized_writers(&queue, {
            let queue = queue.clone();
            move |_, clock| {
                review_work::next(&queue, clock)
                    .map(|value| value.to_string())
                    .map_err(|error| error.to_string())
            }
        });
        for result in results {
            let page: Value = serde_json::from_str(&result.unwrap()).unwrap();
            if page["exhausted"] == true {
                exhausted += 1;
            } else {
                ids.push(page["item"]["reviewerId"].as_str().unwrap().to_owned());
            }
        }
    }
    ids.sort();
    assert_eq!(ids, ["a", "b", "c"]);
    assert_eq!(exhausted, 1);
    let final_queue: Value = serde_json::from_slice(&fs::read(queue).unwrap()).unwrap();
    assert_eq!(final_queue["items"], json!([]));
    assert_eq!(final_queue["claimed"].as_array().unwrap().len(), 3);
    assert!(
        final_queue["claimed"]
            .as_array()
            .unwrap()
            .iter()
            .all(|claim| claim["attemptName"].is_null()
                && claim["attemptDirectory"].is_null()
                && claim["assignmentPath"].is_null())
    );
}

/// Concurrent plan writers must use the last committed state for idempotency,
/// conflicts, and replacement as well as ordinary appends.
#[test]
fn synchronized_plan_appends_preserve_committed_state() {
    let directory = TestDirectory::new("synchronized-plans");
    let clock = SystemClock::default();
    for (kind, name, first, second) in [
        (
            workflow_plan::PlanKind::MergeCandidates,
            "candidates",
            json!({"findingIds":["a","b"]}),
            json!({"findingIds":["c","d"]}),
        ),
        (
            workflow_plan::PlanKind::MergePlan,
            "merges",
            json!({"decision":"merge","clusterIndices":[0],
                "sourceFindingIds":["a","b"],"findingPath":"f"}),
            json!({"decision":"merge","clusterIndices":[1],
                "sourceFindingIds":["c","d"],"findingPath":"g"}),
        ),
        (
            workflow_plan::PlanKind::Updates,
            "updates",
            json!({"findingId":"a","findingPath":"f"}),
            json!({"findingId":"b","findingPath":"g"}),
        ),
        (
            workflow_plan::PlanKind::Removals,
            "removals",
            json!({"findingId":"a","reason":"first"}),
            json!({"findingId":"b","reason":"second"}),
        ),
        (
            workflow_plan::PlanKind::Decisions,
            "decisions",
            json!({"findingId":"a","decision":"approved"}),
            json!({"findingId":"b","decision":"rejected"}),
        ),
    ] {
        for duplicate in [false, true] {
            let plan = directory.path(&format!("{name}-{duplicate}.json"));
            let drafts = [
                directory.path(&format!("{name}-first.json")),
                directory.path(&format!("{name}-second.json")),
            ];
            fs::write(&drafts[0], serde_json::to_vec(&first).unwrap()).unwrap();
            fs::write(
                &drafts[1],
                serde_json::to_vec(if duplicate { &first } else { &second }).unwrap(),
            )
            .unwrap();
            workflow_plan::initialize(kind, &plan, &clock).unwrap();
            let results = synchronized_writers(&plan, {
                let plan = plan.clone();
                move |index, clock| {
                    workflow_plan::append(kind, &plan, &drafts[index], None, clock)
                        .map(|()| String::new())
                        .map_err(|error| error.to_string())
                }
            });
            assert!(results.iter().all(Result::is_ok), "{name}: {results:?}");
            let items = workflow_plan::read(kind, &plan, &clock).unwrap();
            assert_eq!(items.items().len(), if duplicate { 1 } else { 2 }, "{name}");
        }
    }

    let plan = directory.path("conflicting-merges.json");
    let drafts = [
        directory.path("merge-first.json"),
        directory.path("merge-second.json"),
    ];
    fs::write(
        &drafts[0],
        r#"{"decision":"merge","clusterIndices":[0],"sourceFindingIds":["a","b"],"findingPath":"f"}"#,
    )
    .unwrap();
    fs::write(
        &drafts[1],
        r#"{"decision":"merge","clusterIndices":[1],"sourceFindingIds":["b","c"],"findingPath":"g"}"#,
    )
    .unwrap();
    workflow_plan::initialize(workflow_plan::PlanKind::MergePlan, &plan, &clock).unwrap();
    let results = synchronized_writers(&plan, {
        let plan = plan.clone();
        move |index, clock| {
            workflow_plan::append(
                workflow_plan::PlanKind::MergePlan,
                &plan,
                &drafts[index],
                None,
                clock,
            )
            .map(|()| String::new())
            .map_err(|_error| String::new())
        }
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);
    assert_eq!(
        workflow_plan::read(workflow_plan::PlanKind::MergePlan, &plan, &clock)
            .unwrap()
            .items()
            .len(),
        1
    );

    let plan = directory.path("replacements.json");
    let drafts = [
        directory.path("replace-first.json"),
        directory.path("replace-second.json"),
    ];
    workflow_plan::initialize(workflow_plan::PlanKind::Updates, &plan, &clock).unwrap();
    for (index, id) in ["a", "b"].into_iter().enumerate() {
        fs::write(
            &drafts[index],
            serde_json::to_vec(&json!({"findingId":id,"findingPath":"old"})).unwrap(),
        )
        .unwrap();
        workflow_plan::append(
            workflow_plan::PlanKind::Updates,
            &plan,
            &drafts[index],
            None,
            &clock,
        )
        .unwrap();
        fs::write(
            &drafts[index],
            serde_json::to_vec(&json!({"findingId":id,"findingPath":"new"})).unwrap(),
        )
        .unwrap();
    }
    let results = synchronized_writers(&plan, {
        let plan = plan.clone();
        move |index, clock| {
            workflow_plan::append(
                workflow_plan::PlanKind::Updates,
                &plan,
                &drafts[index],
                Some(index),
                clock,
            )
            .map(|()| String::new())
            .map_err(|error| error.to_string())
        }
    });
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    let plan = workflow_plan::read(workflow_plan::PlanKind::Updates, &plan, &clock).unwrap();
    assert_eq!(plan.items().len(), 2);
    for item in plan.items() {
        let workflow_plan::PlanItem::Update(update) = item else {
            panic!("Expected an update")
        };
        assert_eq!(Path::new(&update.finding_path).file_name().unwrap(), "new");
    }
}

/// Updates to distinct findings must survive a contended read-modify-write.
#[test]
fn synchronized_updates_preserve_both_rewrites() {
    let directory = TestDirectory::new("synchronized-updates");
    let clock = SystemClock::default();
    let artifact = directory.path("reviewer.json");
    let original = directory.path("original.json");
    let one = directory.path("one.json");
    let two = directory.path("two.json");
    let mut content = json!({
        "title":"The retry loop never terminates", "description":"What fails",
        "reasoning":"Why", "consequence":"Impact", "recommendedAction":"Fix",
        "anchor":{"path":"src/retry.rs","startLine":42}
    });
    fs::write(&original, serde_json::to_vec(&content).unwrap()).unwrap();
    findings::initialize(&artifact, "g1", "correctness", false, &clock).unwrap();
    add_reviewer(&artifact, &original, "reviewer", &[], &clock).unwrap();
    add_reviewer(&artifact, &original, "reviewer", &[], &clock).unwrap();
    content["title"] = json!("First rewrite");
    fs::write(&one, serde_json::to_vec(&content).unwrap()).unwrap();
    content["title"] = json!("Second rewrite");
    fs::write(&two, serde_json::to_vec(&content).unwrap()).unwrap();

    let results = synchronized_writers(&artifact, {
        let artifact = artifact.clone();
        let updates = [("g1-1", one), ("g1-2", two)];
        move |index, clock| {
            let (id, path) = &updates[index];
            findings::update(&artifact, &[(id.to_string(), path.clone())], clock)
                .map(|()| String::new())
                .map_err(|error| error.to_string())
        }
    });
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    let artifact = findings::read_artifact(&artifact, &clock).unwrap();
    assert_eq!(artifact["findings"][0]["title"], "First rewrite");
    assert_eq!(artifact["findings"][1]["title"], "Second rewrite");
}

/// Finding records retain their content and provenance throughout the lifecycle.
#[test]
fn lifecycle_preserves_records_through_index_and_consolidation() {
    let directory = TestDirectory::new("lifecycle-roundtrip");
    let clock = SystemClock::default();
    let root = directory.path("reviewers");
    #[expect(
        clippy::create_dir,
        reason = "A collision must fail rather than reuse test files"
    )]
    fs::create_dir(&root).unwrap();
    let alpha = root.join("alpha.json");
    let beta = root.join("beta.json");
    let content = directory.path("authored.json");
    let revised = directory.path("revised.json");
    let original = json!({
        "title":"The retry loop never terminates",
        "description":"A \"quoted\" phrase, a `backtick`, an escape \\n, and a path C:\\src\\lib.rs.\nA second line with 🚀.",
        "reasoning":"The counter is incremented in a branch that cannot be reached.",
        "consequence":"A transient failure hangs the caller indefinitely.",
        "recommendedAction":"Increment the counter outside the branch.",
        "anchor":{"path":"src/./retry.rs","startLine":42},
        "references":[{"text":"Reference","url":"https://example.invalid"}],
        "impactedLocations":[{"path":"src/backoff.rs","startLine":8}],
        "followUp":{"threadId":"RT_kw1","commentId":"PRRC_1"}
    });
    fs::write(&content, serde_json::to_vec(&original).unwrap()).unwrap();
    let mut rewritten = original.clone();
    rewritten["title"] = json!("Rewrite without changing provenance");
    fs::write(&revised, serde_json::to_vec(&rewritten).unwrap()).unwrap();
    findings::initialize(&alpha, "alpha", "correctness", false, &clock).unwrap();
    add_reviewer(&alpha, &content, "reviewer", &[], &clock).unwrap();
    let artifact = findings::read_artifact(&alpha, &clock).unwrap();
    assert_eq!(artifact["findings"][0]["id"], "alpha-1");
    assert_eq!(
        artifact["findings"][0]["description"],
        original["description"]
    );
    assert_eq!(artifact["findings"][0]["anchor"]["path"], "src/retry.rs");
    assert_eq!(
        add_reviewer(&alpha, &content, "synthesis", &["source-1".into()], &clock).unwrap(),
        "alpha-2"
    );
    findings::update(&alpha, &[("alpha-2".into(), revised)], &clock).unwrap();
    let artifact = findings::read_artifact(&alpha, &clock).unwrap();
    assert_eq!(artifact["findings"][1]["origin"], "synthesis");
    assert_eq!(
        artifact["findings"][1]["sourceFindingIds"],
        json!(["source-1"])
    );
    assert_eq!(artifact["findings"][1]["title"], rewritten["title"]);
    findings::remove(
        &alpha,
        &[("alpha-1".into(), "Covered elsewhere".into())],
        &clock,
    )
    .unwrap();
    add_reviewer(&alpha, &content, "reviewer", &[], &clock).unwrap();
    let artifact = findings::read_artifact(&alpha, &clock).unwrap();
    assert_eq!(artifact["removed"][0]["finding"]["id"], "alpha-1");
    assert_eq!(artifact["removed"][0]["reason"], "Covered elsewhere");
    assert_eq!(artifact["findings"][1]["id"], "alpha-3");

    findings::initialize(&beta, "beta", "security", false, &clock).unwrap();
    let validation =
        findings::validate_artifacts(&root, &["alpha".into(), "beta".into()], &clock).unwrap();
    assert_eq!(validation["isValid"], true, "{validation}");
    let index_rs = directory.path("index-rs.json");
    let rust_index = findings::build_index(&root, &index_rs, &clock).unwrap();
    assert_eq!(
        rust_index,
        json!({"schemaVersion":1,"findings":[
            {"id":"alpha-2","reviewerId":"alpha","focusArea":"correctness",
             "title":"Rewrite without changing provenance",
             "description":original["description"],"recommendedAction":original["recommendedAction"],
             "anchorPath":"src/retry.rs","impactedPaths":["src/backoff.rs"],
             "followUpThreadId":"RT_kw1"},
            {"id":"alpha-3","reviewerId":"alpha","focusArea":"correctness",
             "title":"The retry loop never terminates",
             "description":original["description"],"recommendedAction":original["recommendedAction"],
             "anchorPath":"src/retry.rs","impactedPaths":["src/backoff.rs"],
             "followUpThreadId":"RT_kw1"}
        ]})
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(index_rs).unwrap()).unwrap(),
        rust_index
    );
    let rs_output = directory.path("consolidated-rs.json");
    let (candidates, plan) = empty_merge_inputs(&directory);
    let rust_output = findings::consolidate(&root, &candidates, &plan, &rs_output, &clock).unwrap();
    let mut expected = original.clone();
    expected["anchor"] =
        json!({"kind":"line","path":"src/retry.rs","startLine":42,"endLine":42,"side":"right"});
    expected["impactedLocations"] =
        json!([{"path":"src/backoff.rs","startLine":8,"endLine":8,"side":"right"}]);
    expected["schemaVersion"] = json!(1);
    expected["id"] = json!("F1");
    expected["origin"] = json!("synthesis");
    expected["sourceFindingIds"] = json!(["alpha-2"]);
    expected["title"] = rewritten["title"].clone();
    let mut second = expected.clone();
    second["id"] = json!("F2");
    second["origin"] = json!("reviewer");
    second["sourceFindingIds"] = json!(["alpha-3"]);
    second["title"] = original["title"].clone();
    assert_eq!(
        rust_output,
        json!({"schemaVersion":1,"kind":"consolidated",
        "findings":[expected,second],"removed":[]})
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(rs_output).unwrap()).unwrap(),
        rust_output
    );
}

/// Authored content must meet the validation contract, including boundary values.
#[test]
fn finding_content_cases_cover_validation_boundaries() {
    let directory = TestDirectory::new("content-corpus");
    let clock = SystemClock::default();
    let artifact = directory.path("reviewer.json");
    let content = directory.path("finding.json");
    findings::initialize(&artifact, "g1", "correctness", false, &clock).unwrap();
    let baseline = json!({
        "title":"The retry loop never terminates",
        "description":"The loop condition is never updated.",
        "reasoning":"The counter is incremented in a branch that cannot be reached.",
        "consequence":"A transient failure hangs the caller indefinitely.",
        "recommendedAction":"Increment the counter outside the branch.",
        "anchor":{"path":"src/retry.rs","startLine":42}
    });
    let mut cases = vec![("valid", baseline.clone(), true)];
    for (name, field, value, valid) in [
        ("blank description", "description", json!("  "), false),
        ("non-string reasoning", "reasoning", json!(5), false),
        (
            "control in prose",
            "description",
            json!("one\u{0001}two"),
            false,
        ),
        (
            "formatting whitespace",
            "description",
            json!("one\ntwo\tthree"),
            true,
        ),
        ("control in title", "title", json!("one\ntwo"), false),
        ("title at bound", "title", json!("a".repeat(240)), true),
        ("title over bound", "title", json!("a".repeat(241)), false),
        ("unknown priority", "priority", json!("high"), false),
        ("tool-owned id", "id", json!("manual"), false),
    ] {
        let mut finding = baseline.clone();
        finding[field] = value;
        cases.push((name, finding, valid));
    }
    for (name, finding, valid) in cases {
        fs::write(&content, serde_json::to_vec(&finding).unwrap()).unwrap();
        let result = add_reviewer(&artifact, &content, "reviewer", &[], &clock);
        assert_eq!(result.is_ok(), valid, "Rust case {name}: {result:?}");
    }
}

/// Stored records and authored input share the prose and structured-field contract.
#[test]
fn finding_validation_covers_prose_controls_and_structured_fields() {
    let baseline = json!({
        "schemaVersion":1,"id":"g1-1","sourceFindingIds":[],"origin":"reviewer",
        "title":"Problem","description":"What fails","reasoning":"Why",
        "consequence":"Impact","recommendedAction":"Fix",
        "anchor":{"kind":"line","path":"src/retry.rs","startLine":42}
    });
    let valid = |record: &Value| {
        findings::validate_artifact(&json!({
            "schemaVersion":3,"kind":"reviewer","reviewerId":"g1",
            "focusArea":"correctness","findings":[record],
            "writeupReceipts":[]
        }))
    };
    for field in [
        "title",
        "description",
        "reasoning",
        "consequence",
        "recommendedAction",
    ] {
        let mut missing = baseline.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(valid(&missing).is_err(), "missing {field}");
        for value in [json!(""), json!("  "), json!(7)] {
            let mut invalid = baseline.clone();
            invalid[field] = value;
            assert!(valid(&invalid).is_err(), "invalid {field}");
        }
        for code in 0..32_u32 {
            let mut record = baseline.clone();
            record[field] = json!(format!("before{}after", char::from_u32(code).unwrap()));
            let allowed = field != "title" && matches!(code, 9 | 10);
            let result = valid(&record);
            assert_eq!(result.is_ok(), allowed, "{field} U+{code:04X}");
            if let Err(error) = result {
                assert_eq!(
                    ss_ai_runtime::classification(&error),
                    ss_ai_runtime::ErrorKind::InvalidInput
                );
            }
        }
    }

    for (title, accepted) in [
        ("—".repeat(240), true),
        ("—".repeat(241), false),
        ("🤖".repeat(120), true),
        ("🤖".repeat(121), false),
    ] {
        let mut record = baseline.clone();
        record["title"] = json!(title);
        let result = valid(&record);
        assert_eq!(result.is_ok(), accepted, "UTF-16 title bound");
        if let Err(error) = result {
            assert_eq!(
                ss_ai_runtime::classification(&error),
                ss_ai_runtime::ErrorKind::InvalidInput
            );
        }
    }

    for (field, value) in [
        ("references", json!([{"url":"https://example.invalid"}])),
        ("references", json!([{"text":"reference","extra":true}])),
        ("impactedLocations", json!([{"startLine":3}])),
        (
            "impactedLocations",
            json!([{"path":"src/a.rs","endLine":3}]),
        ),
        (
            "impactedLocations",
            json!([{"path":"src/a.rs","side":"left"}]),
        ),
        ("impactedLocations", json!([{"path":"src\\a.rs"}])),
        ("followUp", json!({"threadId":"T"})),
        ("followUp", json!({"commentId":"C"})),
        (
            "followUp",
            json!({"threadId":"T","commentId":"C","extra":true}),
        ),
        (
            "anchor",
            json!({"kind":"line","path":"/src/a.rs","startLine":1}),
        ),
        (
            "anchor",
            json!({"kind":"line","path":"src/a.rs","startLine":"42"}),
        ),
        (
            "anchor",
            json!({"kind":"line","path":"src/a.rs","startLine":1,"extra":true}),
        ),
    ] {
        let mut record = baseline.clone();
        record[field] = value;
        assert!(valid(&record).is_err(), "{field}: {}", record[field]);
    }
    let mut record = baseline;
    record["references"] = json!([]);
    record["impactedLocations"] = json!([]);
    assert!(valid(&record).is_ok());
}

/// Merges reject lost evidence and preserve source identifiers.
#[test]
fn consolidation_merge_cases_preserve_evidence() {
    let directory = TestDirectory::new("merge-corpus");
    let clock = SystemClock::default();
    let reviewers = directory.path("reviewers");
    #[expect(
        clippy::create_dir,
        reason = "A collision must fail rather than reuse test files"
    )]
    fs::create_dir(&reviewers).unwrap();
    let first = reviewers.join("g1.json");
    let second = reviewers.join("g2.json");
    let content = directory.path("content.json");
    let merged = directory.path("merged.json");
    let candidates = directory.path("candidates.json");
    let plan = directory.path("plan.json");
    let native_output = directory.path("native.json");
    let finding = |path, line| {
        json!({
            "title":"Terminate the retry loop",
            "description":"The loop condition is never updated.",
            "reasoning":"The counter is incremented in a branch that cannot be reached.",
            "consequence":"A transient failure hangs the caller indefinitely.",
            "recommendedAction":"Increment the counter outside the branch.",
            "anchor":{"path":path,"startLine":line},
            "followUp":{"threadId":"RT_kw1","commentId":"PRRC_1"}
        })
    };
    findings::initialize(&first, "g1", "correctness", false, &clock).unwrap();
    findings::initialize(&second, "g2", "security", false, &clock).unwrap();
    fs::write(
        &content,
        serde_json::to_vec(&finding("src/retry.rs", 42)).unwrap(),
    )
    .unwrap();
    add_reviewer(&first, &content, "reviewer", &[], &clock).unwrap();
    add_reviewer(&first, &content, "reviewer", &[], &clock).unwrap();
    fs::write(
        &content,
        serde_json::to_vec(&finding("src/backoff.rs", 8)).unwrap(),
    )
    .unwrap();
    add_reviewer(&second, &content, "synthesis", &[], &clock).unwrap();
    fs::write(
        &merged,
        serde_json::to_vec(&finding("src/retry.rs", 42)).unwrap(),
    )
    .unwrap();
    fs::write(
        &candidates,
        serde_json::to_vec(&json!({
            "schemaVersion":1,"clusters":[{"findingIds":["g1-1","g2-1"]}]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &plan,
        serde_json::to_vec(&json!({
            "schemaVersion":2,"outcomes":[{"decision":"merge","clusterIndices":[0],
                "sourceFindingIds":["g1-1","g2-1"],"findingPath":"merged.json"}]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(findings::consolidate(&reviewers, &candidates, &plan, &native_output, &clock).is_err());
    assert!(!native_output.exists());

    let mut covering = finding("src/retry.rs", 40);
    covering["anchor"]["endLine"] = json!(45);
    covering["impactedLocations"] = json!([{"path":"src/backoff.rs","startLine":5,"endLine":10}]);
    fs::write(&merged, serde_json::to_vec(&covering).unwrap()).unwrap();
    let native =
        findings::consolidate(&reviewers, &candidates, &plan, &native_output, &clock).unwrap();
    let mut merged_expected = covering.clone();
    merged_expected["anchor"]["kind"] = json!("line");
    merged_expected["anchor"]["side"] = json!("right");
    merged_expected["impactedLocations"][0]["side"] = json!("right");
    merged_expected["references"] = json!([]);
    merged_expected["schemaVersion"] = json!(1);
    merged_expected["id"] = json!("F1");
    merged_expected["origin"] = json!("synthesis");
    merged_expected["sourceFindingIds"] = json!(["g1-1", "g2-1"]);
    let mut untouched = finding("src/retry.rs", 42);
    untouched["anchor"]["kind"] = json!("line");
    untouched["anchor"]["endLine"] = json!(42);
    untouched["anchor"]["side"] = json!("right");
    untouched["references"] = json!([]);
    untouched["impactedLocations"] = json!([]);
    untouched["schemaVersion"] = json!(1);
    untouched["id"] = json!("F2");
    untouched["origin"] = json!("reviewer");
    untouched["sourceFindingIds"] = json!(["g1-2"]);
    assert_eq!(
        native,
        json!({"schemaVersion":1,"kind":"consolidated",
        "findings":[merged_expected,untouched],"removed":[]})
    );
    assert_eq!(native["findings"][0]["origin"], "synthesis");
    assert_eq!(
        native["findings"][0]["sourceFindingIds"],
        json!(["g1-1", "g2-1"])
    );
    assert_eq!(native["findings"][1]["sourceFindingIds"], json!(["g1-2"]));

    fs::write(
        &candidates,
        br#"{"schemaVersion":1,"clusters":[{"findingIds":["g1-1","g2-1","g1-2"]}]}"#,
    )
    .unwrap();
    fs::write(
        &plan,
        serde_json::to_vec(&json!({
            "schemaVersion":2,"outcomes":[
                {"decision":"merge","clusterIndices":[0],
                    "sourceFindingIds":["g1-1","g2-1"],"findingPath":"merged.json"},
                {"decision":"merge","clusterIndices":[0],
                    "sourceFindingIds":["g1-1","g1-2"],"findingPath":"merged.json"}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let duplicate =
        findings::consolidate(&reviewers, &candidates, &plan, &native_output, &clock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&duplicate),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    fs::write(
        &plan,
        serde_json::to_vec(&json!({
            "schemaVersion":2,"outcomes":[{"decision":"merge","clusterIndices":[0],
                "sourceFindingIds":["g1-1","g2-1"],"findingPath":"merged.json"}]
        }))
        .unwrap(),
    )
    .unwrap();

    let mut different = finding("src/backoff.rs", 8);
    different["followUp"]["threadId"] = json!("another-thread");
    fs::write(&content, serde_json::to_vec(&different).unwrap()).unwrap();
    findings::update(&second, &[("g2-1".into(), content)], &clock).unwrap();
    let native_before = fs::read(&native_output).unwrap();
    assert!(findings::consolidate(&reviewers, &candidates, &plan, &native_output, &clock).is_err());
    assert_eq!(fs::read(&native_output).unwrap(), native_before);
}

/// Anchor validation checks shape and path normalization.
#[test]
fn finding_anchor_cases_cover_validation_boundaries() {
    let directory = TestDirectory::new("anchor-corpus");
    let clock = SystemClock::default();
    let artifact = directory.path("reviewer.json");
    let content = directory.path("finding.json");
    findings::initialize(&artifact, "g1", "correctness", false, &clock).unwrap();
    let baseline = json!({
        "title":"The retry loop never terminates",
        "description":"The loop condition is never updated.",
        "reasoning":"The counter is incremented in a branch that cannot be reached.",
        "consequence":"A transient failure hangs the caller indefinitely.",
        "recommendedAction":"Increment the counter outside the branch.",
        "anchor":{"path":"src/retry.rs","startLine":42}
    });
    let mut cases = Vec::new();
    for (name, anchor, valid) in [
        ("file anchor", json!({"path":"src/retry.rs"}), true),
        (
            "internal location kind",
            json!({"kind":"location","path":"src/retry.rs"}),
            false,
        ),
        (
            "file with position",
            json!({"path":"src/retry.rs","startLine":1}),
            true,
        ),
        (
            "missing line",
            json!({"path":"src/retry.rs","endLine":42}),
            false,
        ),
        (
            "zero line",
            json!({"path":"src/retry.rs","startLine":0}),
            false,
        ),
        (
            "reversed lines",
            json!({"path":"src/retry.rs","startLine":42,"endLine":41}),
            false,
        ),
        (
            "left side",
            json!({"path":"src/retry.rs","startLine":42,"side":"left"}),
            true,
        ),
        (
            "unknown side",
            json!({"path":"src/retry.rs","startLine":42,"side":"middle"}),
            false,
        ),
        (
            "canonicalizable",
            json!({"path":"src/./retry.rs","startLine":42}),
            true,
        ),
        (
            "escaping path",
            json!({"path":"../retry.rs","startLine":42}),
            false,
        ),
        (
            "backslash path",
            json!({"path":"src\\retry.rs","startLine":42}),
            false,
        ),
    ] {
        let mut finding = baseline.clone();
        finding["anchor"] = anchor;
        cases.push((name, finding, valid));
    }
    for (name, finding, valid) in cases {
        fs::write(&content, serde_json::to_vec(&finding).unwrap()).unwrap();
        let result = add_reviewer(&artifact, &content, "reviewer", &[], &clock);
        assert_eq!(result.is_ok(), valid, "Rust case {name}: {result:?}");
    }

    let mut finding = baseline;
    finding["impactedLocations"] = json!([
        {"path":"src/other.rs"},
        {"path":"src/retry.rs","startLine":8,"endLine":10,"side":"left"}
    ]);
    fs::write(&content, serde_json::to_vec(&finding).unwrap()).unwrap();
    add_reviewer(&artifact, &content, "reviewer", &[], &clock).unwrap();
    let mut stored = findings::read_artifact(&artifact, &clock).unwrap();
    stored["findings"][0]["anchor"]["kind"] = json!("location");
    fs::write(&artifact, serde_json::to_vec(&stored).unwrap()).unwrap();
    assert!(findings::read_artifact(&artifact, &clock).is_err());
    let report = findings::validate_artifacts(&artifact, &[], &clock).unwrap();
    assert_eq!(report["isValid"], false);
}

/// UTF-8 BOMs are accepted at each file boundary without relaxing JSON checks.
#[test]
fn bom_prefixed_finding_artifact_and_plan_inputs_interoperate() {
    let directory = TestDirectory::new("bom-inputs");
    let clock = SystemClock::default();
    let artifact = directory.path("reviewer.json");
    let content = directory.path("finding.json");
    let plan = directory.path("updates.json");
    let draft = directory.path("draft.json");
    let bom = |text: &[u8]| [b"\xef\xbb\xbf".as_slice(), text].concat();
    let finding = br#"{"title":"Problem","description":"What fails","reasoning":"Why","consequence":"Impact","recommendedAction":"Fix","anchor":{"path":"src/lib.rs"}}"#;
    fs::write(&content, bom(finding)).unwrap();
    findings::initialize(&artifact, "g1", "correctness", false, &clock).unwrap();
    add_reviewer(&artifact, &content, "reviewer", &[], &clock).unwrap();
    fs::write(&artifact, bom(&fs::read(&artifact).unwrap())).unwrap();
    assert_eq!(
        findings::read_artifact(&artifact, &clock).unwrap()["findings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    add_reviewer(&artifact, &content, "reviewer", &[], &clock).unwrap();

    fs::write(&plan, bom(br#"{"schemaVersion":1,"updates":[]}"#)).unwrap();
    fs::write(
        &draft,
        bom(br#"{"findingId":"g1-1","findingPath":"finding.json"}"#),
    )
    .unwrap();
    assert!(workflow_plan::read(workflow_plan::PlanKind::Updates, &plan, &clock).is_ok());
    workflow_plan::append(
        workflow_plan::PlanKind::Updates,
        &plan,
        &draft,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(
        workflow_plan::read(workflow_plan::PlanKind::Updates, &plan, &clock)
            .unwrap()
            .items()
            .len(),
        1
    );

    fs::write(
        &draft,
        bom(br#"{"findingId":"g1-1","FindingId":"g1-2","findingPath":"finding.json"}"#),
    )
    .unwrap();
    assert!(
        workflow_plan::append(
            workflow_plan::PlanKind::Updates,
            &plan,
            &draft,
            None,
            &clock
        )
        .is_err()
    );
    fs::write(
        &plan,
        bom(br#"{"schemaVersion":1,"updates":[],"updates":[]}"#),
    )
    .unwrap();
    assert!(workflow_plan::read(workflow_plan::PlanKind::Updates, &plan, &clock).is_err());
    fs::write(&content, bom(br#"{"title":"Problem","title":"Other"}"#)).unwrap();
    assert!(add_reviewer(&artifact, &content, "reviewer", &[], &clock).is_err());
}

/// Windows does not hide dot-prefixed staging names, unlike Unix providers.
#[cfg(windows)]
#[test]
fn validation_excludes_only_recognized_staging_files() {
    let directory = TestDirectory::new("powershell-staging");
    let clock = SystemClock::default();
    let staging = ".reviewer.json.0123456789abcdef0123456789abcdef.tmp";
    fs::write(directory.path(staging), b"partial").unwrap();
    let native_staging = ".ss-ai-transaction-aB1234567890abcdefgh1234.tmp";
    fs::write(directory.path(native_staging), b"partial").unwrap();
    fs::write(directory.path("reviewer.JSON.LOCK"), b"lock").unwrap();
    let report = findings::validate_artifacts(directory.0.path(), &[], &clock).unwrap();
    assert!(report["errors"].as_array().unwrap().is_empty(), "{report}");
    let foreign = ".reviewer.json.0123456789abcdef0123456789abcdeg.tmp";
    fs::write(directory.path(foreign), b"foreign").unwrap();
    let generic_temporary = ".tmp123456";
    fs::write(directory.path(generic_temporary), b"foreign").unwrap();
    let malformed_native = ".ss-ai-transaction-aB1234567890abcdefgh123.tmp";
    fs::write(directory.path(malformed_native), b"foreign").unwrap();
    let stage_directory = ".other.json.0123456789abcdef0123456789abcdef.tmp";
    #[expect(clippy::create_dir, reason = "The entry must not already exist")]
    fs::create_dir(directory.path(stage_directory)).unwrap();
    #[expect(clippy::create_dir, reason = "The entry must not already exist")]
    fs::create_dir(directory.path("foreign.json.lock")).unwrap();
    let report = findings::validate_artifacts(directory.0.path(), &[], &clock).unwrap();
    assert_eq!(report["isValid"], false);
    assert_eq!(report["errors"].as_array().unwrap().len(), 5);

    let hidden_foreign = directory.path("foreign-visible-name.txt");
    fs::write(&hidden_foreign, b"hidden provider entry").unwrap();
    set_hidden(&hidden_foreign);
    let hidden_report = findings::validate_artifacts(directory.0.path(), &[], &clock).unwrap();
    assert_eq!(hidden_report, report);
}

/// Damaged reviewer evidence remains visible in validation reports.
#[test]
fn standalone_validation_reports_all_damaged_reviewer_evidence() {
    let directory = TestDirectory::new("validation-corpus");
    let clock = SystemClock::default();
    let artifact = directory.path("g1.json");
    let content = directory.path("finding.json");
    fs::write(&content, r#"{"title":"The retry loop never terminates","description":"The loop condition is never updated.","reasoning":"Why","consequence":"Impact","recommendedAction":"Fix","anchor":{"path":"src/retry.rs","startLine":42}}"#).unwrap();
    findings::initialize(&artifact, "g1", "correctness", false, &clock).unwrap();
    add_reviewer(&artifact, &content, "reviewer", &[], &clock).unwrap();
    let mut damaged = findings::read_artifact(&artifact, &clock).unwrap();
    damaged["status"] = json!("partial");
    damaged["findings"][0]
        .as_object_mut()
        .unwrap()
        .remove("title");
    damaged["findings"][0]["severity"] = json!("high");
    fs::write(&artifact, serde_json::to_vec(&damaged).unwrap()).unwrap();

    let native = findings::validate_artifacts(&artifact, &["g1".into()], &clock).unwrap();
    assert_eq!(native["isValid"], false);
    assert_eq!(native["findingCount"], 1);
    assert_eq!(native["incompleteReviewers"], json!([]));
    assert_eq!(native["missingReviewers"], json!([]));
    assert_eq!(native["unexpectedReviewers"], json!([]));
    assert_eq!(native["artifacts"][0]["reviewerId"], "g1");
    assert!(native["artifacts"][0]["status"].is_null());
    assert_eq!(native["artifacts"][0]["findingCount"], 1);

    assert!(native["errors"].as_array().unwrap().len() > 1);
}

#[test]
fn errors_identify_duplicate_and_invalid_finding_inputs() {
    let directory = TestDirectory::new("diagnostics");
    let clock = SystemClock::default();
    let artifact = directory.path("reviewer.json");
    let content = directory.path("invalid.json");
    findings::initialize(&artifact, "reviewer", "correctness", false, &clock).unwrap();
    let duplicate =
        findings::initialize(&artifact, "reviewer", "correctness", false, &clock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&duplicate),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    fs::write(&content, r#"{"priority":"high"}"#).unwrap();
    let invalid = add_reviewer(&artifact, &content, "reviewer", &[], &clock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&invalid),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    fs::write(&content, "{").unwrap();
    let malformed =
        findings::update(&artifact, &[("missing".into(), content)], &clock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&malformed),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

/// Supplies a fixed removal moment without using wall-clock time.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        "2024-05-06T07:08:09Z".parse().unwrap()
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::Contention,
            "Unexpected lock contention",
        ))
    }
}

#[test]
fn foreign_entry_report_quotes_its_basename() {
    let directory = TestDirectory::new("foreign-entry");
    #[expect(clippy::create_dir, reason = "The entry must not already exist")]
    fs::create_dir(directory.path("staging")).unwrap();
    let _report =
        findings::validate_artifacts(directory.0.path(), &[], &SystemClock::default()).unwrap();
}
