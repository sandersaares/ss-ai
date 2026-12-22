//! Offline command-boundary checks for final review publication.
#![allow(
    clippy::indexing_slicing,
    clippy::assertions_on_result_states,
    reason = "The fixtures use known record shapes and assert rejected commands"
)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, from_slice, from_str, json, to_vec};
use ss_ai::{Clock, Http, HttpResponse, Process, ProcessOutput, SystemClock, run};
use ss_ai_review_context::evidence_hash;
use tempfile::{Builder, TempDir};

mod support;

const URL: &str = "https://github.com/owner/repo/pull/42";

/// Extracts the stable error code without treating diagnostic prose as a contract.
fn error_code(error: &str) -> &str {
    error.split_once(':').map_or(error, |(code, _)| code)
}

/// Keeps journal structure exact while replacing non-contractual error prose.
fn contractual_journal(bytes: &[u8]) -> Value {
    fn replace_messages(value: &mut Value) {
        match value {
            Value::Array(values) => {
                for value in values {
                    replace_messages(value);
                }
            }
            Value::Object(values) => {
                for (name, value) in values {
                    if (name == "message" || name.ends_with("Message"))
                        && let Value::String(message) = value
                    {
                        assert!(!message.is_empty(), "{name} must carry failure prose");
                        "<error message>".clone_into(message);
                    } else {
                        replace_messages(value);
                    }
                }
            }
            _ => {}
        }
    }

    let mut journal: Value = from_slice(bytes).unwrap();
    replace_messages(&mut journal);
    journal
}

/// Allows local Git comparisons but records and refuses all provider access.
#[derive(Default)]
struct Offline {
    provider_called: Cell<bool>,
}

impl Process for Offline {
    fn execute(&self, program: &str, arguments: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
        if program != "git" {
            self.provider_called.set(true);
            return Err(io::Error::other("offline provider boundary"));
        }
        let output = if arguments.iter().any(|arg| arg == "cat-file") {
            "commit\n"
        } else if arguments.iter().any(|arg| arg == "diff") {
            "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n context\n"
        } else {
            ".git\n"
        };
        Ok(ProcessOutput::new(true, output.as_bytes().to_vec(), vec![]))
    }
}

impl Http for Offline {
    fn send(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&[u8]>,
    ) -> Result<HttpResponse, ss_ai::HttpError> {
        self.provider_called.set(true);
        Err(ss_ai::HttpError::non_retryable(io::Error::other(
            "offline provider boundary",
        )))
    }
}

/// Keeps inputs and publication state isolated, including Unicode and spaces.
struct Fixture {
    directory: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = Builder::new().prefix("final review 雪 ").tempdir().unwrap();
        let fixture = Self { directory };
        fs::create_dir_all(fixture.path("repository 雪")).unwrap();
        let capture = capture();
        fixture.write("context 雪.json", &capture);
        fixture.write("approved 雪.json", &approved(&capture, true));
        fixture.write("diagnostics 雪.json", &json!({}));
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn write(&self, name: &str, value: &Value) {
        fs::write(self.path(name), to_vec(value).unwrap()).unwrap();
    }

    /// Uses paths relative to the process cwd without mutating global cwd.
    fn args(&self) -> Vec<OsString> {
        let cwd = env::current_dir().unwrap();
        let mut args: Vec<OsString> = ["ss-ai", "review", "publish-final-review"]
            .into_iter()
            .map(Into::into)
            .collect();
        for (option, name) in [
            ("--approved-findings-path", "approved 雪.json"),
            ("--context-path", "context 雪.json"),
            ("--cache-diagnostics-path", "diagnostics 雪.json"),
            ("--repository-path", "repository 雪"),
            ("--output-directory", "output 雪"),
        ] {
            let path = self.path(name);
            let path = path.strip_prefix(&cwd).unwrap_or(&path);
            args.push(option.into());
            args.push(path.as_os_str().to_owned());
        }
        args
    }

    fn merge_arg(&self, args: &mut Vec<OsString>) {
        args.push("--merge-approval-path".into());
        args.push(self.path("merge 雪.json").into_os_string());
    }
}

/// Provides capture evidence and immutable revisions for binding approvals.
fn capture() -> Value {
    json!({
        "schemaVersion": 4, "platform": "gitHub",
        "repositoryUrl": "https://github.com/owner/repo",
        "pullRequestUrl": URL,
        "target": {"platform":"gitHub", "collectionUrl":null, "organization":"owner",
            "project":null, "repository":"repo", "pullRequestId":42, "webUrl":URL},
        "authenticatedIdentity": {"platform":"gitHub", "id":"123", "displayName":"Reviewer",
            "uniqueName":"reviewer", "descriptor":null, "accountType":null,
            "kind":"person", "evidence":[]},
        "pullRequest": {"id":42, "title":"Review 雪", "description":null,
            "reviewedSourceCommit":"b".repeat(40), "reviewedMergeBaseCommit":"a".repeat(40),
            "isAuthoredBySelf":false},
        "reviewers":[], "revisions":[], "threads":[]
    })
}

/// Represents audited findings bound to exactly this capture.
fn approved(context: &Value, with_finding: bool) -> Value {
    let findings = if with_finding {
        json!([{"schemaVersion":1, "id":"F", "sourceFindingIds":["F"], "origin":"reviewer",
            "title":"Finding 雪", "description":"Problem", "reasoning":"Reason",
            "consequence":"Impact", "recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/lib.rs"}}])
    } else {
        json!([])
    };
    json!({"schemaVersion":2, "target":context["target"],
        "reviewedSourceCommit":context["pullRequest"]["reviewedSourceCommit"],
        "reviewedMergeBaseCommit":context["pullRequest"]["reviewedMergeBaseCommit"],
        "reviewedContextHash":evidence_hash(context).unwrap(), "findings":findings})
}

/// Builds an independent merge decision for the captured pull request.
fn merge(approve: bool) -> Value {
    json!({"schemaVersion":1, "pullRequestUrl":URL, "approveMerge":approve,
        "approvedSourceCommit":"b".repeat(40)})
}

/// Produces a schema-current discarded journal through the real transaction.
fn discarded_publication_bytes(fixture: &Fixture) -> Vec<u8> {
    let args = publication_args(fixture, "github");
    let mut provider = PublicationProvider::new("github", false);
    provider.fail_github_finding = true;
    _ = run(&args, &provider, &provider, &FixedClock).unwrap_err();
    fs::read(fixture.path("output 雪/publication-result.json")).unwrap()
}

/// Rejects invalid local inputs before crossing either provider boundary.
fn reject(args: &[OsString], case: &str) {
    let offline = Offline::default();
    let result = run(args, &offline, &offline, &SystemClock::default());
    assert!(
        result.is_err(),
        "{case}: expected rejection, got {result:?}"
    );
    assert!(
        !offline.provider_called.get(),
        "{case}: contacted a provider"
    );
}

/// Verifies that a complete fixture can reach the deliberately blocked provider.
fn reaches_provider(args: &[OsString], case: &str) {
    let offline = Offline::default();
    let result = run(args, &offline, &offline, &SystemClock::default());
    assert!(result.is_err(), "{case}: provider must refuse access");
    assert!(offline.provider_called.get(), "{case}: {result:?}");
}

/// Exercises the installed entry point with the same stack budget as other CLI tests.
fn command() -> Command {
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "ulimit -c 0; ulimit -s 768; exec \"$@\"",
            "sh",
            env!("CARGO_BIN_EXE_ss-ai"),
        ]);
        command
    }
    #[cfg(not(target_os = "linux"))]
    {
        Command::new(env!("CARGO_BIN_EXE_ss-ai"))
    }
}

/// Records successful tool exchanges for the real executable's private launchers.
struct ProcessRecording<'a> {
    provider: &'a dyn Process,
    root: PathBuf,
    next: Cell<usize>,
}

impl Process for ProcessRecording<'_> {
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        let output = self.provider.execute(program, arguments, input)?;
        assert!(output.success);
        let index = self.next.get();
        self.next.set(index.checked_add(1).unwrap());
        // Fixed-width names preserve exchange order for repeated identical requests.
        let exchange = self.root.join(format!("{index:08}"));
        fs::create_dir_all(&exchange)?;
        fs::write(exchange.join("arguments"), arguments.join("\0"))?;
        fs::write(exchange.join("input"), input)?;
        fs::write(exchange.join("stdout"), &output.stdout)?;
        fs::write(exchange.join("stderr"), &output.stderr)?;
        Ok(output)
    }

    fn isolated_git(&self, _: &Path, arguments: &[String]) -> io::Result<ProcessOutput> {
        // NativeProcess supplies the directory separately rather than adding -C.
        self.execute("git", arguments, &[])
    }
}

/// Counts native replay exchanges at the shim's nested consumption boundary.
fn consumed_exchange_count(root: &Path) -> usize {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("consumed").exists())
        .count()
}

/// Counts recorded replay exchanges, including the zero-call preflight case.
fn exchange_count(root: &Path) -> usize {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("arguments").exists())
        .count()
}

/// Reads provider-side journal samples retained by the native replay shim.
fn durable_intents(root: &Path) -> Vec<Value> {
    let mut samples = fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path().join("durable-intent");
            path.exists()
                .then(|| from_slice(&fs::read(path).unwrap()).unwrap())
        })
        .filter(|sample: &Value| {
            !sample["inFlight"].is_null() && sample["inFlight"]["operation"] != "discard"
        })
        .collect::<Vec<_>>();
    samples.sort_by_key(|sample| sample["operationIndex"].as_u64());
    samples
}

