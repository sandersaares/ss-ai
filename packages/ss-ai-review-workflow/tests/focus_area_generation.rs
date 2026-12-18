//! Exercises generation fencing and publication with real session files.
#![allow(
    clippy::indexing_slicing,
    reason = "The tests construct the JSON shapes they index"
)]
#![allow(
    clippy::create_dir,
    reason = "Reusing an existing fixture directory must fail"
)]
#![allow(
    clippy::assertions_on_result_states,
    reason = "Some tests only need to verify that an operation is rejected"
)]

use std::collections::BTreeMap;
use std::fs;
#[cfg(windows)]
use std::fs::OpenOptions;
use std::num::NonZeroUsize;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use same_file::Handle;
use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_review_workflow::focus_area_expansion::{
    Operation, ReferenceInput, ReferenceResult, update,
};
use ss_ai_review_workflow::focus_area_generation::{
    active_focus_area_directory, begin, bind_restore_locked, bind_snapshot_locked,
    invalidate_locked, invalidate_ready_locked, invalidate_snapshot_locked, is_managed_locked,
    publish, record_confirmed_miss_locked, reopen_expansion, validate_published_locked,
    verify_preparation_locked, verify_ready_locked, verify_snapshot_locked,
};
use ss_ai_review_workflow::focus_area_map::{MapOperation, assemble, update as update_map};
use ss_ai_review_workflow::focus_area_verify::{
    InspectMode, InspectOptions, VerificationOperation, VerificationOptions, inspect,
    update_verification,
};
use ss_ai_review_workflow::review_test_support;
use ss_ai_runtime::{Clock, LockMode, ResourceLock};
use tempfile::{Builder, TempDir};

/// Unexpected contention fails immediately rather than sleeping.
struct TestClock;

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp::MIN
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Unexpected contention in an isolated fixture")
    }
}

/// Keeps the generated session in an OS-managed temporary directory outside the checkout.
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
            .prefix("ss-ai-focus-area-generation-")
            .tempdir()
            .unwrap();
        let root = directory.path().to_owned();
        fs::create_dir_all(root.join("is/aaaaaaaa")).unwrap();
        fs::write(root.join("is/aaaaaaaa/guide.md"), "# Rule\nKeep it.\n").unwrap();
        Self(root, directory)
    }

    #[cfg(any(unix, windows))]
    fn link_directory(target: &Path, link: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(target, link).unwrap();
        }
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

    #[cfg(any(unix, windows))]
    fn remove_directory_link(link: &Path) {
        #[cfg(unix)]
        fs::remove_file(link).unwrap();
        #[cfg(windows)]
        fs::remove_dir(link).unwrap();
    }

    /// Simulates a successful snapshot and restore under the shared lock.
    fn prepare_identity(&self) -> (String, String) {
        let clock = TestClock;
        let _lock = ResourceLock::open(
            &self.0.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        invalidate_locked(&self.0, &clock).unwrap();
        invalidate_snapshot_locked(&self.0, &clock).unwrap();
        let snapshot = bind_snapshot_locked(
            &self.0,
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
                    "sourceDirectory": fs::canonicalize(self.0.join("is/aaaaaaaa")).unwrap(),
                    "mode": "UserInstructionsOnly",
                    "roots": [],
                    "externalFileCount": 0,
                    "repositoryFileCount": 0
                }))?)
            },
        )
        .unwrap();
        let identity =
            bind_restore_locked(&self.0, &self.0.join("is/aaaaaaaa"), None, &clock).unwrap();
        record_confirmed_miss_locked(&self.0, &identity, &clock).unwrap();
        (snapshot, identity)
    }
}

