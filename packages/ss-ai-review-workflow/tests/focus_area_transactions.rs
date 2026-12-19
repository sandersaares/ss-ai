//! Exercises coordinated focus-area transactions against actual files.
#![allow(
    clippy::indexing_slicing,
    reason = "The tests index small JSON fixtures whose shape is constructed in the test"
)]

use std::cell::Cell;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_workflow::focus_area_consumer::focus_area_applies_to_paths;
use ss_ai_review_workflow::focus_area_expansion::{
    Operation, ReferenceInput, ReferenceResult, update,
};
use ss_ai_review_workflow::focus_area_map::{
    MapOperation, assemble, update as update_map, validate,
};
use ss_ai_review_workflow::focus_area_verify::test_chapter_digests;
use ss_ai_review_workflow::review_test_support;
use ss_ai_review_workflow::review_work;
use ss_ai_runtime::{Clock, LockMode, ResourceLock};
use tempfile::{Builder, TempDir};

/// Unexpected contention fails immediately rather than sleeping in a test.
struct TestClock;

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp::MIN
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Unexpected contention in an isolated fixture")
    }
}

/// Reports contention and waits for publication before permitting a retry.
struct PublicationClock {
    events: Sender<bool>,
    release: Receiver<()>,
    waited: Cell<bool>,
}

impl Clock for PublicationClock {
    fn now(&self) -> Timestamp {
        Timestamp::MIN
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        assert!(!self.waited.replace(true), "unexpected repeated contention");
        self.events.send(true).unwrap();
        self.release.recv().unwrap();
        Ok(())
    }
}

/// Keeps each test's generated files in an OS-managed temporary directory outside the checkout.
struct Fixture(
    PathBuf,
    #[expect(
        dead_code,
        reason = "The temporary directory is retained only for its drop cleanup"
    )]
    TempDir,
);

impl Fixture {
    fn new() -> Self {
        let directory = Builder::new()
            .prefix("ss-ai-focus-area-transactions-")
            .tempdir()
            .unwrap();
        let root = directory.path().to_owned();
        for directory in ["instruction-set-source", "instruction-set-raw"] {
            fs::create_dir_all(root.join(directory)).unwrap();
            fs::write(root.join(directory).join("guide.md"), "# Rule\nKeep it.\n").unwrap();
        }
        Self(root, directory)
    }
}

/// Resolves the immutable assembly selected by the generation pointer.
fn assembly_directory(session: &Path) -> PathBuf {
    let current: Value =
        serde_json::from_slice(&fs::read(session.join("assembly-current.json")).unwrap()).unwrap();
    session.join(current["assemblyRelativeDir"].as_str().unwrap())
}

/// Produces an agent map with exact source line ranges.
fn map() -> Vec<u8> {
    let span = |root| json!({"root":root,"path":"guide.md","startLine":1,"endLine":2});
    serde_json::to_vec(
        &json!({"schemaVersion":3,"categories":[{"id":"rules","title":"Rules"}],
        "chapters":[{"id":"rule","categoryId":"rules","content":span("instruction-set-raw"),
            "sources":[span("instruction-set-source")],"applicability":[{
                "effectiveScope":"No explicit restriction; interpret the guideline in context.",
                "declarations":[],"origins":[],"uncertainties":[]}]}]}),
    )
    .unwrap()
}

/// Produces adjacent chapters that can become one chapter after a repair.
fn adjacent_map() -> Value {
    let span =
        |root, start, end| json!({"root":root,"path":"guide.md","startLine":start,"endLine":end});
    json!({"schemaVersion":3,"categories":[
        {"id":"rules","title":"Rules"},
        {"id":"other","title":"Other"}
    ],"chapters":[
        {"id":"ch-1","categoryId":"rules","content":span("instruction-set-raw",1,1),
            "sources":[span("instruction-set-source",1,1)],"applicability":[{
                "effectiveScope":"First","declarations":[],"origins":[],"uncertainties":[]}],
        },
        {"id":"ch-2","categoryId":"other","content":span("instruction-set-raw",2,2),
            "sources":[span("instruction-set-source",2,2)],"applicability":[{
                "effectiveScope":"Second","declarations":[],"origins":[],"uncertainties":[]}],
        }
    ]})
}

