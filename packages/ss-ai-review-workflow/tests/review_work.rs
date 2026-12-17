//! Exercises review coverage and journal transactions through native APIs.
#![allow(
    clippy::indexing_slicing,
    clippy::assertions_on_result_states,
    reason = "The fixtures use fixed record shapes and assert failures"
)]

use std::cell::Cell;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_workflow::dispatch_ledger::DispatchPool;
use ss_ai_review_workflow::{
    classification_shards, dispatch_ledger, findings, focus_area_expansion, focus_area_generation,
    focus_area_map, focus_area_verify, focus_cache, review_filter, review_test_support,
    review_work, source_checkout, worker_input,
};
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, NativeProcess, ResourceLock, SystemClock, caused_by,
    classification, fail,
};
use tempfile::{Builder, TempDir};

/// Keeps path-scope fixtures aligned with the applicability envelope accepted by review work.
const RUST_ONLY_APPLICABILITY: &str = "eyJjb250ZW50U2hhMjU2IjoiREE5QUE2RkVEOUZEMjgwQzEzNDdCQ0MwMzU1MTExQzg5NjkxODgwNEQ5RTczODYyRDk5NzI3QjI2OTVGRDBENiIsInNjaGVtYVZlcnNpb24iOjEsIm1hcCI6eyJjYXRlZ29yaWVzIjpbeyJ0aXRsZSI6IkFsbCIsImlkIjoiYWxsIn1dLCJzY2hlbWFWZXJzaW9uIjoxLCJjaGFwdGVycyI6W3sic291cmNlcyI6W3sicm9vdCI6Imluc3RydWN0aW9uLXNldC1yYXciLCJzdGFydExpbmUiOjEsImVuZExpbmUiOjEsInBhdGgiOiJydWxlcy5tZCJ9XSwiY2F0ZWdvcnlJZCI6ImFsbCIsImNvbnRlbnQiOnsicm9vdCI6Imluc3RydWN0aW9uLXNldC1yYXciLCJzdGFydExpbmUiOjEsImVuZExpbmUiOjEsInBhdGgiOiJydWxlcy5tZCJ9LCJpZCI6InJ1c3QiLCJhcHBsaWNhYmlsaXR5IjpbeyJkZWNsYXJhdGlvbnMiOlt7InJvb3QiOiJpbnN0cnVjdGlvbi1zZXQtcmF3Iiwic3RhcnRMaW5lIjoxLCJlbmRMaW5lIjoxLCJwYXRoIjoicnVsZXMubWQifV0sImVmZmVjdGl2ZVNjb3BlIjoiUnVzdCBmaWxlcyIsInVuY2VydGFpbnRpZXMiOltdLCJwYXRoU2NvcGUiOnsiaW5jbHVkZSI6WyIqKi8qLnJzIl0sImJhc2UiOiIuIn0sIm9yaWdpbnMiOltdfV19XX19";

/// Excludes process creation while a test requires releasing the only lock handle.
///
/// A Unix child inherits other threads' lock descriptors until exec, even when
/// those descriptors are close-on-exec.
static PROCESS_CREATION_AND_CONTROLLED_LOCK: Mutex<()> = Mutex::new(());

/// Keeps each test's journal and staging files in an OS-managed temporary directory outside the checkout.
struct Workspace(
    PathBuf,
    #[expect(
        dead_code,
        reason = "The temporary directory is retained only for its drop cleanup"
    )]
    TempDir,
);

impl Workspace {
    fn new(name: &str) -> Self {
        let directory = Builder::new()
            .prefix(&format!("ss-ai-review-work-{name}-"))
            .tempdir()
            .unwrap();
        source_checkout::prepare_source(
            &source_checkout::PrepareSourceOptions {
                worktree_root_override: None,
                session_state: directory.path(),
                kind: source_checkout::SourceCheckoutKind::DirectorySnapshot,
                origin_repository_root: None,
                source_root: Some(directory.path()),
                pinned_commit: None,
                head_commit: None,
                diff_capture_path: None,
                reuse_existing: false,
                refresh: false,
            },
            &NativeProcess::new(directory.path()),
            &SystemClock::default(),
        )
        .unwrap();
        Self(directory.path().to_owned(), directory)
    }

    fn put(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        path
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

/// Creates a directory alias without requiring Windows symbolic-link privileges.
#[cfg(any(unix, windows))]
fn link_directory(target: &Path, link: &Path) {
    #[cfg(unix)]
    symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        // Pass both paths through the environment so metacharacters remain data.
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

/// Removes a directory alias without touching the referenced directory.
#[cfg(any(unix, windows))]
fn remove_directory_link(link: &Path) {
    #[cfg(unix)]
    fs::remove_file(link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(link).unwrap();
}

/// Creates deleted and rename-side records without requiring the files to exist.
fn inputs(workspace: &Workspace) -> (PathBuf, PathBuf, Value) {
    let files = json!([
        {"path":workspace.path("old").to_str().unwrap(),"sizeBytes":0,"change":"deleted"},
        {"path":workspace.path("new").to_str().unwrap(),"sizeBytes":17,"change":"new"}
    ]);
    let groups = json!([{"groupId":"group-1","files":files}]);
    (
        workspace.put("inventory.json", &files),
        workspace.put("groups.json", &groups),
        files,
    )
}

#[test]
fn fresh_start_creates_a_missing_queue_parent_directory() {
    let workspace = Workspace::new("fresh-missing-queue-parent");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let output = workspace.path("findings");
    let queue_parent = workspace.path("queue-state");
    let queue = queue_parent.join("queue.json");
    let progress = workspace.path("review-progress/reviewer-1.md");

    let started = review_work::start_review(
        &output,
        "reviewer-1",
        "focus",
        &inventory,
        &groups,
        &queue,
        false,
        Some(&progress),
        &clock,
    )
    .unwrap();

    assert!(output.join("reviewer-1.json").is_file());
    assert!(queue.is_file());
    assert_eq!(
        Path::new(started["progressPath"].as_str().unwrap()),
        progress.as_path()
    );
    assert_eq!(started["progressExists"], false);
}

#[test]
fn invalid_progress_path_fails_before_startup_publication() {
    let workspace = Workspace::new("invalid-progress");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let output = workspace.path("findings");
    let queue = workspace.path("queue-state/queue.json");
    let progress = workspace.path("progress-directory");
    fs::create_dir_all(&progress).unwrap();

    let result = review_work::start_review(
        &output,
        "reviewer-1",
        "focus",
        &inventory,
        &groups,
        &queue,
        false,
        Some(&progress),
        &clock,
    );

    assert!(result.is_err());
    assert!(!output.exists());
    assert!(!queue.exists());
}

#[test]
fn resume_rejects_an_invalid_queue_before_creating_artifact_state() {
    let workspace = Workspace::new("resume-invalid-queue");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let queue = workspace.path("queue.json");
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    let queue_lock = workspace.path("queue.json.lock");
    fs::remove_file(&queue_lock).unwrap();
    let mut queue_record: Value = serde_json::from_slice(&fs::read(&queue).unwrap()).unwrap();
    queue_record["schemaVersion"] = json!(999);
    fs::write(&queue, serde_json::to_vec(&queue_record).unwrap()).unwrap();
    let output = workspace.path("findings");

    let error = review_work::start_review(
        &output,
        "reviewer-1",
        "focus",
        &inventory,
        &groups,
        &queue,
        true,
        None,
        &clock,
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(!queue_lock.exists());
    assert!(!output.exists());
}

#[test]
fn resume_start_does_not_create_a_missing_output_directory() {
    let workspace = Workspace::new("resume-missing-parent");
    let (inventory, groups, _) = inputs(&workspace);
    let missing = workspace.path("mistyped-session");
    let queue = missing.join("queue.json");

    let error = review_work::start_review(
        &missing,
        "reviewer-1",
        "focus",
        &inventory,
        &groups,
        &queue,
        true,
        None,
        &SystemClock::default(),
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("journal is missing"));
    assert!(!missing.exists());
}

#[test]
fn resume_start_can_create_its_first_artifact_directory_for_a_pristine_queue() {
    let workspace = Workspace::new("resume-first-artifact");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let queue = workspace.path("queue-state").join("queue.json");
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    let findings = workspace.path("findings");

    let _started = review_work::start_review(
        &findings,
        "reviewer-1",
        "focus",
        &inventory,
        &groups,
        &queue,
        true,
        None,
        &clock,
    )
    .unwrap();

    assert!(findings.join("reviewer-1.json").is_file());
}

#[test]
fn resume_start_rejects_an_active_journal_before_creating_artifact_state() {
    let workspace = Workspace::new("resume-active-missing-parent");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let queue = workspace.path("queue.json");
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    review_work::next(&queue, &clock).unwrap();
    let missing = workspace.path("mistyped-findings");
    let mut locks_before: Vec<_> = fs::read_dir(&workspace.0)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension() == Some(std::ffi::OsStr::new("lock")))
        .collect();
    locks_before.sort();

    let error = review_work::start_review(
        &missing,
        "reviewer-1",
        "focus",
        &inventory,
        &groups,
        &queue,
        true,
        None,
        &clock,
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("typos"));
    assert!(!missing.exists());
    let mut locks_after: Vec<_> = fs::read_dir(&workspace.0)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension() == Some(std::ffi::OsStr::new("lock")))
        .collect();
    locks_after.sort();
    assert_eq!(locks_after, locks_before);
}

/// Produces a published preparation using the same identity chain as the workflow.
fn published_preparation(workspace: &Workspace, clock: &dyn Clock) -> String {
    let session = &workspace.0;
    fs::create_dir_all(session.join("is/aaaaaaaa")).unwrap();
    fs::write(session.join("is/aaaaaaaa/guide.md"), "# Rule\nKeep it.\n").unwrap();
    let identity = restore_identity(workspace, clock);
    publish_identity(session, &identity, clock);
    identity
}

/// Resolves the immutable focus-area directory committed by the fixture.
fn active_focus(session: &Path, clock: &dyn Clock) -> PathBuf {
    focus_area_generation::active_focus_area_directory(session, clock).unwrap()
}

/// Publishes complete artifacts for the caller's restored preparation.
fn publish_identity(session: &Path, identity: &str, clock: &dyn Clock) {
    let generation = focus_area_generation::begin(session, identity, clock).unwrap();
    let preparation = Path::new(&generation.session_state);
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Initialize,
        clock,
    )
    .unwrap();
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Finalize,
        clock,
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
        clock,
    )
    .unwrap();
    let assembled = focus_area_map::assemble(preparation, &map_path, clock).unwrap();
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
        clock,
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
        clock,
    )
    .unwrap();
    focus_area_generation::publish(session, &generation.generation_id, clock).unwrap();
}

/// Starts a new source and restore epoch without authorizing old artifacts.
fn restore_identity(workspace: &Workspace, clock: &dyn Clock) -> String {
    let session = &workspace.0;
    let _operation = ResourceLock::open(
        &session.join("focus-area-cache-operation"),
        LockMode::Exclusive,
        clock,
    )
    .unwrap();
    focus_area_generation::invalidate_locked(session, clock).unwrap();
    focus_area_generation::invalidate_snapshot_locked(session, clock).unwrap();
    bind_source_snapshot(session, clock);
    let identity = focus_area_generation::bind_restore_locked(
        session,
        &session.join("is/aaaaaaaa"),
        None,
        clock,
    )
    .unwrap();
    focus_area_generation::record_confirmed_miss_locked(session, &identity, clock).unwrap();
    identity
}

/// Publishes the typed snapshot record paired with an already-bound source tree.
fn bind_source_snapshot(session: &Path, clock: &dyn Clock) -> String {
    focus_area_generation::bind_snapshot_locked(
        session,
        "aaaaaaaa",
        "is/aaaaaaaa",
        &[],
        None,
        clock,
        |identity| {
            Ok(serde_json::to_vec(&json!({
                "schemaVersion": 2,
                "snapshotIdentity": identity,
                "revisionId": "aaaaaaaa",
                "sourceRelativeDir": "is/aaaaaaaa",
                "sourceDirectory": fs::canonicalize(session.join("is/aaaaaaaa")).unwrap(),
                "mode": "UserInstructionsOnly",
                "roots": [],
                "externalFileCount": 0,
                "repositoryFileCount": 0
            }))?)
        },
    )
    .unwrap()
}

#[test]
fn bound_work_rejects_stale_unready_changed_and_unbound_artifacts() {
    let workspace = Workspace::new("bound-fencing");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let first = published_preparation(&workspace, &clock);
    let focus = active_focus(&workspace.0, &clock);
    let output = workspace.path("work");
    let make = |identity: &str, focus_path: &Path| {
        review_test_support::create_review_work_with_preparation(
            &inventory,
            &groups,
            focus_path,
            &output,
            None,
            None,
            review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
            Some(&review_filter::PreparationBinding {
                session: &workspace.0,
                identity,
            }),
            &clock,
        )
    };

    let other = workspace.path("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("area.md"), "Legacy guidance").unwrap();
    assert!(make(&first, &other).is_err());
    assert!(!output.exists());
    assert!(
        review_test_support::create_review_work(
            &inventory,
            &groups,
            &other,
            &workspace.path("legacy-work"),
            None,
            None,
            review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
            &clock
        )
        .is_ok()
    );

    let second = restore_identity(&workspace, &clock);
    assert_ne!(first, second);
    assert!(make(&first, &focus).is_err());
    assert!(make(&second, &focus).is_err());
    assert!(!output.exists());

    // A published receipt must not authorize later modified artifact bytes.
    publish_identity(&workspace.0, &second, &clock);
    let current_focus = active_focus(&workspace.0, &clock);
    fs::write(current_focus.join("focus-rules.md"), "changed").unwrap();
    assert!(make(&second, &current_focus).is_err());
    assert!(!output.exists());
}

/// Keeps cache freshness stable and treats unexpected contention as a failure.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::Contention,
            "Unexpected fixture lock contention",
        ))
    }
}

