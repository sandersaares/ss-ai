//! Exercises strict Phase 9 evidence projection and the empty fast path.

use std::fs;
use std::path::Path;

use serde_json::json;
use ss_ai_review_workflow::learning_summary::{LearningSummaryOptions, build_learning_summary};
use ss_ai_runtime::SystemClock;
use tempfile::tempdir;

/// Commits the explicit assignment authority used by a session diagnostic fixture.
fn commit_diagnostics_assignment(session: &Path) {
    write_json(
        &session.join("assignment.json"),
        json!({
            "schemaVersion": 4,
            "phase": "references",
            "resume": false,
            "sourceRoot": null,
            "sourceGeneration": null,
            "pinnedCommit": null,
            "diagnosticsPath": session.join("input-diagnostics.json"),
            "contextPath": null,
            "documents": []
        }),
    );
}

/// A session without learning evidence remains an explicit, nonsignaling result.
#[test]
fn empty_session_reports_evidence_gaps_without_learning_signals() {
    let session = tempdir().unwrap();
    let summary = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();

    assert!(!summary.has_learning_signals);
    assert_eq!(
        summary.signal_counts,
        json!({
            "humanAuditDecisions": 0,
            "auditFeedbackResponses": 0,
            "removedFindings": 0,
            "processDefects": 0
        })
    );
    assert!(
        summary
            .evidence_gaps
            .contains(&"coordinator-retry-history-not-persisted".to_owned())
    );
    assert!(
        summary
            .evidence_gaps
            .contains(&"input-diagnostics-not-available".to_owned())
    );
}

/// Expected cursor restarts retain telemetry without becoming learning signals.
#[test]
fn cursor_restarts_alone_do_not_produce_process_defects_or_learning_signals() {
    let session = tempdir().unwrap();
    write_json(
        &session.path().join("input-diagnostics.json"),
        json!({
            "schemaVersion": 1,
            "counts": {
                "setupCalls": 0,
                "repeatedSetupCalls": 0,
                "documentReadCalls": 0,
                "firstReadFailures": 0,
                "malformedQueryFailures": 0,
                "cursorRestarts": 3
            }
        }),
    );
    commit_diagnostics_assignment(session.path());

    let summary = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();

    assert!(!summary.has_learning_signals);
    assert_eq!(summary.signal_counts.get("processDefects").unwrap(), 0);
    assert!(
        summary
            .process_defects
            .get("defectItems")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        summary
            .process_defects
            .get("inputDiagnostics")
            .unwrap()
            .get("counts")
            .unwrap()
            .get("cursorRestarts")
            .unwrap(),
        3
    );
}

