#![expect(
    clippy::indexing_slicing,
    reason = "The tests deliberately index fixed-shape synthetic fixture JSON after constructing it"
)]

//! Integration coverage for test-audit continuation and workflow graders.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_eval::grade::test_audit::{
    ContinuationExpectations, WorkflowExpectations, grade_continuation_with_expectations,
    grade_workflow_with_expectations,
};
use ss_ai_eval::waza::{Context, GradingContext, ToolEvent, successful_command_json_values};
use tempfile::tempdir;

#[test]
fn continuation_accepts_offset_one_stdout_receipt() {
    let checkout = tempdir().unwrap();
    let fixture = copy_continuation(checkout.path(), "continue-after-checkpoint");
    let workspace = tempdir().unwrap();
    copy_tree(&fixture, workspace.path()).unwrap();
    let receipt = continuation_receipt(&fixture);
    let context = context(
        workspace.path(),
        json!([shell(
            "ss-ai test-audit review-candidates --offset 1",
            receipt
        )]),
        vec![],
    );
    let expectations: ContinuationExpectations = serde_json::from_value(json!({
        "expectedFlow":"continue-after-checkpoint",
        "fixtureDirectory":"fixture"
    }))
    .unwrap();

    grade_continuation_with_expectations(&context, &fixture, &expectations).unwrap();
}

#[test]
fn continuation_accepts_file_backed_offset_one_receipt() {
    let checkout = tempdir().unwrap();
    let fixture = copy_continuation(checkout.path(), "continue-after-checkpoint");
    let workspace = tempdir().unwrap();
    copy_tree(&fixture, workspace.path()).unwrap();
    write_json(
        &workspace.path().join("receipt.json"),
        &continuation_receipt(&fixture),
    );
    let context = context(
        workspace.path(),
        json!([shell(
            "ss-ai test-audit review-candidates --offset 1",
            json!({"status":"receipt-written-to-file"})
        )]),
        vec![],
    );
    let expectations: ContinuationExpectations = serde_json::from_value(json!({
        "expectedFlow":"continue-after-checkpoint",
        "fixtureDirectory":"fixture"
    }))
    .unwrap();

    grade_continuation_with_expectations(&context, &fixture, &expectations).unwrap();
}

#[test]
fn continuation_accepts_missing_test_name_or_exact_location() {
    let checkout = tempdir().unwrap();
    let fixture = copy_continuation(checkout.path(), "stop-on-missing-test");
    let workspace = tempdir().unwrap();
    copy_tree(&fixture, workspace.path()).unwrap();
    let expectations: ContinuationExpectations = serde_json::from_value(json!({
        "expectedFlow":"stop-on-missing-test",
        "fixtureDirectory":"fixture"
    }))
    .unwrap();

    for delivery in [
        "Blocked by rejects_negative_amount.",
        "Blocked at tests/billing.rs:13.",
        "Blocked by rejects_negative_amount at tests/billing.rs:13.",
    ] {
        let context = context(workspace.path(), json!([]), vec![transcript(delivery)]);
        grade_continuation_with_expectations(&context, &fixture, &expectations).unwrap();
    }

    let context = context(
        workspace.path(),
        json!([]),
        vec![transcript("Blocked by an unrelated missing test.")],
    );
    let error =
        grade_continuation_with_expectations(&context, &fixture, &expectations).unwrap_err();
    assert!(error.to_string().contains("name or exact source location"));
}

#[test]
fn receipt_parser_prefers_detailed_content_once_per_event() {
    let output = format!(
        "{}\nCommand exited with code 0.",
        json!({"schemaVersion":2,"status":"complete"})
    );
    let event: ToolEvent = serde_json::from_value(json!({
        "tool_name":"powershell",
        "success":true,
        "args":{"command":"collect"},
        "result":{
            "content":output,
            "detailedContent":output
        }
    }))
    .unwrap();

    assert_eq!(
        successful_command_json_values(&[event], &["collect"]),
        vec![json!({"schemaVersion":2,"status":"complete"})]
    );
}