/// Produces a complete generation through the production authoring APIs.
fn assemble_generation(session: &Path, generation_id: &str) {
    let clock = TestClock;
    update(session, Operation::Initialize, &clock).unwrap();
    update(session, Operation::Finalize, &clock).unwrap();
    let span = |root| json!({"root":root,"path":"guide.md","startLine":1,"endLine":2});
    let map = json!({"schemaVersion":2,"categories":[{"id":"rules","title":"Rules"}],
        "chapters":[{"id":"rule","categoryId":"rules","content":span("instruction-set-raw"),
            "sources":[span("instruction-set-source")],"applicability":[{
                "effectiveScope":"No explicit restriction; interpret the guideline in context.",
                "declarations":[],"origins":[],"uncertainties":[]}]}]});
    let path = session.join("focus-area-map.json");
    update_map(
        session,
        &path,
        MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &clock,
    )
    .unwrap();
    let assembled = assemble(session, &path, &clock).unwrap();
    let inspection = inspect(
        session,
        InspectOptions {
            map_path: &path,
            mode: InspectMode::Chapters,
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
                "defects": [],
                "adjudication": null
            })
        })
        .collect();
    update_verification(
        session,
        VerificationOperation::Record(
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
        VerificationOptions {
            map_path: &path,
            generation_id: Some(generation_id),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap();
    assert_eq!(assembled["mapSha256"].as_str().unwrap().len(), 64);
}

#[cfg(windows)]
fn open_directory_handle(path: &Path, watcher: bool) -> fs::File {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    OpenOptions::new()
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

/// Resolves the committed generation-local assembly selected by production.
fn assembly_directory(session: &Path) -> PathBuf {
    let current: Value =
        serde_json::from_slice(&fs::read(session.join("assembly-current.json")).unwrap()).unwrap();
    session.join(current["assemblyRelativeDir"].as_str().unwrap())
}

/// Captures every existing directory's stable identity under one managed root.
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

/// Proves recovery neither renamed nor deleted directories already present.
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

#[test]
fn stale_workers_cannot_publish_after_an_overlapping_generation() {
    let fixture = Fixture::new();
    let (_, identity_a) = fixture.prepare_identity();
    let a = begin(&fixture.0, &identity_a, &TestClock).unwrap();
    assemble_generation(Path::new(&a.session_state), &a.generation_id);

    // Both versions have the same valid spans, so span validation cannot fence A.
    fs::write(
        fixture.0.join("is/aaaaaaaa/guide.md"),
        "# Rule\nChange it.\n",
    )
    .unwrap();
    let (_, identity_b) = fixture.prepare_identity();
    let b = begin(&fixture.0, &identity_b, &TestClock).unwrap();
    assemble_generation(Path::new(&b.session_state), &b.generation_id);
    publish(&fixture.0, &b.generation_id, &TestClock).unwrap();
    let focus_directory = active_focus_area_directory(&fixture.0, &TestClock).unwrap();
    let before = fs::read(focus_directory.join("focus-rules.md")).unwrap();
    assert!(String::from_utf8_lossy(&before).contains("Change it."));
    let _error = publish(&fixture.0, &a.generation_id, &TestClock).unwrap_err();

    assert_eq!(
        before,
        fs::read(focus_directory.join("focus-rules.md")).unwrap()
    );
    assert!(begin(&fixture.0, &identity_a, &TestClock).is_err());
    {
        let _operation = ResourceLock::open(
            &fixture.0.join("focus-area-cache-operation"),
            LockMode::Shared,
            &TestClock,
        )
        .unwrap();
        let _artifacts = ResourceLock::open(
            &fixture.0.join("focus-areas"),
            LockMode::Exclusive,
            &TestClock,
        )
        .unwrap();
        assert!(verify_ready_locked(&fixture.0, &identity_b, &TestClock).unwrap());
        assert!(!verify_ready_locked(&fixture.0, &identity_a, &TestClock).unwrap());
        fs::write(focus_directory.join("focus-rules.md"), "changed").unwrap();
        assert!(!verify_ready_locked(&fixture.0, &identity_b, &TestClock).unwrap());
        fs::write(focus_directory.join("focus-rules.md"), &before).unwrap();
        assert!(verify_ready_locked(&fixture.0, &identity_b, &TestClock).unwrap());
        assert!(invalidate_ready_locked(&fixture.0, &identity_a, &TestClock).is_err());
        _ = invalidate_ready_locked(&fixture.0, &identity_b, &TestClock).unwrap();
        assert!(!verify_ready_locked(&fixture.0, &identity_b, &TestClock).unwrap());
        assert!(verify_preparation_locked(&fixture.0, &identity_b, &TestClock).unwrap());
    }
}

#[cfg(any(unix, windows))]
#[test]
fn assembly_canonicalizes_preparation_alias_before_storing_paths() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let preparation = Path::new(&generation.session_state);
    let alias = fixture.0.join("preparation-alias");
    Fixture::link_directory(preparation, &alias);

    assemble_generation(&alias, &generation.generation_id);
    publish(&fixture.0, &generation.generation_id, &TestClock).unwrap();

    let current: Value =
        serde_json::from_slice(&fs::read(preparation.join("assembly-current.json")).unwrap())
            .unwrap();
    let canonical = fs::canonicalize(preparation).unwrap();
    assert!(Path::new(current["focusAreaDirectory"].as_str().unwrap()).starts_with(&canonical));
    assert!(Path::new(current["categoriesPath"].as_str().unwrap()).starts_with(&canonical));
    active_focus_area_directory(&fixture.0, &TestClock).unwrap();
    Fixture::remove_directory_link(&alias);
}

#[test]
fn active_preparation_verification_releases_generation_transaction_before_reentry() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    assemble_generation(
        Path::new(&generation.session_state),
        &generation.generation_id,
    );
    publish(&fixture.0, &generation.generation_id, &TestClock).unwrap();
    let focus = active_focus_area_directory(&fixture.0, &TestClock).unwrap();
    let source = fixture.0.join("is/aaaaaaaa/guide.md");
    let inventory = fixture.0.join("inventory.json");
    fs::write(
        &inventory,
        serde_json::to_vec(&json!([{
            "path": source,
            "sizeBytes": fs::metadata(&source).unwrap().len(),
            "change": "modified"
        }]))
        .unwrap(),
    )
    .unwrap();
    let groups = fixture.0.join("groups.json");
    fs::write(
        &groups,
        serde_json::to_vec(&json!([{
            "groupId": "group-1",
            "files": [{
                "path": source,
                "sizeBytes": fs::metadata(&source).unwrap().len(),
                "change": "modified"
            }]
        }]))
        .unwrap(),
    )
    .unwrap();

    review_test_support::create_review_work(
        &inventory,
        &groups,
        &focus,
        &fixture.0.join("review-work"),
        Some(&fixture.0),
        Some(&fixture.0.join("artifacts")),
        NonZeroUsize::MIN,
        &TestClock,
    )
    .unwrap();
}

#[test]
fn publication_rejects_changed_sources_and_unverified_documents() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let preparation = Path::new(&generation.session_state);
    assemble_generation(preparation, &generation.generation_id);
    fs::write(fixture.0.join("is/aaaaaaaa/guide.md"), "# Rule\nChanged.\n").unwrap();
    assert!(publish(&fixture.0, &generation.generation_id, &TestClock).is_err());
    fs::write(fixture.0.join("is/aaaaaaaa/guide.md"), "# Rule\nKeep it.\n").unwrap();
    fs::write(
        assembly_directory(preparation).join("focus-areas/focus-rules.md"),
        "unexpected",
    )
    .unwrap();
    assert!(publish(&fixture.0, &generation.generation_id, &TestClock).is_err());
    assert!(
        fs::read_dir(fixture.0.join("fa"))
            .unwrap()
            .map(Result::unwrap)
            .all(|entry| !entry.file_name().to_string_lossy().starts_with("p-"))
    );
}

