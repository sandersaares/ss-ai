//! Preserves assessment-batch and path-scope contracts during native migration.
//!
//! Batch tests assert published records and failure preservation. Shared-file
//! tests cover the underlying replacement operation; internal call counts are
//! not part of the batch contract.
#![allow(
    clippy::indexing_slicing,
    clippy::assertions_on_result_states,
    reason = "The fixtures use fixed record shapes and assert operation failures"
)]

use std::cell::Cell;
use std::fs;
use std::num::NonZeroUsize;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_review_workflow::{findings, focus_area_map, review_test_support, review_work};
use ss_ai_runtime::{Clock, FileTransaction, classification, fail};
use tempfile::{Builder, TempDir};

/// Supplies a reproducible removal timestamp and refuses unexpected contention.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        "2024-05-06T07:08:09Z".parse().unwrap()
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::Contention,
            "Unexpected lock contention",
        ))
    }
}

/// Keeps mutable scenario state away from checkout activity.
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
            .prefix(&format!("ss-ai-migration-coverage-{name}-"))
            .tempdir()
            .unwrap();
        Self(directory.path().to_owned(), directory)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn put(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        path
    }
}

/// Groups a deleted path and a new path together, plus an independent group.
struct BatchFixture {
    workspace: Workspace,
    inventory: PathBuf,
    groups: PathBuf,
    queue: PathBuf,
    artifact: PathBuf,
    files: Value,
}

impl BatchFixture {
    fn new(name: &str) -> Self {
        let workspace = Workspace::new(name);
        let files = json!([
            {"path":workspace.path("old.rs"),"sizeBytes":1,"change":"deleted"},
            {"path":workspace.path("new.ps1"),"sizeBytes":1,"change":"new"},
            {"path":workspace.path("lib.rs"),"sizeBytes":1,"change":"modified"}
        ]);
        let groups = json!([
            {"groupId":"rename","files":[files[0],files[1]]},
            {"groupId":"other","files":[files[2]]}
        ]);
        let inventory = workspace.put("inventory.json", &files);
        let groups = workspace.put("groups.json", &groups);
        let queue = workspace.path("queue.json");
        let artifact = workspace.path("artifact.json");
        let clock = FixedClock;
        findings::initialize(&artifact, "focus-001", "rules", false, &clock).unwrap();
        review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
        workspace.put(
            "manifest.json",
            &json!({
                "reviewers": [{
                    "reviewerId": "focus-001",
                    "fileGroupQueuePath": queue,
                    "artifactPath": artifact
                }]
            }),
        );
        Self {
            workspace,
            inventory,
            groups,
            queue,
            artifact,
            files,
        }
    }

    fn review_assignment(&self, diagnostics: &Path) -> PathBuf {
        Self::assignment(
            diagnostics,
            &json!({
                "schemaVersion": 3,
                "phase": "review",
                "resume": false,
                "sourceRoot": self.workspace.0,
                "sourceGeneration": 1,
                "pinnedCommit": null,
                "diagnosticsPath": diagnostics,
                "contextPath": null,
                "reviewerId": "focus-001",
                "manifestPath": self.workspace.path("manifest.json"),
                "progressPath": self.workspace.path("progress.md"),
                "documents": []
            }),
        )
    }

    fn writeup_assignment(&self, diagnostics: &Path, writeup_id: &str) -> PathBuf {
        Self::assignment(
            diagnostics,
            &json!({
                "schemaVersion": 3,
                "phase": "writeup",
                "resume": false,
                "sourceRoot": self.workspace.0,
                "sourceGeneration": 1,
                "pinnedCommit": null,
                "diagnosticsPath": diagnostics,
                "contextPath": null,
                "reviewerId": "focus-001",
                "writeupId": writeup_id,
                "stagingPath": self.workspace.path("finding.json"),
                "manifestPath": self.workspace.path("manifest.json"),
                "queuePath": self.queue,
                "documents": []
            }),
        )
    }

    fn assignment(diagnostics: &Path, assignment: &Value) -> PathBuf {
        let attempt = diagnostics.parent().unwrap();
        fs::write(
            attempt.join("assignment.json"),
            serde_json::to_vec(&assignment).unwrap(),
        )
        .unwrap();
        attempt.join("assignment.json")
    }

    fn batch(&self, group: &str, indices: &[usize]) -> Value {
        let assessments: Vec<_> = indices
            .iter()
            .map(|&index| {
                json!({"groupId":group,"path":self.files[index]["path"],
                    "disposition":"reviewed","scope":"","reason":""})
            })
            .collect();
        json!({"schemaVersion":3,"groupId":group,
            "assessments":assessments,"findingIds":[],"pendingFindings":[]})
    }

    fn complete(&self, batch: &Value) -> Result<Value, AppError> {
        review_work::complete_batch(
            &self.queue,
            &self.inventory,
            &self.groups,
            &self.artifact,
            batch,
            &FixedClock,
        )
    }

    fn complete_detection(&self) -> Result<Value, AppError> {
        review_work::complete_detection(
            &self.queue,
            &self.inventory,
            &self.groups,
            &self.artifact,
            &FixedClock,
        )
    }

    fn finish_detection(&self) {
        loop {
            let claim = review_work::next(&self.queue, &FixedClock).unwrap();
            if claim["exhausted"] == true {
                self.complete_detection().unwrap();
                return;
            }
            let group = claim["item"].clone();
            let group_id = group["groupId"].as_str().unwrap();
            let assessments: Vec<Value> = group["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|file| {
                    json!({
                        "groupId":group_id,
                        "path":file["path"],
                        "disposition":"reviewed",
                        "scope":"",
                        "reason":""
                    })
                })
                .collect();
            let batch = json!({
                "schemaVersion":3,
                "groupId":group_id,
                "assessments":assessments,
                "findingIds":[],
                "pendingFindings":[]
            });
            let completed = review_work::complete_batch_with_options(
                &self.queue,
                &self.inventory,
                &self.groups,
                &self.artifact,
                &batch,
                true,
                true,
                &FixedClock,
            )
            .unwrap();
            if completed["next"]["exhausted"] == true {
                return;
            }
        }
    }

    fn journal(&self) -> Value {
        serde_json::from_slice(&fs::read(&self.queue).unwrap()).unwrap()
    }

    fn insert_raw_finding(&self, content: &Value) -> String {
        let mut artifact: Value =
            serde_json::from_slice(&fs::read(&self.artifact).unwrap()).unwrap();
        let id = format!(
            "focus-001-{}",
            artifact["findings"]
                .as_array()
                .unwrap()
                .len()
                .saturating_add(
                    artifact
                        .get("removed")
                        .and_then(Value::as_array)
                        .map(Vec::len)
                        .unwrap_or_default()
                )
                .saturating_add(1)
        );
        let mut finding = content.clone();
        let record = finding
            .as_object_mut()
            .expect("finding fixtures are JSON objects");
        record.insert("schemaVersion".to_owned(), json!(1));
        record.insert("id".to_owned(), json!(id));
        record.insert("sourceFindingIds".to_owned(), json!([]));
        record.insert("origin".to_owned(), json!("reviewer"));
        artifact["findings"].as_array_mut().unwrap().push(finding);
        fs::write(&self.artifact, serde_json::to_vec(&artifact).unwrap()).unwrap();
        id
    }
}

/// Coordinates one observed lock collision for a concurrent materialization.
struct OverlapClock<'a> {
    events: &'a Sender<WaitEvent>,
    worker: usize,
    release_rx: Receiver<()>,
    waited: Cell<bool>,
}

impl Clock for OverlapClock<'_> {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        if self.waited.replace(true) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Contention,
                "Unexpected repeated lock contention",
            ));
        }
        self.events
            .send(WaitEvent::Contended(self.worker))
            .map_err(|error| fail(ss_ai_runtime::ErrorKind::Io, error.to_string()))?;
        self.release_rx
            .recv()
            .map_err(|error| fail(ss_ai_runtime::ErrorKind::Io, error.to_string()))?;
        Ok(())
    }
}

/// Reports the first terminal or contended state reached by one worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WaitEvent {
    Contended(usize),
    Exited(usize),
}

/// Reports worker termination even when the operation returns early or panics.
struct WorkerExitGuard<'a> {
    events: &'a Sender<WaitEvent>,
    worker: usize,
}

impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        let _send_result = self.events.send(WaitEvent::Exited(self.worker));
    }
}