#[test]
fn bound_work_accepts_verified_cache_hits() {
    let workspace = Workspace::new("bound-cache-hit");
    let clock = FixedClock;
    let (inventory, groups, _) = inputs(&workspace);
    let source = workspace.path("is/aaaaaaaa");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    let skill =
        fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"))
            .unwrap();
    let recipe = skill.join("prepare-focus-areas.md");
    let cache_directory = Builder::new()
        .prefix("ss-ai-review-work-cache-")
        .tempdir()
        .unwrap();
    let cache = cache_directory.path();
    let options = focus_cache::CacheOptions {
        session: &workspace.0,
        input_directory: &source,
        skill_root: &skill,
        recipe: &recipe,
        cache_directory: cache,
        generator_profile: "review-test",
        // Match the wrapper default; the fake clock keeps the bucket stable.
        freshness_days: 7,
    };
    let snapshot = {
        let _operation = ResourceLock::open(
            &workspace.path("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(&workspace.0, &clock).unwrap();
        focus_area_generation::invalidate_snapshot_locked(&workspace.0, &clock).unwrap();
        bind_source_snapshot(&workspace.0, &clock)
    };
    let miss = focus_cache::restore(&options, false, &snapshot, &clock).unwrap();
    assert_eq!(miss.status, "Miss");
    let identity = miss.preparation_identity.unwrap();
    publish_identity(&workspace.0, &identity, &clock);
    assert_eq!(
        focus_cache::store(&options, &identity, &clock)
            .unwrap()
            .status,
        "Stored"
    );
    let snapshot = {
        let _operation = ResourceLock::open(
            &workspace.path("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(&workspace.0, &clock).unwrap();
        focus_area_generation::invalidate_snapshot_locked(&workspace.0, &clock).unwrap();
        bind_source_snapshot(&workspace.0, &clock)
    };
    let hit = focus_cache::restore(&options, false, &snapshot, &clock).unwrap();
    assert_eq!(hit.status, "Hit");
    let identity = hit.preparation_identity.unwrap();
    let result = review_test_support::create_review_work_with_preparation(
        &inventory,
        &groups,
        &active_focus(&workspace.0, &clock),
        &workspace.path("work"),
        None,
        Some(&workspace.path("artifacts")),
        review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
        Some(&review_filter::PreparationBinding {
            session: &workspace.0,
            identity: &identity,
        }),
        &clock,
    )
    .unwrap();
    let manifest: Value =
        serde_json::from_slice(&fs::read(result["manifestPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert!(
        Path::new(manifest["reviewers"][0]["focusArea"].as_str().unwrap())
            .to_string_lossy()
            .replace('\\', "/")
            .contains("/review-filter/focus-areas/")
    );
}

/// Builds an assessment for each assigned file.
fn assessments(files: &Value) -> Value {
    Value::Array(
        files.as_array().unwrap().iter().map(|file| {
            json!({"groupId":"group-1","path":file["path"],"disposition":"reviewed","scope":"","reason":""})
        }).collect(),
    )
}

#[test]
fn coverage_requires_exact_paths_and_metadata() {
    let workspace = Workspace::new("coverage");
    let clock = SystemClock::default();
    let (inventory, groups, files) = inputs(&workspace);
    let published = workspace.path("published.json");
    assert!(review_work::set_input_groups(&inventory, &groups, &published, false, &clock).is_ok());
    assert!(review_work::set_input_groups(&inventory, &groups, &published, false, &clock).is_err());
    let omitted = workspace.put("omitted.json", &json!([{"groupId":"g","files":[files[0]]}]));
    assert!(review_work::set_input_groups(&inventory, &omitted, &published, true, &clock).is_err());
    let altered = workspace.put("altered.json", &json!([{"groupId":"g","files":[files[0],{"path":files[1]["path"],"sizeBytes":18,"change":"new"}]}]));
    assert!(review_work::set_input_groups(&inventory, &altered, &published, true, &clock).is_err());
    assert_eq!(fs::read(&published).unwrap(), fs::read(&groups).unwrap());
}

#[test]
fn group_limits_allow_only_oversized_singletons() {
    let workspace = Workspace::new("limits");
    let clock = SystemClock::default();
    let files: Vec<_> = (0..21)
        .map(|index| json!({"path":workspace.path(&format!("f{index}")).to_str().unwrap(),"sizeBytes":1,"change":"modified"}))
        .collect();
    let inventory = workspace.put("inventory.json", &json!(files));
    let groups = workspace.put("groups.json", &json!([{"groupId":"g","files":files}]));
    let output = workspace.path("output.json");
    assert!(review_work::set_input_groups(&inventory, &groups, &output, false, &clock).is_err());
    let large = json!({"path":workspace.path("large").to_str().unwrap(),"sizeBytes":100001,"change":"modified"});
    let small =
        json!({"path":workspace.path("small").to_str().unwrap(),"sizeBytes":1,"change":"modified"});
    workspace.put("inventory.json", &json!([large, small]));
    workspace.put(
        "groups.json",
        &json!([{"groupId":"g","files":[large,small]}]),
    );
    assert!(review_work::set_input_groups(&inventory, &groups, &output, false, &clock).is_err());
    workspace.put(
        "groups.json",
        &json!([{"groupId":"big","files":[large]},{"groupId":"small","files":[small]}]),
    );
    assert!(review_work::set_input_groups(&inventory, &groups, &output, false, &clock).is_ok());
}

/// Builds one-file groups whose inventory order is independent of filesystem order.
fn ordered_groups(workspace: &Workspace, count: usize, extension: &str) -> (PathBuf, PathBuf) {
    let files: Vec<_> = (0..count)
        .map(|index| {
            json!({
                "path": workspace.path(&format!("file-{index:02}.{extension}")),
                "sizeBytes": index,
                "change": "modified"
            })
        })
        .collect();
    let groups: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(index, file)| json!({"groupId": format!("group-{index:02}"), "files": [file]}))
        .collect();
    (
        workspace.put("inventory.json", &json!(files)),
        workspace.put("groups.json", &json!(groups)),
    )
}

#[test]
fn creation_balances_pending_groups_and_preserves_inventory_order() {
    let workspace = Workspace::new("shard-counts");
    let clock = SystemClock::default();
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "Focus").unwrap();

    let (inventory, groups) = ordered_groups(&workspace, 3, "rs");
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work-one"),
        None,
        Some(&workspace.path("artifacts")),
        review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
        &clock,
    )
    .unwrap();
    assert_eq!(work["reviewerCount"], 2);
    let manifest: Value =
        serde_json::from_slice(&fs::read(work["manifestPath"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(
        manifest["reviewers"][0]["assignedGroupIds"],
        json!(["group-00", "group-01"])
    );

    let (inventory, groups) = ordered_groups(&workspace, 10, "rs");
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work-default"),
        None,
        None,
        review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
        &clock,
    )
    .unwrap();
    assert_eq!(work["reviewerCount"], 5);
    assert_eq!(work["dispatchCount"], 5);
    let manifest: Value =
        serde_json::from_slice(&fs::read(work["manifestPath"].as_str().unwrap()).unwrap()).unwrap();
    let reviewers = manifest["reviewers"].as_array().unwrap();
    assert!(
        reviewers
            .iter()
            .all(|reviewer| reviewer["assignedGroupIds"].as_array().unwrap().len() == 2)
    );
    assert_eq!(reviewers[0]["reviewerId"], "focus-001-p01");
    assert_eq!(reviewers[1]["reviewerId"], "focus-001-p02");

    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work-balanced"),
        None,
        None,
        NonZeroUsize::new(3).unwrap(),
        &clock,
    )
    .unwrap();
    let manifest: Value =
        serde_json::from_slice(&fs::read(work["manifestPath"].as_str().unwrap()).unwrap()).unwrap();
    let sizes: Vec<_> = manifest["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|reviewer| reviewer["assignedGroupIds"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [3, 3, 2, 2]);
    let flattened: Vec<_> = manifest["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|reviewer| reviewer["assignedGroupIds"].as_array().unwrap())
        .cloned()
        .collect();
    assert_eq!(
        flattened,
        (0..10)
            .map(|index| json!(format!("group-{index:02}")))
            .collect::<Vec<_>>()
    );

    let (inventory, groups) = ordered_groups(&workspace, 101, "rs");
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work-wide-indices"),
        None,
        None,
        NonZeroUsize::new(1).unwrap(),
        &clock,
    )
    .unwrap();
    let manifest: Value =
        serde_json::from_slice(&fs::read(work["manifestPath"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(manifest["reviewers"][0]["reviewerId"], "focus-001-p001");
    assert_eq!(manifest["reviewers"][100]["reviewerId"], "focus-001-p101");
}

#[test]
fn review_work_rejects_focus_area_filenames_not_sealed_by_the_filter() {
    let workspace = Workspace::new("focus-area-filename-binding");
    let clock = SystemClock::default();
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("alpha.md"), "Alpha").unwrap();
    fs::write(focus.join("beta.md"), "Beta").unwrap();
    let (inventory, groups) = ordered_groups(&workspace, 1, "rs");
    let artifacts = workspace.path("artifacts");
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&artifacts),
        review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
        &clock,
    )
    .unwrap();

    let replacement_focus = workspace.path("replacement-focus");
    fs::create_dir_all(&replacement_focus).unwrap();
    fs::write(replacement_focus.join("renamed-alpha.md"), "Alpha").unwrap();
    fs::write(replacement_focus.join("renamed-beta.md"), "Beta").unwrap();

    let filter_manifest_path = workspace
        .path("work-filter-test")
        .join("review-filter")
        .join("manifest.json");
    let mut filter_manifest: Value =
        serde_json::from_slice(&fs::read(&filter_manifest_path).unwrap()).unwrap();
    filter_manifest["focusAreaDirectory"] = json!(&replacement_focus);
    fs::write(
        &filter_manifest_path,
        serde_json::to_vec(&filter_manifest).unwrap(),
    )
    .unwrap();

    let rejected_output = workspace.path("rejected-work");
    let error = review_work::create_from_filter(
        &filter_manifest_path,
        &artifacts,
        &rejected_output,
        review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("sealed filter matrix"));
    assert!(!rejected_output.exists());

    let manifest_path = Path::new(work["manifestPath"].as_str().unwrap());
    let mut manifest: Value = serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
    manifest["reviewers"][0]["focusArea"] = json!(replacement_focus.join("renamed-alpha.md"));
    fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

    let error = review_work::validate(manifest_path, &artifacts, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        error
            .to_string()
            .contains("dropped or invented focus areas")
    );
}

#[test]
fn pending_writeup_pages_visit_every_entry_with_global_counts() {
    let workspace = Workspace::new("pending-writeup-pages");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 1, "rs");
    let queue = workspace.path("queue.json");
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    let mut journal: Value = serde_json::from_slice(&fs::read(&queue).unwrap()).unwrap();
    journal["detectionStatus"] = json!("complete");
    journal["items"] = json!([]);
    journal["completedGroupIds"] = json!(["group-00"]);
    journal["repairWriteupIds"] = json!(
        (0..37)
            .map(|index| format!("writeup-{index:02}"))
            .collect::<Vec<_>>()
    );
    journal["pendingWriteups"] = Value::Array(
        (0..37)
            .map(|index| {
                json!({
                    "writeupId": format!("writeup-{index:02}"),
                    "groupId": "group-00",
                    "assessment": format!("bounded assessment {index}"),
                    "status": if index == 4 { "materialized" } else { "pending" },
                    "findingId": if index == 4 { json!("finding-04") } else { Value::Null },
                    "originalAssessmentSha256": "A".repeat(64)
                })
            })
            .collect(),
    );
    fs::write(&queue, serde_json::to_vec(&journal).unwrap()).unwrap();

    let mut after = 0;
    let mut visited = Vec::new();
    loop {
        let page = review_work::list_pending_writeups(&queue, after, 9, &clock).unwrap();
        assert_eq!(page["pendingCount"], 36);
        assert_eq!(page["materializedCount"], 1);
        assert!(serde_json::to_vec(&page).unwrap().len() < 16 * 1024);
        visited.extend(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["writeupId"].as_str().unwrap().to_owned()),
        );
        if page["complete"] == true {
            break;
        }
        after = usize::try_from(page["nextAfter"].as_u64().unwrap()).unwrap();
    }

    assert_eq!(
        visited,
        (0..37)
            .map(|index| format!("writeup-{index:02}"))
            .collect::<Vec<_>>()
    );
}

#[test]
fn manifest_writeups_paginate_ready_reviewers_without_mutating_artifacts() {
    let workspace = Workspace::new("manifest-writeup-pages");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 3, "rs");
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "# Focus\n").unwrap();
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&artifacts),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    for reviewer in manifest["reviewers"].as_array().unwrap() {
        let queue_path = Path::new(reviewer["fileGroupQueuePath"].as_str().unwrap());
        let claim = review_work::next(queue_path, &clock).unwrap();
        let group_id = claim["item"]["groupId"].as_str().unwrap();
        for file in claim["item"]["files"].as_array().unwrap() {
            review_work::set_assessment(
                queue_path,
                Path::new(work["inventoryPath"].as_str().unwrap()),
                Path::new(work["fileGroupsPath"].as_str().unwrap()),
                &json!({
                    "groupId": group_id,
                    "path": file["path"],
                    "disposition": "reviewed",
                    "scope": "",
                    "reason": ""
                }),
                &clock,
            )
            .unwrap();
        }
        review_work::complete_group(queue_path, group_id, &clock).unwrap();
        review_work::complete_detection(
            queue_path,
            Path::new(work["inventoryPath"].as_str().unwrap()),
            Path::new(work["fileGroupsPath"].as_str().unwrap()),
            Path::new(reviewer["artifactPath"].as_str().unwrap()),
            &clock,
        )
        .unwrap();
    }
    while !review_work::next(
        Path::new(work["focusAreaQueuePath"].as_str().unwrap()),
        &clock,
    )
    .unwrap()["exhausted"]
        .as_bool()
        .unwrap()
    {}
    let damaged_reviewer = &manifest["reviewers"][0];
    let damaged_queue_path = Path::new(damaged_reviewer["fileGroupQueuePath"].as_str().unwrap());
    let signed_journal = fs::read(damaged_queue_path).unwrap();
    let mut damaged_journal: Value = serde_json::from_slice(&signed_journal).unwrap();
    damaged_journal["assessments"] = json!([]);
    fs::write(
        damaged_queue_path,
        serde_json::to_vec(&damaged_journal).unwrap(),
    )
    .unwrap();
    let error =
        review_work::list_pending_writeups_for_manifest(&manifest_path, None, None, 1, &clock)
            .unwrap_err();
    assert!(error.to_string().contains("detection validation failed"));
    assert!(
        error
            .to_string()
            .contains(damaged_reviewer["reviewerId"].as_str().unwrap())
    );
    fs::write(damaged_queue_path, signed_journal).unwrap();
    let first =
        review_work::list_pending_writeups_for_manifest(&manifest_path, None, None, 1, &clock)
            .unwrap();
    assert_eq!(first["inspectedReviewerCount"], 3);
    assert_eq!(first["items"], json!([]));
    assert_eq!(first["nextCursor"], Value::Null);
    assert_eq!(first["complete"], true);
    assert_eq!(
        findings::read_artifact(
            Path::new(manifest["reviewers"][1]["artifactPath"].as_str().unwrap()),
            &clock
        )
        .unwrap()["schemaVersion"],
        3
    );
}