/// Diagnostics left by an interrupted uncommitted attempt are not telemetry.
#[test]
fn orphan_attempt_diagnostics_are_not_learning_evidence() {
    let session = tempdir().unwrap();
    let attempt = session.path().join("reviewer-attempt-001");
    fs::create_dir_all(&attempt).unwrap();
    fs::write(
        attempt.join("input-diagnostics.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "counts": {
                "setupCalls": 0,
                "repeatedSetupCalls": 0,
                "documentReadCalls": 0,
                "firstReadFailures": 9,
                "malformedQueryFailures": 0,
                "cursorRestarts": 0
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        attempt.join("assignment.json"),
        serde_json::to_vec(&json!({
            "diagnosticsPath": attempt.join("input-diagnostics.json")
        }))
        .unwrap(),
    )
    .unwrap();

    let summary = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();

    assert!(!summary.has_learning_signals);
    assert_eq!(
        summary
            .process_defects
            .pointer("/inputDiagnostics/recordCount"),
        Some(&json!(0))
    );
    assert_eq!(
        summary
            .process_defects
            .pointer("/inputDiagnostics/counts/firstReadFailures"),
        Some(&json!(0))
    );
}

/// Diagnostics committed by the current dispatch-ledger schema remain learning evidence.
#[test]
fn v2_dispatch_ledger_authorizes_learning_diagnostics() {
    let session = tempdir().unwrap();
    let attempt = session.path().join("reviewer-attempt-001");
    fs::create_dir_all(&attempt).unwrap();
    let diagnostic = attempt.join("input-diagnostics.json");
    write_json(
        &diagnostic,
        json!({
            "schemaVersion": 1,
            "counts": {
                "setupCalls": 0,
                "repeatedSetupCalls": 0,
                "documentReadCalls": 0,
                "firstReadFailures": 1,
                "malformedQueryFailures": 0,
                "cursorRestarts": 0
            }
        }),
    );
    let assignment = write_json(
        &attempt.join("assignment.json"),
        json!({
            "schemaVersion": 4,
            "phase": "review",
            "resume": false,
            "sourceRoot": null,
            "sourceGeneration": null,
            "pinnedCommit": null,
            "diagnosticsPath": diagnostic,
            "contextPath": null,
            "documents": []
        }),
    );
    write_json(
        &session.path().join("dispatch-ledger.json"),
        json!({
            "schemaVersion": 2,
            "poolKind": "reviewers",
            "authorityPath": session.path().join("manifest.json"),
            "authoritySha256": "authority",
            "passId": null,
            "maxConcurrency": 1,
            "nextBatchSeq": 2,
            "peakOccupiedSlots": 1,
            "batches": [{
                "claimBatchId": "batch-0001",
                "passId": null,
                "authoritySha256": "authority",
                "claimedAtUtc": "2026-01-01T00:00:00Z",
                "attemptKeys": ["reviewer-attempt-001"],
                "receiptPath": session.path().join("receipt.json"),
                "receiptSha256": "receipt"
            }],
            "attempts": [{
                "attemptKey": "reviewer-attempt-001",
                "workItemKey": "reviewer-1",
                "claimBatchId": "batch-0001",
                "passId": null,
                "assignmentPath": assignment,
                "state": "claimed",
                "agentId": null,
                "bindingVerification": null,
                "claimedAtUtc": "2026-01-01T00:00:00Z",
                "boundAtUtc": null,
                "terminalAtUtc": null,
                "terminalReason": null
            }]
        }),
    );

    let summary = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();

    assert_eq!(
        summary
            .process_defects
            .pointer("/inputDiagnostics/recordCount"),
        Some(&json!(1))
    );
    assert_eq!(
        summary
            .process_defects
            .pointer("/inputDiagnostics/counts/firstReadFailures"),
        Some(&json!(1))
    );
}

/// Genuine input failures remain defects independently of expected cursor restarts.
#[test]
fn failure_diagnostic_counters_still_produce_process_defects_without_cursor_restarts() {
    let session = tempdir().unwrap();
    write_json(
        &session.path().join("input-diagnostics.json"),
        json!({
            "schemaVersion": 1,
            "counts": {
                "setupCalls": 0,
                "repeatedSetupCalls": 1,
                "documentReadCalls": 0,
                "firstReadFailures": 1,
                "malformedQueryFailures": 1,
                "cursorRestarts": 2
            }
        }),
    );
    commit_diagnostics_assignment(session.path());

    let summary = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();
    let sources = summary
        .process_defects
        .get("defectItems")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|defect| defect["source"].as_str().unwrap())
        .collect::<Vec<_>>();

    assert_eq!(
        sources,
        [
            "firstReadFailures",
            "malformedQueryFailures",
            "repeatedSetupCalls"
        ]
    );
    assert!(!sources.contains(&"cursorRestarts"));
    assert!(summary.has_learning_signals);
}

/// Malformed optional audit evidence is rejected rather than treated as absent.
#[test]
fn malformed_audit_decisions_are_rejected() {
    let session = tempdir().unwrap();
    fs::write(session.path().join("audit-decisions.json"), b"{").unwrap();

    let result = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: None,
        },
        &SystemClock::default(),
    );

    result.unwrap_err();
}

/// Phase 9 requires the consolidation-wide record rather than a reviewer shard.
#[test]
fn reviewer_findings_artifact_is_rejected() {
    let session = tempdir().unwrap();
    let reviewer_path = write_json(
        &session.path().join("reviewer-findings.json"),
        reviewer_artifact(),
    );

    let result = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: Some(&reviewer_path),
            output_path: None,
        },
        &SystemClock::default(),
    );

    result.unwrap_err();
}

