//! Exercises local workflow commands through the installed executable boundary.
#![allow(
    clippy::indexing_slicing,
    reason = "The CLI fixtures inspect fixed JSON responses from controlled commands"
)]

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use ss_ai_review_workflow::{
    focus_area_expansion, focus_area_generation, focus_area_map, focus_area_verify, review_filter,
    review_work, source_checkout, worker_input,
};
use ss_ai_runtime::{
    DEFAULT_OUTPUT_BUDGET_BYTES, LockMode, NativeProcess, ResourceLock, SystemClock,
};
use tempfile::{Builder, TempDir};

/// Keeps review initialization fixtures in an OS-managed temporary directory.
struct ReviewFixture(TempDir);

impl ReviewFixture {
    fn new() -> Self {
        let directory = Builder::new().prefix("review-init-cli-").tempdir().unwrap();
        prepare_test_source(directory.path());
        Self(directory)
    }
}

fn prepare_test_source(session: &Path) {
    source_checkout::prepare_source(
        &source_checkout::PrepareSourceOptions {
            session_state: session,
            kind: source_checkout::SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(session),
            pinned_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(session),
        &SystemClock::default(),
    )
    .unwrap();
}

/// CLI callers must supply the caller-held identity and receive private focus snapshots.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn review_initialization_cli_binds_the_preparation_identity() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path();
    let clock = SystemClock::default();
    let source = session.join("instruction-set-source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    let identity = {
        let _operation = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(session, &clock).unwrap();
        focus_area_generation::invalidate_snapshot_locked(session, &clock).unwrap();
        focus_area_generation::bind_snapshot_locked(session, &[], None, &clock).unwrap();
        let identity =
            focus_area_generation::bind_restore_locked(session, &source, None, &clock).unwrap();
        focus_area_generation::record_confirmed_miss_locked(session, &identity, &clock).unwrap();
        identity
    };
    let generation = focus_area_generation::begin(session, &identity, &clock).unwrap();
    let preparation = Path::new(&generation.session_state);
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Initialize,
        &clock,
    )
    .unwrap();
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Finalize,
        &clock,
    )
    .unwrap();
    let span = |root| json!({"root":root,"path":"guide.md","startLine":1,"endLine":2});
    let map = json!({"schemaVersion":1,"categories":[{"id":"rules","title":"Rules"}],
        "chapters":[{"id":"rule","categoryId":"rules","content":span("instruction-set-raw"),
            "sources":[span("instruction-set-source")],"applicability":[{
                "effectiveScope":"No explicit restriction; interpret the guideline in context.",
                "declarations":[],"origins":[],"uncertainties":[]}]}]});
    let map_path = preparation.join("focus-area-map.json");
    focus_area_map::update(
        preparation,
        &map_path,
        focus_area_map::MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &clock,
    )
    .unwrap();
    let assembled = focus_area_map::assemble(preparation, &map_path, &clock).unwrap();
    let inspection = focus_area_verify::inspect(
        preparation,
        focus_area_verify::InspectOptions {
            map_path: &map_path,
            mode: focus_area_verify::InspectMode::Chapters,
            category_id: None,
            chapter_id: None,
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
            include_text: false,
        },
        &clock,
    )
    .unwrap();
    let chapters: Vec<_> = inspection["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| {
            json!({
                "chapterId": chapter["id"],
                "observedDigest": chapter["chapterDigest"],
                "verdict": "verified",
                "note": null
            })
        })
        .collect();
    focus_area_verify::update_verification(
        preparation,
        focus_area_verify::VerificationOperation::Record(
            serde_json::to_vec(&json!({
                "chapters": chapters,
                "verdict": "clean",
                "mapSha256": assembled["mapSha256"],
                "outputsSha256": assembled["outputsSha256"],
                "omissions": [],
                "summary": "Generated scope and provenance match the retained sources.",
                "emptyMapConfirmed": false
            }))
            .unwrap(),
        ),
        focus_area_verify::VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&generation.generation_id),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap();
    focus_area_generation::publish(session, &generation.generation_id, &clock).unwrap();

    let files = json!([{"path":session.join("file.rs"),"sizeBytes":1,"change":"modified"}]);
    let inventory = session.join("inventory.json");
    let groups = session.join("groups.json");
    fs::write(&inventory, serde_json::to_vec(&files).unwrap()).unwrap();
    fs::write(
        &groups,
        serde_json::to_vec(&json!([{"groupId":"group-1","files":files}])).unwrap(),
    )
    .unwrap();
    fs::write(
        session.join("scope.md"),
        "# Scope\n\nReview the repository.\n",
    )
    .unwrap();
    fs::write(
        session.join("content-overview.md"),
        "# Overview\n\nOne changed source file.\n",
    )
    .unwrap();
    let filter_output = session.join("review-filter");
    let output = session.join("work");
    let run = |session_arg: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
        command
            .args(["workflow", "create-review-filter", "--scope-path"])
            .arg(session.join("scope.md"))
            .arg("--overview-path")
            .arg(session.join("content-overview.md"))
            .arg("--inventory-path")
            .arg(&inventory)
            .arg("--file-groups-path")
            .arg(&groups)
            .arg("--focus-area-directory")
            .arg(session.join("focus-areas"))
            .arg("--repository-root")
            .arg(session)
            .arg("--output-directory")
            .arg(&filter_output);
        if session_arg {
            command.arg("--session-state").arg(session);
        }

        // Exercises the three focus-preparation commands in an isolated subprocess fixture.
        #[expect(
            clippy::items_after_statements,
            reason = "This subprocess fixture is local to the one review initialization scenario that invokes it"
        )]
        fn focus_preparation_cli_round_trips_new_reliability_commands() {
            let fixture = ReviewFixture::new();
            let session = fixture.0.path();
            let clock = SystemClock::default();
            let source = session.join("instruction-set-source");
            fs::create_dir_all(&source).unwrap();
            fs::write(source.join("guide.md"), "x".repeat(20_000)).unwrap();
            let identity = {
                let _operation = ResourceLock::open(
                    &session.join("focus-area-cache-operation"),
                    LockMode::Exclusive,
                    &clock,
                )
                .unwrap();
                focus_area_generation::invalidate_locked(session, &clock).unwrap();
                focus_area_generation::invalidate_snapshot_locked(session, &clock).unwrap();
                focus_area_generation::bind_snapshot_locked(session, &[], None, &clock).unwrap();
                let identity =
                    focus_area_generation::bind_restore_locked(session, &source, None, &clock)
                        .unwrap();
                focus_area_generation::record_confirmed_miss_locked(session, &identity, &clock)
                    .unwrap();
                identity
            };
            let generation = focus_area_generation::begin(session, &identity, &clock).unwrap();
            let preparation = Path::new(&generation.session_state);
            focus_area_expansion::update(
                preparation,
                focus_area_expansion::Operation::Initialize,
                &clock,
            )
            .unwrap();
            focus_area_expansion::update(
                preparation,
                focus_area_expansion::Operation::Finalize,
                &clock,
            )
            .unwrap();
            let span = |root| {
                json!({
                    "root": root,
                    "path": "guide.md",
                    "startLine": 1,
                    "endLine": 1
                })
            };
            let map = json!({
                "schemaVersion": 1,
                "categories": [{"id": "rules", "title": "Rules"}],
                "chapters": [{
                    "id": "rule",
                    "categoryId": "rules",
                    "content": span("instruction-set-raw"),
                    "sources": [span("instruction-set-source")],
                    "applicability": [{
                        "effectiveScope": "No explicit restriction; interpret the guideline in context.",
                        "declarations": [],
                        "origins": [],
                        "uncertainties": []
                    }]
                }]
            });
            let map_path = preparation.join("focus-area-map.json");
            focus_area_map::update(
                preparation,
                &map_path,
                focus_area_map::MapOperation::Append(serde_json::to_vec(&map).unwrap()),
                &clock,
            )
            .unwrap();
            let assembled = focus_area_map::assemble(preparation, &map_path, &clock).unwrap();

            let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
                .args(["workflow", "inspect-focus-area-map", "--session-state"])
                .arg(preparation)
                .arg("--map-path")
                .arg(&map_path)
                .args(["--mode", "chapters", "--include-text"])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let inspection_envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(inspection_envelope["delivery"], "file");
            let inspection: Value = serde_json::from_slice(
                &fs::read(inspection_envelope["path"].as_str().unwrap()).unwrap(),
            )
            .unwrap();

            let draft = preparation.join("verification-draft.json");
            fs::write(
                &draft,
                serde_json::to_vec(&json!({
                    "chapters": [{
                        "chapterId": "rule",
                        "observedDigest": inspection["chapters"][0]["chapterDigest"],
                        "verdict": "verified",
                        "note": null
                    }],
                    "verdict": "clean",
                    "mapSha256": assembled["mapSha256"],
                    "outputsSha256": assembled["outputsSha256"],
                    "omissions": [],
                    "summary": "The chapter matches its retained source.",
                    "emptyMapConfirmed": false
                }))
                .unwrap(),
            )
            .unwrap();
            let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
                .args([
                    "workflow",
                    "update-focus-area-verification",
                    "--session-state",
                ])
                .arg(preparation)
                .arg("--map-path")
                .arg(&map_path)
                .args(["--operation", "record", "--generation-id"])
                .arg(&generation.generation_id)
                .arg("--input-path")
                .arg(&draft)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let status: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(status["verdict"], "clean");
            assert_eq!(status["complete"], true);

            let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
                .args(["workflow", "reopen-focus-area-expansion", "--session-state"])
                .arg(session)
                .arg("--generation-id")
                .arg(&generation.generation_id)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let reopened: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(reopened["state"], "Unknown");
            assert!(!preparation.join("scope-verification.json").exists());
        }

        focus_preparation_cli_round_trips_new_reliability_commands();
        command.output().unwrap()
    };
    let result = run(false);
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(!filter_output.exists());
    let result = run(true);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let result: Value = serde_json::from_slice(&result.stdout).unwrap();
    let filter_manifest = PathBuf::from(result["manifestPath"].as_str().unwrap());
    let queue = PathBuf::from(result["queuePath"].as_str().unwrap());
    let next = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "next-review-item", "--queue-path"])
        .arg(&queue)
        .output()
        .unwrap();
    assert!(next.status.success());
    let group: Value = serde_json::from_slice(&next.stdout).unwrap();
    let group = &group["item"];
    let decision_path = PathBuf::from(group["decisionPath"].as_str().unwrap());
    fs::write(
        &decision_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "groupId": group["groupId"],
            "inspectedFileContents": false,
            "decisions": [{
                "focusAreaId": "focus-001",
                "relevant": true,
                "reason": "The group plausibly belongs to the sole review focus."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let recorded = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "record-filter-decision", "--manifest-path"])
        .arg(&filter_manifest)
        .arg("--decision-path")
        .arg(&decision_path)
        .args(["--replace", "--group-id"])
        .arg(group["groupId"].as_str().unwrap())
        .output()
        .unwrap();
    assert!(
        recorded.status.success(),
        "{}",
        String::from_utf8_lossy(&recorded.stderr)
    );
    let sealed = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "validate-review-filter", "--manifest-path"])
        .arg(&filter_manifest)
        .arg("--seal")
        .output()
        .unwrap();
    assert!(
        sealed.status.success(),
        "{}",
        String::from_utf8_lossy(&sealed.stderr)
    );
    let review = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "create-review-work", "--filter-manifest-path"])
        .arg(&filter_manifest)
        .arg("--artifact-directory")
        .arg(session.join("artifacts"))
        .arg("--output-directory")
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        review.status.success(),
        "{}",
        String::from_utf8_lossy(&review.stderr)
    );
    let result: Value = serde_json::from_slice(&review.stdout).unwrap();
    assert_eq!(result["fileCount"], 1);
    let manifest: Value = serde_json::from_slice(
        &fs::read(result.get("manifestPath").unwrap().as_str().unwrap()).unwrap(),
    )
    .unwrap();
    let snapshot = Path::new(
        manifest
            .get("reviewers")
            .unwrap()
            .get(0)
            .unwrap()
            .get("focusArea")
            .unwrap()
            .as_str()
            .unwrap(),
    );
    assert!(snapshot.starts_with(filter_output));
    assert_eq!(
        fs::read(snapshot).unwrap(),
        fs::read(session.join("focus-areas/focus-rules.md")).unwrap()
    );
}