#[test]
fn used_focus_areas_are_deduplicated_and_paginated_in_manifest_order() {
    let workspace = Workspace::new("used-focus-areas");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 4, "rs");
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("alpha.md"), "Alpha").unwrap();
    fs::write(focus.join("beta.md"), "Beta").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&workspace.path("artifacts")),
        NonZeroUsize::new(2).unwrap(),
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());

    let first = review_work::list_used_focus_areas(
        &manifest_path,
        0,
        NonZeroUsize::MIN,
        4096,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(first["schemaVersion"], 1);
    assert_eq!(first["dispatchedReviewerCount"], 4);
    assert_eq!(first["uniqueFocusAreaCount"], 2);
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["items"][0]["focusAreaId"], "focus-001");
    assert_eq!(first["items"][0]["reviewerCount"], 2);
    assert_eq!(first["nextOffset"], 1);
    let digest = first["manifestSha256"].as_str().unwrap();
    assert_eq!(digest.len(), 64);

    let second = review_work::list_used_focus_areas(
        &manifest_path,
        1,
        NonZeroUsize::MIN,
        4096,
        Some(digest),
        &clock,
    )
    .unwrap();
    assert_eq!(second["items"][0]["focusAreaId"], "focus-002");
    assert_eq!(second["items"][0]["reviewerCount"], 2);
    assert_eq!(second["complete"], true);

    let mut changed = fs::read(&manifest_path).unwrap();
    changed.push(b'\n');
    fs::write(&manifest_path, changed).unwrap();
    let error = review_work::list_used_focus_areas(
        &manifest_path,
        1,
        NonZeroUsize::MIN,
        4096,
        Some(digest),
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );

    let missing = PathBuf::from(first["items"][0]["focusAreaPath"].as_str().unwrap());
    fs::remove_file(missing).unwrap();
    let error = review_work::list_used_focus_areas(
        &manifest_path,
        0,
        NonZeroUsize::MIN,
        4096,
        None,
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn used_focus_areas_reject_conflicting_ids_for_the_same_path() {
    let workspace = Workspace::new("used-focus-area-conflicting-ids");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 2, "rs");
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("alpha.md"), "Alpha").unwrap();
    fs::write(focus.join("beta.md"), "Beta").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&workspace.path("artifacts")),
        NonZeroUsize::new(2).unwrap(),
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let shared_path = manifest["reviewers"][0]["focusArea"].clone();
    manifest["reviewers"][1]["focusArea"] = shared_path;
    let filter_path = PathBuf::from(manifest["filterDecisionsPath"].as_str().unwrap());
    let mut filter: Value = serde_json::from_slice(&fs::read(&filter_path).unwrap()).unwrap();
    filter["focusAreas"][1]["fileName"] = json!("alpha.md");
    fs::write(&filter_path, serde_json::to_vec(&filter).unwrap()).unwrap();
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

    let error = review_work::list_used_focus_areas(
        &manifest_path,
        0,
        NonZeroUsize::new(16).unwrap(),
        4096,
        None,
        &clock,
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        error
            .to_string()
            .contains("Conflicting focusAreaId for duplicate focusAreaPath")
    );
}

#[test]
fn used_focus_area_empty_page_rejects_serialized_output_over_budget() {
    let workspace = Workspace::new("used-focus-areas-empty-page-budget");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 2, "rs");
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("alpha.md"), "Alpha").unwrap();
    fs::write(focus.join("beta.md"), "Beta").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&workspace.path("artifacts")),
        NonZeroUsize::new(1).unwrap(),
        &clock,
    )
    .unwrap();
    let source_manifest = Path::new(work["manifestPath"].as_str().unwrap());
    let mut long_directory = workspace.path("long");
    fs::create_dir_all(&long_directory).unwrap();
    while long_directory.to_string_lossy().len() < 3900 {
        long_directory.push("a".repeat(80));
        fs::create_dir_all(&long_directory).unwrap();
    }
    let manifest_path = long_directory.join("manifest.json");
    fs::copy(source_manifest, &manifest_path).unwrap();

    let error = review_work::list_used_focus_areas(
        &manifest_path,
        2,
        NonZeroUsize::MIN,
        4096,
        None,
        &clock,
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        error
            .to_string()
            .contains("Focus-area page exceeds the configured max-bytes budget")
    );
}

#[test]
#[expect(
    clippy::cognitive_complexity,
    reason = "The replay scenario keeps setup and each transactional assertion in one fixture flow"
)]
fn prepare_next_writeups_reuses_claims_and_rejects_tampered_assignments() {
    let workspace = Workspace::new("prepare-writeups");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 1, "rs");
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "Focus").unwrap();
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&artifacts),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let reviewer = &manifest["reviewers"][0];
    let queue_path = Path::new(reviewer["fileGroupQueuePath"].as_str().unwrap());
    let claim = review_work::next(queue_path, &clock).unwrap();
    let group_id = claim["item"]["groupId"].as_str().unwrap();
    for file in claim["item"]["files"].as_array().unwrap() {
        review_work::set_assessment(
            queue_path,
            Path::new(work["inventoryPath"].as_str().unwrap()),
            Path::new(work["fileGroupsPath"].as_str().unwrap()),
            &json!({
                "groupId": group_id,
                "path": file["path"],
                "disposition": "reviewed",
                "scope": "",
                "reason": ""
            }),
            &clock,
        )
        .unwrap();
    }
    review_work::complete_group(queue_path, group_id, &clock).unwrap();
    let mut journal: Value = serde_json::from_slice(&fs::read(queue_path).unwrap()).unwrap();
    let writeup_ids = (1..=12)
        .map(|index| format!("{}-W{index:03}", reviewer["reviewerId"].as_str().unwrap()))
        .collect::<Vec<_>>();
    journal["repairWriteupIds"] = json!(writeup_ids);
    journal["pendingWriteups"] = Value::Array(
        writeup_ids
            .iter()
            .map(|id| {
                json!({
                    "writeupId": id,
                    "groupId": group_id,
                    "assessment": format!("Durable assessment for {id}"),
                    "status": "pending",
                    "findingId": null,
                    "originalAssessmentSha256": "A".repeat(64)
                })
            })
            .collect(),
    );
    fs::write(queue_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    review_work::complete_detection(
        queue_path,
        Path::new(work["inventoryPath"].as_str().unwrap()),
        Path::new(work["fileGroupsPath"].as_str().unwrap()),
        Path::new(reviewer["artifactPath"].as_str().unwrap()),
        &clock,
    )
    .unwrap();
    while !review_work::next(
        Path::new(work["focusAreaQueuePath"].as_str().unwrap()),
        &clock,
    )
    .unwrap()["exhausted"]
        .as_bool()
        .unwrap()
    {}

    let findings_path = workspace.path("consolidated-findings.json");
    fs::write(
        &findings_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [{
                "schemaVersion": 1,
                "id": "F-1",
                "sourceFindingIds": [],
                "origin": "reviewer",
                "title": "Title",
                "description": "Description",
                "reasoning": "Reasoning",
                "consequence": "Consequence",
                "recommendedAction": "Action",
                "references": [],
                "impactedLocations": [],
                "anchor": {"kind": "file", "path": "src/lib.rs"}
            }],
            "removed": []
        }))
        .unwrap(),
    )
    .unwrap();
    let classification_output = workspace.path("classification-shards");
    fs::create_dir_all(&classification_output).unwrap();
    classification_shards::prepare(
        &workspace.0,
        &findings_path,
        &workspace.path("audit-decisions.json"),
        &manifest_path,
        Path::new(manifest["scopePath"].as_str().unwrap()),
        None,
        &classification_output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap();
    let shard_manifest_path = classification_output.join("pass-001/manifest.json");

    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let auto_approve = worker_input::create_assignment(
        &worker_input::AssignmentOptions {
            phase: "autoApprove",
            session_state: &workspace.0,
            scope_path: Some(Path::new(manifest["scopePath"].as_str().unwrap())),
            output_directory: &workspace.path("auto-approve-attempt"),
            skill_root: &skill,
            executable: &workspace.path("ss-ai"),
            manifest_path: Some(&manifest_path),
            shard_manifest_path: Some(&shard_manifest_path),
            shard_id: Some("shard-001"),
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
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
    let auto_assignment: Value = serde_json::from_slice(
        &fs::read(auto_approve["assignmentPath"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(auto_assignment["schemaVersion"], 4);
    assert_eq!(
        auto_assignment["documents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|document| document["id"].as_str().unwrap())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["prompt", "scope", "workflowData", "rules"])
    );
    let output = workspace.path("writeup-attempts");
    let result = worker_input::prepare_next_writeups(
        &worker_input::PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &output,
            skill_root: &skill,
            executable: &workspace.path("ss-ai"),
            count: NonZeroUsize::new(writeup_ids.len()).unwrap(),
            cursor: None,
            context_path: None,
            max_bytes: 4096,
            expected_commit: None,
            expected_generation: None,
        },
        &clock,
    )
    .unwrap();
    let prepared = usize::try_from(result["preparedCount"].as_u64().unwrap()).unwrap();
    assert!(prepared > 0 && prepared < writeup_ids.len());
    assert_eq!(result["truncatedByBudget"], true);
    assert!(result["claimBatchId"].as_str().is_some());
    assert!(result["receiptSha256"].as_str().is_some());
    let attempt_count = fs::read_dir(&output)
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_dir())
        .count();
    assert_eq!(attempt_count, prepared);
    let repeated = worker_input::prepare_next_writeups(
        &worker_input::PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &output,
            skill_root: &skill,
            executable: &workspace.path("ss-ai"),
            count: NonZeroUsize::new(writeup_ids.len()).unwrap(),
            cursor: None,
            context_path: None,
            max_bytes: 4096,
            expected_commit: None,
            expected_generation: None,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(repeated["items"], result["items"]);
    let ledger = dispatch_ledger::validate(DispatchPool::Writeups, &manifest_path, &clock).unwrap();
    assert_eq!(ledger["occupiedSlots"].as_u64(), Some(prepared as u64));
    assert_eq!(
        fs::read_dir(&output)
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_dir())
            .count(),
        attempt_count
    );
    let claims: Value = serde_json::from_slice(
        &fs::read(manifest_path.with_file_name("writeup-dispatch-claims.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(claims["schemaVersion"], 1);
    assert_eq!(claims["claims"].as_array().unwrap().len(), attempt_count);
    let first = &result["items"][0];
    assert_eq!(first["reviewerId"], reviewer["reviewerId"]);
    assert_eq!(first["writeupId"], writeup_ids[0]);
    let dispatch = first["dispatchPrompt"].as_str().unwrap();
    assert!(dispatch.contains(&writeup_ids[0]));
    assert!(!dispatch.contains("Durable assessment"));
    assert!(dispatch.lines().count() <= 10);
    let assignment_path = Path::new(first["assignmentPath"].as_str().unwrap());
    let mut assignment: Value =
        serde_json::from_slice(&fs::read(assignment_path).unwrap()).unwrap();
    assert_eq!(assignment["schemaVersion"], 4);
    assert_eq!(assignment["phase"], "writeup");
    assert_eq!(assignment["writeupId"], writeup_ids[0]);
    assert_eq!(assignment["queuePath"], reviewer["fileGroupQueuePath"]);
    assert_eq!(
        assignment["documents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|document| document["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["prompt", "scope"]
    );

    assignment["reviewerId"] = json!("tampered-reviewer");
    fs::write(assignment_path, serde_json::to_vec(&assignment).unwrap()).unwrap();
    let error = worker_input::prepare_next_writeups(
        &worker_input::PrepareNextWriteupsOptions {
            manifest_path: &manifest_path,
            session_state: &workspace.0,
            output_directory: &output,
            skill_root: &skill,
            executable: &workspace.path("ss-ai"),
            count: NonZeroUsize::new(writeup_ids.len()).unwrap(),
            cursor: None,
            context_path: None,
            max_bytes: 4096,
            expected_commit: None,
            expected_generation: None,
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    let mut claims = claims;
    claims["schemaVersion"] = json!(2);
    fs::write(
        manifest_path.with_file_name("writeup-dispatch-claims.json"),
        serde_json::to_vec(&claims).unwrap(),
    )
    .unwrap();
    let error = review_work::writeup_status(&manifest_path, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
}

#[test]
fn manifest_writeup_listing_accepts_changed_focus_area_contents() {
    let workspace = Workspace::new("manifest-writeup-focus-snapshot");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 1, "rs");
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "# Focus\n").unwrap();
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&artifacts),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let reviewer = &manifest["reviewers"][0];
    let queue_path = Path::new(reviewer["fileGroupQueuePath"].as_str().unwrap());
    let claim = review_work::next(queue_path, &clock).unwrap();
    let group_id = claim["item"]["groupId"].as_str().unwrap();
    for file in claim["item"]["files"].as_array().unwrap() {
        review_work::set_assessment(
            queue_path,
            Path::new(work["inventoryPath"].as_str().unwrap()),
            Path::new(work["fileGroupsPath"].as_str().unwrap()),
            &json!({
                "groupId": group_id,
                "path": file["path"],
                "disposition": "reviewed",
                "scope": "",
                "reason": ""
            }),
            &clock,
        )
        .unwrap();
    }
    review_work::complete_group(queue_path, group_id, &clock).unwrap();
    review_work::complete_detection(
        queue_path,
        Path::new(work["inventoryPath"].as_str().unwrap()),
        Path::new(work["fileGroupsPath"].as_str().unwrap()),
        Path::new(reviewer["artifactPath"].as_str().unwrap()),
        &clock,
    )
    .unwrap();
    while !review_work::next(
        Path::new(work["focusAreaQueuePath"].as_str().unwrap()),
        &clock,
    )
    .unwrap()["exhausted"]
        .as_bool()
        .unwrap()
    {}
    let focus_path = Path::new(reviewer["focusArea"].as_str().unwrap());
    fs::write(focus_path, "# Focus\nChanged guidelines\n").unwrap();

    let result =
        review_work::list_pending_writeups_for_manifest(&manifest_path, None, None, 1, &clock)
            .unwrap();
    assert_eq!(result["complete"], true);

    fs::remove_file(focus_path).unwrap();
    fs::create_dir_all(focus_path).unwrap();
    let error =
        review_work::list_pending_writeups_for_manifest(&manifest_path, None, None, 1, &clock)
            .unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        error.to_string().contains("detection validation failed"),
        "Unexpected error: {error}"
    );
    assert!(
        error
            .to_string()
            .contains(reviewer["reviewerId"].as_str().unwrap())
    );
}

#[test]
#[expect(
    clippy::cognitive_complexity,
    reason = "This lifecycle fixture verifies queued, completed, and writeup status against one exact workflow transaction"
)]
fn manifest_writeup_cursor_starts_seals_from_the_beginning() {
    let workspace = Workspace::new("manifest-writeup-to-seal");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 2, "rs");
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "# Focus\n").unwrap();
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&artifacts),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let dispatch_path = Path::new(work["focusAreaQueuePath"].as_str().unwrap());
    let dispatch_before = fs::read(dispatch_path).unwrap();
    let detection_status = review_work::detection_status(&manifest_path, &clock).unwrap();
    assert_eq!(detection_status["counts"]["queued"], 2);
    assert_eq!(detection_status["allComplete"], false);
    let writeup_status = review_work::writeup_status(&manifest_path, &clock).unwrap();
    assert_eq!(
        writeup_status["incompleteDetectionReviewerIds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(fs::read(dispatch_path).unwrap(), dispatch_before);

    let mut unknown_dispatch: Value = serde_json::from_slice(&dispatch_before).unwrap();
    unknown_dispatch["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"reviewerId":"unexpected-reviewer"}));
    fs::write(
        dispatch_path,
        serde_json::to_vec(&unknown_dispatch).unwrap(),
    )
    .unwrap();
    let unknown = review_work::detection_status(&manifest_path, &clock).unwrap();
    assert!(
        unknown["queuedReviewerIds"]
            .as_array()
            .unwrap()
            .contains(&json!("unexpected-reviewer"))
    );
    assert_eq!(unknown["allComplete"], false);
    let unknown_writeups = review_work::writeup_status(&manifest_path, &clock).unwrap();
    assert!(
        unknown_writeups["incompleteDetectionReviewerIds"]
            .as_array()
            .unwrap()
            .contains(&json!("unexpected-reviewer"))
    );
    assert_eq!(unknown_writeups["allComplete"], false);
    fs::write(dispatch_path, dispatch_before).unwrap();

    for (index, reviewer) in manifest["reviewers"].as_array().unwrap().iter().enumerate() {
        let queue_path = Path::new(reviewer["fileGroupQueuePath"].as_str().unwrap());
        let claim = review_work::next(queue_path, &clock).unwrap();
        let group_id = claim["item"]["groupId"].as_str().unwrap();
        for file in claim["item"]["files"].as_array().unwrap() {
            review_work::set_assessment(
                queue_path,
                Path::new(work["inventoryPath"].as_str().unwrap()),
                Path::new(work["fileGroupsPath"].as_str().unwrap()),
                &json!({
                    "groupId": group_id,
                    "path": file["path"],
                    "disposition": "reviewed",
                    "scope": "",
                    "reason": ""
                }),
                &clock,
            )
            .unwrap();
        }
        review_work::complete_group(queue_path, group_id, &clock).unwrap();
        if index == 1 {
            let mut journal: Value =
                serde_json::from_slice(&fs::read(queue_path).unwrap()).unwrap();
            journal["repairWriteupIds"] = json!(["focus-001-p02-W001"]);
            journal["pendingWriteups"] = json!([{
                "writeupId": "focus-001-p02-W001",
                "groupId": group_id,
                "assessment": "A pending durable writeup.",
                "status": "pending",
                "findingId": null,
                "originalAssessmentSha256": "A".repeat(64)
            }]);
            fs::write(queue_path, serde_json::to_vec(&journal).unwrap()).unwrap();
        }
        review_work::complete_detection(
            queue_path,
            Path::new(work["inventoryPath"].as_str().unwrap()),
            Path::new(work["fileGroupsPath"].as_str().unwrap()),
            Path::new(reviewer["artifactPath"].as_str().unwrap()),
            &clock,
        )
        .unwrap();
    }
    while !review_work::next(
        Path::new(work["focusAreaQueuePath"].as_str().unwrap()),
        &clock,
    )
    .unwrap()["exhausted"]
        .as_bool()
        .unwrap()
    {}

    let detection_status = review_work::detection_status(&manifest_path, &clock).unwrap();
    assert_eq!(detection_status["counts"]["completed"], 2);
    assert_eq!(detection_status["allComplete"], true);

    for status_name in ["detection", "writeup"] {
        let artifact_path = Path::new(manifest["reviewers"][1]["artifactPath"].as_str().unwrap());
        let held_journal = ResourceLock::open(
            Path::new(
                manifest["reviewers"][1]["fileGroupQueuePath"]
                    .as_str()
                    .unwrap(),
            ),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        let (contended, contended_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let (dispatch_probe, artifact_probe, status) = std::thread::scope(|scope| {
            let manifest_path = &manifest_path;
            let status = scope.spawn(move || {
                let clock = GateClock {
                    index: 0,
                    contended,
                    release: release_rx,
                    waited: Cell::new(false),
                };
                match status_name {
                    "detection" => review_work::detection_status(manifest_path, &clock),
                    "writeup" => review_work::writeup_status(manifest_path, &clock),
                    _ => unreachable!(),
                }
            });
            contended_rx.recv().unwrap();
            let dispatch_probe =
                ResourceLock::open(dispatch_path, LockMode::Exclusive, &NoWaitClock).map(drop);
            let artifact_probe = (status_name == "writeup").then(|| {
                ResourceLock::open(artifact_path, LockMode::Exclusive, &NoWaitClock).is_err()
            });
            drop(held_journal);
            release.send(()).unwrap();
            (dispatch_probe, artifact_probe, status.join())
        });
        assert!(dispatch_probe.is_ok());
        if let Some(artifact_probe) = artifact_probe {
            assert!(artifact_probe);
        }
        assert!(status.unwrap().is_ok());
    }

    let artifact_path = Path::new(manifest["reviewers"][1]["artifactPath"].as_str().unwrap());
    let artifact_bytes = fs::read(artifact_path).unwrap();
    fs::remove_file(artifact_path).unwrap();
    let missing_artifact = review_work::writeup_status(&manifest_path, &clock).unwrap();
    assert!(
        missing_artifact["incompleteDetectionReviewerIds"]
            .as_array()
            .unwrap()
            .contains(&manifest["reviewers"][1]["reviewerId"])
    );
    assert_eq!(missing_artifact["allComplete"], false);

    let mut mismatched: Value = serde_json::from_slice(&artifact_bytes).unwrap();
    mismatched["reviewerId"] = json!("other-reviewer");
    fs::write(artifact_path, serde_json::to_vec(&mismatched).unwrap()).unwrap();
    let mismatched_artifact = review_work::writeup_status(&manifest_path, &clock).unwrap();
    assert!(
        mismatched_artifact["incompleteDetectionReviewerIds"]
            .as_array()
            .unwrap()
            .contains(&manifest["reviewers"][1]["reviewerId"])
    );
    assert_eq!(mismatched_artifact["allComplete"], false);
    fs::write(artifact_path, artifact_bytes).unwrap();

    let strict_queue_path = Path::new(
        manifest["reviewers"][0]["fileGroupQueuePath"]
            .as_str()
            .unwrap(),
    );
    let strict_queue_bytes = fs::read(strict_queue_path).unwrap();
    let mut strict_queue: Value = serde_json::from_slice(&strict_queue_bytes).unwrap();
    strict_queue["assessments"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    fs::write(
        strict_queue_path,
        serde_json::to_vec(&strict_queue).unwrap(),
    )
    .unwrap();
    let strict_status = review_work::writeup_status(&manifest_path, &clock).unwrap();
    assert!(
        strict_status["incompleteDetectionReviewerIds"]
            .as_array()
            .unwrap()
            .contains(&manifest["reviewers"][0]["reviewerId"])
    );
    assert_eq!(strict_status["allComplete"], false);
    fs::write(strict_queue_path, strict_queue_bytes).unwrap();

    let writeup_validation = review_work::validate_phase(
        &manifest_path,
        &artifacts,
        review_work::ValidationPhase::Writeups,
        &clock,
    )
    .unwrap();
    assert_eq!(writeup_validation["isValid"], false);
    assert_eq!(writeup_validation["pendingWriteupCount"], 1);
    assert_eq!(
        writeup_validation["incompleteReviewers"],
        json!(["focus-001-p02"])
    );

    let first =
        review_work::list_pending_writeups_for_manifest(&manifest_path, None, None, 1, &clock)
            .unwrap();
    assert_eq!(first["items"][0]["reviewerId"], "focus-001-p02");
    assert_eq!(first["items"][0]["writeupId"], "focus-001-p02-W001");
    assert_eq!(first["nextCursor"], Value::Null);
    assert_eq!(first["complete"], true);
}

#[test]
fn mixed_exclusion_claimed_shard_is_unstarted_before_any_reviewer_work() {
    let workspace = Workspace::new("mixed-exclusion-status");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 2, "rs");
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "# Focus\n").unwrap();
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&artifacts),
        NonZeroUsize::new(2).unwrap(),
        &clock,
    )
    .unwrap();
    let manifest_path = Path::new(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
    let reviewer = &manifest["reviewers"][0];
    let journal_path = Path::new(reviewer["fileGroupQueuePath"].as_str().unwrap());
    let mut journal: Value = serde_json::from_slice(&fs::read(journal_path).unwrap()).unwrap();
    let excluded = journal["items"].as_array_mut().unwrap().remove(0);
    let excluded_id = excluded["groupId"].as_str().unwrap();
    journal["completedGroupIds"] = json!([excluded_id]);
    journal["assessments"] = excluded["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            json!({
                "groupId":excluded_id,
                "path":file["path"],
                "disposition":"excluded",
                "scope":"Filter exclusion",
                "reason":"Outside focus"
            })
        })
        .collect();
    fs::write(journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    review_work::next(
        Path::new(work["focusAreaQueuePath"].as_str().unwrap()),
        &clock,
    )
    .unwrap();

    let status = review_work::detection_status(manifest_path, &clock).unwrap();
    assert_eq!(
        status["incompleteReviewers"][0]["state"],
        "claimedUnstarted"
    );
}

#[test]
fn unscoped_failure_does_not_terminate_replacement_attempt() {
    let workspace = Workspace::new("unscoped-replacement-failure");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 1, "rs");
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "# Focus\n").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&workspace.path("artifacts")),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = Path::new(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
    let dispatch_path = Path::new(work["focusAreaQueuePath"].as_str().unwrap());
    review_work::next(dispatch_path, &clock).unwrap();
    let mut dispatch: Value = serde_json::from_slice(&fs::read(dispatch_path).unwrap()).unwrap();
    let replacement_name = format!(
        "{}-replacement",
        manifest["reviewers"][0]["reviewerId"].as_str().unwrap()
    );
    dispatch["claimed"][0]["attemptName"] = json!(replacement_name);
    dispatch["claimed"][0]["attemptDirectory"] = json!(workspace.path("replacement"));
    dispatch["claimed"][0]["assignmentPath"] = json!(workspace.path("assignment.json"));
    fs::write(dispatch_path, serde_json::to_vec(&dispatch).unwrap()).unwrap();
    let journal_path = Path::new(
        manifest["reviewers"][0]["fileGroupQueuePath"]
            .as_str()
            .unwrap(),
    );
    review_work::set_failure(journal_path, "unscoped worker stopped", &clock).unwrap();

    let status = review_work::detection_status(manifest_path, &clock).unwrap();

    assert_eq!(status["failedReviewers"], json!([]));
    assert_eq!(status["counts"]["failed"], 0);
    assert_eq!(
        status["incompleteReviewers"][0]["attemptName"],
        replacement_name
    );
}

#[test]
fn reviewer_failure_artifact_requires_attempt_key_presence() {
    let workspace = Workspace::new("failure-artifact-missing-attempt-key");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 1, "rs");
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "# Focus\n").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&workspace.path("artifacts")),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = Path::new(work["manifestPath"].as_str().unwrap());
    let manifest: Value = serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
    review_work::next(
        Path::new(work["focusAreaQueuePath"].as_str().unwrap()),
        &clock,
    )
    .unwrap();
    let journal_path = Path::new(
        manifest["reviewers"][0]["fileGroupQueuePath"]
            .as_str()
            .unwrap(),
    );
    let mut journal: Value = serde_json::from_slice(&fs::read(journal_path).unwrap()).unwrap();
    journal["failure"] = json!("worker stopped");
    fs::write(journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    let failure_name = format!(
        "{}.failure.json",
        journal_path
            .file_stem()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap()
    );
    fs::write(
        journal_path.with_file_name(failure_name),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "reason": "worker stopped"
        }))
        .unwrap(),
    )
    .unwrap();

    let error = review_work::detection_status(manifest_path, &clock).unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("attemptKey"));
}

