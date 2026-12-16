//! Compares complete native refresh transactions with retained provider captures.
#![allow(
    clippy::indexing_slicing,
    reason = "The fixture shapes and command arguments are fixed by these tests"
)]

use std::env::{join_paths, split_paths, var_os};
use std::ffi::OsString;
use std::fs::{create_dir_all, read, write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, from_slice, json, to_vec};
use ss_ai::Clock;
use ss_ai_review_context::{document_hash, read_capture};
use tempfile::{Builder, TempDir};

mod support;

/// Keeps capture timestamps deterministic and treats retries as test failures.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        "2026-08-04T12:00:00Z".parse().unwrap()
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("unexpected retry")
    }
}

/// Owns the capture outputs and their locks in an OS-managed temporary directory.
struct Output(TempDir);

impl Output {
    fn new() -> Self {
        Self(Builder::new().prefix("capture-parity-").tempdir().unwrap())
    }

    fn capture(&self, prefix: &str) -> PathBuf {
        self.0.path().join(format!("{prefix}pr-context.json"))
    }
}

/// Loads the immutable provider responses and PowerShell-generated expectations.
fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/ss-review-native-capture")
        .join(format!("{name}.json"));
    from_slice(&read(path).unwrap()).unwrap()
}

/// Reads the exact semantic sidecar without applying it to the capture.
fn sidecar(path: &Path) -> Value {
    let mut name = path.as_os_str().to_os_string();
    name.push(".authorship.json");
    from_slice(&read(name).unwrap()).unwrap()
}

/// Installs the provider fixture only inside the test's private launcher directory.
fn install_github_provider(output: &Output) -> OsString {
    let launcher = output
        .0
        .path()
        .join(if cfg!(windows) { "provider.exe" } else { "gh" });
    support::write_provider_executable(&launcher);
    #[cfg(windows)]
    write(
        output.0.path().join("gh.cmd"),
        "@\"%~dp0provider.exe\" %*\r\n",
    )
    .unwrap();
    let mut paths = vec![output.0.path().to_path_buf()];
    paths.extend(split_paths(&var_os("PATH").unwrap()));
    join_paths(paths).unwrap()
}

/// Gives the standalone launcher the same response bytes as the injected provider.
fn write_github_responses(output: &Output, edited: bool) {
    let mut data = fixture("github");
    let responses = &mut data["responses"];
    if edited {
        responses["reviewThreads"]["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"]
            [0]["comments"]["nodes"][0]["body"] = json!("Edited 🤖");
    }
    write_github_response_files(output, &data);
}

/// Writes one complete GitHub response set for the standalone provider.
fn write_github_response_files(output: &Output, data: &Value) {
    let directory = output.0.path().join("responses");
    create_dir_all(&directory).unwrap();
    for key in [
        "pullRequest",
        "reviews",
        "issueComments",
        "requestedReviewers",
        "reviewThreads",
        "issueEdits",
        "reviewEdits",
        "timeline",
        "user",
        "compare",
    ] {
        let responses = &data["responses"];
        // The real gh --paginate --slurp boundary wraps each page.
        let value = if ["reviews", "issueComments", "requestedReviewers"].contains(&key) {
            json!([responses[key]])
        } else {
            responses[key].clone()
        };
        write(
            directory.join(format!("{key}.json")),
            to_vec(&value).unwrap(),
        )
        .unwrap();
    }
}

