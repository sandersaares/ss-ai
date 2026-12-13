//! Exercises bounded inspection, verification fencing, and late-referral recovery.
#![allow(
    clippy::indexing_slicing,
    reason = "Tests inspect fixed JSON response shapes"
)]

use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_workflow::focus_area_expansion::{
    Operation, ReferenceInput, ReferenceResult, update,
};
use ss_ai_review_workflow::focus_area_generation::{
    begin, bind_restore_locked, bind_snapshot_locked, invalidate_locked,
    invalidate_snapshot_locked, publish, reopen_expansion,
};
use ss_ai_review_workflow::focus_area_map::{MapOperation, assemble, update as update_map};
use ss_ai_review_workflow::focus_area_verify::{
    InspectMode, InspectOptions, VerificationOperation, VerificationOptions, inspect,
    update_verification,
};
use ss_ai_runtime::{LockMode, ResourceLock, SystemClock, classification};
use tempfile::{Builder, TempDir};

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
        fs::create_dir_all(session.join("instruction-set-source")).unwrap();
        fs::write(
            session.join("instruction-set-source/guide.md"),
            format!("{}\n", lines.join("\n")),
        )
        .unwrap();
        Self {
            session,
            _directory: directory,
        }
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
            bind_snapshot_locked(&self.session, &clock).unwrap();
            bind_restore_locked(
                &self.session,
                &self.session.join("instruction-set-source"),
                None,
                &clock,
            )
            .unwrap()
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
        "schemaVersion": 1,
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
                "note": null
            })
        })
        .collect()
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "Call sites construct one-use JSON request values for each wire transaction"
)]
fn record(
    preparation: &Path,
    generation_id: &str,
    map_path: &Path,
    input: Value,
) -> Result<Value, AppError> {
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

    fs::write(preparation.join("focus-areas/focus-rules.md"), "changed").unwrap();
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

    fs::write(preparation.join("focus-areas/focus-rules.md"), "changed").unwrap();
    let error = record(
        preparation,
        &generation.generation_id,
        &map_path,
        clean.clone(),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Rendered focus-area outputs do not match")
    );
    let status = update_verification(
        preparation,
        VerificationOperation::Status,
        verification_options(&generation.generation_id, &map_path),
        &SystemClock::default(),
    )
    .unwrap();
    assert!(status["outputsSha256"].is_string());
    assert_eq!(status["outputsMatch"], false);

    fs::remove_file(preparation.join("instruction-set-categories.md")).unwrap();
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
            "note": null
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
            "note": null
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
        "schemaVersion": 1,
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
    assert!(!preparation.join("scope-verification.json").exists());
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
            br#"{"schemaVersion":1}"#,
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
        assert!(!preparation.join("scope-verification.json").exists());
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
