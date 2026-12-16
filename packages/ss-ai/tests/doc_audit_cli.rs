//! Provider-independent dispatch coverage for the documentation audit namespace.
#![allow(
    clippy::indexing_slicing,
    reason = "The integration assertions inspect fixed JSON fixtures"
)]

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;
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
#[cfg_attr(miri, ignore = "requires native subprocesses")]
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
    assert_eq!(receipt["stateVersion"], 3);
    assert!(receipt["semanticReviewRequired"].as_bool().unwrap());
    let initialized: Value =
        serde_json::from_slice(&fs::read(state.join("audit-state.json")).unwrap()).unwrap();
    assert_eq!(
        initialized["supportingSources"][0]["sourcePath"],
        "support.txt"
    );
    assert_eq!(initialized["checksRun"], json!([]));

    let findings = root.path().join("findings.json");
    fs::write(
        &findings,
        serde_json::to_vec_pretty(&json!([{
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
        }]))
        .unwrap(),
    )
    .unwrap();
    let validate = binary()
        .args(["doc-audit", "validate-findings", "--state-directory"])
        .arg(&state)
        .args(["--findings-path"])
        .arg(&findings)
        .args(["--semantic-review-completed"])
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
    assert_eq!(persisted["checksRun"], json!(["hidden-actor"]));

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
        .args(["--feedback-path"])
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
    assert!(rendered.contains("Checks run: hidden-actor"));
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
    let receipt = run_in(&arguments, &NoProcess, &NoHttp, &FixedClock, root.path()).unwrap();
    let receipt: Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(receipt["stateVersion"], 3);
}