/// Source spans retain provenance when their separators differ from snapshot paths.
#[test]
fn decision_feedback_matching_a_journal_prefix_is_deduplicated() {
    let session = tempdir().unwrap();
    write_json(
        &session.path().join("audit-feedback.json"),
        json!({"schemaVersion":1,"feedback":[
            {"responseId":"response-a","findingId":"F-1","text":"Response A"},
            {"responseId":"response-b","findingId":"F-1","text":"Response B"}
        ]}),
    );
    write_json(
        &session.path().join("audit-decisions.json"),
        json!({"schemaVersion":1,"decisions":[{
            "findingId":"F-1",
            "decision":"approved",
            "reason":"Confirmed.",
            "feedback":"Response A",
            "recordedUtc":"2026-01-01T00:00:00Z"
        }]}),
    );

    let summary = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();

    assert!(
        summary
            .audit_summary
            .human_decisions
            .first()
            .unwrap()
            .get("feedback")
            .unwrap()
            .is_null()
    );
}

/// Missing optional removal history contributes no removals or validation failure.
#[test]
fn findings_without_removal_history_are_projected_as_empty_history() {
    let session = tempdir().unwrap();
    write_json(
        &session.path().join("findings.json"),
        json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":[finding("F-1")]
        }),
    );

    let summary = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();

    assert!(summary.audit_summary.removed_findings.is_empty());
}

/// The audit projection identifies the retained findings artifact that it read.
#[test]
fn learning_projection_reports_selected_findings_path() {
    let session = tempdir().unwrap();
    let absent = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();
    assert!(
        serde_json::to_value(&absent)
            .unwrap()
            .pointer("/auditSummary/findingsPath")
            .unwrap()
            .is_null()
    );

    let default_path = write_json(
        &session.path().join("findings.json"),
        json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":[]
        }),
    );
    let default = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&default)
            .unwrap()
            .pointer("/auditSummary/findingsPath")
            .unwrap()
            .as_str(),
        Some(default_path.to_string_lossy().as_ref())
    );

    let custom_path = write_json(
        &session.path().join("custom-findings.json"),
        json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":[]
        }),
    );
    let custom = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: Some(&custom_path),
            output_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&custom)
            .unwrap()
            .pointer("/auditSummary/findingsPath")
            .unwrap()
            .as_str(),
        Some(custom_path.to_string_lossy().as_ref())
    );
}

/// Publication cannot replace either direct or aliased learning evidence.
#[test]
fn learning_output_cannot_replace_findings_evidence() {
    for alias in [false, true] {
        let session = tempdir().unwrap();
        let findings_path = write_json(
            &session.path().join("findings.json"),
            json!({
                "schemaVersion":1,
                "kind":"consolidated",
                "findings":[finding("F-1")]
            }),
        );
        let original = fs::read(&findings_path).unwrap();
        let output_path = if alias {
            let path = session.path().join("findings-alias.json");
            fs::hard_link(&findings_path, &path).unwrap();
            path
        } else {
            findings_path.clone()
        };

        let result = build_learning_summary(
            &LearningSummaryOptions {
                session_state: session.path(),
                manifest_path: None,
                audit_decisions_path: None,
                audit_feedback_path: None,
                findings_path: Some(&findings_path),
                output_path: Some(&output_path),
            },
            &SystemClock::default(),
        );

        result.unwrap_err();
        assert_eq!(fs::read(&findings_path).unwrap(), original);
    }
}

/// Publication rejects an output that names a selected audit decision journal.
#[test]
fn learning_output_cannot_replace_selected_decisions_manifest() {
    let session = tempdir().unwrap();
    let decisions_path = write_json(
        &session.path().join("decisions.json"),
        json!({"schemaVersion":1,"decisions":[]}),
    );
    let original = fs::read(&decisions_path).unwrap();

    let result = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: Some(&decisions_path),
            audit_feedback_path: None,
            findings_path: None,
            output_path: Some(&decisions_path),
        },
        &SystemClock::default(),
    );

    result.unwrap_err();
    assert_eq!(fs::read(&decisions_path).unwrap(), original);
}