/// CLI preparation spills the real committed reviewer batch through the output boundary.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn prepare_next_reviewers_cli_spills_every_committed_reviewer() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path();
    let clock = SystemClock::default();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let focus_directory = session.join("focus-areas");
    fs::create_dir_all(&focus_directory).unwrap();
    fs::write(
        focus_directory.join("focus-contracts.md"),
        "# Review contracts\n\nReview documented contracts.\n",
    )
    .unwrap();
    fs::write(session.join("scope.md"), "# Scope\n\nReview all groups.\n").unwrap();
    fs::write(
        session.join("content-overview.md"),
        "# Overview\n\nA bounded multi-group review.\n",
    )
    .unwrap();
    fs::write(session.join("references.md"), "# References\n").unwrap();
    let files: Vec<_> = (0..20)
        .map(|index| {
            json!({
                "path": session.join(format!("source-{index:02}.rs")),
                "sizeBytes": 1,
                "change": "modified"
            })
        })
        .collect();
    let groups: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            json!({
                "groupId": format!("group-{index:03}"),
                "files": [file]
            })
        })
        .collect();
    let inventory_path = session.join("inventory.json");
    let groups_path = session.join("groups.json");
    fs::write(&inventory_path, serde_json::to_vec(&files).unwrap()).unwrap();
    fs::write(&groups_path, serde_json::to_vec(&groups).unwrap()).unwrap();
    let filter_output = session.join("review-filter");
    let created = review_filter::create(
        &review_filter::CreateOptions {
            session_state: session,
            scope_path: &session.join("scope.md"),
            overview_path: &session.join("content-overview.md"),
            inventory_path: &inventory_path,
            file_groups_path: &groups_path,
            focus_area_directory: &focus_directory,
            repository_root: session,
            output_directory: &filter_output,
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
        },
        &clock,
    )
    .unwrap();
    let filter_manifest_path = PathBuf::from(created["manifestPath"].as_str().unwrap());
    let filter_queue_path = PathBuf::from(created["queuePath"].as_str().unwrap());
    let filter_manifest: Value =
        serde_json::from_slice(&fs::read(&filter_manifest_path).unwrap()).unwrap();
    let executable = env::current_exe().unwrap();
    for _ in filter_manifest["groups"].as_array().unwrap() {
        let claimed = review_work::next(&filter_queue_path, &clock).unwrap();
        let group_id = claimed["item"]["groupId"].as_str().unwrap();
        let attempt = session.join("filter-attempts").join(group_id);
        let assignment = worker_input::create_assignment(
            &worker_input::AssignmentOptions {
                phase: "filter",
                session_state: session,
                scope_path: Some(Path::new(filter_manifest["scopePath"].as_str().unwrap())),
                output_directory: &attempt,
                skill_root: &skill,
                executable: &executable,
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: Some(&filter_manifest_path),
                group_id: Some(group_id),
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &clock,
        )
        .unwrap();
        let decision_path = session.join(format!("{group_id}-decision.json"));
        fs::write(
            &decision_path,
            serde_json::to_vec(&json!({
                "schemaVersion": 2,
                "groupId": group_id,
                "inspectedFileContents": false,
                "decisions": [{
                    "focusAreaId": "focus-001",
                    "relevant": true,
                    "reason": "The group belongs to the review focus."
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        review_filter::record_decision(
            &filter_manifest_path,
            &decision_path,
            Some(Path::new(assignment["assignmentPath"].as_str().unwrap())),
            false,
            None,
            &clock,
        )
        .unwrap();
    }
    review_filter::validate(&filter_manifest_path, true, &clock).unwrap();
    let work = review_work::create_from_filter(
        &filter_manifest_path,
        &session.join("artifacts"),
        &session.join("review-work"),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let attempts = session.join("review-attempts");
    let result = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "prepare-next-reviewers", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--session-state")
        .arg(session)
        .arg("--output-directory")
        .arg(&attempts)
        .arg("--skill-root")
        .arg(&skill)
        .args(["--count", "20", "--max-bytes", "65536"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stdout.len() <= DEFAULT_OUTPUT_BUDGET_BYTES);
    let descriptor: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(descriptor["delivery"], "file");
    let spill_path = Path::new(descriptor["path"].as_str().unwrap());
    let spilled: Value = serde_json::from_slice(&fs::read(spill_path).unwrap()).unwrap();
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let queue_path = Path::new(manifest["focusAreaQueuePath"].as_str().unwrap());
    let queue: Value = serde_json::from_slice(&fs::read(queue_path).unwrap()).unwrap();
    let committed: BTreeSet<_> = queue["claimed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|claim| claim["reviewerId"].as_str().unwrap())
        .collect();
    let spilled_ids: BTreeSet<_> = spilled["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["reviewerId"].as_str().unwrap())
        .collect();
    assert!(!committed.is_empty());
    assert!(committed.is_subset(&spilled_ids));
}

/// File-backed single-line titles accept the line ending added by text editors.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn regroup_title_path_accepts_a_trailing_line_ending() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path();
    let clock = SystemClock::default();
    let source = session.join("instruction-set-source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    let identity = {
        let _operation = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(session, &clock).unwrap();
        focus_area_generation::invalidate_snapshot_locked(session, &clock).unwrap();
        focus_area_generation::bind_snapshot_locked(session, &[], None, &clock).unwrap();
        let identity =
            focus_area_generation::bind_restore_locked(session, &source, None, &clock).unwrap();
        focus_area_generation::record_confirmed_miss_locked(session, &identity, &clock).unwrap();
        identity
    };
    let generation = focus_area_generation::begin(session, &identity, &clock).unwrap();
    let preparation = Path::new(&generation.session_state);
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Initialize,
        &clock,
    )
    .unwrap();
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Finalize,
        &clock,
    )
    .unwrap();
    let span = |root| json!({"root":root,"path":"guide.md","startLine":1,"endLine":2});
    let map = json!({"schemaVersion":1,"categories":[{"id":"rules","title":"Rules"}],
        "chapters":[{"id":"rule","categoryId":"rules","content":span("instruction-set-raw"),
            "sources":[span("instruction-set-source")],"applicability":[{
                "effectiveScope":"No explicit restriction; interpret the guideline in context.",
                "declarations":[],"origins":[],"uncertainties":[]}]}]});
    let map_path = preparation.join("focus-area-map.json");
    focus_area_map::update(
        preparation,
        &map_path,
        focus_area_map::MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &clock,
    )
    .unwrap();
    let original = fs::read(&map_path).unwrap();
    let title_path = preparation.join("title.txt");

    for ending in ["\n", "\r\n"] {
        fs::write(&map_path, &original).unwrap();
        fs::write(&title_path, format!("Renamed{ending}")).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .args(["workflow", "update-focus-area-map"])
            .arg("--session-state")
            .arg(preparation)
            .arg("--path")
            .arg(&map_path)
            .args([
                "--operation",
                "regroup",
                "--category-id",
                "rules",
                "--new-category-id",
                "renamed",
                "--title-path",
            ])
            .arg(&title_path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let updated: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
        assert_eq!(updated.pointer("/categories/0/title").unwrap(), "Renamed");
    }
}

/// Consolidation requires both Phase 3 evidence documents at the CLI boundary.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn consolidation_cli_requires_candidates_and_plan_paths() {
    for omitted in ["--candidates-path", "--plan-path"] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
        command.args([
            "workflow",
            "consolidate-findings",
            "--reviewer-directory",
            "reviewers",
            "--output-path",
            "output.json",
        ]);
        if omitted != "--candidates-path" {
            command.args(["--candidates-path", "candidates.json"]);
        }
        if omitted != "--plan-path" {
            command.args(["--plan-path", "plan.json"]);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).starts_with("invalidInput: "));
    }
}

/// Builds the normal CLI invocation with a restricted Linux process stack.
///
/// The limit is below the ungrouped debug parser's frame and leaves room for
/// startup and command execution; other platforms exercise their native limit.
fn workflow_command() -> Command {
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new("sh");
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

/// The learning command writes the complete summary and bounds stdout.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn learning_summary_cli_persists_full_output_and_returns_a_bounded_receipt() {
    let fixture = ReviewFixture::new();
    let output_path = fixture.0.path().join("learning-summary.json");
    let output = workflow_command()
        .args(["workflow", "learning-summary"])
        .arg("--session-state")
        .arg(fixture.0.path())
        .arg("--output-path")
        .arg(&output_path)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["schemaVersion"], 1);
    assert_eq!(receipt["hasLearningSignals"], false);
    assert_eq!(receipt["outputPath"], output_path.to_str().unwrap());
    let full: Value = serde_json::from_slice(&fs::read(&output_path).unwrap()).unwrap();
    assert_eq!(full["schemaVersion"], 1);
    assert_eq!(full["hasLearningSignals"], false);
}

/// Spilled cluster reads remain outside the reviewer artifact directory.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn read_cluster_spill_does_not_pollute_reviewer_artifacts() {
    let directory = Builder::new()
        .prefix("cluster-read-spill-")
        .tempdir()
        .unwrap();
    let reviewers = directory.path().join("reviewers");
    fs::create_dir_all(&reviewers).unwrap();
    let finding = |id: &str| {
        json!({
            "schemaVersion":1,
            "id":id,
            "origin":"reviewer",
            "sourceFindingIds":[id],
            "title":"Large finding",
            "description":"x".repeat(12_000),
            "reasoning":"Reason",
            "consequence":"Impact",
            "recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/lib.rs"}
        })
    };
    fs::write(
        reviewers.join("arbitrary.json"),
        serde_json::to_vec(&json!({
            "schemaVersion":3,
            "kind":"reviewer",
            "reviewerId":"reviewer",
            "focusArea":"logical-focus",
            "findings":[finding("external-1"), finding("external-2")],
            "writeupReceipts":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let candidates = reviewers.join("candidates.plan");
    fs::write(
        &candidates,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "clusters":[{"findingIds":["external-1","external-2"]}]
        }))
        .unwrap(),
    )
    .unwrap();

    let expected_spill_parent = fs::canonicalize(directory.path()).unwrap();

    for _ in 0..2 {
        let output = workflow_command()
            .current_dir(directory.path())
            .args([
                "workflow",
                "read-cluster-findings",
                "--reviewer-directory",
                reviewers.to_str().unwrap(),
                "--finding-id",
                "external-1",
                "--finding-id",
                "external-2",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let descriptor: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(descriptor["delivery"], "file");
        let spill_path = Path::new(descriptor["path"].as_str().unwrap());
        assert_eq!(
            fs::canonicalize(spill_path.parent().unwrap()).unwrap(),
            expected_spill_parent
        );
    }

    let output = workflow_command()
        .current_dir(directory.path())
        .args([
            "workflow",
            "read-cluster-findings",
            "--reviewer-directory",
            reviewers.to_str().unwrap(),
            "--candidates-path",
            candidates.to_str().unwrap(),
            "--cluster-index",
            "0",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let descriptor: Value = serde_json::from_slice(&output.stdout).unwrap();
    let spill_path = Path::new(descriptor["path"].as_str().unwrap());
    assert_eq!(
        fs::canonicalize(spill_path.parent().unwrap()).unwrap(),
        expected_spill_parent
    );

    let entries: Vec<_> = fs::read_dir(&reviewers).unwrap().collect();
    let names: BTreeSet<_> = entries
        .iter()
        .map(|entry| entry.as_ref().unwrap().file_name())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["arbitrary.json".into(), "candidates.plan".into()])
    );
}

/// Title prose is read from UTF-8 files before report publication begins.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn report_cli_rejects_missing_or_non_utf8_title_without_output() {
    let directory = Builder::new().prefix("report-cli-").tempdir().unwrap();
    let title = directory.path().join("title.txt");
    let output_path = directory.path().join("report.html");
    for contents in [None, Some(&[0xff][..])] {
        if let Some(contents) = contents {
            fs::write(&title, contents).unwrap();
        }
        let output = workflow_command()
            .current_dir(directory.path())
            .args([
                "workflow",
                "render-review-html",
                "--path",
                "input.md",
                "--output-path",
            ])
            .arg(&output_path)
            .args([
                "--skill-root",
                "skill",
                "--tools-directory",
                "tools",
                "--title-path",
            ])
            .arg(&title)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).starts_with("invalidInput: "));
        assert!(!output_path.exists());
    }
}

/// Every command reaches its operation without exhausting the parser stack.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn all_workflow_commands_dispatch_with_a_bounded_stack() {
    let directory = Builder::new().prefix("workflow-stack-").tempdir().unwrap();
    let cases: &[(&[&str], bool)] = &[
        (
            &[
                "prepare-source",
                "--session-state",
                "missing",
                "--kind",
                "directorySnapshot",
                "--source-root",
                "missing",
            ],
            false,
        ),
        (&["verify-source", "--session-state", "missing"], false),
        (&["cleanup-source", "--session-state", "missing"], false),
        (
            &[
                "restore-focus-area-cache",
                "--session-state",
                "missing",
                "--input-directory",
                "missing",
                "--skill-root",
                "missing",
                "--recipe-path",
                "missing",
                "--cache-directory",
                "missing",
                "--generator-profile",
                "profile",
                "--freshness-days",
                "1",
                "--now-utc",
                "2024-05-06T07:08:09Z",
                "--refresh",
            ],
            false,
        ),
        (
            &["begin-focus-area-generation", "--session-state", "missing"],
            false,
        ),
        (
            &[
                "publish-focus-area-generation",
                "--session-state",
                "missing",
            ],
            false,
        ),
        (
            &[
                "save-focus-area-cache",
                "--session-state",
                "missing",
                "--now-utc",
                "2024-05-06T07:08:09Z",
            ],
            false,
        ),
        (
            &[
                "validate-focus-area-artifacts",
                "--session-state",
                "missing",
            ],
            false,
        ),
        (
            &["reopen-focus-area-expansion", "--session-state", "missing"],
            false,
        ),
        (
            &[
                "update-focus-area-expansion",
                "--session-state",
                "missing",
                "--operation",
                "register",
                "--input-path",
                "missing",
                "--reference-id",
                "reference",
            ],
            false,
        ),
        (
            &[
                "update-focus-area-map",
                "--session-state",
                "missing",
                "--path",
                "missing",
                "--operation",
                "empty",
            ],
            false,
        ),
        (
            &[
                "update-focus-area-map",
                "--session-state",
                "missing",
                "--path",
                "missing",
                "--operation",
                "regroup",
                "--input-path",
                "missing",
                "--category-id",
                "old",
                "--new-category-id",
                "new",
                "--title",
                "Title",
            ],
            false,
        ),
        (
            &[
                "validate-focus-area-map",
                "--session-state",
                "missing",
                "--map-path",
                "missing",
                "--complete",
            ],
            false,
        ),
        (
            &[
                "assemble-focus-areas",
                "--session-state",
                "missing",
                "--map-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "inspect-focus-area-map",
                "--session-state",
                "missing",
                "--map-path",
                "missing",
                "--mode",
                "compare",
                "--limit",
                "1",
                "--include-text",
            ],
            false,
        ),
        (
            &[
                "update-focus-area-verification",
                "--session-state",
                "missing",
                "--map-path",
                "missing",
                "--operation",
                "status",
                "--limit",
                "1",
            ],
            false,
        ),
        (
            &[
                "snapshot-instructions",
                "--session-state",
                "missing",
                "--skill-root",
                "missing",
                "--repository-root",
                "missing",
                "--repository-instruction",
                "missing",
                "--user-instructions-only",
            ],
            false,
        ),
        (
            &[
                "set-review-input",
                "--kind",
                "inventory",
                "--input-path",
                "missing",
                "--path",
                "output",
            ],
            false,
        ),
        (
            &[
                "create-review-filter",
                "--scope-path",
                "missing",
                "--overview-path",
                "missing",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--focus-area-directory",
                "missing",
                "--repository-root",
                "missing",
                "--output-directory",
                "output",
            ],
            false,
        ),
        (
            &[
                "record-filter-decision",
                "--manifest-path",
                "missing",
                "--decision-path",
                "missing",
            ],
            false,
        ),
        (
            &["validate-review-filter", "--manifest-path", "missing"],
            false,
        ),
        (
            &[
                "review-status",
                "--phase",
                "filter",
                "--manifest-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "create-review-work",
                "--filter-manifest-path",
                "missing",
                "--output-directory",
                "output",
                "--artifact-directory",
                "artifacts",
            ],
            false,
        ),
        (
            &[
                "initialize-review-queue",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--queue-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "start-review",
                "--output-directory",
                "missing",
                "--reviewer-id",
                "reviewer",
                "--focus-area",
                "focus",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--queue-path",
                "missing",
            ],
            false,
        ),
        (&["next-review-item", "--queue-path", "missing"], false),
        (
            &[
                "complete-review-group",
                "--queue-path",
                "missing",
                "--group-id",
                "group",
            ],
            false,
        ),
        (
            &[
                "set-review-assessment",
                "--queue-path",
                "missing",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--assessment-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "complete-review-batch",
                "--queue-path",
                "missing",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--artifact-path",
                "missing",
                "--batch-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "fail-review-worker",
                "--queue-path",
                "missing",
                "--reason",
                "failure",
            ],
            false,
        ),
        (&["list-pending-writeups", "--queue-path", "missing"], false),
        (
            &[
                "get-pending-writeup",
                "--queue-path",
                "missing",
                "--writeup-id",
                "reviewer-W1",
            ],
            false,
        ),
        (
            &[
                "enqueue-writeup",
                "--queue-path",
                "missing",
                "--artifact-path",
                "missing",
                "--group-id",
                "group",
                "--assessment-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "validate-review-work",
                "--manifest-path",
                "missing",
                "--artifact-directory",
                "missing",
            ],
            false,
        ),
        (
            &[
                "prepare-next-reviewers",
                "--manifest-path",
                "missing",
                "--session-state",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
                "--count",
                "1",
            ],
            false,
        ),
        (
            &[
                "prepare-next-filter-groups",
                "--filter-manifest-path",
                "missing",
                "--session-state",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
                "--count",
                "1",
            ],
            false,
        ),
        (
            &[
                "prepare-writeup-assignments",
                "--manifest-path",
                "missing",
                "--session-state",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
                "--item",
                "reviewer:writeup",
            ],
            false,
        ),
        (
            &[
                "prepare-adjudicator-assignments",
                "--candidates-path",
                "missing",
                "--reviewer-directory",
                "missing",
                "--session-state",
                "missing",
                "--scope-path",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (&["learning-summary", "--session-state", "missing"], true),
        (
            &[
                "worker-assignment",
                "--phase",
                "review",
                "--session-state",
                "missing",
                "--scope-path",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (
            &[
                "worker-document",
                "--assignment-path",
                "missing",
                "--document-id",
                "document",
            ],
            false,
        ),
        (&["render", "--request-path", "missing"], false),
        (&["validate-overview", "--path", "missing"], false),
        (
            &[
                "prepare-markdown",
                "--path",
                "missing",
                "--output-directory",
                "output",
            ],
            false,
        ),
        (
            &["render-markdown-files", "--request-path", "missing"],
            false,
        ),
        (&["resolve-anchor", "--request-path", "missing"], false),
        (
            &[
                "render-review-html",
                "--path",
                "missing",
                "--output-path",
                "missing",
                "--skill-root",
                "missing",
                "--tools-directory",
                "missing",
                "--title-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "test-review-report-tools",
                "--skill-root",
                "missing",
                "--tools-directory",
                "missing",
            ],
            false,
        ),
        (
            &[
                "install-review-report-tools",
                "--skill-root",
                "missing",
                "--tools-directory",
                "missing",
            ],
            false,
        ),
        (
            &[
                "audit-add-decisions",
                "--path",
                "missing",
                "--plan-path",
                "missing",
                "--recorded-utc",
                "2024-05-06T07:08:09Z",
            ],
            false,
        ),
        (
            &[
                "audit-poll-classification",
                "--artifact-path",
                "missing",
                "--decisions-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "audit-add-feedback",
                "--path",
                "missing",
                "--findings-path",
                "missing",
                "--response-id",
                "response",
                "--finding-id",
                "finding",
                "--text-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "audit-get-feedback",
                "--path",
                "missing",
                "--finding-id",
                "finding",
            ],
            false,
        ),
        (
            &[
                "audit-test-merge-approval",
                "--path",
                "missing",
                "--pull-request-url",
                "https://example.com/p",
                "--source-commit",
                "abc",
            ],
            false,
        ),
        (
            &[
                "audit-set-merge-approval",
                "--path",
                "missing",
                "--context-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "audit-set-merge-approval-values",
                "--path",
                "missing",
                "--context-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "approved",
                "build",
                "--path",
                "missing",
                "--decisions-path",
                "missing",
                "--output-path",
                "output",
            ],
            false,
        ),
        (&["approved", "check", "--path", "missing"], false),
        (
            &["approved", "check-request", "--request-path", "missing"],
            false,
        ),
        (
            &[
                "plan-initialize",
                "--kind",
                "updates",
                "--path",
                "plan.json",
            ],
            true,
        ),
        (
            &[
                "plan-append",
                "--kind",
                "updates",
                "--path",
                "missing",
                "--item-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "initialize-finding",
                "--output-directory",
                ".",
                "--reviewer-id",
                "reviewer",
                "--focus-area",
                "correctness",
            ],
            true,
        ),
        (
            &[
                "add-finding",
                "--artifact-path",
                "missing",
                "--finding-path",
                "missing",
                "--origin",
                "reviewer",
            ],
            false,
        ),
        (
            &[
                "complete-review-detection",
                "--queue-path",
                "missing",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--artifact-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "validate-candidates",
                "--path",
                "missing",
                "--index-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "read-cluster-findings",
                "--reviewer-directory",
                "missing",
                "--finding-id",
                "missing-id",
            ],
            false,
        ),
        (
            &[
                "validate-findings",
                "--path",
                "missing",
                "--reviewer-id",
                "reviewer",
            ],
            true,
        ),
        (
            &[
                "finding-index",
                "--reviewer-directory",
                "missing",
                "--output-path",
                "output",
            ],
            false,
        ),
        (
            &[
                "consolidate-findings",
                "--reviewer-directory",
                "missing",
                "--output-path",
                "output",
                "--candidates-path",
                "missing-candidates",
                "--plan-path",
                "missing-plan",
            ],
            false,
        ),
        (
            &[
                "update-finding",
                "--artifact-path",
                "missing",
                "--plan-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "remove-finding",
                "--artifact-path",
                "missing",
                "--plan-path",
                "missing",
                "--now-utc",
                "2024-05-06T07:08:09Z",
            ],
            false,
        ),
        (
            &["list-removed-findings", "--artifact-path", "missing"],
            false,
        ),
    ];

    let help = workflow_command()
        .current_dir(directory.path())
        .args(["workflow", "--help"])
        .output()
        .unwrap();
    assert!(
        help.status.success(),
        "{}",
        String::from_utf8_lossy(&help.stderr)
    );
    let help = String::from_utf8(help.stdout).unwrap();
    let listed: BTreeSet<_> = help
        .lines()
        .skip_while(|line| *line != "Commands:")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| *name != "help")
        .collect();
    let covered: BTreeSet<_> = cases
        .iter()
        .map(|(arguments, _)| *arguments.first().unwrap())
        .collect();
    assert_eq!(covered, listed);

    for command in [
        "worker-document",
        "restore-focus-area-cache",
        "begin-focus-area-generation",
        "publish-focus-area-generation",
        "save-focus-area-cache",
        "validate-focus-area-artifacts",
        "update-focus-area-expansion",
        "reopen-focus-area-expansion",
        "update-focus-area-map",
        "validate-focus-area-map",
        "assemble-focus-areas",
        "inspect-focus-area-map",
        "update-focus-area-verification",
        "snapshot-instructions",
        "create-review-filter",
        "record-filter-decision",
        "validate-review-filter",
    ] {
        let invalid = workflow_command()
            .current_dir(directory.path())
            .args(["workflow", command])
            .output()
            .unwrap();
        assert_eq!(invalid.status.code(), Some(1));
        assert!(invalid.stdout.is_empty());
        let diagnostic = String::from_utf8_lossy(&invalid.stderr);
        assert!(diagnostic.starts_with("invalidInput: "), "{diagnostic}");
    }

    for (arguments, succeeds) in cases {
        let output = workflow_command()
            .current_dir(directory.path())
            .arg("workflow")
            .args(*arguments)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(if *succeeds { 0 } else { 1 }),
            "{arguments:?}: {stderr}"
        );
        if *succeeds {
            let result: Value = serde_json::from_slice(&output.stdout).unwrap();
            if arguments.first() == Some(&"validate-findings") {
                assert_eq!(result.get("isValid"), Some(&Value::Bool(false)));
            }
        } else {
            assert!(output.stdout.is_empty(), "{arguments:?}: unexpected stdout");
            assert!(!stderr.is_empty(), "{arguments:?}: missing diagnostic");
        }
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn create_review_work_exposes_a_nonzero_group_cap() {
    let help = workflow_command()
        .args(["workflow", "create-review-work", "--help"])
        .output()
        .unwrap();
    assert!(
        help.status.success(),
        "{}",
        String::from_utf8_lossy(&help.stderr)
    );
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("--max-groups-per-reviewer"));
    assert!(help.contains("[default: 2]"));
    let invalid = workflow_command()
        .args([
            "workflow",
            "create-review-work",
            "--max-groups-per-reviewer",
            "0",
            "--filter-manifest-path",
            "missing",
            "--output-directory",
            "output",
            "--artifact-directory",
            "artifacts",
        ])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(1));
    assert!(invalid.stdout.is_empty());
    assert!(String::from_utf8_lossy(&invalid.stderr).starts_with("invalidInput: "));
}

/// Worker commands retain their file-based handoff at the executable boundary.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn worker_assignment_and_document_run_with_a_bounded_stack() {
    let directory = Builder::new().prefix("workflow-worker-").tempdir().unwrap();
    prepare_test_source(directory.path());
    let scope = directory.path().join("scope.md");
    fs::write(&scope, "Review scope\n").unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let output = workflow_command()
        .args(["workflow", "worker-assignment", "--phase", "fileGroups"])
        .arg("--session-state")
        .arg(directory.path())
        .arg("--scope-path")
        .arg(&scope)
        .arg("--output-directory")
        .arg(directory.path().join("assignment"))
        .arg("--skill-root")
        .arg(skill)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let assignment: Value = serde_json::from_slice(&output.stdout).unwrap();
    let path = assignment
        .get("assignmentPath")
        .and_then(Value::as_str)
        .unwrap();
    let output = workflow_command()
        .args([
            "workflow",
            "worker-document",
            "--assignment-path",
            path,
            "--document-id",
            "scope",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let page: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(page.get("content"), Some(&Value::from("Review scope\n")));
    assert_eq!(page.get("complete"), Some(&Value::Bool(true)));
}

/// Copies installed assets without retaining review script helpers.
fn copy_skill_assets(source: &Path, destination: &Path) {
    #[expect(
        clippy::create_dir,
        reason = "The copied fixture must not reuse existing state"
    )]
    fs::create_dir(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        assert!(!kind.is_symlink());
        if kind.is_dir() {
            if entry.file_name() != "scripts" {
                copy_skill_assets(&entry.path(), &destination.join(entry.file_name()));
            }
        } else {
            fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }
}

/// Restores permissions even when an assertion fails, allowing fixture cleanup.
struct ReadOnlyAssets(PathBuf);

impl ReadOnlyAssets {
    fn new(path: PathBuf) -> Self {
        let guard = Self(path);
        set_asset_permissions(&guard.0, true);
        guard
    }
}

impl Drop for ReadOnlyAssets {
    fn drop(&mut self) {
        set_asset_permissions(&self.0, false);
    }
}

/// Restricts copied assets while leaving the session output directory writable.
fn set_asset_permissions(path: &Path, readonly: bool) {
    let metadata = fs::metadata(path).unwrap();
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    permissions.set_mode(if readonly {
        if metadata.is_dir() { 0o555 } else { 0o444 }
    } else if metadata.is_dir() {
        0o700
    } else {
        0o600
    });
    #[cfg(not(unix))]
    permissions.set_readonly(readonly);
    // Restore directory access before descending, but revoke it only after
    // setting child permissions so the fixture works for unprivileged users.
    if !readonly || !metadata.is_dir() {
        fs::set_permissions(path, permissions.clone()).unwrap();
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            set_asset_permissions(&entry.unwrap().path(), readonly);
        }
        if readonly {
            fs::set_permissions(path, permissions).unwrap();
        }
    }
}

/// Dispatch pages remain executable against read-only, script-free assets.
#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
#[cfg_attr(
    mutants,
    ignore = "Mutated shell or native subprocesses can block without deterministic progress"
)]
fn installed_script_free_worker_dispatch_reads_required_guidance() {
    let directory = Builder::new()
        .prefix("native worker O'Brien ")
        .tempdir()
        .unwrap();
    prepare_test_source(directory.path());
    let skill = directory.path().join("installed skill");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    copy_skill_assets(&source, &skill);
    let _readonly = ReadOnlyAssets::new(skill.clone());
    assert!(!skill.join("scripts").exists());
    let scope = directory.path().join("scope.md");
    fs::write(&scope, "Review scope\n").unwrap();
    let capture = directory.path().join("capture.json");
    fs::write(
        &capture,
        include_bytes!("../../../tests/fixtures/ss-review-query-capture.json"),
    )
    .unwrap();
    let output = workflow_command()
        .args(["workflow", "worker-assignment", "--phase", "fileGroups"])
        .arg("--session-state")
        .arg(directory.path())
        .arg("--scope-path")
        .arg(&scope)
        .arg("--context-path")
        .arg(&capture)
        .arg("--output-directory")
        .arg(directory.path().join("worker output"))
        .arg("--skill-root")
        .arg(&skill)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let assignment: Value = serde_json::from_slice(&output.stdout).unwrap();
    let dispatch = assignment
        .get("dispatchPrompt")
        .and_then(Value::as_str)
        .unwrap();
    let powershell_block = dispatch
        .lines()
        .find_map(|line| line.strip_prefix("PowerShell: "))
        .unwrap();
    assert!(dispatch.lines().any(|line| line.starts_with("Bash: ")
        && line.contains(" workflow worker-document --assignment-path ")));
    let executable = Path::new(env!("CARGO_BIN_EXE_ss-ai"));
    let path = env::join_paths(
        std::iter::once(executable.parent().unwrap().to_path_buf())
            .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();

    for (id, expected) in [
        ("scope", Some("Review scope\n".to_owned())),
        ("prompt", None),
        (
            "workflowData",
            Some(
                format!(
                    "{}\n\n{}",
                    fs::read_to_string(skill.join("workflow-data.md")).unwrap(),
                    fs::read_to_string(skill.join("data-guides/file-groups.md")).unwrap()
                )
                .replace("\r\n", "\n"),
            ),
        ),
        (
            "queryRecipe",
            Some(fs::read_to_string(skill.join("pwsh-calls/query-pr-context.md")).unwrap()),
        ),
    ] {
        let mut content = String::new();
        let mut offset = 0;
        let mut complete = false;
        // Every page advances, and this bound exceeds the copied guidance size.
        for _ in 0..100 {
            let script = powershell_block
                .replace("--all", &format!("--document-id '{id}' --offset {offset}"));
            let mut command = Command::new("pwsh");
            command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
            let output = command.env("PATH", &path).output().unwrap();
            assert!(
                output.status.success(),
                "{id}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let page: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(
                page.get("contentOffset").and_then(Value::as_u64),
                Some(offset)
            );
            content.push_str(page.get("content").and_then(Value::as_str).unwrap());
            if page.get("complete").and_then(Value::as_bool).unwrap() {
                assert_eq!(page.get("nextOffset"), Some(&Value::Null));
                complete = true;
                break;
            }
            let next = page.get("nextOffset").and_then(Value::as_u64).unwrap();
            assert!(next > offset);
            offset = next;
        }
        assert!(complete, "{id} did not complete");
        if let Some(expected) = expected {
            assert_eq!(content, expected, "{id}");
        } else {
            assert!(
                content.contains("Review orchestration, publication, and human decision gates")
            );
            assert!(content.contains("# Stage 1: group the complete inventory"));
        }
    }
}

/// Local finding plans must not require provider authentication or executables.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn plan_creation_runs_without_provider_tools() {
    let directory = Builder::new().prefix("workflow-cli-").tempdir().unwrap();
    let path = directory.path().join("finding plan.json");
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "plan-initialize", "--kind", "updates", "--path"])
        .arg(&path)
        .env("PATH", "")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result.get("status"), Some(&Value::from("Created")));
    let plan: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(plan.get("updates"), Some(&serde_json::json!([])));
}