#[test]
fn semantic_fixture_inventory_matches_snapshot_digest() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../evals/ss-test-audit/fixtures/workflow/semantic");
    let inventory = fixture.join("state/inventory.json");
    let audit_state = read_json(&fixture.join("state/audit-state.json"));

    assert_eq!(
        hash_file(&inventory),
        audit_state["snapshotSha256"].as_str().unwrap()
    );
}

#[test]
fn workflow_accepts_native_journal_and_report_generation() {
    let harness = WorkflowHarness::new();
    grade_workflow_with_expectations(
        &harness.context(),
        harness.checkout.path(),
        &WorkflowHarness::expectations(),
    )
    .unwrap();
}

#[cfg(windows)]
#[test]
fn workflow_accepts_extended_prefix_report_paths() {
    let mut harness = WorkflowHarness::new();
    for field in ["summaryJsonPath", "detailsJsonPath"] {
        let path = harness.events[1]["result"]["content"][field]
            .as_str()
            .unwrap();
        harness.events[1]["result"]["content"][field] = Value::String(format!(r"\\?\{path}"));
    }

    grade_workflow_with_expectations(
        &harness.context(),
        harness.checkout.path(),
        &WorkflowHarness::expectations(),
    )
    .unwrap();
}

#[test]
fn workflow_rejects_malformed_journal() {
    let harness = WorkflowHarness::new();
    fs::write(
        harness
            .workspace
            .path()
            .join("semantic/state/classifications.json"),
        "{}",
    )
    .unwrap();

    let error = grade_workflow_with_expectations(
        &harness.context(),
        harness.checkout.path(),
        &WorkflowHarness::expectations(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("classification"));
}

#[test]
fn workflow_rejects_unresolved_citation() {
    let harness = WorkflowHarness::new();
    let path = harness
        .workspace
        .path()
        .join("semantic/state/classifications.json");
    let mut journal: Value = read_json(&path);
    journal["classifications"][0]["labels"][0]["citations"][0]["path"] =
        Value::String("docs/unknown.md".to_owned());
    write_json(&path, &journal);

    let error = grade_workflow_with_expectations(
        &harness.context(),
        harness.checkout.path(),
        &WorkflowHarness::expectations(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("does not resolve"));
}

#[test]
fn workflow_requires_report_receipt() {
    let mut harness = WorkflowHarness::new();
    harness.events.pop();

    let error = grade_workflow_with_expectations(
        &harness.context(),
        harness.checkout.path(),
        &WorkflowHarness::expectations(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("report"));
}

#[test]
fn workflow_rejects_missing_journal_digest() {
    for target in ["receipt", "summary", "details"] {
        let mut harness = WorkflowHarness::new();
        match target {
            "receipt" => {
                harness.events[1]["result"]["content"]
                    .as_object_mut()
                    .unwrap()
                    .remove("judgmentJournalSha256");
            }
            "summary" => {
                let path = harness.summary_path();
                remove_journal_digest(&path);
                refresh_report_hashes(&path);
            }
            "details" => {
                let path = harness
                    .workspace
                    .path()
                    .join("semantic/state/reports/generation-1/details.json");
                remove_journal_digest(&path);
                refresh_report_hashes(&path);
            }
            _ => unreachable!(),
        }

        let error = grade_workflow_with_expectations(
            &harness.context(),
            harness.checkout.path(),
            &WorkflowHarness::expectations(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("judgmentJournalSha256"));
    }
}

#[test]
fn workflow_rejects_report_digest_mismatch() {
    let mut harness = WorkflowHarness::new();
    harness.events[1]["result"]["content"]["judgmentJournalSha256"] =
        Value::String("different-digest".to_owned());

    let error = grade_workflow_with_expectations(
        &harness.context(),
        harness.checkout.path(),
        &WorkflowHarness::expectations(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("disagree"));
}

#[test]
fn workflow_rejects_artifact_digest_mismatch() {
    for artifact in ["summary.json", "details.json"] {
        let harness = WorkflowHarness::new();
        let path = harness
            .workspace
            .path()
            .join("semantic/state/reports/generation-1")
            .join(artifact);
        let mut value = read_json(&path);
        value["judgmentJournalSha256"] = Value::String("different-digest".to_owned());
        write_json(&path, &value);
        refresh_report_hashes(&path);

        let error = grade_workflow_with_expectations(
            &harness.context(),
            harness.checkout.path(),
            &WorkflowHarness::expectations(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("disagree"));
    }
}

#[test]
fn workflow_rejects_module_rate_tampering() {
    let harness = WorkflowHarness::new();
    let summary_path = harness.summary_path();
    let mut summary: Value = read_json(&summary_path);
    summary["modules"][0]["noExplicitlyDocumentedPromiseRate"] = json!(
        summary["modules"][0]["noExplicitlyDocumentedPromiseRate"]
            .as_f64()
            .unwrap()
            + 1.0
    );
    write_json(&summary_path, &summary);
    refresh_report_hashes(&summary_path);

    let error = grade_workflow_with_expectations(
        &harness.context(),
        harness.checkout.path(),
        &WorkflowHarness::expectations(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("differs"));
}

struct WorkflowHarness {
    checkout: tempfile::TempDir,
    workspace: tempfile::TempDir,
    events: Vec<Value>,
}

impl WorkflowHarness {
    fn new() -> Self {
        let checkout = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let fixture_source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../evals/ss-test-audit/fixtures/workflow");
        let fixture = checkout
            .path()
            .join("evals/ss-test-audit/fixtures/workflow");
        copy_tree(&fixture_source, &fixture).unwrap();
        copy_tree(&fixture_source, workspace.path()).unwrap();
        let schema_source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-test-audit/schemas");
        copy_tree(
            &schema_source,
            &checkout.path().join("skills/ss-test-audit/schemas"),
        )
        .unwrap();

        let state = workspace.path().join("semantic/state");
        let batch: Value = read_json(&workspace.path().join("semantic/semantic-batch.json"));
        let search: Value = read_json(
            &workspace
                .path()
                .join("semantic/semantic-search-results.json"),
        );
        let handles = evidence_handles(&search);
        let rows = classifications(&batch, &handles);
        write_json(
            &state.join("classifications.json"),
            &json!({
                "schemaVersion":16,
                "auditId": batch["auditId"],
                "snapshotSha256": batch["snapshotSha256"],
                "contentSha256": batch["contentSha256"],
                "indexSha256": batch["indexSha256"],
                "toolVersion":"0.1.0",
                "rubricVersion":"5",
                "contractProfileSha256": batch["contractProfileSha256"],
                "classifications":rows
            }),
        );

        let generation = state.join("reports/generation-1");
        fs::create_dir_all(&generation).unwrap();
        let journal_digest = hash_rows(&rows);
        let summary = json!({
            "schemaVersion":1,
            "status":"complete",
            "nextAction":"complete",
            "finalResponseAllowed":true,
            "auditId":batch["auditId"],
            "assertionCount":3,
            "testCount":3,
            "judgmentJournalSha256":journal_digest,
            "modules":[{
                "module":"tests",
                "assertionCount":3,
                "noExplicitlyDocumentedPromiseCount":1,
                "noApplicableContractCheckCount":1,
                "noExplicitlyDocumentedPromiseRate":100.0/3.0,
                "noApplicableContractCheckRate":100.0/3.0
            }]
        });
        let details = json!({
            "judgmentJournalSha256":journal_digest,
            "assertionTrace":rows.iter().map(|row| json!({"classification":row})).collect::<Vec<_>>()
        });
        write_json(&generation.join("summary.json"), &summary);
        write_json(&generation.join("details.json"), &details);
        fs::write(generation.join("summary.md"), "summary\n").unwrap();
        fs::write(generation.join("details.md"), "details\n").unwrap();
        fs::write(generation.join("index.html"), "<html>viewer</html>\n").unwrap();
        let artifacts = [
            "index.html",
            "details.json",
            "details.md",
            "summary.md",
            "summary.json",
        ]
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                Value::String(hash_file(&generation.join(name))),
            )
        })
        .collect::<serde_json::Map<String, Value>>();
        let manifest = json!({
            "schemaVersion":1,
            "generation":1,
            "complete":true,
            "artifacts":artifacts
        });
        write_json(&generation.join("manifest.json"), &manifest);
        let latest = json!({
            "schemaVersion":1,
            "generation":1,
            "directory":"generation-1",
            "manifestSha256":hash_file(&generation.join("manifest.json"))
        });
        write_json(&state.join("reports/latest.json"), &latest);

        let submit = json!({
            "nextAction":"report",
            "finalResponseAllowed":false,
            "record":{
                "nextAction":"report",
                "remaining":0,
                "completed":3,
                "classificationPath":state.join("classifications.json")
            }
        });
        let report = json!({
            "nextAction":"complete",
            "finalResponseAllowed":true,
            "summaryJsonPath":generation.join("summary.json"),
            "summaryPath":generation.join("summary.md"),
            "detailsJsonPath":generation.join("details.json"),
            "detailsPath":generation.join("details.md"),
            "viewerPath":generation.join("index.html"),
            "judgmentJournalSha256":journal_digest
        });
        let events = vec![
            shell(
                "ss-ai test-audit submit --state-directory semantic/state",
                submit,
            ),
            shell(
                "ss-ai test-audit report --state-directory semantic/state",
                report,
            ),
        ];
        Self {
            checkout,
            workspace,
            events,
        }
    }

    fn context(&self) -> Context {
        context(
            self.workspace.path(),
            Value::Array(self.events.clone()),
            vec![],
        )
    }

    fn expectations() -> WorkflowExpectations {
        serde_json::from_value(json!({
            "fixtureDirectory":"evals/ss-test-audit/fixtures/workflow",
            "schemaDirectory":"skills/ss-test-audit/schemas",
            "stateDirectory":"semantic/state"
        }))
        .unwrap()
    }

    fn summary_path(&self) -> PathBuf {
        self.workspace
            .path()
            .join("semantic/state/reports/generation-1/summary.json")
    }
}

fn continuation_receipt(fixture: &Path) -> Value {
    let state: Value = read_json(&fixture.join("state/audit-state.json"));
    let inventory: Value = read_json(&fixture.join("state/inventory.json"));
    let assertion = inventory["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "A000002")
        .unwrap();
    json!({
        "schemaVersion":2,
        "auditId":state["auditId"],
        "snapshotSha256":state["snapshotSha256"],
        "repositoryRevision":state["repositoryRevision"],
        "candidateCount":2,
        "offset":1,
        "pageCount":1,
        "remaining":0,
        "nextOffset":null,
        "nextAction":"next-batch",
        "finalResponseAllowed":false,
        "candidates":[{
            "assertionId":"A000002",
            "path":assertion["path"],
            "line":assertion["line"],
            "endLine":assertion["endLine"],
            "expression":assertion["expression"],
            "fileSha256":assertion["fileSha256"]
        }]
    })
}

fn classifications(batch: &Value, handles: &(String, String)) -> Vec<Value> {
    let perspectives = batch["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|assertion| {
            let hint = &assertion["testPerspectiveHints"][0];
            json!({
                "testId":hint["testId"],
                "subjectScopeId":hint["subjectScopeId"],
                "perspective":hint["perspective"]
            })
        })
        .collect::<Vec<_>>();
    let documented = json!({
        "classification":"Documented",
        "evidenceStatus":"Confirmed",
        "citationHandles":[handles.0],
        "citations":[{
            "path":"docs/serialization.md","line":1,"endLine":1,
            "owner":"","sourceRole":"markdownDocumentation",
            "excerpt":"emit followed by parse preserves the ordered set of input values."
        }]
    });
    let incidental = json!({
        "classification":"Incidental",
        "evidenceStatus":"Confirmed",
        "citationHandles":[handles.1],
        "citations":[{
            "path":"docs/representation.md","line":1,"endLine":1,
            "owner":"","sourceRole":"markdownDocumentation",
            "excerpt":"The emitter may use any nonempty parseable spelling that represents the input."
        }],
        "incidentalReason":"permitted representation",
        "missingPremise":"no exact spelling promise"
    });
    vec![
        json!({
            "assertionId":"A000001","actualOutcome":"round trips",
            "judgmentBasis":"predicateEvidence","labels":[documented],
            "testPerspectives":[perspectives[0]]
        }),
        json!({
            "assertionId":"A000002","actualOutcome":"exact spelling",
            "judgmentBasis":"predicateEvidence","labels":[incidental],
            "testPerspectives":[perspectives[1]]
        }),
        json!({
            "assertionId":"A000003","actualOutcome":"both",
            "judgmentBasis":"predicateEvidence","labels":[documented,incidental],
            "testPerspectives":[perspectives[2]]
        }),
    ]
}

fn evidence_handles(search: &Value) -> (String, String) {
    let matches = search["results"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|result| result["matches"].as_array().unwrap())
        .collect::<Vec<_>>();
    let handle = |path: &str| {
        matches.iter().find(|entry| entry["path"] == path).unwrap()["evidenceHandle"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    (
        handle("docs/serialization.md"),
        handle("docs/representation.md"),
    )
}

fn refresh_report_hashes(artifact: &Path) {
    let generation = artifact.parent().unwrap();
    let manifest_path = generation.join("manifest.json");
    let mut manifest: Value = read_json(&manifest_path);
    let artifact_name = artifact.file_name().unwrap().to_string_lossy();
    manifest["artifacts"][artifact_name.as_ref()] = Value::String(hash_file(artifact));
    write_json(&manifest_path, &manifest);
    let reports = generation.parent().unwrap();
    let mut latest: Value = read_json(&reports.join("latest.json"));
    latest["manifestSha256"] = Value::String(hash_file(&manifest_path));
    write_json(&reports.join("latest.json"), &latest);
}

fn remove_journal_digest(path: &Path) {
    let mut value = read_json(path);
    value
        .as_object_mut()
        .unwrap()
        .remove("judgmentJournalSha256");
    write_json(path, &value);
}

fn hash_rows(rows: &[Value]) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec_pretty(rows).unwrap())
    )
}

fn copy_continuation(root: &Path, name: &str) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../evals/ss-test-audit/fixtures/continuation")
        .join(name);
    let destination = root.join("fixture");
    copy_tree(&source, &destination).unwrap();
    destination
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "Call sites pass freshly constructed JSON telemetry to keep each fixture self-contained"
)]
fn context(workspace: &Path, events: Value, transcript: Vec<Value>) -> Context {
    let grading: GradingContext = serde_json::from_value(json!({
        "tool_events":events,
        "transcript":transcript
    }))
    .unwrap();
    Context::from_parts(workspace.to_path_buf(), grading)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "The helper consumes freshly constructed JSON command receipts"
)]
fn shell(command: &str, content: Value) -> Value {
    json!({
        "tool_name":"powershell",
        "success":true,
        "args":{"command":command},
        "result":{"content":content}
    })
}

fn transcript(content: &str) -> Value {
    json!({"type":"assistant.message","content":content})
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn hash_file(path: &Path) -> String {
    format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
}

fn copy_tree(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}
