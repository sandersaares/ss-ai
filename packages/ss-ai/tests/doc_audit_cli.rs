//! Provider-independent dispatch coverage for the documentation audit namespace.
#![allow(
    clippy::indexing_slicing,
    reason = "The integration assertions inspect fixed JSON fixtures"
)]

use std::ffi::OsString;
use std::fs;
use std::io;
use std::process::Command;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai::{Clock, Http, HttpError, HttpResponse, Process, ProcessOutput, run_in};
use tempfile::TempDir;

/// Rejects any accidental process use in explicit-file injected dispatch.
struct NoProcess;

impl Process for NoProcess {
    fn execute(&self, program: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
        panic!("unexpected process invocation: {program}")
    }
}

/// Rejects any accidental provider initialization in the local command.
struct NoHttp;

impl Http for NoHttp {
    fn send(
        &self,
        method: &str,
        url: &str,
        _: &str,
        _: Option<&[u8]>,
    ) -> Result<HttpResponse, HttpError> {
        panic!("unexpected HTTP request: {method} {url}")
    }
}

/// Supplies deterministic no-wait execution for local file transactions.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_second(0).unwrap()
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        Ok(())
    }
}

#[test]
fn binary_executes_complete_doc_audit_workflow_without_http() {
    let root = TempDir::new().unwrap();
    let state = root.path().join("state");
    let baseline = root.path().join("before.md");
    let document = root.path().join("after.md");
    let support = root.path().join("support.txt");
    fs::write(&baseline, "The coordinator publishes decisions.").unwrap();
    fs::write(&document, "The worker publishes decisions.").unwrap();
    fs::write(&support, "Supporting context.").unwrap();
    let initialize = binary()
        .args(["doc-audit", "initialize", "--state-directory"])
        .arg(&state)
        .args(["--file"])
        .arg(&document)
        .args(["--baseline-file"])
        .arg(&baseline)
        .args(["--label", "guide.md"])
        .args(["--supporting-file"])
        .arg(&support)
        .args(["--supporting-label", "support.txt"])
        .output()
        .unwrap();
    assert!(
        initialize.status.success(),
        "{}",
        String::from_utf8_lossy(&initialize.stderr)
    );
    let receipt: Value = serde_json::from_slice(&initialize.stdout).unwrap();
    assert_eq!(receipt["stateVersion"], 2);
    assert!(receipt["semanticReviewRequired"].as_bool().unwrap());
    let initialized: Value =
        serde_json::from_slice(&fs::read(state.join("audit-state.json")).unwrap()).unwrap();
    assert_eq!(
        initialized["supportingSources"][0]["sourcePath"],
        "support.txt"
    );

    let findings = root.path().join("findings.json");
    fs::write(
        &findings,
        serde_json::to_vec_pretty(&json!({
            "schemaVersion": 1,
            "semanticReviewCompleted": true,
            "checksRun": ["hidden-actor"],
            "findings": [{
                "findingId": "reader-1",
                "axis": "readerEffort",
                "checkId": "hidden-actor",
                "summary": "Name the actor's role.",
                "readerConsequence": "The reader cannot identify the actor clearly.",
                "evidence": {
                    "sourcePath": "guide.md",
                    "quote": "The worker publishes decisions.",
                    "startLine": 1,
                    "endLine": 1,
                    "startColumn": 1,
                    "endColumn": 31
                },
                "actionable": true,
                "rejectionLevel": true
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let validate = binary()
        .args(["doc-audit", "validate-findings", "--state-directory"])
        .arg(&state)
        .args(["--findings"])
        .arg(&findings)
        .output()
        .unwrap();
    assert!(
        validate.status.success(),
        "{}",
        String::from_utf8_lossy(&validate.stderr)
    );
    let persisted: Value =
        serde_json::from_slice(&fs::read(state.join("audit-state.json")).unwrap()).unwrap();
    assert_eq!(persisted["findings"][0]["axis"], "readerEffort");

    let feedback = root.path().join("feedback.json");
    fs::write(
        &feedback,
        serde_json::to_vec_pretty(&json!({
            "findingId": "reader-1",
            "disposition": "confirmed-reject",
            "confirmedConsequence": "The reader cannot identify the actor clearly.",
            "rationale": "The workflow requires an explicit actor role."
        }))
        .unwrap(),
    )
    .unwrap();
    let record = binary()
        .args(["doc-audit", "record-feedback", "--state-directory"])
        .arg(&state)
        .args(["--feedback"])
        .arg(&feedback)
        .output()
        .unwrap();
    assert!(
        record.status.success(),
        "{}",
        String::from_utf8_lossy(&record.stderr)
    );
    let report_path = root.path().join("report.md");
    let report = binary()
        .args(["doc-audit", "render-report", "--state-directory"])
        .arg(&state)
        .args(["--output-path"])
        .arg(&report_path)
        .output()
        .unwrap();
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    let rendered = fs::read_to_string(report_path).unwrap();
    assert!(rendered.contains("Reject — Not understandable enough"));
}

#[test]
fn injected_run_in_dispatches_doc_audit_without_provider_boundaries() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The default is 5.").unwrap();
    let arguments = vec![
        OsString::from("ss-ai"),
        OsString::from("doc-audit"),
        OsString::from("initialize"),
        OsString::from("--state-directory"),
        root.path().join("state").into_os_string(),
        OsString::from("--file"),
        document.into_os_string(),
    ];
    let output = run_in(&arguments, &NoProcess, &NoHttp, &FixedClock, root.path()).unwrap();
    let receipt: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(receipt["stateVersion"], 2);
}

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ss-ai"))
}