#[test]
fn publication_rejects_invalid_scope_verification() {
    for defect in [
        "missing-file",
        "missing-verdict",
        "missing-map-digest",
        "missing-outputs-digest",
        "stale-generation",
        "wrong-map",
        "empty-map-digest",
        "uppercase-map-digest",
        "needs-repair",
        "omissions",
        "empty-summary",
    ] {
        let fixture = Fixture::new();
        let (_, identity) = fixture.prepare_identity();
        let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
        let preparation = Path::new(&generation.session_state);
        assemble_generation(preparation, &generation.generation_id);
        let verification_path = preparation.join("scope-verification.json");
        let mut verification: Value =
            serde_json::from_slice(&fs::read(&verification_path).unwrap()).unwrap();
        match defect {
            "missing-file" => {
                fs::remove_file(&verification_path).unwrap();
            }

            "missing-verdict" => {
                verification.as_object_mut().unwrap().remove("verdict");
            }
            "missing-map-digest" => {
                verification.as_object_mut().unwrap().remove("mapSha256");
            }
            "missing-outputs-digest" => {
                verification
                    .as_object_mut()
                    .unwrap()
                    .remove("outputsSha256");
            }
            "stale-generation" => {
                verification["generationId"] = json!("generation-stale");
            }
            "wrong-map" => {
                let wrong_map = preparation.join("wrong-map.json");
                fs::write(&wrong_map, "{}").unwrap();
                verification["mapPath"] = json!(wrong_map);
            }
            "empty-map-digest" => {
                verification["mapSha256"] = json!("");
            }
            "uppercase-map-digest" => {
                verification["mapSha256"] = json!("A".repeat(64));
            }
            "needs-repair" => {
                verification["verdict"] = json!("needsRepair");
            }
            "omissions" => {
                verification["omissions"] = json!(["Missing inherited scope."]);
            }
            "empty-summary" => {
                verification["summary"] = json!(" \n ");
            }
            _ => unreachable!(),
        }
        if defect != "missing-file" {
            fs::write(
                verification_path,
                serde_json::to_vec(&verification).unwrap(),
            )
            .unwrap();
        }

        assert!(
            publish(&fixture.0, &generation.generation_id, &TestClock).is_err(),
            "{defect}"
        );
    }
}