/// Installs the provider replay fixture into a private launcher directory.
fn install_replay_tools(directory: &Path) {
    fs::create_dir_all(directory).unwrap();
    for program in ["git", "gh"] {
        let destination = if cfg!(windows) {
            directory.join(format!("{program}.exe"))
        } else {
            directory.join(program)
        };
        support::write_provider_executable(&destination);
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn executable_emits_json_and_fails_after_published_follow_up_failure() {
    let fixture = Fixture::new();
    let mut provider = PublicationProvider::new("github", false);
    provider.fail_github_reopen = true;
    provider.responses["reviewThreads"]["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"]
        [0]["isResolved"] = json!(true);
    let mut args = publication_args(&fixture, "github");
    args.extend(["--now-utc", "2026-08-04T12:00:00Z"].map(OsString::from));
    let mut capture = recorded("github-expected");
    capture["threads"][0]["resolution"] = json!("resolved");
    capture["threads"][0]["rawStatus"] = json!("resolved");
    fixture.write("context 雪.json", &capture);
    let mut document = approved(&capture, true);
    document["findings"][0]["followUp"] = json!({"threadId":"PRRT_1","commentId":"PRRC_1"});
    fixture.write("approved 雪.json", &document);

    // Generate exchanges through the ordinary publication pipeline, then replay
    // the same inputs through main to cover its stdout and exit-status contract.
    let recording = ProcessRecording {
        provider: &provider,
        root: fixture.path("exchanges"),
        next: Cell::new(0),
    };
    let result: Value = from_str(&run(&args, &recording, &provider, &FixedClock).unwrap()).unwrap();
    assert_eq!(result["status"], "publishedWithFollowUpFailure", "{result}");
    assert_eq!(
        *provider.writes.borrow(),
        ["start", "reply", "complete", "reopen"]
    );
    fs::remove_file(fixture.path("output 雪/publication-result.json")).unwrap();
    let tools = fixture.path("tools");
    install_replay_tools(&tools);
    let output = command()
        .env("PATH", &tools)
        .env("FIXTURE_PROCESS_REPLAY", &recording.root)
        .args(&args[1..])
        .output()
        .unwrap();
    assert!(
        output.status.code().is_some_and(|code| code != 0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outcome: Value = from_slice(&output.stdout).unwrap();
    assert_eq!(outcome["status"], "publishedWithFollowUpFailure");
    assert_eq!(outcome["publishedFindingCount"], 1);
    assert_eq!(
        consumed_exchange_count(&recording.root),
        exchange_count(&recording.root)
    );
    assert_eq!(
        fs::read_dir(recording.root.join("calls")).unwrap().count(),
        exchange_count(&recording.root)
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn executable_dispatches_on_a_bounded_stack() {
    let fixture = Fixture::new();
    let output = command()
        .current_dir(fixture.directory.path())
        .env("PATH", fixture.directory.path())
        .args(["review", "publish-final-review", "--help"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).unwrap();
    for option in [
        "--approved-findings-path",
        "--context-path",
        "--cache-diagnostics-path",
        "--repository-path",
        "--output-directory",
        "--merge-approval-path",
        "--discard-pending-review",
        "--resume-discarded-publication",
        "--publish-to-closed-pull-request",
        "--tenant",
    ] {
        assert!(help.contains(option), "missing {option}: {help}");
    }
    fs::remove_file(fixture.path("approved 雪.json")).unwrap();
    let output = command()
        .current_dir(fixture.directory.path())
        .env("PATH", fixture.directory.path())
        .args([
            "review",
            "publish-final-review",
            "--approved-findings-path",
            "approved 雪.json",
            "--context-path",
            "context 雪.json",
            "--cache-diagnostics-path",
            "diagnostics 雪.json",
            "--repository-path",
            "repository 雪",
            "--output-directory",
            "output 雪",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.status.code().is_some());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .to_lowercase()
            .contains("approved"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    fs::write(fixture.path("approved 雪.json"), b"{").unwrap();
    let output = command()
        .current_dir(fixture.directory.path())
        .env("PATH", fixture.directory.path())
        .args([
            "review",
            "publish-final-review",
            "--approved-findings-path=approved 雪.json",
            "--context-path=context 雪.json",
            "--cache-diagnostics-path=diagnostics 雪.json",
            "--repository-path=repository 雪",
            "--output-directory=native preflight",
            "--discard-pending-review",
            "--publish-to-closed-pull-request",
            "--merge-approval-path=merge approval 雪.json",
            "--tenant=tenant name",
            "--now-utc=2026-03-12T08:11:12Z",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("unexpected argument"));
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
#[cfg_attr(mutants, ignore = "mutated native subprocesses may block")]
fn tracker_publication_dispatches_on_a_bounded_stack() {
    let fixture = Fixture::new();
    let output = command()
        .current_dir(fixture.directory.path())
        .env("PATH", fixture.directory.path())
        .args(["review", "publish-tracker-items", "--help"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).unwrap();
    for option in [
        "--url",
        "--platform",
        "--organization",
        "--project",
        "--repository",
        "--approved-findings-path",
        "--context-path",
        "--cache-diagnostics-path",
        "--output-directory",
        "--work-item-type",
        "--area-path",
        "--description-field",
        "--parent-work-item-id",
        "--accept-stored-rewrite",
        "--accept-work-item-id",
        "--accept-expected-body-hash",
        "--accept-stored-body-hash",
        "--tenant",
    ] {
        assert!(help.contains(option), "missing {option}: {help}");
    }
}

#[test]
fn valid_records_reach_only_the_offline_provider() {
    let fixture = Fixture::new();
    reaches_provider(&fixture.args(), "finding without merge approval");
    fixture.write("merge 雪.json", &merge(false));
    let mut args = fixture.args();
    fixture.merge_arg(&mut args);
    args.extend(
        [
            "--discard-pending-review",
            "--publish-to-closed-pull-request",
            "--tenant",
            "tenant",
        ]
        .into_iter()
        .map(OsString::from),
    );
    reaches_provider(&args, "finding with a negative merge decision and options");
    fixture.write("approved 雪.json", &approved(&capture(), false));
    fixture.write("merge 雪.json", &merge(true));
    let mut args = fixture.args();
    fixture.merge_arg(&mut args);
    reaches_provider(&args, "empty finding set with merge approval");
}

#[test]
fn missing_and_malformed_local_inputs_never_reach_a_provider() {
    for name in ["context 雪.json", "approved 雪.json", "diagnostics 雪.json"] {
        let fixture = Fixture::new();
        fs::remove_file(fixture.path(name)).unwrap();
        reject(&fixture.args(), &format!("missing {name}"));
        for bytes in [b"".as_slice(), b"{", b"null", b"1", b"[]"] {
            fs::write(fixture.path(name), bytes).unwrap();
            reject(&fixture.args(), &format!("malformed {name}: {bytes:?}"));
        }
    }
    let fixture = Fixture::new();
    let mut args = fixture.args();
    fixture.merge_arg(&mut args);
    reject(&args, "missing merge decision");
    for bytes in [b"".as_slice(), b"{", b"null", b"true", b"[]", b"{}"] {
        fs::write(fixture.path("merge 雪.json"), bytes).unwrap();
        reject(&args, &format!("malformed merge decision: {bytes:?}"));
    }
    let mut decision = merge(true);
    decision["approveMerge"] = json!("true");
    fixture.write("merge 雪.json", &decision);
    reject(&args, "merge decision with a non-boolean approval");
}

#[test]
fn malformed_record_fields_never_reach_a_provider() {
    let fixture = Fixture::new();
    for findings in [json!(null), json!("finding"), json!({}), json!([{}])] {
        let mut document = approved(&capture(), true);
        document["findings"] = findings;
        fixture.write("approved 雪.json", &document);
        reject(&fixture.args(), "malformed findings");
    }
    fixture.write("approved 雪.json", &approved(&capture(), true));
    fixture.write(
        "diagnostics 雪.json",
        &json!({"userInstructionFileCount":-1}),
    );
    reject(&fixture.args(), "malformed diagnostics field");
    fixture.write("diagnostics 雪.json", &json!({}));
    fs::write(fixture.path("context 雪.json.authorship.json"), b"{").unwrap();
    reject(&fixture.args(), "malformed capture sidecar");
}

#[test]
fn stale_records_and_mismatched_target_never_reach_a_provider() {
    let fixture = Fixture::new();
    let mut stale = approved(&capture(), true);
    stale["reviewedContextHash"] = json!("0".repeat(64));
    fixture.write("approved 雪.json", &stale);
    reject(&fixture.args(), "stale capture hash");
    stale = approved(&capture(), true);
    stale["reviewedSourceCommit"] = json!("c".repeat(40));
    fixture.write("approved 雪.json", &stale);
    reject(&fixture.args(), "stale reviewed commit");
    let mut mismatched = approved(&capture(), true);
    mismatched["target"]["repository"] = json!("other");
    fixture.write("approved 雪.json", &mismatched);
    let offline = Offline::default();
    let error = run(&fixture.args(), &offline, &offline, &SystemClock::default()).unwrap_err();
    assert!(!offline.provider_called.get());
    assert_eq!(
        ss_ai::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        !fixture.path("output 雪/publication-result.json").exists(),
        "different requested pull request must not publish"
    );

    fixture.write("approved 雪.json", &approved(&capture(), false));
    let mut args = fixture.args();
    fixture.merge_arg(&mut args);
    let mut stale_merge = merge(true);
    stale_merge["approvedSourceCommit"] = json!("c".repeat(40));
    fixture.write("merge 雪.json", &stale_merge);
    reject(&args, "stale merge approval");
    stale_merge = merge(true);
    stale_merge["pullRequestUrl"] = json!("https://github.com/owner/repo/pull/43");
    fixture.write("merge 雪.json", &stale_merge);
    reject(&args, "merge approval for another pull request");

    let mut own_capture = capture();
    own_capture["pullRequest"]["isAuthoredBySelf"] = json!(true);
    fixture.write("context 雪.json", &own_capture);
    fixture.write("approved 雪.json", &approved(&own_capture, false));
    fixture.write("merge 雪.json", &merge(true));
    reject(&args, "self-authored pull request");
}

#[test]
fn resuming_discarded_draft_archives_the_prior_journal_and_publishes_again() {
    let fixture = Fixture::new();
    let mut args = publication_args(&fixture, "github");
    let prior = discarded_publication_bytes(&fixture);
    let result_path = fixture.path("output 雪/publication-result.json");
    fs::create_dir_all(result_path.parent().unwrap()).unwrap();
    fs::write(&result_path, &prior).unwrap();
    args.extend(
        [
            "--resume-discarded-publication",
            "--now-utc",
            "2026-08-04T12:00:00Z",
        ]
        .into_iter()
        .map(OsString::from),
    );
    let provider = PublicationProvider::new("github", false);
    let result: Value = from_str(&run(&args, &provider, &provider, &FixedClock).unwrap()).unwrap();
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(*provider.writes.borrow(), ["start", "finding", "complete"]);
    let archive_path = PathBuf::from(result["recoveryArchivePath"].as_str().unwrap());
    assert_eq!(fs::read(&archive_path).unwrap(), prior);
    let current: Value = from_slice(&fs::read(&result_path).unwrap()).unwrap();
    assert_eq!(current["status"], "succeeded");

    // A second recovery with the same timestamp and a UTF-8 BOM allocates a distinct
    // sibling archive and preserves the BOM verbatim without overwriting the first archive.
    let mut prior_with_bom = vec![0xef, 0xbb, 0xbf];
    prior_with_bom.extend_from_slice(&prior);
    fs::write(&result_path, &prior_with_bom).unwrap();
    let second_provider = PublicationProvider::new("github", false);
    let second: Value =
        from_str(&run(&args, &second_provider, &second_provider, &FixedClock).unwrap()).unwrap();
    assert_eq!(second["status"], "succeeded", "{second}");
    let second_archive = PathBuf::from(second["recoveryArchivePath"].as_str().unwrap());
    assert_ne!(second_archive, archive_path);
    assert_eq!(fs::read(&archive_path).unwrap(), prior);
    assert_eq!(fs::read(&second_archive).unwrap(), prior_with_bom);
}

#[test]
fn combining_resume_discarded_publication_with_discard_pending_review_is_rejected() {
    let fixture = Fixture::new();
    let mut args = publication_args(&fixture, "github");
    let prior = discarded_publication_bytes(&fixture);
    let result_path = fixture.path("output 雪/publication-result.json");
    fs::create_dir_all(result_path.parent().unwrap()).unwrap();
    fs::write(&result_path, &prior).unwrap();
    args.extend(
        ["--resume-discarded-publication", "--discard-pending-review"]
            .into_iter()
            .map(OsString::from),
    );
    let offline = Offline::default();
    let error = run(&args, &offline, &offline, &FixedClock).unwrap_err();
    assert!(!offline.provider_called.get(), "contacted a provider");
    assert_eq!(
        ss_ai::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&result_path).unwrap(), prior);
}

#[test]
fn pending_resume_cannot_be_combined_with_other_recovery_options() {
    for other in ["--discard-pending-review", "--resume-discarded-publication"] {
        let fixture = Fixture::new();
        let mut args = publication_args(&fixture, "github");
        fs::create_dir_all(fixture.path("output 雪")).unwrap();
        args.extend(
            ["--resume-pending-publication", other]
                .into_iter()
                .map(OsString::from),
        );
        reject(&args, "combined pending recovery options");
    }
}

#[test]
fn resuming_without_a_prior_journal_is_rejected_before_provider_access() {
    let fixture = Fixture::new();
    let mut args = publication_args(&fixture, "github");
    fs::create_dir_all(fixture.path("output 雪")).unwrap();
    args.push(OsString::from("--resume-discarded-publication"));
    reject(&args, "resume without a prior publication journal");
}

#[test]
fn resuming_does_not_create_a_missing_output_directory() {
    let fixture = Fixture::new();
    let mut args = publication_args(&fixture, "github");
    args.push(OsString::from("--resume-discarded-publication"));
    let output = fixture.path("output 雪");

    let offline = Offline::default();
    let error = run(&args, &offline, &offline, &SystemClock::default()).unwrap_err();

    assert!(!offline.provider_called.get(), "contacted a provider");
    assert_eq!(
        ss_ai::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(error_code(&error.to_string()), "invalidInput");
    assert!(!output.exists());
}

#[test]
fn resumed_provider_failure_preserves_prior_journal_and_reports_archive_path() {
    let fixture = Fixture::new();
    let mut args = publication_args(&fixture, "github");
    let prior = discarded_publication_bytes(&fixture);
    let output_dir = fixture.path("output 雪");
    let result_path = output_dir.join("publication-result.json");
    fs::create_dir_all(&output_dir).unwrap();
    fs::write(&result_path, &prior).unwrap();
    args.extend(
        [
            "--resume-discarded-publication",
            "--now-utc",
            "2026-08-04T12:00:00Z",
        ]
        .into_iter()
        .map(OsString::from),
    );
    let provider = PublicationProvider::new("github", true);
    let error = run(&args, &provider, &provider, &FixedClock).unwrap_err();
    let expected_archive =
        output_dir.join("publication-result-recovered-2026-08-04T12-00-00Z.json");
    assert!(
        error
            .to_string()
            .contains(&expected_archive.to_string_lossy().into_owned()),
        "error should name the preserved archive path: {error}"
    );
    assert_eq!(fs::read(&expected_archive).unwrap(), prior);
}

#[cfg(unix)]
#[test]
fn recovery_archive_allocation_skips_dangling_symlink_slot() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let mut args = publication_args(&fixture, "github");
    let prior = discarded_publication_bytes(&fixture);
    let output_dir = fixture.path("output 雪");
    let result_path = output_dir.join("publication-result.json");
    fs::create_dir_all(&output_dir).unwrap();
    fs::write(&result_path, &prior).unwrap();
    let occupied_slot = output_dir.join("publication-result-recovered-2026-08-04T12-00-00Z.json");
    let missing_target = output_dir.join("missing-target.json");
    symlink(&missing_target, &occupied_slot).unwrap();
    args.extend(
        [
            "--resume-discarded-publication",
            "--now-utc",
            "2026-08-04T12:00:00Z",
        ]
        .into_iter()
        .map(OsString::from),
    );
    let provider = PublicationProvider::new("github", false);
    let result: Value = from_str(&run(&args, &provider, &provider, &FixedClock).unwrap()).unwrap();
    assert_eq!(result["status"], "succeeded", "{result}");
    let archive_path = PathBuf::from(result["recoveryArchivePath"].as_str().unwrap());
    assert_ne!(archive_path, occupied_slot);
    assert!(
        fs::symlink_metadata(&occupied_slot)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&archive_path).unwrap(), prior);
}

#[test]
fn preflight_failure_during_resume_does_not_archive_the_prior_journal() {
    let fixture = Fixture::new();
    let mut args = publication_args(&fixture, "github");
    let prior = discarded_publication_bytes(&fixture);
    let output_dir = fixture.path("output 雪");
    let result_path = output_dir.join("publication-result.json");
    fs::create_dir_all(&output_dir).unwrap();
    fs::write(&result_path, &prior).unwrap();
    args.extend(
        [
            "--resume-discarded-publication",
            "--now-utc",
            "2026-08-04T12:00:00Z",
        ]
        .into_iter()
        .map(OsString::from),
    );
    let offline = Offline::default();
    _ = run(&args, &offline, &offline, &FixedClock).unwrap_err();
    assert_eq!(fs::read(&result_path).unwrap(), prior);
    let archives: Vec<_> = fs::read_dir(&output_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("publication-result-recovered-")
        })
        .collect();
    assert!(archives.is_empty(), "unexpected archives: {archives:?}");
}

#[test]
fn publication_options_do_not_authorize_an_empty_review() {
    let fixture = Fixture::new();
    fixture.write("approved 雪.json", &approved(&capture(), false));
    for options in [
        &[][..],
        &["--discard-pending-review"][..],
        &["--publish-to-closed-pull-request"][..],
        &[
            "--discard-pending-review",
            "--publish-to-closed-pull-request",
        ][..],
    ] {
        let mut args = fixture.args();
        args.extend(options.iter().map(OsString::from));
        reject(&args, &format!("no merge decision: {options:?}"));
        fixture.write("merge 雪.json", &merge(false));
        fixture.merge_arg(&mut args);
        reject(&args, &format!("negative merge decision: {options:?}"));
    }
}

/// Replays captured provider evidence and records publication effects in memory.
struct PublicationProvider {
    responses: Value,
    github: bool,
    finding: RefCell<Option<String>>,
    ado_findings: RefCell<Vec<String>>,
    ado_replies: RefCell<Vec<String>>,
    summary: RefCell<Option<String>>,
    writes: RefCell<Vec<String>>,
    readbacks: RefCell<Vec<String>>,
    approval_expected: Cell<bool>,
    approval_written: Cell<bool>,
    reverse_replies: Cell<bool>,
    bad_ado_readback: Cell<Option<&'static str>>,
    fail_reopen: Cell<bool>,
    fail_summary: Cell<bool>,
    journal_path: RefCell<Option<PathBuf>>,
    journal_snapshots: RefCell<Vec<Value>>,
    fail_final_readback: bool,
    pending_review: Cell<bool>,
    stale_live_commit: Cell<bool>,
    pull_request_reads: Cell<usize>,
    fail_github_reopen: bool,
    fail_github_submission_with_502: Cell<bool>,
    fail_github_start_rate_limit_once: Cell<bool>,
    fail_github_discard_rate_limit_once: Cell<bool>,
    fail_github_finding: bool,
    github_follow_up: Cell<bool>,
    github_thread_resolved: Cell<bool>,
}

impl PublicationProvider {
    fn new(name: &str, fail_final_readback: bool) -> Self {
        let fixture = recorded(name);
        Self {
            responses: fixture["responses"].clone(),
            github: name == "github",
            finding: RefCell::new(None),
            ado_findings: RefCell::new(Vec::new()),
            ado_replies: RefCell::new(Vec::new()),
            summary: RefCell::new(None),
            writes: RefCell::new(Vec::new()),
            readbacks: RefCell::new(Vec::new()),
            approval_expected: Cell::new(false),
            approval_written: Cell::new(false),
            reverse_replies: Cell::new(false),
            bad_ado_readback: Cell::new(None),
            fail_reopen: Cell::new(false),
            fail_summary: Cell::new(false),
            journal_path: RefCell::new(None),
            journal_snapshots: RefCell::new(Vec::new()),
            fail_final_readback,
            pending_review: Cell::new(false),
            stale_live_commit: Cell::new(false),
            pull_request_reads: Cell::new(0),
            fail_github_reopen: false,
            fail_github_submission_with_502: Cell::new(false),
            fail_github_start_rate_limit_once: Cell::new(false),
            fail_github_discard_rate_limit_once: Cell::new(false),
            fail_github_finding: false,
            github_follow_up: Cell::new(false),
            github_thread_resolved: Cell::new(false),
        }
    }

    /// Simulates an existing draft and records any explicit discard attempt.
    fn github_pending_response(&self, query: &str, variables: &Value) -> Option<Value> {
        if query.contains("states:[PENDING]") {
            let nodes = if self.pending_review.get() {
                json!([{"id":"existing-review","state":"PENDING"}])
            } else {
                json!([])
            };
            return Some(
                json!({"data":{"repository":{"pullRequest":{"reviews":{"nodes":nodes}}}}}),
            );
        }
        if query.contains("deletePullRequestReview(") {
            self.writes.borrow_mut().push("discard".into());
            return Some(json!({"data":{"deletePullRequestReview":{
                "pullRequestReview":{"id":variables["reviewId"]}}}}));
        }
        None
    }

    /// Returns review-scoped comments before and after submission for both finding kinds.
    fn github_review_response(&self) -> Value {
        let summary = self.summary.borrow();
        let submitted = summary.is_some();
        self.readbacks
            .borrow_mut()
            .push(if submitted { "completed" } else { "draft" }.into());
        let body = if submitted && self.fail_final_readback {
            "different"
        } else {
            summary.as_deref().unwrap_or("")
        };
        json!({"data":{"node":{"id":"review",
            "state":if !submitted {"PENDING"} else if self.approval_expected.get() {"APPROVED"} else {"COMMENTED"},
            "url":"https://github.com/octo/widget/pull/7#review","body":body,
            "pullRequest":{"id":"PR_7","number":7},"author":{"login":"runner"},
            "commit":{"oid":"a".repeat(40)},
            "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
            "nodes":[{"id":"comment","state":if submitted {"SUBMITTED"} else {"PENDING"},
                "path":if self.fail_github_reopen {"src/café.rs"} else {"src/lib.rs"},
                "line":if self.fail_github_reopen {5} else {2},
                "startLine":if self.fail_github_reopen {4} else {1},"subjectType":"LINE",
                "body":self.finding.borrow().as_ref().unwrap()}]}}}})
    }

    /// Recorded GitHub fixtures establish preflight evidence; writes supply later readbacks.
    fn github_response(&self, route: &str, input: &[u8]) -> Value {
        let responses = &self.responses;
        if route == "graphql" {
            let request: Value = from_slice(input).unwrap();
            let query = request["query"].as_str().unwrap();
            let variables = &request["variables"];
            if let Some(response) = self.github_pending_response(query, variables) {
                return response;
            }
            if query.contains("unresolveReviewThread(") {
                self.writes.borrow_mut().push("reopen".into());
                if self.fail_github_reopen {
                    return json!({"errors":[{"message":"Reopening refused"}]});
                }
                self.github_thread_resolved.set(false);
                return json!({"data":{"unresolveReviewThread":{"thread":{
                    "id":variables["threadId"],"isResolved":false
                }}}});
            }
            if query.contains("addPullRequestReviewThreadReply(") {
                assert_eq!(variables["threadId"], "PRRT_1");
                self.writes.borrow_mut().push("reply".into());
                self.github_follow_up.set(true);
                *self.finding.borrow_mut() = Some(variables["body"].as_str().unwrap().to_owned());
                return json!({"data":{"addPullRequestReviewThreadReply":{"comment":{"id":"comment"}}}});
            }
            if query.contains("addPullRequestReviewThread(") {
                self.writes.borrow_mut().push("finding".into());
                assert_eq!(variables["path"], "src/lib.rs");
                assert_eq!(variables["startLine"], 1);
                assert_eq!(variables["line"], 2);
                assert_eq!(variables["side"], "RIGHT");
                *self.finding.borrow_mut() = Some(variables["body"].as_str().unwrap().to_owned());
                return json!({"data":{"addPullRequestReviewThread":{"thread":{"id":"thread",
                        "comments":{"nodes":[{"id":"comment"}]}}}}});
            }
            if query.contains("addPullRequestReview(") {
                self.writes.borrow_mut().push("start".into());
                assert_eq!(variables["commitOid"], "a".repeat(40));
                return json!({"data":{"addPullRequestReview":{"pullRequestReview":{"id":"review","state":"PENDING"}}}});
            }
            if query.contains("submitPullRequestReview(") {
                self.writes.borrow_mut().push("complete".into());
                assert_eq!(
                    variables["event"],
                    if self.approval_expected.get() {
                        "APPROVE"
                    } else {
                        "COMMENT"
                    }
                );
                *self.summary.borrow_mut() = Some(variables["body"].as_str().unwrap().to_owned());
                return json!({"data":{"submitPullRequestReview":{"pullRequestReview":{
                        "id":"review","state":if self.approval_expected.get() {"APPROVED"} else {"COMMENTED"},
                        "url":"https://github.com/octo/widget/pull/7#review"}}}});
            }
            if query.contains("node(id:$reviewId)") {
                return self.github_review_response();
            }
            if query.contains("node(id:$threadId)") && query.contains("isResolved") {
                return json!({"data":{"node":{"id":variables["threadId"],
                    "isResolved":self.fail_github_reopen || self.github_thread_resolved.get(),
                    "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},
                        "nodes":[{"id":"comment"}]}
                }}});
            }
            if query.contains("nodes(ids:$threadIds)") && self.finding.borrow().is_some() {
                let id = if self.github_follow_up.get() {
                    "PRRT_1"
                } else {
                    "thread"
                };
                return json!({
                    "data": {
                        "nodes": [{
                            "id": id,
                            "diffSide": "RIGHT",
                            "subjectType": "LINE",
                            "comments": {
                                "pageInfo": {"hasNextPage": false, "endCursor": null},
                                "nodes": [{"id": "comment"}]
                            }
                        }]
                    }
                });
            }
            if query.contains("node(id:$threadId)") && self.finding.borrow().is_some() {
                return json!({"data":{"node":{"id":if self.github_follow_up.get() {"PRRT_1"} else {"thread"},
                    "diffSide":"RIGHT","subjectType":"LINE",
                    "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
                            "nodes":[{"id":"comment"}]}}}});
            }
            return if query.contains("reviewThreads(") {
                responses["reviewThreads"].clone()
            } else if query.contains("timelineItems(") {
                responses["timeline"].clone()
            } else if query.contains("reviews(") {
                responses["reviewEdits"].clone()
            } else if query.contains("comments(") {
                responses["issueEdits"].clone()
            } else {
                panic!("unexpected GraphQL request: {query}")
            };
        }
        match route {
            "user" => responses["user"].clone(),
            "repos/octo/widget/pulls/7" => {
                let mut pr = responses["pullRequest"].clone();
                pr["html_url"] = json!("https://github.com/octo/widget/pull/7");
                let reads = self.pull_request_reads.get();
                self.pull_request_reads.set(
                    reads
                        .checked_add(1)
                        .expect("test pull request reads fit in usize"),
                );
                if self.stale_live_commit.get() && reads > 0 {
                    pr["head"]["sha"] = json!("cccccccccccccccccccccccccccccccccccccccc");
                }
                pr
            }
            "repos/octo/widget/pulls/7/reviews?per_page=100" => json!([responses["reviews"]]),
            "repos/octo/widget/issues/7/comments?per_page=100" => {
                json!([responses["issueComments"]])
            }
            "repos/octo/widget/pulls/7/requested_reviewers?per_page=100" => {
                json!([responses["requestedReviewers"]])
            }
            route if route.starts_with("repos/octo/widget/compare/") => {
                responses["compare"].clone()
            }
            _ => panic!("unexpected GitHub route: {route}"),
        }
    }

    /// Simulates reopening after the review's readback has completed.
    fn ado_reopen(&self, body: Option<&[u8]>) -> HttpResponse {
        let request: Value = from_slice(body.unwrap()).unwrap();
        assert_eq!(request["status"], "active");
        self.writes.borrow_mut().push("reopen".into());
        if self.fail_reopen.get() {
            return HttpResponse::new(400, BTreeMap::new(), b"refused".to_vec());
        }
        HttpResponse::new(
            200,
            BTreeMap::new(),
            to_vec(&json!({"id":101,"status":"active"})).unwrap(),
        )
    }

    /// Builds a thread-grouped response without imposing cross-thread ordering.
    fn ado_threads(&self) -> Value {
        let mut threads = self.responses["threads"]["value"]
            .as_array()
            .unwrap()
            .clone();
        let replies = self.ado_replies.borrow();
        let mut comments = replies
            .iter()
            .enumerate()
            .map(|(index, content)| json!({"id":index.checked_add(3).unwrap(),"content":content}))
            .collect::<Vec<_>>();
        if self.reverse_replies.get() {
            comments.reverse();
        }
        threads[0]["comments"]
            .as_array_mut()
            .unwrap()
            .extend(comments);
        let findings = self.ado_findings.borrow();
        if !findings.is_empty() {
            self.readbacks.borrow_mut().push(
                if self.summary.borrow().is_some() {
                    "completed"
                } else {
                    "finding"
                }
                .into(),
            );
            // Existing threads precede new threads in this listing, even
            // though the CLI publishes new threads before follow-ups.
            let stage = if self.summary.borrow().is_some() {
                "completed"
            } else {
                "finding"
            };
            if self.bad_ado_readback.get() != Some(stage) {
                for (index, finding) in findings.iter().enumerate().rev() {
                    threads.push(json!({"id":index.checked_add(201).unwrap(),
                        "threadContext":{"filePath":"/src/lib.rs",
                        "rightFileStart":{"line":1,"offset":1},"rightFileEnd":{"line":2,"offset":2}},
                        "status":"active","comments":[{"id":1,"content":finding}]}));
                }
            }
        }
        if self.bad_ado_readback.get() != Some("summary")
            && let Some(summary) = self.summary.borrow().as_ref()
        {
            threads.push(json!({"id":300,"status":"closed",
                "comments":[{"id":1,"content":summary}]}));
        }
        json!({"count":threads.len(),"value":threads})
    }
}

impl Process for PublicationProvider {
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        if program == "git" {
            return Offline::default().execute(program, arguments, input);
        }
        if program == "az" {
            assert!(!self.github);
            assert_eq!(&arguments[..2], ["account", "get-access-token"]);
            return Ok(ProcessOutput::new(true, b"fixture-token".to_vec(), vec![]));
        }
        assert!(self.github);
        assert_eq!(program, "gh");
        assert_eq!(arguments[0], "api");
        let response = self.github_response(&arguments[1], input);
        if self.fail_github_start_rate_limit_once.get() && arguments[1] == "graphql" {
            let request: Value = from_slice(input).unwrap();
            if request["query"]
                .as_str()
                .is_some_and(|query| query.contains("addPullRequestReview("))
                && self.fail_github_start_rate_limit_once.replace(false)
            {
                return Ok(ProcessOutput::new(
                    false,
                    br#"HTTP/2 403

{"data":{"addPullRequestReview":null},"errors":[{"path":["addPullRequestReview"],"type":"UNPROCESSABLE","message":"was submitted too quickly"}]}"#
                        .to_vec(),
                    Vec::new(),
                ));
            }
        }
        if self.fail_github_submission_with_502.get() && arguments[1] == "graphql" {
            let request: Value = from_slice(input).unwrap();
            if request["query"]
                .as_str()
                .is_some_and(|query| query.contains("submitPullRequestReview("))
            {
                return Ok(ProcessOutput::new(
                    false,
                    b"HTTP/2 502\n\n{\"message\":\"Bad Gateway\"}".to_vec(),
                    Vec::new(),
                ));
            }
        }
        if self.fail_github_discard_rate_limit_once.get() && arguments[1] == "graphql" {
            let request: Value = from_slice(input).unwrap();
            if request["query"]
                .as_str()
                .is_some_and(|query| query.contains("deletePullRequestReview("))
                && self.fail_github_discard_rate_limit_once.replace(false)
            {
                return Ok(ProcessOutput::new(
                    false,
                    br#"HTTP/2 429

{"data":{"deletePullRequestReview":null},"errors":[{"type":"RATE_LIMITED","message":"rate limit"}]}"#
                        .to_vec(),
                    Vec::new(),
                ));
            }
        }
        if self.fail_github_finding && arguments[1] == "graphql" {
            let request: Value = from_slice(input).unwrap();
            if request["query"]
                .as_str()
                .is_some_and(|query| query.contains("addPullRequestReviewThread("))
            {
                return Ok(ProcessOutput::new(
                    false,
                    b"HTTP/2 403\n\n{\"message\":\"Forbidden\"}".to_vec(),
                    Vec::new(),
                ));
            }
        }
        Ok(ProcessOutput::new(true, to_vec(&response).unwrap(), vec![]))
    }
}

impl Http for PublicationProvider {
    fn send(
        &self,
        method: &str,
        url: &str,
        token: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, ss_ai::HttpError> {
        assert!(!self.github, "GitHub must not use ADO HTTP");
        assert_eq!(token, "fixture-token");
        if method != "GET"
            && let Some(path) = self.journal_path.borrow().as_ref()
        {
            let record = from_slice(&fs::read(path).unwrap()).unwrap();
            self.journal_snapshots.borrow_mut().push(record);
        }
        if method == "PATCH" && url.contains("/threads/101?") {
            return Ok(self.ado_reopen(body));
        }
        let responses = &self.responses;
        let response = if method == "PUT" && url.contains("/reviewers/runner?") {
            assert!(self.approval_expected.get());
            let request: Value = from_slice(body.unwrap()).unwrap();
            assert_eq!(request, json!({"id":"runner","vote":10,"isRequired":false}));
            self.writes.borrow_mut().push("approval".into());
            self.approval_written.set(true);
            request
        } else if method == "POST" && url.contains("/threads/101/comments?") {
            let request: Value = from_slice(body.unwrap()).unwrap();
            assert_eq!(request["parentCommentId"], 1);
            let content = request["content"].as_str().unwrap().to_owned();
            let mut replies = self.ado_replies.borrow_mut();
            let id = replies.len().checked_add(3).unwrap();
            replies.push(content);
            self.writes.borrow_mut().push("reply".into());
            json!({"id":id})
        } else if method == "POST" && url.contains("/threads?") {
            let request: Value = from_slice(body.unwrap()).unwrap();
            let content = request["comments"][0]["content"]
                .as_str()
                .unwrap()
                .to_owned();
            if request.get("threadContext").is_some() {
                assert_eq!(request["threadContext"]["filePath"], "/src/lib.rs");
                assert_eq!(request["threadContext"]["rightFileStart"]["line"], 1);
                assert_eq!(request["threadContext"]["rightFileEnd"]["line"], 2);
                assert_eq!(request["pullRequestThreadContext"]["changeTrackingId"], 17);
                self.writes.borrow_mut().push("finding".into());
                *self.finding.borrow_mut() = Some(content.clone());
                let mut findings = self.ado_findings.borrow_mut();
                let id = findings.len().checked_add(201).unwrap();
                findings.push(content);
                json!({"id":id,"comments":[{"id":1}]})
            } else {
                self.writes.borrow_mut().push("summary".into());
                if self.fail_summary.get() {
                    return Ok(HttpResponse::new(500, BTreeMap::new(), b"refused".to_vec()));
                }
                *self.summary.borrow_mut() = Some(content);
                json!({"id":300,"comments":[{"id":1}]})
            }
        } else {
            assert_eq!(method, "GET", "unexpected request: {url}");
            assert!(body.is_none());
            if url.contains("_apis/connectionData") {
                responses["connectionData"].clone()
            } else if url.contains("/reviewers/runner?") {
                assert!(self.approval_written.get());
                self.readbacks.borrow_mut().push("approval".into());
                json!({"id":"runner","vote":10,"isRequired":false})
            } else if url.contains("/iterations/2/changes?") {
                json!({"changeEntries":[{"item":{"path":"/src/lib.rs"},"changeTrackingId":17}]})
            } else if url.contains("/iterations?") {
                responses["iterations"].clone()
            } else if url.contains("/reviewers?") {
                responses["reviewers"].clone()
            } else if url.contains("/threads?") {
                self.ado_threads()
            } else if url.contains("/pullRequests/4242?") {
                responses["pullRequest"].clone()
            } else {
                panic!("unexpected ADO URL: {url}")
            }
        };
        Ok(HttpResponse::new(
            200,
            BTreeMap::new(),
            to_vec(&response).unwrap(),
        ))
    }
}

/// Avoids wall-clock waits while exercising the same injected clock boundary.
struct FixedClock;
impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        "2026-08-04T12:00:00Z".parse().unwrap()
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        Ok(())
    }
}

/// Records every fake delay while keeping CLI recovery tests instantaneous.
#[derive(Default)]
struct RecordingClock {
    waits: RefCell<Vec<Duration>>,
}

impl Clock for RecordingClock {
    fn now(&self) -> Timestamp {
        "2026-08-04T12:00:00Z".parse().unwrap()
    }

    fn wait(&self, duration: Duration) -> Result<(), AppError> {
        self.waits.borrow_mut().push(duration);
        Ok(())
    }
}

/// Reads the same immutable provider captures used by the capture parity tests.
fn recorded(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/ss-review-native-capture")
        .join(format!("{name}.json"));
    from_slice(&fs::read(path).unwrap()).unwrap()
}

/// Binds the finding to a recorded capture and its provider URL.
fn publication_args(fixture: &Fixture, name: &str) -> Vec<OsString> {
    let capture = recorded(&format!("{name}-expected"));
    fixture.write("context 雪.json", &capture);
    let mut document = approved(&capture, true);
    document["findings"][0]["anchor"] =
        json!({"kind":"line","path":"src/lib.rs","startLine":1,"endLine":2,"side":"right"});
    fixture.write("approved 雪.json", &document);
    fixture.args()
}

/// Adds a commit-bound user decision to the recorded capture's command.
fn authorize(fixture: &Fixture, args: &mut Vec<OsString>, name: &str) {
    let capture = recorded(&format!("{name}-expected"));
    fixture.write(
        "merge 雪.json",
        &json!({
            "schemaVersion":1, "pullRequestUrl":capture["pullRequestUrl"],
            "approveMerge":true,
            "approvedSourceCommit":capture["pullRequest"]["reviewedSourceCommit"]
        }),
    );
    fixture.merge_arg(args);
}

/// Interleaves new findings and follow-ups to exercise the publication order.
fn multi_ado_args(fixture: &Fixture) -> Vec<OsString> {
    let args = publication_args(fixture, "azure-devops");
    let mut document: Value =
        from_slice(&fs::read(fixture.path("approved 雪.json")).unwrap()).unwrap();
    let first = document["findings"][0].clone();
    let mut second = first.clone();
    second["id"] = json!("F2");
    second["sourceFindingIds"] = json!(["F2"]);
    second["title"] = json!("Second new finding");
    let reply = |id: &str| {
        let mut finding = first.clone();
        finding["id"] = json!(id);
        finding["sourceFindingIds"] = json!([id]);
        finding["title"] = json!(format!("Follow-up {id}"));
        finding["followUp"] = json!({"threadId":"101","commentId":"1"});
        finding
    };
    document["findings"] = json!([first, reply("R1"), second, reply("R2")]);
    fixture.write("approved 雪.json", &document);
    args
}

#[test]
fn stale_live_commit_or_discussion_prevents_authorized_draft_discard() {
    // Changes appear only in the live capture, after preflight accepts the audited revisions.
    for changed_evidence in ["commit", "discussion"] {
        let fixture = Fixture::new();
        let mut provider = PublicationProvider::new("github", false);
        provider.pending_review.set(true);
        let mut args = publication_args(&fixture, "github");
        args.push("--discard-pending-review".into());

        match changed_evidence {
            "commit" => provider.stale_live_commit.set(true),
            "discussion" => {
                provider.responses["reviewThreads"]["data"]["repository"]["pullRequest"]["reviewThreads"]
                    ["nodes"][0]["comments"]["nodes"][0]["body"] = json!("Changed discussion");
            }
            _ => unreachable!(),
        }

        let error = run(&args, &provider, &provider, &FixedClock).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Pull request evidence changed before publication"),
            "{error}"
        );
        assert!(provider.writes.borrow().is_empty());
        assert!(!fixture.path("output 雪/publication-result.json").exists());
    }
}

#[test]
fn github_cli_retries_a_throttled_authorized_draft_discard() {
    let fixture = Fixture::new();
    let provider = PublicationProvider::new("github", false);
    provider.pending_review.set(true);
    provider.fail_github_discard_rate_limit_once.set(true);
    let clock = RecordingClock::default();
    let mut args = publication_args(&fixture, "github");
    args.push("--discard-pending-review".into());
    let result: Value = from_str(&run(&args, &provider, &provider, &clock).unwrap()).unwrap();
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(
        provider
            .writes
            .borrow()
            .iter()
            .filter(|write| write.as_str() == "discard")
            .count(),
        2
    );
    assert!(clock.waits.borrow().contains(&Duration::from_secs(60)));
}

#[test]
fn github_cli_publishes_and_reads_back_a_draft_finding_and_summary() {
    let fixture = Fixture::new();
    let provider = PublicationProvider::new("github", false);
    let mut args = publication_args(&fixture, "github");
    args.extend(
        [
            "--discard-pending-review",
            "--publish-to-closed-pull-request",
        ]
        .map(OsString::from),
    );
    let result: Value = from_str(&run(&args, &provider, &provider, &FixedClock).unwrap()).unwrap();
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(result["publishedFindingCount"], 1);
    assert_eq!(*provider.writes.borrow(), ["start", "finding", "complete"]);
    assert_eq!(*provider.readbacks.borrow(), ["draft", "completed"]);
    assert!(
        provider
            .finding
            .borrow()
            .as_ref()
            .unwrap()
            .contains("# F: Finding 雪")
    );
    assert!(!provider.summary.borrow().as_ref().unwrap().is_empty());
}

#[test]
fn github_cli_retries_an_explicit_graphql_rate_refusal_after_waiting() {
    let fixture = Fixture::new();
    let provider = PublicationProvider::new("github", false);
    provider.fail_github_start_rate_limit_once.set(true);
    let clock = RecordingClock::default();
    let args = publication_args(&fixture, "github");
    let result: Value = from_str(&run(&args, &provider, &provider, &clock).unwrap()).unwrap();
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(
        provider
            .writes
            .borrow()
            .iter()
            .filter(|write| write.as_str() == "start")
            .count(),
        2
    );
    assert_eq!(provider.pull_request_reads.get(), 2);
    assert!(clock.waits.borrow().contains(&Duration::from_secs(60)));
    assert!(clock.waits.borrow().contains(&Duration::from_secs(4)));
}

#[test]
fn ado_cli_publishes_and_reads_back_a_finding_and_summary() {
    let fixture = Fixture::new();
    let provider = PublicationProvider::new("azure-devops", false);
    let args = publication_args(&fixture, "azure-devops");
    let result: Value = from_str(&run(&args, &provider, &provider, &FixedClock).unwrap()).unwrap();
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(result["publishedFindingCount"], 1);
    assert_eq!(*provider.writes.borrow(), ["finding", "summary"]);
    assert_eq!(*provider.readbacks.borrow(), ["finding", "completed"]);
    assert!(
        provider
            .finding
            .borrow()
            .as_ref()
            .unwrap()
            .contains("# F: Finding 雪")
    );
    assert!(!provider.summary.borrow().as_ref().unwrap().is_empty());
}

#[test]
fn ado_multiple_findings_verify_in_per_thread_order() {
    let fixture = Fixture::new();
    let provider = PublicationProvider::new("azure-devops", false);
    let args = multi_ado_args(&fixture);
    let result: Value = from_str(&run(&args, &provider, &provider, &FixedClock).unwrap()).unwrap();
    assert_eq!(result["status"], "succeeded", "{result}");
    assert_eq!(result["publishedFindingCount"], 4);
    assert_eq!(
        *provider.writes.borrow(),
        ["finding", "finding", "reply", "reply", "summary"]
    );
    assert_eq!(*provider.readbacks.borrow(), ["finding", "completed"]);
    let replies = provider.ado_replies.borrow();
    assert!(replies[0].contains("# R1: Follow-up R1"));
    assert!(replies[1].contains("# R2: Follow-up R2"));
    let bytes = fs::read(fixture.path("output 雪/publication-result.json")).unwrap();
    assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
    let journal: Value = from_slice(&bytes).unwrap();
    let operations = journal["operations"].as_array().unwrap();
    for (finding, thread, comment) in [
        ("F", "201", "1"),
        ("F2", "202", "1"),
        ("R1", "101", "3"),
        ("R2", "101", "4"),
    ] {
        let operation = operations
            .iter()
            .find(|operation| operation["findingId"] == finding)
            .unwrap();
        assert_eq!(operation["outcome"], "succeeded");
        assert_eq!(operation["threadId"], thread);
        assert_eq!(operation["commentId"], comment);
    }
}

#[test]
fn ado_reordered_replies_fail_readback_and_cannot_be_replayed() {
    let fixture = Fixture::new();
    let provider = PublicationProvider::new("azure-devops", false);
    provider.reverse_replies.set(true);
    let args = multi_ado_args(&fixture);
    _ = run(&args, &provider, &provider, &FixedClock).unwrap_err();
    assert_eq!(
        *provider.writes.borrow(),
        ["finding", "finding", "reply", "reply"]
    );
    let offline = Offline::default();
    run(&args, &offline, &offline, &FixedClock).unwrap_err();
    assert!(!offline.provider_called.get());
}

#[test]
fn ado_missing_findings_or_summary_refuse_completion_and_replay() {
    for stage in ["finding", "completed", "summary"] {
        let fixture = Fixture::new();
        let provider = PublicationProvider::new("azure-devops", false);
        provider.bad_ado_readback.set(Some(stage));
        let args = publication_args(&fixture, "azure-devops");
        _ = run(&args, &provider, &provider, &FixedClock).unwrap_err();
        assert_eq!(
            *provider.writes.borrow(),
            if stage == "finding" {
                vec!["finding"]
            } else {
                vec!["finding", "summary"]
            },
            "{stage}"
        );
        let offline = Offline::default();
        _ = run(&args, &offline, &offline, &FixedClock).unwrap_err();
        assert!(!offline.provider_called.get(), "{stage}");
    }
}

#[test]
fn ado_journals_intent_before_each_write_and_preserves_partial_receipts() {
    for fail_summary in [false, true] {
        let fixture = Fixture::new();
        let provider = PublicationProvider::new("azure-devops", false);
        *provider.journal_path.borrow_mut() =
            Some(fixture.path("output 雪/publication-result.json"));
        provider.fail_summary.set(fail_summary);
        let args = multi_ado_args(&fixture);
        let result = run(&args, &provider, &provider, &FixedClock);
        assert_eq!(result.is_err(), fail_summary);
        assert_eq!(
            *provider.writes.borrow(),
            ["finding", "finding", "reply", "reply", "summary"]
        );
        let snapshots = provider.journal_snapshots.borrow();
        assert_eq!(snapshots.len(), 5);
        for snapshot in snapshots.iter() {
            let batch_index =
                usize::try_from(snapshot["inFlight"]["batchIndex"].as_u64().unwrap()).unwrap();
            let index = usize::try_from(snapshot["inFlight"]["index"].as_u64().unwrap()).unwrap();
            assert_eq!(
                snapshot["batches"][batch_index]["operations"][index]["outcome"],
                "ambiguous"
            );
        }
        let journal: Value =
            from_slice(&fs::read(fixture.path("output 雪/publication-result.json")).unwrap())
                .unwrap();
        let operations = journal["operations"].as_array().unwrap();
        for finding in ["F", "F2", "R1", "R2"] {
            let operation = operations
                .iter()
                .find(|operation| operation["findingId"] == finding)
                .unwrap();
            assert_eq!(operation["outcome"], "succeeded");
            assert!(
                operation["threadId"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
            );
            assert!(
                operation["commentId"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
            );
        }
        let complete = operations
            .iter()
            .find(|operation| operation["operation"] == "completeReview")
            .unwrap();
        assert_eq!(
            complete["outcome"],
            if fail_summary {
                "ambiguous"
            } else {
                "succeeded"
            }
        );
        let offline = Offline::default();
        _ = run(&args, &offline, &offline, &FixedClock).unwrap_err();
        assert!(!offline.provider_called.get());
    }
}

#[test]
fn ado_approval_without_findings_writes_only_vote_and_summary() {
    let fixture = Fixture::new();
    let provider = PublicationProvider::new("azure-devops", false);
    provider.approval_expected.set(true);
    let mut args = publication_args(&fixture, "azure-devops");
    let mut document: Value =
        from_slice(&fs::read(fixture.path("approved 雪.json")).unwrap()).unwrap();
    document["findings"] = json!([]);
    fixture.write("approved 雪.json", &document);
    authorize(&fixture, &mut args, "azure-devops");
    let result: Value = from_str(&run(&args, &provider, &provider, &FixedClock).unwrap()).unwrap();
    assert_eq!(result["status"], "succeeded");
    assert_eq!(result["publishedFindingCount"], 0);
    assert_eq!(*provider.writes.borrow(), ["approval", "summary"]);
    assert!(
        provider
            .readbacks
            .borrow()
            .iter()
            .any(|entry| entry == "approval")
    );
    assert!(!provider.summary.borrow().as_ref().unwrap().is_empty());
}

#[test]
fn ado_reopens_resolved_follow_up_only_after_verified_publication() {
    for fail in [false, true] {
        let fixture = Fixture::new();
        let mut provider = PublicationProvider::new("azure-devops", false);
        provider.responses["threads"]["value"][0]["status"] = json!("fixed");
        provider.fail_reopen.set(fail);
        let args = multi_ado_args(&fixture);
        let mut context: Value =
            from_slice(&fs::read(fixture.path("context 雪.json")).unwrap()).unwrap();
        context["threads"][0]["resolution"] = json!("resolved");
        context["threads"][0]["rawStatus"] = json!("fixed");
        fixture.write("context 雪.json", &context);
        let mut document: Value =
            from_slice(&fs::read(fixture.path("approved 雪.json")).unwrap()).unwrap();
        document["reviewedContextHash"] = json!(evidence_hash(&context).unwrap());
        fixture.write("approved 雪.json", &document);
        let result: Value =
            from_str(&run(&args, &provider, &provider, &FixedClock).unwrap()).unwrap();
        assert_eq!(
            result["status"],
            if fail {
                "publishedWithFollowUpFailure"
            } else {
                "succeeded"
            }
        );
        assert_eq!(
            *provider.writes.borrow(),
            ["finding", "finding", "reply", "reply", "summary", "reopen"]
        );
        let journal: Value =
            from_slice(&fs::read(fixture.path("output 雪/publication-result.json")).unwrap())
                .unwrap();
        assert_eq!(journal["verification"]["isPublished"], true);
        let reopens: Vec<_> = journal["operations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|operation| operation["operation"] == "reopenThread")
            .collect();
        assert_eq!(reopens.len(), 2);
        for reopen in reopens {
            assert_eq!(reopen["threadId"], "101");
            assert_eq!(reopen["outcome"], if fail { "failed" } else { "succeeded" });
        }
        let offline = Offline::default();
        _ = run(&args, &offline, &offline, &FixedClock).unwrap_err();
        assert!(!offline.provider_called.get());
    }
}

#[test]
fn cli_approval_is_read_back_for_both_providers() {
    for name in ["github", "azure-devops"] {
        let fixture = Fixture::new();
        let provider = PublicationProvider::new(name, false);
        provider.approval_expected.set(true);
        let mut args = publication_args(&fixture, name);
        authorize(&fixture, &mut args, name);
        let result: Value =
            from_str(&run(&args, &provider, &provider, &FixedClock).unwrap()).unwrap();
        assert_eq!(result["status"], "succeeded", "{name}: {result}");
        if name == "github" {
            assert_eq!(*provider.writes.borrow(), ["start", "finding", "complete"]);
            assert_eq!(*provider.readbacks.borrow(), ["draft", "completed"]);
        } else {
            assert_eq!(
                *provider.writes.borrow(),
                ["finding", "approval", "summary"]
            );
            assert!(
                provider
                    .readbacks
                    .borrow()
                    .iter()
                    .any(|entry| entry == "approval")
            );
        }
    }
}

#[test]
fn accepted_github_submission_with_failed_readback_is_not_replayed() {
    let fixture = Fixture::new();
    let provider = PublicationProvider::new("github", true);
    let args = publication_args(&fixture, "github");
    _ = run(&args, &provider, &provider, &FixedClock).unwrap_err();
    assert_eq!(*provider.writes.borrow(), ["start", "finding", "complete"]);
    assert_eq!(*provider.readbacks.borrow(), ["draft", "completed"]);
    let result: Value =
        from_slice(&fs::read(fixture.path("output 雪/publication-result.json")).unwrap()).unwrap();
    assert_eq!(result["status"], "failed");
    assert!(
        result["batches"][0]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|operation| operation["operation"] == "completeReview"
                && operation["outcome"] == "succeeded")
    );
    let offline = Offline::default();
    assert!(run(&args, &offline, &offline, &FixedClock).is_err());
    assert!(!offline.provider_called.get());
    assert_eq!(*provider.writes.borrow(), ["start", "finding", "complete"]);
}

#[test]
fn pending_resume_after_accepted_receipt_is_verification_only() {
    let fixture = Fixture::new();
    let args = publication_args(&fixture, "github");
    let prior_provider = PublicationProvider::new("github", true);
    _ = run(&args, &prior_provider, &prior_provider, &FixedClock).unwrap_err();
    let mut resume_args = args;
    resume_args.extend(
        [
            "--resume-pending-publication",
            "--now-utc",
            "2026-08-04T12:00:00Z",
        ]
        .into_iter()
        .map(OsString::from),
    );
    let provider = PublicationProvider::new("github", false);
    *provider.finding.borrow_mut() = prior_provider.finding.borrow().clone();
    *provider.summary.borrow_mut() = prior_provider.summary.borrow().clone();
    let result: Value =
        from_str(&run(&resume_args, &provider, &provider, &FixedClock).unwrap()).unwrap();
    assert_eq!(result["status"], "succeeded");
    assert!(provider.writes.borrow().is_empty());
    assert!(result["recoveryArchivePath"].is_string());
}

#[test]
fn github_502_submission_is_reconciled_and_follow_up_state_is_checked() {
    let fixture = Fixture::new();
    let mut provider = PublicationProvider::new("github", false);
    provider.fail_github_submission_with_502.set(true);
    provider.github_thread_resolved.set(true);
    provider.responses["reviewThreads"]["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"]
        [0]["isResolved"] = json!(true);
    let args = publication_args(&fixture, "github");
    let mut capture = recorded("github-expected");
    capture["threads"][0]["resolution"] = json!("resolved");
    capture["threads"][0]["rawStatus"] = json!("resolved");
    fixture.write("context 雪.json", &capture);
    let mut document = approved(&capture, true);
    document["findings"][0]["followUp"] = json!({"threadId":"PRRT_1","commentId":"PRRC_1"});
    fixture.write("approved 雪.json", &document);
    let result: Value = from_str(&run(&args, &provider, &provider, &FixedClock).unwrap()).unwrap();
    assert_eq!(result["status"], "succeeded");
    assert_eq!(
        *provider.writes.borrow(),
        ["start", "reply", "complete", "reopen"]
    );
    assert_eq!(
        *provider.readbacks.borrow(),
        ["draft", "completed", "completed"]
    );
    assert!(!provider.github_thread_resolved.get());
    let journal: Value =
        from_slice(&fs::read(fixture.path("output 雪/publication-result.json")).unwrap()).unwrap();
    let complete = journal["batches"][0]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "completeReview")
        .unwrap();
    assert_eq!(complete["outcome"], "succeeded");
    assert!(complete["message"].is_string());
    assert_eq!(
        journal["followUpOperations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|operation| operation["operation"] == "reopenThread")
            .unwrap()["outcome"],
        "succeeded"
    );
}

/// Runs the publication scenario matrix through the real process launcher contract.
struct NativeGithubScenario {
    mode: &'static str,
    fail_second: bool,
    responses: Value,
    replies: RefCell<Vec<Value>>,
    summary: RefCell<Option<String>>,
    verdict: Cell<&'static str>,
    events: RefCell<Vec<String>>,
    snapshots: RefCell<Vec<Value>>,
    journal_path: PathBuf,
}

impl NativeGithubScenario {
    fn new(mode: &'static str, fail_second: bool, journal_path: PathBuf) -> Self {
        let mut responses = recorded("github")["responses"].clone();
        let nodes = &mut responses["reviewThreads"]["data"]["repository"]["pullRequest"]["reviewThreads"]
            ["nodes"];
        nodes.as_array_mut().unwrap()[0]["isResolved"] = json!(mode != "openFollowups");
        let mut second = nodes[0].clone();
        second["id"] = json!("PRRT_2");
        second["comments"]["nodes"][0]["id"] = json!("PRRC_2");
        second["comments"]["nodes"][0]["databaseId"] = json!(900002);
        second["comments"]["nodes"][0]["url"] =
            json!("https://github.com/octo/widget/pull/7#discussion_PRRC_2");
        nodes.as_array_mut().unwrap().push(second);

        Self {
            mode,
            fail_second,
            responses,
            replies: RefCell::new(Vec::new()),
            summary: RefCell::new(None),
            verdict: Cell::new("COMMENTED"),
            events: RefCell::new(Vec::new()),
            snapshots: RefCell::new(Vec::new()),
            journal_path,
        }
    }

    /// Applies changes that occur after the audited context has been captured.
    fn apply_live_changes(&mut self) {
        match self.mode {
            "closed" | "closedAllowed" | "closedSourceChanged" => {
                self.responses["pullRequest"]["state"] = json!("closed");
                if self.mode == "closedSourceChanged" {
                    self.responses["pullRequest"]["head"]["sha"] = json!("b".repeat(40));
                }
            }
            "sourceChanged" | "sourceChangedPending" => {
                self.responses["pullRequest"]["head"]["sha"] = json!("b".repeat(40));
            }
            "baseChanged" | "baseChangedAllowed" | "baseChangedPending" => {
                self.responses["compare"]["merge_base_commit"]["sha"] = json!("d".repeat(40));
            }
            "evidenceChanged" | "evidenceChangedPending" => {
                self.responses["pullRequest"]["title"] = json!("Changed title");
            }
            "newThreadPending" => {
                let nodes = &mut self.responses["reviewThreads"]["data"]["repository"]["pullRequest"]
                    ["reviewThreads"]["nodes"];
                let mut thread = nodes[1].clone();
                thread["id"] = json!("PRRT_3");
                thread["comments"]["nodes"][0]["id"] = json!("PRRC_3");
                thread["comments"]["nodes"][0]["databaseId"] = json!(900003);
                nodes.as_array_mut().unwrap().push(thread);
            }
            _ => {}
        }
    }

    fn event(&self, name: impl Into<String>) {
        self.events.borrow_mut().push(name.into());
        if self.journal_path.exists() {
            let journal: Value = from_slice(&fs::read(&self.journal_path).unwrap()).unwrap();
            let in_flight = journal["inFlight"].clone();
            if in_flight["operation"] == "discard" {
                // Draft discard intent has no indexed batch operation; the discard
                // receipt itself is the durable evidence sampled after completion.
                return;
            }
            let operations = if in_flight["operation"] == "reopenThread" {
                journal["followUpOperations"].clone()
            } else {
                let batch = usize::try_from(in_flight["batchIndex"].as_u64().unwrap()).unwrap();
                journal["batches"][batch]["operations"].clone()
            };
            self.snapshots.borrow_mut().push(json!({
                "event":self.events.borrow().last().unwrap(),
                "inFlight":in_flight,
                "operations":operations
            }));
        }
    }

    fn graph(&self, input: &[u8]) -> Value {
        let request: Value = from_slice(input).unwrap();
        let query = request["query"].as_str().unwrap();
        let variables = &request["variables"];
        if query.contains("states:[PENDING]") {
            let pending = self.mode.ends_with("Pending")
                || ["pending", "pendingAllowed"].contains(&self.mode);
            return json!({"data":{"repository":{"pullRequest":{"reviews":{"nodes":
                if pending {json!([{"id":"existing","state":"PENDING"}])} else {json!([])}
            }}}}});
        }
        if query.contains("addPullRequestReviewThreadReply(") {
            let index = self.replies.borrow().len().checked_add(1).unwrap();
            let reply = json!({
                "thread":variables["threadId"], "id":format!("reply-{index}"),
                "body":variables["body"], "path":"src/café.rs", "line":5,
                "startLine":4, "subject":"LINE",
                "databaseId":index.checked_add(910000).unwrap()
            });
            self.replies.borrow_mut().push(reply.clone());
            self.event(format!("reply:{}", variables["threadId"].as_str().unwrap()));
            return json!({"data":{"addPullRequestReviewThreadReply":{"comment":{
                "id":reply["id"],"databaseId":reply["databaseId"]
            }}}});
        }
        if query.contains("addPullRequestReviewThread(") {
            let (subject, line) = if self.mode == "singleLine" {
                assert!(variables.get("startLine").is_none());
                assert_eq!(variables["line"], 1);
                assert_eq!(variables["side"], "RIGHT");
                ("LINE", json!(1))
            } else {
                assert!(variables.get("line").is_none());
                assert!(variables.get("side").is_none());
                ("FILE", Value::Null)
            };
            let reply = json!({
                "thread":"new-thread", "id":"new-comment", "body":variables["body"],
                "path":variables["path"], "line":line, "startLine":null,
                "subject":subject, "databaseId":910003
            });
            self.replies.borrow_mut().push(reply);
            self.event(format!("file:{}", variables["path"].as_str().unwrap()));
            return json!({"data":{"addPullRequestReviewThread":{"thread":{
                "id":"new-thread","comments":{"nodes":[{"id":"new-comment","databaseId":910003}]}
            }}}});
        }
        if query.contains("addPullRequestReview(") {
            self.event("start");
            return json!({"data":{"addPullRequestReview":{"pullRequestReview":{
                "id":"review","state":"PENDING"
            }}}});
        }
        if query.contains("submitPullRequestReview(") {
            self.event("submit");
            if self.mode == "submitFailure" {
                return json!({"errors":[{"message":"fixture submission failure"}]});
            }
            *self.summary.borrow_mut() = Some(variables["body"].as_str().unwrap().to_owned());
            let verdict = if variables["event"] == "APPROVE" {
                "APPROVED"
            } else {
                "COMMENTED"
            };
            self.verdict.set(if verdict == "APPROVED" {
                "APPROVED"
            } else {
                "COMMENTED"
            });
            return json!({"data":{"submitPullRequestReview":{"pullRequestReview":{
                "id":"review","state":verdict,"body":variables["body"],
                "url":"https://github.com/octo/widget/pull/7#review"
            }}}});
        }
        if query.contains("deletePullRequestReview(") {
            self.event(format!(
                "discard:{}",
                variables["reviewId"].as_str().unwrap()
            ));
            return if self.mode == "missingDraftDiscardFailure" {
                json!({"errors":[{"message":"fixture discard failure"}]})
            } else {
                json!({"data":{"deletePullRequestReview":{"pullRequestReview":{
                    "id":variables["reviewId"]
                }}}})
            };
        }
        if query.contains("unresolveReviewThread(") {
            self.event(format!(
                "reopen:{}",
                variables["threadId"].as_str().unwrap()
            ));
            let fail = (variables["threadId"] == "PRRT_1" && self.mode != "successReopen")
                || self.fail_second;
            return if fail {
                json!({"errors":[{"message":"fixture refusal"}]})
            } else {
                json!({"data":{"unresolveReviewThread":{"thread":{
                    "id":variables["threadId"],"isResolved":false
                }}}})
            };
        }
        if query.contains("node(id:$reviewId)") {
            let submitted = self.summary.borrow().is_some();
            let mut comments = self
                .replies
                .borrow()
                .iter()
                .map(|reply| {
                    json!({
                        "id":reply["id"],"databaseId":reply["databaseId"],
                        "state":if submitted {"SUBMITTED"} else {"PENDING"},
                        "path":reply["path"],"line":reply["line"],
                        "startLine":reply["startLine"],"subjectType":reply["subject"],
                        "body":reply["body"]
                    })
                })
                .collect::<Vec<_>>();
            if (["missingDraft", "missingDraftDiscardFailure"].contains(&self.mode) && !submitted)
                || (self.mode == "missingCompleted" && submitted)
            {
                comments.clear();
            }
            return json!({"data":{"node":{
                "id":"review",
                "state":if submitted && self.mode != "pendingCompleted" {
                    self.verdict.get()
                } else {"PENDING"},
                "url":"https://github.com/octo/widget/pull/7#review",
                "body":self.summary.borrow().as_deref().unwrap_or(""),
                "pullRequest":{"id":"PR_7","number":7},"author":{"login":"runner"},
                "commit":{"oid":"a".repeat(40)},
                "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":comments}
            }}});
        }
        if query.contains("nodes(ids:$threadIds)") {
            let threads = variables["threadIds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|thread_id| {
                    let replies = self
                        .replies
                        .borrow()
                        .iter()
                        .filter(|reply| reply["thread"] == *thread_id)
                        .cloned()
                        .collect::<Vec<_>>();
                    assert!(!replies.is_empty(), "unknown written thread {thread_id}");
                    json!({"id":thread_id,"diffSide":"RIGHT","subjectType":replies[0]["subject"],
                        "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
                        "nodes":replies.iter().map(|reply| json!({"id":reply["id"]})).collect::<Vec<_>>()}})
                })
                .collect::<Vec<_>>();
            return json!({"data":{"nodes":threads}});
        }
        if query.contains("node(id:$threadId)") && query.contains("isResolved") {
            let replies = self
                .replies
                .borrow()
                .iter()
                .filter(|reply| reply["thread"] == variables["threadId"])
                .map(|reply| json!({"id":reply["id"]}))
                .collect::<Vec<_>>();
            return json!({"data":{"node":{
                "id":variables["threadId"],"isResolved":true,
                "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},
                    "nodes":replies}
            }}});
        }
        if query.contains("node(id:$threadId)") {
            let replies = self
                .replies
                .borrow()
                .iter()
                .filter(|reply| reply["thread"] == variables["threadId"])
                .cloned()
                .collect::<Vec<_>>();
            assert!(!replies.is_empty());
            return json!({"data":{"node":{
                "id":variables["threadId"],"diffSide":"RIGHT",
                "subjectType":replies[0]["subject"],
                "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
                    "nodes":replies.iter().map(|reply| json!({"id":reply["id"]})).collect::<Vec<_>>()}
            }}});
        }
        if query.contains("reviewThreads(") {
            self.responses["reviewThreads"].clone()
        } else if query.contains("timelineItems(") {
            self.responses["timeline"].clone()
        } else if query.contains("reviews(") {
            self.responses["reviewEdits"].clone()
        } else if query.contains("comments(") {
            self.responses["issueEdits"].clone()
        } else {
            panic!("unexpected GraphQL request: {query}")
        }
    }
}

