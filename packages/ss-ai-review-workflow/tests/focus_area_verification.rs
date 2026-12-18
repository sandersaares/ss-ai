//! Exercises bounded inspection, verification fencing, and late-referral recovery.
#![allow(
    clippy::indexing_slicing,
    reason = "Tests inspect fixed JSON response shapes"
)]

use std::fs;
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_workflow::focus_area_expansion::{
    Operation, ReferenceInput, ReferenceResult, update,
};
use ss_ai_review_workflow::focus_area_generation::{
    begin, bind_restore_locked, bind_snapshot_locked, invalidate_locked,
    invalidate_snapshot_locked, publish, record_confirmed_miss_locked, reopen_expansion,
};
use ss_ai_review_workflow::focus_area_leaf::{self, PrepareVerificationFinalizerOptions};
use ss_ai_review_workflow::focus_area_map::{MapOperation, assemble, update as update_map};
use ss_ai_review_workflow::focus_area_skeleton;
use ss_ai_review_workflow::focus_area_verify::{
    InspectMode, InspectOptions, VerificationOperation, VerificationOptions, inspect,
    update_verification,
};
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, ResourceLock, SystemClock, classification, fail,
};
use tempfile::{Builder, TempDir};

/// Makes unexpected verification lock contention fail without sleeping.
struct NoWait;

impl Clock for NoWait {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Status must not wait for an exclusive verification transaction")
    }
}

/// Reports the first contention point and blocks on explicit test permission.
struct ContentionClock {
    signal: Mutex<Option<Sender<()>>>,
    permit: Mutex<Receiver<()>>,
    /// Lets later retries proceed after the test releases the held transaction.
    ///
    /// Acquire and release ordering makes the release visible before a blocked
    /// retry starts relying on the test's permission.
    released: AtomicBool,
}

impl Clock for ContentionClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        if self.released.load(Ordering::Acquire) {
            thread::yield_now();
            return Ok(());
        }
        if let Some(signal) = self.signal.lock().unwrap().take() {
            signal.send(()).unwrap();
        }
        self.permit.lock().unwrap().recv().unwrap();
        self.released.store(true, Ordering::Release);
        Ok(())
    }
}

/// Owns one writable preparation session outside the checkout.
struct Fixture {
    session: PathBuf,
    _directory: TempDir,
}

impl Fixture {
    fn new(lines: &[&str]) -> Self {
        let directory = Builder::new()
            .prefix("ss-ai-focus-area-verification-")
            .tempdir()
            .unwrap();
        let session = directory.path().to_owned();
        fs::create_dir_all(session.join("is/aaaaaaaa")).unwrap();
        fs::write(
            session.join("is/aaaaaaaa/guide.md"),
            format!("{}\n", lines.join("\n")),
        )
        .unwrap();
        Self {
            session,
            _directory: directory,
        }
    }

    /// Resolves the immutable assembly selected by the generation pointer.
    fn assembly_directory(preparation: &Path) -> PathBuf {
        let current: Value =
            serde_json::from_slice(&fs::read(preparation.join("assembly-current.json")).unwrap())
                .unwrap();
        preparation.join(current["assemblyRelativeDir"].as_str().unwrap())
    }

    fn generation(&self) -> ss_ai_review_workflow::focus_area_generation::Generation {
        let clock = SystemClock::default();
        let identity = {
            let _operation = ResourceLock::open(
                &self.session.join("focus-area-cache-operation"),
                LockMode::Exclusive,
                &clock,
            )
            .unwrap();
            invalidate_locked(&self.session, &clock).unwrap();
            invalidate_snapshot_locked(&self.session, &clock).unwrap();
            let _snapshot = bind_snapshot_locked(
                &self.session,
                "aaaaaaaa",
                "is/aaaaaaaa",
                &[],
                None,
                &clock,
                |identity| {
                    Ok(serde_json::to_vec(&json!({
                        "schemaVersion": 2,
                        "snapshotIdentity": identity,
                        "revisionId": "aaaaaaaa",
                        "sourceRelativeDir": "is/aaaaaaaa",
                        "sourceDirectory": fs::canonicalize(self.session.join("is/aaaaaaaa")).unwrap(),
                        "mode": "UserInstructionsOnly",
                        "roots": [],
                        "externalFileCount": 0,
                        "repositoryFileCount": 0
                    }))?)
                },
            )
            .unwrap();
            let identity = bind_restore_locked(
                &self.session,
                &self.session.join("is/aaaaaaaa"),
                None,
                &clock,
            )
            .unwrap();
            record_confirmed_miss_locked(&self.session, &identity, &clock).unwrap();
            identity
        };
        begin(&self.session, &identity, &clock).unwrap()
    }
}

fn options<'a>(
    map_path: &'a Path,
    mode: InspectMode,
    after: Option<&'a str>,
    include_text: bool,
) -> InspectOptions<'a> {
    InspectOptions {
        map_path,
        mode,
        category_id: None,
        chapter_id: None,
        after,
        limit: NonZeroUsize::new(50).unwrap(),
        include_text,
    }
}

fn verification_options<'a>(generation_id: &'a str, map_path: &'a Path) -> VerificationOptions<'a> {
    VerificationOptions {
        map_path,
        generation_id: Some(generation_id),
        after: None,
        limit: NonZeroUsize::new(50).unwrap(),
    }
}

fn populated_map() -> Value {
    let span = |start, end| {
        json!({
            "root": "instruction-set-raw",
            "path": "guide.md",
            "startLine": start,
            "endLine": end
        })
    };
    let source = |start, end| {
        json!({
            "root": "instruction-set-source",
            "path": "guide.md",
            "startLine": start,
            "endLine": end
        })
    };
    let applicability = || {
        json!({
            "effectiveScope": "No explicit restriction; interpret the guideline in context.",
            "declarations": [],
            "origins": [],
            "uncertainties": []
        })
    };
    json!({
        "schemaVersion": 2,
        "categories": [{"id": "rules", "title": "Rules"}],
        "chapters": [
            {
                "id": "first",
                "categoryId": "rules",
                "content": span(1, 2),
                "sources": [source(1, 2)],
                "applicability": [applicability()]
            },
            {
                "id": "second",
                "categoryId": "rules",
                "content": span(3, 4),
                "sources": [source(3, 4)],
                "applicability": [applicability()]
            }
        ]
    })
}