#[test]
fn sealed_generation_rejects_late_mutations_without_parent_session_locking() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let preparation = Path::new(&generation.session_state);
    assemble_generation(preparation, &generation.generation_id);
    publish(&fixture.0, &generation.generation_id, &TestClock).unwrap();

    let _parent_operation = ResourceLock::open(
        &fixture.0.join("focus-area-cache-operation"),
        LockMode::Exclusive,
        &TestClock,
    )
    .unwrap();
    let expansion_error = update(preparation, Operation::Read(None), &TestClock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&expansion_error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
    let map_error = assemble(
        preparation,
        &preparation.join("focus-area-map.json"),
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&map_error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
}

#[test]
fn begin_supersedes_a_post_seal_interrupted_publication_without_replacing_directories() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let preparation = Path::new(&generation.session_state);
    assemble_generation(preparation, &generation.generation_id);
    let revision_id = "p-deadbeef";
    fs::write(
        preparation.join("generation-seal.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "generationId": generation.generation_id,
            "sealed": true,
            "publicationRevisionId": revision_id
        }))
        .unwrap(),
    )
    .unwrap();
    let partial = fixture.0.join("fa").join(revision_id);
    fs::create_dir(&partial).unwrap();
    fs::create_dir(partial.join("focus-areas")).unwrap();
    fs::write(
        partial.join("focus-areas/partial.md"),
        "copied before interruption",
    )
    .unwrap();
    let focus_root = fixture.0.join("fa");
    let identities = directory_identities(&focus_root);
    let seal = fs::read(preparation.join("generation-seal.json")).unwrap();

    let replacement = begin(&fixture.0, &identity, &TestClock).unwrap();

    assert_ne!(replacement.generation_id, generation.generation_id);
    assert_eq!(
        fs::read(preparation.join("generation-seal.json")).unwrap(),
        seal
    );
    assert_eq!(
        fs::read_to_string(partial.join("focus-areas/partial.md")).unwrap(),
        "copied before interruption"
    );
    assert_directory_identities_preserved(&focus_root, &identities);
    assert!(begin(&fixture.0, &identity, &TestClock).is_err());
}

#[test]
fn map_paths_cannot_cross_into_parent_session_revisions_or_pointer_locks() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let preparation = Path::new(&generation.session_state);
    let reserved = [
        fixture.0.join("is/other/map.json"),
        fixture.0.join("fa/p-deadbeef/map.json"),
        preparation.join("a-deadbeef/map.json"),
        fixture.0.join("focus-area-generation.json"),
        fixture.0.join("focus-area-generation.json.lock"),
        preparation.join("assembly-current.json"),
        preparation.join("assembly-current.json/map.json"),
        preparation.join("generation-seal.json/map.json"),
        preparation.join("generation-seal.json.lock"),
        preparation.join("focus-area-source-identity.json"),
        preparation.join("focus-area-source-identity.json.lock"),
    ];
    for path in reserved {
        let error = update_map(
            preparation,
            &path,
            MapOperation::Append(
                serde_json::to_vec(&json!({
                    "schemaVersion": 2,
                    "categories": [],
                    "chapters": []
                }))
                .unwrap(),
            ),
            &TestClock,
        )
        .unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput,
            "{}",
            path.display()
        );
    }
}

#[test]
fn worker_map_names_resembling_assembly_revisions_are_allowed() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let preparation = Path::new(&generation.session_state);
    assemble_generation(preparation, &generation.generation_id);
    let map_path = preparation.join("a-map.json");
    let existing_map = fs::read(preparation.join("focus-area-map.json")).unwrap();

    update_map(
        preparation,
        &map_path,
        MapOperation::Append(existing_map),
        &TestClock,
    )
    .unwrap();

    assert!(map_path.is_file());
}

#[test]
fn assembly_revalidates_an_existing_pointer_before_allocating_a_revision() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let preparation = Path::new(&generation.session_state);
    assemble_generation(preparation, &generation.generation_id);
    let pointer = preparation.join("assembly-current.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&pointer).unwrap()).unwrap();
    record["schemaVersion"] = json!(2);
    let incompatible = serde_json::to_vec(&record).unwrap();
    fs::write(&pointer, &incompatible).unwrap();
    let assembly_count = fs::read_dir(preparation)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("a-"))
        .count();

    assert!(
        assemble(
            preparation,
            &preparation.join("focus-area-map.json"),
            &TestClock
        )
        .is_err()
    );
    assert_eq!(fs::read(pointer).unwrap(), incompatible);
    assert_eq!(
        fs::read_dir(preparation)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("a-"))
            .count(),
        assembly_count
    );
}

#[test]
fn uncommitted_assembly_revision_does_not_replace_committed_output() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let preparation = Path::new(&generation.session_state);
    assemble_generation(preparation, &generation.generation_id);
    let current_before = fs::read(preparation.join("assembly-current.json")).unwrap();
    let orphan = preparation.join("a-deadbeef");
    fs::create_dir(&orphan).unwrap();
    fs::write(orphan.join("instruction-set-categories.md"), "orphan").unwrap();
    publish(&fixture.0, &generation.generation_id, &TestClock).unwrap();
    let publication_orphan = fixture.0.join("fa/p-deadbeef/focus-areas");
    fs::create_dir_all(&publication_orphan).unwrap();
    fs::write(publication_orphan.join("focus-orphan.md"), "uncommitted").unwrap();
    assert_eq!(
        fs::read(preparation.join("assembly-current.json")).unwrap(),
        current_before
    );
    let published = active_focus_area_directory(&fixture.0, &TestClock).unwrap();
    assert!(
        fs::read_to_string(published.join("focus-rules.md"))
            .unwrap()
            .contains("Keep it.")
    );
}