/// Runs paired materializations while an external transaction blocks both workers.
fn concurrent_writeups(fixture: &BatchFixture, requests: &[(&str, &Path)]) -> Vec<String> {
    let (event_sender, event_receiver) = mpsc::channel();
    std::thread::scope(|scope| {
        // Closure-local cleanup releases blocked workers before the scope joins them.
        let held = FileTransaction::open(&fixture.artifact, &FixedClock).unwrap();
        let (release_senders, release_receivers): (Vec<_>, Vec<_>) =
            std::iter::repeat_with(mpsc::channel)
                .take(requests.len())
                .unzip();
        let workers: Vec<_> = requests
            .iter()
            .zip(release_receivers)
            .enumerate()
            .map(|(worker, ((writeup_id, finding), release_rx))| {
                scope.spawn({
                    let event_sender = event_sender.clone();
                    move || {
                        let _exit_guard = WorkerExitGuard {
                            events: &event_sender,
                            worker,
                        };
                        findings::add_writeup(
                            &fixture.artifact,
                            &fixture.queue,
                            writeup_id,
                            finding,
                            None,
                            "reviewer",
                            &[],
                            &OverlapClock {
                                events: &event_sender,
                                worker,
                                release_rx,
                                waited: Cell::new(false),
                            },
                        )
                        .unwrap()
                    }
                })
            })
            .collect();

        let mut observed = vec![false; requests.len()];
        let mut events = Vec::with_capacity(requests.len());
        while observed.iter().any(|seen| !seen) {
            let event = event_receiver.recv().unwrap();
            let worker = match event {
                WaitEvent::Contended(worker) | WaitEvent::Exited(worker) => worker,
            };
            if !observed[worker] {
                observed[worker] = true;
                events.push(event);
            }
        }
        drop(held);
        assert!(
            events
                .iter()
                .all(|event| matches!(event, WaitEvent::Contended(_)))
        );
        // Each writeup first opens the artifact transaction and then the journal.
        // Completing one retry before releasing another prevents the two workers
        // from colliding again while the preceding writer retains either lock.
        for (worker, release_tx) in release_senders.iter().enumerate() {
            release_tx.send(()).unwrap();
            match event_receiver.recv().unwrap() {
                WaitEvent::Exited(completed) => assert_eq!(completed, worker),
                WaitEvent::Contended(contended) => {
                    panic!("Worker {contended} reported unexpected repeated contention")
                }
            }
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect()
    })
}

#[test]
fn assessment_shape_is_checked_at_draft_batch_and_journal_boundaries() {
    let fixture = BatchFixture::new("assessment-boundaries");
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    let initial = fs::read(&fixture.queue).unwrap();
    let original: Value = serde_json::from_slice(&initial).unwrap();
    let good = fixture.batch("rename", &[0])["assessments"][0].clone();
    let invalid = [
        (json!(null), "assessment object"),
        (
            json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":"reviewed","scope":"","reason":"","extra":true}),
            "extra",
        ),
        (
            json!({"path":fixture.files[0]["path"],"disposition":"reviewed","scope":"","reason":""}),
            "groupId",
        ),
        (
            json!({"groupId":"bad id","path":fixture.files[0]["path"],"disposition":"reviewed","scope":"","reason":""}),
            "group identifier",
        ),
        (
            json!({"groupId":"réname","path":fixture.files[0]["path"],"disposition":"reviewed","scope":"","reason":""}),
            "group identifier",
        ),
        (
            json!({"groupId":"rename","path":"relative","disposition":"reviewed","scope":"","reason":""}),
            "absolute path",
        ),
        (
            json!({"groupId":"rename","path":null,"disposition":"reviewed","scope":"","reason":""}),
            "path",
        ),
        (
            json!({"groupId":"rename","path":"  ","disposition":"reviewed","scope":"","reason":""}),
            "non-empty string 'path'",
        ),
        (
            json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":" ","scope":"","reason":""}),
            "non-empty string 'disposition'",
        ),
        (
            json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":"reviewed","scope":null,"reason":""}),
            "scope",
        ),
        (
            json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":"reviewed","scope":"","reason":null}),
            "reason",
        ),
        (
            json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":"other","scope":"","reason":""}),
            "disposition",
        ),
        (
            json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":"excluded","scope":" ","reason":"reason"}),
            "scope and reason",
        ),
        (
            json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":"excluded","scope":"scope","reason":" "}),
            "scope and reason",
        ),
    ];

    for (assessment, _detail) in invalid {
        let error = review_work::set_assessment(
            &fixture.queue,
            &fixture.inventory,
            &fixture.groups,
            &assessment,
            &FixedClock,
        )
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        assert_eq!(fs::read(&fixture.queue).unwrap(), initial);

        let mut batch = fixture.batch("rename", &[0, 1]);
        batch["assessments"][0] = assessment.clone();
        let error = fixture.complete(&batch).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        assert_eq!(fs::read(&fixture.queue).unwrap(), initial);

        let mut journal = original.clone();
        journal["assessments"] = json!([assessment]);
        let bytes = serde_json::to_vec(&journal).unwrap();
        fs::write(&fixture.queue, &bytes).unwrap();
        let error = review_work::next(&fixture.queue, &FixedClock).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        assert_eq!(fs::read(&fixture.queue).unwrap(), bytes);
        fs::write(&fixture.queue, &initial).unwrap();
    }

    // Reviewed records may have blank evidence, while exclusions require both fields.
    for assessment in [
        good.clone(),
        json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":"excluded","scope":"scope","reason":"reason"}),
    ] {
        let mut journal = original.clone();
        journal["assessments"] = json!([assessment.clone()]);
        fs::write(&fixture.queue, serde_json::to_vec(&journal).unwrap()).unwrap();
        review_work::next(&fixture.queue, &FixedClock).unwrap();
        fs::write(&fixture.queue, &initial).unwrap();
        review_work::set_assessment(
            &fixture.queue,
            &fixture.inventory,
            &fixture.groups,
            &assessment,
            &FixedClock,
        )
        .unwrap();
        fs::write(&fixture.queue, &initial).unwrap();
    }

    // The journal schema accepts the identifier vocabulary and preserves absolute
    // path spelling without requiring that the path exist.
    for assessment in [
        json!({"groupId":"0_-Z","path":fixture.workspace.path("folder").join("..").join("é script.rs"),"disposition":"reviewed","scope":" ","reason":" "}),
        json!({"groupId":"_","path":fixture.files[0]["path"],"disposition":"excluded","scope":" scope ","reason":" reason "}),
    ] {
        let mut journal = original.clone();
        journal["assessments"] = json!([assessment]);
        fs::write(&fixture.queue, serde_json::to_vec(&journal).unwrap()).unwrap();
        review_work::next(&fixture.queue, &FixedClock).unwrap();
    }

    let mut journal = original;
    journal["assessments"] = json!([good, good]);
    fs::write(&fixture.queue, serde_json::to_vec(&journal).unwrap()).unwrap();
    let error = review_work::next(&fixture.queue, &FixedClock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn malformed_journal_reports_earliest_assessment_field() {
    let fixture = BatchFixture::new("assessment-error-order");
    let mut journal = fixture.journal();
    // Each record has multiple faults so the diagnostic identifies the first
    // actionable field in the persisted assessment schema.
    for (record, _detail) in [
        (
            json!({"groupId":"bad id","path":"relative","disposition":null,"scope":null}),
            "group identifier",
        ),
        (
            json!({"groupId":"rename","path":"relative","disposition":null,"scope":null}),
            "absolute path",
        ),
        (
            json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":null,"scope":null}),
            "non-empty string 'disposition'",
        ),
        (
            json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":"other","scope":null,"reason":null}),
            "assessment scope",
        ),
        (
            json!({"groupId":"rename","path":fixture.files[0]["path"],"disposition":"other","scope":"","reason":null}),
            "assessment reason",
        ),
    ] {
        journal["assessments"] = json!([record]);
        let bytes = serde_json::to_vec(&journal).unwrap();
        fs::write(&fixture.queue, &bytes).unwrap();
        let error = review_work::next(&fixture.queue, &FixedClock).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );

        assert_eq!(fs::read(&fixture.queue).unwrap(), bytes);
    }
}

#[test]
fn batch_completion_publishes_all_assessments_and_receipt_without_touching_findings() {
    let fixture = BatchFixture::new("batch-publication");
    let clock = FixedClock;
    review_work::next(&fixture.queue, &clock).unwrap();
    let batch = fixture.batch("rename", &[0, 1]);
    let artifact = fs::read(&fixture.artifact).unwrap();
    let result = fixture.complete(&batch).unwrap();
    assert_eq!(result["groupId"], "rename");
    assert_eq!(result["alreadyComplete"], false);
    assert_eq!(result["assessmentCount"], 2);
    let journal = fixture.journal();
    assert_eq!(journal["completedGroupIds"], json!(["rename"]));
    assert_eq!(journal["inProgress"], Value::Null);
    assert_eq!(journal["assessments"], batch["assessments"]);
    assert_eq!(journal["batchReceipts"].as_array().unwrap().len(), 1);
    assert_eq!(journal["batchReceipts"][0]["groupId"], "rename");
    assert_eq!(journal["batchReceipts"][0]["findingIds"], json!([]));
    assert_eq!(
        journal["batchReceipts"][0]["artifactPath"],
        fixture.artifact.to_str().unwrap()
    );
    assert_eq!(fs::read(&fixture.artifact).unwrap(), artifact);
}

#[test]
fn batched_completion_claims_live_work_and_replays_transitions() {
    let fixture = BatchFixture::new("claim-next");
    let first = fixture.batch("rename", &[0, 1]);
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    let initial = fixture.complete(&first).unwrap();
    assert_eq!(initial["alreadyComplete"], false);
    assert!(initial.get("next").is_none());

    let claimed = review_work::complete_batch_with_options(
        &fixture.queue,
        &fixture.inventory,
        &fixture.groups,
        &fixture.artifact,
        &first,
        true,
        false,
        &FixedClock,
    )
    .unwrap();
    assert_eq!(claimed["alreadyComplete"], true);
    assert_eq!(claimed["next"]["item"]["groupId"], "other");
    let queue_after_claim = fs::read(&fixture.queue).unwrap();
    let replayed = review_work::complete_batch_with_options(
        &fixture.queue,
        &fixture.inventory,
        &fixture.groups,
        &fixture.artifact,
        &first,
        true,
        false,
        &FixedClock,
    )
    .unwrap();
    assert_eq!(replayed["next"]["item"], claimed["next"]["item"]);
    assert_eq!(fs::read(&fixture.queue).unwrap(), queue_after_claim);

    let second = fixture.batch("other", &[2]);
    let sealed = review_work::complete_batch_with_options(
        &fixture.queue,
        &fixture.inventory,
        &fixture.groups,
        &fixture.artifact,
        &second,
        true,
        true,
        &FixedClock,
    )
    .unwrap();
    assert_eq!(sealed["next"]["exhausted"], true);
    assert_eq!(sealed["detectionCompleted"], true);
    let sealed_artifact = fs::read(&fixture.artifact).unwrap();
    let replayed = review_work::complete_batch_with_options(
        &fixture.queue,
        &fixture.inventory,
        &fixture.groups,
        &fixture.artifact,
        &second,
        true,
        true,
        &FixedClock,
    )
    .unwrap();
    assert_eq!(replayed["detectionCompleted"], true);
    assert_eq!(fs::read(&fixture.artifact).unwrap(), sealed_artifact);

    let fixture = BatchFixture::new("claim-next-prose");
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    let mut finding_batch = fixture.batch("rename", &[0, 1]);
    finding_batch["pendingFindings"] = json!([{"assessment":"Original evidence"}]);
    fixture.complete(&finding_batch).unwrap();
    finding_batch["pendingFindings"][0]["assessment"] = json!("Conflicting evidence");
    assert!(
        review_work::complete_batch_with_options(
            &fixture.queue,
            &fixture.inventory,
            &fixture.groups,
            &fixture.artifact,
            &finding_batch,
            true,
            false,
            &FixedClock,
        )
        .is_err()
    );
}

#[test]
fn terminal_batch_records_completion_and_reports_malformed_telemetry() {
    for malformed in [false, true] {
        let fixture = BatchFixture::new(if malformed {
            "terminal-batch-malformed"
        } else {
            "terminal-batch-valid"
        });
        review_work::next(&fixture.queue, &FixedClock).unwrap();
        let first = fixture.batch("rename", &[0, 1]);
        fixture.complete(&first).unwrap();
        review_work::next(&fixture.queue, &FixedClock).unwrap();
        let second = fixture.batch("other", &[2]);
        let batch_path = fixture.workspace.put("batch.json", &second);
        let attempt = fixture.workspace.path("attempt");
        fs::create_dir_all(&attempt).unwrap();
        let diagnostics = attempt.join("input-diagnostics.json");
        fixture.review_assignment(&diagnostics);
        if malformed {
            fs::write(&diagnostics, b"{").unwrap();
        }

        let result = review_work::complete_batch_from_file_with_options_and_diagnostics(
            &fixture.queue,
            &fixture.inventory,
            &fixture.groups,
            &fixture.artifact,
            &batch_path,
            true,
            true,
            Some(&diagnostics),
            &FixedClock,
        )
        .unwrap();
        assert_eq!(result["detectionCompleted"], true);
        if malformed {
            assert!(result.get("diagnosticsError").is_some());
        } else {
            let record: Value = serde_json::from_slice(&fs::read(&diagnostics).unwrap()).unwrap();
            assert!(record["completedAtUtc"].as_str().is_some());
        }
    }
}

#[test]
fn malformed_attempt_diagnostics_do_not_fail_committed_detection_completion() {
    let fixture = BatchFixture::new("detection-malformed-diagnostics");
    fixture.finish_detection();
    let journal = fixture.journal();
    let mut reopened = journal;
    reopened["detectionStatus"] = json!("open");
    fs::write(&fixture.queue, serde_json::to_vec(&reopened).unwrap()).unwrap();
    let attempt = fixture.workspace.path("attempt");
    fs::create_dir_all(&attempt).unwrap();
    let diagnostics = attempt.join("input-diagnostics.json");
    fixture.review_assignment(&diagnostics);
    fs::write(&diagnostics, b"{").unwrap();

    let completed = review_work::complete_detection_with_diagnostics(
        &fixture.queue,
        &fixture.inventory,
        &fixture.groups,
        &fixture.artifact,
        &diagnostics,
        &FixedClock,
    )
    .unwrap();
    assert!(completed.get("diagnosticsError").is_some());
    assert_eq!(fixture.journal()["detectionStatus"], "complete");
}

#[test]
fn writeup_materialization_recovers_artifact_first_crashes_and_rejects_conflicts() {
    let fixture = BatchFixture::new("writeup-crash");
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    let mut batch = fixture.batch("rename", &[0, 1]);
    batch["pendingFindings"] =
        json!([{"assessment":"First finding"}, {"assessment":"Second finding"}]);
    let committed = fixture.complete(&batch).unwrap();
    assert_eq!(
        committed["writeupIds"],
        json!(["focus-001-W1", "focus-001-W2"])
    );
    fixture.finish_detection();
    let attempt = fixture.workspace.path("attempt");
    fs::create_dir_all(&attempt).unwrap();
    let diagnostics = attempt.join("input-diagnostics.json");
    fixture.review_assignment(&diagnostics);
    let completed = review_work::complete_detection_with_diagnostics(
        &fixture.queue,
        &fixture.inventory,
        &fixture.groups,
        &fixture.artifact,
        &diagnostics,
        &FixedClock,
    )
    .unwrap();
    assert!(completed.get("diagnosticsError").is_none());
    assert!(
        serde_json::from_slice::<Value>(&fs::read(&diagnostics).unwrap()).unwrap()
            ["completedAtUtc"]
            .as_str()
            .is_some()
    );
    fs::remove_file(&diagnostics).unwrap();
    fixture.writeup_assignment(&diagnostics, "focus-001-W1");
    let finding = fixture.workspace.path("finding.json");
    fs::write(
        &finding,
        serde_json::to_vec(&json!({
            "title":"Problem","description":"Description","reasoning":"Evidence",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"old.rs"}
        }))
        .unwrap(),
    )
    .unwrap();
    let (first_id, diagnostics_error) = findings::add_writeup_with_diagnostics(
        &fixture.artifact,
        &fixture.queue,
        "focus-001-W1",
        &finding,
        None,
        "reviewer",
        &[],
        &diagnostics,
        &FixedClock,
    )
    .unwrap();
    assert!(diagnostics_error.is_none());
    assert!(
        serde_json::from_slice::<Value>(&fs::read(&diagnostics).unwrap()).unwrap()
            ["completedAtUtc"]
            .as_str()
            .is_some()
    );
    let mut interrupted = fixture.journal();
    interrupted["pendingWriteups"][0]["status"] = json!("pending");
    interrupted["pendingWriteups"][0]["findingId"] = Value::Null;
    fs::write(&fixture.queue, serde_json::to_vec(&interrupted).unwrap()).unwrap();
    fs::write(&diagnostics, b"{").unwrap();
    fixture.writeup_assignment(&diagnostics, "focus-001-W2");
    let second_writeup = findings::add_writeup_with_diagnostics(
        &fixture.artifact,
        &fixture.queue,
        "focus-001-W2",
        &finding,
        None,
        "reviewer",
        &[],
        &diagnostics,
        &FixedClock,
    )
    .unwrap();
    let (second_id, diagnostics_error) = second_writeup;
    assert!(diagnostics_error.is_some());
    assert_ne!(first_id, second_id);
    assert_eq!(
        findings::add_writeup(
            &fixture.artifact,
            &fixture.queue,
            "focus-001-W1",
            &finding,
            None,
            "reviewer",
            &[],
            &FixedClock,
        )
        .unwrap(),
        first_id
    );
    let conflicting = fixture.workspace.path("conflict.json");
    let mut changed = serde_json::from_slice::<Value>(&fs::read(&finding).unwrap()).unwrap();
    changed["title"] = json!("A conflicting writeup");
    fs::write(&conflicting, serde_json::to_vec(&changed).unwrap()).unwrap();
    assert!(
        findings::add_writeup(
            &fixture.artifact,
            &fixture.queue,
            "focus-001-W1",
            &conflicting,
            None,
            "reviewer",
            &[],
            &FixedClock,
        )
        .is_err()
    );

    assert_eq!(
        findings::add_writeup(
            &fixture.artifact,
            &fixture.queue,
            "focus-001-W1",
            &finding,
            None,
            "reviewer",
            &[],
            &FixedClock,
        )
        .unwrap(),
        first_id
    );
}

#[test]
fn writeup_diagnostics_beside_draft_are_rejected_before_materialization() {
    let fixture = BatchFixture::new("writeup-invalid-diagnostics-path");
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    let mut batch = fixture.batch("rename", &[0, 1]);
    batch["pendingFindings"] = json!([{"assessment":"Finding"}]);
    fixture.complete(&batch).unwrap();
    fixture.finish_detection();
    let finding = fixture.workspace.path("finding.json");
    fs::write(
        &finding,
        serde_json::to_vec(&json!({
            "title":"Problem","description":"Description","reasoning":"Evidence",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"old.rs"}
        }))
        .unwrap(),
    )
    .unwrap();
    let diagnostics = fixture.workspace.path("input-diagnostics.json");

    assert!(
        findings::add_writeup_with_diagnostics(
            &fixture.artifact,
            &fixture.queue,
            "focus-001-W1",
            &finding,
            None,
            "reviewer",
            &[],
            &diagnostics,
            &FixedClock,
        )
        .is_err()
    );
    assert_eq!(fixture.journal()["pendingWriteups"][0]["status"], "pending");
}