/// Publication cannot replace focus preparation inputs directly or through aliases.
#[test]
fn learning_output_cannot_replace_focus_preparation_inputs() {
    for target in [
        "focus-area-source-identity.json",
        "is/aaaaaaaa/rules.md",
        "fa/c-deadbeef/focus-areas/focus-rules.md",
    ] {
        for alias in [false, true] {
            let session = tempdir().unwrap();
            let input = session.path().join(target);
            fs::create_dir_all(input.parent().unwrap()).unwrap();
            fs::write(&input, b"protected input").unwrap();
            let original = fs::read(&input).unwrap();
            let output = if alias {
                let alias = session.path().join("output-alias.json");
                fs::hard_link(&input, &alias).unwrap();
                alias
            } else {
                input.clone()
            };

            let result = build_learning_summary(
                &LearningSummaryOptions {
                    session_state: session.path(),
                    manifest_path: None,
                    audit_decisions_path: None,
                    audit_feedback_path: None,
                    findings_path: None,
                    output_path: Some(&output),
                },
                &SystemClock::default(),
            );

            result.unwrap_err();
            assert_eq!(fs::read(&input).unwrap(), original);
        }
    }
}

/// Publication rejects a missing subtree reached through a protected-source alias.
#[test]
fn learning_output_cannot_create_instruction_source_subdirectories() {
    let session = tempdir().unwrap();
    let protected = session.path().join("is");
    fs::create_dir_all(&protected).unwrap();
    let alias = session.path().join("instruction-source-alias");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        symlink(&protected, &alias).unwrap();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        let output = Command::new("cmd")
            .args(["/D", "/S", "/V:OFF", "/C"])
            .env("SS_AI_TEST_LINK", &alias)
            .env("SS_AI_TEST_TARGET", &protected)
            .raw_arg("\"mklink /J \"%SS_AI_TEST_LINK%\" \"%SS_AI_TEST_TARGET%\"\"")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Cannot create junction: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let intermediate = protected.join("new");
    let output = alias.join("new").join("summary.json");

    let result = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: Some(&output),
        },
        &SystemClock::default(),
    );

    result.unwrap_err();
    assert!(!intermediate.exists());
}

/// Publication resolves parent components after following a protected-source link.
#[test]
fn learning_output_cannot_escape_link_before_entering_instruction_source() {
    let session = tempdir().unwrap();
    let protected = session.path().join("is");
    let link_target = protected.join("child");
    fs::create_dir_all(&link_target).unwrap();
    let alias = session.path().join("link");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        symlink(&link_target, &alias).unwrap();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        let output = Command::new("cmd")
            .args(["/D", "/S", "/V:OFF", "/C"])
            .env("SS_AI_TEST_LINK", &alias)
            .env("SS_AI_TEST_TARGET", &link_target)
            .raw_arg("\"mklink /J \"%SS_AI_TEST_LINK%\" \"%SS_AI_TEST_TARGET%\"\"")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Cannot create junction: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let output = alias.join("..").join("new").join("summary.json");
    let result = build_learning_summary(
        &LearningSummaryOptions {
            session_state: session.path(),
            manifest_path: None,
            audit_decisions_path: None,
            audit_feedback_path: None,
            findings_path: None,
            output_path: Some(&output),
        },
        &SystemClock::default(),
    );

    result.unwrap_err();
    assert!(!protected.join("new").join("summary.json").exists());
}