fn assemble_populated(
    fixture: &Fixture,
) -> (
    ss_ai_review_workflow::focus_area_generation::Generation,
    PathBuf,
) {
    let generation = fixture.generation();
    let preparation = Path::new(&generation.session_state);
    update(preparation, Operation::Initialize, &SystemClock::default()).unwrap();
    update(preparation, Operation::Finalize, &SystemClock::default()).unwrap();
    let map_path = preparation.join("focus-area-map.json");
    update_map(
        preparation,
        &map_path,
        MapOperation::Append(serde_json::to_vec(&populated_map()).unwrap()),
        &SystemClock::default(),
    )
    .unwrap();
    assemble(preparation, &map_path, &SystemClock::default()).unwrap();
    (generation, map_path)
}

fn chapter_records(inspection: &Value, verdict: &str) -> Vec<Value> {
    inspection["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| {
            json!({
                "chapterId": chapter["id"],
                "observedDigest": chapter["chapterDigest"],
                "verdict": verdict,
                "defects": if verdict == "defect" {
                    json!([{
                        "ruleId": "invalid-effective-scope",
                        "defectType": "erroneousInclusion",
                        "affectedField": "effectiveScope",
                        "concreteImpact": "The rule is included for an unrelated change."
                    }])
                } else {
                    json!([])
                },
                "adjudication": null
            })
        })
        .collect()
}

fn record(
    preparation: &Path,
    generation_id: &str,
    map_path: &Path,
    mut input: Value,
) -> Result<Value, AppError> {
    if input["verdict"] == "clean" {
        let comparison = inspect(
            preparation,
            options(map_path, InspectMode::Compare, None, false),
            &SystemClock::default(),
        )?;
        let object = input
            .as_object_mut()
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Invalid test input"))?;
        object
            .entry("mapSha256")
            .or_insert_with(|| comparison["mapSha256"].clone());
        object
            .entry("outputsSha256")
            .or_insert_with(|| comparison["outputsSha256"].clone());
    }
    update_verification(
        preparation,
        VerificationOperation::Record(serde_json::to_vec(&input)?),
        verification_options(generation_id, map_path),
        &SystemClock::default(),
    )
}

#[test]
fn inspection_reports_stable_pages_digests_and_rendered_differences() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let clock = SystemClock::default();

    let summary = inspect(
        preparation,
        options(&map_path, InspectMode::Summary, None, false),
        &clock,
    )
    .unwrap();
    assert_eq!(summary["categoryCount"], 1);
    assert_eq!(summary["chapterCount"], 2);
    assert_eq!(
        summary["categories"][0]["chapterIds"],
        json!(["first", "second"])
    );

    let plain = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &clock,
    )
    .unwrap();
    let with_text = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, true),
        &clock,
    )
    .unwrap();
    assert_eq!(
        plain["chapters"][0]["chapterDigest"],
        with_text["chapters"][0]["chapterDigest"]
    );
    assert!(plain["chapters"][0].get("resolvedSpans").is_none());
    assert_eq!(
        with_text["chapters"][0]["resolvedSpans"]["content"]["text"],
        json!(["# One", "First."])
    );

    let mut first_page = options(&map_path, InspectMode::Chapters, None, false);
    first_page.limit = NonZeroUsize::new(1).unwrap();
    let first_page = inspect(preparation, first_page, &clock).unwrap();
    assert_eq!(first_page["returnedCount"], 1);
    assert_eq!(first_page["nextAfter"], "first");
    let mut second_page = options(&map_path, InspectMode::Chapters, Some("first"), false);
    second_page.limit = NonZeroUsize::new(1).unwrap();
    let second_page = inspect(preparation, second_page, &clock).unwrap();
    assert_eq!(second_page["chapters"][0]["id"], "second");
    assert_eq!(second_page["complete"], true);

    let compared = inspect(
        preparation,
        options(&map_path, InspectMode::Compare, None, false),
        &clock,
    )
    .unwrap();
    assert_eq!(compared["status"], "Matched");
    assert_eq!(compared["mismatchCount"], 0);

    fs::write(
        Fixture::assembly_directory(preparation).join("focus-areas/focus-rules.md"),
        "changed",
    )
    .unwrap();
    let compared = inspect(
        preparation,
        options(&map_path, InspectMode::Compare, None, false),
        &clock,
    )
    .unwrap();
    assert_eq!(compared["status"], "Mismatch");
    assert!(!compared.to_string().contains("ss-review applicability "));
}

#[test]
#[cfg(any(unix, windows))]
fn compare_accepts_a_non_canonical_session_path() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);

    #[cfg(unix)]
    let alias_directory = Builder::new()
        .prefix("ss-ai-focus-area-session-alias-")
        .tempdir()
        .unwrap();
    // A Unix symlink makes the caller path differ from the canonical path used
    // in the committed assembly record.
    #[cfg(unix)]
    let non_canonical_session = {
        let path = alias_directory.path().join("session");
        symlink(preparation, &path).unwrap();
        path
    };
    // Generation setup stores a canonical Windows path, while callers naturally
    // start from the TempDir's ordinary drive path.
    #[cfg(windows)]
    let non_canonical_session = fixture
        .session
        .join("fa")
        .join(preparation.file_name().unwrap());
    assert_ne!(
        non_canonical_session,
        fs::canonicalize(&non_canonical_session).unwrap()
    );

    let non_canonical_map_path = non_canonical_session.join(map_path.file_name().unwrap());
    let comparison = inspect(
        &non_canonical_session,
        options(&non_canonical_map_path, InspectMode::Compare, None, false),
        &SystemClock::default(),
    )
    .unwrap();

    assert_eq!(comparison["status"], "Matched");
    assert_eq!(comparison["mismatchCount"], 0);
    assert_eq!(comparison["categoriesFilePresent"], true);
    assert_eq!(comparison["categoriesFileMatches"], true);
    assert_eq!(comparison["returnedCount"], 2);
    assert!(
        comparison["chapters"]
            .as_array()
            .unwrap()
            .iter()
            .all(|chapter| {
                chapter["fileBytesMatch"] == true
                    && chapter["embeddedPresent"] == true
                    && chapter["embeddedMatchesMap"] == true
            })
    );
}