#[test]
fn concurrent_distinct_writeups_preserve_both_materializations() {
    let fixture = BatchFixture::new("concurrent-distinct-writeups");
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    let mut batch = fixture.batch("rename", &[0, 1]);
    batch["pendingFindings"] =
        json!([{"assessment":"First finding"}, {"assessment":"Second finding"}]);
    fixture.complete(&batch).unwrap();
    fixture.finish_detection();
    let finding = fixture.workspace.put(
        "finding.json",
        &json!({
            "title":"Problem","description":"Description","reasoning":"Evidence",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"old.rs"}
        }),
    );

    let finding_ids = concurrent_writeups(
        &fixture,
        &[("focus-001-W1", &finding), ("focus-001-W2", &finding)],
    );

    assert_ne!(finding_ids[0], finding_ids[1]);
    let artifact = findings::read_artifact(&fixture.artifact, &FixedClock).unwrap();
    assert_eq!(artifact["findings"].as_array().unwrap().len(), 2);
    assert_eq!(artifact["writeupReceipts"].as_array().unwrap().len(), 2);
    let journal = fixture.journal();
    for entry in journal["pendingWriteups"].as_array().unwrap() {
        assert_eq!(entry["status"], "materialized");
        assert!(finding_ids.contains(&entry["findingId"].as_str().unwrap().to_owned()));
        assert!(
            artifact["writeupReceipts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|receipt| {
                    receipt["writeupId"] == entry["writeupId"]
                        && receipt["findingId"] == entry["findingId"]
                })
        );
    }
    assert_eq!(
        findings::validate_artifacts(&fixture.artifact, &["focus-001".to_owned()], &FixedClock)
            .unwrap()["isValid"],
        true
    );
}