#[test]
fn manifest_rejects_case_aliases_in_an_empty_unproven_directory() {
    let workspace = Workspace::new("missing-case-aliases");
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 2, "rs");
    let focus = workspace.path("focus.md");
    fs::write(&focus, "Focus").unwrap();
    let targets = workspace.path("empty-dir");
    fs::create_dir_all(&targets).unwrap();
    let reviewer = |id: &str, index: usize, group: &str, queue: &Path| {
        json!({
            "reviewerId": id,
            "focusAreaId": "focus-001",
            "focusArea": focus,
            "shardIndex": index,
            "shardCount": 2,
            "assignedGroupIds": [group],
            "fileGroupQueuePath": queue
        })
    };
    let manifest_path = workspace.put(
        "manifest.json",
        &json!({
            "schemaVersion": 2,
            "inventoryPath": inventory,
            "fileGroupsPath": groups,
            "focusAreaQueuePath": workspace.path("dispatch.json"),
            "reviewers": [
                reviewer("focus-001-p01", 1, "group-00", &targets.join("Result.json")),
                reviewer("focus-001-p02", 2, "group-01", &targets.join("result.json"))
            ]
        }),
    );

    let _error = review_work::validate(&manifest_path, &targets, &clock).unwrap_err();
}

#[test]
fn direct_creation_does_not_infer_exclusions_from_paths() {
    let workspace = Workspace::new("shard-exclusions");
    let clock = SystemClock::default();
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(
        focus.join("area.md"),
        format!("<!-- ss-review applicability {RUST_ONLY_APPLICABILITY} -->\nRules\n"),
    )
    .unwrap();
    let files = json!([
        {"path":workspace.path("wholly.txt"),"sizeBytes":1,"change":"modified"},
        {"path":workspace.path("pending.rs"),"sizeBytes":1,"change":"modified"},
        {"path":workspace.path("mixed.rs"),"sizeBytes":1,"change":"modified"},
        {"path":workspace.path("mixed.txt"),"sizeBytes":1,"change":"modified"},
        {"path":workspace.path("last.rs"),"sizeBytes":1,"change":"modified"}
    ]);
    let inventory = workspace.put("inventory.json", &files);
    let groups = workspace.put(
        "groups.json",
        &json!([
            {"groupId":"wholly","files":[files[0]]},
            {"groupId":"pending","files":[files[1]]},
            {"groupId":"mixed","files":[files[2],files[3]]},
            {"groupId":"last","files":[files[4]]}
        ]),
    );
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        Some(&workspace.0),
        Some(&artifacts),
        NonZeroUsize::new(1).unwrap(),
        &clock,
    )
    .unwrap();
    let manifest: Value =
        serde_json::from_slice(&fs::read(work["manifestPath"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(manifest["reviewers"].as_array().unwrap().len(), 4);
    assert_eq!(
        manifest["reviewers"][0]["assignedGroupIds"],
        json!(["wholly"])
    );
    assert_eq!(
        manifest["reviewers"][1]["assignedGroupIds"],
        json!(["pending"])
    );
    let first: Value = serde_json::from_slice(
        &fs::read(
            manifest["reviewers"][0]["fileGroupQueuePath"]
                .as_str()
                .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(first["completedGroupIds"], json!([]));
    let second: Value = serde_json::from_slice(
        &fs::read(
            manifest["reviewers"][1]["fileGroupQueuePath"]
                .as_str()
                .unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(second["assessments"].as_array().unwrap().is_empty());
    assert_eq!(second["items"][0]["groupId"], "pending");
}

#[test]
fn direct_creation_dispatches_every_group_without_filter_exclusions() {
    let workspace = Workspace::new("all-excluded-shard");
    let clock = SystemClock::default();
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(
        focus.join("area.md"),
        format!("<!-- ss-review applicability {RUST_ONLY_APPLICABILITY} -->\nRules\n"),
    )
    .unwrap();
    let (inventory, groups) = ordered_groups(&workspace, 3, "txt");
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        Some(&workspace.0),
        Some(&artifacts),
        review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
        &clock,
    )
    .unwrap();
    assert_eq!(work["reviewerCount"], 2);
    assert_eq!(work["dispatchCount"], 2);
    assert_eq!(work["excludedReviewerCount"], 0);
    let manifest: Value =
        serde_json::from_slice(&fs::read(work["manifestPath"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(
        manifest["reviewers"][0]["assignedGroupIds"],
        json!(["group-00", "group-01"])
    );
}

#[test]
fn validate_rejects_incomplete_all_excluded_v4_manifest() {
    let (_workspace, manifest_path, artifacts, baseline) =
        create_all_excluded_review("all-excluded-v3-fields");
    for field in [
        "scopePath",
        "overviewPath",
        "includePreExisting",
        "repositoryInstructions",
    ] {
        let mut incomplete = baseline.clone();
        incomplete.as_object_mut().unwrap().remove(field);
        fs::write(&manifest_path, serde_json::to_vec(&incomplete).unwrap()).unwrap();
        assert!(
            review_work::validate(&manifest_path, &artifacts, &SystemClock::default()).is_err(),
            "missing {field}"
        );
        fs::write(&manifest_path, serde_json::to_vec(&baseline).unwrap()).unwrap();
    }
}

#[test]
fn validate_rejects_deleted_sealed_context_for_all_excluded_review() {
    let (_workspace, manifest_path, artifacts, baseline) =
        create_all_excluded_review("all-excluded-deleted-context");
    for field in ["scopePath", "overviewPath"] {
        let path = Path::new(baseline[field].as_str().unwrap());
        let original = fs::read(path).unwrap();
        fs::remove_file(path).unwrap();
        assert!(
            review_work::validate(&manifest_path, &artifacts, &SystemClock::default()).is_err(),
            "deleted {field}"
        );
        fs::write(path, original).unwrap();
    }
}

/// Creates one completed all-excluded review with sealed context snapshots.
fn create_all_excluded_review(name: &str) -> (Workspace, PathBuf, PathBuf, Value) {
    let workspace = Workspace::new(name);
    let clock = SystemClock::default();
    let (inventory, groups) = ordered_groups(&workspace, 1, "rs");
    let focus = workspace.path("focus");
    let scope = workspace.path("scope.md");
    let overview = workspace.path("content-overview.md");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "Focus").unwrap();
    fs::write(
        &scope,
        "Review mode: change\nContent boundary: owner/repo\nSource revision: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nComparison: bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\nPre-existing findings: excluded\nRepository instructions: not authorized\nScope",
    )
    .unwrap();
    fs::write(&overview, "Overview").unwrap();
    let capture = workspace.put(
        "pr-context.json",
        &json!({
            "schemaVersion":4,
            "platform":"gitHub",
            "pullRequestUrl":"https://github.example/owner/repo/pull/7",
            "repositoryUrl":"https://github.example/owner/repo",
            "target":{"platform":"gitHub","pullRequestId":7},
            "pullRequest":{
                "id":7,
                "title":"Review",
                "description":null,
                "reviewedSourceCommit":null,
                "reviewedMergeBaseCommit":null
            },
            "reviewers":[],
            "revisions":[],
            "threads":[]
        }),
    );
    let filter = review_filter::create(
        &review_filter::CreateOptions {
            session_state: &workspace.0,
            scope_path: &scope,
            overview_path: &overview,
            inventory_path: &inventory,
            file_groups_path: &groups,
            focus_area_directory: &focus,
            repository_root: &workspace.0,
            output_directory: &workspace.path("review-filter"),
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: Some(&capture),
        },
        &clock,
    )
    .unwrap();
    let filter_path = Path::new(filter["manifestPath"].as_str().unwrap());
    let filter_manifest: Value = serde_json::from_slice(&fs::read(filter_path).unwrap()).unwrap();
    let bound_scope = Path::new(filter_manifest["scopePath"].as_str().unwrap());
    let group_id = filter_manifest["groups"][0]["groupId"].as_str().unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let assignment = worker_input::create_assignment(
        &worker_input::AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "filter",
            session_state: &workspace.0,
            scope_path: Some(bound_scope),
            output_directory: &workspace.path("filter-attempt"),
            skill_root: &skill,
            executable: &workspace.path("ss-ai"),
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: Some(filter_path),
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
    let decision = workspace.put(
        "excluded-decision.json",
        &json!({
            "schemaVersion": 2,
            "groupId": group_id,
            "inspectedFileContents": true,
            "decisions": [{
                "focusAreaId": "focus-001",
                "relevant": false,
                "reason": "The reviewed group is outside this focus area."
            }]
        }),
    );
    review_filter::record_decision(
        filter_path,
        &decision,
        Some(Path::new(assignment["assignmentPath"].as_str().unwrap())),
        false,
        None,
        &clock,
    )
    .unwrap();
    let queue: Value = serde_json::from_slice(
        &fs::read(Path::new(filter["queuePath"].as_str().unwrap())).unwrap(),
    )
    .unwrap();
    assert!(queue["items"].as_array().unwrap().is_empty());
    assert_eq!(queue["claimed"][0]["groupId"], group_id);
    review_filter::validate(filter_path, true, &clock).unwrap();
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let work = review_work::create_from_filter(
        filter_path,
        &artifacts,
        &workspace.path("work"),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = Path::new(work["manifestPath"].as_str().unwrap());
    let baseline: Value = serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
    assert_eq!(
        baseline["historicalPullRequest"],
        json!({
            "provider":"gitHub",
            "origin":"https://github.example",
            "repository":["owner","repo"],
            "pullRequestId":7
        })
    );
    assert_eq!(baseline["reviewers"][0]["dispatch"], "excluded");
    assert_eq!(
        review_work::validate(manifest_path, &artifacts, &clock).unwrap()["isValid"],
        true
    );
    (workspace, manifest_path.to_owned(), artifacts, baseline)
}

#[test]
fn precreated_subset_journals_survive_resume_and_start_without_a_repository() {
    let workspace = Workspace::new("precreated-subsets");
    let clock = SystemClock::default();
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "Focus").unwrap();
    let (inventory, groups) = ordered_groups(&workspace, 10, "rs");
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&workspace.path("artifacts")),
        review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
        &clock,
    )
    .unwrap();
    assert_eq!(work["reviewerCount"], 5);
    assert_eq!(work["dispatchCount"], 5);
    let inventory = Path::new(work["inventoryPath"].as_str().unwrap());
    let groups = Path::new(work["fileGroupsPath"].as_str().unwrap());
    let manifest: Value =
        serde_json::from_slice(&fs::read(work["manifestPath"].as_str().unwrap()).unwrap()).unwrap();
    let reviewer = &manifest["reviewers"][4];
    let queue_path = Path::new(reviewer["fileGroupQueuePath"].as_str().unwrap());
    let before = fs::read(queue_path).unwrap();
    review_work::initialize_queue(inventory, groups, queue_path, true, &clock).unwrap();
    assert_eq!(fs::read(queue_path).unwrap(), before);
    assert_eq!(
        serde_json::from_slice::<Value>(&before).unwrap()["assignedGroupIds"],
        reviewer["assignedGroupIds"]
    );

    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let started = review_work::start_review(
        &artifacts,
        reviewer["reviewerId"].as_str().unwrap(),
        reviewer["focusArea"].as_str().unwrap(),
        inventory,
        groups,
        queue_path,
        true,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(started["groupCount"], 2);
    let queue: Value = serde_json::from_slice(&fs::read(queue_path).unwrap()).unwrap();
    assert_eq!(queue["assignedGroupIds"], reviewer["assignedGroupIds"]);
    assert!(
        queue["assignedGroupIds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == "group-09")
    );
    assert_eq!(queue["items"].as_array().unwrap().len(), 1);
    fs::remove_file(queue_path).unwrap();
    assert!(review_work::initialize_queue(inventory, groups, queue_path, true, &clock).is_err());
    assert!(
        review_work::start_review(
            &artifacts,
            reviewer["reviewerId"].as_str().unwrap(),
            reviewer["focusArea"].as_str().unwrap(),
            inventory,
            groups,
            queue_path,
            true,
            None,
            &clock,
        )
        .is_err()
    );
    assert!(!queue_path.exists());
}

#[test]
fn validation_rejects_swapped_shard_journals() {
    let workspace = Workspace::new("swapped-shards");
    let clock = SystemClock::default();
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "Focus").unwrap();
    let (inventory, groups) = ordered_groups(&workspace, 2, "rs");
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&workspace.path("artifacts")),
        NonZeroUsize::new(1).unwrap(),
        &clock,
    )
    .unwrap();
    let manifest_path = Path::new(work["manifestPath"].as_str().unwrap());
    let inventory = Path::new(work["inventoryPath"].as_str().unwrap());
    let groups = Path::new(work["fileGroupsPath"].as_str().unwrap());
    let dispatch = Path::new(work["focusAreaQueuePath"].as_str().unwrap());
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let grouped: Value = serde_json::from_slice(&fs::read(groups).unwrap()).unwrap();
    let manifest: Value = serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
    let mut queues = Vec::new();
    for reviewer in manifest["reviewers"].as_array().unwrap() {
        let queue = PathBuf::from(reviewer["fileGroupQueuePath"].as_str().unwrap());
        assert_eq!(
            review_work::next(dispatch, &clock).unwrap()["item"],
            *reviewer
        );
        review_work::initialize_queue(inventory, groups, &queue, true, &clock).unwrap();
        let claim = review_work::next(&queue, &clock).unwrap()["item"].clone();
        let group = grouped
            .as_array()
            .unwrap()
            .iter()
            .find(|group| group["groupId"] == claim["groupId"])
            .unwrap();
        for file in group["files"].as_array().unwrap() {
            review_work::set_assessment(
                &queue,
                inventory,
                groups,
                &json!({
                    "groupId": group["groupId"],
                    "path": file["path"],
                    "disposition": "reviewed",
                    "scope": "",
                    "reason": ""
                }),
                &clock,
            )
            .unwrap();
        }
        review_work::complete_group(&queue, group["groupId"].as_str().unwrap(), &clock).unwrap();
        let artifact = artifacts.join(format!("{}.json", reviewer["reviewerId"].as_str().unwrap()));
        if !artifact.exists() {
            findings::initialize(
                &artifact,
                reviewer["reviewerId"].as_str().unwrap(),
                reviewer["focusArea"].as_str().unwrap(),
                false,
                &clock,
            )
            .unwrap();
        }
        review_work::complete_detection(&queue, inventory, groups, &artifact, &clock).unwrap();
        queues.push(queue);
    }
    assert_eq!(
        review_work::validate(manifest_path, &artifacts, &clock).unwrap()["isValid"],
        true
    );
    let first = fs::read(&queues[0]).unwrap();
    let second = fs::read(&queues[1]).unwrap();
    fs::write(&queues[0], second).unwrap();
    fs::write(&queues[1], first).unwrap();
    let invalid = review_work::validate(manifest_path, &artifacts, &clock).unwrap();
    assert_eq!(invalid["isValid"], false);
}

#[test]
fn manifest_rejects_artifact_and_journal_path_aliases() {
    for hard_link_alias in [false, true] {
        let workspace = Workspace::new(if hard_link_alias {
            "manifest-hard-link-alias"
        } else {
            "manifest-cross-kind-alias"
        });
        let clock = SystemClock::default();
        let focus = workspace.path("focus");
        fs::create_dir_all(&focus).unwrap();
        fs::write(focus.join("area.md"), "Focus").unwrap();
        let (inventory, groups) = ordered_groups(&workspace, 2, "rs");
        let artifacts = workspace.path("artifacts");
        fs::create_dir_all(&artifacts).unwrap();
        let work = review_test_support::create_review_work(
            &inventory,
            &groups,
            &focus,
            &workspace.path("work"),
            None,
            Some(&workspace.path("artifacts")),
            NonZeroUsize::new(1).unwrap(),
            &clock,
        )
        .unwrap();
        let manifest_path = Path::new(work["manifestPath"].as_str().unwrap());
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
        if hard_link_alias {
            let alias = workspace.path("queue-alias.json");
            let queue = Path::new(
                manifest["reviewers"][0]["fileGroupQueuePath"]
                    .as_str()
                    .unwrap(),
            );
            fs::hard_link(queue, &alias).unwrap();
            manifest["reviewers"][1]["fileGroupQueuePath"] = json!(alias.to_str().unwrap());
        } else {
            manifest["reviewers"][0]["artifactPath"] =
                manifest["reviewers"][0]["fileGroupQueuePath"].clone();
        }
        fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let _error = review_work::validate(manifest_path, &artifacts, &clock).unwrap_err();
    }
}

#[test]
fn manifest_rejects_artifact_path_without_dispatch() {
    let workspace = Workspace::new("manifest-artifact-without-dispatch");
    let clock = SystemClock::default();
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "Focus").unwrap();
    let (inventory, groups) = ordered_groups(&workspace, 1, "rs");
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        Some(&workspace.0),
        Some(&artifacts),
        NonZeroUsize::new(1).unwrap(),
        &clock,
    )
    .unwrap();
    let manifest_path = Path::new(work["manifestPath"].as_str().unwrap());
    let mut manifest: Value = serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
    manifest.as_object_mut().unwrap().remove("repositoryRoot");
    manifest["reviewers"][0]
        .as_object_mut()
        .unwrap()
        .remove("dispatch");
    fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

    let _error = review_work::validate(manifest_path, &artifacts, &clock).unwrap_err();
}

#[test]
fn resume_accepts_reformatted_inputs_without_resetting_work() {
    let workspace = Workspace::new("stale");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let queue = workspace.path("queue.json");
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    review_work::next(&queue, &clock).unwrap();
    review_work::set_failure(&queue, "stopped", &clock).unwrap();
    let before: Value = serde_json::from_slice(&fs::read(&queue).unwrap()).unwrap();
    let mut group_text = fs::read_to_string(&groups).unwrap();
    group_text.push('\n');
    fs::write(&groups, group_text).unwrap();
    assert!(review_work::initialize_queue(&inventory, &groups, &queue, true, &clock).is_ok());
    let after: Value = serde_json::from_slice(&fs::read(&queue).unwrap()).unwrap();
    assert_eq!(after["failure"], Value::Null);
    assert_eq!(after["inProgress"], before["inProgress"]);
    assert_eq!(after["items"], before["items"]);
}

#[test]
fn failure_rejects_malformed_and_incompatible_existing_sidecars() {
    for (name, existing) in [
        ("malformed", b"{not-json".as_slice()),
        (
            "incompatible",
            br#"{"schemaVersion":2,"attemptKey":null,"reason":"old failure"}"#.as_slice(),
        ),
    ] {
        let workspace = Workspace::new(name);
        let clock = SystemClock::default();
        let (inventory, groups, _) = inputs(&workspace);
        let queue = workspace.path("queue.json");
        review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
        let journal_before = fs::read(&queue).unwrap();
        let sidecar = workspace.path("queue.failure.json");
        fs::write(&sidecar, existing).unwrap();
        let sidecar_before = fs::read(&sidecar).unwrap();

        let error = review_work::set_failure(&queue, "new failure", &clock).unwrap_err();

        assert!(
            error
                .to_string()
                .to_ascii_lowercase()
                .contains("reviewer failure artifact"),
            "{name}: {error}"
        );
        assert_eq!(fs::read(&sidecar).unwrap(), sidecar_before, "{name}");
        assert_eq!(fs::read(&queue).unwrap(), journal_before, "{name}");
    }
}

#[test]
fn resume_rejects_the_previous_journal_schema_without_rewriting() {
    let workspace = Workspace::new("old-journal");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let queue = workspace.path("queue.json");
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    let mut journal: Value = serde_json::from_slice(&fs::read(&queue).unwrap()).unwrap();
    journal["schemaVersion"] = json!(4);
    let bytes = serde_json::to_vec(&journal).unwrap();
    fs::write(&queue, &bytes).unwrap();
    assert!(review_work::initialize_queue(&inventory, &groups, &queue, true, &clock).is_err());
    assert_eq!(fs::read(&queue).unwrap(), bytes);
}

#[test]
fn malformed_persisted_unicode_cannot_replace_input() {
    let workspace = Workspace::new("malformed-unicode");
    let clock = SystemClock::default();
    let (inventory, _, _) = inputs(&workspace);
    let valid = fs::read_to_string(&inventory).unwrap();
    let output = workspace.put("output.json", &json!({"preserved":true}));
    let before = fs::read(&output).unwrap();
    let byte_index = valid.find("\"deleted\"").unwrap() + 1;
    let prefix = valid.get(..byte_index).unwrap();
    let utf16_index = prefix.encode_utf16().count();
    let utf32_index = prefix.chars().count();
    let mut invalid_utf8 = valid.as_bytes().to_vec();
    invalid_utf8[byte_index] = 0xff;
    let mut invalid_utf16 = vec![0xff, 0xfe];
    for (index, word) in valid.encode_utf16().enumerate() {
        let word = if index == utf16_index { 0xd800 } else { word };
        invalid_utf16.extend_from_slice(&u16::to_le_bytes(word));
    }
    let mut invalid_utf32 = vec![0xff, 0xfe, 0x00, 0x00];
    for (index, character) in valid.chars().enumerate() {
        let word = if index == utf32_index {
            0x110000
        } else {
            u32::from(character)
        };
        invalid_utf32.extend_from_slice(&u32::to_le_bytes(word));
    }
    for bytes in [invalid_utf8, invalid_utf16, invalid_utf32] {
        fs::write(&inventory, bytes).unwrap();
        assert!(review_work::set_input_inventory(&inventory, &output, true, &clock).is_err());
        assert_eq!(fs::read(&output).unwrap(), before);
    }
}

#[test]
fn utf16_inventory_initializes_the_journal() {
    let workspace = Workspace::new("utf16-snapshot");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let text = fs::read_to_string(&inventory).unwrap();
    let mut encoded = vec![0xff, 0xfe];
    for word in text.encode_utf16() {
        encoded.extend_from_slice(&word.to_le_bytes());
    }
    fs::write(&inventory, encoded).unwrap();
    review_work::initialize_queue(
        &inventory,
        &groups,
        &workspace.path("queue.json"),
        false,
        &clock,
    )
    .unwrap();
}

#[test]
fn batch_retry_failure_and_resume_preserve_claims() {
    let workspace = Workspace::new("batch");
    let clock = SystemClock::default();
    let (inventory, groups, files) = inputs(&workspace);
    let queue = workspace.path("queue.json");
    let artifact = workspace.path("artifact.json");
    findings::initialize(&artifact, "focus-001", "/focus", false, &clock).unwrap();
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    let claim = review_work::next(&queue, &clock).unwrap();
    assert_eq!(claim["item"]["groupId"], "group-1");
    assert_eq!(
        review_work::next(&queue, &clock).unwrap()["item"],
        claim["item"]
    );
    let batch = json!({"schemaVersion":3,"groupId":"group-1","assessments":assessments(&files),"findingIds":[],"pendingFindings":[]});
    let mut partial = batch.clone();
    partial["assessments"].as_array_mut().unwrap().pop();
    assert!(
        review_work::complete_batch(&queue, &inventory, &groups, &artifact, &partial, &clock)
            .is_err()
    );
    review_work::set_failure(&queue, "worker stopped", &clock).unwrap();
    assert!(review_work::next(&queue, &clock).is_err());
    assert!(
        review_work::complete_batch(&queue, &inventory, &groups, &artifact, &batch, &clock)
            .is_err()
    );
    review_work::initialize_queue(&inventory, &groups, &queue, true, &clock).unwrap();
    assert_eq!(
        review_work::next(&queue, &clock).unwrap()["item"],
        claim["item"]
    );
    assert_eq!(
        review_work::complete_batch(&queue, &inventory, &groups, &artifact, &batch, &clock)
            .unwrap()["alreadyComplete"],
        false
    );
    let before = fs::read(&queue).unwrap();
    assert_eq!(
        review_work::complete_batch(&queue, &inventory, &groups, &artifact, &batch, &clock)
            .unwrap()["alreadyComplete"],
        true
    );
    assert_eq!(fs::read(&queue).unwrap(), before);
    let mut conflict = batch;
    conflict["assessments"][0]["reason"] = json!("changed");
    assert!(
        review_work::complete_batch(&queue, &inventory, &groups, &artifact, &conflict, &clock)
            .is_err()
    );
    assert_eq!(fs::read(&queue).unwrap(), before);
    assert_eq!(
        review_work::next(&queue, &clock).unwrap()["exhausted"],
        true
    );
}

#[test]
fn delayed_failure_from_a_superseded_attempt_does_not_block_replacement() {
    let workspace = Workspace::new("stale-review-failure");
    let clock = SystemClock::default();
    let (inventory, groups, files) = inputs(&workspace);
    let queue = workspace.path("queue.json");
    let claims_queue = workspace.put(
        "focus-queue.json",
        &json!({
            "schemaVersion":2,
            "kind":"focusAreas",
            "items":[],
            "claimed":[{
                "reviewerId":"reviewer-1",
                "attemptName":"attempt-a",
                "attemptDirectory":workspace.path("attempt-a"),
                "assignmentPath":workspace.path("attempt-a/assignment.json"),
                "claimedAtUtc":"2026-01-01T00:00:00Z"
            }]
        }),
    );
    let artifact = workspace.path("artifact.json");
    findings::initialize(&artifact, "focus-001", "/focus", false, &clock).unwrap();
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    let claim = review_work::next(&queue, &clock).unwrap();

    fs::write(
        &claims_queue,
        serde_json::to_vec(&json!({
            "schemaVersion":2,
            "kind":"focusAreas",
            "items":[],
            "claimed":[{
                "reviewerId":"reviewer-1",
                "attemptName":"attempt-b",
                "attemptDirectory":workspace.path("attempt-b"),
                "assignmentPath":workspace.path("attempt-b/assignment.json"),
                "claimedAtUtc":"2026-01-01T00:00:01Z"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let stale = review_work::set_failure_for_attempt(
        &queue,
        &claims_queue,
        "reviewer-1",
        "attempt-a",
        "attempt-a stopped late",
        &clock,
    )
    .unwrap();
    assert_eq!(stale["status"], "RecordedStale");

    let journal: Value = serde_json::from_slice(&fs::read(&queue).unwrap()).unwrap();
    assert_eq!(journal["failure"], Value::Null);
    assert_eq!(
        review_work::next(&queue, &clock).unwrap()["item"],
        claim["item"]
    );
    let batch = json!({
        "schemaVersion":3,
        "groupId":"group-1",
        "assessments":assessments(&files),
        "findingIds":[],
        "pendingFindings":[]
    });
    _ = review_work::complete_batch(&queue, &inventory, &groups, &artifact, &batch, &clock)
        .unwrap();
    let journal: Value = serde_json::from_slice(&fs::read(&queue).unwrap()).unwrap();
    assert_eq!(journal["completedGroupIds"], json!(["group-1"]));
    assert_eq!(
        review_work::next(&queue, &clock).unwrap()["exhausted"],
        true
    );
}

#[test]
fn batched_start_signs_off_detection_even_when_writeups_remain() {
    for pending in [false, true] {
        let workspace = Workspace::new(if pending {
            "start-writeups"
        } else {
            "start-sealed"
        });
        let clock = SystemClock::default();
        let (inventory, groups, files) = inputs(&workspace);
        let output = workspace.path("artifacts");
        fs::create_dir_all(&output).unwrap();
        let queue = workspace.path("queue.json");
        let started = review_work::start_review(
            &output,
            "focus-001",
            "/focus",
            &inventory,
            &groups,
            &queue,
            false,
            None,
            &clock,
        )
        .unwrap();
        assert_eq!(started["detectionStatus"], "open");
        assert_eq!(started["item"]["groupId"], "group-1");
        let artifact = output.join("focus-001.json");
        let resumed_claim = review_work::start_review(
            &output,
            "focus-001",
            "/focus",
            &inventory,
            &groups,
            &queue,
            true,
            None,
            &clock,
        )
        .unwrap();
        assert_eq!(resumed_claim["item"], started["item"]);
        assert_eq!(resumed_claim["resumedExisting"], true);
        let mut batch = json!({
            "schemaVersion":3,
            "groupId":"group-1",
            "assessments":assessments(&files),
            "findingIds":[],
            "pendingFindings":[]
        });
        if pending {
            batch["pendingFindings"] = json!([{"assessment":"A finding needs a durable writeup"}]);
        }
        let completed = review_work::complete_batch_with_options(
            &queue, &inventory, &groups, &artifact, &batch, true, true, &clock,
        )
        .unwrap();
        assert_eq!(completed["next"]["exhausted"], true);
        assert_eq!(completed["detectionCompleted"], true);
        let before = fs::read(&artifact).unwrap();
        let resumed_exhausted = review_work::start_review(
            &output,
            "focus-001",
            "/focus",
            &inventory,
            &groups,
            &queue,
            true,
            None,
            &clock,
        )
        .unwrap();
        assert_eq!(resumed_exhausted["exhausted"], true);
        assert_eq!(
            resumed_exhausted["pendingWriteupCount"],
            usize::from(pending)
        );
        assert_eq!(resumed_exhausted["detectionStatus"], "complete");
        assert_eq!(fs::read(&artifact).unwrap(), before);
    }
}

#[test]
fn resume_clears_worker_failure_from_a_sealed_review() {
    let workspace = Workspace::new("sealed-failure-resume");
    let clock = SystemClock::default();
    let (inventory, groups, files) = inputs(&workspace);
    let output = workspace.path("artifacts");
    fs::create_dir_all(&output).unwrap();
    let queue = workspace.path("queue.json");
    review_work::start_review(
        &output,
        "focus-001",
        "/focus",
        &inventory,
        &groups,
        &queue,
        false,
        None,
        &clock,
    )
    .unwrap();
    let artifact = output.join("focus-001.json");
    let batch = json!({
        "schemaVersion":3,
        "groupId":"group-1",
        "assessments":assessments(&files),
        "findingIds":[],
        "pendingFindings":[]
    });
    review_work::complete_batch_with_options(
        &queue, &inventory, &groups, &artifact, &batch, true, true, &clock,
    )
    .unwrap();
    let sealed_artifact = fs::read(&artifact).unwrap();
    review_work::set_failure(&queue, "worker stopped after sealing", &clock).unwrap();

    let resumed = review_work::start_review(
        &output,
        "focus-001",
        "/focus",
        &inventory,
        &groups,
        &queue,
        true,
        None,
        &clock,
    )
    .unwrap();

    assert_eq!(resumed["detectionStatus"], "open");
    assert_eq!(resumed["exhausted"], true);
    let journal: Value = serde_json::from_slice(&fs::read(&queue).unwrap()).unwrap();
    assert_eq!(journal["failure"], Value::Null);
    assert_eq!(
        findings::read_artifact(&artifact, &clock).unwrap()["schemaVersion"],
        3
    );
    assert_eq!(fs::read(&artifact).unwrap(), sealed_artifact);
    assert_eq!(
        review_work::complete_detection(&queue, &inventory, &groups, &artifact, &clock).unwrap()["detectionStatus"],
        "complete"
    );
    assert_eq!(
        findings::validate_artifacts(&artifact, &["focus-001".to_owned()], &clock).unwrap()["isValid"],
        true
    );
}

#[test]
fn resume_rejects_missing_journal_when_artifact_has_persisted_work() {
    for state in ["sealed", "prior-writeups"] {
        let workspace = Workspace::new(state);
        let clock = SystemClock::default();
        let (inventory, groups, files) = inputs(&workspace);
        let output = workspace.path("artifacts");
        fs::create_dir_all(&output).unwrap();
        let queue = workspace.path("queue.json");
        review_work::start_review(
            &output,
            "focus-001",
            "/focus",
            &inventory,
            &groups,
            &queue,
            false,
            None,
            &clock,
        )
        .unwrap();
        let artifact = output.join("focus-001.json");
        let mut batch = json!({
            "schemaVersion":3,
            "groupId":"group-1",
            "assessments":assessments(&files),
            "findingIds":[],
            "pendingFindings":[]
        });
        if state == "prior-writeups" {
            batch["pendingFindings"] = json!([{"assessment":"A durable writeup"}]);
        }
        review_work::complete_batch_with_options(
            &queue, &inventory, &groups, &artifact, &batch, true, true, &clock,
        )
        .unwrap();
        if state == "prior-writeups" {
            let finding = workspace.path("finding.json");
            fs::write(
                &finding,
                serde_json::to_vec(&json!({
                    "title":"Problem",
                    "description":"Description",
                    "reasoning":"Evidence",
                    "consequence":"Impact",
                    "recommendedAction":"Fix",
                    "anchor":{"kind":"file","path":"old"}
                }))
                .unwrap(),
            )
            .unwrap();
            findings::add_writeup(
                &artifact,
                &queue,
                "focus-001-W1",
                &finding,
                None,
                "reviewer",
                &[],
                &clock,
            )
            .unwrap();
        }
        let before = fs::read(&artifact).unwrap();
        fs::remove_file(&queue).unwrap();
        let _error = review_work::start_review(
            &output,
            "focus-001",
            "/focus",
            &inventory,
            &groups,
            &queue,
            true,
            None,
            &clock,
        )
        .unwrap_err();

        assert_eq!(fs::read(&artifact).unwrap(), before);
        assert!(!queue.exists());
    }
}

#[test]
fn resume_rejects_a_missing_journal_even_for_a_pristine_open_artifact() {
    let workspace = Workspace::new("start-missing-journal-pristine");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let output = workspace.path("artifacts");
    fs::create_dir_all(&output).unwrap();
    let artifact = output.join("focus-001.json");
    findings::initialize(&artifact, "focus-001", "/focus", false, &clock).unwrap();
    let queue = workspace.path("queue.json");
    let _error = review_work::start_review(
        &output,
        "focus-001",
        "/focus",
        &inventory,
        &groups,
        &queue,
        true,
        None,
        &clock,
    )
    .unwrap_err();

    assert!(!queue.exists());
}

#[test]
fn individual_assessments_remain_compatible_with_group_completion() {
    let workspace = Workspace::new("individual");
    let clock = SystemClock::default();
    let (inventory, groups, files) = inputs(&workspace);
    let queue = workspace.path("queue.json");
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    review_work::next(&queue, &clock).unwrap();
    let records = assessments(&files);
    review_work::set_assessment(&queue, &inventory, &groups, &records[0], &clock).unwrap();
    assert!(review_work::complete_group(&queue, "group-1", &clock).is_err());
    review_work::set_assessment(&queue, &inventory, &groups, &records[1], &clock).unwrap();
    assert_eq!(
        review_work::complete_group(&queue, "group-1", &clock).unwrap()["alreadyComplete"],
        false
    );
    assert_eq!(
        review_work::complete_group(&queue, "group-1", &clock).unwrap()["alreadyComplete"],
        true
    );
}

#[test]
fn file_drafts_reject_duplicate_properties_and_accept_relative_paths() {
    let workspace = Workspace::new("file-drafts");
    let clock = SystemClock::default();
    let (inventory, groups, files) = inputs(&workspace);
    let queue = workspace.path("queue.json");
    let artifact = workspace.path("artifact.json");
    findings::initialize(&artifact, "focus-001", "/focus", false, &clock).unwrap();
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    review_work::next(&queue, &clock).unwrap();
    let records = assessments(&files);
    let assessment_path = workspace.path("assessment.json");
    let batch_path = workspace.path("batch.json");
    let assessment = serde_json::to_string(&records[0]).unwrap();
    let batch = json!({"schemaVersion":3,"groupId":"group-1","assessments":[records[1]],"findingIds":[],"pendingFindings":[]});
    let batch = serde_json::to_string(&batch).unwrap();
    let before = fs::read(&queue).unwrap();
    for duplicate in ["groupId", "GroupId"] {
        let invalid = assessment.replacen(
            "\"groupId\":",
            &format!("\"{duplicate}\":\"group-1\",\"groupId\":"),
            1,
        );
        fs::write(&assessment_path, invalid).unwrap();
        assert!(
            review_work::set_assessment_from_file(
                &queue,
                &inventory,
                &groups,
                &assessment_path,
                &clock
            )
            .is_err()
        );
        let invalid = batch.replacen(
            "\"disposition\":",
            &format!(
                "\"{}\":\"reviewed\",\"disposition\":",
                if duplicate == "groupId" {
                    "disposition"
                } else {
                    "Disposition"
                }
            ),
            1,
        );
        fs::write(&batch_path, invalid).unwrap();
        assert!(
            review_work::complete_batch_from_file(
                &queue,
                &inventory,
                &groups,
                &artifact,
                &batch_path,
                &clock
            )
            .is_err()
        );
        assert_eq!(fs::read(&queue).unwrap(), before);
    }

    fs::write(&assessment_path, format!("\u{feff}{assessment}")).unwrap();
    fs::write(&batch_path, format!("\u{feff}{batch}")).unwrap();
    let cwd = env::current_dir().unwrap();
    if let Some(relative_root) = relative_path(&cwd, &workspace.0) {
        let relative = |name: &str| relative_root.join(name);
        let result = review_work::set_assessment_from_file(
            &relative("queue.json"),
            &relative("inventory.json"),
            &relative("groups.json"),
            &relative("assessment.json"),
            &clock,
        )
        .unwrap();
        assert_eq!(
            result,
            json!({"status":"Recorded","path":records[0]["path"],"disposition":"reviewed"})
        );
        let result = review_work::complete_batch_from_file(
            &relative("queue.json"),
            &relative("inventory.json"),
            &relative("groups.json"),
            &relative("artifact.json"),
            &relative("batch.json"),
            &clock,
        )
        .unwrap();
        assert_eq!(result["alreadyComplete"], false);
    } else {
        // When the OS temporary directory is on a different drive than the checkout,
        // run relative-path assertions from a child whose working directory is the fixture.
        let _guard = PROCESS_CREATION_AND_CONTROLLED_LOCK.lock().unwrap();
        let status = Command::new(env::current_exe().unwrap())
            .args([
                "file_drafts_relative_paths_helper",
                "--exact",
                "--nocapture",
            ])
            .current_dir(&workspace.0)
            .env(
                "SS_AI_RELATIVE_DRAFT_EXPECTED_PATH",
                records[0]["path"].as_str().unwrap(),
            )
            .status()
            .unwrap();
        assert!(status.success());
    }
}

/// Computes a relative path from `base` to `target` when both share a root prefix.
fn relative_path(base: &Path, target: &Path) -> Option<PathBuf> {
    use std::path::Component;

    let base: Vec<_> = base.components().collect();
    let target: Vec<_> = target.components().collect();
    let common = base
        .iter()
        .zip(&target)
        .take_while(|(left, right)| left == right)
        .count();
    if common == 0 {
        return None;
    }
    let mut relative = PathBuf::new();
    for component in &base[common..] {
        if matches!(component, Component::Normal(_)) {
            relative.push(Component::ParentDir);
        }
    }
    for component in &target[common..] {
        relative.push(component.as_os_str());
    }
    Some(relative)
}

#[test]
fn file_drafts_relative_paths_helper() {
    let Some(expected_path) = env::var_os("SS_AI_RELATIVE_DRAFT_EXPECTED_PATH") else {
        return;
    };
    let clock = SystemClock::default();
    let result = review_work::set_assessment_from_file(
        Path::new("queue.json"),
        Path::new("inventory.json"),
        Path::new("groups.json"),
        Path::new("assessment.json"),
        &clock,
    )
    .unwrap();
    assert_eq!(
        result,
        json!({"status":"Recorded","path":expected_path.to_str().unwrap(),"disposition":"reviewed"})
    );
    let result = review_work::complete_batch_from_file(
        Path::new("queue.json"),
        Path::new("inventory.json"),
        Path::new("groups.json"),
        Path::new("artifact.json"),
        Path::new("batch.json"),
        &clock,
    )
    .unwrap();
    assert_eq!(result["alreadyComplete"], false);
}

#[test]
fn manifest_gate_rejects_missing_or_incomplete_coverage() {
    let workspace = Workspace::new("manifest");
    let clock = SystemClock::default();
    let (inventory, groups, files) = inputs(&workspace);
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    fs::write(focus.join("area.md"), "Focus").unwrap();
    let work = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        None,
        Some(&workspace.path("artifacts")),
        review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
        &clock,
    )
    .unwrap();
    let manifest = Path::new(work["manifestPath"].as_str().unwrap());
    let inventory = Path::new(work["inventoryPath"].as_str().unwrap());
    let groups = Path::new(work["fileGroupsPath"].as_str().unwrap());
    let dispatch = Path::new(work["focusAreaQueuePath"].as_str().unwrap());
    let artifacts = workspace.path("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let assignment = review_work::next(dispatch, &clock).unwrap()["item"].clone();
    let queue = Path::new(assignment["fileGroupQueuePath"].as_str().unwrap());
    let artifact = artifacts.join("focus-001.json");
    if !artifact.exists() {
        findings::initialize(
            &artifact,
            "focus-001",
            assignment["focusArea"].as_str().unwrap(),
            false,
            &clock,
        )
        .unwrap();
    }
    assert_eq!(
        review_work::validate(manifest, &artifacts, &clock).unwrap()["isValid"],
        false
    );
    review_work::initialize_queue(inventory, groups, queue, true, &clock).unwrap();
    review_work::next(queue, &clock).unwrap();
    let batch = json!({"schemaVersion":3,"groupId":"group-1","assessments":assessments(&files),"findingIds":[],"pendingFindings":[]});
    review_work::complete_batch(queue, inventory, groups, &artifact, &batch, &clock).unwrap();
    review_work::complete_detection(queue, inventory, groups, &artifact, &clock).unwrap();
    let complete = review_work::validate(manifest, &artifacts, &clock).unwrap();
    assert_eq!(complete["isValid"], true, "{complete}");
    fs::remove_file(queue).unwrap();
    assert_eq!(
        review_work::validate(manifest, &artifacts, &clock).unwrap()["isValid"],
        false
    );
}

#[test]
fn direct_creation_does_not_treat_scope_metadata_as_path_exclusions() {
    let workspace = Workspace::new("scope");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let focus = workspace.path("focus");
    fs::create_dir_all(&focus).unwrap();
    // This metadata is produced by PowerShell for a complete Rust-only scope.
    let metadata = "eyJjb250ZW50U2hhMjU2IjoiREE5QUE2RkVEOUZEMjgwQzEzNDdCQ0MwMzU1MTExQzg5NjkxODgwNEQ5RTczODYyRDk5NzI3QjI2OTVGRDBENiIsInNjaGVtYVZlcnNpb24iOjEsIm1hcCI6eyJjYXRlZ29yaWVzIjpbeyJ0aXRsZSI6IkFsbCIsImlkIjoiYWxsIn1dLCJzY2hlbWFWZXJzaW9uIjoxLCJjaGFwdGVycyI6W3sic291cmNlcyI6W3sicm9vdCI6Imluc3RydWN0aW9uLXNldC1yYXciLCJzdGFydExpbmUiOjEsImVuZExpbmUiOjEsInBhdGgiOiJydWxlcy5tZCJ9XSwiY2F0ZWdvcnlJZCI6ImFsbCIsImNvbnRlbnQiOnsicm9vdCI6Imluc3RydWN0aW9uLXNldC1yYXciLCJzdGFydExpbmUiOjEsImVuZExpbmUiOjEsInBhdGgiOiJydWxlcy5tZCJ9LCJpZCI6InJ1c3QiLCJhcHBsaWNhYmlsaXR5IjpbeyJkZWNsYXJhdGlvbnMiOlt7InJvb3QiOiJpbnN0cnVjdGlvbi1zZXQtcmF3Iiwic3RhcnRMaW5lIjoxLCJlbmRMaW5lIjoxLCJwYXRoIjoicnVsZXMubWQifV0sImVmZmVjdGl2ZVNjb3BlIjoiUnVzdCBmaWxlcyIsInVuY2VydGFpbnRpZXMiOltdLCJwYXRoU2NvcGUiOnsiaW5jbHVkZSI6WyIqKi8qLnJzIl0sImJhc2UiOiIuIn0sIm9yaWdpbnMiOltdfV19XX19";
    let area = focus.join("area.md");
    fs::write(
        &area,
        format!("<!-- ss-review applicability {metadata} -->\nRules\n"),
    )
    .unwrap();
    let artifact_directory = workspace.path("artifacts");
    let result = review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &workspace.path("work"),
        Some(&workspace.0),
        Some(&artifact_directory),
        review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
        &clock,
    )
    .unwrap();
    assert_eq!(result["excludedReviewerCount"], 0);
    assert_eq!(result["dispatchCount"], 1);
    let copied: Value =
        serde_json::from_slice(&fs::read(result["filterDecisionsPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(copied["groups"][0]["decisions"][0]["relevant"], true);
    fs::write(
        &area,
        format!("<!-- ss-review applicability {metadata} -->\nChanged\n"),
    )
    .unwrap();
    assert!(fs::metadata(result["manifestPath"].as_str().unwrap()).is_ok());
}

#[test]
fn receipt_checks_active_and_removed_findings() {
    let workspace = Workspace::new("history");
    let clock = SystemClock::default();
    let (inventory, groups, files) = inputs(&workspace);
    let queue = workspace.path("queue.json");
    let artifact = workspace.path("artifact.json");
    let finding = |id| json!({"schemaVersion":1,"id":id,"sourceFindingIds":[id],"origin":"reviewer","title":"Finding","description":"Problem","reasoning":"Reason","consequence":"Impact","recommendedAction":"Fix","anchor":{"kind":"file","path":"src/lib.rs"}});
    workspace.put("artifact.json", &json!({"schemaVersion":3,"kind":"reviewer","reviewerId":"focus-001","focusArea":"/focus","findings":[finding("active")],"removed":[{"finding":finding("removed"),"reason":"withdrawn","removedUtc":"2026-01-01T00:00:00Z"}],"writeupReceipts":[]}));
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    review_work::next(&queue, &clock).unwrap();
    let mut batch = json!({"schemaVersion":3,"groupId":"group-1","assessments":assessments(&files),"findingIds":["active","missing"],"pendingFindings":[]});
    assert!(
        review_work::complete_batch(&queue, &inventory, &groups, &artifact, &batch, &clock)
            .is_err()
    );
    batch["findingIds"] = json!(["removed", "active"]);
    assert!(
        review_work::complete_batch(&queue, &inventory, &groups, &artifact, &batch, &clock).is_ok()
    );
}

/// Reports contention and completion through one ordered worker channel.
#[derive(Debug)]
enum GateEvent {
    Waiting(usize),
    Complete(usize, Result<(), String>),
}

/// Synchronizes a blocked lock attempt without reading a clock or sleeping.
struct GateClock {
    index: usize,
    contended: Sender<GateEvent>,
    release: Receiver<()>,
    waited: Cell<bool>,
}

/// Fails immediately when a probe unexpectedly needs to wait for a lock.
struct NoWaitClock;

impl Clock for NoWaitClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::Contention,
            "Lock probe contended as expected",
        ))
    }
}

impl Clock for GateClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        if self.waited.replace(true) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Contention,
                "Unexpected repeated lock contention",
            ));
        }
        self.contended.send(GateEvent::Waiting(self.index)).unwrap();
        self.release.recv().unwrap();
        Ok(())
    }
}

/// Reports contention or premature acquisition through the same ordered channel.
struct EventGateClock {
    events: Sender<&'static str>,
    release: Receiver<()>,
    waits: Cell<u8>,
}

impl Clock for EventGateClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        let waits = self.waits.get();
        // Each participant may be blocked once at each controlled checkpoint.
        if waits >= 2 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Contention,
                "Unexpected repeated lock contention",
            ));
        }
        self.waits.set(waits.saturating_add(1));
        self.events.send("contended").unwrap();
        self.release.recv().map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Retry permission was not received",
                error,
            )
        })?;
        Ok(())
    }
}