#[test]
fn compare_reports_invalid_artifact_trees_as_mismatches() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    fs::create_dir_all(Fixture::assembly_directory(preparation).join("focus-areas/unexpected"))
        .unwrap();
    let comparison = inspect(
        preparation,
        options(&map_path, InspectMode::Compare, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(comparison["status"], "Mismatch");
    assert!(comparison["mismatchCount"].as_u64().unwrap() > 0);

    let fixture = Fixture::new(&["# Rule", "Keep it."]);
    let generation = fixture.generation();
    let preparation = Path::new(&generation.session_state);
    fs::remove_dir_all(preparation.join("instruction-set-raw")).unwrap();
    fs::create_dir_all(preparation.join("instruction-set-raw")).unwrap();
    update(preparation, Operation::Initialize, &SystemClock::default()).unwrap();
    update(preparation, Operation::Finalize, &SystemClock::default()).unwrap();
    let map_path = preparation.join("focus-area-map.json");
    update_map(
        preparation,
        &map_path,
        MapOperation::Empty,
        &SystemClock::default(),
    )
    .unwrap();
    assemble(preparation, &map_path, &SystemClock::default()).unwrap();
    fs::remove_dir_all(Fixture::assembly_directory(preparation).join("focus-areas")).unwrap();
    let comparison = inspect(
        preparation,
        options(&map_path, InspectMode::Compare, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(comparison["status"], "Mismatch");
    assert!(comparison["mismatchCount"].as_u64().unwrap() > 0);
}

#[test]
fn clean_record_rejects_stale_or_missing_rendered_outputs_and_status_reports_them() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let chapters = chapter_records(&inspection, "verified");
    let clean = json!({
        "chapters": chapters,
        "verdict": "clean",
        "omissions": [],
        "summary": "Rendered scope and provenance match.",
        "emptyMapConfirmed": false
    });

    fs::write(
        Fixture::assembly_directory(preparation).join("focus-areas/focus-rules.md"),
        "changed",
    )
    .unwrap();
    let error = record(
        preparation,
        &generation.generation_id,
        &map_path,
        clean.clone(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("outputs"));
    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    assert!(status["outputsSha256"].is_null());
    assert_eq!(status["outputsMatch"], false);

    fs::remove_file(Fixture::assembly_directory(preparation).join("instruction-set-categories.md"))
        .unwrap();
    let error = record(preparation, &generation.generation_id, &map_path, clean).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Rendered focus-area outputs are missing")
    );
    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    assert!(status["outputsSha256"].is_null());
    assert_eq!(status["outputsMatch"], false);
}

#[test]
fn needs_repair_record_allows_missing_rendered_outputs_but_clean_does_not() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    fs::remove_file(Fixture::assembly_directory(preparation).join("focus-areas/focus-rules.md"))
        .unwrap();

    let repair = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": chapter_records(&inspection, "defect"),
            "verdict": "needsRepair",
            "omissions": [],
            "summary": "A rendered focus file is missing."
        }),
    )
    .unwrap();
    assert_eq!(repair["verdict"], "needsRepair");
    let persisted: Value =
        serde_json::from_slice(&fs::read(preparation.join("scope-verification.json")).unwrap())
            .unwrap();
    assert_eq!(persisted.get("outputsSha256"), Some(&Value::Null));
    assert_eq!(persisted["verdict"], "needsRepair");

    let clean = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": chapter_records(&inspection, "verified"),
            "verdict": "clean",
            "omissions": [],
            "summary": "All chapters are verified.",
            "emptyMapConfirmed": false
        }),
    )
    .unwrap_err();
    assert_eq!(
        classification(&clean),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn status_cursor_remains_valid_after_its_chapter_is_verified() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let mut options = verification_options(&generation.generation_id, &map_path);
    options.limit = NonZeroUsize::new(1).unwrap();
    let first = update_verification(
        preparation,
        VerificationOperation::Status,
        options,
        &SystemClock::default(),
    )
    .unwrap();
    let cursor = first["nextAfter"].as_str().unwrap();
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [chapter_records(&inspection, "verified")[0]]}),
    )
    .unwrap();

    let mut options = verification_options(&generation.generation_id, &map_path);
    options.after = Some(cursor);
    options.limit = NonZeroUsize::new(1).unwrap();
    let second = update_verification(
        preparation,
        VerificationOperation::Status,
        options,
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(second["remainingChapterIds"], json!(["second"]));
    assert_eq!(second["remainingCount"], 1);
    assert_eq!(second["complete"], false);
}

#[test]
fn status_does_not_acquire_exclusive_verification_transaction() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [chapter_records(&inspection, "verified")[0]]}),
    )
    .unwrap();
    let clock = NoWait;
    let _held =
        FileTransaction::open(&preparation.join("scope-verification.json"), &clock).unwrap();

    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &clock,
    )
    .unwrap();

    assert_eq!(status["remainingChapterIds"], json!(["second"]));
    assert_eq!(status["remainingCount"], 1);
    assert_eq!(status["verdict"], "inProgress");
}