#[test]
fn concurrent_duplicate_writeup_retries_are_idempotent() {
    let fixture = BatchFixture::new("concurrent-duplicate-writeup");
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    let mut batch = fixture.batch("rename", &[0, 1]);
    batch["pendingFindings"] = json!([{"assessment":"One finding"}]);
    fixture.complete(&batch).unwrap();
    fixture.finish_detection();
    let finding = fixture.workspace.put(
        "finding.json",
        &json!({
            "title":"Problem","description":"Description","reasoning":"Evidence",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"old.rs"}
        }),
    );

    let finding_ids = concurrent_writeups(
        &fixture,
        &[("focus-001-W1", &finding), ("focus-001-W1", &finding)],
    );

    assert_eq!(finding_ids[0], finding_ids[1]);
    let artifact = findings::read_artifact(&fixture.artifact, &FixedClock).unwrap();
    assert_eq!(artifact["findings"].as_array().unwrap().len(), 1);
    assert_eq!(artifact["writeupReceipts"].as_array().unwrap().len(), 1);
    assert_eq!(artifact["writeupReceipts"][0]["findingId"], finding_ids[0]);
    let journal = fixture.journal();
    assert_eq!(journal["pendingWriteups"].as_array().unwrap().len(), 1);
    assert_eq!(journal["pendingWriteups"][0]["status"], "materialized");
    assert_eq!(journal["pendingWriteups"][0]["findingId"], finding_ids[0]);
    assert_eq!(
        findings::validate_artifacts(&fixture.artifact, &["focus-001".to_owned()], &FixedClock)
            .unwrap()["isValid"],
        true
    );
}

#[test]
fn writeup_replay_hashes_canonical_finding_keys() {
    let fixture = BatchFixture::new("canonical-replay");
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    let mut batch = fixture.batch("rename", &[0, 1]);
    batch["pendingFindings"] = json!([{"assessment":"Finding"}]);
    fixture.complete(&batch).unwrap();
    fixture.finish_detection();
    let finding = fixture.workspace.put(
        "finding.json",
        &json!({
            "title":"Problem",
            "description":"Description",
            "reasoning":"Evidence",
            "consequence":"Impact",
            "recommendedAction":"Fix",
            "anchor":{"kind":"line","path":"old.rs","startLine":7}
        }),
    );
    let finding_id = findings::add_writeup(
        &fixture.artifact,
        &fixture.queue,
        "focus-001-W1",
        &finding,
        None,
        "reviewer",
        &[],
        &FixedClock,
    )
    .unwrap();
    let reordered = fixture.workspace.path("reordered.json");
    fs::write(
        &reordered,
        br#"{"recommendedAction":"Fix","consequence":"Impact","reasoning":"Evidence","description":"Description","title":"Problem","anchor":{"startLine":7,"path":"old.rs","kind":"line"}}"#,
    )
    .unwrap();
    assert_eq!(
        findings::add_writeup(
            &fixture.artifact,
            &fixture.queue,
            "focus-001-W1",
            &reordered,
            None,
            "reviewer",
            &[],
            &FixedClock,
        )
        .unwrap(),
        finding_id
    );
}

#[test]
fn writeup_materialization_rejects_cross_reviewer_artifacts_without_changes() {
    let fixture = BatchFixture::new("cross-reviewer");
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    let mut batch = fixture.batch("rename", &[0, 1]);
    batch["pendingFindings"] = json!([{"assessment":"Finding"}]);
    fixture.complete(&batch).unwrap();
    fixture.finish_detection();
    let other = fixture.workspace.path("other-artifact.json");
    findings::initialize(&other, "focus-002", "rules", false, &FixedClock).unwrap();
    let finding = fixture.workspace.put(
        "finding.json",
        &json!({
            "title":"Problem","description":"Description","reasoning":"Evidence",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"old.rs"}
        }),
    );
    let artifact_before = fs::read(&other).unwrap();
    let journal_before = fs::read(&fixture.queue).unwrap();
    assert!(
        findings::add_writeup(
            &other,
            &fixture.queue,
            "focus-001-W1",
            &finding,
            None,
            "reviewer",
            &[],
            &FixedClock,
        )
        .is_err()
    );
    assert_eq!(fs::read(&other).unwrap(), artifact_before);
    assert_eq!(fs::read(&fixture.queue).unwrap(), journal_before);
}