/// Keeps capture command parsing within the stack budget used by Windows.
fn capture_command() -> Command {
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "ulimit -c 0 && ulimit -s 768 && exec \"$@\"",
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

/// Invokes the real executable with a private PATH and no usable network provider.
fn cli_bytes(output: &Output, path: &OsString, arguments: &[OsString]) -> (Value, Vec<u8>) {
    let result = capture_command()
        .args(arguments)
        .env("PATH", path)
        .env("FIXTURE_ROOT", output.0.path())
        .env("FIXTURE_CAPTURE", "1")
        .current_dir(output.0.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "native command failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    (from_slice(&result.stdout).unwrap(), result.stdout)
}

/// Invokes the real executable and returns its parsed JSON result.
fn cli(output: &Output, path: &OsString, arguments: &[OsString]) -> Value {
    cli_bytes(output, path, arguments).0
}

/// Exercises the actual binary, process launcher, and immutable refresh transaction.
#[test]
#[cfg_attr(miri, ignore = "Miri does not support subprocess execution")]
fn github_capture_works_with_real_cli_processes() {
    let output = Output::new();
    let path = install_github_provider(&output);
    write_github_responses(&output, false);
    let golden = fixture("github-refresh-parity");
    let baseline = output.capture("process-baseline-");
    let args = [
        "context".into(),
        "create".into(),
        "--url".into(),
        "https://github.com/octo/widget/pull/7".into(),
        "--output-directory".into(),
        output.0.path().as_os_str().to_owned(),
        "--output-prefix".into(),
        "process-baseline-".into(),
        "--now-utc".into(),
        "2026-08-04T12:00:00Z".into(),
    ];
    cli(&output, &path, &args);
    let raw: Value = from_slice(&read(&baseline).unwrap()).unwrap();
    assert_eq!(raw, fixture("github-expected"));
    assert_eq!(document_hash(&raw).unwrap(), golden["baselineRawHash"]);
    let classification = json!([{"threadId":"PRRT_1","commentId":"PRRC_1","kind":"human"}]);
    cli(
        &output,
        &path,
        &[
            "context".into(),
            "set-authorship".into(),
            "--path".into(),
            baseline.as_os_str().to_owned(),
            "--classification".into(),
            classification.to_string().into(),
        ],
    );
    assert_eq!(sidecar(&baseline), golden["baselineDecisions"]);
    write_github_responses(&output, true);
    let result = cli(
        &output,
        &path,
        &[
            "context".into(),
            "create".into(),
            "--url".into(),
            "https://github.com/octo/widget/pull/7".into(),
            "--output-directory".into(),
            output.0.path().as_os_str().to_owned(),
            "--output-prefix".into(),
            "process-refresh-".into(),
            "--compare-path".into(),
            baseline.as_os_str().to_owned(),
            "--now-utc".into(),
            "2026-08-04T12:00:00Z".into(),
        ],
    );
    let refreshed = output.capture("process-refresh-");
    let raw: Value = from_slice(&read(&refreshed).unwrap()).unwrap();
    assert_eq!(raw, fixture("github-refresh-expected"));
    assert_eq!(sidecar(&refreshed), golden["refreshDecisions"]);
    assert_eq!(result["delta"], golden["delta"]);
    assert_eq!(
        read_capture(&refreshed, &FixedClock).unwrap(),
        golden["refreshEffective"]
    );
}

/// The native process keeps volume summaries bounded on Windows and Unix.
#[test]
#[cfg_attr(miri, ignore = "Miri does not support subprocess execution")]
fn github_capture_volume_summary_stays_bounded_cross_platform() {
    let output = Output::new();
    let path = install_github_provider(&output);
    let mut data = fixture("github");
    let template = data["responses"]["reviewThreads"]["data"]["repository"]["pullRequest"]
        ["reviewThreads"]["nodes"][0]
        .clone();
    data["responses"]["reviewThreads"]["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"] =
        json!([]);
    write_github_response_files(&output, &data);
    let baseline = output.capture("volume-baseline-");
    let args = [
        "context".into(),
        "create".into(),
        "--url".into(),
        "https://github.com/octo/widget/pull/7".into(),
        "--output-directory".into(),
        output.0.path().as_os_str().to_owned(),
        "--output-prefix".into(),
        "volume-baseline-".into(),
        "--now-utc".into(),
        "2026-08-04T12:00:00Z".into(),
    ];
    cli(&output, &path, &args);

    let threads = (0..1000)
        .map(|index| {
            let mut thread = template.clone();
            thread["id"] = json!(format!("thread-{index}"));
            thread["comments"]["nodes"][0]["id"] = json!(format!("comment-{index}"));
            thread["comments"]["nodes"][0]["databaseId"] = json!(index);
            thread["comments"]["nodes"][0]["body"] = json!("x".repeat(1000));
            thread
        })
        .collect::<Vec<_>>();
    data["responses"]["reviewThreads"]["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"] =
        json!(threads);
    write_github_response_files(&output, &data);
    let (summary, stdout) = cli_bytes(
        &output,
        &path,
        &[
            "context".into(),
            "create".into(),
            "--url".into(),
            "https://github.com/octo/widget/pull/7".into(),
            "--output-directory".into(),
            output.0.path().as_os_str().to_owned(),
            "--output-prefix".into(),
            "volume-refresh-".into(),
            "--compare-path".into(),
            baseline.as_os_str().to_owned(),
            "--now-utc".into(),
            "2026-08-04T12:00:00Z".into(),
        ],
    );
    assert_eq!(summary["indeterminateCommentCount"], 1000);
    assert_eq!(summary["delta"]["commentsAddedCount"], 1000);
    assert_eq!(summary["delta"]["threadsAddedCount"], 1000);
    assert!(stdout.len() < 16 * 1024);
    for property in ["indeterminateComments", "commentId", "threadId"] {
        assert!(!summary.to_string().contains(property));
    }
}