#[test]
fn clean_record_requires_observed_map_and_output_digests() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let chapters = chapter_records(&inspection, "verified");
    let input = json!({
        "chapters": chapters,
        "verdict": "clean",
        "omissions": [],
        "summary": "All current chapters were verified.",
        "emptyMapConfirmed": false
    });
    let error = update_verification(
        preparation,
        VerificationOperation::Record(serde_json::to_vec(&input).unwrap()),
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn reordered_map_allows_clean_finalization_despite_prior_outputs_mismatch() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let before = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let comparison = inspect(
        preparation,
        options(&map_path, InspectMode::Compare, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let clean = json!({
        "chapters": chapter_records(&before, "verified"),
        "verdict": "clean",
        "mapSha256": comparison["mapSha256"],
        "outputsSha256": comparison["outputsSha256"],
        "omissions": [],
        "summary": "All chapters were verified in the observed map order.",
        "emptyMapConfirmed": false
    });
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        clean.clone(),
    )
    .unwrap();

    let mut reordered = populated_map();
    reordered["chapters"].as_array_mut().unwrap().swap(0, 1);
    fs::write(&map_path, serde_json::to_vec(&reordered).unwrap()).unwrap();
    assemble(preparation, &map_path, &SystemClock::default()).unwrap();
    let after = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(
        before["chapters"][0]["chapterDigest"],
        after["chapters"][1]["chapterDigest"]
    );
    assert_eq!(
        before["chapters"][1]["chapterDigest"],
        after["chapters"][0]["chapterDigest"]
    );

    let error = record(preparation, &generation.generation_id, &map_path, clean).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(status["remainingCount"], 0);
    assert_eq!(status["outputsMatch"], false);
    let skill = fixture.session.join("verification-skill");
    for path in [
        "error-recovery.md",
        "focus-area-format.md",
        "data-guides/focus-areas.md",
        "pwsh-calls/inspect-focus-area-map.md",
        "pwsh-calls/update-focus-area-verification.md",
    ] {
        let path = skill.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"fixture\n").unwrap();
    }
    let executable = std::env::current_exe().unwrap();
    let finalizer = PrepareVerificationFinalizerOptions {
        preparation_state: preparation,
        map_path: &map_path,
        skill_root: &skill,
        executable: &executable,
    };
    focus_area_leaf::prepare_verification_finalizer(&finalizer, &SystemClock::default()).unwrap();
    let raw_path = preparation.join("instruction-set-raw/guide.md");
    let raw = fs::read(&raw_path).unwrap();
    fs::write(&raw_path, b"# One changed\nFirst.\n# Two\nSecond.\n").unwrap();
    let _error =
        focus_area_leaf::prepare_verification_finalizer(&finalizer, &SystemClock::default())
            .unwrap_err();
    fs::write(&raw_path, raw).unwrap();
    let final_comparison = inspect(
        preparation,
        options(&map_path, InspectMode::Compare, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": [],
            "verdict": "clean",
            "mapSha256": final_comparison["mapSha256"],
            "outputsSha256": final_comparison["outputsSha256"],
            "omissions": [],
            "summary": "The reordered map and staged outputs agree."
        }),
    )
    .unwrap();
    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(status["complete"], true);
    assert_eq!(status["outputsMatch"], true);
}

#[test]
fn verification_requires_current_digests_and_full_clean_coverage() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let records = chapter_records(&inspection, "verified");

    let unknown = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [{
            "chapterId": "unknown",
            "observedDigest": records[0]["observedDigest"],
            "verdict": "verified",
            "defects": [],
            "adjudication": null
        }]}),
    )
    .unwrap_err();
    assert_eq!(
        classification(&unknown),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let duplicate = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [records[0], records[0]]}),
    )
    .unwrap_err();
    assert_eq!(
        classification(&duplicate),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let stale = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [{
            "chapterId": "first",
            "observedDigest": "0".repeat(64),
            "verdict": "verified",
            "defects": [],
            "adjudication": null
        }]}),
    )
    .unwrap_err();
    assert_eq!(
        classification(&stale),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );

    let partial = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [records[0]]}),
    )
    .unwrap();
    assert_eq!(partial["verdict"], "inProgress");
    assert_eq!(partial["remainingCount"], 1);
    publish(
        &fixture.session,
        &generation.generation_id,
        &SystemClock::default(),
    )
    .unwrap_err();

    let incomplete = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "verdict": "clean",
            "omissions": [],
            "summary": "Reviewed.",
            "emptyMapConfirmed": false
        }),
    )
    .unwrap_err();
    assert_eq!(
        classification(&incomplete),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    let clean = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": [records[1]],
            "verdict": "clean",
            "omissions": [],
            "summary": "All current chapters were verified.",
            "emptyMapConfirmed": false
        }),
    )
    .unwrap();
    assert_eq!(clean["verdict"], "clean");
    assert_eq!(clean["complete"], true);
    publish(
        &fixture.session,
        &generation.generation_id,
        &SystemClock::default(),
    )
    .unwrap();
}

#[test]
fn opposite_verdicts_require_adjudication_and_preserve_history() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let records = chapter_records(&inspection, "verified");
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [records[0]]}),
    )
    .unwrap();
    let defect = json!({
        "chapterId": records[0]["chapterId"],
        "observedDigest": records[0]["observedDigest"],
        "verdict": "defect",
        "defects": [{
            "ruleId":"false-path-proof",
            "defectType":"erroneousInclusion",
            "affectedField":"pathScope",
            "concreteImpact":"A Markdown-only change is treated as applicable to Cargo rules."
        }],
        "adjudication": null
    });
    _ = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [defect]}),
    )
    .unwrap_err();
    let mut adjudicated = defect;
    adjudicated["adjudication"] = json!({
        "supersedesVerdict":"verified",
        "reason":"A second concrete applicability case disproved the original proof."
    });
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [adjudicated]}),
    )
    .unwrap();
    let persisted: Value =
        serde_json::from_slice(&fs::read(preparation.join("scope-verification.json")).unwrap())
            .unwrap();
    assert_eq!(persisted["schemaVersion"], 2);
    assert_eq!(
        persisted["chapters"][0]["observations"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        persisted["chapters"][0]["observations"][1]["defects"][0]["affectedField"],
        "pathScope"
    );
}

