//! Exercises cache identity, publication, corruption, and diagnostics.
#![allow(
    clippy::assertions_on_result_states,
    reason = "Some tests only need to verify that an operation is rejected"
)]
#![allow(
    clippy::indexing_slicing,
    reason = "The tests construct the record shapes they index"
)]
#![allow(
    clippy::create_dir,
    reason = "Reusing an existing fixture directory must fail"
)]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::{self, FileTimes};
use std::io::Write;
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use ohno::AppError;
use same_file::Handle;
use serde_json::json;
use ss_ai_review_workflow::focus_area_consumer::load_verified_user_focus_areas;
use ss_ai_review_workflow::focus_area_expansion::{self, Operation};
use ss_ai_review_workflow::focus_area_generation;
use ss_ai_review_workflow::focus_area_map::{self, MapOperation};
use ss_ai_review_workflow::focus_area_verify::{
    InspectMode, InspectOptions, VerificationOperation, VerificationOptions, inspect,
    update_verification,
};
use ss_ai_review_workflow::focus_cache::{
    CacheOptions, CacheResult, check_artifacts, generator_build_fingerprint,
    restore as restore_with_snapshot, store as store_with_identity, validate_artifacts,
};
use ss_ai_review_workflow::instruction_sources::{
    InstructionSourceOptions, RepositoryInstructionSources, snapshot_instruction_sources,
};
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_runtime::{Clock, LockMode, NativeProcess, ResourceLock, classification};
use tempfile::{Builder, TempDir};

/// Prevents a fork from inheriting another test's lock before close-on-exec.
static FIXTURE_LOCK: RwLock<()> = RwLock::new(());

/// Keeps fixture state isolated from checkout activity.
struct Fixture {
    _directory: TempDir,
    root: PathBuf,
    session: PathBuf,
    source: PathBuf,
    input: PathBuf,
    skill: PathBuf,
    recipe: PathBuf,
    cache: PathBuf,
    _shared: Option<RwLockReadGuard<'static, ()>>,
    _exclusive: Option<RwLockWriteGuard<'static, ()>>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let shared = FIXTURE_LOCK
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::with_lock(name, Some(shared), None)
    }

    fn new_exclusive(name: &str) -> Self {
        let exclusive = FIXTURE_LOCK
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::with_lock(name, None, Some(exclusive))
    }

    fn with_lock(
        name: &str,
        shared: Option<RwLockReadGuard<'static, ()>>,
        exclusive: Option<RwLockWriteGuard<'static, ()>>,
    ) -> Self {
        // Keep frequently replaced records away from checkout watchers and indexers.
        let directory = Builder::new()
            .prefix(&format!("ss-ai-focus-cache-{name}-"))
            .tempdir()
            .unwrap();
        let root = directory.path().to_owned();
        copy_directory(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"),
            &root.join("skill"),
        );
        fs::create_dir_all(root.join("input/external/test")).unwrap();
        fs::write(root.join("input/external/test/rules.md"), "rules").unwrap();
        fs::create_dir_all(root.join("session/instruction-set-raw")).unwrap();
        fs::create_dir_all(root.join("session/is")).unwrap();
        copy_directory(&root.join("input"), &root.join("session/is/aaaaaaaa"));
        fs::create_dir_all(root.join("session/focus-areas")).unwrap();
        fs::write(root.join("session/instruction-set-raw/raw.md"), "raw").unwrap();
        fs::write(
            root.join("session/focus-area-expansion-status.json"),
            r#"{"schemaVersion":2,"state":"Complete","references":[]}"#,
        )
        .unwrap();
        fs::write(
            root.join("session/instruction-set-categories.md"),
            "categories",
        )
        .unwrap();
        fs::write(root.join("session/focus-areas/all.md"), "all guidance").unwrap();
        let session = root.join("session");
        prepare_source(
            &PrepareSourceOptions {
                worktree_root_override: None,
                session_state: &session,
                kind: SourceCheckoutKind::DirectorySnapshot,
                origin_repository_root: None,
                source_root: Some(&session),
                pinned_commit: None,
                head_commit: None,
                diff_capture_path: None,
                reuse_existing: false,
                refresh: false,
            },
            &NativeProcess::new(&session),
            &TestClock(1_800_000_000),
        )
        .unwrap();
        Self {
            _directory: directory,
            source: session.join("is/aaaaaaaa"),
            session: session.clone(),
            input: root.join("input"),
            skill: root.join("skill"),
            recipe: root.join("skill/prepare-focus-areas.md"),
            cache: root.join("cache"),
            root,
            _shared: shared,
            _exclusive: exclusive,
        }
    }

    fn options(&self) -> CacheOptions<'_> {
        CacheOptions {
            session: &self.session,
            input_directory: &self.source,
            skill_root: &self.skill,
            recipe: &self.recipe,
            cache_directory: &self.cache,
            generator_profile: "test-model",
            freshness_days: 7,
        }
    }
}

/// Copies the installed skill so tests can alter generation inputs independently.
fn copy_directory(source: &Path, destination: &Path) {
    fs::create_dir(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_directory(&entry.path(), &destination.join(entry.file_name()));
        } else {
            fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }
}

/// Materializes test input with the same external namespace shape as the snapshot producer.
fn copy_instruction_source(input: &Path, source: &Path) {
    copy_directory(input, source);
}

/// Counts regular files in a fixture source without depending on operating-system metadata.
fn count_files(root: &Path) -> usize {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return 0,
        Err(error) => panic!("Cannot inspect fixture source: {error}"),
    };
    let mut count = 0_usize;
    for entry in entries {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            count = count.saturating_add(count_files(&entry.path()));
        } else {
            count = count.saturating_add(1);
        }
    }
    count
}

/// Resolves the immutable publication directory selected by session readiness.
fn publication_directory(session: &Path, clock: &dyn Clock) -> PathBuf {
    focus_area_generation::active_focus_area_directory(session, clock)
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Resolves one generation-local assembly directory.
fn assembly_directory(preparation: &Path) -> PathBuf {
    let current: serde_json::Value =
        serde_json::from_slice(&fs::read(preparation.join("assembly-current.json")).unwrap())
            .unwrap();
    preparation.join(current["assemblyRelativeDir"].as_str().unwrap())
}

/// Captures directory identity recursively so interrupted revisions remain detectable.
fn directory_identities(root: &Path) -> BTreeMap<PathBuf, Handle> {
    fn visit(root: &Path, directory: &Path, identities: &mut BTreeMap<PathBuf, Handle>) {
        identities.insert(
            directory.strip_prefix(root).unwrap().to_owned(),
            Handle::from_path(directory).unwrap(),
        );
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                visit(root, &entry.path(), identities);
            }
        }
    }

    let root = fs::canonicalize(root).unwrap();
    let mut identities = BTreeMap::new();
    visit(&root, &root, &mut identities);
    identities
}

/// Proves recovery preserves the identity of every pre-existing directory.
fn assert_directory_identities_preserved(root: &Path, before: &BTreeMap<PathBuf, Handle>) {
    let root = fs::canonicalize(root).unwrap();
    for (relative, identity) in before {
        let path = root.join(relative);
        assert!(
            path.is_dir(),
            "directory was removed or renamed: {}",
            path.display()
        );
        assert_eq!(
            &Handle::from_path(&path).unwrap(),
            identity,
            "directory identity changed: {}",
            path.display()
        );
    }
}

/// Changes directory modification time without relying on wall-clock delays.
fn set_modified(path: &Path, modified: SystemTime) {
    #[cfg(unix)]
    let file = fs::File::open(path).unwrap();
    #[cfg(windows)]
    let file = {
        // Directories require the Windows backup-semantics flag so the operation
        // can open one without enumerating or modifying its children.
        fs::OpenOptions::new()
            .write(true)
            .custom_flags(0x0200_0000)
            .open(path)
            .unwrap()
    };
    file.set_times(FileTimes::new().set_modified(modified))
        .unwrap();
}

#[cfg(windows)]
fn open_directory_handle(path: &Path, watcher: bool) -> fs::File {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .access_mode(GENERIC_READ)
        .share_mode(if watcher {
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        } else {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        })
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .unwrap()
}

/// Fixes freshness and retries without using real elapsed time.
struct TestClock(i64);

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_second(self.0).unwrap()
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("this test must not encounter lock contention")
    }
}

/// Captures a source identity through the same locked boundary as source publication.
fn snapshot(session: &Path, clock: &dyn Clock) -> String {
    let session = fs::canonicalize(session).unwrap();
    let _operation = ResourceLock::open(
        &session.join("focus-area-cache-operation"),
        LockMode::Exclusive,
        clock,
    )
    .unwrap();
    focus_area_generation::invalidate_locked(&session, clock).unwrap();
    focus_area_generation::invalidate_snapshot_locked(&session, clock).unwrap();
    let input = session.parent().unwrap().join("input/external/test");
    let root = ss_ai_review_workflow::instruction_sources::InstructionSourceRoot {
        path: input.display().to_string(),
        prefix: "external/test".to_owned(),
        file_count: count_files(&session.join("is/aaaaaaaa/external/test")),
    };
    focus_area_generation::bind_snapshot_locked(
        &session,
        "aaaaaaaa",
        "is/aaaaaaaa",
        std::slice::from_ref(&root),
        None,
        clock,
        |identity| {
            Ok(serde_json::to_vec(&json!({
                "schemaVersion": 2,
                "snapshotIdentity": identity,
                "revisionId": "aaaaaaaa",
                "sourceRelativeDir": "is/aaaaaaaa",
                "sourceDirectory": fs::canonicalize(session.join("is/aaaaaaaa")).unwrap(),
                "mode": "AllInstructions",
                "roots": [root],
                "externalFileCount": root.file_count,
                "repositoryFileCount": 0
            }))?)
        },
    )
    .unwrap()
}