/// Pauses publication with its artifact directory absent, then resumes the reader.
fn work_waits_for_focus_publication(bound: bool, alias: bool) {
    let _process_exclusion = PROCESS_CREATION_AND_CONTROLLED_LOCK
        .lock()
        .expect("Another test panicked while excluding process creation");
    let workspace = Workspace::new(match (bound, alias) {
        (false, false) => "legacy-publication-gap",
        (true, false) => "bound-publication-gap",
        (false, true) => "legacy-publication-alias",
        (true, true) => "bound-publication-alias",
    });
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let identity = if bound {
        let identity = published_preparation(&workspace, &clock);
        Some(identity)
    } else {
        let focus = workspace.path("focus-areas");
        fs::create_dir_all(&focus).unwrap();
        fs::write(focus.join("focus-rules.md"), "Focus guidance").unwrap();
        None
    };
    let focus = if bound {
        active_focus(&workspace.0, &clock)
    } else {
        workspace.path("focus-areas")
    };
    let original = fs::read_to_string(focus.join("focus-rules.md")).unwrap();
    let input = if alias {
        let link = workspace.path("focus-alias");
        link_directory(&focus, &link);
        link
    } else {
        focus.clone()
    };
    let operation = ResourceLock::open(
        &workspace.path("focus-area-cache-operation"),
        LockMode::Shared,
        &clock,
    )
    .unwrap();
    let artifact_lock_path = if bound {
        workspace.path("focus-areas")
    } else {
        focus.clone()
    };
    let artifacts = ResourceLock::open(&artifact_lock_path, LockMode::Exclusive, &clock).unwrap();
    let backup = workspace.path("focus-backup");
    if !bound {
        fs::rename(&focus, &backup).unwrap();
    }
    let (events_tx, events_rx) = mpsc::channel();
    let (retry_tx, retry_rx) = mpsc::channel();
    let session = workspace.0.clone();
    let output = workspace.path("work");
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let clock = EventGateClock {
                events: events_tx.clone(),
                release: retry_rx,
                waits: Cell::new(0),
            };
            let result = if let Some(identity) = identity.as_deref() {
                review_test_support::create_review_work_with_preparation(
                    &inventory,
                    &groups,
                    &input,
                    &output,
                    None,
                    None,
                    review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
                    Some(&review_filter::PreparationBinding {
                        session: &session,
                        identity,
                    }),
                    &clock,
                )
            } else {
                review_test_support::create_review_work(
                    &inventory,
                    &groups,
                    &input,
                    &output,
                    None,
                    None,
                    review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
                    &clock,
                )
            };
            events_tx.send("finished").unwrap();
            result
        });
        // The reader must reach the artifact lock rather than inspect the
        // temporarily absent directory during the publication transaction.
        assert_eq!(events_rx.recv().unwrap(), "contended");
        if !bound {
            fs::rename(&backup, &focus).unwrap();
        }
        drop(artifacts);
        drop(operation);
        retry_tx.send(()).unwrap();
        let result = worker.join().unwrap().unwrap();
        let manifest: Value =
            serde_json::from_slice(&fs::read(result["manifestPath"].as_str().unwrap()).unwrap())
                .unwrap();
        let snapshot = Path::new(manifest["reviewers"][0]["focusArea"].as_str().unwrap());
        assert_eq!(fs::read_to_string(snapshot).unwrap(), original);
    });
}