#[test]
fn adjudication_resolves_same_verdict_conflicts_and_replays_idempotently() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let first = chapter_records(&inspection, "defect").remove(0);
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [first]}),
    )
    .unwrap();
    let mut corrected = chapter_records(&inspection, "defect").remove(0);
    corrected["defects"][0]["concreteImpact"] =
        json!("A concrete exception is dropped from the effective scope.");
    corrected["adjudication"] = json!({
        "supersedesVerdict":"defect",
        "reason":"The revised evidence narrows the same defect verdict."
    });
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [corrected.clone()]}),
    )
    .unwrap();
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [corrected]}),
    )
    .unwrap();
    let persisted: Value =
        serde_json::from_slice(&fs::read(preparation.join("scope-verification.json")).unwrap())
            .unwrap();
    assert_eq!(
        persisted["chapters"][0]["observations"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn map_changes_invalidate_clean_and_surface_stale_and_removed_chapters() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": chapter_records(&inspection, "verified"),
            "verdict": "clean",
            "omissions": [],
            "summary": "All chapters were verified.",
            "emptyMapConfirmed": false
        }),
    )
    .unwrap();

    let mut changed = populated_map();
    changed["chapters"][0]["applicability"][0]["effectiveScope"] = json!("Only Rust files.");
    fs::write(&map_path, serde_json::to_vec(&changed).unwrap()).unwrap();
    assemble(preparation, &map_path, &SystemClock::default()).unwrap();
    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(status["verdict"], "inProgress");
    assert_eq!(status["staleCount"], 1);
    assert_eq!(status["remainingCount"], 1);

    let span = json!({
        "root": "instruction-set-raw",
        "path": "guide.md",
        "startLine": 1,
        "endLine": 4
    });
    let source = json!({
        "root": "instruction-set-source",
        "path": "guide.md",
        "startLine": 1,
        "endLine": 4
    });
    let combined = json!({
        "schemaVersion": 2,
        "categories": [{"id": "rules", "title": "Rules"}],
        "chapters": [{
            "id": "first",
            "categoryId": "rules",
            "content": span,
            "sources": [source],
            "applicability": [{
                "effectiveScope": "No explicit restriction; interpret the guideline in context.",
                "declarations": [],
                "origins": [],
                "uncertainties": []
            }]
        }]
    });
    fs::write(&map_path, serde_json::to_vec(&combined).unwrap()).unwrap();
    assemble(preparation, &map_path, &SystemClock::default()).unwrap();
    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(status["removedChapterIds"], json!(["second"]));
    assert_eq!(status["staleCount"], 1);
    publish(
        &fixture.session,
        &generation.generation_id,
        &SystemClock::default(),
    )
    .unwrap_err();
}

#[test]
fn omitted_omissions_preserve_repairs_until_explicitly_cleared() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let chapters = chapter_records(&inspection, "verified");
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": [chapters[0]],
            "verdict": "needsRepair",
            "omissions": ["Inherited scope remains unresolved."],
            "summary": "Repair inherited scope."
        }),
    )
    .unwrap();

    let clean = json!({
        "chapters": chapters,
        "verdict": "clean",
        "summary": "All current chapters and omissions were resolved.",
        "emptyMapConfirmed": false
    });
    let error = record(
        preparation,
        &generation.generation_id,
        &map_path,
        clean.clone(),
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    let mut cleared = clean;
    cleared["omissions"] = json!([]);
    let result = record(preparation, &generation.generation_id, &map_path, cleared).unwrap();
    assert_eq!(result["verdict"], "clean");
}

#[test]
fn invalid_record_cursor_does_not_modify_verification() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [chapter_records(&inspection, "verified")[0]]}),
    )
    .unwrap();
    let verification_path = preparation.join("scope-verification.json");
    let before = fs::read(&verification_path).unwrap();
    let mut options = verification_options(&generation.generation_id, &map_path);
    options.after = Some("not-a-chapter");
    let error = update_verification(
        preparation,
        VerificationOperation::Record(
            serde_json::to_vec(&json!({"chapters": [chapter_records(&inspection, "verified")[1]]}))
                .unwrap(),
        ),
        options,
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&verification_path).unwrap(), before);
}