#[cfg(windows)]
#[test]
fn generation_publication_and_reassembly_tolerate_open_directory_handles() {
    for watcher in [false, true] {
        let fixture = Fixture::new();
        let (_, identity) = fixture.prepare_identity();
        let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
        let preparation = Path::new(&generation.session_state);
        assemble_generation(preparation, &generation.generation_id);
        let assembly = assembly_directory(preparation);
        let _session = open_directory_handle(&fixture.0, watcher);
        let _focus_root = open_directory_handle(&fixture.0.join("fa"), watcher);
        let _generation = open_directory_handle(preparation, watcher);
        let _assembly = open_directory_handle(&assembly, watcher);
        publish(&fixture.0, &generation.generation_id, &TestClock).unwrap();
        let published = active_focus_area_directory(&fixture.0, &TestClock)
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let _publication = open_directory_handle(&published, watcher);
        let (_, next_identity) = fixture.prepare_identity();
        let next_generation = begin(&fixture.0, &next_identity, &TestClock).unwrap();
        let next_preparation = Path::new(&next_generation.session_state);
        assemble_generation(next_preparation, &next_generation.generation_id);
        publish(&fixture.0, &next_generation.generation_id, &TestClock).unwrap();

        let fixture = Fixture::new();
        let (_, identity) = fixture.prepare_identity();
        let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
        let preparation = Path::new(&generation.session_state);
        assemble_generation(preparation, &generation.generation_id);
        let assembly = assembly_directory(preparation);
        let _session = open_directory_handle(&fixture.0, watcher);
        let _focus_root = open_directory_handle(&fixture.0.join("fa"), watcher);
        let _generation = open_directory_handle(preparation, watcher);
        let _assembly = open_directory_handle(&assembly, watcher);
        assemble(
            preparation,
            &preparation.join("focus-area-map.json"),
            &TestClock,
        )
        .unwrap();
    }
}

#[test]
fn publication_rejects_scope_verification_after_map_mutation() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let preparation = Path::new(&generation.session_state);
    assemble_generation(preparation, &generation.generation_id);

    let map_path = preparation.join("focus-area-map.json");
    let mut replacement: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    replacement["chapters"][0]["applicability"][0]["effectiveScope"] =
        json!("Applies only while authoring repository guidance.");
    update_map(
        preparation,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&replacement).unwrap(),
            remove_chapter_ids: Vec::new(),
        },
        &TestClock,
    )
    .unwrap();
    assemble(preparation, &map_path, &TestClock).unwrap();

    let error = publish(&fixture.0, &generation.generation_id, &TestClock).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Scope verification mapSha256 does not match")
    );
}

#[test]
fn publication_rejects_scope_verification_after_rendered_output_mutation() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let preparation = Path::new(&generation.session_state);
    update(preparation, Operation::Initialize, &TestClock).unwrap();
    let raw_path = preparation.join("instruction-set-raw/expanded.md");
    fs::write(&raw_path, "# Rule\nKeep it.\n").unwrap();
    let reference = serde_json::from_value::<ReferenceInput>(json!({
        "id": "expanded",
        "uri": "https://example.invalid/expanded",
        "referrers": [{
            "parentId": null,
            "source": {
                "root": "instruction-set-source",
                "path": "guide.md",
                "startLine": 1,
                "endLine": 2
            },
            "scope": "all",
            "declarations": []
        }]
    }))
    .unwrap();
    update(preparation, Operation::Register(reference), &TestClock).unwrap();
    update(
        preparation,
        Operation::Complete(ReferenceResult {
            reference_id: "expanded".into(),
            outputs: vec!["expanded.md".into()],
            error: None,
        }),
        &TestClock,
    )
    .unwrap();
    update(preparation, Operation::Finalize, &TestClock).unwrap();
    let span = |root, path| json!({"root":root,"path":path,"startLine":1,"endLine":2});
    let applicability = json!({
        "effectiveScope": "No explicit restriction; interpret the guideline in context.",
        "declarations": [],
        "origins": [],
        "uncertainties": []
    });
    let map = json!({
        "schemaVersion": 2,
        "categories": [{"id":"rules","title":"Rules"}],
        "chapters": [
            {
                "id":"direct",
                "categoryId":"rules",
                "content":span("instruction-set-raw","guide.md"),
                "sources":[span("instruction-set-source","guide.md")],
                "applicability":[applicability]
            },
            {
                "id":"expanded",
                "categoryId":"rules",
                "content":span("instruction-set-raw","expanded.md"),
                "sources":[span("instruction-set-raw","expanded.md")],
                "applicability":[{
                    "effectiveScope":"all",
                    "declarations":[],
                    "origins":["https://example.invalid/expanded"],
                    "uncertainties":[]
                }]
            }
        ]
    });
    let map_path = preparation.join("focus-area-map.json");
    update_map(
        preparation,
        &map_path,
        MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &TestClock,
    )
    .unwrap();
    let assembled = assemble(preparation, &map_path, &TestClock).unwrap();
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
        &TestClock,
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
                "defects": [],
                "adjudication": null
            })
        })
        .collect();
    update_verification(
        preparation,
        VerificationOperation::Record(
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
        VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&generation.generation_id),
            after: None,
            limit: NonZeroUsize::new(10).unwrap(),
        },
        &TestClock,
    )
    .unwrap();

    fs::write(&raw_path, "# Rule\nAlter it.\n").unwrap();
    assemble(preparation, &map_path, &TestClock).unwrap();

    let verification: Value =
        serde_json::from_slice(&fs::read(preparation.join("scope-verification.json")).unwrap())
            .unwrap();
    assert_eq!(
        bytes_hash(&fs::read(&map_path).unwrap()).to_ascii_lowercase(),
        verification["mapSha256"].as_str().unwrap()
    );
    let error = publish(&fixture.0, &generation.generation_id, &TestClock).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Scope verification outputsSha256 does not match"),
        "{error}"
    );
}