#[test]
fn work_waits_for_focus_publication_before_resolving_directory() {
    work_waits_for_focus_publication(false, false);
    work_waits_for_focus_publication(true, false);
}

#[cfg(any(unix, windows))]
#[test]
fn work_waits_for_focus_publication_through_directory_alias() {
    work_waits_for_focus_publication(false, true);
    work_waits_for_focus_publication(true, true);
}

#[cfg(any(unix, windows))]
#[test]
fn work_rejects_retargeted_and_cyclic_focus_aliases() {
    let _process_exclusion = PROCESS_CREATION_AND_CONTROLLED_LOCK
        .lock()
        .expect("Another test panicked while excluding process creation");
    let workspace = Workspace::new("focus-alias-changes");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let focus = workspace.path("focus-areas");
    let other = workspace.path("other");
    fs::create_dir_all(&focus).unwrap();
    fs::create_dir_all(&other).unwrap();
    fs::write(focus.join("area.md"), "Original").unwrap();
    fs::write(other.join("area.md"), "Replacement").unwrap();
    let alias = workspace.path("focus-alias");
    link_directory(&focus, &alias);
    let held = FileTransaction::open(&focus, &clock).unwrap();
    let (events_tx, events_rx) = mpsc::channel();
    let (retry_tx, retry_rx) = mpsc::channel();
    let output = workspace.path("work");
    std::thread::scope(|scope| {
        let worker = scope.spawn({
            let alias = &alias;
            let output = &output;
            let inventory = &inventory;
            let groups = &groups;
            move || {
                let clock = EventGateClock {
                    events: events_tx,
                    release: retry_rx,
                    waits: Cell::new(0),
                };
                review_test_support::create_review_work(
                    inventory,
                    groups,
                    alias,
                    output,
                    None,
                    None,
                    review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
                    &clock,
                )
            }
        });
        assert_eq!(events_rx.recv().unwrap(), "contended");
        remove_directory_link(&alias);
        link_directory(&other, &alias);
        drop(held);
        retry_tx.send(()).unwrap();
        assert!(worker.join().unwrap().is_err());
    });
    assert!(!output.exists());

    remove_directory_link(&alias);
    link_directory(&alias, &alias);
}