#[test]
fn chapter_inspection_exposes_distinct_referrer_identity_and_scope() {
    let fixture = Fixture::new(&["# Same", "Same.", "# Same", "Same."]);
    let generation = fixture.generation();
    let preparation = Path::new(&generation.session_state);
    update(preparation, Operation::Initialize, &SystemClock::default()).unwrap();
    let reference = serde_json::from_value::<ReferenceInput>(json!({
        "id": "policy",
        "uri": "policy.md",
        "referrers": [
            {
                "parentId": null,
                "source": {
                    "root": "instruction-set-source",
                    "path": "guide.md",
                    "startLine": 1,
                    "endLine": 1
                },
                "scope": "First scope",
                "declarations": []
            },
            {
                "parentId": null,
                "source": {
                    "root": "instruction-set-source",
                    "path": "guide.md",
                    "startLine": 1,
                    "endLine": 1
                },
                "scope": "Second scope",
                "declarations": []
            }
        ]
    }))
    .unwrap();
    update(
        preparation,
        Operation::Register(reference),
        &SystemClock::default(),
    )
    .unwrap();
    update(
        preparation,
        Operation::Complete(ReferenceResult {
            reference_id: "policy".to_owned(),
            outputs: vec!["guide.md".to_owned().into()],
            error: None,
        }),
        &SystemClock::default(),
    )
    .unwrap();
    update(preparation, Operation::Finalize, &SystemClock::default()).unwrap();
    let span = |start, end| {
        json!({
            "root": "instruction-set-raw",
            "path": "guide.md",
            "startLine": start,
            "endLine": end
        })
    };
    let direct = json!({
        "effectiveScope": "Direct source",
        "declarations": [],
        "origins": [],
        "uncertainties": []
    });
    let referred = |scope| {
        json!({
            "effectiveScope": scope,
            "declarations": [],
            "origins": ["policy.md"],
            "uncertainties": []
        })
    };
    let map = json!({
        "schemaVersion": 2,
        "categories": [{"id": "rules", "title": "Rules"}],
        "chapters": [
            {
                "id": "first",
                "categoryId": "rules",
                "content": span(1, 2),
                "sources": [{
                    "root":"instruction-set-source","path":"guide.md","startLine":1,"endLine":2
                }],
                "applicability": [direct, referred("First scope"), referred("Second scope")]
            },
            {
                "id": "second",
                "categoryId": "rules",
                "content": span(3, 4),
                "sources": [{
                    "root":"instruction-set-source","path":"guide.md","startLine":3,"endLine":4
                }],
                "applicability": [direct, referred("First scope"), referred("Second scope")]
            }
        ]
    });
    let map_path = preparation.join("focus-area-map.json");
    update_map(
        preparation,
        &map_path,
        MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &SystemClock::default(),
    )
    .unwrap();
    assemble(preparation, &map_path, &SystemClock::default()).unwrap();
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, true),
        &SystemClock::default(),
    )
    .unwrap();
    assert_ne!(
        inspection["chapters"][0]["chapterDigest"],
        inspection["chapters"][1]["chapterDigest"]
    );
    for chapter in inspection["chapters"].as_array().unwrap() {
        let chains = chapter["resolvedSpans"]["coveringExpansionChains"]
            .as_array()
            .unwrap();
        assert_eq!(chains.len(), 2);
        let mut scopes = Vec::new();
        for chain in chains {
            let link = &chain[0];
            assert_eq!(link["referenceId"], "policy");
            assert_eq!(link["uri"], "policy.md");
            scopes.push(link["scope"].as_str().unwrap());
        }
        scopes.sort_unstable();
        assert_eq!(scopes, ["First scope", "Second scope"]);
    }
}

#[test]
fn defects_and_reset_are_authoritative() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let records = chapter_records(&inspection, "defect");
    let result = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": [records[0]],
            "verdict": "needsRepair",
            "omissions": ["Inherited scope is unsupported."],
            "summary": "Repair the declaration evidence."
        }),
    )
    .unwrap();
    assert_eq!(result["verdict"], "needsRepair");
    assert_eq!(result["defectCount"], 1);
    publish(
        &fixture.session,
        &generation.generation_id,
        &SystemClock::default(),
    )
    .unwrap_err();

    update_verification(
        preparation,
        VerificationOperation::Reset,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    let reset: Value =
        serde_json::from_slice(&fs::read(preparation.join("scope-verification.json")).unwrap())
            .unwrap();
    assert_eq!(reset["verdict"], "inProgress");
    assert_eq!(
        reset["chapters"][0]["observations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn incompatible_verification_blocks_reset_and_reopen_without_mutation() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    focus_area_skeleton::generate(preparation, &SystemClock::default()).unwrap();
    let active_path = fixture.session.join("focus-area-generation.json");
    let active_before = fs::read(&active_path).unwrap();
    let verification_path = preparation.join("scope-verification.json");
    let incompatible = serde_json::to_vec(&json!({
        "schemaVersion": 99,
        "generationId": generation.generation_id,
        "mapPath": map_path,
        "mapSha256": "0".repeat(64),
        "outputsSha256": "0".repeat(64),
        "verdict": "inProgress",
        "omissions": [],
        "summary": null,
        "emptyMapConfirmed": false,
        "chapters": []
    }))
    .unwrap();
    fs::write(&verification_path, &incompatible).unwrap();
    let expansion_path = preparation.join("focus-area-expansion-status.json");
    let expansion_before = fs::read(&expansion_path).unwrap();

    let reset = update_verification(
        preparation,
        VerificationOperation::Reset,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(
        classification(&reset),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&verification_path).unwrap(), incompatible);

    let reopen = reopen_expansion(
        &fixture.session,
        Some(&generation.generation_id),
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(
        classification(&reopen),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&verification_path).unwrap(), incompatible);
    assert_eq!(fs::read(&expansion_path).unwrap(), expansion_before);
    assert_eq!(fs::read(&active_path).unwrap(), active_before);
}

#[test]
fn assembly_rejects_map_that_no_longer_matches_active_skeleton() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    focus_area_skeleton::generate(preparation, &SystemClock::default()).unwrap();

    let error = assemble(preparation, &map_path, &SystemClock::default()).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("outside the active skeleton"));
}

#[test]
fn clean_verification_without_outputs_digest_blocks_reset_and_reopen_without_deletion() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let verification_path = preparation.join("scope-verification.json");
    let verification = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "generationId": generation.generation_id,
        "mapPath": map_path,
        "mapSha256": "0".repeat(64),
        "outputsSha256": null,
        "verdict": "clean",
        "omissions": [],
        "summary": "All chapters are verified.",
        "emptyMapConfirmed": false,
        "chapters": []
    }))
    .unwrap();
    fs::write(&verification_path, &verification).unwrap();
    let expansion_path = preparation.join("focus-area-expansion-status.json");
    let expansion_before = fs::read(&expansion_path).unwrap();

    let reset = update_verification(
        preparation,
        VerificationOperation::Reset,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(
        classification(&reset),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        reset
            .to_string()
            .contains("Clean scope verification must include outputsSha256")
    );
    assert_eq!(fs::read(&verification_path).unwrap(), verification);

    let reopen = reopen_expansion(
        &fixture.session,
        Some(&generation.generation_id),
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(
        classification(&reopen),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        reopen
            .to_string()
            .contains("Clean scope verification must include outputsSha256")
    );
    assert_eq!(fs::read(&verification_path).unwrap(), verification);
    assert_eq!(fs::read(&expansion_path).unwrap(), expansion_before);
}

#[test]
fn confirmed_empty_map_is_required_and_publishable() {
    let fixture = Fixture::new(&["# Rule", "Keep it."]);
    let generation = fixture.generation();
    let preparation = Path::new(&generation.session_state);
    fs::remove_dir_all(preparation.join("instruction-set-raw")).unwrap();
    fs::create_dir_all(preparation.join("instruction-set-raw")).unwrap();
    update(preparation, Operation::Initialize, &SystemClock::default()).unwrap();
    update(preparation, Operation::Finalize, &SystemClock::default()).unwrap();
    let map_path = preparation.join("focus-area-map.json");
    update_map(
        preparation,
        &map_path,
        MapOperation::Empty,
        &SystemClock::default(),
    )
    .unwrap();
    assemble(preparation, &map_path, &SystemClock::default()).unwrap();

    let missing_confirmation = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": [],
            "verdict": "clean",
            "omissions": [],
            "summary": "The source snapshot intentionally has no guidance.",
            "emptyMapConfirmed": false
        }),
    )
    .unwrap_err();
    assert_eq!(
        classification(&missing_confirmation),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": [],
            "verdict": "clean",
            "omissions": [],
            "summary": "The source snapshot intentionally has no guidance.",
            "emptyMapConfirmed": true
        }),
    )
    .unwrap();
    publish(
        &fixture.session,
        &generation.generation_id,
        &SystemClock::default(),
    )
    .unwrap();
}