/// Decision plans use the same validated native authoring boundary.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn decision_plan_creation_and_append_use_native_writer() {
    let directory = Builder::new()
        .prefix("decision-plan-cli-")
        .tempdir()
        .unwrap();
    let path = directory.path().join("decisions.json");
    let item = directory.path().join("decision.json");
    fs::write(&item, r#"{"findingId":"F1","decision":"needs-audit"}"#).unwrap();
    for (command, extra) in [
        ("plan-initialize", None),
        ("plan-append", Some(item.as_path())),
    ] {
        let mut invocation = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
        invocation
            .args(["workflow", command, "--kind", "decisions", "--path"])
            .arg(&path);
        if let Some(item) = extra {
            invocation.arg("--item-path").arg(item);
        }
        let output = invocation.env("PATH", "").output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let plan: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        plan.get("decisions")
            .and_then(|decisions| decisions.get(0))
            .and_then(|decision| decision.get("decision")),
        Some(&Value::from("needs-audit"))
    );
}

/// Publication adapters validate complete snapshots through the workflow command.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn approved_snapshot_request_validates_at_cli_boundary() {
    let directory = Builder::new()
        .prefix("approved-check-cli-")
        .tempdir()
        .unwrap();
    let request = directory.path().join("request.json");
    let approved = serde_json::json!({
        "schemaVersion": 2, "target": null, "reviewedSourceCommit": null,
        "reviewedMergeBaseCommit": null, "reviewedContextHash": null, "findings": []
    });
    fs::write(
        &request,
        serde_json::to_vec(&serde_json::json!({"approved": approved, "context": null})).unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "approved", "check-request", "--request-path"])
        .arg(&request)
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result.get("status"), Some(&Value::from("Valid")));
}