#[test]
fn bound_work_holds_operation_lock_and_snapshots_before_replacement() {
    let _process_exclusion = PROCESS_CREATION_AND_CONTROLLED_LOCK
        .lock()
        .expect("Another test panicked while excluding process creation");
    let workspace = Workspace::new("bound-overlap");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let identity = published_preparation(&workspace, &clock);
    let scope_path = workspace.path("scope.md");
    fs::write(&scope_path, "Review scope").unwrap();
    fs::write(workspace.path("references.md"), "References").unwrap();
    fs::write(workspace.path("content-overview.md"), "Overview").unwrap();
    let skill =
        fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"))
            .unwrap();
    let focus = active_focus(&workspace.0, &clock);
    let original = fs::read_to_string(focus.join("focus-rules.md")).unwrap();
    // The artifact lock pauses initialization after it owns the operation lock;
    // the finding lock pauses it again after it has snapshotted focus documents.
    let held_artifacts =
        ResourceLock::open(&workspace.path("focus-areas"), LockMode::Exclusive, &clock).unwrap();
    let findings = workspace.path("artifacts");
    fs::create_dir_all(&findings).unwrap();
    let held_finding = FileTransaction::open(&findings.join("focus-001.json"), &clock).unwrap();
    let (worker_events_tx, worker_events_rx) = mpsc::channel();
    let (worker_retry_tx, worker_retry_rx) = mpsc::channel();
    let (writer_events_tx, writer_events_rx) = mpsc::channel();
    let (writer_retry_tx, writer_retry_rx) = mpsc::channel();
    let (writer_resume_tx, writer_resume_rx) = mpsc::channel();
    let session = workspace.0.clone();
    let output = workspace.path("work");
    let assignment_output = workspace.path("attempt");
    std::thread::scope(move |scope| {
        let worker = scope.spawn({
            let session = session.clone();
            let focus = focus.clone();
            move || {
                let clock = EventGateClock {
                    events: worker_events_tx.clone(),
                    release: worker_retry_rx,
                    waits: Cell::new(0),
                };
                let result = review_test_support::create_review_work_with_preparation(
                    &inventory,
                    &groups,
                    &focus,
                    &output,
                    Some(&session),
                    Some(&findings),
                    review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER,
                    Some(&review_filter::PreparationBinding {
                        session: &session,
                        identity: &identity,
                    }),
                    &clock,
                );
                worker_events_tx.send("finished").unwrap();
                result
            }
        });
        assert_eq!(worker_events_rx.recv().unwrap(), "contended");
        let writer = scope.spawn({
            let session = session.clone();
            let focus = focus.clone();
            move || -> Result<(), AppError> {
                let clock = EventGateClock {
                    events: writer_events_tx.clone(),
                    release: writer_retry_rx,
                    waits: Cell::new(0),
                };
                let _operation = ResourceLock::open(
                    &session.join("focus-area-cache-operation"),
                    LockMode::Exclusive,
                    &clock,
                )?;
                writer_events_tx.send("acquired").unwrap();
                writer_resume_rx.recv().map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::Io,
                        "Writer permission was not received",
                        error,
                    )
                })?;
                let _artifacts = FileTransaction::open(&focus, &clock)?;
                focus_area_generation::invalidate_locked(&session, &clock)?;
                fs::write(focus.join("focus-rules.md"), "replacement")?;
                Ok(())
            }
        });
        assert_eq!(writer_events_rx.recv().unwrap(), "contended");
        drop(held_artifacts);
        worker_retry_tx.send(()).unwrap();
        assert_eq!(worker_events_rx.recv().unwrap(), "contended");
        writer_retry_tx.send(()).unwrap();
        assert_eq!(writer_events_rx.recv().unwrap(), "acquired");
        drop(held_finding);
        worker_retry_tx.send(()).unwrap();
        let result = worker.join().unwrap().unwrap();
        writer_resume_tx.send(()).unwrap();
        writer.join().unwrap().unwrap();

        let manifest: Value =
            serde_json::from_slice(&fs::read(result["manifestPath"].as_str().unwrap()).unwrap())
                .unwrap();
        let snapshot = Path::new(manifest["reviewers"][0]["focusArea"].as_str().unwrap());
        assert_eq!(fs::read_to_string(snapshot).unwrap(), original);
        assert_eq!(
            fs::read_to_string(focus.join("focus-rules.md")).unwrap(),
            "replacement"
        );
        let bound_scope = Path::new(manifest["scopePath"].as_str().unwrap());
        fs::copy(
            manifest["overviewPath"].as_str().unwrap(),
            session.join("content-overview.md"),
        )
        .unwrap();
        let executable = session.join("ss-ai");
        let assignment = worker_input::create_assignment(
            &worker_input::AssignmentOptions {
                shard_manifest_path: None,
                shard_id: None,
                phase: "review",
                session_state: &session,
                scope_path: Some(bound_scope),
                output_directory: &assignment_output,
                skill_root: &skill,
                executable: &executable,
                manifest_path: Some(Path::new(result["manifestPath"].as_str().unwrap())),
                reviewer_id: Some("focus-001"),
                writeup_id: None,

                filter_manifest_path: None,

                group_id: None,
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,

                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &SystemClock::default(),
        )
        .unwrap();
        let page = worker_input::read_document(
            Path::new(assignment["assignmentPath"].as_str().unwrap()),
            "focusArea",
            0,
            &SystemClock::default(),
        )
        .unwrap();
        assert_eq!(page["content"], original);
        assert_eq!(page["complete"], true);
        restore_identity(&workspace, &SystemClock::default());
        let preparation_assignment = worker_input::create_assignment(
            &worker_input::AssignmentOptions {
                shard_manifest_path: None,
                shard_id: None,
                phase: "focusAreas",
                session_state: &session,
                scope_path: Some(&scope_path),
                output_directory: &session.join("preparation-attempt"),
                skill_root: &skill,
                executable: &executable,
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,

                filter_manifest_path: None,

                group_id: None,
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,

                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &SystemClock::default(),
        )
        .unwrap();
        assert!(preparation_assignment["assignmentPath"].is_string());
    });
}