#[test]
fn reopen_preserves_finalized_references_and_invalidates_clean_verification() {
    for degraded in [false, true] {
        let fixture = Fixture::new(&["# Rule", "Keep it."]);
        let generation = fixture.generation();
        let preparation = Path::new(&generation.session_state);
        update(preparation, Operation::Initialize, &SystemClock::default()).unwrap();
        let input: ReferenceInput = serde_json::from_value(json!({
            "id": "policy",
            "uri": "policy.md",
            "referrers": [{
                "parentId": null,
                "source": {
                    "root": "instruction-set-source",
                    "path": "guide.md",
                    "startLine": 1,
                    "endLine": 1
                },
                "scope": "Rule",
                "declarations": []
            }]
        }))
        .unwrap();
        update(
            preparation,
            Operation::Register(input),
            &SystemClock::default(),
        )
        .unwrap();
        let result = if degraded {
            Operation::Fail(ReferenceResult {
                reference_id: "policy".to_owned(),
                outputs: Vec::new(),
                error: Some("Unavailable".to_owned()),
            })
        } else {
            Operation::Complete(ReferenceResult {
                reference_id: "policy".to_owned(),
                outputs: vec!["guide.md".into()],
                error: None,
            })
        };
        update(preparation, result, &SystemClock::default()).unwrap();
        update(preparation, Operation::Finalize, &SystemClock::default()).unwrap();
        fs::write(
            preparation.join("scope-verification.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": 2,
                "generationId": generation.generation_id,
                "mapPath": preparation.join("focus-area-map.json"),
                "mapSha256": "0".repeat(64),
                "outputsSha256": null,
                "verdict": "inProgress",
                "omissions": [],
                "summary": null,
                "emptyMapConfirmed": false,
                "chapters": []
            }))
            .unwrap(),
        )
        .unwrap();

        let reopened = reopen_expansion(
            &fixture.session,
            Some(&generation.generation_id),
            &SystemClock::default(),
        )
        .unwrap();
        assert_eq!(reopened["state"], "Unknown");
        assert_eq!(reopened["referenceCount"], 1);
        let reset: Value =
            serde_json::from_slice(&fs::read(preparation.join("scope-verification.json")).unwrap())
                .unwrap();
        assert_eq!(reset["verdict"], "inProgress");
        let manifest: Value = serde_json::from_slice(
            &fs::read(preparation.join("focus-area-expansion-status.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["state"], "Unknown");
        assert!(manifest["references"][0]["outputs"].is_array());

        publish(
            &fixture.session,
            &generation.generation_id,
            &SystemClock::default(),
        )
        .unwrap_err();

        let reopened_again =
            reopen_expansion(&fixture.session, None, &SystemClock::default()).unwrap_err();
        assert_eq!(
            classification(&reopened_again),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }
}

#[test]
fn reopen_rejects_stale_and_published_generations() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, _) = assemble_populated(&fixture);
    let stale = reopen_expansion(
        &fixture.session,
        Some("generation-stale"),
        &SystemClock::default(),
    )
    .unwrap_err();
    assert_eq!(
        classification(&stale),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );

    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(
            &preparation.join("focus-area-map.json"),
            InspectMode::Chapters,
            None,
            false,
        ),
        &SystemClock::default(),
    )
    .unwrap();
    record(
        preparation,
        &generation.generation_id,
        &preparation.join("focus-area-map.json"),
        json!({
            "chapters": chapter_records(&inspection, "verified"),
            "verdict": "clean",
            "omissions": [],
            "summary": "All chapters were verified.",
            "emptyMapConfirmed": false
        }),
    )
    .unwrap();
    publish(
        &fixture.session,
        &generation.generation_id,
        &SystemClock::default(),
    )
    .unwrap();
    let published = reopen_expansion(&fixture.session, None, &SystemClock::default()).unwrap_err();
    assert_eq!(
        classification(&published),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
}