#[test]
fn strict_writeup_gate_rejects_missing_duplicate_and_unmaterialized_entries() {
    for damage in ["missing", "duplicate", "pending"] {
        let fixture = BatchFixture::new(damage);
        review_work::next(&fixture.queue, &FixedClock).unwrap();
        let mut batch = fixture.batch("rename", &[0, 1]);
        batch["pendingFindings"] = json!([{"assessment":"First"}, {"assessment":"Second"}]);
        fixture.complete(&batch).unwrap();
        fixture.finish_detection();
        let finding = fixture.workspace.put(
            "finding.json",
            &json!({
                "title":"Problem","description":"Description","reasoning":"Evidence",
                "consequence":"Impact","recommendedAction":"Fix",
                "anchor":{"kind":"file","path":"old.rs"}
            }),
        );
        findings::add_writeup(
            &fixture.artifact,
            &fixture.queue,
            "focus-001-W1",
            &finding,
            None,
            "reviewer",
            &[],
            &FixedClock,
        )
        .unwrap();
        findings::add_writeup(
            &fixture.artifact,
            &fixture.queue,
            "focus-001-W2",
            &finding,
            None,
            "reviewer",
            &[],
            &FixedClock,
        )
        .unwrap();
        let mut journal = fixture.journal();
        match damage {
            "missing" => {
                journal["pendingWriteups"].as_array_mut().unwrap().pop();
            }
            "duplicate" => {
                journal["pendingWriteups"][1]["findingId"] =
                    journal["pendingWriteups"][0]["findingId"].clone();
            }
            "pending" => {
                journal["pendingWriteups"][1]["status"] = json!("pending");
                journal["pendingWriteups"][1]["findingId"] = Value::Null;
            }
            _ => unreachable!("fixed damage cases"),
        }
        fs::write(&fixture.queue, serde_json::to_vec(&journal).unwrap()).unwrap();
        if damage == "pending" {
            assert!(fixture.complete_detection().is_ok(), "{damage}");
        } else {
            assert!(fixture.complete_detection().is_err(), "{damage}");
        }
    }
}

#[test]
fn enqueue_writeup_preserves_detection_for_repair_and_clarification() {
    let fixture = BatchFixture::new("enqueue-repair");
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    fixture.complete(&fixture.batch("rename", &[0, 1])).unwrap();
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    review_work::complete_batch_with_options(
        &fixture.queue,
        &fixture.inventory,
        &fixture.groups,
        &fixture.artifact,
        &fixture.batch("other", &[2]),
        true,
        true,
        &FixedClock,
    )
    .unwrap();
    assert_eq!(fixture.journal()["detectionStatus"], "complete");
    let assessment = fixture.workspace.path("assessment.txt");
    fs::write(&assessment, "New evidence for the completed group").unwrap();
    let first = review_work::enqueue_writeup(
        &fixture.queue,
        &fixture.artifact,
        "rename",
        &assessment,
        None,
        &FixedClock,
    )
    .unwrap();
    assert_eq!(first["writeupId"], "focus-001-W1");
    assert_eq!(fixture.journal()["detectionStatus"], "complete");
    let repeated = review_work::enqueue_writeup(
        &fixture.queue,
        &fixture.artifact,
        "rename",
        &assessment,
        None,
        &FixedClock,
    )
    .unwrap();
    assert_eq!(repeated, first);
    fs::write(&assessment, "Clarified evidence for the completed group").unwrap();
    review_work::enqueue_writeup(
        &fixture.queue,
        &fixture.artifact,
        "rename",
        &assessment,
        Some("focus-001-W1"),
        &FixedClock,
    )
    .unwrap();
    fs::write(&assessment, "New evidence for the completed group").unwrap();
    let repeated_original = review_work::enqueue_writeup(
        &fixture.queue,
        &fixture.artifact,
        "rename",
        &assessment,
        None,
        &FixedClock,
    )
    .unwrap();
    assert_eq!(repeated_original, first);
    let finding = fixture.workspace.put(
        "finding.json",
        &json!({
            "title":"Problem","description":"Description","reasoning":"Evidence",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"old.rs"}
        }),
    );
    findings::add_writeup(
        &fixture.artifact,
        &fixture.queue,
        "focus-001-W1",
        &finding,
        None,
        "reviewer",
        &[],
        &FixedClock,
    )
    .unwrap();
    assert!(
        review_work::enqueue_writeup(
            &fixture.queue,
            &fixture.artifact,
            "rename",
            &assessment,
            Some("focus-001-W1"),
            &FixedClock,
        )
        .is_err()
    );
}

#[test]
fn clarification_recovers_an_artifact_first_writeup_receipt() {
    let fixture = BatchFixture::new("clarification-artifact-first");
    review_work::next(&fixture.queue, &FixedClock).unwrap();
    let mut batch = fixture.batch("rename", &[0, 1]);
    batch["pendingFindings"] = json!([{"assessment":"Original"}]);
    fixture.complete(&batch).unwrap();
    fixture.finish_detection();
    let finding = fixture.workspace.put(
        "finding.json",
        &json!({
            "title":"Problem","description":"Description","reasoning":"Evidence",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"old.rs"}
        }),
    );
    findings::add_writeup(
        &fixture.artifact,
        &fixture.queue,
        "focus-001-W1",
        &finding,
        None,
        "reviewer",
        &[],
        &FixedClock,
    )
    .unwrap();
    let mut interrupted = fixture.journal();
    interrupted["pendingWriteups"][0]["status"] = json!("pending");
    interrupted["pendingWriteups"][0]["findingId"] = Value::Null;
    fs::write(&fixture.queue, serde_json::to_vec(&interrupted).unwrap()).unwrap();
    let artifact_before = fs::read(&fixture.artifact).unwrap();
    let assessment = fixture.workspace.path("clarification.txt");
    fs::write(&assessment, "Clarified evidence").unwrap();
    let reconciled = review_work::enqueue_writeup(
        &fixture.queue,
        &fixture.artifact,
        "rename",
        &assessment,
        Some("focus-001-W1"),
        &FixedClock,
    )
    .unwrap();
    assert_eq!(reconciled["status"], "materialized");

    assert_eq!(fs::read(&fixture.artifact).unwrap(), artifact_before);
    let journal = fixture.journal();
    assert_eq!(journal["pendingWriteups"][0]["status"], "materialized");
    assert!(journal["pendingWriteups"][0]["findingId"].is_string());
}

#[test]
fn journal_validation_rejects_missing_batch_receipts_and_pending_finding_ids() {
    for damage in ["batchReceipts", "findingId"] {
        let fixture = BatchFixture::new(damage);
        review_work::next(&fixture.queue, &FixedClock).unwrap();
        let mut batch = fixture.batch("rename", &[0, 1]);
        batch["pendingFindings"] = json!([{"assessment":"Finding"}]);
        fixture.complete(&batch).unwrap();
        let mut journal = fixture.journal();
        if damage == "batchReceipts" {
            journal.as_object_mut().unwrap().remove("batchReceipts");
        } else {
            journal["pendingWriteups"][0]
                .as_object_mut()
                .unwrap()
                .remove("findingId");
        }
        fs::write(&fixture.queue, serde_json::to_vec(&journal).unwrap()).unwrap();
        let before = fs::read(&fixture.queue).unwrap();
        assert!(fixture.complete_detection().is_err());
        assert_eq!(fs::read(&fixture.queue).unwrap(), before);
    }
}

#[test]
fn recorded_assessments_reject_initial_replays_and_conflicting_repairs() {
    for changed in [false, true] {
        let fixture = BatchFixture::new(if changed { "changed" } else { "identical" });
        let clock = FixedClock;
        review_work::next(&fixture.queue, &clock).unwrap();
        let mut batch = fixture.batch("rename", &[0, 1]);
        review_work::set_assessment(
            &fixture.queue,
            &fixture.inventory,
            &fixture.groups,
            &batch["assessments"][0],
            &clock,
        )
        .unwrap();
        review_work::initialize_queue(
            &fixture.inventory,
            &fixture.groups,
            &fixture.queue,
            true,
            &clock,
        )
        .unwrap();
        if changed {
            batch["assessments"][0]["reason"] = json!("A different judgment");
        }
        let before = fs::read(&fixture.queue).unwrap();
        let artifact = fs::read(&fixture.artifact).unwrap();
        assert!(fixture.complete(&batch).is_err());
        assert_eq!(fs::read(&fixture.queue).unwrap(), before);
        assert_eq!(fs::read(&fixture.artifact).unwrap(), artifact);
        assert_eq!(
            review_work::next(&fixture.queue, &clock).unwrap()["item"]["groupId"],
            "rename"
        );
        batch["assessments"].as_array_mut().unwrap().remove(0);
        fixture.complete(&batch).unwrap();
        let mut repaired = fixture.batch("rename", &[0, 1]);
        repaired["assessments"][0]["reason"] = json!("Repaired judgment");
        review_work::set_assessment(
            &fixture.queue,
            &fixture.inventory,
            &fixture.groups,
            &repaired["assessments"][0],
            &clock,
        )
        .unwrap();
        let before = fs::read(&fixture.queue).unwrap();
        assert!(fixture.complete(&batch).is_err());
        assert_eq!(fs::read(&fixture.queue).unwrap(), before);
    }
}