#[test]
fn embedded_maps_reject_source_content_root() {
    let mut value: Value = serde_json::from_slice(&map()).unwrap();
    value["chapters"][0]["content"]["root"] = json!("instruction-set-source");

    focus_area_applies_to_paths(Some(&value), &[]).unwrap_err();
}

#[test]
fn map_remove_and_replace_removal_are_atomic_and_preserve_authored_json() {
    let fixture = Fixture::new();
    let session = &fixture.0;
    let clock = TestClock;
    update(session, Operation::Initialize, &clock).unwrap();
    update(session, Operation::Finalize, &clock).unwrap();
    for root in ["instruction-set-source", "instruction-set-raw"] {
        fs::write(
            session.join(root).join("guide.md"),
            "# Rule\nMiddle\nKeep it.\n",
        )
        .unwrap();
    }
    let map_path = session.join("focus-area-map.json");
    let mut initial = adjacent_map();
    initial["categories"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"retained","title":"Retained"}));
    initial["chapters"].as_array_mut().unwrap().push(json!({
        "id":"ch-3",
        "categoryId":"retained",
        "content":{"root":"instruction-set-raw","path":"guide.md","startLine":3,"endLine":3},
        "sources":[{"root":"instruction-set-source","path":"guide.md","startLine":3,"endLine":3}],
        "applicability":[{
            "effectiveScope":"Retained","declarations":[],"origins":[],"uncertainties":[]
        }]
    }));
    update_map(
        session,
        &map_path,
        MapOperation::Append(serde_json::to_vec(&initial).unwrap()),
        &clock,
    )
    .unwrap();
    let retained_digest = test_chapter_digests(session, &map_path, &clock).unwrap()["ch-3"].clone();

    let mut repaired = initial.clone();
    repaired["categories"] = json!([{"id":"rules","title":"Rules"}]);
    repaired["chapters"] = json!([{
        "id":"ch-1",
        "categoryId":"rules",
        "content":{"root":"instruction-set-raw","path":"guide.md","startLine":1,"endLine":2},
        "sources":[{"root":"instruction-set-source","path":"guide.md","startLine":1,"endLine":2}],
        "applicability":[{
            "effectiveScope":"Merged","declarations":[],"origins":[],"uncertainties":[]
        }]
    }]);
    update_map(
        session,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&repaired).unwrap(),
            remove_chapter_ids: vec!["ch-2".to_owned()],
        },
        &clock,
    )
    .unwrap();
    let repaired_result: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    assert_eq!(repaired_result["schemaVersion"], 3);
    assert_eq!(
        repaired_result["chapters"],
        json!([repaired["chapters"][0], initial["chapters"][2]])
    );
    assert_eq!(
        repaired_result["categories"],
        json!([repaired["categories"][0], initial["categories"][2]])
    );
    assert_eq!(
        test_chapter_digests(session, &map_path, &clock).unwrap()["ch-3"],
        retained_digest
    );

    let mut fresh = session.join("separate-map.json");
    update_map(
        session,
        &fresh,
        MapOperation::Append(serde_json::to_vec(&initial).unwrap()),
        &clock,
    )
    .unwrap();
    update_map(
        session,
        &fresh,
        MapOperation::Remove {
            chapter_ids: vec!["ch-2".to_owned()],
        },
        &clock,
    )
    .unwrap();
    let removed: Value = serde_json::from_slice(&fs::read(&fresh).unwrap()).unwrap();
    assert_eq!(
        removed["chapters"],
        json!([initial["chapters"][0], initial["chapters"][2]])
    );
    assert_eq!(
        removed["categories"],
        json!([initial["categories"][0], initial["categories"][2]])
    );
    fresh = session.join("missing-parent/remove-map.json");
    update_map(
        session,
        &fresh,
        MapOperation::Remove {
            chapter_ids: vec!["ch-1".to_owned()],
        },
        &clock,
    )
    .unwrap_err();
    assert!(!fresh.parent().unwrap().exists());
}