impl Process for NativeGithubScenario {
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        if program == "git" {
            return Offline::default().execute(program, arguments, input);
        }
        assert_eq!(program, "gh");
        assert_eq!(arguments[0], "api");
        let route = &arguments[1];
        let response = if route == "graphql" {
            self.graph(input)
        } else if route == "user" {
            self.responses["user"].clone()
        } else if route == "repos/octo/widget/pulls/7" {
            let mut response = self.responses["pullRequest"].clone();
            response["html_url"] = json!("https://github.com/octo/widget/pull/7");
            response
        } else if route == "repos/octo/widget/pulls/7/reviews?per_page=100" {
            json!([self.responses["reviews"]])
        } else if route == "repos/octo/widget/issues/7/comments?per_page=100" {
            json!([self.responses["issueComments"]])
        } else if route == "repos/octo/widget/pulls/7/requested_reviewers?per_page=100" {
            json!([self.responses["requestedReviewers"]])
        } else if route.starts_with("repos/octo/widget/compare/") {
            self.responses["compare"].clone()
        } else {
            panic!("unexpected provider route: {route}")
        };
        Ok(ProcessOutput::new(
            true,
            to_vec(&response).unwrap(),
            Vec::new(),
        ))
    }
}

impl Http for NativeGithubScenario {
    fn send(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&[u8]>,
    ) -> Result<HttpResponse, ss_ai::HttpError> {
        panic!("GitHub scenarios must not use HTTP")
    }
}