#[test]
fn concurrent_shard_records_merge_disjoint_chapters_and_append_omissions() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let records = chapter_records(&inspection, "verified");
    let verification_path = preparation.join("scope-verification.json");
    let held_clock = SystemClock::default();
    let held = FileTransaction::open(&verification_path, &held_clock).unwrap();
    let mut contention = Vec::new();
    let workers: Vec<_> = (0..2)
        .map(|index| {
            let preparation = preparation.to_path_buf();
            let map_path = map_path.clone();
            let generation_id = generation.generation_id.clone();
            let record = records[index].clone();
            let (signal_sender, signal_receiver) = mpsc::channel();
            let (permit_sender, permit_receiver) = mpsc::channel();
            contention.push((signal_receiver, permit_sender));
            thread::spawn(move || {
                update_verification(
                    &preparation,
                    VerificationOperation::Record(
                        serde_json::to_vec(&json!({
                            "chapters": [record],
                            "appendOmissions": [format!("omission-{index}")]
                        }))
                        .unwrap(),
                    ),
                    verification_options(&generation_id, &map_path),
                    &ContentionClock {
                        signal: Mutex::new(Some(signal_sender)),
                        permit: Mutex::new(permit_receiver),
                        released: AtomicBool::new(false),
                    },
                )
                .unwrap();
            })
        })
        .collect();
    for (signal, _) in &contention {
        signal.recv().unwrap();
    }
    drop(held);
    for (worker, (_, permit)) in workers.into_iter().zip(contention) {
        permit.send(()).unwrap();
        // Serialize transaction ownership after both workers observed the test's
        // held lock. This prevents a descheduled owner from consuming the
        // other worker's bounded contention retries.
        worker.join().unwrap();
    }
    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(status["verifiedCount"], 2);
    let mut omissions = status["omissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect::<Vec<_>>();
    omissions.sort_unstable();
    assert_eq!(omissions, ["omission-0", "omission-1"]);
    assert_eq!(status["verdict"], "needsRepair");
}

#[test]
fn record_waits_on_verification_transaction_while_inspect_completes() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let verification_path = preparation.join("scope-verification.json");
    let held_clock = SystemClock::default();
    let held = FileTransaction::open(&verification_path, &held_clock).unwrap();
    let (signal_sender, signal_receiver) = mpsc::channel();
    let (permit_sender, permit_receiver) = mpsc::channel();
    let worker = {
        let preparation = preparation.to_path_buf();
        let map_path = map_path.clone();
        let generation_id = generation.generation_id.clone();
        let input = serde_json::to_vec(&json!({
            "chapters": chapter_records(&inspection, "verified")
        }))
        .unwrap();
        thread::spawn(move || {
            update_verification(
                &preparation,
                VerificationOperation::Record(input),
                verification_options(&generation_id, &map_path),
                &ContentionClock {
                    signal: Mutex::new(Some(signal_sender)),
                    permit: Mutex::new(permit_receiver),
                    released: AtomicBool::new(false),
                },
            )
        })
    };
    signal_receiver.recv().unwrap();
    inspect(
        preparation,
        options(&map_path, InspectMode::Summary, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    drop(held);
    permit_sender.send(()).unwrap();
    worker.join().unwrap().unwrap();
}

#[test]
fn record_fences_against_concurrent_map_update() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    let held_clock = SystemClock::default();
    let held = FileTransaction::open(&map_path, &held_clock).unwrap();
    let (signal_sender, signal_receiver) = mpsc::channel();
    let (permit_sender, permit_receiver) = mpsc::channel();
    let worker = {
        let preparation = preparation.to_path_buf();
        let map_path = map_path.clone();
        let generation_id = generation.generation_id.clone();
        let input = serde_json::to_vec(&json!({
            "chapters": chapter_records(&inspection, "verified")
        }))
        .unwrap();
        thread::spawn(move || {
            update_verification(
                &preparation,
                VerificationOperation::Record(input),
                verification_options(&generation_id, &map_path),
                &ContentionClock {
                    signal: Mutex::new(Some(signal_sender)),
                    permit: Mutex::new(permit_receiver),
                    released: AtomicBool::new(false),
                },
            )
        })
    };
    signal_receiver.recv().unwrap();
    let mut updated = populated_map();
    updated["categories"][0]["title"] = json!("Changed Rules");
    held.write_bytes(&serde_json::to_vec(&updated).unwrap())
        .unwrap();
    drop(held);
    permit_sender.send(()).unwrap();
    let error = worker.join().unwrap().unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
}

#[test]
fn record_rejects_omissions_and_append_omissions_together_and_bare_needs_repair() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    for input in [
        json!({"omissions": [], "appendOmissions": []}),
        json!({"verdict": "needsRepair"}),
    ] {
        let error = record(preparation, &generation.generation_id, &map_path, input).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }
}

#[test]
fn record_rejects_whitespace_only_omissions() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    for input in [
        json!({"verdict": "needsRepair", "omissions": [" "]}),
        json!({"verdict": "needsRepair", "appendOmissions": ["\t"]}),
    ] {
        let error = record(preparation, &generation.generation_id, &map_path, input).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }
}

#[test]
fn neutral_shard_preserves_needs_repair_and_summary_until_fresh_clean_summary() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "appendOmissions": ["Uncovered imported rule."],
            "verdict": "needsRepair",
            "summary": "Repair the omission."
        }),
    )
    .unwrap();
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": chapter_records(&inspection, "verified")}),
    )
    .unwrap();
    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(status["verdict"], "needsRepair");
    assert_eq!(status["summary"], "Repair the omission.");
    assert_eq!(status["omissions"], json!(["Uncovered imported rule."]));
    let error = record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": [], "verdict": "clean", "omissions": []}),
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": [],
            "verdict": "clean",
            "omissions": [],
            "summary": "The omission is resolved and all chapters agree."
        }),
    )
    .unwrap();
}

#[test]
fn neutral_observation_replay_preserves_clean_verdict() {
    let fixture = Fixture::new(&["# One", "First.", "# Two", "Second."]);
    let (generation, map_path) = assemble_populated(&fixture);
    let preparation = Path::new(&generation.session_state);
    let inspection = inspect(
        preparation,
        options(&map_path, InspectMode::Chapters, None, false),
        &SystemClock::default(),
    )
    .unwrap();
    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({
            "chapters": chapter_records(&inspection, "verified"),
            "verdict": "clean",
            "summary": "All current chapter semantics are correct."
        }),
    )
    .unwrap();

    record(
        preparation,
        &generation.generation_id,
        &map_path,
        json!({"chapters": chapter_records(&inspection, "verified")}),
    )
    .unwrap();
    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(status["verdict"], "clean");
    assert_eq!(status["complete"], true);
}