#[test]
fn source_and_restore_identities_are_distinct_and_not_reused() {
    let fixture = Fixture::new();
    let (snapshot, first) = fixture.prepare_identity();
    let _lock = ResourceLock::open(
        &fixture.0.join("focus-area-cache-operation"),
        LockMode::Exclusive,
        &TestClock,
    )
    .unwrap();
    assert!(verify_snapshot_locked(&fixture.0, &snapshot, &TestClock).unwrap());
    invalidate_locked(&fixture.0, &TestClock).unwrap();
    let second =
        bind_restore_locked(&fixture.0, &fixture.0.join("is/aaaaaaaa"), None, &TestClock).unwrap();
    record_confirmed_miss_locked(&fixture.0, &second, &TestClock).unwrap();
    assert_ne!(first, second);
    assert!(verify_snapshot_locked(&fixture.0, &snapshot, &TestClock).unwrap());
    assert!(!verify_preparation_locked(&fixture.0, &first, &TestClock).unwrap());
    assert!(verify_preparation_locked(&fixture.0, &second, &TestClock).unwrap());
    invalidate_snapshot_locked(&fixture.0, &TestClock).unwrap();
    fs::create_dir(fixture.0.join("is/bbbbbbbb")).unwrap();
    fs::write(fixture.0.join("is/bbbbbbbb/guide.md"), "# Rule\nKeep it.\n").unwrap();
    let next_snapshot = bind_snapshot_locked(
        &fixture.0,
        "bbbbbbbb",
        "is/bbbbbbbb",
        &[],
        None,
        &TestClock,
        |identity| {
            Ok(serde_json::to_vec(&json!({
                "schemaVersion": 2,
                "snapshotIdentity": identity,
                "revisionId": "bbbbbbbb",
                "sourceRelativeDir": "is/bbbbbbbb",
                "sourceDirectory": fs::canonicalize(fixture.0.join("is/bbbbbbbb")).unwrap(),
                "mode": "UserInstructionsOnly",
                "roots": [],
                "externalFileCount": 0,
                "repositoryFileCount": 0
            }))?)
        },
    )
    .unwrap();
    assert_ne!(snapshot, next_snapshot);
    assert!(!verify_snapshot_locked(&fixture.0, &snapshot, &TestClock).unwrap());
    assert!(
        !validate_published_locked(
            &fixture.0,
            &fixture.0.join("is/aaaaaaaa"),
            "unbound-key",
            &TestClock,
        )
        .unwrap()
    );
}

#[test]
fn delayed_begin_cannot_adopt_an_identical_new_restore() {
    let fixture = Fixture::new();
    let (_, first) = fixture.prepare_identity();
    let (_, second) = fixture.prepare_identity();
    assert_ne!(first, second);
    assert!(begin(&fixture.0, &first, &TestClock).is_err());
    assert!(begin(&fixture.0, &second, &TestClock).is_ok());
}

#[test]
fn begin_unlocks_only_after_the_restore_miss_is_durably_confirmed() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let path = fixture.0.join("focus-area-generation.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();

    record["restoreStatus"] = json!("pending");
    record["generationId"] = Value::Null;
    record["hitReceipt"] = Value::Null;
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let error = begin(&fixture.0, &identity, &TestClock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );

    record["restoreStatus"] = json!("hit");
    record["hitReceipt"] = json!("0".repeat(64));
    record["publicationRevisionId"] = json!("c-01234567");
    record["publicationRelativeDir"] = json!("fa/c-01234567");
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let error = begin(&fixture.0, &identity, &TestClock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );

    record["restoreStatus"] = json!("pending");
    record["hitReceipt"] = Value::Null;
    record["publicationRevisionId"] = Value::Null;
    record["publicationRelativeDir"] = Value::Null;
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    record_confirmed_miss_locked(&fixture.0, &identity, &TestClock).unwrap();
    begin(&fixture.0, &identity, &TestClock).unwrap();
}