#[test]
fn changed_inventory_and_groups_do_not_authorize_resume_or_completion() {
    let fixture = BatchFixture::new("changed-inputs");
    let clock = FixedClock;
    review_work::next(&fixture.queue, &clock).unwrap();
    let batch = fixture.batch("rename", &[0, 1]);
    let before = fs::read(&fixture.queue).unwrap();
    let mut files = fixture.files.clone();
    files[0]["sizeBytes"] = json!(2);
    fs::write(&fixture.inventory, serde_json::to_vec(&files).unwrap()).unwrap();
    fs::write(
        &fixture.groups,
        serde_json::to_vec(&json!([
            {"groupId":"rename","files":[files[0],files[1]]},
            {"groupId":"other","files":[files[2]]}
        ]))
        .unwrap(),
    )
    .unwrap();
    assert!(fixture.complete(&batch).is_err());
    assert!(
        review_work::initialize_queue(
            &fixture.inventory,
            &fixture.groups,
            &fixture.queue,
            true,
            &clock
        )
        .is_err()
    );
    assert_eq!(fs::read(&fixture.queue).unwrap(), before);
}

#[test]
fn worker_failure_requires_validated_resume_and_preserves_prior_work() {
    let fixture = BatchFixture::new("failure-authority");
    let clock = FixedClock;
    let claim = review_work::next(&fixture.queue, &clock).unwrap();
    let mut batch = fixture.batch("rename", &[0, 1]);
    review_work::set_assessment(
        &fixture.queue,
        &fixture.inventory,
        &fixture.groups,
        &batch["assessments"][0],
        &clock,
    )
    .unwrap();
    review_work::set_failure(&fixture.queue, "worker stopped", &clock).unwrap();
    let failed = fs::read(&fixture.queue).unwrap();
    review_work::set_failure(&fixture.queue, "worker stopped", &clock).unwrap();
    assert_eq!(fs::read(&fixture.queue).unwrap(), failed);
    assert!(review_work::next(&fixture.queue, &clock).is_err());
    assert!(fixture.complete(&batch).is_err());
    assert!(review_work::complete_group(&fixture.queue, "rename", &clock).is_err());
    assert!(fixture.complete_detection().is_err());
    assert_eq!(fs::read(&fixture.queue).unwrap(), failed);
    review_work::initialize_queue(
        &fixture.inventory,
        &fixture.groups,
        &fixture.queue,
        true,
        &clock,
    )
    .unwrap();
    assert_eq!(fixture.journal()["failure"], Value::Null);
    assert_eq!(
        fixture.journal()["assessments"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        review_work::next(&fixture.queue, &clock).unwrap()["item"],
        claim["item"]
    );
    batch["assessments"].as_array_mut().unwrap().remove(0);
    fixture.complete(&batch).unwrap();
}

#[test]
fn withdrawal_receipts_survive_before_and_after_completion() {
    for (name, before_batch, keep_active) in [
        ("withdraw-before", true, false),
        ("withdraw-after", false, false),
        ("withdraw-mixed", false, true),
    ] {
        let fixture = BatchFixture::new(name);
        let clock = FixedClock;
        let finding = fixture.workspace.put(
            "finding.json",
            &json!({
                "title":"Problem","description":"Description","reasoning":"Evidence",
                "consequence":"Impact","recommendedAction":"Fix",
                "anchor":{"kind":"file","path":"old.rs"}
            }),
        );
        let content: Value = serde_json::from_slice(&fs::read(&finding).unwrap()).unwrap();
        let id = fixture.insert_raw_finding(&content);
        let mut batch = fixture.batch("rename", &[0, 1]);
        batch["findingIds"] = json!([id]);
        if keep_active {
            let active = fixture.insert_raw_finding(&content);
            batch["findingIds"]
                .as_array_mut()
                .unwrap()
                .push(json!(active));
        }
        review_work::next(&fixture.queue, &clock).unwrap();
        if !before_batch {
            fixture.complete(&batch).unwrap();
        }
        findings::remove(
            &fixture.artifact,
            &[(id.clone(), "Evidence does not support it".into())],
            &clock,
        )
        .unwrap();
        let removed =
            findings::read_artifact(&fixture.artifact, &clock).unwrap()["removed"].clone();
        if before_batch {
            fixture.complete(&batch).unwrap();
        }
        assert_eq!(
            review_work::next(&fixture.queue, &clock).unwrap()["item"]["groupId"],
            "other"
        );
        fixture.complete(&fixture.batch("other", &[2])).unwrap();
        let journal_before_signoff = fs::read(&fixture.queue).unwrap();
        let artifact = fs::read(&fixture.artifact).unwrap();
        assert_eq!(fixture.complete(&batch).unwrap()["alreadyComplete"], true);
        assert_eq!(fs::read(&fixture.queue).unwrap(), journal_before_signoff);
        assert_eq!(fs::read(&fixture.artifact).unwrap(), artifact);
        fixture.complete_detection().unwrap();
        let journal = fs::read(&fixture.queue).unwrap();
        let completed = findings::read_artifact(&fixture.artifact, &clock).unwrap();
        assert_eq!(completed["removed"], removed);
        assert_eq!(
            completed["findings"].as_array().unwrap().len(),
            usize::from(keep_active)
        );
        assert_eq!(fs::read(&fixture.queue).unwrap(), journal);
        let mut malformed = completed;
        malformed["removed"][0]["finding"] = json!({"id":id});
        fs::write(&fixture.artifact, serde_json::to_vec(&malformed).unwrap()).unwrap();
        let artifact = fs::read(&fixture.artifact).unwrap();
        assert!(fixture.complete_detection().is_err());
        assert_eq!(fs::read(&fixture.artifact).unwrap(), artifact);
        assert_eq!(fs::read(&fixture.queue).unwrap(), journal);
        malformed["removed"] = json!([]);
        fs::write(&fixture.artifact, serde_json::to_vec(&malformed).unwrap()).unwrap();
        assert!(fixture.complete_detection().is_err());
        assert_eq!(fs::read(&fixture.queue).unwrap(), journal);
    }
}

/// Produces the same content-hash-bound metadata as generated focus areas.
fn area(workspace: &Workspace, contexts: &[Value]) -> PathBuf {
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    let span = json!({"root":"instruction-set-raw","path":"rules.md","startLine":1,"endLine":1});
    let chapters: Vec<_> = contexts
        .iter()
        .enumerate()
        .map(|(index, context)| {
            json!({"id":format!("rule-{index}"),"categoryId":"all","content":span,
            "sources":[span],"applicability":context})
        })
        .collect();
    let content = "Rules\n";
    let digest = format!("{:X}", Sha256::digest(content.as_bytes()));
    let metadata = json!({"schemaVersion":2,"contentSha256":digest,"map":{
        "schemaVersion":2,"categories":[{"id":"all","title":"All"}],"chapters":chapters}});
    let encoded = STANDARD.encode(serde_json::to_vec(&metadata).unwrap());
    fs::write(
        focus.join("area.md"),
        format!("<!-- ss-review applicability {encoded} -->\n{content}"),
    )
    .unwrap();
    focus
}

/// Declared path alternatives are evidence only when no applicability is uncertain.
fn context(scope: &Value) -> Value {
    let mut value = json!({"effectiveScope":"Declared paths",
        "declarations":[{"root":"instruction-set-raw","path":"rules.md","startLine":1,"endLine":1}],
        "origins":[],"uncertainties":[]});
    if !scope.is_null() {
        value["necessaryPathScope"] = scope.clone();
        value["pathScope"] = scope.clone();
    }
    value
}

fn prepare(fixture: &BatchFixture, contexts: &[Value], root: &Path) -> Value {
    let focus = area(&fixture.workspace, contexts);
    review_test_support::create_review_work(
        &fixture.inventory,
        &fixture.groups,
        &focus,
        &fixture.workspace.path("work"),
        Some(root),
        Some(&fixture.workspace.path("artifacts")),
        NonZeroUsize::new(8).unwrap(),
        &FixedClock,
    )
    .unwrap()
}

#[test]
fn partial_exclusions_survive_resume_and_batch_with_exact_provenance() {
    let fixture = BatchFixture::new("partial-scope");
    let clock = FixedClock;
    let work = prepare(
        &fixture,
        &[json!([context(
            &json!({"base":".","include":["**/*.ps1"]})
        )])],
        &fixture.workspace.0,
    );
    assert_eq!(work["dispatchCount"], 1);
    let assignment = review_work::next(
        Path::new(work["focusAreaQueuePath"].as_str().unwrap()),
        &clock,
    )
    .unwrap()["item"]
        .clone();
    let queue = Path::new(assignment["fileGroupQueuePath"].as_str().unwrap());
    let artifact = Path::new(assignment["artifactPath"].as_str().unwrap());
    let inventory = Path::new(work["inventoryPath"].as_str().unwrap());
    let groups = Path::new(work["fileGroupsPath"].as_str().unwrap());
    let initial: Value = serde_json::from_slice(&fs::read(queue).unwrap()).unwrap();
    assert!(initial["assessments"].as_array().unwrap().is_empty());
    assert!(initial["completedGroupIds"].as_array().unwrap().is_empty());
    review_work::initialize_queue(inventory, groups, queue, true, &clock).unwrap();
    let claim = review_work::next(queue, &clock).unwrap();
    // A scripts-only reviewer may need the deleted Rust file to understand
    // the new script. Exclusion settles its assessment, not its availability.
    assert!(
        claim["item"]["files"]
            .as_array()
            .unwrap()
            .contains(&fixture.files[0])
    );
    let batch = fixture.batch("rename", &[0, 1]);
    review_work::complete_batch(queue, inventory, groups, artifact, &batch, &clock).unwrap();
    let completed = fs::read(queue).unwrap();
    assert_eq!(
        review_work::complete_batch(queue, inventory, groups, artifact, &batch, &clock).unwrap()["alreadyComplete"],
        true
    );
    assert_eq!(fs::read(queue).unwrap(), completed);
    let journal: Value = serde_json::from_slice(&completed).unwrap();
    assert_eq!(journal["assessments"].as_array().unwrap().len(), 2);
    assert_eq!(
        review_work::next(queue, &clock).unwrap()["item"]["groupId"],
        "other"
    );
    let other = fixture.batch("other", &[2]);
    review_work::complete_batch(queue, inventory, groups, artifact, &other, &clock).unwrap();
    review_work::complete_detection(queue, inventory, groups, artifact, &clock).unwrap();
    assert_eq!(
        review_work::validate(
            Path::new(work["manifestPath"].as_str().unwrap()),
            &fixture.workspace.path("artifacts"),
            &clock
        )
        .unwrap()["isValid"],
        true
    );
}

#[test]
fn conservative_scope_retains_alternatives_and_uncertainty() {
    let rust = context(&json!({"base":".","include":["**/*.rs"]}));
    let scripts = context(&json!({"base":".","include":["**/*.ps1"]}));
    let mut absent = context(&Value::Null);
    absent.as_object_mut().unwrap().remove("pathScope");
    absent.as_object_mut().unwrap().remove("necessaryPathScope");
    let mut uncertain = context(&json!({"base":".","include":["**/Cargo.toml"]}));
    uncertain["uncertainties"] = json!([{"reason":"Needs content inspection","evidence":[
        {"root":"instruction-set-raw","path":"rules.md","startLine":1,"endLine":1}]}]);
    uncertain.as_object_mut().unwrap().remove("pathScope");
    for (name, contexts) in [
        (
            "scope-sections",
            vec![json!([rust.clone()]), json!([scripts.clone()])],
        ),
        ("scope-alternatives", vec![json!([rust, scripts])]),
        ("scope-semantic", vec![json!([context(&Value::Null)])]),
        ("scope-absent", vec![json!([absent])]),
        ("scope-uncertain", vec![json!([uncertain])]),
    ] {
        let fixture = BatchFixture::new(name);
        let root = fixture.workspace.0.clone();
        fs::create_dir_all(&root).unwrap();
        let work = prepare(&fixture, &contexts, &root);
        let assignment = review_work::next(
            Path::new(work["focusAreaQueuePath"].as_str().unwrap()),
            &FixedClock,
        )
        .unwrap()["item"]
            .clone();
        let journal: Value = serde_json::from_slice(
            &fs::read(assignment["fileGroupQueuePath"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
        assert!(
            journal["assessments"].as_array().unwrap().is_empty(),
            "{name}"
        );
    }
}

#[test]
fn scope_globs_match_root_nested_and_case_without_guessing_filesystem_rules() {
    let fixture = BatchFixture::new("scope-globs");
    let files = json!([
        {"path":fixture.workspace.path("CODE.PS1"),"sizeBytes":1,"change":"modified"},
        {"path":fixture.workspace.path("src/code.ps1"),"sizeBytes":1,"change":"modified"},
        {"path":fixture.workspace.path("src/deep/code.ps1"),"sizeBytes":1,"change":"modified"},
        {"path":fixture.workspace.path("other.rs"),"sizeBytes":1,"change":"modified"}
    ]);
    fs::write(&fixture.inventory, serde_json::to_vec(&files).unwrap()).unwrap();
    fs::write(
        &fixture.groups,
        serde_json::to_vec(&json!([{"groupId":"group","files":files}])).unwrap(),
    )
    .unwrap();
    let work = prepare(
        &fixture,
        &[json!([context(
            &json!({"base":".","include":["**/*.ps1"]})
        )])],
        &fixture.workspace.0,
    );
    let assignment = review_work::next(
        Path::new(work["focusAreaQueuePath"].as_str().unwrap()),
        &FixedClock,
    )
    .unwrap()["item"]
        .clone();
    let journal: Value = serde_json::from_slice(
        &fs::read(assignment["fileGroupQueuePath"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert!(journal["assessments"].as_array().unwrap().is_empty());

    let fixture = BatchFixture::new("scope-base");
    let files = json!([
        {"path":fixture.workspace.path("scripts/a.ps1"),"sizeBytes":1,"change":"modified"},
        {"path":fixture.workspace.path("scripts/deep/a.ps1"),"sizeBytes":1,"change":"modified"}
    ]);
    fs::write(&fixture.inventory, serde_json::to_vec(&files).unwrap()).unwrap();
    fs::write(
        &fixture.groups,
        serde_json::to_vec(&json!([{"groupId":"group","files":files}])).unwrap(),
    )
    .unwrap();
    let work = prepare(
        &fixture,
        &[json!([context(
            &json!({"base":"scripts","include":["*.ps1"]})
        )])],
        &fixture.workspace.0,
    );
    let assignment = review_work::next(
        Path::new(work["focusAreaQueuePath"].as_str().unwrap()),
        &FixedClock,
    )
    .unwrap()["item"]
        .clone();
    let journal: Value = serde_json::from_slice(
        &fs::read(assignment["fileGroupQueuePath"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert!(journal["assessments"].as_array().unwrap().is_empty());
}

#[test]
fn damaged_metadata_and_unsupported_globs_do_not_authorize_exclusions() {
    for (name, pattern, damage) in [
        ("scope-damaged", "**/*.ps1", true),
        ("scope-unsupported", "a**b", false),
    ] {
        let fixture = BatchFixture::new(name);
        let focus = area(
            &fixture.workspace,
            &[json!([context(&json!({"base":".","include":[pattern]}))])],
        );
        if damage {
            // Metadata with a changed content body must fail, rather than disappear.
            let original = area_text_for_stale_metadata();
            fs::write(focus.join("area.md"), original).unwrap();
        }
        let text = fs::read_to_string(focus.join("area.md")).unwrap();
        assert!(focus_area_map::read_applicability(&text).is_err());
    }
}

/// A stale body retains its metadata header so the reader must reject it.
fn area_text_for_stale_metadata() -> String {
    let content = "Rules\n";
    let span = json!({"root":"instruction-set-raw","path":"rules.md","startLine":1,"endLine":1});
    let metadata = json!({"schemaVersion":1,"contentSha256":format!("{:X}", Sha256::digest(content.as_bytes())),
        "map":{"schemaVersion":1,"categories":[{"id":"all","title":"All"}],
        "chapters":[{"id":"rule","categoryId":"all","content":span,"sources":[span],
            "applicability":[context(&json!({"base":".","include":["**/*.ps1"]}))]}]}});
    format!(
        "<!-- ss-review applicability {} -->\nChanged\n",
        STANDARD.encode(serde_json::to_vec(&metadata).unwrap())
    )
}

#[test]
fn incomplete_failed_and_missing_reviewers_are_distinct_from_excluded_work() {
    let fixture = BatchFixture::new("reviewer-states");
    let clock = FixedClock;
    let work = prepare(
        &fixture,
        &[json!([context(&Value::Null)])],
        &fixture.workspace.0,
    );
    let dispatch = Path::new(work["focusAreaQueuePath"].as_str().unwrap());
    let assignment = review_work::next(dispatch, &clock).unwrap()["item"].clone();
    let queue = Path::new(assignment["fileGroupQueuePath"].as_str().unwrap());
    let artifact = Path::new(assignment["artifactPath"].as_str().unwrap());
    let manifest = Path::new(work["manifestPath"].as_str().unwrap());
    let artifacts = fixture.workspace.path("artifacts");
    review_work::next(queue, &clock).unwrap();
    let result = review_work::validate(manifest, &artifacts, &clock).unwrap();
    assert_eq!(result["isValid"], false);
    assert_eq!(result["incompleteReviewers"], json!(["focus-001"]));
    assert_eq!(result["failedReviewers"], json!([]));
    review_work::set_failure(queue, "worker stopped", &clock).unwrap();
    let result = review_work::validate(manifest, &artifacts, &clock).unwrap();
    assert_eq!(result["isValid"], false);
    assert_eq!(result["failedReviewers"], json!(["focus-001"]));
    fs::remove_file(artifact).unwrap();
    let result = review_work::validate(manifest, &artifacts, &clock).unwrap();
    assert_eq!(result["isValid"], false);
    assert_eq!(result["missingReviewers"], json!(["focus-001"]));
    assert!(
        review_work::complete_detection(
            queue,
            Path::new(work["inventoryPath"].as_str().unwrap()),
            Path::new(work["fileGroupsPath"].as_str().unwrap()),
            artifact,
            &clock,
        )
        .is_err()
    );
}

/// Signals actual contention and requires explicit permission for its sole retry.
struct GateClock {
    event: Sender<()>,
    permit: Receiver<()>,
    waited: Cell<bool>,
}

impl Clock for GateClock {
    fn now(&self) -> Timestamp {
        panic!("Batch completion does not read the clock")
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        if self.waited.replace(true) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Contention,
                "Unexpected second wait",
            ));
        }
        self.event
            .send(())
            .map_err(|error| fail(ss_ai_runtime::ErrorKind::Io, error.to_string()))?;
        self.permit
            .recv()
            .map_err(|error| fail(ss_ai_runtime::ErrorKind::Io, error.to_string()))
    }
}

#[test]
#[cfg_attr(
    mutants,
    ignore = "A mutation may keep the worker alive without signaling contention"
)]
fn batch_waits_for_existing_journal_transaction() {
    let fixture = BatchFixture::new("batch-lock");
    let clock = FixedClock;
    review_work::next(&fixture.queue, &clock).unwrap();
    let batch = fixture.batch("rename", &[0, 1]);
    let held = FileTransaction::open(&fixture.queue, &clock).unwrap();
    let (event_tx, event_rx) = mpsc::channel();
    let (permit_tx, permit_rx) = mpsc::channel();
    std::thread::scope(move |scope| {
        let worker = scope.spawn(move || {
            let clock = GateClock {
                event: event_tx,
                permit: permit_rx,
                waited: Cell::new(false),
            };
            review_work::complete_batch(
                &fixture.queue,
                &fixture.inventory,
                &fixture.groups,
                &fixture.artifact,
                &batch,
                &clock,
            )
        });
        event_rx.recv().unwrap();
        drop(held);
        permit_tx.send(()).unwrap();
        drop(permit_tx);
        assert_eq!(worker.join().unwrap().unwrap()["alreadyComplete"], false);
    });
}

#[test]
fn direct_review_creation_does_not_materialize_path_exclusions() {
    let fixture = BatchFixture::new("excluded-provenance");
    let clock = FixedClock;
    let work = prepare(
        &fixture,
        &[json!([context(
            &json!({"base":".","include":["**/Cargo.toml"]})
        )])],
        &fixture.workspace.0,
    );
    assert_eq!(work["dispatchCount"], 1);
    assert_eq!(work["excludedReviewerCount"], 0);
    let manifest = Path::new(work["manifestPath"].as_str().unwrap());
    let artifacts = fixture.workspace.path("artifacts");
    assert_eq!(
        review_work::validate(manifest, &artifacts, &clock).unwrap()["isValid"],
        false
    );
    let manifest_value: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    let journal_path = Path::new(
        manifest_value["reviewers"][0]["fileGroupQueuePath"]
            .as_str()
            .unwrap(),
    );
    let mut journal: Value = serde_json::from_slice(&fs::read(journal_path).unwrap()).unwrap();
    journal["extra"] = json!("Invented reason");
    fs::write(journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    assert_eq!(
        review_work::validate(manifest, &artifacts, &clock).unwrap()["isValid"],
        false
    );
}

#[test]
fn bounded_sequences_preserve_complete_coverage_across_retries_and_resume() {
    let fixture = BatchFixture::new("bounded-sequences");
    let clock = FixedClock;
    let mut state = 0x7294_1185_u32;
    let mut committed = Vec::new();
    // Marsaglia's xorshift32 transition uses the published (13, 17, 5) shifts:
    // https://www.jstatsoft.org/article/view/v008i14
    // The fixed seed selects reproducible operations; the finite tail completes work.
    for _ in 0..32 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        match state % 3 {
            0 => {
                review_work::initialize_queue(
                    &fixture.inventory,
                    &fixture.groups,
                    &fixture.queue,
                    true,
                    &clock,
                )
                .unwrap();
            }
            1 => {
                let claim = review_work::next(&fixture.queue, &clock).unwrap();
                if claim["exhausted"] == false {
                    let group = claim["item"]["groupId"].as_str().unwrap();
                    let batch = if group == "rename" {
                        fixture.batch(group, &[0, 1])
                    } else {
                        fixture.batch(group, &[2])
                    };
                    fixture.complete(&batch).unwrap();
                    committed.push(batch);
                }
            }
            _ => {
                if let Some(batch) = committed.last() {
                    let before = fs::read(&fixture.queue).unwrap();
                    assert_eq!(fixture.complete(batch).unwrap()["alreadyComplete"], true);
                    assert_eq!(fs::read(&fixture.queue).unwrap(), before);
                }
            }
        }
        let journal = fixture.journal();
        let paths: Vec<_> = journal["assessments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["path"].clone())
            .collect();
        for path in &paths {
            assert_eq!(
                paths.iter().filter(|candidate| *candidate == path).count(),
                1
            );
        }
        assert!(paths.iter().all(|path| {
            fixture
                .files
                .as_array()
                .unwrap()
                .iter()
                .any(|file| file["path"] == *path)
        }));
    }
    for _ in 0..2 {
        let claim = review_work::next(&fixture.queue, &clock).unwrap();
        if claim["exhausted"] == false {
            let group = claim["item"]["groupId"].as_str().unwrap();
            let batch = if group == "rename" {
                fixture.batch(group, &[0, 1])
            } else {
                fixture.batch(group, &[2])
            };
            fixture.complete(&batch).unwrap();
        }
    }
    assert_eq!(
        fixture.journal()["assessments"].as_array().unwrap().len(),
        3
    );
    fixture.complete_detection().unwrap();
}

/// Stops the replacement retry only after confirming the complete staged journal.
#[cfg(windows)]
struct ReplacementFailureClock {
    directory: PathBuf,
    queue: PathBuf,
    before: Vec<u8>,
    waited: Cell<bool>,
}

#[cfg(windows)]
impl Clock for ReplacementFailureClock {
    fn now(&self) -> Timestamp {
        panic!("Batch completion does not read the clock")
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        assert!(!self.waited.replace(true));
        let staging = fs::read_dir(&self.directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".ss-ai-transaction-")
            })
            .collect::<Vec<_>>();
        let [staged] = staging.as_slice() else {
            panic!("Expected one staged journal");
        };
        let journal: Value = serde_json::from_slice(&fs::read(staged).unwrap()).unwrap();
        assert_eq!(journal["completedGroupIds"], json!(["rename"]));
        assert_eq!(journal["assessments"].as_array().unwrap().len(), 2);
        assert_eq!(fs::read(&self.queue).unwrap(), self.before);
        Err(fail(
            ss_ai_runtime::ErrorKind::Contention,
            "Replacement remains blocked",
        ))
    }
}

#[cfg(windows)]
#[test]
#[cfg_attr(miri, ignore = "requires Windows file sharing and replacement")]
fn failed_replacement_preserves_journal_and_allows_retry() {
    let fixture = BatchFixture::new("failed-replacement");
    let clock = FixedClock;
    review_work::next(&fixture.queue, &clock).unwrap();
    let batch = fixture.batch("rename", &[0, 1]);
    let before = fs::read(&fixture.queue).unwrap();
    let artifact = fs::read(&fixture.artifact).unwrap();
    // Sharing reads and writes but not deletion blocks ReplaceFile without blocking reads.
    let blocker = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x0000_0001 | 0x0000_0002)
        .open(&fixture.queue)
        .unwrap();
    let failure_clock = ReplacementFailureClock {
        directory: fixture.workspace.0.clone(),
        queue: fixture.queue.clone(),
        before: before.clone(),
        waited: Cell::new(false),
    };
    assert!(
        review_work::complete_batch(
            &fixture.queue,
            &fixture.inventory,
            &fixture.groups,
            &fixture.artifact,
            &batch,
            &failure_clock,
        )
        .is_err()
    );
    assert!(failure_clock.waited.get());
    assert_eq!(fs::read(&fixture.queue).unwrap(), before);
    assert_eq!(fs::read(&fixture.artifact).unwrap(), artifact);
    assert!(fs::read_dir(&fixture.workspace.0).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".ss-ai-transaction-")
    }));
    drop(blocker);
    review_work::initialize_queue(
        &fixture.inventory,
        &fixture.groups,
        &fixture.queue,
        true,
        &clock,
    )
    .unwrap();
    assert_eq!(
        review_work::next(&fixture.queue, &clock).unwrap()["item"]["groupId"],
        "rename"
    );
    assert_eq!(fixture.complete(&batch).unwrap()["alreadyComplete"], false);
}