#[test]
fn initialize_rejects_options_from_the_other_input_mode() {
    let root = TempDir::new().unwrap();
    let document = root.path().join("document.md");
    fs::write(&document, "The owner acts.").unwrap();
    for mode_arguments in [
        vec![
            "--file",
            document.to_str().unwrap(),
            "--comparison",
            "merge-base",
        ],
        vec![
            "--repository-path",
            root.path().to_str().unwrap(),
            "--base",
            "main",
            "--head",
            "feature",
            "--label",
            "guide.md",
        ],
    ] {
        let mut arguments = vec![
            OsString::from("ss-ai"),
            OsString::from("doc-audit"),
            OsString::from("initialize"),
            OsString::from("--state-directory"),
            root.path().join("state").into_os_string(),
        ];
        arguments.extend(mode_arguments.into_iter().map(OsString::from));
        let error = run_in(&arguments, &NoProcess, &NoHttp, &FixedClock, root.path()).unwrap_err();
        assert!(error.to_string().contains("does not accept"));
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn binary_merge_base_cli_excludes_target_only_documents() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "-b", "main"]);
    git(&repository, &["config", "user.email", "audit@example.test"]);
    git(&repository, &["config", "user.name", "Audit Test"]);
    fs::write(repository.join("guide.md"), "The owner acts.\n").unwrap();
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "base"]);
    let base = git_stdout(&repository, &["rev-parse", "HEAD"]);
    git(&repository, &["checkout", "-b", "feature"]);
    fs::write(repository.join("guide.md"), "The worker acts.\n").unwrap();
    git(&repository, &["commit", "-am", "feature"]);
    let head = git_stdout(&repository, &["rev-parse", "HEAD"]);
    git(&repository, &["checkout", "main"]);
    fs::write(repository.join("target.md"), "Target-only.\n").unwrap();
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "target"]);
    let target = git_stdout(&repository, &["rev-parse", "HEAD"]);
    let state = root.path().join("state");
    let output = binary()
        .args(["doc-audit", "initialize", "--state-directory"])
        .arg(&state)
        .args(["--repository-path"])
        .arg(&repository)
        .args(["--base"])
        .arg(&target)
        .args(["--head"])
        .arg(&head)
        .args(["--comparison", "merge-base"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let state: Value =
        serde_json::from_slice(&fs::read(state.join("audit-state.json")).unwrap()).unwrap();
    assert_eq!(state["comparison"]["baseRevision"], base);
    assert_eq!(state["readingUnits"].as_array().unwrap().len(), 1);
    assert_eq!(state["readingUnits"][0]["sourcePath"], "guide.md");
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn pr_cli_fetches_missing_provider_commits_from_a_bare_remote() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("source");
    let bare = root.path().join("remote.git");
    fs::create_dir_all(&source).unwrap();
    git(&source, &["init", "-b", "main"]);
    git(&source, &["config", "user.email", "audit@example.test"]);
    git(&source, &["config", "user.name", "Audit Test"]);
    fs::write(source.join("guide.md"), "The owner acts.\n").unwrap();
    git(&source, &["add", "."]);
    git(&source, &["commit", "-m", "base"]);
    let base = git_stdout(&source, &["rev-parse", "HEAD"]);
    git(&source, &["checkout", "-b", "feature"]);
    fs::write(source.join("guide.md"), "The worker acts.\n").unwrap();
    git(&source, &["commit", "-am", "head"]);
    let head = git_stdout(&source, &["rev-parse", "HEAD"]);
    git(&source, &["clone", "--bare", ".", bare.to_str().unwrap()]);

    let local = root.path().join("local");
    fs::create_dir_all(&local).unwrap();
    git(&local, &["init"]);
    git(
        &local,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/project.git",
        ],
    );
    let file_url = format!("file:///{}", bare.to_string_lossy().replace('\\', "/"));
    let rewrite_key = format!("url.{file_url}.insteadOf");
    git(
        &local,
        &[
            "config",
            &rewrite_key,
            "https://github.com/example/project.git",
        ],
    );
    let provider_record = root.path().join("provider.json");
    fs::write(
        &provider_record,
        serde_json::to_vec(&json!({
            "url": "https://github.com/example/project/pull/123",
            "number": 123,
            "baseRefOid": base,
            "headRefOid": head,
            "baseRefName": "main",
            "headRefName": "feature/docs"
        }))
        .unwrap(),
    )
    .unwrap();
    let state = root.path().join("state");

    let output = binary()
        .args(["doc-audit", "initialize", "--state-directory"])
        .arg(&state)
        .args(["--repository-path"])
        .arg(&local)
        .args(["--pr-url", "https://github.com/example/project/pull/123"])
        .args(["--provider-record-path"])
        .arg(&provider_record)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["provider"], "gitHub");
    assert_eq!(receipt["repositoryIdentity"], "github.com/example/project");
    assert_eq!(receipt["remoteName"], "origin");
    assert_eq!(receipt["baseRefName"], "main");
    assert_eq!(receipt["headRefName"], "feature/docs");
    assert!(git_stdout(&local, &["cat-file", "-t", &head]).contains("commit"));
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn cli_reports_cleanly_when_git_has_no_documentation_changes() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "-b", "main"]);
    git(&repository, &["config", "user.email", "audit@example.test"]);
    git(&repository, &["config", "user.name", "Audit Test"]);
    fs::write(repository.join("main.rs"), "fn run() -> i32 { 1 }\n").unwrap();
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "base"]);
    let base = git_stdout(&repository, &["rev-parse", "HEAD"]);
    fs::write(repository.join("main.rs"), "fn run() -> i32 { 2 }\n").unwrap();
    git(&repository, &["commit", "-am", "head"]);
    let head = git_stdout(&repository, &["rev-parse", "HEAD"]);
    let state = root.path().join("state");

    let output = binary()
        .args(["doc-audit", "initialize", "--state-directory"])
        .arg(&state)
        .args(["--repository-path"])
        .arg(&repository)
        .args(["--base"])
        .arg(base)
        .args(["--head"])
        .arg(head)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["readingUnitCount"], 0);
    assert_eq!(receipt["semanticReviewRequired"], false);

    let report = binary()
        .args(["doc-audit", "render-report", "--state-directory"])
        .arg(&state)
        .output()
        .unwrap();
    assert!(report.status.success());
    let receipt: Value = serde_json::from_slice(&report.stdout).unwrap();
    assert!(
        receipt["report"]
            .as_str()
            .unwrap()
            .contains("No documentation changes in scope.")
    );
    assert!(
        receipt["report"]
            .as_str()
            .unwrap()
            .contains("Checks run: none")
    );
}

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ss-ai"))
}

fn git(repository: &Path, arguments: &[&str]) {
    let output = isolated_git_command(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_stdout(repository: &Path, arguments: &[&str]) -> String {
    let output = isolated_git_command(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn isolated_git_command(repository: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repository)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    #[cfg(unix)]
    command.env("GIT_CONFIG_GLOBAL", "/dev/null");
    #[cfg(windows)]
    command.env("GIT_CONFIG_GLOBAL", "NUL");
    command
}
