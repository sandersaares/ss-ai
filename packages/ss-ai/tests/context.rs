//! Native context queries, persisted requests, and diagnostics.
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "The fixtures and their page counts are bounded"
)]

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_review_context::{increment_diagnostic, normalize_options, query};
use ss_ai_runtime::{Clock, FileTransaction};
use tempfile::{Builder, TempDir};

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn authorship_classification_files_accept_bom_encodings() {
    let text = r#"[{"threadId":"Té🤖","commentId":"Cé🤖","kind":"human"}]"#;
    let utf16 = |little: bool| {
        let mut bytes = if little {
            vec![0xff, 0xfe]
        } else {
            vec![0xfe, 0xff]
        };
        for word in text.encode_utf16() {
            bytes.extend(if little {
                word.to_le_bytes()
            } else {
                word.to_be_bytes()
            });
        }
        bytes
    };
    let utf32 = |little: bool| {
        let mut bytes = if little {
            vec![0xff, 0xfe, 0, 0]
        } else {
            vec![0, 0, 0xfe, 0xff]
        };
        for character in text.chars() {
            let word = u32::from(character);
            bytes.extend(if little {
                word.to_le_bytes()
            } else {
                word.to_be_bytes()
            });
        }
        bytes
    };
    let mut utf8_bom = vec![0xef, 0xbb, 0xbf];
    utf8_bom.extend(text.as_bytes());
    for bytes in [
        text.as_bytes().to_vec(),
        utf8_bom,
        utf16(true),
        utf16(false),
        utf32(true),
        utf32(false),
    ] {
        let fixture = Fixture::new();
        let mut capture: Value =
            serde_json::from_slice(&fs::read(&fixture.capture).unwrap()).unwrap();
        capture["threads"][0]["id"] = json!("Té🤖");
        capture["threads"][0]["openingCommentId"] = json!("Cé🤖");
        capture["threads"][0]["comments"][0]["id"] = json!("Cé🤖");
        fs::write(&fixture.capture, serde_json::to_vec(&capture).unwrap()).unwrap();
        let path = Fixture::path(&fixture.capture);
        let classification = fixture.root.join("classification.json");
        fs::write(&classification, bytes).unwrap();
        page(fixture.native(&[
            "set-authorship",
            "--path",
            path,
            "--classification-path",
            Fixture::path(&classification),
        ]));
        let after = page(fixture.native(&[
            "read",
            "--path",
            path,
            "--query",
            "comments",
            "--thread-id",
            "Té🤖",
        ]));
        assert_eq!(after["items"][0]["authorship"], "human");
        assert_eq!(after["items"][0]["threadId"], "Té🤖");
        assert_eq!(after["items"][0]["commentId"], "Cé🤖");
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn malformed_classification_files_report_invalid_input_without_writing() {
    let fixture = Fixture::new();
    let classification = fixture.root.join("classification.json");
    fs::write(&classification, [0xff, 0xfe, b'[', 0, b'{', 0]).unwrap();
    let output = fixture.native(&[
        "set-authorship",
        "--path",
        Fixture::path(&fixture.capture),
        "--classification-path",
        Fixture::path(&classification),
    ]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.starts_with("invalidInput: "), "{error}");
    assert!(!PathBuf::from(format!("{}.authorship.json", fixture.capture.display())).exists());
}

/// Isolates every process transaction in an OS-managed temporary directory.
struct Fixture {
    directory: TempDir,
    root: PathBuf,
    capture: PathBuf,
    request: PathBuf,
    diagnostics: PathBuf,
}

impl Fixture {
    /// Copies the immutable shared contract into an independent working directory.
    fn new() -> Self {
        let directory = Builder::new().prefix("context-test-").tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let capture = root.join("capture space é.json");
        fs::copy(
            repository().join("tests/fixtures/ss-review-query-capture.json"),
            &capture,
        )
        .unwrap();
        Self {
            request: root.join("request.json"),
            diagnostics: root.join("input-diagnostics.json"),
            directory,
            root,
            capture,
        }
    }

    /// Returns a path suitable for separate process arguments.
    fn path(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    /// Invokes the compiled native executable without a provider.
    fn native(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .args(["context"])
            .args(arguments)
            .current_dir(self.directory.path())
            .output()
            .unwrap()
    }

    /// Runs the native context command with no provider executable on PATH.
    fn native_without_provider(&self, arguments: &[&str]) -> Output {
        let empty = self.root.join("empty provider path");
        fs::create_dir_all(&empty).unwrap();
        Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .args(["context"])
            .args(arguments)
            .env("PATH", empty)
            .current_dir(&self.root)
            .output()
            .unwrap()
    }

    /// Writes a capture whose escaped content requires continuation.
    fn long_capture(&self) -> String {
        let mut capture: Value = serde_json::from_slice(&fs::read(&self.capture).unwrap()).unwrap();
        // Mixed-width characters exercise UTF-16 offsets and the encoded byte budget.
        let text = "🤖\"é\n".repeat(6000);
        capture["pullRequest"]["description"] = json!(text);
        fs::write(&self.capture, serde_json::to_vec(&capture).unwrap()).unwrap();
        text
    }
}

/// Locates the active checkout without relying on the caller's working directory.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned()
}

/// Checks the process boundary, including the newline in the output budget.
fn page(output: Output) -> Value {
    let Output {
        status,
        stdout,
        stderr,
    } = output;
    assert!(
        status.success(),
        "process failed: {}",
        String::from_utf8_lossy(&stderr)
    );
    assert!(stderr.is_empty());
    assert!(stdout.len() <= 16_384);
    assert!(stdout.ends_with(b"\n"));
    serde_json::from_slice(&stdout).unwrap()
}

/// Removes only the process line ending so JSON bytes can be compared directly.
fn line_payload(output: &[u8]) -> &[u8] {
    let output = output.strip_suffix(b"\n").expect("output must end in LF");
    output.strip_suffix(b"\r").unwrap_or(output)
}

/// Ensures a rejected request neither leaks stdout nor mutates persisted data.
fn rejected(output: Output) {
    let Output {
        status,
        stdout,
        stderr,
    } = output;
    assert!(!status.success());
    assert!(stdout.is_empty());
    assert!(!stderr.is_empty());
}

/// Ensures a rejected process reports the expected input-validation cause.
fn rejected_with_diagnostic(output: Output, diagnostic: &str) {
    let Output {
        status,
        stdout,
        stderr,
    } = output;
    assert!(!status.success());
    assert!(stdout.is_empty());
    let stderr = String::from_utf8(stderr).unwrap();
    assert!(stderr.starts_with("invalidInput: "), "{stderr}");
    assert!(stderr.contains(diagnostic), "{stderr}");
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn context_cli_preserves_relative_capture_bytes_and_rejects_unknown_schema() {
    let fixture = Fixture::new();
    let mut capture: Value = serde_json::from_slice(&fs::read(&fixture.capture).unwrap()).unwrap();
    let body = "2026-08-04T10:33:54.677Z\r\nReview café 🤖";
    capture["threads"][0]["comments"][0]["content"] = json!(body);
    fs::write(&fixture.capture, serde_json::to_vec(&capture).unwrap()).unwrap();
    let original = fs::read(&fixture.capture).unwrap();
    let relative = fixture.capture.file_name().unwrap().to_str().unwrap();
    let output = page(fixture.native(&[
        "read",
        "--path",
        relative,
        "--query",
        "comments",
        "--thread-id",
        "T",
        "--comment-id",
        "C",
    ]));
    assert_eq!(output["items"][0]["content"], body);
    assert_eq!(fs::read(&fixture.capture).unwrap(), original);

    capture["schemaVersion"] = json!(99);
    fs::write(&fixture.capture, serde_json::to_vec(&capture).unwrap()).unwrap();
    let unsupported = fs::read(&fixture.capture).unwrap();
    rejected(fixture.native(&[
        "read",
        "--path",
        relative,
        "--query",
        "comments",
        "--thread-id",
        "T",
    ]));
    assert_eq!(fs::read(&fixture.capture).unwrap(), unsupported);
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn context_cli_preserves_direct_selector_arguments_and_projection() {
    let fixture = Fixture::new();
    let mut capture: Value = serde_json::from_slice(&fs::read(&fixture.capture).unwrap()).unwrap();
    let mut second = capture["threads"][0].clone();
    second["id"] = json!("second");
    second["context"]["filePath"] = json!("src/second.rs");
    second["openingCommentId"] = json!("second-comment");
    second["comments"][0]["id"] = json!("second-comment");
    capture["threads"]
        .as_array_mut()
        .unwrap()
        .push(second.clone());
    let mut global = second;
    global["id"] = json!("global");
    global["context"] = Value::Null;
    global["openingCommentId"] = json!("global-comment");
    global["comments"][0]["id"] = json!("global-comment");
    capture["threads"].as_array_mut().unwrap().push(global);
    fs::write(&fixture.capture, serde_json::to_vec(&capture).unwrap()).unwrap();
    let files = fixture.root.join("files.json");
    fs::write(&files, r#"["src/widget.rs","src/second.rs"]"#.as_bytes()).unwrap();
    for selector in [
        ["--files-json", r#"["src/widget.rs","src/second.rs"]"#],
        ["--files-path", Fixture::path(&files)],
    ] {
        let result = page(fixture.native(&[
            "read",
            "--path",
            Fixture::path(&fixture.capture),
            "--query",
            "threads",
            selector[0],
            selector[1],
        ]));
        assert_eq!(result["totalCount"], 2);
    }
    rejected_with_diagnostic(
        fixture.native(&[
            "read",
            "--path",
            Fixture::path(&fixture.capture),
            "--query",
            "threads",
            "accidental",
        ]),
        "unexpected argument 'accidental'",
    );
    let index = page(fixture.native(&[
        "read",
        "--path",
        Fixture::path(&fixture.capture),
        "--query",
        "comments",
        "--authorship",
        "indeterminate",
        "--index-only",
    ]));
    assert_eq!(index["totalCount"], 3);
    assert!(index["items"][0].get("content").is_none());
    assert!(index["items"][0]["contentLength"].as_u64().unwrap() > 0);
    for (selection, diagnostic) in [
        (
            "[]",
            "File selectors must be a nonempty JSON array of strings",
        ),
        (
            "{}",
            "File selectors must be a nonempty JSON array of strings",
        ),
        ("[null]", "File selectors must be strings"),
        ("[1]", "File selectors must be strings"),
        (
            "[\"\"]",
            "File selectors must be repository-relative paths without empty",
        ),
    ] {
        rejected_with_diagnostic(
            fixture.native(&[
                "read",
                "--path",
                Fixture::path(&fixture.capture),
                "--query",
                "threads",
                "--files-json",
                selection,
            ]),
            diagnostic,
        );
    }
    rejected_with_diagnostic(
        fixture.native(&[
            "read",
            "--path",
            Fixture::path(&fixture.capture),
            "--query",
            "threads",
            "--files-json",
            "",
        ]),
        "--files-json requires a nonempty JSON array of strings",
    );
    rejected_with_diagnostic(
        fixture.native(&[
            "read",
            "--path",
            Fixture::path(&fixture.capture),
            "--query",
            "threads",
            "--files-path",
            "",
        ]),
        "--files-path requires a nonempty file path",
    );
    rejected_with_diagnostic(
        fixture.native(&[
            "read",
            "--path",
            Fixture::path(&fixture.capture),
            "--query",
            "threads",
            "--files-json",
            r#"["src/widget.rs"]"#,
            "--files-path",
            Fixture::path(&files),
        ]),
        "cannot be used with",
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn context_cli_refuses_invalid_requests_before_provider_access() {
    let fixture = Fixture::new();
    for (arguments, diagnostic) in [
        (vec!["create"], "--output-directory"),
        (
            vec!["set-authorship", "--path", Fixture::path(&fixture.capture)],
            "required arguments were not provided",
        ),
        (
            vec![
                "set-authorship",
                "--path",
                Fixture::path(&fixture.capture),
                "--classification",
                "{}",
            ],
            "Classifications must be a JSON array",
        ),
    ] {
        rejected_with_diagnostic(fixture.native_without_provider(&arguments), diagnostic);
    }
    for (platform, diagnostic) in [
        (Some("githup"), "Unknown capture platform"),
        (None, "Capture requires a URL or platform"),
    ] {
        let mut arguments = vec![
            "create",
            "--organization",
            "octo",
            "--repository",
            "widget",
            "--pull-request-id",
            "7",
            "--output-directory",
            Fixture::path(&fixture.root),
        ];
        if let Some(platform) = platform {
            arguments.extend(["--platform", platform]);
        }
        rejected_with_diagnostic(fixture.native_without_provider(&arguments), diagnostic);
    }
    let capture_output = fixture.root.join("pr-context.json");
    rejected_with_diagnostic(
        fixture.native_without_provider(&[
            "create",
            "--url",
            "https://github.com/octo/widget/pull/7",
            "--output-directory",
            Fixture::path(&fixture.root),
            "--compare-path",
            Fixture::path(&capture_output),
        ]),
        "Give the capture a distinct --output-prefix",
    );

    let classification = fixture.root.join("classification.json");
    fs::write(&classification, b"[]").unwrap();
    rejected_with_diagnostic(
        fixture.native_without_provider(&[
            "set-authorship",
            "--path",
            Fixture::path(&fixture.capture),
            "--classification",
            "[]",
            "--classification-path",
            Fixture::path(&classification),
        ]),
        "cannot be used with",
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn authorship_cli_preserves_summary_and_file_input_contracts() {
    let inline = Fixture::new();
    let before = fs::read(&inline.capture).unwrap();
    let classification = r#"[{"threadId":"T","commentId":"C","kind":"Human"}]"#;
    let summary = page(inline.native(&[
        "set-authorship",
        "--path",
        Fixture::path(&inline.capture),
        "--classification",
        classification,
    ]));
    assert_eq!(
        summary,
        json!({
            "contextPath": inline.capture.to_str().unwrap(),
            "applied":1,
            "unchanged":0,
            "indeterminate":0,
            "isComplete":true
        })
    );
    assert_eq!(fs::read(&inline.capture).unwrap(), before);

    let from_file = Fixture::new();
    let classification_path = from_file.root.join("classification.json");
    fs::write(&classification_path, classification).unwrap();
    page(from_file.native(&[
        "set-authorship",
        "--path",
        Fixture::path(&from_file.capture),
        "--classification-path",
        Fixture::path(&classification_path),
    ]));
    let inline_sidecar = PathBuf::from(format!("{}.authorship.json", inline.capture.display()));
    let file_sidecar = PathBuf::from(format!("{}.authorship.json", from_file.capture.display()));
    assert_eq!(
        fs::read(&inline_sidecar).unwrap(),
        fs::read(&file_sidecar).unwrap()
    );
    let effective = page(from_file.native(&[
        "read",
        "--path",
        Fixture::path(&from_file.capture),
        "--query",
        "comments",
        "--thread-id",
        "T",
        "--comment-id",
        "C",
    ]));
    assert_eq!(effective["items"][0]["authorship"], "human");
    assert!(
        effective["items"][0]["authorshipEvidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|evidence| evidence == "classification:reviewed")
    );
}

/// Fails immediately if the initial diagnostic lock unexpectedly contends.
struct NoWait;

impl Clock for NoWait {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        panic!("initial diagnostic lock must not wait")
    }
}

/// Publishes a concurrent update only after the operation reports contention.
struct DiagnosticClock<'a> {
    lock: RefCell<Option<FileTransaction<'a>>>,
    staged: Vec<u8>,
    waits: Cell<u32>,
}

impl Clock for DiagnosticClock<'_> {
    fn now(&self) -> Timestamp {
        panic!("diagnostic transactions do not read wall-clock time")
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        assert_eq!(self.waits.get(), 0, "unexpected repeated contention");
        self.waits.set(1);
        let transaction = self.lock.borrow_mut().take().expect("lock is held");
        transaction.write_bytes(&self.staged)?;
        drop(transaction);
        Ok(())
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native process and real file locks")]
#[cfg_attr(
    mutants,
    ignore = "the handshake requires both participants to progress"
)]
fn concurrent_native_diagnostic_updates_are_not_lost() {
    // Other tests launch processes; isolate the lock holder from their fork/exec windows.
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "diagnostic_update_child",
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
#[ignore = "launched by the isolated diagnostic overlap test"]
#[cfg_attr(miri, ignore = "requires a native process and real file locks")]
#[cfg_attr(
    mutants,
    ignore = "the handshake requires both participants to progress"
)]
fn diagnostic_update_child() {
    let fixture = Fixture::new();
    page(fixture.native(&[
        "diagnostics",
        "--path",
        Fixture::path(&fixture.diagnostics),
        "--record",
        "setupCalls",
    ]));
    let no_wait = NoWait;
    let transaction = FileTransaction::open(&fixture.diagnostics, &no_wait).unwrap();
    let mut staged: Value =
        serde_json::from_slice(&transaction.read_bytes().unwrap().unwrap()).unwrap();
    staged["counts"]["setupCalls"] = json!(2);
    let clock = DiagnosticClock {
        lock: RefCell::new(Some(transaction)),
        staged: serde_json::to_vec(&staged).unwrap(),
        waits: Cell::new(0),
    };
    increment_diagnostic(&fixture.diagnostics, "setupCalls", NonZeroU32::MIN, &clock).unwrap();
    assert_eq!(clock.waits.get(), 1);
    let result =
        page(fixture.native(&["diagnostics", "--path", Fixture::path(&fixture.diagnostics)]));
    assert_eq!(result["counts"]["setupCalls"], 3);
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn direct_queries_match_canonical_fixture() {
    let fixture = Fixture::new();
    let expected: Value = serde_json::from_slice(
        &fs::read(repository().join("tests/fixtures/ss-review-query-expected.json")).unwrap(),
    )
    .unwrap();
    let before = fs::read(&fixture.capture).unwrap();
    for (query, native) in [
        ("metadata", vec!["--field", "title"]),
        ("comments", vec!["--thread-id", "T", "--comment-id", "C"]),
    ] {
        let mut args = vec![
            "read",
            "--path",
            Fixture::path(&fixture.capture),
            "--query",
            query,
        ];
        args.extend(native);
        let native_output = fixture.native(&args);
        if query == "metadata" {
            assert_eq!(
                native_output.stdout,
                concat!(
                    "{\"schemaVersion\":1,\"query\":\"metadata\",",
                    "\"snapshotId\":\"C95B3A6F75D23AB0648EB8EDA7E813B16DE654E13151B3209EF1B6BCB0AB73DC\",",
                    "\"totalCount\":1,\"items\":[{\"field\":\"title\",\"content\":\"Widget\",",
                    "\"contentOffset\":0,\"contentLength\":6,\"contentComplete\":true}],",
                    "\"nextCursor\":null,\"complete\":true}\n"
                ).as_bytes()
            );
        } else {
            assert_eq!(
                native_output.stdout,
                concat!(
                    "{\"schemaVersion\":1,\"query\":\"comments\",",
                    "\"snapshotId\":\"C95B3A6F75D23AB0648EB8EDA7E813B16DE654E13151B3209EF1B6BCB0AB73DC\",",
                    "\"totalCount\":1,\"items\":[{\"threadId\":\"T\",",
                    "\"url\":\"https://example.invalid/thread/T\",\"openingCommentId\":\"C\",",
                    "\"kind\":\"text\",\"resolution\":\"resolved\",\"isOutdated\":true,",
                    "\"context\":{\"filePath\":\"src/widget.rs\",\"side\":\"right\",\"startLine\":4,\"endLine\":4},",
                    "\"decision\":null,\"isAuthoredBySelf\":false,\"eventUtc\":\"2026-10-01T12:00:00Z\",",
                    "\"lastUpdatedUtc\":null,\"commentId\":\"C\",\"commentUrl\":\"https://example.invalid/comment/C\",",
                    "\"parentId\":null,\"author\":{\"id\":\"person\",\"displayName\":\"Reviewer\"},",
                    "\"authorship\":\"indeterminate\",\"authorshipEvidence\":[],\"threadIsAuthoredBySelf\":false,",
                    "\"publishedUtc\":\"2026-10-01T12:00:00Z\",\"lastEditedUtc\":null,",
                    "\"content\":\"Quoted \\\"widget\\\"\\n🤖 evidence\",\"contentOffset\":0,",
                    "\"contentLength\":27,\"contentComplete\":true}],\"nextCursor\":null,\"complete\":true}\n"
                ).as_bytes()
            );
        }
        let native = page(native_output);
        assert_eq!(native, expected[query]);
    }
    assert_eq!(fs::read(&fixture.capture).unwrap(), before);
}

/// Projects a capture into the complete comment page contract consumed by agents.
fn expected_comment_page(capture: &Value, snapshot: &Value) -> Value {
    let mut items = Vec::new();
    for thread in capture["threads"].as_array().unwrap() {
        for comment in thread["comments"].as_array().unwrap() {
            let content = comment["content"].as_str().unwrap();
            items.push(json!({
                "threadId": thread["id"],
                "url": thread["url"],
                "openingCommentId": thread["openingCommentId"],
                "kind": thread["kind"],
                "resolution": thread["resolution"],
                "isOutdated": thread["isOutdated"],
                "context": thread["context"],
                "decision": thread["decision"],
                "isAuthoredBySelf": comment["isAuthoredBySelf"],
                "eventUtc": thread["eventUtc"],
                "lastUpdatedUtc": thread["lastUpdatedUtc"],
                "commentId": comment["id"],
                "commentUrl": comment["url"],
                "parentId": comment["parentId"],
                "author": comment["author"],
                "authorship": comment["authorship"],
                "authorshipEvidence": comment["authorshipEvidence"],
                "threadIsAuthoredBySelf": thread["isAuthoredBySelf"],
                "publishedUtc": comment["publishedUtc"],
                "lastEditedUtc": comment["lastEditedUtc"],
                "content": content,
                "contentOffset": 0,
                "contentLength": content.encode_utf16().count(),
                "contentComplete": true
            }));
        }
    }

    json!({
        "schemaVersion": 1,
        "query": "comments",
        "snapshotId": snapshot,
        "totalCount": items.len(),
        "items": items,
        "nextCursor": null,
        "complete": true
    })
}

/// Keeps provider-specific context reads equivalent while leaving captures and sidecars unchanged.
#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn provider_context_reads_preserve_unicode_and_classified_change_pages() {
    let fixture = Fixture::new();
    let fixture_root = repository().join("tests/fixtures/ss-review-native-capture");
    for (provider, thread_id, comment_id, expected_count) in [
        ("github", "PRRT_1", "PRRC_1", 1),
        ("azure-devops", "101", "1", 2),
    ] {
        let previous = fixture.root.join(format!("{provider}-baseline-雪.json"));
        let current = fixture.root.join(format!("{provider}-refresh-雪.json"));
        fs::copy(
            fixture_root.join(format!("{provider}-expected.json")),
            &previous,
        )
        .unwrap();
        fs::copy(
            fixture_root.join(format!("{provider}-refresh-expected.json")),
            &current,
        )
        .unwrap();
        let golden: Value = serde_json::from_slice(
            &fs::read(fixture_root.join(format!("{provider}-refresh-parity.json"))).unwrap(),
        )
        .unwrap();
        let previous_capture: Value =
            serde_json::from_slice(&fs::read(&previous).unwrap()).unwrap();
        let previous_bytes = fs::read(&previous).unwrap();
        let current_bytes = fs::read(&current).unwrap();

        let baseline = page(fixture.native(&[
            "read",
            "--path",
            Fixture::path(&previous),
            "--query",
            "comments",
            "--thread-id",
            thread_id,
        ]));
        assert_eq!(
            baseline,
            expected_comment_page(&previous_capture, &golden["baselineSnapshot"])
        );

        let changes = page(fixture.native(&[
            "read",
            "--path",
            Fixture::path(&current),
            "--query",
            "changes",
            "--compare-path",
            Fixture::path(&previous),
        ]));
        assert_eq!(changes["query"], "changes");
        assert_eq!(changes["complete"], true);
        assert_eq!(
            changes["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["change"] == "commentsEdited")
                .count(),
            1
        );

        let previous_sidecar = PathBuf::from(format!("{}.authorship.json", previous.display()));
        let current_sidecar = PathBuf::from(format!("{}.authorship.json", current.display()));
        fs::write(
            &previous_sidecar,
            serde_json::to_vec(&golden["baselineDecisions"]).unwrap(),
        )
        .unwrap();
        fs::write(
            &current_sidecar,
            serde_json::to_vec(&golden["refreshDecisions"]).unwrap(),
        )
        .unwrap();
        let previous_sidecar_bytes = fs::read(&previous_sidecar).unwrap();
        let current_sidecar_bytes = fs::read(&current_sidecar).unwrap();

        let baseline = page(fixture.native(&[
            "read",
            "--path",
            Fixture::path(&previous),
            "--query",
            "comments",
            "--thread-id",
            thread_id,
        ]));
        assert_eq!(baseline["snapshotId"], golden["classifiedSnapshot"]);
        assert_eq!(baseline["totalCount"], expected_count);

        let refresh = page(fixture.native(&[
            "read",
            "--path",
            Fixture::path(&current),
            "--query",
            "comments",
            "--thread-id",
            thread_id,
        ]));
        assert_eq!(
            refresh,
            expected_comment_page(&golden["refreshEffective"], &golden["refreshSnapshot"])
        );

        let changes = page(fixture.native(&[
            "read",
            "--path",
            Fixture::path(&current),
            "--query",
            "changes",
            "--compare-path",
            Fixture::path(&previous),
        ]));
        assert_eq!(
            changes,
            json!({
                "schemaVersion": 1,
                "query": "changes",
                "snapshotId": golden["refreshSnapshot"],
                "totalCount": 2,
                "items": [
                    {
                        "change": "commentsEdited",
                        "capture": "both",
                        "threadId": thread_id,
                        "commentId": comment_id
                    },
                    {
                        "change": "reviewEvidence",
                        "capture": "both"
                    }
                ],
                "nextCursor": null,
                "complete": true
            })
        );
        assert_eq!(fs::read(&previous).unwrap(), previous_bytes);
        assert_eq!(fs::read(&current).unwrap(), current_bytes);
        assert_eq!(fs::read(&previous_sidecar).unwrap(), previous_sidecar_bytes);
        assert_eq!(fs::read(&current_sidecar).unwrap(), current_sidecar_bytes);
    }
}

#[test]
fn line_payload_preserves_json_bytes_with_either_line_ending() {
    let json = b"{\"text\":\"a\\nb\"}";
    assert_eq!(line_payload(b"{\"text\":\"a\\nb\"}\n"), json);
    assert_eq!(line_payload(b"{\"text\":\"a\\nb\"}\r\n"), json);
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn direct_pagination_preserves_utf16_offsets() {
    let fixture = Fixture::new();
    let text = fixture.long_capture();
    let before = fs::read(&fixture.capture).unwrap();
    let mut cursor = String::new();
    let mut seen = HashSet::new();
    let mut content = String::new();
    // The output budget reserves the platform line ending, changing later fragments.
    let expected_hashes = if cfg!(windows) {
        [
            "E6378B5C2F381AD355CCD50774CE6E30F778668C41D9211E16B32B12A41CC4AF",
            "E4F152E6E85B4B4587C5CEB4D04056D723C9E412426E86D36024B18FAC4ACEA1",
            "CCA2DBCC627E6122BC21A05080AE403213F7135F5A1DEF36B23E5B6090CCDDA5",
            "263AE81F3409CD51058591927FFA11E3BEF365BC4BD2223DA428BA69D0F0C420",
        ]
    } else {
        [
            "E6378B5C2F381AD355CCD50774CE6E30F778668C41D9211E16B32B12A41CC4AF",
            "E4F152E6E85B4B4587C5CEB4D04056D723C9E412426E86D36024B18FAC4ACEA1",
            "8F9FED2E7AB58EA94F6889CA0FEA872852F1855927075A37B059348038FF596E",
            "170E3FB30EFAFB4C285DDB51501F8225F448B9FB6B9BCC0216CB64A6699811ED",
        ]
    };
    // The chosen fixture needs only a few pages; the bound catches stalled pagination.
    for page_index in 0..64 {
        let mut native = vec![
            "read",
            "--path",
            Fixture::path(&fixture.capture),
            "--query",
            "metadata",
            "--field",
            "description",
            "--page-size",
            "1",
        ];
        if !cursor.is_empty() {
            native.extend(["--cursor", &cursor]);
        }
        let output = fixture.native(&native);
        assert_eq!(
            format!("{:X}", Sha256::digest(line_payload(&output.stdout))),
            expected_hashes[page_index],
            "page {page_index}"
        );
        let native = page(output);
        let items = native["items"].as_array().unwrap();
        assert!(!items.is_empty());
        for item in items {
            assert_eq!(
                usize::try_from(item["contentOffset"].as_u64().unwrap()).unwrap(),
                content.encode_utf16().count()
            );
            assert_eq!(
                usize::try_from(item["contentLength"].as_u64().unwrap()).unwrap(),
                text.encode_utf16().count()
            );
            content.push_str(item["content"].as_str().unwrap());
        }
        if native["complete"].as_bool().unwrap() {
            assert_eq!(page_index + 1, expected_hashes.len());
            assert!(native["nextCursor"].is_null());
            assert_eq!(content, text);
            assert_eq!(fs::read(&fixture.capture).unwrap(), before);
            return;
        }
        cursor = native["nextCursor"].as_str().unwrap().to_owned();
        assert!(seen.insert(cursor.clone()), "cursor must advance");
    }
    panic!("query did not complete within the fixture page bound");
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn saved_requests_resume_and_restart_explicitly() {
    let fixture = Fixture::new();
    fixture.long_capture();
    let capture = Fixture::path(&fixture.capture);
    let request = Fixture::path(&fixture.request);
    let diagnostics = Fixture::path(&fixture.diagnostics);
    let prepared = page(fixture.native(&[
        "prepare",
        "--path",
        capture,
        "--request-path",
        request,
        "--input-diagnostics-path",
        diagnostics,
        "--query",
        "metadata",
        "--field",
        "description",
        "--page-size",
        "1",
    ]));
    let record: Value = serde_json::from_slice(&fs::read(&fixture.request).unwrap()).unwrap();
    assert_eq!(
        record,
        json!({
            "schemaVersion":1,"path":capture,"comparePath":null,
            "snapshotId":prepared["snapshotId"],"baselineId":null,
            "options":{"query":"metadata","field":"description","files":[],"scope":"all",
                "kind":"","resolution":"","threadId":"","commentId":"","authorship":"",
                "indexOnly":false,"text":"","pageSize":1},
            "requestId":prepared["requestId"],"diagnosticsPath":diagnostics,
            "lastPage":null,"lastPageCursor":null
        })
    );
    let native_read = || fixture.native(&["read-saved", "--request-path", request]);
    let first = page(native_read());
    assert_eq!(page(native_read()), first);
    assert!(!first["complete"].as_bool().unwrap());
    let second = page(fixture.native(&["read-saved", "--request-path", request, "--next"]));
    assert_ne!(first, second);
    assert_eq!(page(native_read()), second);

    let mut capture_data: Value =
        serde_json::from_slice(&fs::read(&fixture.capture).unwrap()).unwrap();
    capture_data["pullRequest"]["title"] = json!("changed");
    fs::write(&fixture.capture, serde_json::to_vec(&capture_data).unwrap()).unwrap();
    let saved = fs::read(&fixture.request).unwrap();
    rejected(native_read());
    assert_eq!(fs::read(&fixture.request).unwrap(), saved);
    let restarted = page(fixture.native(&["read-saved", "--request-path", request, "--restart"]));
    assert_ne!(restarted["snapshotId"], first["snapshotId"]);
    assert_eq!(page(native_read()), restarted);
    let sidecar = page(fixture.native(&["diagnostics", "--path", diagnostics]));
    assert_eq!(sidecar["counts"]["setupCalls"], 1);
    assert_eq!(sidecar["counts"]["cursorRestarts"], 1);
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn conflicting_saved_actions_do_not_start_a_transaction() {
    let fixture = Fixture::new();
    let request = Fixture::path(&fixture.request);
    let output = fixture.native(&[
        "read-saved",
        "--request-path",
        request,
        "--next",
        "--restart",
    ]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("invalidInput: "), "{stderr}");
    assert!(!fixture.request.exists());
    assert!(!fixture.root.join("request.json.lock").exists());
    assert!(!fixture.diagnostics.exists());
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn malformed_prepare_records_diagnostics_and_names_the_kebab_case_field() {
    let fixture = Fixture::new();
    let output = fixture.native(&[
        "prepare",
        "--path",
        Fixture::path(&fixture.capture),
        "--request-path",
        Fixture::path(&fixture.request),
        "--input-diagnostics-path",
        Fixture::path(&fixture.diagnostics),
        "--query",
        "MeTaDaTa",
    ]);
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("--field"), "{error}");
    assert!(!error.contains("-Field"), "{error}");
    let diagnostics: Value =
        serde_json::from_slice(&fs::read(&fixture.diagnostics).unwrap()).unwrap();
    assert_eq!(diagnostics["counts"]["setupCalls"], 1);
    assert_eq!(diagnostics["counts"]["malformedQueryFailures"], 1);
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn malformed_saved_requests_are_rejected_without_mutation() {
    for missing in [true, false] {
        let fixture = Fixture::new();
        let capture = Fixture::path(&fixture.capture);
        let request = Fixture::path(&fixture.request);
        let diagnostics = Fixture::path(&fixture.diagnostics);
        page(fixture.native(&[
            "prepare",
            "--path",
            capture,
            "--request-path",
            request,
            "--input-diagnostics-path",
            diagnostics,
            "--query",
            "metadata",
            "--field",
            "title",
        ]));
        let mut record: Value =
            serde_json::from_slice(&fs::read(&fixture.request).unwrap()).unwrap();
        if missing {
            record["options"].as_object_mut().unwrap().remove("files");
        } else {
            record["options"]["unknown"] = json!("unexpected");
        }

        fs::write(&fixture.request, serde_json::to_vec(&record).unwrap()).unwrap();
        let saved = fs::read(&fixture.request).unwrap();
        let captured = fs::read(&fixture.capture).unwrap();
        let sidecar = fs::read(&fixture.diagnostics).unwrap();
        rejected(fixture.native(&["read-saved", "--request-path", request]));
        assert_eq!(fs::read(&fixture.request).unwrap(), saved);
        assert_eq!(fs::read(&fixture.capture).unwrap(), captured);
        assert_eq!(fs::read(&fixture.diagnostics).unwrap(), sidecar);
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn unicode_metadata_is_preserved_in_current_and_baseline() {
    let fixture = Fixture::new();
    let baseline = fixture.root.join("baseline.json");
    let mut capture: Value = serde_json::from_slice(&fs::read(&fixture.capture).unwrap()).unwrap();
    let author = json!({"displayName": "Élodie 東京", "地域": "München 🤖"});
    capture["pullRequest"]["author"] = author.clone();
    let original = serde_json::to_vec(&capture).unwrap();
    fs::write(&fixture.capture, &original).unwrap();
    fs::write(&baseline, &original).unwrap();
    let result = page(fixture.native(&[
        "read",
        "--path",
        Fixture::path(&fixture.capture),
        "--query",
        "metadata",
        "--field",
        "author",
    ]));
    assert_eq!(result["items"][0]["value"], author);
    let changes = page(fixture.native(&[
        "read",
        "--path",
        Fixture::path(&fixture.capture),
        "--query",
        "changes",
        "--compare-path",
        Fixture::path(&baseline),
    ]));
    assert_eq!(changes["totalCount"], 0);
    assert_eq!(fs::read(&fixture.capture).unwrap(), original);
    assert_eq!(fs::read(&baseline).unwrap(), original);
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn duplicate_capture_keys_are_rejected_without_mutation() {
    let fixture = Fixture::new();
    let baseline = fixture.root.join("baseline.json");
    let original = fs::read_to_string(&fixture.capture).unwrap();
    let invalid = original.replacen('{', "{\"schemaVersion\":3,", 1);
    fs::write(&fixture.capture, &invalid).unwrap();
    rejected(fixture.native(&[
        "read",
        "--path",
        Fixture::path(&fixture.capture),
        "--query",
        "metadata",
        "--field",
        "title",
    ]));
    assert_eq!(fs::read_to_string(&fixture.capture).unwrap(), invalid);

    fs::write(&fixture.capture, &original).unwrap();
    fs::write(&baseline, &invalid).unwrap();
    rejected(fixture.native(&[
        "read",
        "--path",
        Fixture::path(&fixture.capture),
        "--query",
        "changes",
        "--compare-path",
        Fixture::path(&baseline),
    ]));
    assert_eq!(fs::read_to_string(&fixture.capture).unwrap(), original);
    assert_eq!(fs::read_to_string(&baseline).unwrap(), invalid);
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn malformed_captures_fail_and_empty_discussions_remain_readable() {
    let fixture = Fixture::new();
    let mut capture: Value = serde_json::from_slice(&fs::read(&fixture.capture).unwrap()).unwrap();
    capture["threads"][0]["comments"][0]
        .as_object_mut()
        .unwrap()
        .remove("content");
    let malformed = serde_json::to_vec(&capture).unwrap();
    fs::write(&fixture.capture, &malformed).unwrap();
    rejected(fixture.native(&[
        "read",
        "--path",
        Fixture::path(&fixture.capture),
        "--query",
        "threads",
    ]));
    assert_eq!(fs::read(&fixture.capture).unwrap(), malformed);

    capture["threads"] = json!([]);
    fs::write(&fixture.capture, serde_json::to_vec(&capture).unwrap()).unwrap();
    let result = page(fixture.native(&[
        "read",
        "--path",
        Fixture::path(&fixture.capture),
        "--query",
        "threads",
    ]));
    assert_eq!(result["totalCount"], 0);
    assert_eq!(result["items"], json!([]));
    assert_eq!(result["complete"], true);
}

#[test]
fn unicode_simple_case_search_uses_literal_text_and_utf16_offsets() {
    let mut capture: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/ss-review-query-capture.json"
    ))
    .unwrap();
    // Pairs include non-ASCII, supplementary-plane and nontrivial simple folds.
    for (body, needle) in [
        ("É", "é"),
        ("Σ", "ς"),
        ("K", "k"),
        ("ẞ", "ß"),
        ("ſ", "S"),
        ("ᾀ", "ᾈ"),
        ("𐐀", "𐐨"),
    ] {
        let text = format!("a🤖{body} suffix");
        capture["pullRequest"]["description"] = json!(text);
        let options = normalize_options(&json!({"query":"search", "text":needle})).unwrap();
        let result: Value =
            serde_json::from_str(&query(&capture, &options, None, None).unwrap()).unwrap();
        assert_eq!(result["totalCount"], 1, "search for {needle:?} in {body:?}");
        let item = &result["items"][0];
        assert_eq!(item["field"], "description");
        assert_eq!(item["matchOffset"], 3);
        assert_eq!(item["excerptOffset"], 0);
        assert_eq!(item["excerpt"], text);
        assert_eq!(
            usize::try_from(item["contentLength"].as_u64().unwrap()).unwrap(),
            text.encode_utf16().count()
        );
    }

    capture["pullRequest"]["description"] = json!("a🤖Straße ﬃ é");
    for needle in ["STRASSE", "ffi", "e\u{301}", ".*"] {
        let options = normalize_options(&json!({"query":"search", "text":needle})).unwrap();
        let result: Value =
            serde_json::from_str(&query(&capture, &options, None, None).unwrap()).unwrap();
        assert_eq!(result["totalCount"], 0, "search for {needle:?}");
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn unicode_search_crosses_the_process_boundary() {
    let fixture = Fixture::new();
    let mut capture: Value = serde_json::from_slice(&fs::read(&fixture.capture).unwrap()).unwrap();
    capture["pullRequest"]["description"] = json!("a🤖É suffix");
    fs::write(&fixture.capture, serde_json::to_vec(&capture).unwrap()).unwrap();
    let result = page(fixture.native(&[
        "read",
        "--path",
        Fixture::path(&fixture.capture),
        "--query",
        "search",
        "--text",
        "é",
    ]));
    assert_eq!(result["totalCount"], 1);
    assert_eq!(result["items"][0]["matchOffset"], 3);
    assert_eq!(result["items"][0]["excerpt"], "a🤖É suffix");
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn duplicate_classification_properties_are_rejected_without_writing() {
    for existing in [false, true] {
        let fixture = Fixture::new();
        let capture = Fixture::path(&fixture.capture);
        let capture_bytes = fs::read(&fixture.capture).unwrap();
        let sidecar = PathBuf::from(format!("{capture}.authorship.json"));
        let sidecar_bytes = if existing {
            page(fixture.native(&[
                "set-authorship",
                "--path",
                capture,
                "--classification",
                "[]",
            ]));
            Some(fs::read(&sidecar).unwrap())
        } else {
            None
        };
        for batch in [
            r#"[{"threadId":"T","commentId":"C","kind":"human","kind":"agent"}]"#,
            r#"[{"threadId":"T","commentId":"C","kind":"human","\u006bind":"agent"}]"#,
            r#"[{"threadId":"other","threadId":"T","commentId":"C","kind":"human"}]"#,
            r#"[{"threadId":"T","commentId":"C","kind":"human","Kind":"agent"}]"#,
        ] {
            let classification = fixture.root.join("classification.json");
            fs::write(&classification, batch).unwrap();
            for (option, value) in [
                ("--classification", batch),
                ("--classification-path", Fixture::path(&classification)),
            ] {
                let output = fixture.native(&["set-authorship", "--path", capture, option, value]);
                assert!(!output.status.success());
                assert!(output.stdout.is_empty());
                let error = String::from_utf8(output.stderr).unwrap();
                assert!(error.starts_with("invalidInput: "), "{error}");
                assert_eq!(fs::read(&fixture.capture).unwrap(), capture_bytes);
                if let Some(bytes) = &sidecar_bytes {
                    assert_eq!(&fs::read(&sidecar).unwrap(), bytes);
                } else {
                    assert!(!sidecar.exists());
                }
            }
        }
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn authorship_sidecar_invalidates_native_saved_snapshot() {
    let fixture = Fixture::new();
    let capture = Fixture::path(&fixture.capture);
    let request = Fixture::path(&fixture.request);
    let diagnostics = Fixture::path(&fixture.diagnostics);
    let prepared = page(fixture.native(&[
        "prepare",
        "--path",
        capture,
        "--request-path",
        request,
        "--input-diagnostics-path",
        diagnostics,
        "--query",
        "comments",
        "--thread-id",
        "T",
        "--comment-id",
        "C",
    ]));
    let snapshot = prepared["snapshotId"].as_str().unwrap();
    let raw = fs::read(&fixture.capture).unwrap();
    page(fixture.native(&[
        "set-authorship",
        "--path",
        capture,
        "--classification",
        r#"[{"threadId":"T","commentId":"C","kind":"human"}]"#,
    ]));
    let sidecar = PathBuf::from(format!("{capture}.authorship.json"));
    let sidecar_before = fs::read(&sidecar).unwrap();
    let saved = fs::read(&fixture.request).unwrap();
    rejected(fixture.native(&["read-saved", "--request-path", request]));
    assert_eq!(fs::read(&fixture.request).unwrap(), saved);
    let native = page(fixture.native(&["read-saved", "--request-path", request, "--restart"]));
    assert_eq!(
        native,
        page(fixture.native(&["read-saved", "--request-path", request]))
    );
    assert_eq!(native["items"][0]["authorship"], "human");
    assert_ne!(native["snapshotId"], snapshot);
    assert_eq!(fs::read(&fixture.capture).unwrap(), raw);
    assert_eq!(fs::read(&sidecar).unwrap(), sidecar_before);

    let mut invalid: Value = serde_json::from_slice(&sidecar_before).unwrap();
    invalid["schemaVersion"] = json!(99);
    fs::write(&sidecar, serde_json::to_vec(&invalid).unwrap()).unwrap();
    let malformed = fs::read(&sidecar).unwrap();
    rejected(fixture.native(&[
        "read",
        "--path",
        capture,
        "--query",
        "comments",
        "--thread-id",
        "T",
    ]));
    assert_eq!(fs::read(&sidecar).unwrap(), malformed);
    assert_eq!(fs::read(&fixture.capture).unwrap(), raw);
}