/// Canonical validation rejects malformed journal and coordinator queue records.
#[test]
fn learning_projection_rejects_malformed_journal_and_queue() {
    let session = tempdir().unwrap();
    let source_path = session.path().join("src/main.rs");
    let queue = session.path().join("queue.json");
    let manifest = session.path().join("manifest.json");
    let inventory = write_json(
        &session.path().join("inventory.json"),
        json!([{"path":source_path,"sizeBytes":1,"change":"modified"}]),
    );
    let groups = write_json(
        &session.path().join("groups.json"),
        json!([{"groupId":"group-001","files":[{"path":source_path,"sizeBytes":1,"change":"modified"}]}]),
    );
    let focus = session.path().join("focus.md");
    fs::write(&focus, "focus").unwrap();
    let artifact = write_json(&session.path().join("artifact.json"), reviewer_artifact());
    let focus_queue = write_json(
        &session.path().join("focus-queue.json"),
        json!({"schemaVersion":2,"kind":"focusAreas","items":[],"claimed":[]}),
    );
    let filter = write_json(
        &session.path().join("filter.json"),
        json!({
            "schemaVersion":2,
            "focusAreas":[{"focusAreaId":"focus-001","fileName":"focus.md"}],
            "groups":[{
                "groupId":"group-001",
                "files":[{"path":source_path,"sizeBytes":1,"change":"modified"}],
                "inspectedFileContents":false,
                "decisions":[{"focusAreaId":"focus-001","relevant":true,"reason":"Selected."}]
            }]
        }),
    );
    write_json(
        &queue,
        json!({"schemaVersion":7,"kind":"fileGroups","pendingWriteups":{}}),
    );
    write_json(
        &manifest,
        json!({
            "schemaVersion":4,
            "repositoryRoot":session.path(),
            "sourceGeneration":1,
            "inventoryPath":inventory,
            "fileGroupsPath":groups,
            "focusAreaQueuePath":focus_queue,
            "filterManifestPath":session.path().join("filter-manifest.json"),
            "filterDecisionsPath":filter,
            "scopePath":session.path().join("scope.md"),
            "overviewPath":session.path().join("overview.md"),
            "includePreExisting":false,
            "repositoryInstructions":false,
            "reviewers":[{
                "reviewerId":"focus-001","focusAreaId":"focus-001","focusArea":focus,
                "shardIndex":1,"shardCount":1,"assignedGroupIds":["group-001"],
                "fileGroupQueuePath":queue,"dispatch":"review","artifactPath":artifact
            }]
        }),
    );
    fs::write(session.path().join("scope.md"), "scope").unwrap();
    fs::write(session.path().join("overview.md"), "overview").unwrap();
    let options = LearningSummaryOptions {
        session_state: session.path(),
        manifest_path: Some(&manifest),
        audit_decisions_path: None,
        audit_feedback_path: None,
        findings_path: None,
        output_path: None,
    };
    _ = build_learning_summary(&options, &SystemClock::default()).unwrap_err();

    write_json(
        &queue,
        json!({
            "schemaVersion":7,"kind":"fileGroups","items":[],"inProgress":null,
            "completedGroupIds":["group-001"],"assignedGroupIds":["group-001"],
            "assessments":[],"failure":null,"batchReceipts":[],"pendingWriteups":[],
            "repairWriteupIds":[],"detectionStatus":"complete"
        }),
    );
    write_json(
        &focus_queue,
        json!({"schemaVersion":2,"kind":"focusAreas","items":{},"claimed":[]}),
    );
    _ = build_learning_summary(&options, &SystemClock::default()).unwrap_err();
}

/// The learning projection applies the canonical audit feedback contract.
#[test]
fn learning_projection_rejects_malformed_feedback_fields() {
    let session = tempdir().unwrap();
    write_json(
        &session.path().join("audit-decisions.json"),
        json!({"schemaVersion":1,"decisions":[]}),
    );
    for entry in [
        json!({"responseId":"bad id","findingId":"F-1","text":"Feedback"}),
        json!({"responseId":" ","findingId":"F-1","text":"Feedback"}),
        json!({"responseId":"response-1","findingId":" ","text":"Feedback"}),
        json!({"responseId":"response-1","findingId":"F-1","text":" \n"}),
    ] {
        write_json(
            &session.path().join("audit-feedback.json"),
            json!({"schemaVersion":1,"feedback":[entry]}),
        );
        _ = build_learning_summary(
            &LearningSummaryOptions {
                session_state: session.path(),
                manifest_path: None,
                audit_decisions_path: None,
                audit_feedback_path: None,
                findings_path: None,
                output_path: None,
            },
            &SystemClock::default(),
        )
        .unwrap_err();
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "Owned JSON fixtures keep each test call site concise"
)]
fn write_json(path: &Path, value: serde_json::Value) -> std::path::PathBuf {
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    path.to_owned()
}

fn reviewer_artifact() -> serde_json::Value {
    json!({
        "schemaVersion":3,
        "kind":"reviewer",
        "reviewerId":"focus-001",
        "focusArea":"focus.md",
        "findings":[],
        "removed":[],
        "writeupReceipts":[]
    })
}

fn finding(id: &str) -> serde_json::Value {
    json!({
        "schemaVersion":1,
        "id":id,
        "sourceFindingIds":["source-1","source-2"],
        "origin":"synthesis",
        "title":"Merged finding",
        "description":"Description",
        "reasoning":"Reasoning",
        "consequence":"Consequence",
        "recommendedAction":"Recommendation",
        "anchor":{"kind":"file","path":"src/main.rs"}
    })
}