#[test]
fn stale_preparation_identity_cannot_begin_a_newer_confirmed_restore() {
    let fixture = Fixture::new();
    let (_, stale) = fixture.prepare_identity();
    let (_, current) = fixture.prepare_identity();
    let error = begin(&fixture.0, &stale, &TestClock).unwrap_err();
    assert_ne!(stale, current);
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
    assert!(begin(&fixture.0, &current, &TestClock).is_ok());
}

#[test]
fn incompatible_preparation_schemas_are_rejected_without_mutation() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation_path = fixture.0.join("focus-area-generation.json");
    let mut generation: Value =
        serde_json::from_slice(&fs::read(&generation_path).unwrap()).unwrap();
    generation["schemaVersion"] = json!(2);
    let incompatible_generation = serde_json::to_vec(&generation).unwrap();
    fs::write(&generation_path, &incompatible_generation).unwrap();
    assert!(begin(&fixture.0, &identity, &TestClock).is_err());
    assert_eq!(fs::read(&generation_path).unwrap(), incompatible_generation);

    generation["schemaVersion"] = json!(3);
    let compatible_generation = serde_json::to_vec(&generation).unwrap();
    fs::write(&generation_path, &compatible_generation).unwrap();
    let snapshot_path = fixture.0.join("focus-area-source-identity.json");
    let mut snapshot: Value = serde_json::from_slice(&fs::read(&snapshot_path).unwrap()).unwrap();
    snapshot["schemaVersion"] = json!(2);
    let incompatible_snapshot = serde_json::to_vec(&snapshot).unwrap();
    fs::write(&snapshot_path, &incompatible_snapshot).unwrap();
    assert!(
        verify_snapshot_locked(
            &fixture.0,
            snapshot["identity"].as_str().unwrap(),
            &TestClock
        )
        .is_err()
    );
    assert_eq!(fs::read(&snapshot_path).unwrap(), incompatible_snapshot);
    assert!(begin(&fixture.0, &identity, &TestClock).is_err());
    assert_eq!(fs::read(&generation_path).unwrap(), compatible_generation);
}

#[test]
fn snapshot_identity_rejects_relative_source_root_paths() {
    let fixture = Fixture::new();
    let (snapshot, _) = fixture.prepare_identity();
    let path = fixture.0.join("focus-area-source-identity.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["roots"] = json!([{
        "path": "relative/instructions",
        "prefix": "external/example",
        "fileCount": 0
    }]);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();

    assert!(verify_snapshot_locked(&fixture.0, &snapshot, &TestClock).is_err());
}

#[test]
fn snapshot_identity_rejects_duplicate_source_prefixes() {
    let fixture = Fixture::new();
    let (snapshot, _) = fixture.prepare_identity();
    let path = fixture.0.join("focus-area-source-identity.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let root = json!({
        "path": fixture.0.join("instructions"),
        "prefix": "external/example",
        "fileCount": 0
    });
    record["roots"] = json!([root.clone(), root]);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();

    assert!(verify_snapshot_locked(&fixture.0, &snapshot, &TestClock).is_err());
}

#[test]
fn snapshot_identity_rejects_unmapped_external_sources() {
    let fixture = Fixture::new();
    let (snapshot, _) = fixture.prepare_identity();
    let external = fixture.0.join("is/aaaaaaaa/external/unmapped");
    fs::create_dir_all(&external).unwrap();
    fs::write(external.join("rules.instructions.md"), "rules").unwrap();

    assert!(verify_snapshot_locked(&fixture.0, &snapshot, &TestClock).is_err());
}