/// Empty plans are valid authoring state but not valid mutation requests.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn empty_mutation_plans_fail_without_changing_the_artifact() {
    let directory = Builder::new()
        .prefix("workflow-cli-mutation-")
        .tempdir()
        .unwrap();
    let artifact = directory.path().join("reviewer.json");
    let finding = directory.path().join("finding.json");
    fs::write(&finding, r#"{"title":"Problem","description":"What fails","reasoning":"Why","consequence":"Impact","recommendedAction":"Fix","anchor":{"kind":"file","path":"src/lib.rs"}}"#).unwrap();
    let initialize = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "initialize-finding", "--output-directory"])
        .arg(directory.path())
        .args(["--reviewer-id", "reviewer", "--focus-area", "correctness"])
        .output()
        .unwrap();
    assert!(
        initialize.status.success(),
        "{}",
        String::from_utf8_lossy(&initialize.stderr)
    );
    let queue = directory.path().join("queue.json");
    fs::write(
        &queue,
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion":7,"kind":"fileGroups","detectionStatus":"complete",
            "assignedGroupIds":["group"],"items":[],"inProgress":null,
            "completedGroupIds":["group"],"assessments":[],
            "failure":null,"batchReceipts":[],"repairWriteupIds":["reviewer-W1"],
            "pendingWriteups":[{
                "writeupId":"reviewer-W1","groupId":"group","assessment":"Fixture",
                "status":"pending","findingId":null,
                "originalAssessmentSha256":"A".repeat(64)
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let add = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "add-finding", "--artifact-path"])
        .arg(&artifact)
        .arg("--finding-path")
        .arg(&finding)
        .args(["--origin", "reviewer", "--queue-path"])
        .arg(&queue)
        .args(["--writeup-id", "reviewer-W1"])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let before = fs::read(&artifact).unwrap();
    for (kind, command) in [
        ("updates", "update-finding"),
        ("removals", "remove-finding"),
    ] {
        let plan = directory.path().join(format!("{kind}.json"));
        let initialized = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .args(["workflow", "plan-initialize", "--kind", kind, "--path"])
            .arg(&plan)
            .output()
            .unwrap();
        assert!(
            initialized.status.success(),
            "{}",
            String::from_utf8_lossy(&initialized.stderr)
        );
        let contents: Value = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
        assert_eq!(contents.get(kind), Some(&serde_json::json!([])));
        let mut invocation = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
        invocation
            .args(["workflow", command, "--artifact-path"])
            .arg(&artifact)
            .arg("--plan-path")
            .arg(&plan);
        if kind == "removals" {
            invocation.args(["--now-utc", "2024-05-06T07:08:09Z"]);
        }
        let output = invocation.output().unwrap();
        assert!(!output.status.success(), "{kind} accepted an empty plan");
        assert!(
            output.stdout.is_empty(),
            "{kind} emitted a successful result"
        );
        assert!(!output.stderr.is_empty(), "{kind} gave no diagnostic");
        assert_eq!(
            fs::read(&artifact).unwrap(),
            before,
            "{kind} changed the artifact"
        );
    }
}