/// Verifies that pending Stage 1 state rejects both initial entry points.
fn assert_initial_focus_preparation_locked(fixture: &Fixture, identity: &str) {
    let clock = TestClock(1_800_000_000);
    let begin_error = focus_area_generation::begin(&fixture.session, identity, &clock).unwrap_err();
    assert_eq!(
        classification(&begin_error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    let scope = fixture.root.join("scope.md");
    fs::write(&scope, "Review the changes.").unwrap();
    let assignment_error = ss_ai_review_workflow::worker_input::create_assignment(
        &ss_ai_review_workflow::worker_input::AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "focusAreas",
            session_state: &fixture.session,
            scope_path: Some(&scope),
            output_directory: &fixture.root.join("attempt"),
            skill_root: &fixture.skill,
            executable: &fixture.recipe,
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
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&assignment_error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
}

#[test]
fn failed_restore_diagnostics_leave_the_initial_focus_entry_points_locked() {
    let fixture = Fixture::new("failed-restore-diagnostics");
    let clock = TestClock(1_800_000_000);
    let snapshot = snapshot(&fixture.session, &clock);
    fs::create_dir(fixture.session.join("focus-area-cache-diagnostics.json")).unwrap();
    restore_with_snapshot(&fixture.options(), false, &snapshot, &clock).unwrap_err();
    let record: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.session.join("focus-area-generation.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["restoreStatus"], "pending");
    assert_initial_focus_preparation_locked(
        &fixture,
        record["preparationIdentity"].as_str().unwrap(),
    );

    fs::remove_dir(fixture.session.join("focus-area-cache-diagnostics.json")).unwrap();
    let identity = record["preparationIdentity"].as_str().unwrap();
    validate_artifacts(&fixture.session, identity, &clock).unwrap_err();
    let record: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.session.join("focus-area-generation.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["restoreStatus"], "pending");
    assert_initial_focus_preparation_locked(&fixture, identity);
}

#[test]
fn failed_validation_diagnostics_leave_the_initial_focus_entry_points_locked() {
    let fixture = Fixture::new("failed-validation-diagnostics");
    let clock = TestClock(1_800_000_000);
    let snapshot = snapshot(&fixture.session, &clock);
    let miss = restore_with_snapshot(&fixture.options(), false, &snapshot, &clock).unwrap();
    publish_generation(&fixture.session, &miss, &clock);
    store(&fixture.options(), &miss, &clock).unwrap();
    let result = restore_with_snapshot(&fixture.options(), false, &snapshot, &clock).unwrap();
    assert_eq!(result.status, "Hit");
    let identity = result.preparation_identity.as_deref().unwrap();
    fs::remove_file(fixture.session.join("focus-area-cache-diagnostics.json")).unwrap();
    fs::create_dir(fixture.session.join("focus-area-cache-diagnostics.json")).unwrap();
    fs::remove_file(
        publication_directory(&fixture.session, &clock).join("focus-areas/focus-all.md"),
    )
    .unwrap();
    validate_artifacts(&fixture.session, identity, &clock).unwrap_err();
    let record: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.session.join("focus-area-generation.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["restoreStatus"], "pending");
    assert_initial_focus_preparation_locked(&fixture, identity);
}

#[test]
fn missing_restore_publication_invalidates_hit_as_confirmed_miss() {
    let fixture = Fixture::new("missing-restore-publication");
    let clock = TestClock(1_800_000_000);
    let options = fixture.options();
    let snapshot = snapshot(&fixture.session, &clock);
    let miss = restore_with_snapshot(&options, false, &snapshot, &clock).unwrap();
    publish_generation(&fixture.session, &miss, &clock);
    store(&fixture.options(), &miss, &clock).unwrap();
    let hit = restore_with_snapshot(&options, false, &snapshot, &clock).unwrap();
    let identity = hit.preparation_identity.as_deref().unwrap();
    let publication = publication_directory(&fixture.session, &clock);
    fs::remove_dir_all(&publication).unwrap();

    validate_artifacts(&fixture.session, identity, &clock).unwrap_err();

    let generation: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.session.join("focus-area-generation.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(generation["restoreStatus"], "confirmedMiss");
    let diagnostics: serde_json::Value = serde_json::from_slice(
        &fs::read(fixture.session.join("focus-area-cache-diagnostics.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(diagnostics["cache"], "Miss");
    assert_eq!(diagnostics["reason"], "ValidationFailed");
}

/// Starts a restore with an explicit identity of the current source snapshot.
fn restore(
    options: &CacheOptions<'_>,
    refresh: bool,
    clock: &dyn Clock,
) -> Result<CacheResult, AppError> {
    let identity = snapshot(options.session, clock);
    restore_with_snapshot(options, refresh, &identity, clock)
}

#[test]
fn restore_preserves_all_session_records_when_one_schema_is_incompatible() {
    for (name, incompatible) in [
        ("generation-version", "focus-area-generation.json"),
        ("source-version", "focus-area-source-identity.json"),
        ("cache-version", "focus-area-cache-identity.json"),
    ] {
        let fixture = Fixture::new(name);
        let clock = TestClock(1_800_000_000);
        let identity = snapshot(&fixture.session, &clock);
        restore_with_snapshot(&fixture.options(), false, &identity, &clock).unwrap();
        let records = [
            "focus-area-generation.json",
            "focus-area-source-identity.json",
            "focus-area-cache-identity.json",
        ];
        let path = fixture.session.join(incompatible);
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record["schemaVersion"] = serde_json::json!(record["schemaVersion"].as_u64().unwrap() + 1);
        fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
        let before: Vec<_> = records
            .iter()
            .map(|name| fs::read(fixture.session.join(name)).unwrap())
            .collect();

        let error =
            restore_with_snapshot(&fixture.options(), false, &identity, &clock).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        for (name, expected) in records.iter().zip(before) {
            assert_eq!(fs::read(fixture.session.join(name)).unwrap(), expected);
        }
    }
}

#[test]
fn explicit_restore_rejects_altered_or_incomplete_snapshot_metadata() {
    for (name, alter) in [
        ("altered-snapshot", "snapshot"),
        ("missing-snapshot-digest", "identity"),
    ] {
        let fixture = Fixture::new(name);
        let clock = TestClock(1_800_000_000);
        let identity = snapshot(&fixture.session, &clock);
        if alter == "snapshot" {
            let path = fixture.session.join("instruction-source-snapshot.json");
            let mut bytes = fs::read(&path).unwrap();
            bytes.extend_from_slice(b"\n");
            fs::write(path, bytes).unwrap();
        } else {
            let path = fixture.session.join("focus-area-source-identity.json");
            let mut record: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            record.as_object_mut().unwrap().remove("snapshotDigest");
            fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
        }

        assert!(restore_with_snapshot(&fixture.options(), false, &identity, &clock).is_err());
    }
}

/// Preserves the caller's restore identity when requesting cache storage.
fn store(
    options: &CacheOptions<'_>,
    result: &CacheResult,
    clock: &dyn Clock,
) -> Result<CacheResult, AppError> {
    store_with_identity(
        options,
        result.preparation_identity.as_deref().unwrap(),
        clock,
    )
}

/// Builds an actual complete generation before exercising cache publication.
fn prepare_generation(
    session: &Path,
    result: &CacheResult,
    clock: &dyn Clock,
) -> focus_area_generation::Generation {
    prepare_generation_with_degraded_expansion(session, result, clock, false)
}

/// Writes the clean semantic receipt required by production publication.
fn write_scope_verification(
    generation: &focus_area_generation::Generation,
    assembled: &serde_json::Value,
    clock: &dyn Clock,
) {
    let preparation = Path::new(&generation.session_state);
    let map_path = preparation.join("focus-area-map.json");
    let inspection = inspect(
        preparation,
        InspectOptions {
            map_path: &map_path,
            mode: InspectMode::Chapters,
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
            serde_json::json!({
                "chapterId": chapter["id"],
                "observedDigest": chapter["chapterDigest"],
                "verdict": "verified",
                "defects": [],
                "adjudication": null
            })
        })
        .collect();
    update_verification(
        preparation,
        VerificationOperation::Record(
            serde_json::to_vec(&serde_json::json!({
                "chapters": chapters,
                "verdict": "clean",
                "mapSha256": assembled["mapSha256"],
                "outputsSha256": assembled["outputsSha256"],
                "omissions": [],
                "summary": "Generated scope and provenance match the retained sources.",
                "emptyMapConfirmed": chapters.is_empty()
            }))
            .unwrap(),
        ),
        VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&generation.generation_id),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        clock,
    )
    .unwrap();
}

/// Builds populated guidance with either complete or degraded expansion.
fn prepare_generation_with_degraded_expansion(
    session: &Path,
    result: &CacheResult,
    clock: &dyn Clock,
    degraded: bool,
) -> focus_area_generation::Generation {
    let generation = focus_area_generation::begin(
        session,
        result.preparation_identity.as_deref().unwrap(),
        clock,
    )
    .unwrap();
    let staged = Path::new(&generation.session_state);
    focus_area_expansion::update(staged, Operation::Initialize, clock).unwrap();
    if degraded {
        let input: focus_area_expansion::ReferenceInput =
            serde_json::from_value(serde_json::json!({
                "id": "external-guidance",
                "uri": "https://example.invalid/guidance",
                "referrers": [{
                    "parentId": null,
                    "source": {
                        "root": "instruction-set-source",
                        "path": "external/test/rules.md",
                        "startLine": 1,
                        "endLine": 1
                    },
                    "scope": "all",
                    "declarations": []
                }]
            }))
            .unwrap();
        let result: focus_area_expansion::ReferenceResult =
            serde_json::from_value(serde_json::json!({
                "referenceId": "external-guidance",
                "outputs": [],
                "error": "unavailable"
            }))
            .unwrap();
        focus_area_expansion::update(staged, Operation::Register(input), clock).unwrap();
        focus_area_expansion::update(staged, Operation::Fail(result), clock).unwrap();
    }
    focus_area_expansion::update(staged, Operation::Finalize, clock).unwrap();
    let span = |root| serde_json::json!({"root": root, "path": "external/test/rules.md", "startLine": 1, "endLine": 1});
    let map = serde_json::json!({
        "schemaVersion": 2,
        "categories": [{"id": "all", "title": "All"}],
        "chapters": [{
            "id": "rule", "categoryId": "all",
            "content": span("instruction-set-raw"),
            "sources": [span("instruction-set-source")],
            "applicability": [{
                "effectiveScope": "No explicit restriction; interpret the guideline in context.",
                "declarations": [], "origins": [], "uncertainties": []
            }]
        }]
    });
    let path = staged.join("focus-area-map.json");
    focus_area_map::update(
        staged,
        &path,
        MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        clock,
    )
    .unwrap();
    let assembled = focus_area_map::assemble(staged, &path, clock).unwrap();
    write_scope_verification(&generation, &assembled, clock);
    generation
}

/// Builds a complete generation that intentionally contains no raw guidance.
fn prepare_empty_generation(
    session: &Path,
    result: &CacheResult,
    clock: &dyn Clock,
) -> focus_area_generation::Generation {
    let generation = focus_area_generation::begin(
        session,
        result.preparation_identity.as_deref().unwrap(),
        clock,
    )
    .unwrap();
    let staged = Path::new(&generation.session_state);
    let raw = staged.join("instruction-set-raw");
    fs::remove_dir_all(&raw).unwrap();
    fs::create_dir(&raw).unwrap();
    focus_area_expansion::update(staged, Operation::Initialize, clock).unwrap();
    focus_area_expansion::update(staged, Operation::Finalize, clock).unwrap();
    let path = staged.join("focus-area-map.json");
    focus_area_map::update(staged, &path, MapOperation::Empty, clock).unwrap();
    let assembled = focus_area_map::assemble(staged, &path, clock).unwrap();
    write_scope_verification(&generation, &assembled, clock);
    generation
}

/// Publishes preparation through its real receipt and artifact transaction.
fn publish_generation(session: &Path, result: &CacheResult, clock: &dyn Clock) {
    let generation = prepare_generation(session, result, clock);
    focus_area_generation::publish(session, &generation.generation_id, clock).unwrap();
}

#[test]
fn verified_empty_generation_round_trips_through_cache() {
    let fixture = Fixture::new("empty-roundtrip");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    let generation = prepare_empty_generation(options.session, &first, &clock);
    focus_area_generation::publish(options.session, &generation.generation_id, &clock).unwrap();

    let loaded = load_verified_user_focus_areas(options.session, &clock).unwrap();
    assert!(loaded.focus_areas.is_empty());
    assert!(
        fs::read_to_string(
            publication_directory(options.session, &clock).join("instruction-set-categories.md")
        )
        .unwrap()
        .contains("<!-- ss-review empty-focus-areas v1 -->")
    );
    assert_eq!(store(&options, &first, &clock).unwrap().status, "Stored");

    let restored = restore(&options, false, &clock).unwrap();
    assert_eq!(restored.status, "Hit");
    assert!(
        load_verified_user_focus_areas(options.session, &clock)
            .unwrap()
            .focus_areas
            .is_empty()
    );
}

#[test]
fn verified_consumer_rejects_degraded_expansion() {
    let fixture = Fixture::new("consumer-degraded");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let result = restore(&options, false, &clock).unwrap();
    let generation =
        prepare_generation_with_degraded_expansion(options.session, &result, &clock, true);
    assert!(
        fs::read_dir(assembly_directory(Path::new(&generation.session_state)).join("focus-areas"))
            .unwrap()
            .next()
            .is_some()
    );
    focus_area_generation::publish(options.session, &generation.generation_id, &clock).unwrap();
    assert!(
        focus_area_generation::active_focus_area_directory(options.session, &clock)
            .unwrap()
            .is_dir()
    );

    let error = load_verified_user_focus_areas(options.session, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
}

#[test]
fn verified_consumer_binds_the_complete_focus_area_file() {
    let fixture = Fixture::new("consumer-tamper");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let result = restore(&options, false, &clock).unwrap();
    publish_generation(options.session, &result, &clock);
    let loaded = load_verified_user_focus_areas(options.session, &clock).unwrap();
    let focus = &loaded.focus_areas[0];
    let original = fs::read(&focus.file_path).unwrap();
    assert_eq!(
        focus.file_sha256,
        ss_ai_review_context::bytes_hash(&original).to_ascii_lowercase()
    );
    let text = String::from_utf8(original).unwrap();
    fs::write(
        &focus.file_path,
        text.replacen("<!-- ss-review applicability ", "<!-- tampered ", 1),
    )
    .unwrap();

    assert!(load_verified_user_focus_areas(options.session, &clock).is_err());
}

#[test]
fn user_only_snapshot_has_a_disjoint_cache_key() {
    let fixture = Fixture::new("user-only-key");
    let clock = TestClock(1_800_000_000);
    let instructions = fixture.root.join("instructions");
    fs::create_dir(&instructions).unwrap();
    fs::write(instructions.join("AGENTS.md"), "rule").unwrap();

    let snapshot_for = |session: &Path, user_only| {
        fs::create_dir_all(session).unwrap();
        snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: session,
                skill_root: &fixture.skill,
                user_instructions_only: user_only,
                directory_list: Some(instructions.to_str().unwrap()),
                base_directory: &fixture.root,
                repository_sources: None,
            },
            &clock,
        )
        .unwrap()
    };
    let full_session = fixture.root.join("full-session");
    let user_session = fixture.root.join("user-session");
    let full_snapshot = snapshot_for(&full_session, false);
    let user_snapshot = snapshot_for(&user_session, true);
    let options_for = |session, input| CacheOptions {
        session,
        input_directory: input,
        skill_root: &fixture.skill,
        recipe: &fixture.recipe,
        cache_directory: &fixture.cache,
        generator_profile: "test-model",
        freshness_days: 7,
    };
    let full_input = PathBuf::from(&full_snapshot.source_directory);
    let full = restore_with_snapshot(
        &options_for(&full_session, &full_input),
        false,
        &full_snapshot.snapshot_identity,
        &clock,
    )
    .unwrap();
    let user_input = PathBuf::from(&user_snapshot.source_directory);
    let user = restore_with_snapshot(
        &options_for(&user_session, &user_input),
        false,
        &user_snapshot.snapshot_identity,
        &clock,
    )
    .unwrap();

    assert_ne!(full.key, user.key);
    assert_eq!(
        full_snapshot.mode,
        ss_ai_review_workflow::instruction_sources::InstructionSourceMode::AllInstructions
    );
    assert_eq!(
        user_snapshot.mode,
        ss_ai_review_workflow::instruction_sources::InstructionSourceMode::UserInstructionsOnly
    );
}

/// Coordinates a real lock conflict without sleeping.
struct ContendedClock {
    events: Sender<bool>,
    release: Receiver<()>,
    reported: Cell<bool>,
}

impl Clock for ContendedClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_second(1_800_000_000).unwrap()
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        assert!(
            !self.reported.replace(true),
            "unexpected repeated contention"
        );
        self.events.send(true).unwrap();
        self.release.recv().unwrap();
        Ok(())
    }
}

#[test]
fn complete_store_restore_and_diagnostics_are_consistent() {
    let fixture = Fixture::new("roundtrip");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    assert_eq!(first.status, "Miss");
    assert_eq!(first.reason, Some("NotFound"));
    assert_eq!(first.user_instruction_file_count, Some(1));
    let orphan = options.session.join("fa/c-deadbeef/focus-areas");
    fs::create_dir_all(&orphan).unwrap();
    fs::write(orphan.join("focus-orphan.md"), "uncommitted").unwrap();
    publish_generation(options.session, &first, &clock);
    let saved = store(&options, &first, &clock).unwrap();
    assert_eq!(saved.status, "Stored");
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            options
                .cache_directory
                .join(saved.key.as_deref().unwrap())
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["schemaVersion"], 4);
    let cache_identity: serde_json::Value = serde_json::from_slice(
        &fs::read(options.session.join("focus-area-cache-identity.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cache_identity["schemaVersion"], 4);
    fs::write(
        publication_directory(options.session, &clock).join("focus-areas/old.md"),
        "old",
    )
    .unwrap();
    let restored = restore(&options, false, &clock).unwrap();
    assert_eq!(restored.status, "Hit");
    assert!(
        load_verified_user_focus_areas(options.session, &clock)
            .unwrap()
            .focus_areas
            .iter()
            .all(|focus_area| focus_area.id != "orphan")
    );
    assert_eq!(restored.focus_area_count, 1);
    assert!(
        !publication_directory(options.session, &clock)
            .join("focus-areas/old.md")
            .exists()
    );
    assert_eq!(
        store(&options, &restored, &clock).unwrap().reason,
        Some("GenerationNotPublished")
    );
    let diagnostics: serde_json::Value = serde_json::from_slice(
        &fs::read(options.session.join("focus-area-cache-diagnostics.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(diagnostics["cache"], "Hit");
    assert_eq!(diagnostics["userInstructionFileCount"], 1);
    assert_eq!(
        check_artifacts(&publication_directory(options.session, &clock))
            .unwrap()
            .artifact_file_count,
        3
    );
    assert_eq!(
        validate_artifacts(
            options.session,
            restored.preparation_identity.as_deref().unwrap(),
            &clock
        )
        .unwrap()
        .focus_area_count,
        1
    );
    let focus_file =
        publication_directory(options.session, &clock).join("focus-areas/focus-all.md");
    let focus_bytes = fs::read(&focus_file).unwrap();
    fs::remove_file(&focus_file).unwrap();
    assert!(
        validate_artifacts(
            options.session,
            restored.preparation_identity.as_deref().unwrap(),
            &clock
        )
        .is_err()
    );
    let diagnostics: serde_json::Value = serde_json::from_slice(
        &fs::read(options.session.join("focus-area-cache-diagnostics.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(diagnostics["cache"], "Miss");
    assert_eq!(diagnostics["reason"], "ValidationFailed");
    assert_eq!(diagnostics["userInstructionFileCount"], 1);
    fs::write(&focus_file, focus_bytes).unwrap();
    assert!(
        validate_artifacts(
            options.session,
            restored.preparation_identity.as_deref().unwrap(),
            &clock
        )
        .is_err()
    );
    let scope = fixture.root.join("validation-failed-scope.md");
    fs::write(&scope, "Review the changes.").unwrap();
    ss_ai_review_workflow::worker_input::create_assignment(
        &ss_ai_review_workflow::worker_input::AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "focusAreas",
            session_state: options.session,
            scope_path: Some(&scope),
            output_directory: &fixture.root.join("validation-failed-attempt"),
            skill_root: &fixture.skill,
            executable: &fixture.recipe,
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
        &clock,
    )
    .unwrap();
    assert!(
        focus_area_generation::begin(
            options.session,
            restored.preparation_identity.as_deref().unwrap(),
            &clock
        )
        .is_ok()
    );
}

#[test]
fn selected_repository_origin_is_bound_across_sessions() {
    assert_source_cache_origin(false, false);
}

#[cfg(any(unix, windows))]
#[test]
fn selected_repository_alias_retargeting_cannot_reuse_cache() {
    assert_source_cache_origin(true, false);
}

#[cfg(any(unix, windows))]
#[test]
fn configured_root_alias_retargeting_cannot_reuse_cache() {
    assert_source_cache_origin(true, true);
}

/// Exercises stored linked guidance using different source origins.
fn assert_source_cache_origin(use_alias: bool, external: bool) {
    let fixture = Fixture::new(match (use_alias, external) {
        (true, true) => "external-alias-origin",
        (true, false) => "repository-alias-origin",
        _ => "repository-origin",
    });
    let clock = TestClock(1_800_000_000);
    let paths = [PathBuf::from("AGENTS.md")];
    let repo_a = fixture.root.join("repo-a");
    let repo_b = fixture.root.join("repo-b");
    for (repository, guidance) in [(&repo_a, "Guidance A\n"), (&repo_b, "Guidance B\n")] {
        fs::create_dir_all(repository.join("docs")).unwrap();
        fs::write(repository.join("AGENTS.md"), "See docs/rules.md\n").unwrap();
        fs::write(repository.join("docs/rules.md"), guidance).unwrap();
    }
    let alias = fixture.root.join("repository-alias");
    #[cfg(any(unix, windows))]
    if use_alias {
        link_directory(&repo_a, &alias);
    }
    let first_root = if use_alias { &alias } else { &repo_a };

    let snapshot_for = |session: &Path, repository: &Path| {
        fs::create_dir_all(session).unwrap();
        snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: session,
                skill_root: &fixture.skill,
                user_instructions_only: false,
                directory_list: external.then(|| repository.to_str().unwrap()),
                base_directory: &fixture.root,
                repository_sources: (!external).then_some(RepositoryInstructionSources {
                    root: repository,
                    paths: &paths,
                }),
            },
            &clock,
        )
        .unwrap()
    };
    let session_a = fixture.root.join("session-a");
    let first_snapshot = snapshot_for(&session_a, first_root);
    let mapping = if external {
        &first_snapshot.roots[0]
    } else {
        first_snapshot.repository_root.as_ref().unwrap()
    };
    assert_eq!(mapping.path, first_root.to_str().unwrap());
    let options_for = |session, input_directory| CacheOptions {
        session,
        input_directory,
        skill_root: &fixture.skill,
        recipe: &fixture.recipe,
        cache_directory: &fixture.cache,
        generator_profile: "test-model",
        freshness_days: 7,
    };
    let input_a = PathBuf::from(&first_snapshot.source_directory);
    let options_a = options_for(&session_a, &input_a);
    let first = restore_with_snapshot(&options_a, false, &first_snapshot.snapshot_identity, &clock)
        .unwrap();
    assert_eq!(first.status, "Miss");
    let generation = focus_area_generation::begin(
        &session_a,
        first.preparation_identity.as_deref().unwrap(),
        &clock,
    )
    .unwrap();
    let staged = Path::new(&generation.session_state);
    let source_path = format!("{}/AGENTS.md", mapping.prefix);
    let uri = format!("file://{}", first_root.join("docs/rules.md").display());
    let span = |root: &str, path: &str| serde_json::json!({"root":root,"path":path,"startLine":1,"endLine":1});
    fs::copy(
        repo_a.join("docs/rules.md"),
        staged.join("instruction-set-raw/linked.md"),
    )
    .unwrap();
    focus_area_expansion::update(staged, Operation::Initialize, &clock).unwrap();
    let reference = serde_json::from_value(serde_json::json!({
        "id":"linked", "uri":uri,
        "referrers":[{"parentId":null,"source":span("instruction-set-source",&source_path),
            "scope":"all","declarations":[]}]
    }))
    .unwrap();
    focus_area_expansion::update(staged, Operation::Register(reference), &clock).unwrap();
    focus_area_expansion::update(
        staged,
        Operation::Complete(focus_area_expansion::ReferenceResult {
            reference_id: "linked".into(),
            outputs: vec!["linked.md".into()],
            error: None,
        }),
        &clock,
    )
    .unwrap();
    focus_area_expansion::update(staged, Operation::Finalize, &clock).unwrap();
    let skill_lines = fs::read_to_string(staged.join("instruction-set-raw/skill/focus-areas.md"))
        .unwrap()
        .lines()
        .count();
    let skill_span = |root| serde_json::json!({"root":root,"path":"skill/focus-areas.md","startLine":1,"endLine":skill_lines});
    let direct_scope = serde_json::json!({
        "effectiveScope":"No explicit restriction; interpret the guideline in context.",
        "origins":[],"declarations":[],"uncertainties":[]
    });
    let map = serde_json::json!({
        "schemaVersion":2,"categories":[{"id":"all","title":"All"}],
        "chapters":[{"id":"skill","categoryId":"all",
            "content":skill_span("instruction-set-raw"),
            "sources":[skill_span("instruction-set-source")],
            "applicability":[direct_scope]},
            {"id":"direct","categoryId":"all",
            "content":span("instruction-set-raw",&source_path),
            "sources":[span("instruction-set-source",&source_path)],
            "applicability":[direct_scope]},
            {"id":"rule","categoryId":"all",
            "content":span("instruction-set-raw","linked.md"),
            "sources":[span("instruction-set-raw","linked.md")],
            "applicability":[{"effectiveScope":"all","origins":[uri],
                "declarations":[],"uncertainties":[],"pathScope":null}]}]
    });
    let map_path = staged.join("focus-area-map.json");
    focus_area_map::update(
        staged,
        &map_path,
        MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &clock,
    )
    .unwrap();
    let assembled = focus_area_map::assemble(staged, &map_path, &clock).unwrap();
    write_scope_verification(&generation, &assembled, &clock);
    focus_area_generation::publish(&session_a, &generation.generation_id, &clock).unwrap();
    assert_eq!(store(&options_a, &first, &clock).unwrap().status, "Stored");

    let session_same = fixture.root.join("session-same");
    let same_snapshot = snapshot_for(&session_same, first_root);
    let input_same = PathBuf::from(&same_snapshot.source_directory);
    let same = restore_with_snapshot(
        &options_for(&session_same, &input_same),
        false,
        &same_snapshot.snapshot_identity,
        &clock,
    )
    .unwrap();
    assert_eq!(same.status, "Hit");
    assert_eq!(same.key, first.key);
    assert!(
        fs::read_to_string(
            publication_directory(&session_same, &clock).join("focus-areas/focus-all.md")
        )
        .unwrap()
        .contains("Guidance A")
    );

    let session_direct = fixture.root.join("session-direct");
    let direct_snapshot = use_alias.then(|| snapshot_for(&session_direct, &repo_a));
    let input_direct = direct_snapshot
        .as_ref()
        .map(|snapshot| PathBuf::from(&snapshot.source_directory));
    if use_alias {
        let direct_options = options_for(&session_direct, input_direct.as_ref().unwrap());
        let direct = restore_with_snapshot(
            &direct_options,
            false,
            &direct_snapshot.as_ref().unwrap().snapshot_identity,
            &clock,
        )
        .unwrap();
        assert_eq!(direct.status, "Miss");
        assert_ne!(direct.key, first.key);
    }

    #[cfg(any(unix, windows))]
    if use_alias {
        remove_directory_link(&alias);
        link_directory(&repo_b, &alias);
    }
    let second_root = if use_alias { &alias } else { &repo_b };
    let session_b = fixture.root.join("session-b");
    let second_snapshot = snapshot_for(&session_b, second_root);
    let mapping = if external {
        &second_snapshot.roots[0]
    } else {
        second_snapshot.repository_root.as_ref().unwrap()
    };
    assert_eq!(mapping.path, second_root.to_str().unwrap());
    let input_b = PathBuf::from(&second_snapshot.source_directory);
    let second = restore_with_snapshot(
        &options_for(&session_b, &input_b),
        false,
        &second_snapshot.snapshot_identity,
        &clock,
    )
    .unwrap();
    assert_eq!(second.status, "Miss");
    assert_ne!(second.key, first.key);
    assert!(!session_b.join("focus-areas/focus-all.md").exists());
    #[cfg(any(unix, windows))]
    if use_alias {
        remove_directory_link(&alias);
    }
}

/// Creates directory links without requiring Windows symbolic-link privileges.
#[cfg(any(unix, windows))]
fn link_directory(target: &Path, link: &Path) {
    #[cfg(unix)]
    symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        // Environment expansion keeps path characters inside quoted arguments.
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

/// Removes only the link so its target remains available to the fixture.
#[cfg(any(unix, windows))]
fn remove_directory_link(link: &Path) {
    #[cfg(unix)]
    fs::remove_file(link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(link).unwrap();
}

#[test]
fn cache_miss_cannot_validate_an_older_artifact_set() {
    let fixture = Fixture::new("miss-not-ready");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let result = restore(&options, false, &clock).unwrap();
    assert_eq!(result.status, "Miss");
    assert!(
        validate_artifacts(
            options.session,
            result.preparation_identity.as_deref().unwrap(),
            &clock
        )
        .is_err()
    );
    assert_eq!(
        fs::read_to_string(options.session.join("focus-areas/all.md")).unwrap(),
        "all guidance"
    );
    publish_generation(options.session, &result, &clock);
    assert!(
        validate_artifacts(
            options.session,
            result.preparation_identity.as_deref().unwrap(),
            &clock
        )
        .is_ok()
    );
}

#[test]
fn stale_generation_cannot_publish_or_store_under_a_new_snapshot() {
    let fixture = Fixture::new("stale-generation");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    let generation_a = prepare_generation(options.session, &first, &clock);
    focus_area_generation::publish(options.session, &generation_a.generation_id, &clock).unwrap();
    assert_eq!(store(&options, &first, &clock).unwrap().status, "Stored");
    fs::write(
        options.input_directory.join("external/test/rules.md"),
        "new",
    )
    .unwrap();
    fs::write(
        options.session.join("is/aaaaaaaa/external/test/rules.md"),
        "new",
    )
    .unwrap();
    let second = restore(&options, false, &clock).unwrap();
    let second_key = second.key.clone().unwrap();
    assert_ne!(first.key, second.key);
    let diagnostics = fs::read(options.session.join("focus-area-cache-diagnostics.json")).unwrap();
    assert!(
        validate_artifacts(
            options.session,
            first.preparation_identity.as_deref().unwrap(),
            &clock
        )
        .is_err()
    );
    assert_eq!(
        fs::read(options.session.join("focus-area-cache-diagnostics.json")).unwrap(),
        diagnostics
    );
    assert!(
        focus_area_generation::begin(
            options.session,
            first.preparation_identity.as_deref().unwrap(),
            &clock
        )
        .is_err()
    );
    assert!(
        focus_area_generation::publish(options.session, &generation_a.generation_id, &clock)
            .is_err()
    );
    assert!(store(&options, &first, &clock).is_err());
    assert_eq!(
        fs::read(options.session.join("focus-area-cache-diagnostics.json")).unwrap(),
        diagnostics
    );
    assert_eq!(
        store(&options, &second, &clock).unwrap().reason,
        Some("GenerationNotPublished")
    );
    assert!(!options.cache_directory.join(&second_key).exists());
    publish_generation(options.session, &second, &clock);
    let diagnostics = fs::read(options.session.join("focus-area-cache-diagnostics.json")).unwrap();
    assert!(store(&options, &first, &clock).is_err());
    assert_eq!(
        fs::read(options.session.join("focus-area-cache-diagnostics.json")).unwrap(),
        diagnostics
    );
    assert_eq!(store(&options, &second, &clock).unwrap().status, "Stored");
    assert_eq!(restore(&options, false, &clock).unwrap().status, "Hit");
}

#[test]
fn stale_snapshot_restore_cannot_adopt_or_leave_a_preparation_active() {
    let fixture = Fixture::new("stale-snapshot");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let old_snapshot = snapshot(options.session, &clock);
    let current_snapshot = snapshot(options.session, &clock);
    assert_ne!(old_snapshot, current_snapshot);
    let current = restore_with_snapshot(&options, false, &current_snapshot, &clock).unwrap();
    let refreshed = restore_with_snapshot(&options, true, &current_snapshot, &clock).unwrap();
    assert_eq!(current.key, refreshed.key);
    assert_ne!(current.preparation_identity, refreshed.preparation_identity);
    assert!(
        focus_area_generation::begin(
            options.session,
            current.preparation_identity.as_deref().unwrap(),
            &clock
        )
        .is_err()
    );
    assert!(restore_with_snapshot(&options, false, &old_snapshot, &clock).is_err());
    assert!(
        focus_area_generation::begin(
            options.session,
            refreshed.preparation_identity.as_deref().unwrap(),
            &clock
        )
        .is_err()
    );
    assert!(store(&options, &refreshed, &clock).is_err());
}

#[test]
fn staged_and_published_artifact_tampering_cannot_authorize_storage() {
    let fixture = Fixture::new("receipt-tampering");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    let key = first.key.clone().unwrap();
    let staged = prepare_generation(options.session, &first, &clock);
    fs::write(
        assembly_directory(Path::new(&staged.session_state)).join("focus-areas/focus-all.md"),
        "tampered",
    )
    .unwrap();
    assert!(
        focus_area_generation::publish(options.session, &staged.generation_id, &clock).is_err()
    );
    assert_eq!(
        store(&options, &first, &clock).unwrap().reason,
        Some("GenerationNotPublished")
    );
    assert!(!options.cache_directory.join(&key).exists());

    let next = restore(&options, false, &clock).unwrap();
    publish_generation(options.session, &next, &clock);
    fs::write(
        publication_directory(options.session, &clock).join("focus-areas/focus-all.md"),
        "tampered",
    )
    .unwrap();
    assert_eq!(
        store(&options, &next, &clock).unwrap().reason,
        Some("GenerationNotPublished")
    );
    assert!(!options.cache_directory.join(&key).exists());
}

#[test]
fn each_published_artifact_class_is_bound_to_the_receipt() {
    let clock = TestClock(1_800_000_000);
    for (name, path) in [
        ("raw", "instruction-set-raw/external/test/rules.md"),
        ("map", "focus-area-map.json"),
        ("catalog", "instruction-set-categories.md"),
        ("focus", "focus-areas/focus-all.md"),
    ] {
        let fixture = Fixture::new(&format!("receipt-{name}"));
        let options = fixture.options();
        let result = restore(&options, false, &clock).unwrap();
        let key = result.key.clone().unwrap();
        publish_generation(options.session, &result, &clock);
        fs::write(
            publication_directory(options.session, &clock).join(path),
            "tampered",
        )
        .unwrap();
        assert_eq!(
            store(&options, &result, &clock).unwrap().reason,
            Some("GenerationNotPublished"),
            "{path}"
        );
        assert!(!options.cache_directory.join(key).exists(), "{path}");
    }
}

#[test]
fn identity_changes_with_sources_generation_profile_and_freshness() {
    let fixture = Fixture::new("identity");
    let mut options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let get_key = |options: &CacheOptions<'_>| {
        let source = options.session.join("is/aaaaaaaa");
        fs::remove_dir_all(&source).unwrap();
        copy_instruction_source(&fixture.input, &source);
        restore(options, true, &clock).unwrap().key.unwrap()
    };
    let initial = get_key(&options);
    fs::write(fixture.input.join("external/test/rules.md"), "changed").unwrap();
    let changed = get_key(&options);
    assert_ne!(initial, changed);
    fs::rename(
        fixture.input.join("external/test/rules.md"),
        fixture.input.join("external/test/renamed.md"),
    )
    .unwrap();
    let renamed = get_key(&options);
    assert_ne!(changed, renamed);
    fs::write(options.skill_root.join("focus-area-format.md"), "changed").unwrap();
    let changed_skill = get_key(&options);
    assert_ne!(renamed, changed_skill);
    options.generator_profile = "different-model";
    assert_ne!(changed_skill, get_key(&options));
    let changed_model = get_key(&options);
    options.freshness_days = 8;
    assert_ne!(changed_model, get_key(&options));
}

#[test]
fn cache_manifest_orders_input_records_by_ordinal_path() {
    let fixture = Fixture::new("ordinal-inputs");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    for name in [
        "ab.instructions.md",
        "a_b.instructions.md",
        "a-b.instructions.md",
    ] {
        for root in [&fixture.input, &options.session.join("is/aaaaaaaa")] {
            fs::write(root.join("external/test").join(name), format!("# {name}\n")).unwrap();
        }
    }
    let restored = restore(&options, false, &clock).unwrap();
    let generation = focus_area_generation::begin(
        options.session,
        restored.preparation_identity.as_deref().unwrap(),
        &clock,
    )
    .unwrap();
    let preparation = Path::new(&generation.session_state);
    focus_area_expansion::update(preparation, Operation::Initialize, &clock).unwrap();
    focus_area_expansion::update(preparation, Operation::Finalize, &clock).unwrap();
    let span = |path| {
        json!({
            "root": "instruction-set-raw",
            "path": path,
            "startLine": 1,
            "endLine": 1
        })
    };
    let paths = [
        "external/test/rules.md",
        "external/test/a-b.instructions.md",
        "external/test/a_b.instructions.md",
        "external/test/ab.instructions.md",
    ];
    let categories: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(index, _)| {
            json!({
                "id": format!("category-{index}"),
                "title": if index == 3 { "Intentionally irrelevant" } else { "Relevant" }
            })
        })
        .collect();
    let chapters: Vec<_> = paths
        .into_iter()
        .enumerate()
        .map(|(index, path)| {
            json!({
                "id": format!("chapter-{index}"),
                "categoryId": format!("category-{index}"),
                "content": span(path),
                "sources": [{
                    "root": "instruction-set-source",
                    "path": path,
                    "startLine": 1,
                    "endLine": 1
                }],
                "applicability": [{
                    "effectiveScope": "All code.",
                    "declarations": [],
                    "origins": [],
                    "uncertainties": []
                }]
            })
        })
        .collect();
    let map = json!({
        "schemaVersion": 2,
        "categories": categories,
        "chapters": chapters
    });
    let map_path = preparation.join("focus-area-map.json");
    focus_area_map::update(
        preparation,
        &map_path,
        MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &clock,
    )
    .unwrap();
    let assembled = focus_area_map::assemble(preparation, &map_path, &clock).unwrap();
    write_scope_verification(&generation, &assembled, &clock);
    focus_area_generation::publish(options.session, &generation.generation_id, &clock).unwrap();
    let stored = store(&options, &restored, &clock).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(
            options
                .cache_directory
                .join(stored.key.unwrap())
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let actual: Vec<_> = manifest["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|record| {
            let path = record["path"].as_str().unwrap();
            [
                "a-b.instructions.md",
                "a_b.instructions.md",
                "ab.instructions.md",
            ]
            .iter()
            .find(|name| path.ends_with(**name))
            .copied()
        })
        .collect();
    assert_eq!(
        actual,
        [
            "a-b.instructions.md",
            "a_b.instructions.md",
            "ab.instructions.md"
        ]
    );
    fs::remove_dir_all(publication_directory(options.session, &clock).join("focus-areas")).unwrap();
    let restored = restore(&options, false, &clock).unwrap();
    assert_eq!(restored.status, "Hit");
    assert_eq!(restored.focus_area_count, 4);
    assert_eq!(
        fs::read_dir(publication_directory(options.session, &clock).join("focus-areas"))
            .unwrap()
            .count(),
        4
    );
}

#[test]
fn cache_manifest_comparisons_are_ordinal_for_ignorable_unicode() {
    for field in ["path", "sha256"] {
        for ignorable in ['\u{00ad}', '\u{200b}', '\u{200d}'] {
            let fixture = Fixture::new(&format!(
                "manifest-ordinal-{field}-{}",
                u32::from(ignorable)
            ));
            let options = fixture.options();
            let clock = TestClock(1_800_000_000);
            let first = restore(&options, false, &clock).unwrap();
            publish_generation(options.session, &first, &clock);
            let stored = store(&options, &first, &clock).unwrap();
            let manifest_path = options
                .cache_directory
                .join(stored.key.unwrap())
                .join("manifest.json");
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
            let record = manifest["outputs"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|record| record["path"] == "focus-areas/focus-all.md")
                .unwrap();
            let mut value = record[field].as_str().unwrap().to_owned();
            value.insert(1, ignorable);
            record[field] = json!(value);
            fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

            let restored = restore(&options, false, &clock).unwrap();
            assert_eq!(restored.status, "Miss", "{field} with {ignorable:?}");
            assert_eq!(restored.reason, Some("InvalidEntry"));
        }
    }
}

#[test]
fn identity_uses_active_generation_assets_without_power_shell_scripts() {
    let fixture = Fixture::new("active-assets");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let initial = restore(&options, true, &clock).unwrap().key.unwrap();

    let scripts = options.skill_root.join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    fs::write(scripts.join("irrelevant.ps1"), "irrelevant").unwrap();
    assert_eq!(
        restore(&options, true, &clock).unwrap().key.unwrap(),
        initial
    );
    fs::remove_dir_all(scripts).unwrap();
    assert_eq!(
        restore(&options, true, &clock).unwrap().key.unwrap(),
        initial
    );

    let recipe = options
        .skill_root
        .join("pwsh-calls/update-focus-area-map.md");
    fs::write(recipe, "changed native recipe").unwrap();
    let changed = restore(&options, true, &clock).unwrap().key.unwrap();
    assert_ne!(changed, initial);

    fs::remove_file(
        options
            .skill_root
            .join("schemas/focus-area-map.schema.json"),
    )
    .unwrap();
    assert!(restore(&options, true, &clock).is_err());
}

#[test]
fn counts_only_files_under_external_including_nested_files() {
    let fixture = Fixture::new("external-count");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let external = options.input_directory.join("external/test");
    fs::remove_dir_all(&external).unwrap();
    fs::create_dir_all(options.input_directory.join("external-other")).unwrap();
    fs::write(
        options.input_directory.join("external-other/rules.md"),
        "other",
    )
    .unwrap();
    fs::write(options.input_directory.join("external.md"), "other").unwrap();

    for (index, (expected, populate)) in [(0, false), (0, true), (2, true)].into_iter().enumerate()
    {
        if index != 0 {
            // Clear the previous identity while it still describes the unchanged source tree.
            let _lock = ResourceLock::open(
                &options.session.join("focus-area-cache-operation"),
                LockMode::Exclusive,
                &clock,
            )
            .unwrap();
            focus_area_generation::invalidate_snapshot_locked(options.session, &clock).unwrap();
        }
        if populate {
            fs::create_dir_all(external.join("nested")).unwrap();
            if expected != 0 {
                fs::write(external.join("first.md"), "first").unwrap();
                fs::write(external.join("nested/second.md"), "second").unwrap();
            }
        }
        let result = restore(&options, true, &clock).unwrap();
        assert_eq!(result.user_instruction_file_count, Some(expected));
        let diagnostics: serde_json::Value = serde_json::from_slice(
            &fs::read(options.session.join("focus-area-cache-diagnostics.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(diagnostics["userInstructionFileCount"], expected);
    }
}

#[test]
fn corrupted_payload_and_failed_validation_never_replace_session() {
    let fixture = Fixture::new("corruption");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    let key = first.key.clone().unwrap();
    publish_generation(options.session, &first, &clock);
    store(&options, &first, &clock).unwrap();
    let entry = options.cache_directory.join(&key);
    let published = publication_directory(options.session, &clock);
    let original = fs::read(published.join("focus-areas/focus-all.md")).unwrap();
    fs::write(entry.join("payload/focus-areas/focus-all.md"), "tampered").unwrap();
    let failed = restore(&options, false, &clock).unwrap();
    assert_eq!(failed.reason, Some("InvalidEntry"));
    assert_eq!(
        fs::read(published.join("focus-areas/focus-all.md")).unwrap(),
        original
    );
    publish_generation(options.session, &failed, &clock);
    store(&options, &failed, &clock).unwrap();
    fs::write(entry.join("payload/focus-areas/focus-all.md"), "   ").unwrap();
    let result = restore(&options, false, &clock).unwrap();
    assert_eq!(result.reason, Some("InvalidEntry"));
    assert_eq!(
        fs::read(published.join("focus-areas/focus-all.md")).unwrap(),
        original
    );
}

#[test]
fn degraded_incomplete_and_changed_snapshots_are_not_stored() {
    let fixture = Fixture::new("not-stored");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    let key = first.key.clone().unwrap();
    let unpublished = store(&options, &first, &clock).unwrap();
    assert_eq!(unpublished.reason, Some("GenerationNotPublished"));
    assert!(!options.cache_directory.join(&key).exists());
    fs::write(
        options.input_directory.join("external/test/rules.md"),
        "different",
    )
    .unwrap();
    let changed = store(&options, &first, &clock).unwrap_err();
    assert_eq!(
        classification(&changed),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
    assert!(!options.cache_directory.join(&key).exists());
}

#[test]
fn invalid_cached_artifacts_leave_original_artifacts_untouched() {
    let fixture = Fixture::new("rollback");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    let key = first.key.clone().unwrap();
    publish_generation(options.session, &first, &clock);
    store(&options, &first, &clock).unwrap();
    let published = publication_directory(options.session, &clock);
    fs::write(published.join("focus-areas/focus-all.md"), "original").unwrap();
    fs::write(
        published.join("instruction-set-categories.md"),
        "original categories",
    )
    .unwrap();
    fs::remove_file(
        options
            .cache_directory
            .join(key)
            .join("payload/instruction-set-categories.md"),
    )
    .unwrap();
    let result = restore(&options, false, &clock).unwrap();
    assert_eq!(result.status, "Miss");
    assert_eq!(result.reason, Some("InvalidEntry"));
    assert_eq!(
        fs::read_to_string(published.join("focus-areas/focus-all.md")).unwrap(),
        "original"
    );
    assert_eq!(
        fs::read_to_string(published.join("instruction-set-categories.md")).unwrap(),
        "original categories"
    );
}

#[test]
fn maintenance_skips_locked_entries_and_preserves_unrelated_paths() {
    let fixture = Fixture::new("maintenance");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    publish_generation(options.session, &first, &clock);
    let other = "a".repeat(64);
    fs::create_dir(options.cache_directory.join(&other)).unwrap();
    fs::create_dir(options.cache_directory.join("unrelated")).unwrap();
    let lock = ResourceLock::open(
        &options.cache_directory.join(".locks").join(&other),
        LockMode::Exclusive,
        &clock,
    )
    .unwrap();
    store(&options, &first, &clock).unwrap();
    assert!(options.cache_directory.join(&other).exists());
    drop(lock);
    assert_eq!(store(&options, &first, &clock).unwrap().status, "Existing");
    assert!(!options.cache_directory.join(&other).exists());
    assert!(options.cache_directory.join("unrelated").exists());
    assert!(
        options
            .cache_directory
            .join(".locks")
            .join(format!("{other}.lock"))
            .exists()
    );
}

#[test]
fn maintenance_counts_the_locked_current_entry_even_when_it_is_oldest() {
    let fixture = Fixture::new("maintenance-current-limit");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    let key = first.key.clone().unwrap();
    publish_generation(options.session, &first, &clock);
    assert_eq!(store(&options, &first, &clock).unwrap().status, "Stored");
    let manifest = fs::read(options.cache_directory.join(&key).join("manifest.json")).unwrap();
    let template: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    // Populate the retention limit with newer entries so the protected entry
    // consumes a slot even when it would otherwise fall outside the limit.
    for index in 1..=64 {
        let other = format!("{index:064x}");
        assert_ne!(other, key);
        let entry = options.cache_directory.join(&other);
        fs::create_dir(&entry).unwrap();
        let mut record = template.clone();
        record["key"] = other.into();
        record["createdAtUnix"] = (clock.0 + index).into();
        fs::write(
            entry.join("manifest.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
    }
    assert_eq!(store(&options, &first, &clock).unwrap().status, "Existing");
    assert!(options.cache_directory.join(&key).exists());
    assert!(!options.cache_directory.join(format!("{:064x}", 1)).exists());
    assert!(
        options
            .cache_directory
            .join(format!("{:064x}", 64))
            .exists()
    );
}

#[test]
fn repeated_store_is_idempotent() {
    let fixture = Fixture::new("idempotent-store");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let restored = restore(&options, false, &clock).unwrap();
    publish_generation(options.session, &restored, &clock);

    let first = store(&options, &restored, &clock).unwrap();
    let second = store(&options, &restored, &clock).unwrap();

    assert_eq!(first.status, "Stored");
    assert_eq!(second.status, "Existing");
    assert_eq!(second.key, first.key);
}

#[test]
fn store_prunes_only_staging_directories_beyond_the_retention_window() {
    for (age_seconds, retained) in [(2_i64 * 24 * 60 * 60, false), (60_i64 * 60, true)] {
        let fixture = Fixture::new(&format!("staging-retention-{age_seconds}"));
        let options = fixture.options();
        let clock = TestClock(1_800_000_000);
        let restored = restore(&options, false, &clock).unwrap();
        publish_generation(options.session, &restored, &clock);
        fs::create_dir_all(options.cache_directory).unwrap();
        let staging = options
            .cache_directory
            .join(format!(".{}.1-1.tmp", "a".repeat(64)));
        fs::create_dir(&staging).unwrap();
        let modified = UNIX_EPOCH
            .checked_add(Duration::from_secs(
                u64::try_from(clock.0 - age_seconds).unwrap(),
            ))
            .unwrap();
        set_modified(&staging, modified);

        let stored = store(&options, &restored, &clock).unwrap();

        assert_eq!(
            staging.exists(),
            retained,
            "age was {age_seconds} seconds; status: {}, reason: {:?}; warnings: {:?}",
            stored.status,
            stored.reason,
            stored.warnings
        );
    }
}

#[test]
fn restore_waits_for_a_busy_key_without_disturbing_its_lock_file() {
    let fixture = Fixture::new("contention");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    let key = first.key.clone().unwrap();
    publish_generation(options.session, &first, &clock);
    store(&options, &first, &clock).unwrap();
    let key_path = options.cache_directory.join(".locks").join(&key);
    let lock = ResourceLock::open(&key_path, LockMode::Exclusive, &clock).unwrap();
    thread::scope(|scope| {
        let (events_tx, events_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = scope.spawn(move || {
            let clock = ContendedClock {
                events: events_tx.clone(),
                release: release_rx,
                reported: Cell::new(false),
            };
            let result = restore(&options, false, &clock);
            events_tx.send(false).unwrap();
            result
        });
        let waited = events_rx.recv().unwrap();
        drop(lock);
        if waited {
            release_tx.send(()).unwrap();
        }
        assert!(waited, "restore completed without observing the held lock");
        assert_eq!(worker.join().unwrap().unwrap().status, "Hit");
    });
    assert!(key_path.with_extension("lock").exists());
}

#[test]
fn store_holds_operation_lock_while_waiting_for_a_busy_key() {
    let fixture = Fixture::new("store-contention");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    publish_generation(options.session, &first, &clock);
    let key_path = options
        .cache_directory
        .join(".locks")
        .join(first.key.as_ref().unwrap());
    let key_lock = ResourceLock::open(&key_path, LockMode::Exclusive, &clock).unwrap();
    let operation_path = options.session.join("focus-area-cache-operation");
    thread::scope(|scope| {
        let (events_tx, events_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = scope.spawn(move || {
            let clock = ContendedClock {
                events: events_tx.clone(),
                release: release_rx,
                reported: Cell::new(false),
            };
            let result = store(&options, &first, &clock);
            events_tx.send(false).unwrap();
            result
        });
        let waited = events_rx.recv().unwrap();
        let operation_held = ResourceLock::try_open(&operation_path, LockMode::Exclusive)
            .unwrap()
            .is_none();
        drop(key_lock);
        if waited {
            release_tx.send(()).unwrap();
        }
        let result = worker.join().unwrap();
        assert!(
            waited,
            "store completed without observing the held key lock"
        );
        assert!(
            operation_held,
            "store must retain the operation lock while waiting"
        );
        assert_eq!(result.unwrap().status, "Stored");
    });
}

#[test]
fn store_active_holds_operation_lock_while_waiting_for_a_busy_key() {
    let fixture = Fixture::new("store-active-contention");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    publish_generation(options.session, &first, &clock);
    let key_path = options
        .cache_directory
        .join(".locks")
        .join(first.key.as_ref().unwrap());
    let key_lock = ResourceLock::open(&key_path, LockMode::Exclusive, &clock).unwrap();
    let operation_path = options.session.join("focus-area-cache-operation");
    thread::scope(|scope| {
        let (events_tx, events_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let session = options.session;
        let worker = scope.spawn(move || {
            let clock = ContendedClock {
                events: events_tx.clone(),
                release: release_rx,
                reported: Cell::new(false),
            };
            let result = ss_ai_review_workflow::focus_cache::store_active(session, &clock);
            events_tx.send(false).unwrap();
            result
        });
        let waited = events_rx.recv().unwrap();
        let operation_held = ResourceLock::try_open(&operation_path, LockMode::Exclusive)
            .unwrap()
            .is_none();
        drop(key_lock);
        if waited {
            release_tx.send(()).unwrap();
        }
        let result = worker.join().unwrap();
        assert!(
            waited,
            "store_active completed without observing the held key lock"
        );
        assert!(
            operation_held,
            "store_active must retain the operation lock while waiting"
        );
        assert_eq!(result.unwrap().status, "Stored");
    });
}

#[test]
fn restore_active_rejects_missing_or_changed_snapshot_and_invalidates_state() {
    let clock = TestClock(1_800_000_000);
    for case in ["missing", "changed"] {
        let fixture = Fixture::new(&format!("restore-active-{case}"));
        let options = fixture.options();
        let initial = restore(&options, false, &clock).unwrap();
        assert!(initial.preparation_identity.is_some());
        if case == "missing" {
            fs::remove_file(options.session.join("focus-area-source-identity.json")).unwrap();
        } else {
            fs::write(
                options.session.join("is/aaaaaaaa").join("guide.md"),
                "# Changed\n",
            )
            .unwrap();
        }
        let _error = ss_ai_review_workflow::focus_cache::restore_active(&options, false, &clock)
            .unwrap_err();

        let active: serde_json::Value = serde_json::from_slice(
            &fs::read(options.session.join("focus-area-generation.json")).unwrap(),
        )
        .unwrap();
        assert!(active["preparationIdentity"].is_null(), "{case}: {active}");
        let cache_identity: serde_json::Value = serde_json::from_slice(
            &fs::read(options.session.join("focus-area-cache-identity.json")).unwrap(),
        )
        .unwrap();
        assert!(cache_identity["key"].is_null(), "{case}: {cache_identity}");
    }
}

#[test]
#[cfg(any(unix, windows))]
fn configured_aliases_work_and_payload_links_cannot_escape_cache() {
    let fixture = Fixture::new("aliases");
    let clock = TestClock(1_800_000_000);
    fs::create_dir(&fixture.cache).unwrap();
    let aliases = fixture.root.join("aliases");
    fs::create_dir(&aliases).unwrap();
    for (name, target) in [
        ("session", &fixture.session),
        ("input", &fixture.source),
        ("skill", &fixture.skill),
        ("cache", &fixture.cache),
    ] {
        link_directory(target, &aliases.join(name));
    }
    let session = aliases.join("session");
    let input = aliases.join("input");
    let skill = aliases.join("skill");
    let recipe = skill.join("prepare-focus-areas.md");
    let cache = aliases.join("cache");
    let options = CacheOptions {
        session: &session,
        input_directory: &input,
        skill_root: &skill,
        recipe: &recipe,
        cache_directory: &cache,
        generator_profile: "test-model",
        freshness_days: 7,
    };
    let first = restore(&options, false, &clock).unwrap();
    let key = first.key.clone().unwrap();
    publish_generation(options.session, &first, &clock);
    assert_eq!(store(&options, &first, &clock).unwrap().status, "Stored");
    let published = publication_directory(&fixture.session, &clock);
    let original = fs::read(published.join("focus-areas/focus-all.md")).unwrap();
    let focus = fixture.cache.join(&key).join("payload/focus-areas");
    fs::remove_dir_all(&focus).unwrap();
    link_directory(&published.join("focus-areas"), &focus);
    assert_eq!(
        restore(&options, false, &clock).unwrap().reason,
        Some("InvalidEntry")
    );
    assert_eq!(
        fs::read(published.join("focus-areas/focus-all.md")).unwrap(),
        original
    );
}

#[test]
fn unavailable_restore_records_snapshot_for_later_save() {
    let fixture = Fixture::new("unavailable-restore");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    fs::write(&fixture.cache, "not a directory").unwrap();
    let result = restore(&options, false, &clock).unwrap();
    assert_eq!(result.reason, Some("CacheUnavailable"));
    assert!(result.key.is_some());
    assert!(!result.warnings.is_empty());
    publish_generation(options.session, &result, &clock);
    let unavailable = store(&options, &result, &clock).unwrap();
    assert_eq!(unavailable.status, "Bypassed");
    assert_eq!(unavailable.reason, Some("CacheUnavailable"));
    fs::remove_file(&fixture.cache).unwrap();
    assert_eq!(store(&options, &result, &clock).unwrap().status, "Stored");
    assert_eq!(restore(&options, false, &clock).unwrap().status, "Hit");
}

#[test]
fn missing_snapshot_bypasses_and_malformed_inputs_are_errors() {
    let fixture = Fixture::new("missing-snapshot");
    let mut options = fixture.options();
    let clock = TestClock(1_800_000_000);
    assert!(store_with_identity(&options, "not-a-generation", &clock).is_err());
    let first = restore(&options, false, &clock).unwrap();
    fs::remove_file(options.session.join("focus-area-cache-identity.json")).unwrap();
    assert_eq!(
        store(&options, &first, &clock).unwrap().reason,
        Some("SnapshotUnavailable")
    );
    let second = restore(&options, false, &clock).unwrap();
    options.generator_profile = "";
    assert!(restore(&options, false, &clock).is_err());
    options.generator_profile = "test-model";
    assert!(store(&options, &second, &clock).is_err());
    fs::remove_file(options.input_directory.join("external/test/rules.md")).unwrap();
    assert!(restore(&options, false, &clock).is_err());
    fs::write(
        options.input_directory.join("external/test/rules.md"),
        "rules",
    )
    .unwrap();
    let current = restore(&options, false, &clock).unwrap();
    fs::write(
        options.session.join("focus-area-cache-identity.json"),
        r#"{"schemaVersion":2}"#,
    )
    .unwrap();
    assert!(store(&options, &current, &clock).is_err());
}

#[test]
fn session_local_cache_directory_is_rejected_before_restore_mutation() {
    let fixture = Fixture::new("session-cache-boundary");
    let mut options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let snapshot = snapshot(options.session, &clock);
    let generation = options.session.join("focus-area-generation.json");
    let before = fs::read(&generation).unwrap_or_default();
    let local_cache = options.session.join("cache");
    options.cache_directory = &local_cache;
    let error = restore_with_snapshot(&options, false, &snapshot, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&generation).unwrap_or_default(), before);
    assert!(!local_cache.exists());
}

#[test]
fn unresolved_cache_parent_component_cannot_enter_session_state() {
    let fixture = Fixture::new("session-cache-parent-component");
    let mut options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let snapshot = snapshot(options.session, &clock);
    let generation = options.session.join("focus-area-generation.json");
    let before = fs::read(&generation).unwrap_or_default();
    let local_cache = fixture
        .root
        .join("nonexistent")
        .join("..")
        .join("session")
        .join("cache");
    options.cache_directory = &local_cache;

    let error = restore_with_snapshot(&options, false, &snapshot, &clock).unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert_eq!(fs::read(&generation).unwrap_or_default(), before);
    assert!(!options.session.join("cache").exists());
}

#[test]
fn unmanaged_focus_area_revision_root_is_rejected() {
    let fixture = Fixture::new("unmanaged-focus-root");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let snapshot = snapshot(options.session, &clock);
    fs::create_dir(options.session.join("fa")).unwrap();
    fs::create_dir(options.session.join("fa/legacy")).unwrap();
    let error = restore_with_snapshot(&options, false, &snapshot, &clock).unwrap_err();
    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
}

#[cfg(windows)]
#[test]
fn cache_restore_tolerates_open_publication_and_restore_directory_handles() {
    for watcher in [false, true] {
        let fixture = Fixture::new(if watcher {
            "watcher-handles"
        } else {
            "deny-delete-handles"
        });
        let options = fixture.options();
        let clock = TestClock(1_800_000_000);
        let first = restore(&options, false, &clock).unwrap();
        publish_generation(options.session, &first, &clock);
        store(&options, &first, &clock).unwrap();
        let generated = publication_directory(options.session, &clock);
        let hit = restore(&options, false, &clock).unwrap();
        assert_eq!(hit.status, "Hit");
        let restored = publication_directory(options.session, &clock);
        let _session = open_directory_handle(options.session, watcher);
        let _focus_root = open_directory_handle(&options.session.join("fa"), watcher);
        let _generated = open_directory_handle(&generated, watcher);
        let _restored = open_directory_handle(&restored, watcher);
        let repeated = restore(&options, false, &clock).unwrap();
        assert_eq!(repeated.status, "Hit");
    }
}

#[test]
fn restore_preserves_a_partial_copy_revision_and_all_existing_directory_identities() {
    let fixture = Fixture::new("partial-copy-recovery");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    publish_generation(options.session, &first, &clock);
    assert_eq!(store(&options, &first, &clock).unwrap().status, "Stored");
    let partial = options.session.join("fa/c-deadbeef");
    fs::create_dir(&partial).unwrap();
    fs::create_dir(partial.join("instruction-set-raw")).unwrap();
    fs::write(
        partial.join("instruction-set-raw/partial.md"),
        "copied before interruption",
    )
    .unwrap();
    let focus_root = options.session.join("fa");
    let identities = directory_identities(&focus_root);

    let restored = restore(&options, false, &clock).unwrap();

    assert_eq!(restored.status, "Hit");
    assert_eq!(
        fs::read_to_string(partial.join("instruction-set-raw/partial.md")).unwrap(),
        "copied before interruption"
    );
    assert_directory_identities_preserved(&focus_root, &identities);
}

#[test]
fn maintenance_failure_is_recorded_without_invalidating_store() {
    let fixture = Fixture::new("maintenance-warning");
    let options = fixture.options();
    let clock = TestClock(1_800_000_000);
    let first = restore(&options, false, &clock).unwrap();
    publish_generation(options.session, &first, &clock);
    fs::create_dir(options.cache_directory.join(".locks/maintenance.lock")).unwrap();
    let result = store(&options, &first, &clock).unwrap();
    assert_eq!(result.status, "Stored");
    assert!(!result.warnings.is_empty());
    let diagnostics: serde_json::Value = serde_json::from_slice(
        &fs::read(options.session.join("focus-area-cache-diagnostics.json")).unwrap(),
    )
    .unwrap();
    assert!(!diagnostics["storeWarnings"].as_array().unwrap().is_empty());
}

/// Reconstructs the build selection independently to check the embedded identity.
fn fingerprint_from_sources(root: &Path, changed_path: Option<&str>) -> String {
    let mut paths: Vec<String> = [
        "Cargo.toml",
        "Cargo.lock",
        "packages/ss-ai/Cargo.toml",
        "packages/ss-ai-review-workflow/Cargo.toml",
        "packages/ss-ai-review-workflow/build.rs",
        "packages/ss-ai-review-context/Cargo.toml",
        "packages/ss-ai-runtime/Cargo.toml",
        "packages/ss-ai-git/Cargo.toml",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for path in [
        "packages/ss-ai/src",
        "packages/ss-ai-review-workflow/src",
        "packages/ss-ai-review-context/src",
        "packages/ss-ai-runtime/src",
        "packages/ss-ai-git/src",
    ] {
        collect_build_sources(root, Path::new(path), "rs", &mut paths);
    }
    collect_build_sources(
        root,
        Path::new("skills/ss-review/schemas"),
        "json",
        &mut paths,
    );
    paths.sort();
    let mut input = Vec::new();
    for value in [
        "ss-ai-focus-generation-build-v1",
        env!("SS_AI_FOCUS_BUILD_TARGET"),
        env!("SS_AI_FOCUS_BUILD_PROFILE"),
    ] {
        append_fingerprint_field(&mut input, value.as_bytes());
    }
    for path in paths {
        append_fingerprint_field(&mut input, path.as_bytes());
        let mut bytes = fs::read(root.join(&path)).unwrap();
        if changed_path == Some(path.as_str()) {
            bytes.push(b'\n');
        }
        append_fingerprint_field(&mut input, &bytes);
    }
    ss_ai_review_context::bytes_hash(&input).to_ascii_lowercase()
}

/// Selects only source and schema files, matching the build contract.
fn collect_build_sources(root: &Path, relative: &Path, extension: &str, paths: &mut Vec<String>) {
    for entry in fs::read_dir(root.join(relative)).unwrap() {
        let entry = entry.unwrap();
        let path = relative.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            collect_build_sources(root, &path, extension, paths);
        } else if kind.is_file() && path.extension().is_some_and(|value| value == extension) {
            paths.push(path.to_str().unwrap().replace('\\', "/"));
        }
    }
}

/// Preserves exact record boundaries in the digest input.
fn append_fingerprint_field(input: &mut Vec<u8>, value: &[u8]) {
    input.extend_from_slice(&(value.len() as u64).to_le_bytes());
    input.extend_from_slice(value);
}

#[test]
fn build_fingerprint_changes_with_source_bytes_not_checkout_path() {
    let package = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = package.parent().unwrap().parent().unwrap();
    let original = fingerprint_from_sources(root, None);
    assert_eq!(generator_build_fingerprint(), original);
    assert_eq!(
        fingerprint_from_sources(&root.join("packages/.."), None),
        original
    );
    let changed = fingerprint_from_sources(
        root,
        Some("packages/ss-ai-review-workflow/src/focus_cache.rs"),
    );
    assert_ne!(changed, original);
}

#[test]
fn report_build_identity_for_child_process() {
    let Some(root) = std::env::var_os("SS_AI_FOCUS_TEST_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let session = root.join("session");
    let input = session.join("is/aaaaaaaa");
    let skill = root.join("skill");
    let recipe = skill.join("prepare-focus-areas.md");
    let cache = root.join("cache");
    let options = CacheOptions {
        session: &session,
        input_directory: &input,
        skill_root: &skill,
        recipe: &recipe,
        cache_directory: &cache,
        generator_profile: "test-model",
        freshness_days: 7,
    };
    let clock = TestClock(1_800_000_000);
    let mut result = restore(&options, false, &clock).unwrap();
    let stored = if std::env::var_os("SS_AI_FOCUS_TEST_STORE").is_some() {
        assert_eq!(result.status, "Miss");
        publish_generation(options.session, &result, &clock);
        let stored = store(&options, &result, &clock).unwrap();
        assert_eq!(stored.status, "Stored");
        result = restore(&options, false, &clock).unwrap();
        Some(stored)
    } else {
        None
    };
    assert_eq!(result.status, "Hit");
    if let Some(stored) = &stored {
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(
                options
                    .cache_directory
                    .join(stored.key.as_deref().unwrap())
                    .join("manifest.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let native_build_count = manifest["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|record| record["path"] == "__generation__/native-build")
            .count();
        println!("FOCUS_TEST_NATIVE_BUILD_COUNT={native_build_count}");
    }
    println!("FOCUS_TEST_STATUS={}", result.status);
    println!("\nFOCUS_TEST_KEY={}", result.key.unwrap());
}

#[test]
#[cfg_attr(miri, ignore = "requires isolated native subprocesses")]
fn copied_and_repackaged_executable_paths_share_cache_identity() {
    let fixture = Fixture::new_exclusive("execution-path");
    let executable = std::env::current_exe().unwrap();
    let executable_name = executable.file_name().unwrap();
    let mut keys = Vec::new();
    for (name, repackage) in [("first", false), ("repackaged", true)] {
        let package = fixture.root.join(name);
        fs::create_dir(&package).unwrap();
        let path = package.join(executable_name);
        fs::copy(&executable, &path).unwrap();
        if repackage {
            // A package-level trailer does not change the build identity embedded
            // by the build script, and therefore must not split cache identity.
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"\0")
                .unwrap();
        }
        let mut command = Command::new(&path);
        command
            .args([
                "--exact",
                "report_build_identity_for_child_process",
                "--nocapture",
            ])
            .env("SS_AI_FOCUS_TEST_ROOT", &fixture.root);
        if name == "first" {
            command.env("SS_AI_FOCUS_TEST_STORE", "1");
        } else {
            command.env_remove("SS_AI_FOCUS_TEST_STORE");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let key = stdout
            .lines()
            .find_map(|line| line.strip_prefix("FOCUS_TEST_KEY="))
            .unwrap();
        assert!(
            stdout.lines().any(|line| line == "FOCUS_TEST_STATUS=Hit"),
            "{stdout}"
        );
        if !repackage {
            assert!(
                stdout
                    .lines()
                    .any(|line| line == "FOCUS_TEST_NATIVE_BUILD_COUNT=1"),
                "{stdout}"
            );
        }
        keys.push(key.to_owned());
    }
    assert_eq!(keys.first(), keys.last());
}