#[test]
fn snapshot_identity_rejects_user_root_file_count_mismatches() {
    let fixture = Fixture::new();
    let (snapshot, _) = fixture.prepare_identity();
    let materialized = fixture.0.join("is/aaaaaaaa/external/user-instructions");
    fs::create_dir_all(&materialized).unwrap();
    fs::write(materialized.join("rules.md"), "rules").unwrap();
    let path = fixture.0.join("focus-area-source-identity.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();

    for file_count in [0, 2] {
        record["roots"] = json!([{
            "path": fixture.0.join("user-instructions"),
            "prefix": "external/user-instructions",
            "fileCount": file_count
        }]);
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();

        let error = verify_snapshot_locked(&fixture.0, &snapshot, &TestClock).unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
    }
}

#[test]
fn snapshot_identity_rejects_repository_root_file_count_mismatches() {
    let fixture = Fixture::new();
    let (snapshot, _) = fixture.prepare_identity();
    let materialized = fixture.0.join("is/aaaaaaaa/review-repository/repository");
    fs::create_dir_all(&materialized).unwrap();
    fs::write(materialized.join("rules.md"), "rules").unwrap();
    let path = fixture.0.join("focus-area-source-identity.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();

    for file_count in [0, 2] {
        record["repositoryRoot"] = json!({
            "path": fixture.0.join("repository"),
            "prefix": "review-repository/repository",
            "fileCount": file_count
        });
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();

        let error = verify_snapshot_locked(&fixture.0, &snapshot, &TestClock).unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
    }
}

#[cfg(any(unix, windows))]
#[test]
fn reopen_rejects_a_linked_generation_container() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    let root = fixture.0.join("fa");
    let target = fixture.0.join("generation-container-target");
    fs::rename(&root, &target).unwrap();
    Fixture::link_directory(&target, &root);

    let error =
        reopen_expansion(&fixture.0, Some(&generation.generation_id), &TestClock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    Fixture::remove_directory_link(&root);
    fs::rename(&target, &root).unwrap();
}

#[test]
fn restored_identity_does_not_authorize_leftover_artifacts() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    fs::create_dir(fixture.0.join("instruction-set-raw")).unwrap();
    fs::write(fixture.0.join("instruction-set-raw/guide.md"), "old").unwrap();
    fs::create_dir(fixture.0.join("focus-areas")).unwrap();
    fs::write(fixture.0.join("focus-areas/focus-rules.md"), "old").unwrap();
    fs::write(fixture.0.join("instruction-set-categories.md"), "old").unwrap();
    let _operation = ResourceLock::open(
        &fixture.0.join("focus-area-cache-operation"),
        LockMode::Shared,
        &TestClock,
    )
    .unwrap();
    let _artifacts = ResourceLock::open(
        &fixture.0.join("focus-areas"),
        LockMode::Exclusive,
        &TestClock,
    )
    .unwrap();
    assert!(!verify_ready_locked(&fixture.0, &identity, &TestClock).unwrap());
}

#[test]
fn restore_binding_rechecks_the_source_snapshot() {
    let fixture = Fixture::new();
    let (snapshot, _) = fixture.prepare_identity();
    let _lock = ResourceLock::open(
        &fixture.0.join("focus-area-cache-operation"),
        LockMode::Exclusive,
        &TestClock,
    )
    .unwrap();
    assert!(verify_snapshot_locked(&fixture.0, &snapshot, &TestClock).unwrap());
    fs::write(fixture.0.join("is/aaaaaaaa/guide.md"), "# Rule\nChanged.\n").unwrap();
    assert!(
        bind_restore_locked(&fixture.0, &fixture.0.join("is/aaaaaaaa"), None, &TestClock,).is_err()
    );
}

#[test]
fn beginning_copies_exact_source_bytes_to_both_private_trees() {
    let fixture = Fixture::new();
    let bytes = b"\xef\xbb\xbf# Rule\r\nKeep it.\r\n";
    fs::write(fixture.0.join("is/aaaaaaaa/guide.md"), bytes).unwrap();
    let (_, identity) = fixture.prepare_identity();
    let generation = begin(&fixture.0, &identity, &TestClock).unwrap();
    for root in ["instruction-set-source", "instruction-set-raw"] {
        assert_eq!(
            fs::read(
                Path::new(&generation.session_state)
                    .join(root)
                    .join("guide.md")
            )
            .unwrap(),
            bytes
        );
    }
    assert_eq!(
        fs::read(Path::new(&generation.session_state).join("instruction-source-snapshot.json"))
            .unwrap(),
        fs::read(fixture.0.join("instruction-source-snapshot.json")).unwrap()
    );
}

#[test]
fn beginning_rejects_a_snapshot_record_bound_to_another_identity() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let path = fixture.0.join("instruction-source-snapshot.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["snapshotIdentity"] = json!("different-snapshot");
    fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();

    assert!(begin(&fixture.0, &identity, &TestClock).is_err());
}

#[test]
fn beginning_rejects_a_snapshot_root_path_tamper_with_the_same_identity() {
    let fixture = Fixture::new();
    let (_, identity) = fixture.prepare_identity();
    let path = fixture.0.join("instruction-source-snapshot.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["roots"] = json!([{
        "path": fixture.0.join("different-instructions"),
        "prefix": "external/different",
        "fileCount": 0
    }]);
    fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();

    assert!(begin(&fixture.0, &identity, &TestClock).is_err());
}

#[test]
fn managed_state_distinguishes_absence_from_invalid_records() {
    let fixture = Fixture::new();
    let _operation = ResourceLock::open(
        &fixture.0.join("focus-area-cache-operation"),
        LockMode::Exclusive,
        &TestClock,
    )
    .unwrap();
    assert!(!is_managed_locked(&fixture.0, &TestClock).unwrap());
    invalidate_locked(&fixture.0, &TestClock).unwrap();
    assert!(is_managed_locked(&fixture.0, &TestClock).unwrap());
    fs::write(fixture.0.join("focus-area-generation.json"), b"invalid").unwrap();
    assert!(is_managed_locked(&fixture.0, &TestClock).is_err());
}