#[test]
#[cfg_attr(miri, ignore = "requires subprocesses and file locks")]
fn concurrent_group_claims_preserve_exact_order_and_empty_queue() {
    let workspace = Workspace::new("group-claims");
    let clock = SystemClock::default();
    let queue = workspace.path("queue.json");
    let decisions = [
        workspace.path("decision-001.json"),
        workspace.path("decision-002.json"),
        workspace.path("decision-003.json"),
    ];
    fs::write(
        &queue,
        serde_json::to_vec(&json!({
            "schemaVersion":2,
            "kind":"filterGroups",
            "items": [
                {"groupId":"group-001","fileCount":1,"decisionPath":decisions[0]},
                {"groupId":"group-002","fileCount":1,"decisionPath":decisions[1]},
                {"groupId":"group-003","fileCount":1,"decisionPath":decisions[2]}
            ],
            "claimed":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let held = FileTransaction::open(&queue, &clock).unwrap();
    let (contended, waits) = mpsc::channel();
    std::thread::scope(|scope| {
        let mut retries = Vec::new();
        let mut workers = Vec::new();
        for index in 0..4 {
            let (retry, release) = mpsc::channel();
            retries.push(retry);
            let contended = contended.clone();
            let queue = queue.clone();
            let completed = contended.clone();
            workers.push(scope.spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    review_work::next(
                        &queue,
                        &GateClock {
                            index,
                            contended,
                            release,
                            waited: Cell::new(false),
                        },
                    )
                }));
                let completion = match &result {
                    Ok(Ok(_)) => Ok(()),
                    Ok(Err(error)) => Err(error.to_string()),
                    Err(_) => Err("Worker panicked".into()),
                };
                completed
                    .send(GateEvent::Complete(index, completion))
                    .expect("The coordinator receives worker completion");
                match result {
                    Ok(result) => result,
                    Err(payload) => std::panic::resume_unwind(payload),
                }
            }));
        }
        let mut waiting = Vec::new();
        while waiting.len() < 4 {
            match waits.recv().unwrap() {
                GateEvent::Waiting(index) => waiting.push(index),
                GateEvent::Complete(index, result) => {
                    panic!("Worker {index} completed before contention: {result:?}")
                }
            }
        }
        waiting.sort_unstable();
        assert_eq!(waiting, [0, 1, 2, 3]);
        drop(held);
        let mut pages = Vec::new();
        for (index, (retry, worker)) in retries.into_iter().zip(workers).enumerate() {
            retry.send(()).unwrap();
            match waits.recv().unwrap() {
                GateEvent::Complete(completed, result) if completed == index => result.unwrap(),
                event => panic!("Unexpected completion order: {event:?}"),
            }
            pages.push(worker.join().unwrap().unwrap());
        }
        let ids = pages[..3]
            .iter()
            .map(|page| page["item"]["groupId"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["group-001", "group-002", "group-003"]);
        assert_eq!(pages[3]["exhausted"], true);
    });
    let persisted: Value = serde_json::from_slice(&fs::read(queue).unwrap()).unwrap();
    assert_eq!(persisted["items"], json!([]));
    assert_eq!(
        persisted["claimed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|claim| claim["groupId"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["group-001", "group-002", "group-003"]
    );
}

#[test]
fn claim_waits_for_an_existing_transaction() {
    let _process_exclusion = PROCESS_CREATION_AND_CONTROLLED_LOCK
        .lock()
        .expect("Another test panicked while excluding process creation");
    let workspace = Workspace::new("contention");
    let clock = SystemClock::default();
    let (inventory, groups, _) = inputs(&workspace);
    let queue = workspace.path("queue.json");
    review_work::initialize_queue(&inventory, &groups, &queue, false, &clock).unwrap();
    let held = FileTransaction::open(&queue, &clock).unwrap();
    let (contended_tx, contended_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    // Own the endpoints inside the scope so failures disconnect the worker before
    // scope cleanup joins it. One retry permission must not leave a second wait blocked.
    std::thread::scope(move |scope| {
        let worker = scope.spawn(move || {
            let clock = GateClock {
                index: 0,
                contended: contended_tx,
                release: release_rx,
                waited: Cell::new(false),
            };
            review_work::next(&queue, &clock).unwrap()
        });
        contended_rx.recv().unwrap();
        drop(held);
        release_tx.send(()).unwrap();
        drop(release_tx);
        assert_eq!(worker.join().unwrap()["item"]["groupId"], "group-1");
    });
}