/// Ported from the native PowerShell suite, including its 28 distinct failure contracts.
#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
#[cfg_attr(
    mutants,
    ignore = "provider-fixture process replay can block under mutation"
)]
#[expect(
    clippy::cognitive_complexity,
    reason = "The matrix keeps the migrated scenario setup and assertions synchronized"
)]
fn github_publication_scenarios_run_through_cross_platform_provider_executables() {
    let scenarios = [
        ("normal", false),
        ("normal", true),
        ("successReopen", false),
        ("openFollowups", false),
        ("downgrade", false),
        ("singleLine", false),
        ("submitFailure", false),
        ("missingDraft", false),
        ("missingDraftDiscardFailure", false),
        ("missingCompleted", false),
        ("pendingCompleted", false),
        ("emptyApproval", false),
        ("unicode", false),
        ("closed", false),
        ("closedAllowed", false),
        ("closedSourceChanged", false),
        ("sourceChanged", false),
        ("baseChanged", false),
        ("baseChangedAllowed", false),
        ("evidenceChanged", false),
        ("pending", false),
        ("pendingAllowed", false),
        ("evidenceChangedPending", false),
        ("sourceChangedPending", false),
        ("baseChangedPending", false),
        ("newThreadPending", false),
        ("badAnchorPending", false),
        ("badFindingPending", false),
    ];
    thread::scope(|scope| {
        for (mode, fail_second) in scenarios {
            scope.spawn(move || {
        let fixture = Fixture::new();
        let output = fixture.path("output");
        let mut provider =
            NativeGithubScenario::new(mode, fail_second, output.join("publication-result.json"));
        let exchanges = fixture.path("exchanges");
        let capture_args: Vec<OsString> = [
            "ss-ai",
            "context",
            "create",
            "--url",
            "https://github.com/octo/widget/pull/7",
            "--output-directory",
        ]
        .into_iter()
        .map(Into::into)
        .chain(
            [
                fixture.path("capture"),
                PathBuf::from("--now-utc"),
                PathBuf::from("2026-08-04T12:00:00Z"),
            ]
            .into_iter()
            .map(Into::into),
        )
        .collect();
        let created: Value =
            from_str(&run(&capture_args, &provider, &provider, &FixedClock).unwrap()).unwrap();
        provider.apply_live_changes();
        let recording = ProcessRecording {
            provider: &provider,
            root: exchanges.clone(),
            next: Cell::new(0),
        };
        let context_path = PathBuf::from(created["contextPath"].as_str().unwrap());
        let context: Value = from_slice(&fs::read(&context_path).unwrap()).unwrap();
        assert_eq!(
            context["threads"]
                .as_array()
                .unwrap()
                .iter()
                .map(|thread| thread["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["PRRT_1", "PRRT_2"],
            "{mode}"
        );

        let mut findings = (1..=2)
            .map(|number| {
                json!({"schemaVersion":1,"id":format!("F-{number}"),
                    "sourceFindingIds":[format!("F-{number}")],"origin":"reviewer",
                    "title":format!("Finding {number}"),"description":"Problem",
                    "reasoning":"Reason","consequence":"Impact","recommendedAction":"Fix",
                    "anchor":{"kind":"file","path":"src/lib.rs"},
                    "followUp":{"threadId":format!("PRRT_{number}"),
                        "commentId":format!("PRRC_{number}")}})
            })
            .collect::<Vec<_>>();
        if mode == "unicode" {
            findings[0]["description"] = json!("Quoted ‘widget’ — 🤖");
        }
        let approved_path = fixture.path("approved.json");
        fixture.write(
            "approved.json",
            &json!({"schemaVersion":2,"target":context["target"],
                "reviewedSourceCommit":context["pullRequest"]["reviewedSourceCommit"],
                "reviewedMergeBaseCommit":context["pullRequest"]["reviewedMergeBaseCommit"],
                "reviewedContextHash":evidence_hash(&context).unwrap(),
                "findings":findings}),
        );
        let diagnostics_path = fixture.path("diagnostics.json");
        fixture.write("diagnostics.json", &json!({}));
        fs::create_dir_all(fixture.path("repository")).unwrap();
        let mut args: Vec<OsString> = ["ss-ai", "review", "publish-final-review"]
            .into_iter()
            .map(Into::into)
            .collect();
        for (flag, value) in [
            ("--approved-findings-path", approved_path.clone()),
            ("--context-path", context_path),
            ("--cache-diagnostics-path", diagnostics_path),
            ("--repository-path", fixture.path("repository")),
            ("--output-directory", output.clone()),
        ] {
            args.push(flag.into());
            args.push(value.into_os_string());
        }
        args.extend(["--now-utc", "2026-08-04T12:00:00Z"].map(OsString::from));
        if ["closedAllowed", "closedSourceChanged", "baseChangedAllowed"].contains(&mode) {
            args.push("--publish-to-closed-pull-request".into());
        }
        if [
            "pendingAllowed",
            "evidenceChangedPending",
            "sourceChangedPending",
            "baseChangedPending",
            "newThreadPending",
            "badAnchorPending",
            "badFindingPending",
        ]
        .contains(&mode)
        {
            args.push("--discard-pending-review".into());
        }
        if [
            "badAnchorPending",
            "badFindingPending",
            "downgrade",
            "singleLine",
        ]
        .contains(&mode)
        {
            let mut approved: Value = from_slice(&fs::read(&approved_path).unwrap()).unwrap();
            if mode == "badAnchorPending" {
                approved["findings"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("followUp");
                approved["findings"][0]["anchor"]["path"] = json!("not-in-diff.rs");
            } else if mode == "badFindingPending" {
                approved["findings"][0]["title"] = json!("");
            } else {
                approved["findings"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("followUp");
                let line = if mode == "singleLine" { 1 } else { 99 };
                approved["findings"][0]["anchor"] = json!({"kind":"line","path":"src/lib.rs","startLine":line,
                        "endLine":line,"side":"right"});
            }
            fixture.write("approved.json", &approved);
        } else if mode == "emptyApproval" {
            let mut approved: Value = from_slice(&fs::read(&approved_path).unwrap()).unwrap();
            approved["findings"] = json!([]);
            fixture.write("approved.json", &approved);
            fixture.write(
                "merge.json",
                &json!({"schemaVersion":1,
                    "pullRequestUrl":"https://github.com/octo/widget/pull/7",
                    "approveMerge":true,
                    "approvedSourceCommit":context["pullRequest"]["reviewedSourceCommit"]}),
            );
            args.push("--merge-approval-path".into());
            args.push(fixture.path("merge.json").into_os_string());
        }

        let result = run(&args, &recording, &provider, &FixedClock);
        let expected_error_code = match mode {
            "submitFailure" => Some("ambiguousWrite"),
            "missingDraft"
            | "missingDraftDiscardFailure"
            | "missingCompleted"
            | "pendingCompleted" => Some("service"),
            "closed"
            | "closedSourceChanged"
            | "sourceChanged"
            | "baseChanged"
            | "baseChangedAllowed"
            | "sourceChangedPending"
            | "baseChangedPending"
            | "evidenceChanged"
            | "evidenceChangedPending"
            | "newThreadPending"
            | "pending" => Some("invalidState"),
            "badAnchorPending" | "badFindingPending" => Some("invalidInput"),
            _ => None,
        };
        let journal_path = output.join("publication-result.json");
        match mode {
            "normal" | "closedAllowed" | "pendingAllowed" => {
                let outcome: Value = from_str(&result.unwrap()).unwrap();
                assert_eq!(outcome["status"], "publishedWithFollowUpFailure", "{mode}");
                assert_eq!(outcome["publishedFindingCount"], 2);
                assert_eq!(provider.snapshots.borrow().len(), 6);
                let journal: Value = from_slice(&fs::read(&journal_path).unwrap()).unwrap();
                let reopen = journal["followUpOperations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|operation| operation["operation"] == "reopenThread")
                    .collect::<Vec<_>>();
                assert_eq!(reopen.len(), 2, "{mode}");
                assert_eq!(reopen[0]["threadId"], "PRRT_1", "{mode}");
                assert_eq!(reopen[1]["threadId"], "PRRT_2", "{mode}");
                assert_eq!(reopen[0]["outcome"], "ambiguous", "{mode}");
                assert_eq!(
                    reopen[1]["outcome"],
                    if fail_second {
                        "ambiguous"
                    } else {
                        "succeeded"
                    },
                    "{mode}"
                );
                let events = provider.events.borrow();
                let expected_events = if mode == "pendingAllowed" {
                    vec![
                        "discard:existing",
                        "start",
                        "reply:PRRT_1",
                        "reply:PRRT_2",
                        "submit",
                        "reopen:PRRT_1",
                        "reopen:PRRT_2",
                    ]
                } else {
                    vec![
                        "start",
                        "reply:PRRT_1",
                        "reply:PRRT_2",
                        "submit",
                        "reopen:PRRT_1",
                        "reopen:PRRT_2",
                    ]
                };
                assert_eq!(&*events, &expected_events, "{mode}");
            }
            "successReopen" | "openFollowups" | "downgrade" | "singleLine" | "emptyApproval" => {
                let outcome: Value = from_str(&result.unwrap()).unwrap();
                assert_eq!(outcome["status"], "succeeded", "{mode}");
                if mode == "emptyApproval" {
                    assert_eq!(outcome["publishedFindingCount"], 0);
                    assert_eq!(*provider.events.borrow(), ["start", "submit"]);
                    assert_eq!(provider.verdict.get(), "APPROVED");
                    assert!(
                        provider
                            .summary
                            .borrow()
                            .as_deref()
                            .is_some_and(|summary| { !summary.trim().is_empty() })
                    );
                } else if mode == "successReopen" {
                    assert_eq!(
                        provider
                            .events
                            .borrow()
                            .iter()
                            .filter(|event| event.starts_with("reopen:"))
                            .count(),
                        2
                    );
                    assert_eq!(
                        *provider.events.borrow(),
                        [
                            "start",
                            "reply:PRRT_1",
                            "reply:PRRT_2",
                            "submit",
                            "reopen:PRRT_1",
                            "reopen:PRRT_2",
                        ]
                    );
                } else if mode == "openFollowups" {
                    assert!(
                        !provider
                            .events
                            .borrow()
                            .iter()
                            .any(|event| event.starts_with("reopen:"))
                    );
                    assert_eq!(
                        *provider.events.borrow(),
                        ["start", "reply:PRRT_1", "reply:PRRT_2", "submit",]
                    );
                } else if mode == "downgrade" {
                    assert_eq!(outcome["downgradedAnchorCount"], 1);
                }
                let journal: Value = from_slice(&fs::read(&journal_path).unwrap()).unwrap();
                let finding = journal["operations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|operation| operation["findingId"] == "F-1");
                if mode == "downgrade" {
                    let finding = finding.unwrap();
                    assert_eq!(finding["operation"], "newFileThread");
                    assert_eq!(finding["wasDowngraded"], true);
                    assert!(
                        finding["anchor"]["downgradeReason"]
                            .as_str()
                            .unwrap()
                            .contains("line 99")
                    );
                } else if mode == "singleLine" {
                    let finding = finding.unwrap();
                    assert_eq!(finding["operation"], "newLineThread");
                    assert_eq!(finding["wasDowngraded"], false);
                    assert_eq!(finding["anchor"]["endLine"], 1);
                }
            }
            "submitFailure"
            | "missingDraft"
            | "missingDraftDiscardFailure"
            | "missingCompleted"
            | "pendingCompleted" => {
                assert_eq!(
                    error_code(&result.unwrap_err().to_string()),
                    expected_error_code.unwrap()
                );
                assert!(journal_path.exists(), "{mode}");
                let journal: Value = from_slice(&fs::read(&journal_path).unwrap()).unwrap();
                assert_eq!(
                    journal["status"],
                    if mode == "submitFailure" {
                        "inProgress"
                    } else {
                        "failed"
                    },
                    "{mode}"
                );
                let events = provider.events.borrow();
                if mode == "submitFailure" {
                    assert_eq!(
                        &*events,
                        &[
                            "start",
                            "reply:PRRT_1",
                            "reply:PRRT_2",
                            "submit",
                            "submit",
                            "submit",
                        ],
                        "{mode}"
                    );
                    assert_eq!(
                        journal["operations"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|operation| operation["operation"] == "completeReview")
                            .unwrap()["outcome"],
                        "ambiguous"
                    );
                } else {
                    let mut expected = vec!["start", "reply:PRRT_1", "reply:PRRT_2"];
                    expected.push(
                        if mode == "missingDraft" || mode == "missingDraftDiscardFailure" {
                            "discard:review"
                        } else {
                            "submit"
                        },
                    );
                    assert_eq!(&*events, &expected, "{mode}");
                }
                if mode == "missingDraftDiscardFailure" {
                    assert_eq!(journal["draftDiscarded"], false);
                    assert_eq!(journal["draftDiscardKind"], "ambiguousWrite");
                    assert_ne!(journal["message"], journal["draftDiscardMessage"]);
                }
            }
            "unicode" => {
                let outcome: Value = from_str(&result.unwrap()).unwrap();
                assert_eq!(outcome["status"], "publishedWithFollowUpFailure");
                let bytes = fs::read(&journal_path).unwrap();
                assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
                assert!(
                    provider.replies.borrow()[0]["body"]
                        .as_str()
                        .unwrap()
                        .contains("‘widget’ — 🤖")
                );
                let journal: Value = from_slice(&bytes).unwrap();
                assert_eq!(
                    journal["verification"]["comments"][0]["body"],
                    provider.replies.borrow()[0]["body"]
                );
                assert_eq!(
                    journal["verification"]["body"],
                    provider.summary.borrow().as_deref().unwrap()
                );
            }
            _ => {
                assert_eq!(
                    error_code(&result.unwrap_err().to_string()),
                    expected_error_code.unwrap(),
                    "{mode}"
                );
                assert!(
                    provider.events.borrow().is_empty(),
                    "{mode}: {:?}",
                    provider.events.borrow()
                );
                assert!(!journal_path.exists(), "{mode}: journal was created");
            }
        }
        if provider.summary.borrow().is_some() {
            assert_eq!(
                provider.verdict.get(),
                if mode == "emptyApproval" {
                    "APPROVED"
                } else {
                    "COMMENTED"
                },
                "{mode}"
            );
        }
        for snapshot in provider.snapshots.borrow().iter() {
            let index = snapshot["inFlight"]["index"].as_u64().unwrap_or_else(|| {
                panic!("{mode}: provider sample has no operation index: {snapshot}")
            });
            let index = usize::try_from(index).unwrap();
            assert_eq!(
                snapshot["operations"][index]["outcome"], "ambiguous",
                "{mode}: {snapshot}"
            );
        }
        let journal_before = journal_path
            .exists()
            .then(|| fs::read(&journal_path).unwrap());
        if journal_before.is_some() {
            fs::remove_file(&journal_path).unwrap();
        }
        let tools = fixture.path("tools");
        install_replay_tools(&tools);
        let native = command()
            .current_dir(fixture.directory.path())
            .env("PATH", &tools)
            .env("FIXTURE_PROCESS_REPLAY", &exchanges)
            .env("FIXTURE_DURABLE_INTENT", &journal_path)
            .args(&args[1..])
            .output()
            .unwrap();
        if [
            "successReopen",
            "openFollowups",
            "downgrade",
            "singleLine",
            "emptyApproval",
        ]
        .contains(&mode)
        {
            assert!(
                native.status.success(),
                "{mode}: {}",
                String::from_utf8_lossy(&native.stderr)
            );
        } else {
            assert!(!native.status.success(), "{mode}");
        }
        if let Some(expected_error_code) = expected_error_code {
            assert!(native.stdout.is_empty(), "{mode}");
            assert_eq!(
                error_code(&String::from_utf8(native.stderr).unwrap()),
                expected_error_code,
                "{mode}"
            );
        } else {
            let outcome: Value = from_slice(&native.stdout).unwrap();
            assert_eq!(
                outcome["status"],
                if ["normal", "closedAllowed", "pendingAllowed", "unicode"].contains(&mode) {
                    "publishedWithFollowUpFailure"
                } else {
                    "succeeded"
                },
                "{mode}"
            );
            assert!(native.stderr.is_empty(), "{mode}");
        }
        assert_eq!(
            consumed_exchange_count(&exchanges),
            exchange_count(&exchanges),
            "{mode}: not every publication exchange was consumed"
        );
        let executable_snapshots = durable_intents(&exchanges);
        let expected_intents = provider
            .snapshots
            .borrow()
            .iter()
            .map(|snapshot| (snapshot["inFlight"].to_string(), snapshot.clone()))
            .collect::<BTreeMap<_, _>>();
        let observed_intents = executable_snapshots
            .iter()
            .map(|snapshot| (snapshot["inFlight"].to_string(), snapshot.clone()))
            .filter(|(intent, _)| expected_intents.contains_key(intent))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            observed_intents.keys().collect::<Vec<_>>(),
            expected_intents.keys().collect::<Vec<_>>(),
            "{mode}: executable did not observe every durable intent"
        );
        for snapshot in observed_intents.into_values() {
            let index = usize::try_from(snapshot["inFlight"]["index"].as_u64().unwrap()).unwrap();
            let operations = if snapshot["inFlight"]["operation"] == "reopenThread" {
                snapshot["followUpOperations"].as_array().unwrap()
            } else {
                let batch =
                    usize::try_from(snapshot["inFlight"]["batchIndex"].as_u64().unwrap()).unwrap();
                snapshot["batches"][batch]["operations"].as_array().unwrap()
            };
            assert_eq!(
                operations[index]["outcome"], "ambiguous",
                "{mode}: {snapshot}"
            );
        }
        if let Some(journal_before) = journal_before {
            assert_eq!(
                contractual_journal(&fs::read(&journal_path).unwrap()),
                contractual_journal(&journal_before),
                "{mode}"
            );
        }
        if ["normal", "closedAllowed", "pendingAllowed", "unicode"].contains(&mode) {
            let journal_before_replay = fs::read(&journal_path).unwrap();
            let consumed_before_replay = consumed_exchange_count(&exchanges);
            let calls_before_replay = fs::read_dir(exchanges.join("calls")).unwrap().count();
            let replay = command()
                .current_dir(fixture.directory.path())
                .env("PATH", &tools)
                .env("FIXTURE_PROCESS_REPLAY", &exchanges)
                .env("FIXTURE_DURABLE_INTENT", &journal_path)
                .args(&args[1..])
                .output()
                .unwrap();
            assert!(!replay.status.success(), "{mode}");
            assert!(replay.stdout.is_empty(), "{mode}");
            assert_eq!(
                error_code(&String::from_utf8(replay.stderr).unwrap()),
                "ambiguousWrite",
                "{mode}"
            );
            assert_eq!(
                consumed_exchange_count(&exchanges),
                consumed_before_replay,
                "{mode}: replay contacted the provider"
            );
            assert_eq!(
                fs::read_dir(exchanges.join("calls")).unwrap().count(),
                calls_before_replay,
                "{mode}: replay invoked the provider shim"
            );
            assert_eq!(
                fs::read(&journal_path).unwrap(),
                journal_before_replay,
                "{mode}"
            );
        }
            });
        }
    });
}

/// Acknowledge and verify a review before the independent reopen fails.
#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses and loopback sockets")]
#[cfg_attr(
    mutants,
    ignore = "mutations can remove a subprocess or socket interaction and block the fixture"
)]
fn executable_partial_outcome_preserves_receipts_and_refuses_replay() {
    let workspace = Fixture::new();
    fs::create_dir_all(workspace.path("repository")).unwrap();
    let mut capture = recorded("github-expected");
    capture["threads"][0]["resolution"] = json!("resolved");
    capture["threads"][0]["rawStatus"] = json!("resolved");
    let mut document = approved(&capture, true);
    document["findings"][0]["followUp"] = json!({"threadId":"PRRT_1","commentId":"PRRC_1"});
    for (name, value) in [
        ("capture.json", capture),
        ("approved.json", document),
        ("diagnostics.json", json!({})),
    ] {
        fs::write(workspace.path(name), to_vec(&value).unwrap()).unwrap();
    }
    let mut provider = PublicationProvider::new("github", false);
    provider.responses["reviewThreads"]["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"]
        [0]["isResolved"] = json!(true);
    provider.fail_github_reopen = true;
    let exchanges = workspace.path("exchanges");
    let recording = ProcessRecording {
        provider: &provider,
        root: exchanges.clone(),
        next: Cell::new(0),
    };
    let args: Vec<OsString> = [
        "ss-ai",
        "review",
        "publish-final-review",
        "--approved-findings-path",
        "approved.json",
        "--context-path",
        "capture.json",
        "--cache-diagnostics-path",
        "diagnostics.json",
        "--repository-path",
        "repository",
        "--output-directory",
        "output",
        "--now-utc",
        "2026-08-04T12:00:00Z",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    let absolute_args = args
        .iter()
        .map(|argument| match argument.to_str() {
            Some("approved.json") => workspace.path("approved.json").into_os_string(),
            Some("capture.json") => workspace.path("capture.json").into_os_string(),
            Some("diagnostics.json") => workspace.path("diagnostics.json").into_os_string(),
            Some("repository") => workspace.path("repository").into_os_string(),
            Some("output") => workspace.path("output").into_os_string(),
            _ => argument.clone(),
        })
        .collect::<Vec<_>>();
    _ = run(&absolute_args, &recording, &provider, &FixedClock).unwrap();
    fs::remove_file(workspace.path("output/publication-result.json")).unwrap();
    let tools = workspace.path("tools");
    install_replay_tools(&tools);
    let launch = || {
        let mut command = command();
        command
            .current_dir(workspace.directory.path())
            .env("PATH", &tools)
            .env("FIXTURE_PROCESS_REPLAY", &exchanges)
            .args(&absolute_args[1..])
            .output()
            .unwrap()
    };
    let output = launch();
    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let outcome: Value = from_str(&stdout).unwrap_or_else(|error| {
        panic!(
            "No structured outcome: {error}; stderr={}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let journal_path = workspace.path("output").join("publication-result.json");
    let journal_bytes = fs::read(&journal_path).unwrap();
    let journal: Value = from_slice(&journal_bytes).unwrap();
    let message = outcome["message"].as_str().unwrap();
    assert!(!message.is_empty());
    assert_eq!(
        outcome,
        json!({
            "schemaVersion":1, "status":"publishedWithFollowUpFailure",
            "message":message,
            "platform":"gitHub", "pullRequestUrl":"https://github.com/octo/widget/pull/7",
            "reviewId":"review", "reviewUrl":"https://github.com/octo/widget/pull/7#review",
            "resultPath":journal_path, "publishedFindingCount":1, "failedOperationCount":0,
            "ambiguousOperationCount":1, "downgradedAnchorCount":0
        })
    );
    assert_eq!(journal["message"], outcome["message"]);
    let operations = journal["operations"].as_array().unwrap();
    assert_eq!(operations[0]["receipt"]["reviewId"], "review");
    assert_eq!(
        operations[1]["receipt"],
        json!({"threadId":"PRRT_1","commentId":"comment"})
    );
    assert_eq!(operations[2]["outcome"], "succeeded");
    assert_eq!(operations[3]["receipt"]["reviewId"], "review");
    assert_eq!(operations[3]["outcome"], "succeeded");
    assert_eq!(operations[4]["operation"], "reopenThread");
    assert_eq!(operations[4]["outcome"], "ambiguous");
    assert_eq!(journal["verification"]["isPublished"], true);
    assert!(journal["inFlight"].is_null());

    assert_eq!(
        consumed_exchange_count(&exchanges),
        exchange_count(&exchanges)
    );
    let call_count = fs::read_dir(exchanges.join("calls")).unwrap().count();
    let replay = launch();
    assert!(!replay.status.success());
    assert!(replay.stdout.is_empty());
    assert_eq!(
        fs::read_dir(exchanges.join("calls")).unwrap().count(),
        call_count
    );
    assert_eq!(fs::read(&journal_path).unwrap(), journal_bytes);
    assert_eq!(
        *provider.writes.borrow(),
        ["start", "reply", "complete", "reopen"]
    );
}