#[test]
fn map_removal_rejections_leave_map_unchanged() {
    for chapter_ids in [
        Vec::new(),
        vec![String::new()],
        vec!["invalid id".to_owned()],
        vec!["missing".to_owned()],
        vec!["ch-1".to_owned(), "ch-1".to_owned()],
    ] {
        let fixture = Fixture::new();
        let session = &fixture.0;
        let clock = TestClock;
        update(session, Operation::Initialize, &clock).unwrap();
        update(session, Operation::Finalize, &clock).unwrap();
        let map_path = session.join("focus-area-map.json");
        update_map(
            session,
            &map_path,
            MapOperation::Append(serde_json::to_vec(&adjacent_map()).unwrap()),
            &clock,
        )
        .unwrap();
        let before = fs::read(&map_path).unwrap();
        update_map(
            session,
            &map_path,
            MapOperation::Remove { chapter_ids },
            &clock,
        )
        .unwrap_err();
        assert_eq!(fs::read(map_path).unwrap(), before);
    }

    let fixture = Fixture::new();
    let session = &fixture.0;
    let clock = TestClock;
    update(session, Operation::Initialize, &clock).unwrap();
    update(session, Operation::Finalize, &clock).unwrap();
    let map_path = session.join("focus-area-map.json");
    let initial = adjacent_map();
    update_map(
        session,
        &map_path,
        MapOperation::Append(serde_json::to_vec(&initial).unwrap()),
        &clock,
    )
    .unwrap();
    let before = fs::read(&map_path).unwrap();
    let conflict = json!({
        "schemaVersion":3,
        "categories":[initial["categories"][0]],
        "chapters":[initial["chapters"][0]]
    });
    update_map(
        session,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&conflict).unwrap(),
            remove_chapter_ids: vec!["ch-1".to_owned()],
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(fs::read(&map_path).unwrap(), before);
    let no_chapters = session.join("single-map.json");
    update_map(
        session,
        &no_chapters,
        MapOperation::Append(
            serde_json::to_vec(&json!({
                "schemaVersion":3,
                "categories":[initial["categories"][0]],
                "chapters":[initial["chapters"][0]]
            }))
            .unwrap(),
        ),
        &clock,
    )
    .unwrap();
    let single_before = fs::read(&no_chapters).unwrap();
    update_map(
        session,
        &no_chapters,
        MapOperation::Remove {
            chapter_ids: vec!["ch-1".to_owned()],
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(fs::read(no_chapters).unwrap(), single_before);
}

#[test]
fn map_transactions_reject_invalid_spans_in_every_provenance_location() {
    let locations = ["content", "source", "declaration", "evidence"];
    let invalid_spans = [
        json!({"root":"invalid","path":"guide.md","startLine":1,"endLine":2}),
        json!({"root":"instruction-set-raw","path":"","startLine":1,"endLine":2}),
        json!({"root":"instruction-set-raw","path":"guide.md","startLine":0,"endLine":2}),
        json!({"root":"instruction-set-raw","path":"guide.md","startLine":1,"endLine":0}),
        json!({"root":"instruction-set-raw","path":"guide.md","startLine":2,"endLine":1}),
    ];

    for location in locations {
        for invalid_span in &invalid_spans {
            let fixture = Fixture::new();
            let session = &fixture.0;
            let clock = TestClock;
            update(session, Operation::Initialize, &clock).unwrap();
            update(session, Operation::Finalize, &clock).unwrap();
            let mut value: Value = serde_json::from_slice(&map()).unwrap();
            let chapter = &mut value["chapters"][0];
            match location {
                "content" => chapter["content"] = invalid_span.clone(),
                "source" => chapter["sources"][0] = invalid_span.clone(),
                "declaration" => {
                    chapter["applicability"][0]["declarations"] = json!([invalid_span]);
                }
                "evidence" => {
                    chapter["applicability"][0]["uncertainties"] =
                        json!([{"reason":"Uncertain","evidence":[invalid_span]}]);
                }
                _ => unreachable!(),
            }
            assert!(
                focus_area_applies_to_paths(Some(&value), &[]).is_err(),
                "{location} trusted invalid span {invalid_span}"
            );
            let result = update_map(
                session,
                &session.join("invalid-map.json"),
                MapOperation::Append(serde_json::to_vec(&value).unwrap()),
                &clock,
            );
            assert!(
                result.is_err(),
                "{location} accepted invalid span {invalid_span}"
            );
        }
    }
}

/// Creates a link without requiring symbolic-link privileges on Windows.
#[cfg(any(unix, windows))]
fn link_directory(target: &Path, link: &Path) {
    #[cfg(unix)]
    symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let output = Command::new("cmd")
            .args(["/D", "/S", "/V:OFF", "/C"])
            .env("SS_AI_TEST_LINK", link)
            .env("SS_AI_TEST_TARGET", target)
            .raw_arg("\"mklink /J \"%SS_AI_TEST_LINK%\" \"%SS_AI_TEST_TARGET%\"\"")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Cannot create junction: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
#[cfg(any(unix, windows))]
fn preparation_rejects_linked_inputs_and_assembly_destinations() {
    let fixture = Fixture::new();
    let session = &fixture.0;
    let clock = TestClock;
    update(session, Operation::Initialize, &clock).unwrap();
    update(session, Operation::Finalize, &clock).unwrap();
    let outside = fixture.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let marker = outside.join("marker.md");
    fs::write(&marker, "Keep outside content.\n").unwrap();
    let input_link = session.join("instruction-set-raw/linked");
    link_directory(&outside, &input_link);
    let map_path = session.join("map.json");

    update_map(session, &map_path, MapOperation::Append(map()), &clock).unwrap_err();
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        "Keep outside content.\n"
    );

    #[cfg(unix)]
    fs::remove_file(&input_link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(&input_link).unwrap();
    update_map(session, &map_path, MapOperation::Append(map()), &clock).unwrap();
    let output_link = session.join("focus-areas");
    link_directory(&outside, &output_link);

    assemble(session, &map_path, &clock).unwrap_err();
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        "Keep outside content.\n"
    );
}

#[test]
fn preparation_readers_wait_for_complete_source_publication() {
    for operation in ["validate", "update", "assemble", "expansion"] {
        let fixture = Fixture::new();
        let session = &fixture.0;
        let clock = TestClock;
        update(session, Operation::Initialize, &clock).unwrap();
        update(session, Operation::Finalize, &clock).unwrap();
        let map_path = session.join("map.json");
        update_map(session, &map_path, MapOperation::Append(map()), &clock).unwrap();
        let lock = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        let source = session.join("instruction-set-source");
        let backup = session.join("instruction-set-source.previous");
        fs::rename(&source, &backup).unwrap();
        thread::scope(|scope| {
            let (events_tx, events_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let worker = scope.spawn(move || {
                let clock = PublicationClock {
                    events: events_tx.clone(),
                    release: release_rx,
                    waited: Cell::new(false),
                };
                let result = match operation {
                    "validate" => validate(session, &map_path, &clock, false),
                    "update" => update_map(
                        session,
                        &session.join("other-map.json"),
                        MapOperation::Append(map()),
                        &clock,
                    ),
                    "assemble" => assemble(session, &map_path, &clock),
                    "expansion" => update(session, Operation::Read(None), &clock),
                    _ => unreachable!(),
                };
                events_tx.send(false).unwrap();
                result
            });
            let waited = events_rx.recv().unwrap();
            fs::rename(&backup, &source).unwrap();
            drop(lock);
            if waited {
                release_tx.send(()).unwrap();
            }
            let result = worker.join().unwrap();
            assert!(
                waited,
                "{operation} completed without waiting for publication"
            );
            result.unwrap();
        });
    }
}

#[test]
fn preparation_operations_succeed_while_a_shared_reader_is_active() {
    let fixture = Fixture::new();
    let session = &fixture.0;
    let clock = TestClock;
    update(session, Operation::Initialize, &clock).unwrap();
    update(session, Operation::Finalize, &clock).unwrap();
    let map_path = session.join("map.json");
    update_map(session, &map_path, MapOperation::Append(map()), &clock).unwrap();
    let operation_path = session.join("focus-area-cache-operation");
    let reader = ResourceLock::open(&operation_path, LockMode::Shared, &clock).unwrap();

    assert!(
        ResourceLock::try_open(&operation_path, LockMode::Exclusive)
            .unwrap()
            .is_none()
    );
    validate(session, &map_path, &clock, false).unwrap();
    assemble(session, &map_path, &clock).unwrap();
    drop(reader);
    update_map(
        session,
        &session.join("merged-map.json"),
        MapOperation::Append(map()),
        &clock,
    )
    .unwrap();
    validate(session, &map_path, &clock, false).unwrap();
    update(session, Operation::Read(None), &clock).unwrap();

    assert!(
        ResourceLock::try_open(&operation_path, LockMode::Exclusive)
            .unwrap()
            .is_some()
    );
}

#[test]
fn assembles_complete_sources_and_keeps_old_artifacts_on_invalid_input() {
    let fixture = Fixture::new();
    let session = &fixture.0;
    let clock = TestClock;
    update(session, Operation::Initialize, &clock).unwrap();
    update(session, Operation::Finalize, &clock).unwrap();
    let path = session.join("map.json");
    update_map(session, &path, MapOperation::Append(map()), &clock).unwrap();
    assemble(session, &path, &clock).unwrap();
    let output = assembly_directory(session).join("focus-areas/focus-rules.md");
    let original = fs::read(&output).unwrap();
    assert!(String::from_utf8_lossy(&original).contains("Keep it."));
    fs::write(
        session.join("instruction-set-raw/uncovered.md"),
        "Uncovered\n",
    )
    .unwrap();
    assemble(session, &path, &clock).unwrap_err();
    assert_eq!(fs::read(output).unwrap(), original);
}

#[test]
fn regroup_does_not_create_a_missing_map_directory() {
    let fixture = Fixture::new();
    let missing = fixture.0.join("mistyped-session");
    let map = missing.join("map.json");

    let error = update_map(
        &fixture.0,
        &map,
        MapOperation::Regroup {
            category_id: "rules".into(),
            new_category_id: "updated".into(),
            title: "Updated".into(),
        },
        &TestClock,
    )
    .unwrap_err();

    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("typos"));
    assert!(!missing.exists());
}

#[test]
fn reference_transactions_retain_all_late_alternatives() {
    let fixture = Fixture::new();
    let session = &fixture.0;
    let clock = TestClock;
    update(session, Operation::Initialize, &clock).unwrap();
    let input = |scope| {
        serde_json::from_value::<ReferenceInput>(json!({
        "id":"ref", "uri":"https://example.invalid/ref", "referrers":[{
            "parentId":null,"source":{"root":"instruction-set-source","path":"guide.md","startLine":1,"endLine":2},
            "scope":scope,"declarations":[]
        }]
    })).unwrap()
    };
    update(session, Operation::Register(input("First")), &clock).unwrap();
    let completed = update(
        session,
        Operation::Complete(ReferenceResult {
            reference_id: "ref".into(),
            outputs: vec!["guide.md".into()],
            error: None,
        }),
        &clock,
    )
    .unwrap();
    assert_eq!(completed["contexts"].as_array().unwrap().len(), 1);
    update(session, Operation::Register(input("Second")), &clock).unwrap();
    let result = update(session, Operation::Read(Some("ref".into())), &clock).unwrap();
    assert_eq!(result["contexts"].as_array().unwrap().len(), 2);
    update(session, Operation::Finalize, &clock).unwrap();
    update(session, Operation::Register(input("Third")), &clock).unwrap_err();
}

#[test]
fn assembled_path_scope_remains_consumer_guidance_not_deterministic_exclusion() {
    let fixture = Fixture::new();
    let result = prepare_script_rules(&fixture.0, false);
    assert_eq!(result["excludedReviewerCount"], 0);
}

#[test]
fn mixed_rules_keep_cross_file_evidence_in_the_worker_assignment() {
    let fixture = Fixture::new();
    let session = &fixture.0;
    // The updated native command may be called by a script. Its extension rules
    // out the scripts-only chapter, but cannot rule out the caller contract.
    let result = prepare_script_rules(session, true);
    let assignment = review_work::next(
        Path::new(result["focusAreaQueuePath"].as_str().unwrap()),
        &TestClock,
    )
    .unwrap();
    let group = review_work::next(
        Path::new(assignment["item"]["fileGroupQueuePath"].as_str().unwrap()),
        &TestClock,
    )
    .unwrap();
    assert_eq!(
        group["item"]["files"][0]["path"],
        json!(session.join("source.rs"))
    );
}

/// Takes a map through assembly and dispatch against a changed native command.
fn prepare_script_rules(session: &Path, include_caller_rule: bool) -> Value {
    let clock = TestClock;
    for root in ["instruction-set-source", "instruction-set-raw"] {
        fs::write(
            session.join(root).join("guide.md"),
            "Scope: **/*.ps1\n# Rule\nKeep it.\n",
        )
        .unwrap();
        if include_caller_rule {
            fs::write(
                session.join(root).join("calls.md"),
                "# Caller contract\nCheck the parameters of commands called by scripts.\n",
            )
            .unwrap();
        }
    }
    update(session, Operation::Initialize, &clock).unwrap();
    update(session, Operation::Finalize, &clock).unwrap();
    let mut scoped: Value = serde_json::from_slice(&map()).unwrap();
    scoped["chapters"][0]["content"]["startLine"] = json!(2);
    scoped["chapters"][0]["content"]["endLine"] = json!(3);
    scoped["chapters"][0]["sources"][0]["startLine"] = json!(2);
    scoped["chapters"][0]["sources"][0]["endLine"] = json!(3);
    scoped["chapters"][0]["applicability"][0]["effectiveScope"] = json!("PowerShell files");
    scoped["chapters"][0]["applicability"][0]["necessaryPathScope"] =
        json!({"base":".","include":["**/*.ps1"]});
    scoped["chapters"][0]["applicability"][0]["necessaryPathScope"] =
        json!({"base":".","include":["**/*.ps1"]});
    scoped["chapters"][0]["applicability"][0]["declarations"] = json!([]);
    if include_caller_rule {
        let span = |root| json!({"root":root,"path":"calls.md","startLine":1,"endLine":2});
        scoped["chapters"].as_array_mut().unwrap().push(json!({
            "id":"callers","categoryId":"rules","content":span("instruction-set-raw"),
            "sources":[span("instruction-set-source")],"applicability":[{
                "effectiveScope":"Commands called by scripts","declarations":[span("instruction-set-source")],
                "origins":[],"necessaryPathScope":null,"uncertainties":[{
                    "reason":"The caller must be inspected to establish applicability.",
                    "evidence":[span("instruction-set-source")]
                }]
            }]
        }));
    }
    let map_path = session.join("map.json");
    update_map(
        session,
        &map_path,
        MapOperation::Append(serde_json::to_vec(&scoped).unwrap()),
        &clock,
    )
    .unwrap();
    assemble(session, &map_path, &clock).unwrap();
    let file = json!({"path":session.join("source.rs").to_str().unwrap(), "sizeBytes":1, "change":"modified"});
    let inventory = session.join("inventory.json");
    let groups = session.join("groups.json");
    fs::write(&inventory, serde_json::to_vec(&json!([file])).unwrap()).unwrap();
    fs::write(
        &groups,
        serde_json::to_vec(&json!([{"groupId":"group-1","files":[file]}])).unwrap(),
    )
    .unwrap();
    review_test_support::create_review_work(
        &inventory,
        &groups,
        &assembly_directory(session).join("focus-areas"),
        &session.join("work"),
        Some(session),
        Some(&session.join("findings")),
        review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
        &clock,
    )
    .unwrap()
}

#[test]
fn assembly_rejects_late_referrer_loss_in_descendants() {
    let fixture = Fixture::new();
    let session = &fixture.0;
    let clock = TestClock;
    fs::write(
        session.join("instruction-set-raw/parent.md"),
        "# Parent\nChild link\n",
    )
    .unwrap();
    fs::write(session.join("instruction-set-raw/child.md"), "# Child\n").unwrap();
    update(session, Operation::Initialize, &clock).unwrap();
    let span =
        |root, path, start, end| json!({"root":root,"path":path,"startLine":start,"endLine":end});
    let direct = |line| {
        serde_json::from_value::<ReferenceInput>(json!({"id":"parent","uri":"https://example.invalid/parent",
            "referrers":[{"parentId":null,"source":span("instruction-set-source","guide.md",line,line),
                "scope":format!("scope {line}"),
                "declarations":[span("instruction-set-source","guide.md",line,line)]}]})).unwrap()
    };
    update(session, Operation::Register(direct(1)), &clock).unwrap();
    update(
        session,
        Operation::Complete(ReferenceResult {
            reference_id: "parent".into(),
            outputs: vec!["parent.md".into()],
            error: None,
        }),
        &clock,
    )
    .unwrap();
    let child: ReferenceInput =
        serde_json::from_value(json!({"id":"child","uri":"https://example.invalid/child",
        "referrers":[{"parentId":"parent","source":span("instruction-set-raw","parent.md",2,2),
            "scope":"Nested scope","declarations":[]}]}))
        .unwrap();
    update(session, Operation::Register(child), &clock).unwrap();
    update(
        session,
        Operation::Complete(ReferenceResult {
            reference_id: "child".into(),
            outputs: vec!["child.md".into()],
            error: None,
        }),
        &clock,
    )
    .unwrap();
    update(session, Operation::Register(direct(2)), &clock).unwrap();
    update(session, Operation::Finalize, &clock).unwrap();
    let alternative = |line, origins| {
        json!({"effectiveScope":"Agent-authored scope",
        "origins":origins,"declarations":[span("instruction-set-source","guide.md",line,line)],
        "uncertainties":[],"necessaryPathScope":null})
    };
    let parent_origins = json!(["https://example.invalid/parent"]);
    let child_origins = json!([
        "https://example.invalid/parent",
        "https://example.invalid/child"
    ]);
    let chapter = |id, path, end, alternatives| {
        json!({"id":id,"categoryId":"rules",
        "content":span("instruction-set-raw",path,1,end),
        "sources":[span("instruction-set-raw",path,1,end)],"applicability":alternatives})
    };
    let parent = chapter(
        "parent",
        "parent.md",
        2,
        json!([
            alternative(1, parent_origins.clone()),
            alternative(2, parent_origins)
        ]),
    );
    let mut child = chapter(
        "child",
        "child.md",
        1,
        json!([alternative(1, child_origins.clone())]),
    );
    let mut direct_chapter = chapter(
        "direct",
        "guide.md",
        2,
        json!([{
            "effectiveScope":"Unrestricted","declarations":[],"origins":[],"uncertainties":[],"necessaryPathScope":null
        }]),
    );
    direct_chapter["sources"] = json!([span("instruction-set-source", "guide.md", 1, 2)]);
    let map_path = session.join("map.json");
    let map = json!({"schemaVersion":3,"categories":[{"id":"rules","title":"Rules"}],
        "chapters":[direct_chapter,parent,child]});
    update_map(
        session,
        &map_path,
        MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &clock,
    )
    .unwrap();
    fs::create_dir_all(session.join("focus-areas")).unwrap();
    fs::write(session.join("focus-areas/previous.md"), "Previous\n").unwrap();
    fs::write(
        session.join("instruction-set-categories.md"),
        "Previous catalog\n",
    )
    .unwrap();
    assemble(session, &map_path, &clock).unwrap_err();
    assert_eq!(
        fs::read_to_string(session.join("focus-areas/previous.md")).unwrap(),
        "Previous\n"
    );
    child["applicability"]
        .as_array_mut()
        .unwrap()
        .push(alternative(2, child_origins));
    let correction =
        json!({"schemaVersion":3,"categories":[{"id":"rules","title":"Rules"}],"chapters":[child]});
    update_map(
        session,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&correction).unwrap(),
            remove_chapter_ids: Vec::new(),
        },
        &clock,
    )
    .unwrap();
    assemble(session, &map_path, &clock).unwrap();
    assert!(
        !assembly_directory(session)
            .join("focus-areas/previous.md")
            .exists()
    );
}
