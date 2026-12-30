//! Real Git lifecycles and strict recorded source replies share guarded publication coverage.
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "Tests use bounded fixture arrays and counters"
)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write;
use std::fs;
use std::io::{self, Write as _};
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, OnceLock, mpsc};
#[cfg(unix)]
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai::{Clock, Http, HttpResponse, NativeProcess, Process, ProcessOutput, run_in};
use ss_ai_review_workflow::focus_area_consumer::load_verified_user_focus_areas;
use ss_ai_review_workflow::focus_area_generation;
use ss_ai_review_workflow::instruction_sources::{
    InstructionSourceOptions, snapshot_instruction_sources_with_digest,
};
use ss_ai_runtime::{FileTransaction, LockMode, ResourceLock};
use tempfile::TempDir;
use url::Url;

/// Owns a private materialized repository and shares immutable recorded replies.
struct Sources {
    repository: TempDir,
    old: String,
    new: String,
    recorded: &'static RecordedSources,
}

impl Sources {
    /// Materializes an isolated source tree with provider replies captured on demand.
    fn new() -> Self {
        let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
        let recorded = RecordedSources::get();

        Self {
            repository,
            old: recorded.old.clone(),
            new: recorded.new.clone(),
            recorded,
        }
    }

    /// Exposes this instance's private source tree without transferring its lifetime.
    fn path(&self) -> &Path {
        self.repository.path()
    }

    /// Supplies owned commit identities for this instance's private repository.
    fn commits(&self) -> (String, String) {
        (self.old.clone(), self.new.clone())
    }

    /// Builds a provider around the private repository with shared recorded replies.
    fn provider(&self, ado: bool) -> Provider {
        let mut provider = if ado {
            Provider::ado(self.path(), &self.old, &self.new)
        } else {
            Provider::new(self.path(), &self.old, &self.new)
        };

        provider.git_replies = Some(self.recorded.replies(ado));
        provider
    }
}

/// Shares immutable recorded replies after their live source fixture has been removed.
struct RecordedSources {
    old: String,
    new: String,
    github: OnceLock<Arc<[GitReply]>>,
    ado: OnceLock<Arc<[GitReply]>>,
}

impl RecordedSources {
    /// Publishes provider-specific recordings for exact publication/fault replay.
    fn get() -> &'static Self {
        RECORDED_SOURCES.get_or_init(|| Self {
            old: SOURCE_REPOSITORY_TEMPLATE.old.clone(),
            new: SOURCE_REPOSITORY_TEMPLATE.new.clone(),
            github: OnceLock::new(),
            ado: OnceLock::new(),
        })
    }

    /// Records equivalent complete provider sequences only when a replay matrix requires them.
    fn replies(&self, ado: bool) -> Arc<[GitReply]> {
        let recorded = if ado { &self.ado } else { &self.github };
        Arc::clone(recorded.get_or_init(|| {
            let temporary = TempDir::new().unwrap();
            let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
            let provider = if ado {
                Provider::ado(repository.path(), &self.old, &self.new)
            } else {
                Provider::new(repository.path(), &self.old, &self.new)
            };
            prepare(
                &temporary.path().join(if ado { "ado" } else { "github" }),
                &provider,
                true,
            );
            let replies = provider.recorded_git.borrow();
            assert!(!replies.is_empty());
            assert!(replies.iter().all(|reply| reply.output.success));
            drop(replies);
            provider.recorded_git.into_inner().into()
        }))
    }

    /// Replays a fresh provider session from the shared immutable Git sequence.
    fn provider(&self, ado: bool) -> Provider {
        // Recorded Git processes return before using the directory, so no fixture path remains.
        let mut provider = if ado {
            Provider::ado(Path::new("."), &self.old, &self.new)
        } else {
            Provider::new(Path::new("."), &self.old, &self.new)
        };

        provider.git_replies = Some(self.replies(ado));
        provider
    }
}

/// Identifies the one native endpoint transition represented by stale-preflight replay.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedStalePreflightKey {
    old: String,
    new: String,
    changed: String,
    provider_url: String,
}

impl RecordedStalePreflightKey {
    fn from_provider(provider: &Provider, old: &str, new: &str, changed: &str) -> Self {
        Self {
            old: old.to_owned(),
            new: new.to_owned(),
            changed: changed.to_owned(),
            provider_url: provider.url().to_owned(),
        }
    }
}

/// Retains every exact Git transaction after a stale endpoint starts moving.
struct RecordedStalePreflight {
    key: RecordedStalePreflightKey,
    stale_publication: Arc<[GitReply]>,
    refreshed_preparation: Arc<[GitReply]>,
    final_publication: Arc<[GitReply]>,
    idempotent_publication: Arc<[GitReply]>,
}

impl RecordedStalePreflight {
    /// Publishes one disposition-independent Git sequence pair per provider endpoint.
    fn get(key: &RecordedStalePreflightKey, ado: bool) -> &'static Self {
        let recorded = if ado {
            &RECORDED_STALE_PREFLIGHT_ADO
        } else {
            &RECORDED_STALE_PREFLIGHT_GITHUB
        };
        let recorded = recorded.get_or_init(|| Self::record(key, ado));
        assert_eq!(
            &recorded.key, key,
            "Recorded stale-preflight phase changed endpoint identity"
        );
        recorded
    }

    /// Records the complete native transition before any production publication replays it.
    fn record(key: &RecordedStalePreflightKey, ado: bool) -> Self {
        let repository = stale_preflight_repository();
        assert_eq!(repository.changed, key.changed);
        let native = repository.identity();
        let mut provider = RecordedSources::get().provider(ado);
        repository
            .repository
            .path()
            .clone_into(&mut provider.repository);
        assert_eq!(provider.url(), key.provider_url);
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("record");
        let (snapshot, prepared) = prepare(&root, &provider, false);
        assess_as(&root, &provider, &snapshot, &prepared, "insignificant");
        move_stale_preflight_endpoint(&provider, &repository.changed);
        provider.git_replies = None;
        provider.recorded_git.borrow_mut().clear();

        let stale = publish(&root, &provider, &snapshot).unwrap();
        assert_eq!(stale["items"][0]["status"], "staleDuringExecution");
        let stale_publication = take_recorded_git(&provider);
        assert_eq!(provider.writes.get(), 0);

        let refreshed = refresh(&root, &provider).unwrap();
        let current = refreshed["items"][0]["snapshotDigest"].as_str().unwrap();
        let prepared = prepare_inventory(&root, &provider, current);
        let refreshed_preparation = take_recorded_git(&provider);
        assert!(
            !refreshed_preparation.is_empty(),
            "Native changed-endpoint preparation must exercise Git"
        );
        assess_as(&root, &provider, current, &prepared, "insignificant");

        publish(&root, &provider, current).unwrap();
        let final_publication = take_recorded_git(&provider);
        let writes = provider.writes.get();
        assert_eq!(writes, 1);
        publish(&root, &provider, current).unwrap();
        let idempotent_publication = take_recorded_git(&provider);
        assert_eq!(provider.writes.get(), writes);
        repository.assert_unchanged(&native);

        Self {
            key: key.clone(),
            stale_publication,
            refreshed_preparation,
            final_publication,
            idempotent_publication,
        }
    }
}

/// Owns the exact changed repository used by the stale-preflight replay matrix.
struct StalePreflightRepository {
    repository: TempDir,
    changed: String,
}

/// Captures the source state that native Git must never mutate.
struct NativeRepositoryIdentity {
    status: String,
    head: String,
    refs: String,
    notes: Vec<u8>,
}

impl StalePreflightRepository {
    fn identity(&self) -> NativeRepositoryIdentity {
        NativeRepositoryIdentity {
            status: git(self.repository.path(), &["status", "--porcelain=v1"]),
            head: git(self.repository.path(), &["rev-parse", "HEAD"]),
            refs: git(self.repository.path(), &["show-ref"]),
            notes: fs::read(self.repository.path().join("notes.txt")).unwrap(),
        }
    }

    fn assert_unchanged(&self, expected: &NativeRepositoryIdentity) {
        assert_eq!(
            git(self.repository.path(), &["status", "--porcelain=v1"],),
            expected.status
        );
        assert_eq!(
            git(self.repository.path(), &["rev-parse", "HEAD"]),
            expected.head
        );
        assert_eq!(git(self.repository.path(), &["show-ref"]), expected.refs);
        assert_eq!(
            fs::read(self.repository.path().join("notes.txt")).unwrap(),
            expected.notes
        );
    }
}

fn stale_preflight_repository() -> StalePreflightRepository {
    let repository = STALE_PREFLIGHT_REPOSITORY_TEMPLATE.materialize();
    StalePreflightRepository {
        repository,
        changed: STALE_PREFLIGHT_REPOSITORY_TEMPLATE.new.clone(),
    }
}

fn stale_preflight_sources(root: &Path) -> (String, String) {
    let (old, _) = sources(root);
    fs::write(root.join("notes.txt"), "A further source change.\n").unwrap();
    git(root, &["commit", "--quiet", "-am", "Further source"]);
    (old, git(root, &["rev-parse", "HEAD"]))
}

fn move_stale_preflight_endpoint(provider: &Provider, changed: &str) {
    if provider.ado {
        provider.ado_push();
        let mut evidence = provider.evidence.borrow_mut();
        evidence["sourceCommit"] = json!(changed);
        evidence["iterations"][2]["sourceRefCommit"]["commitId"] = json!(changed);
        evidence["iterations"][2]["createdDate"] = json!("2026-09-28T08:59:00Z");
    } else {
        provider.evidence.borrow_mut()["pullRequest"]["head"]["sha"] = json!(changed);
    }
}

fn take_recorded_git(provider: &Provider) -> Arc<[GitReply]> {
    provider.recorded_git.take().into()
}

/// Preserves a Git object database as owned bytes for recursive per-test copies.
struct RepositorySnapshot {
    directories: Vec<PathBuf>,
    files: Vec<RepositorySnapshotFile>,
    old: String,
    new: String,
    projected_target: Option<String>,
}

/// Retains the force-push fixture's third, fully readable endpoint.
struct ForceRepositorySnapshot {
    repository: RepositorySnapshot,
    readable: String,
}

impl ForceRepositorySnapshot {
    fn new() -> Self {
        let temporary = TempDir::new().unwrap();
        let (old, new, readable) = force_sources(temporary.path());
        Self {
            repository: RepositorySnapshot::capture(temporary.path(), old, new, None),
            readable,
        }
    }

    fn materialize(&self) -> TempDir {
        self.repository.materialize()
    }
}

/// Stores one repository file independently of the temporary source used to seed it.
struct RepositorySnapshotFile {
    path: PathBuf,
    contents: Vec<u8>,
    #[cfg(unix)]
    symlink: Option<PathBuf>,
    #[cfg(unix)]
    executable: bool,
}

/// Bounded little-endian reader for repository-only cache bytes.
struct FixtureBytes<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> FixtureBytes<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn read_raw(&mut self, length: usize) -> Result<&'a [u8], ()> {
        let end = self.offset.checked_add(length).ok_or(())?;
        let value = self.bytes.get(self.offset..end).ok_or(())?;
        self.offset = end;
        Ok(value)
    }

    fn read_u64(&mut self) -> Result<u64, ()> {
        Ok(u64::from_le_bytes(
            self.read_raw(8)?.try_into().map_err(|_error| ())?,
        ))
    }

    fn read_count(&mut self) -> Result<usize, ()> {
        let count = usize::try_from(self.read_u64()?).map_err(|_error| ())?;
        (count <= 100_000).then_some(count).ok_or(())
    }

    fn read_u8(&mut self) -> Result<u8, ()> {
        Ok(self.read_raw(1)?[0])
    }

    fn read_bytes(&mut self) -> Result<Vec<u8>, ()> {
        let length = self.read_count_as_length()?;
        Ok(self.read_raw(length)?.to_vec())
    }

    fn read_count_as_length(&mut self) -> Result<usize, ()> {
        let length = usize::try_from(self.read_u64()?).map_err(|_error| ())?;
        (length <= 16 * 1024 * 1024).then_some(length).ok_or(())
    }

    fn read_string(&mut self) -> Result<String, ()> {
        String::from_utf8(self.read_bytes()?).map_err(|_error| ())
    }

    fn finish(&self) -> Result<(), ()> {
        (self.offset == self.bytes.len()).then_some(()).ok_or(())
    }
}

fn append_count(bytes: &mut Vec<u8>, count: usize) {
    bytes.extend_from_slice(&(count as u64).to_le_bytes());
}

fn append_bytes(bytes: &mut Vec<u8>, value: &[u8]) {
    append_count(bytes, value.len());
    bytes.extend_from_slice(value);
}

fn append_string(bytes: &mut Vec<u8>, value: &str) {
    append_bytes(bytes, value.as_bytes());
}

/// Accepts only nonempty lexical paths that cannot escape a snapshot root.
fn validate_snapshot_path(path: &Path) -> Result<(), ()> {
    let bytes = path.as_os_str().as_encoded_bytes();
    let has_current_directory = bytes
        .split(|byte| {
            *byte == b'/' || {
                #[cfg(windows)]
                {
                    *byte == b'\\'
                }
                #[cfg(not(windows))]
                {
                    false
                }
            }
        })
        .any(|component| component == b".");
    if path.as_os_str().is_empty() || has_current_directory {
        return Err(());
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            Component::Prefix(_)
            | Component::RootDir
            | Component::ParentDir
            | Component::CurDir => return Err(()),
        }
    }
    Ok(())
}

impl RepositorySnapshot {
    /// Seeds one fast-import snapshot and retains immutable bytes within this process.
    fn cached(seed: fn(&Path) -> (String, String)) -> Self {
        Self::new(seed)
    }

    /// Seeds a repository and replaces its temporary storage with an in-memory snapshot.
    fn new(seed: fn(&Path) -> (String, String)) -> Self {
        let temporary = TempDir::new().unwrap();
        let (old, new) = seed(temporary.path());
        Self::capture(temporary.path(), old, new, None)
    }

    /// Seeds a projected repository and retains only its bytes and target identity.
    fn projected(seed: fn(&Path) -> (String, String, String)) -> Self {
        let temporary = TempDir::new().unwrap();
        let (old, new, projected_target) = seed(temporary.path());
        Self::capture(temporary.path(), old, new, Some(projected_target))
    }

    /// Replaces a seeded directory tree with owned files and directory identities.
    fn capture(source: &Path, old: String, new: String, projected_target: Option<String>) -> Self {
        let mut directories = Vec::new();
        let mut files = Vec::new();
        capture_directory(source, Path::new(""), &mut directories, &mut files);
        Self {
            directories,
            files,
            old,
            new,
            projected_target,
        }
    }

    /// Materializes owned bytes into a private repository that the caller drops.
    fn materialize(&self) -> TempDir {
        self.validate().expect("Captured repository paths are safe");
        let repository = TempDir::new().unwrap();
        for directory in &self.directories {
            fs::create_dir_all(repository.path().join(directory)).unwrap();
        }
        // Materialize every ordinary file before links so no decoded write can traverse a link.
        for file in self.files.iter().filter(|file| {
            #[cfg(unix)]
            {
                file.symlink.is_none()
            }
            #[cfg(not(unix))]
            {
                let _ = file;
                true
            }
        }) {
            let path = repository.path().join(&file.path);
            fs::write(&path, &file.contents).unwrap();
            #[cfg(unix)]
            if file.executable {
                let mut permissions = fs::metadata(&path).unwrap().permissions();
                permissions.set_mode(permissions.mode() | 0o111);
                fs::set_permissions(path, permissions).unwrap();
            }
        }
        #[cfg(unix)]
        for file in self.files.iter().filter(|file| file.symlink.is_some()) {
            symlink(
                file.symlink.as_ref().unwrap(),
                repository.path().join(&file.path),
            )
            .unwrap();
        }
        repository
    }

    /// Copies a source shape that also records an advanced target commit.
    fn materialize_projected(&self) -> (TempDir, &str, &str, &str) {
        let copy = self.materialize();
        (
            copy,
            &self.old,
            &self.new,
            self.projected_target
                .as_deref()
                .expect("Projected fixtures retain their target commit"),
        )
    }

    /// Encodes owned repository bytes without JSON's per-byte numeric overhead.
    fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"SSAI-REPOSITORY\0");
        append_string(&mut bytes, &self.old);
        append_string(&mut bytes, &self.new);
        match &self.projected_target {
            Some(target) => {
                bytes.push(1);
                append_string(&mut bytes, target);
            }
            None => bytes.push(0),
        }
        append_count(&mut bytes, self.directories.len());
        for directory in &self.directories {
            append_string(&mut bytes, &directory.to_string_lossy());
        }
        append_count(&mut bytes, self.files.len());
        for file in &self.files {
            append_string(&mut bytes, &file.path.to_string_lossy());
            append_bytes(&mut bytes, &file.contents);
            #[cfg(unix)]
            match &file.symlink {
                Some(target) => {
                    bytes.push(1);
                    append_string(&mut bytes, &target.to_string_lossy());
                }
                None => bytes.push(0),
            }
            #[cfg(unix)]
            bytes.push(u8::from(file.executable));
        }
        bytes
    }

    /// Restores a complete repository snapshot from its compact binary cache.
    fn decode_bytes(bytes: &[u8]) -> Result<Self, ()> {
        let mut reader = FixtureBytes::new(bytes);
        if reader.read_raw(b"SSAI-REPOSITORY\0".len())? != b"SSAI-REPOSITORY\0" {
            return Err(());
        }
        let old = reader.read_string()?;
        let new = reader.read_string()?;
        let projected_target = match reader.read_u8()? {
            0 => None,
            1 => Some(reader.read_string()?),
            _ => return Err(()),
        };
        let directory_count = reader.read_count()?;
        let mut directories = Vec::with_capacity(directory_count);
        for _ in 0..directory_count {
            directories.push(PathBuf::from(reader.read_string()?));
        }
        let file_count = reader.read_count()?;
        let mut files = Vec::with_capacity(file_count);
        for _ in 0..file_count {
            files.push(RepositorySnapshotFile {
                path: PathBuf::from(reader.read_string()?),
                contents: reader.read_bytes()?,
                #[cfg(unix)]
                symlink: match reader.read_u8()? {
                    0 => None,
                    1 => Some(PathBuf::from(reader.read_string()?)),
                    _ => return Err(()),
                },
                #[cfg(unix)]
                executable: match reader.read_u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(()),
                },
            });
        }
        reader.finish()?;
        let snapshot = Self {
            directories,
            files,
            old,
            new,
            projected_target,
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    /// Validates all decoded paths and their relationships before any filesystem operation.
    fn validate(&self) -> Result<(), ()> {
        let mut directories = BTreeSet::new();
        for directory in &self.directories {
            validate_snapshot_path(directory)?;
            directories
                .insert(directory.clone())
                .then_some(())
                .ok_or(())?;
        }

        let mut files = BTreeSet::new();
        #[cfg(unix)]
        let mut symlinks = BTreeSet::new();
        for file in &self.files {
            validate_snapshot_path(&file.path)?;
            files.insert(file.path.clone()).then_some(()).ok_or(())?;
            if directories.contains(&file.path) {
                return Err(());
            }
            #[cfg(unix)]
            if let Some(target) = &file.symlink {
                validate_snapshot_path(target)?;
                let parent = file.path.parent().unwrap_or_else(|| Path::new(""));
                validate_snapshot_path(&parent.join(target))?;
                symlinks.insert(file.path.clone());
            }
        }

        #[cfg(unix)]
        for path in directories.iter().chain(files.iter()) {
            for ancestor in path.ancestors().skip(1) {
                if ancestor.as_os_str().is_empty() {
                    break;
                }
                if symlinks.contains(ancestor) {
                    return Err(());
                }
            }
        }
        Ok(())
    }
}

/// Captures a directory tree as owned relative paths and file bytes.
fn capture_directory(
    source: &Path,
    relative: &Path,
    directories: &mut Vec<PathBuf>,
    files: &mut Vec<RepositorySnapshotFile>,
) {
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let source = entry.path();
        let relative = relative.join(entry.file_name());
        let file_type = entry.file_type().unwrap();
        if file_type.is_dir() {
            directories.push(relative.clone());
            capture_directory(&source, &relative, directories, files);
        } else {
            #[cfg(unix)]
            let symlink = file_type
                .is_symlink()
                .then(|| fs::read_link(&source).unwrap());
            #[cfg(unix)]
            assert!(
                file_type.is_file() || symlink.is_some(),
                "Unsupported seeded Git entry: {source:?}"
            );
            #[cfg(not(unix))]
            assert!(
                file_type.is_file(),
                "Unsupported seeded Git entry: {source:?}"
            );
            files.push(RepositorySnapshotFile {
                path: relative,
                contents: if file_type.is_file() {
                    fs::read(&source).unwrap()
                } else {
                    Vec::new()
                },
                #[cfg(unix)]
                symlink,
                #[cfg(unix)]
                executable: file_type.is_file()
                    && fs::metadata(&source).unwrap().permissions().mode() & 0o111 != 0,
            });
        }
    }
}

fn repository_snapshot_with_paths(
    directories: Vec<PathBuf>,
    files: Vec<RepositorySnapshotFile>,
) -> RepositorySnapshot {
    RepositorySnapshot {
        directories,
        files,
        old: "old".to_owned(),
        new: "new".to_owned(),
        projected_target: None,
    }
}

fn regular_snapshot_file(path: impl Into<PathBuf>) -> RepositorySnapshotFile {
    RepositorySnapshotFile {
        path: path.into(),
        contents: Vec::new(),
        #[cfg(unix)]
        symlink: None,
        #[cfg(unix)]
        executable: false,
    }
}

#[test]
fn repository_snapshot_rejects_uncontained_decoded_paths() {
    for directory in ["../escape", "./child", "child/./leaf"] {
        let snapshot = repository_snapshot_with_paths(vec![PathBuf::from(directory)], Vec::new());
        assert!(
            RepositorySnapshot::decode_bytes(&snapshot.to_bytes()).is_err(),
            "{directory}"
        );
    }
    for file in ["../escape", "/escape", "child/../escape"] {
        let snapshot =
            repository_snapshot_with_paths(Vec::new(), vec![regular_snapshot_file(file)]);
        assert!(
            RepositorySnapshot::decode_bytes(&snapshot.to_bytes()).is_err(),
            "{file}"
        );
    }
    #[cfg(windows)]
    {
        let snapshot =
            repository_snapshot_with_paths(Vec::new(), vec![regular_snapshot_file(r"C:\escape")]);
        assert!(RepositorySnapshot::decode_bytes(&snapshot.to_bytes()).is_err());
    }
}

#[cfg(unix)]
#[test]
fn repository_snapshot_rejects_uncontained_decoded_symlinks() {
    let link = RepositorySnapshotFile {
        path: "link".into(),
        contents: Vec::new(),
        symlink: Some("../escape".into()),
        executable: false,
    };
    let snapshot = repository_snapshot_with_paths(Vec::new(), vec![link]);
    assert!(RepositorySnapshot::decode_bytes(&snapshot.to_bytes()).is_err());

    let link = RepositorySnapshotFile {
        path: "link".into(),
        contents: Vec::new(),
        symlink: Some("target".into()),
        executable: false,
    };
    let nested = regular_snapshot_file("link/child");
    let snapshot = repository_snapshot_with_paths(Vec::new(), vec![link, nested]);
    assert!(RepositorySnapshot::decode_bytes(&snapshot.to_bytes()).is_err());

    let link = RepositorySnapshotFile {
        path: "link".into(),
        contents: Vec::new(),
        symlink: Some("target".into()),
        executable: false,
    };
    let snapshot = repository_snapshot_with_paths(vec!["link/child".into()], vec![link]);
    assert!(RepositorySnapshot::decode_bytes(&snapshot.to_bytes()).is_err());
}

/// Contains immutable projected repositories copied for each real-Git scenario.
struct RecordedProjectedSources {
    rebased: RepositorySnapshot,
    modify_delete: RepositorySnapshot,
    rebased_github: OnceLock<Arc<[GitReply]>>,
    rebased_ado: OnceLock<Arc<[GitReply]>>,
    modify_delete_github: OnceLock<Arc<[GitReply]>>,
    modify_delete_ado: OnceLock<Arc<[GitReply]>>,
}

impl RecordedProjectedSources {
    /// Seeds both projected shapes once in this test process.
    fn get() -> &'static Self {
        RECORDED_PROJECTED_SOURCES.get_or_init(|| Self {
            rebased: RepositorySnapshot::projected(projected_sources),
            modify_delete: RepositorySnapshot::projected(projected_delete_sources),
            rebased_github: OnceLock::new(),
            rebased_ado: OnceLock::new(),
            modify_delete_github: OnceLock::new(),
            modify_delete_ado: OnceLock::new(),
        })
    }

    /// Records exact projected preparation once for replay-only publication fault matrices.
    fn record(snapshot: &RepositorySnapshot, ado: bool) -> Arc<[GitReply]> {
        let (repository, old, new, target) = snapshot.materialize_projected();
        let provider = if ado {
            Provider::ado(repository.path(), old, new)
        } else {
            Provider::new(repository.path(), old, new)
        };
        provider.project_target(target, true);
        let root = TempDir::new().unwrap();
        prepare(&root.path().join("record"), &provider, false);
        let replies: Arc<[GitReply]> = provider.recorded_git.into_inner().into();
        assert!(!replies.is_empty());
        replies
    }

    /// Retains each exact projected sequence only for this test process.
    fn recorded_replies(&self, snapshot: &RepositorySnapshot, ado: bool) -> Arc<[GitReply]> {
        let replies = if std::ptr::eq(snapshot, &raw const self.rebased) {
            if ado {
                &self.rebased_ado
            } else {
                &self.rebased_github
            }
        } else if ado {
            &self.modify_delete_ado
        } else {
            &self.modify_delete_github
        };
        Arc::clone(replies.get_or_init(|| Self::record(snapshot, ado)))
    }

    /// Supplies exact provider-specific replies without any native fallback.
    fn provider(
        &self,
        snapshot: &RepositorySnapshot,
        ado: bool,
        replay: bool,
    ) -> (TempDir, String, String, String, Provider) {
        let (repository, old, new, target) = snapshot.materialize_projected();
        let mut provider = if ado {
            Provider::ado(repository.path(), old, new)
        } else {
            Provider::new(repository.path(), old, new)
        };
        if replay {
            provider.git_replies = Some(self.recorded_replies(snapshot, ado));
        }
        (
            repository,
            old.to_owned(),
            new.to_owned(),
            target.to_owned(),
            provider,
        )
    }
}

/// Replays only the exact ordered commands observed against the real immutable fixture.
struct GitReply {
    arguments: Vec<String>,
    input: Vec<u8>,
    output: ProcessOutput,
}

/// Retains one immutable recording while allowing every replay scenario to run concurrently.
static RECORDED_SOURCES: OnceLock<RecordedSources> = OnceLock::new();

/// Retains the complete GitHub stale-endpoint transition for exact process-local replay.
static RECORDED_STALE_PREFLIGHT_GITHUB: OnceLock<RecordedStalePreflight> = OnceLock::new();

/// Retains the complete Azure DevOps stale-endpoint transition for exact process-local replay.
static RECORDED_STALE_PREFLIGHT_ADO: OnceLock<RecordedStalePreflight> = OnceLock::new();

/// Retains the summary canary's exact GitHub preparation replies for this process.
static RECORDED_CANARY_GITHUB_PREPARATION: OnceLock<Arc<[GitReply]>> = OnceLock::new();

/// Retains the pagination fixture's exact GitHub preparation replies for this process.
static RECORDED_PAGINATION_GITHUB_PREPARATION: OnceLock<Arc<[GitReply]>> = OnceLock::new();

/// Seeds the ordinary Git history once into an owned in-memory snapshot.
static SOURCE_REPOSITORY_TEMPLATE: LazyLock<RepositorySnapshot> =
    LazyLock::new(|| RepositorySnapshot::cached(sources));

/// Seeds the stale-preflight endpoint once, including its third commit.
static STALE_PREFLIGHT_REPOSITORY_TEMPLATE: LazyLock<RepositorySnapshot> =
    LazyLock::new(|| RepositorySnapshot::cached(stale_preflight_sources));

/// Seeds the native scale fixture once, then gives every invariant an isolated checkout.
static CANARY_REPOSITORY_TEMPLATE: LazyLock<RepositorySnapshot> =
    LazyLock::new(|| RepositorySnapshot::cached(canary_sources));

/// Seeds the Unicode pagination history once, then materializes it per native test.
static PAGINATION_REPOSITORY_TEMPLATE: LazyLock<RepositorySnapshot> =
    LazyLock::new(|| RepositorySnapshot::cached(pagination_sources));

/// Owns the endpoint bodies used by the native pagination fixture.
static PAGINATION_TEXTS: LazyLock<(String, String)> = LazyLock::new(|| {
    (
        "\u{e9}\u{1f916}x".repeat(16_384),
        "\u{e9}\u{1f916}text\n".to_owned(),
    )
});

/// Seeds the 1 MiB force fixture once and copies only immutable bytes thereafter.
static FORCE_REPOSITORY_TEMPLATE: LazyLock<ForceRepositorySnapshot> =
    LazyLock::new(ForceRepositorySnapshot::new);

/// Seeds the sparse patch and captured-context repository once for isolated materialization.
static SOURCE_CONTEXT_REPOSITORY_TEMPLATE: LazyLock<RepositorySnapshot> =
    LazyLock::new(|| RepositorySnapshot::cached(source_context_sources));

/// Seeds projected Git histories once without rebuilding them for each provider case.
static RECORDED_PROJECTED_SOURCES: OnceLock<RecordedProjectedSources> = OnceLock::new();

/// Orders in-process file locks with subprocess forks on Unix.
///
/// In-process file-lock holders use shared access to protect parallel replay. Subprocess
/// launches use exclusive access because `fork()` briefly duplicates every open file
/// descriptor before `exec()` applies `O_CLOEXEC`. These operations must not interleave,
/// preserving the invariant that a child never inherits another test's `flock`-held
/// `ResourceLock` or `FileTransaction` handle. Windows uses `CreateProcess` with
/// non-inherited Rust file handles, so serializing test execution there cannot protect
/// an additional inherited-descriptor window. A concurrent test therefore acquires the
/// exclusive launch guard before opening its transaction, keeps the guard while workers
/// use that transaction, and releases it only after every worker has joined.
#[cfg(unix)]
static PROCESS_LAUNCH_LOCK: RwLock<()> = RwLock::new(());

/// Retains shared Unix launch protection without imposing a binding on Windows.
struct ProcessLaunchReadGuard {
    #[cfg(unix)]
    _guard: RwLockReadGuard<'static, ()>,
}

/// Protects workflow lock handles while one Unix test performs an operation.
fn process_launch_read() -> ProcessLaunchReadGuard {
    #[cfg(unix)]
    {
        ProcessLaunchReadGuard {
            _guard: PROCESS_LAUNCH_LOCK
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        }
    }
    #[cfg(not(unix))]
    {
        ProcessLaunchReadGuard {}
    }
}

/// Retains exclusive Unix launch protection without imposing a binding on Windows.
struct ProcessLaunchWriteGuard {
    #[cfg(unix)]
    _guard: RwLockWriteGuard<'static, ()>,
}

/// Prevents Unix fork from duplicating another test's retained workflow lock handle.
fn process_launch_write() -> ProcessLaunchWriteGuard {
    #[cfg(unix)]
    {
        ProcessLaunchWriteGuard {
            _guard: PROCESS_LAUNCH_LOCK
                .write()
                .unwrap_or_else(PoisonError::into_inner),
        }
    }
    #[cfg(not(unix))]
    {
        ProcessLaunchWriteGuard {}
    }
}

/// Keeps approval recency deterministic and rejects unexpected retry paths.
struct FixedClock;
impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        "2026-09-28T10:00:00Z".parse().unwrap()
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("No test response requires a timed retry")
    }
}

/// Gives budget tests a controlled command time without waiting.
struct OffsetClock(Duration);

impl Clock for OffsetClock {
    fn now(&self) -> Timestamp {
        FixedClock.now() + self.0
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Budget scenarios require no timed retry")
    }
}

/// Moves behind a prepared budget's first observation to poison later recovery.
struct RegressedClock;

impl Clock for RegressedClock {
    fn now(&self) -> Timestamp {
        FixedClock.now() - Duration::from_secs(1)
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Budget scenarios require no timed retry")
    }
}

/// Crosses the one-batch deadline only when the command reaches its final timing check.
struct ExitExhaustionClock(Cell<bool>);

impl ExitExhaustionClock {
    fn new() -> Self {
        Self(Cell::new(false))
    }
}

impl Clock for ExitExhaustionClock {
    fn now(&self) -> Timestamp {
        let exiting = self.0.replace(true);
        FixedClock.now()
            + if exiting {
                Duration::from_secs(9 * 60 + 30)
            } else {
                Duration::from_secs(9 * 60 + 29)
            }
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Budget scenarios require no timed retry")
    }
}

/// Advances when provider freshness capture starts, without waiting or call-count scripts.
struct FinalizationClock<'a> {
    target_reads: &'a Cell<usize>,
    initial_reads: usize,
}

impl Clock for FinalizationClock<'_> {
    fn now(&self) -> Timestamp {
        // Begin after a delayed parent return, then consume the publication window in capture.
        let delay = Duration::from_mins(17);
        let capture = if self.target_reads.get() > self.initial_reads {
            Duration::from_mins(1)
        } else {
            Duration::ZERO
        };
        FixedClock.now() + delay + capture
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Finalization scenarios require no timed retry")
    }
}

/// Keeps service writes private and selects real or exact recorded Git responses.
struct Provider {
    number: u32,
    candidates: Vec<u32>,
    repository: PathBuf,
    evidence: RefCell<Value>,
    writes: Cell<usize>,
    reset_writes: Cell<usize>,
    service_calls: Cell<usize>,
    calls_at_approval: Cell<usize>,
    fetches: Cell<usize>,
    fault: Cell<&'static str>,
    target_reads: Cell<usize>,
    host_directory: RefCell<Option<PathBuf>>,
    ado: bool,
    git_replies: Option<Arc<[GitReply]>>,
    git_position: Cell<usize>,
    recorded_git: RefCell<Vec<GitReply>>,
    projected_target_tip: RefCell<Option<String>>,
    projected_target_ancestor: Cell<bool>,
}

impl Provider {
    /// Starts each scenario with independent evidence and effect counters.
    fn new(repository: &Path, old: &str, new: &str) -> Self {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../ss-ai-review/tests/fixtures/github-approval.json"
        ))
        .unwrap();
        let mut evidence = fixture["evidence"].clone();
        evidence["pullRequest"]["head"]["sha"] = json!(new);
        for review in evidence["reviews"].as_array_mut().unwrap() {
            review["commit_id"] = json!(old);
        }
        evidence["timeline"][2]["pullRequestCommit"]["commit"]["oid"] = json!(new);
        let commit = evidence["timeline"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|item| item["__typename"] == "PullRequestCommit")
            .unwrap();
        commit["commit"]["oid"] = json!(new);
        commit["commit"]["committedDate"] = json!("2026-09-27T12:00:00Z");
        // UI approvals require no saved target tip or full-review instrumentation.
        evidence["pullRequest"]["base"]
            .as_object_mut()
            .unwrap()
            .remove("sha");
        Self {
            number: 1,
            candidates: vec![1],
            repository: repository.to_owned(),
            evidence: RefCell::new(evidence),
            writes: Cell::new(0),
            reset_writes: Cell::new(0),
            service_calls: Cell::new(0),
            calls_at_approval: Cell::new(0),
            fetches: Cell::new(0),
            fault: Cell::new(""),
            target_reads: Cell::new(0),
            host_directory: RefCell::new(None),
            ado: false,
            git_replies: None,
            git_position: Cell::new(0),
            recorded_git: RefCell::new(Vec::new()),
            projected_target_tip: RefCell::new(None),
            projected_target_ancestor: Cell::new(true),
        }
    }

    /// Adds one exact-account request that predates the fixing endpoint.
    fn enable_self_request(&self) {
        let mut evidence = self.evidence.borrow_mut();
        if self.ado {
            evidence["iterations"][0]["createdDate"] = json!("2026-09-27T11:00:00Z");
            evidence["iterations"][1]["createdDate"] = json!("2026-09-27T12:00:00Z");
            for thread in evidence["threads"].as_array_mut().unwrap() {
                if thread.pointer("/properties/CodeReviewThreadType/$value")
                    == Some(&Value::String("VoteUpdate".to_owned()))
                {
                    thread["publishedDate"] = json!("2026-09-27T11:30:00Z");
                }
            }
            evidence["threads"].as_array_mut().unwrap().push(json!({
                "id": 30,
                "isDeleted": false,
                "comments": [{
                    "id": 31,
                    "commentType": "text",
                    "content": "[Copilot speaking] Implement the requested editorial correction.",
                    "author": {"id": "10000000-0000-4000-8000-000000000001"},
                    "publishedDate": "2026-09-27T11:45:00Z",
                    "lastContentUpdatedDate": "2026-09-27T11:45:00Z"
                }]
            }));
        } else {
            evidence["comments"].as_array_mut().unwrap().push(json!({
                "id": 30,
                "body": "[Copilot speaking] Implement the requested editorial correction.",
                "created_at": "2026-01-08T00:00:00Z",
                "updated_at": "2026-01-08T00:00:00Z",
                "user": {"id": 42, "type": "User"}
            }));
        }
    }

    /// Synthetic fresh-iteration policy uses the sanitized service event shapes.
    fn ado(repository: &Path, old: &str, new: &str) -> Self {
        let mut provider = Self::new(repository, old, new);
        provider.ado = true;
        let fixture: Value = serde_json::from_str(include_str!(
            "../../ss-ai-review/tests/fixtures/ado-no-approval-policy.json"
        ))
        .unwrap();
        let mut evidence = fixture["stages"][2].clone();
        evidence["sourceCommit"] = json!(new);
        evidence["iterations"] = json!([
            {"id": 1, "createdDate": "2026-01-01T00:00:00Z", "sourceRefCommit": {"commitId": old}},
            {"id": 2, "createdDate": "2026-01-01T12:00:00Z", "sourceRefCommit": {"commitId": new}}
        ]);
        evidence["threads"]
            .as_array_mut()
            .unwrap()
            .retain(|thread| thread["id"] == 1 || thread["id"] == 2);
        let policy = json!({"id": 99, "isEnabled": true, "isBlocking": true,
            "type": {"id": "fa4e907d-c16b-4a4c-9dfa-4906e5d171dd"},
            "settings": {"minimumApproverCount": 1, "requireVoteOnEachIteration": true,
                "requireVoteOnLastIteration": true, "resetOnSourcePush": false}});
        evidence["policies"]
            .as_array_mut()
            .unwrap()
            .push(policy.clone());
        evidence["evaluations"] = json!([{"evaluationId": "reviewer-policy", "configuration": policy,
            "status": "queued", "context": {}}]);
        provider.evidence.replace(evidence);
        provider
    }

    /// Builds an ordinary fixture provider for either supported host.
    fn ordinary(repository: &Path, ado: bool) -> Self {
        if ado {
            Self::ado(
                repository,
                &SOURCE_REPOSITORY_TEMPLATE.old,
                &SOURCE_REPOSITORY_TEMPLATE.new,
            )
        } else {
            Self::new(
                repository,
                &SOURCE_REPOSITORY_TEMPLATE.old,
                &SOURCE_REPOSITORY_TEMPLATE.new,
            )
        }
    }

    fn url(&self) -> &str {
        if self.ado {
            "https://dev.azure.com/example/project/_git/widgets"
        } else {
            "https://github.com/example/widgets"
        }
    }

    /// Reuses structured account/initiator mappings instead of interpreting vote prose.
    fn ado_vote(&self, value: i64, id: u32, at: &str) {
        let mut evidence = self.evidence.borrow_mut();
        let mut event = evidence["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|thread| thread["properties"]["CodeReviewThreadType"]["$value"] == "VoteUpdate")
            .unwrap()
            .clone();
        event["id"] = json!(id);
        event["publishedDate"] = json!(at);
        event["lastUpdatedDate"] = json!(at);
        event["properties"]["CodeReviewVoteResult"]["$value"] = json!(value.to_string());
        evidence["threads"].as_array_mut().unwrap().push(event);
        if let Some(reviewer) = evidence["reviewers"].as_array_mut().unwrap().first_mut() {
            reviewer["vote"] = json!(value);
        } else {
            evidence["reviewers"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":"10000000-0000-4000-8000-000000000001","vote":value}));
        }
    }

    /// Mirrors the service's removal of the authenticated reviewer assignment.
    fn ado_remove_reviewer(&self) {
        self.evidence.borrow_mut()["reviewers"]
            .as_array_mut()
            .unwrap()
            .retain(|reviewer| reviewer["id"] != "10000000-0000-4000-8000-000000000001");
    }

    fn later(&self, state: &str) {
        let mut evidence = self.evidence.borrow_mut();
        let source = evidence["pullRequest"]["head"]["sha"].clone();
        evidence["reviews"].as_array_mut().unwrap().push(json!({
            "id": 5, "node_id": "later-review", "user": {"id": 42, "node_id": "user-42"},
            "state": state, "submitted_at": "2026-09-28T08:00:00Z", "commit_id": source,
            "body": "Independent human decision."
        }));
        if state != "PENDING" {
            evidence["timeline"].as_array_mut().unwrap().push(
                json!({"__typename": "PullRequestReview", "id": "later-review", "state": state}),
            );
        }
    }

    /// Prevents atomic replacement without touching the active sibling lock.
    fn fail_journal_save(&self) {
        let path = host_journal(self.host_directory.borrow().as_ref().unwrap());
        fs::rename(&path, path.with_extension("saved")).unwrap();
        fs::create_dir_all(path).unwrap();
    }

    /// Places repeat notices after the fixture's intervening approval and source push.
    fn notice_time(&self) -> &'static str {
        if self.writes.get() > 1 {
            "2026-09-28T09:08:30Z"
        } else {
            "2026-09-28T09:05:00Z"
        }
    }

    /// Simulates independent decisions arriving after the notice but before a pending reset.
    fn after_notice(&self) {
        match self.fault.get() {
            "concurrentApproval" => {
                if self.ado {
                    self.ado_vote(10, 90, "2026-09-28T09:06:00Z");
                } else {
                    self.later("APPROVED");
                }
            }
            "concurrentNegative" => {
                if self.ado {
                    self.ado_vote(-10, 90, "2026-09-28T09:06:00Z");
                } else {
                    self.later("CHANGES_REQUESTED");
                }
            }
            "concurrentFlag" => {
                assert!(self.ado);
                self.evidence.borrow_mut()["reviewers"][0]["isFlagged"] = json!(true);
            }
            "approvalHistoryDeleted" => {
                assert!(self.ado);
                self.evidence.borrow_mut()["threads"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|thread| {
                        thread["properties"]["CodeReviewThreadType"]["$value"] != "VoteUpdate"
                    });
            }
            _ => {}
        }
    }

    /// Simulates moving observations and notice-only recovery scenarios.
    fn observation_override(&self) -> Option<Value> {
        let fault = self.fault.get();
        if fault == "cosmeticEvidence" {
            self.change_cosmetic_evidence();
        }
        if self.ado && fault == "projectBookkeeping" {
            // Every observation differs, including capture pairs and publication postflight.
            let mut evidence = self.evidence.borrow_mut();
            let project = &mut evidence["pullRequest"]["repository"]["project"];
            project["revision"] = json!(self.target_reads.get());
            project["lastUpdateTime"] = json!(if self.target_reads.get().is_multiple_of(2) {
                "2026-09-28T09:00:00Z"
            } else {
                "2026-09-28T09:01:00Z"
            });
        }
        if fault == "movingCapture" {
            self.target_reads.set(self.target_reads.get() + 1);
            let key = if self.ado { "description" } else { "body" };
            self.evidence.borrow_mut()["pullRequest"][key] = json!(format!(
                "Changed during capture {}",
                self.target_reads.get()
            ));
        }
        if fault == "preflightReadFailure" {
            return Some(Value::Null);
        }
        if self.writes.get() > 0
            && matches!(fault, "noticeClosed" | "noticeDraft" | "noticeAbandoned")
        {
            let mut evidence = self.evidence.borrow_mut();
            if self.ado {
                evidence["pullRequest"]["isDraft"] = json!(fault == "noticeDraft");
                evidence["pullRequest"]["status"] = json!(match fault {
                    "noticeClosed" => "completed",
                    "noticeAbandoned" => "abandoned",
                    _ => "active",
                });
                // A completed PR may have no source ref; recovery needs only its discussion.
                evidence["sourceCommit"] = Value::Null;
            } else {
                evidence["pullRequest"]["draft"] = json!(fault == "noticeDraft");
                evidence["pullRequest"]["state"] = json!(if fault == "noticeClosed" {
                    "closed"
                } else {
                    "open"
                });
                evidence["pullRequest"]["head"]["repo"] = Value::Null;
            }
        }
        None
    }

    /// Changes presentation on every read, including notice-only reconciliation reads.
    fn change_cosmetic_evidence(&self) {
        let version = self.target_reads.get();
        let label = format!("cosmetic-{version}");
        let mut evidence = self.evidence.borrow_mut();
        if self.ado {
            evidence["pullRequest"]["mergeId"] = json!(label);
            evidence["pullRequest"]["repository"]["size"] = json!(version);
            evidence["pullRequest"]["repository"]["project"]["name"] = json!(label);
            for reviewer in evidence["reviewers"].as_array_mut().unwrap() {
                reviewer["displayName"] = json!(label);
            }
            for policy in evidence["policies"].as_array_mut().unwrap() {
                policy["revision"] = json!(version);
                policy["type"]["displayName"] = json!(label);
            }
            for evaluation in evidence["evaluations"].as_array_mut().unwrap() {
                evaluation["evaluationId"] = json!(format!(
                    "attempt-{version}-{}",
                    evaluation["configuration"]["id"]
                ));
                evaluation["configuration"]["revision"] = json!(version);
                evaluation["configuration"]["type"]["displayName"] = json!(label);
            }
            for thread in evidence["threads"].as_array_mut().unwrap() {
                for comment in thread["comments"].as_array_mut().unwrap() {
                    comment["usersLiked"] = json!([{"id": label}]);
                    if let Some(author) = comment.get_mut("author") {
                        author["displayName"] = json!(label);
                    }
                    if comment.get("lastContentUpdatedDate").is_none()
                        && let Some(updated) = comment.get("lastUpdatedDate").cloned()
                    {
                        comment["lastContentUpdatedDate"] = updated;
                    }
                    if comment.get("lastContentUpdatedDate").is_some() {
                        comment["lastUpdatedDate"] = json!(label);
                    }
                }
            }
            evidence["threads"].as_array_mut().unwrap().push(json!({
                    "id": format!("routine-{version}"), "status": "closed",
                    "publishedDate": "2026-09-28T09:00:00Z",
                    "properties": {"CodeReviewThreadType": {"$type": "System.String", "$value": "MergeAttempt"}},
                    "comments": [{"commentType": "system", "content": label}]
                }));
        } else {
            for collection in ["reviews", "comments", "reviewComments"] {
                for item in evidence[collection].as_array_mut().unwrap() {
                    item["html_url"] = json!(label);
                    item["reactions"] = json!({"+1": version});
                    if let Some(user) = item.get_mut("user") {
                        user["login"] = json!(label);
                        user["avatar_url"] = json!(label);
                    }
                }
            }
        }
    }
    /// Keeps read-only policy and history routing separate from publication effects.
    fn github_graphql(&self, input: &[u8], evidence: &Value) -> Value {
        let request: Value = serde_json::from_slice(input).unwrap();
        match request["query"].as_str().unwrap() {
            query if query.contains("ApprovalPolicy") => {
                json!({"data": {"repository": {"pullRequest": {
                    "headRefOid": evidence["pullRequest"]["head"]["sha"],
                    "baseRefName": "fixture-target",
                    "baseRef": {"name": "fixture-target", "branchProtectionRule": null}
                }}}})
            }
            query if query.contains("ApprovalCommits") => {
                let at = if self
                    .candidates
                    .iter()
                    .any(|number| request["variables"]["num"] == *number)
                {
                    "2026-09-27T12:00:00Z"
                } else {
                    "2020-01-01T00:00:00Z"
                };
                json!({"data": {"repository": {"pullRequest": {"commits": {
                    "nodes": [{
                        "commit": {
                            "oid": evidence["pullRequest"]["head"]["sha"],
                            "committedDate": at
                        }
                    }],
                    "pageInfo": {"hasNextPage": false, "endCursor": null}
                }}}}})
            }
            query if !query.contains("timelineItems") && query.contains("committedDate") => {
                let at = if self
                    .candidates
                    .iter()
                    .any(|number| request["variables"]["num"] == *number)
                {
                    "2026-09-27T00:00:00Z"
                } else {
                    "2020-01-01T00:00:00Z"
                };
                json!({"data": {"repository": {"pullRequest": {"commits": {
                    "nodes": [{"commit": {"committedDate": at}}],
                    "pageInfo": {"hasNextPage": false, "endCursor": null}
                }}}}})
            }
            _ => {
                assert_eq!(request["variables"]["num"], self.number);
                json!({"data": {"repository": {"pullRequest": {"timelineItems": {
                    "nodes": evidence["timeline"], "pageInfo": {"hasNextPage": false, "endCursor": null}
                }}}}})
            }
        }
    }
}

impl Process for Provider {
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        self.service_calls.set(self.service_calls.get() + 1);
        if self.ado {
            assert_eq!(program, "az");
            assert_eq!(&arguments[..2], ["account", "get-access-token"]);
            return Ok(ProcessOutput::new(
                true,
                b"fixture-oauth".to_vec(),
                Vec::new(),
            ));
        }
        assert_eq!(program, "gh");
        let path = arguments[1]
            .replace(&format!("/pulls/{}", self.number), "/pulls/1")
            .replace(&format!("/issues/{}", self.number), "/issues/1");
        let path = path.as_str();
        let method = arguments[3].as_str();
        if method == "POST" && path == "repos/example/widgets/issues/1/comments" {
            self.writes.set(self.writes.get() + 1);
            if matches!(
                self.fault.get(),
                "noticeRefused" | "noticeRefusalJournalFailure"
            ) {
                if self.fault.get() == "noticeRefusalJournalFailure" {
                    self.fail_journal_save();
                }
                return Ok(ProcessOutput::new(
                    false,
                    b"HTTP/2.0 403 Forbidden\r\n\r\n{}".to_vec(),
                    Vec::new(),
                ));
            }
            let request: Value = serde_json::from_slice(input).unwrap();
            let comment = json!({
                "id": 50 + self.writes.get(), "user": {"id": 42}, "body": request["body"],
                "created_at": self.notice_time(), "updated_at": self.notice_time()
            });
            if self.fault.get() != "noticeUnknown" {
                self.evidence.borrow_mut()["comments"]
                    .as_array_mut()
                    .unwrap()
                    .push(comment.clone());
                self.after_notice();
            }
            if self.fault.get() == "noticeJournalFailure" {
                self.fail_journal_save();
            }
            return Ok(
                if matches!(self.fault.get(), "noticeUnknown" | "lostNoticeReply") {
                    ProcessOutput::new(false, Vec::new(), b"connection lost".to_vec())
                } else {
                    ProcessOutput::new(true, serde_json::to_vec(&comment).unwrap(), Vec::new())
                },
            );
        }
        if method == "PUT" && path.ends_with("/dismissals") {
            self.reset_writes.set(self.reset_writes.get() + 1);
            let request: Value = serde_json::from_slice(input).unwrap();
            assert!(
                request["message"]
                    .as_str()
                    .unwrap()
                    .starts_with("[Copilot speaking]")
            );
            if self.fault.get() == "resetRefused" {
                return Ok(ProcessOutput::new(
                    false,
                    b"HTTP/2.0 403 Forbidden\r\n\r\n{}".to_vec(),
                    Vec::new(),
                ));
            }
            let id = path.rsplit('/').nth(1).unwrap().parse::<u64>().unwrap();
            let mut evidence = self.evidence.borrow_mut();
            let review = evidence["reviews"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|review| review["id"] == id)
                .unwrap();
            assert_eq!(review["user"]["id"], 42);
            if self.fault.get() != "resetUnknown" {
                review["state"] = json!("DISMISSED");
                let node_id = review["node_id"].clone();
                for event in evidence["timeline"].as_array_mut().unwrap() {
                    if event["id"] == node_id {
                        event["state"] = json!("DISMISSED");
                    }
                }
                evidence["timeline"].as_array_mut().unwrap().push(json!({
                    "__typename": "ReviewDismissedEvent", "id": format!("reset-{id}"),
                    "review": {"id": node_id}, "previousReviewState": "APPROVED",
                    "createdAt": self.notice_time(), "pullRequestCommit": null
                }));
            }
            return Ok(
                if matches!(self.fault.get(), "resetUnknown" | "lostResetReply") {
                    ProcessOutput::new(false, Vec::new(), b"connection lost".to_vec())
                } else {
                    ProcessOutput::new(true, b"{}".to_vec(), Vec::new())
                },
            );
        }
        if method == "POST" && path.ends_with("/reviews") {
            self.writes.set(self.writes.get() + 1);
            self.calls_at_approval.set(self.service_calls.get());
            if self.fault.get() == "rateLimit" {
                return Ok(ProcessOutput::new(
                    false,
                    b"HTTP/2.0 429 Too Many Requests\r\nRetry-After: 1\r\n\r\n{}".to_vec(),
                    Vec::new(),
                ));
            }
            if self.fault.get() == "permission" {
                return Ok(ProcessOutput::new(
                    false,
                    b"HTTP/2.0 403 Forbidden\r\n\r\n{}".to_vec(),
                    Vec::new(),
                ));
            }
            let request: Value = serde_json::from_slice(input).unwrap();
            assert_eq!(request["event"], "APPROVE");
            let mut evidence = self.evidence.borrow_mut();
            assert_eq!(request["commit_id"], evidence["pullRequest"]["head"]["sha"]);
            let review = json!({
                "id": 4, "node_id": "renewal-review", "user": {"id": 42, "node_id": "user-42"},
                "state": "APPROVED", "submitted_at": "2026-09-28T09:00:00Z",
                "commit_id": request["commit_id"], "body": request["body"]
            });
            if self.fault.get() != "unknown" {
                evidence["reviews"]
                    .as_array_mut()
                    .unwrap()
                    .push(review.clone());
                evidence["timeline"].as_array_mut().unwrap().push(json!({"__typename": "PullRequestReview", "id": "renewal-review", "state": "APPROVED"}));
            }
            return Ok(if self.fault.get() == "unknown" {
                ProcessOutput::new(false, Vec::new(), b"connection lost".to_vec())
            } else {
                ProcessOutput::new(true, serde_json::to_vec(&review).unwrap(), Vec::new())
            });
        }
        assert!(
            method == "GET" || path == "graphql",
            "Unexpected service mutation"
        );
        if self.fault.get() == "postReadFailure" && self.writes.get() > 0 {
            return Ok(ProcessOutput::new(
                false,
                b"HTTP/2.0 403 Forbidden\r\n\r\n{}".to_vec(),
                Vec::new(),
            ));
        }
        if path == "repos/example/widgets/pulls/1"
            && let Some(value) = self.observation_override()
        {
            return Ok(ProcessOutput::new(
                true,
                serde_json::to_vec(&value).unwrap(),
                Vec::new(),
            ));
        }
        let evidence = self.evidence.borrow();
        if let Some(value) = self.github_projected_target(path) {
            return Ok(ProcessOutput::new(
                true,
                serde_json::to_vec(&value).unwrap(),
                Vec::new(),
            ));
        }
        let value = match path {
            "user" => {
                json!({"id": if self.fault.get() == "auth" { 99 } else { 42 }, "login": "reviewer", "type": "User"})
            }
            "repos/example/widgets" => json!({"id": 123}),
            "search/issues?q=repo%3Aexample%2Fwidgets%20is%3Apr%20is%3Aopen%20reviewed-by%3Areviewer%20-author%3Areviewer&per_page=1" =>
            {
                json!({
                    "total_count": self.candidates.len() + 1,
                    "incomplete_results": false,
                    "items": []
                })
            }
            "search/issues?q=repo%3Aexample%2Fwidgets%20is%3Apr%20is%3Aopen%20reviewed-by%3Areviewer%20-author%3Areviewer&per_page=100" =>
            {
                let mut candidates = self.candidates.iter().map(|number| json!({
                    "number": number, "state": "open", "draft": false, "title": "Recent source"
                })).collect::<Vec<_>>();
                candidates.push(json!({
                    "number": self.candidates.iter().max().unwrap() + 1,
                    "state": "open", "draft": false, "title": "Excluded old"
                }));
                json!([{
                    "total_count": candidates.len(),
                    "incomplete_results": false,
                    "items": candidates
                }])
            }
            "repos/example/widgets/pulls/1" => {
                self.target_reads.set(self.target_reads.get() + 1);
                let mut value = evidence["pullRequest"].clone();
                // Base-tip advancement on every read must not fence otherwise identical source evidence.
                value["base"]["sha"] = json!(format!("{:040x}", self.target_reads.get()));
                value["updated_at"] = json!(self.target_reads.get());
                value
            }
            "repos/example/widgets/pulls/1/reviews?per_page=100" => json!([evidence["reviews"]]),
            "repos/example/widgets/issues/1/comments?per_page=100" => json!([evidence["comments"]]),
            "repos/example/widgets/pulls/1/comments?per_page=100" => {
                json!([evidence["reviewComments"]])
            }
            "repos/example/widgets/rules/branches/fixture-target?per_page=100" => {
                json!([[{"type": "pull_request", "parameters": {
                    "require_last_push_approval": evidence["policy"]["requireLastPushApproval"]
                }}]])
            }
            "graphql" => self.github_graphql(input, &evidence),
            _ => panic!("Unexpected provider path {path}"),
        };
        Ok(ProcessOutput::new(
            true,
            serde_json::to_vec(&value).unwrap(),
            Vec::new(),
        ))
    }

    fn isolated_git_with_input(
        &self,
        directory: &Path,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        let fetching = arguments.iter().any(|argument| argument == "fetch");
        if fetching {
            self.fetches.set(self.fetches.get() + 1);
        }

        // Replay only known complete preparations; a changed command must not fall back to Git.
        if let Some(replies) = &self.git_replies {
            let position = self.git_position.get();
            let Some(reply) = replies.get(position) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "Recorded publication-matrix sequence exhausted after {} commands",
                        replies.len()
                    ),
                ));
            };
            if arguments != reply.arguments || input != reply.input {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Unexpected publication-matrix Git request: {arguments:?}"),
                ));
            }

            self.git_position.set(position + 1);
            WORK_COUNTS.set({
                let mut counts = WORK_COUNTS.get();
                counts.recorded_git += 1;
                counts
            });
            return Ok(ProcessOutput::from_exit_code(
                reply.output.exit_code,
                reply.output.stdout.clone(),
                reply.output.stderr.clone(),
            ));
        }

        WORK_COUNTS.set({
            let mut counts = WORK_COUNTS.get();
            counts.assessment_git += 1;
            counts
        });
        let mut local_arguments = arguments.to_vec();
        if fetching {
            let remote = local_arguments
                .iter_mut()
                .find(|argument| argument.as_str() == self.url())
                .unwrap();
            self.repository.to_str().unwrap().clone_into(remote);
        }

        let output = NativeProcess::new(directory).isolated_git_with_input(
            directory,
            &local_arguments,
            input,
        )?;
        self.recorded_git.borrow_mut().push(GitReply {
            arguments: arguments.to_vec(),
            input: input.to_vec(),
            output: ProcessOutput::from_exit_code(
                output.exit_code,
                output.stdout.clone(),
                output.stderr.clone(),
            ),
        });
        Ok(output)
    }

    fn isolated_git_oauth(
        &self,
        directory: &Path,
        arguments: &[String],
        url: &str,
        token: &str,
    ) -> io::Result<ProcessOutput> {
        assert!(self.ado);
        assert_eq!(url, self.url());
        assert_eq!(token, "fixture-oauth");
        self.isolated_git(directory, arguments)
    }
}

impl Http for Provider {
    #[expect(
        clippy::cognitive_complexity,
        reason = "Explicit fixture routes and fault branches stay together for evidence review"
    )]
    fn send(
        &self,
        method: &str,
        url: &str,
        token: &str,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, ss_ai::HttpError> {
        self.service_calls.set(self.service_calls.get() + 1);
        assert!(self.ado, "GitHub must use the injected CLI");
        assert_eq!(token, "fixture-oauth");
        let url = Url::parse(url).unwrap();
        let path = url.path();
        let query: BTreeMap<_, _> = url.query_pairs().collect();
        let response = |status, value| {
            Ok(HttpResponse::new(
                status,
                BTreeMap::new(),
                serde_json::to_vec(&value).unwrap(),
            ))
        };
        if method == "DELETE" && path.ends_with("/reviewers/10000000-0000-4000-8000-000000000001") {
            self.reset_writes.set(self.reset_writes.get() + 1);
            assert!(body.is_none());
            if self.fault.get() == "resetRefused" {
                return response(403, json!({}));
            }
            if self.fault.get() != "resetUnknown" {
                self.ado_remove_reviewer();
            }
            if matches!(self.fault.get(), "resetUnknown" | "lostResetReply") {
                return Err(ss_ai::HttpError::non_retryable(io::Error::other(
                    "Lost reset reply",
                )));
            }
            return Ok(HttpResponse::new(204, BTreeMap::new(), Vec::new()));
        }
        if method != "GET" {
            self.writes.set(self.writes.get() + 1);
            let request: Value = serde_json::from_slice(body.unwrap()).unwrap();
            let vote = method == "PUT";
            assert!(vote || method == "POST");
            if vote {
                self.calls_at_approval.set(self.service_calls.get());
            }
            if self.fault.get() == "rateLimit"
                || self.fault.get() == "permission"
                || !vote
                    && matches!(
                        self.fault.get(),
                        "noticeRefused" | "noticeRefusalJournalFailure"
                    )
            {
                if self.fault.get() == "noticeRefusalJournalFailure" {
                    self.fail_journal_save();
                }
                return response(
                    if self.fault.get() == "rateLimit" {
                        429
                    } else {
                        403
                    },
                    json!({}),
                );
            }
            if vote {
                assert!(path.ends_with("/reviewers/10000000-0000-4000-8000-000000000001"));
                assert_eq!(
                    request,
                    json!({"id": "10000000-0000-4000-8000-000000000001",
                    "vote": self.evidence.borrow()["reviewers"][0]["vote"], "isReapprove": true})
                );
                if self.fault.get() != "unknown" {
                    self.ado_vote(
                        request["vote"].as_i64().unwrap(),
                        20,
                        "2026-09-28T09:00:00Z",
                    );
                }
                if self.fault.get() == "unknown" {
                    return Err(ss_ai::HttpError::non_retryable(io::Error::other(
                        "Lost vote reply",
                    )));
                }
                if self.fault.get() == "differentResponse" {
                    return response(
                        200,
                        json!({"id": "another-account", "vote": request["vote"]}),
                    );
                }
                return response(200, self.evidence.borrow()["reviewers"][0].clone());
            }
            assert!(path.ends_with("/threads"));
            assert_eq!(request["status"], 4);
            let notice = request["comments"][0]["content"]
                .as_str()
                .unwrap()
                .contains("<!-- ss-autoreapprove-needs-review ");
            assert!(notice, "Approval must not post a separate audit thread");
            let at = if notice {
                self.notice_time()
            } else {
                "2026-09-28T09:05:00Z"
            };
            let thread = json!({"id": if notice { 30 + self.writes.get() } else { 30 },
                "publishedDate": at, "lastUpdatedDate": at, "status": "closed",
                "comments": [{"id": 1, "parentCommentId": 0, "commentType": "text",
                    "author": {"id": "10000000-0000-4000-8000-000000000001"},
                    "content": request["comments"][0]["content"], "publishedDate": at,
                    "lastContentUpdatedDate": at, "lastUpdatedDate": at}], "isDeleted": false, "properties": {}});
            if self.fault.get() != "noticeUnknown" {
                self.evidence.borrow_mut()["threads"]
                    .as_array_mut()
                    .unwrap()
                    .push(thread.clone());
                self.after_notice();
            }
            if self.fault.get() == "noticeJournalFailure" {
                self.fail_journal_save();
            }
            if matches!(self.fault.get(), "lostNoticeReply" | "noticeUnknown") {
                return Err(ss_ai::HttpError::non_retryable(io::Error::other(
                    "Lost audit reply",
                )));
            }
            return response(200, thread);
        }
        if self.fault.get() == "postReadFailure" && self.writes.get() > 0 {
            return response(403, json!({}));
        }
        if path.ends_with("/pullRequests/1") {
            self.target_reads.set(self.target_reads.get() + 1);
            if let Some(value) = self.observation_override() {
                return response(200, value);
            }
        }
        let evidence = self.evidence.borrow();
        let values =
            |value: &Value| json!({"count": value.as_array().unwrap().len(), "value": value});
        let value = if path.ends_with("/_apis/connectionData") {
            json!({"authenticatedUser": {"id": if self.fault.get() == "auth" { "another-account" }
                else { "10000000-0000-4000-8000-000000000001" }, "providerDisplayName": "Fixture"}})
        } else if path.ends_with("/repositories/widgets") {
            json!({"id": evidence["pullRequest"]["repository"]["id"]})
        } else if path.ends_with("/pullRequests") {
            if query.get("$skip").unwrap() == "0" {
                values(
                    &json!([{"pullRequestId": 1, "status": "active", "isDraft": false, "title": "Recent", "createdBy": {"id": "author"}, "reviewers": [{"id": "10000000-0000-4000-8000-000000000001", "vote": 10}]},
                    {"pullRequestId": 2, "status": "active", "isDraft": false, "title": "Old", "createdBy": {"id": "author"}, "reviewers": [{"id": "10000000-0000-4000-8000-000000000001", "vote": 10}]}]),
                )
            } else {
                values(&json!([]))
            }
        } else if path.ends_with("/commits") {
            values(
                &json!([{"committer": {"date": if path.ends_with("/1/commits") {
                "2026-09-27T00:00:00Z" } else { "2020-01-01T00:00:00Z" }}}]),
            )
        } else if path.ends_with("/pullRequests/1") {
            evidence["pullRequest"].clone()
        } else if path.ends_with("/refs") {
            let filter = query.get("filter").map(AsRef::as_ref);
            if self.fault.get() == "targetRefFailure"
                && filter
                    == evidence["pullRequest"]["targetRefName"]
                        .as_str()
                        .map(|value| value.trim_start_matches("refs/").to_owned())
                        .as_deref()
            {
                return Err(ss_ai_runtime::fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Target ref transport failure",
                )
                .into());
            }
            if filter
                == evidence["pullRequest"]["targetRefName"]
                    .as_str()
                    .map(|value| value.trim_start_matches("refs/").to_owned())
                    .as_deref()
                && let Some(target_tip) = self.projected_target_tip.borrow().as_ref()
            {
                if self.fault.get() == "targetRefMissing" {
                    values(&json!([]))
                } else {
                    values(
                        &json!([{"name": evidence["pullRequest"]["targetRefName"], "objectId": target_tip}]),
                    )
                }
            } else {
                values(
                    &json!([{"name": evidence["pullRequest"]["sourceRefName"], "objectId": evidence["sourceCommit"]}]),
                )
            }
        } else if path.ends_with("/mergebases") {
            if self.fault.get() == "malformedMergebases" {
                return response(200, json!({"count": 1, "value": [{}]}));
            }
            let values = if self.projected_target_ancestor.get() {
                vec![json!({"commitId": query["otherCommitId"]})]
            } else {
                Vec::new()
            };
            json!({"count": values.len(), "value": values})
        } else if path.ends_with("/reviewers") {
            let reviewers = values(&evidence["reviewers"]);
            drop(evidence);
            // Return the older positive vote, then expose a decision in subsequent history capture.
            if self.writes.get() > 0
                && self.reset_writes.get() == 0
                && matches!(self.fault.get(), "historyNegative" | "historyWithdrawal")
                && self.evidence.borrow()["reviewers"][0]["vote"] == 10
            {
                self.ado_vote(
                    if self.fault.get() == "historyNegative" {
                        -10
                    } else {
                        0
                    },
                    90,
                    "2026-09-28T09:06:00Z",
                );
            }
            return response(200, reviewers);
        } else if path.ends_with("/iterations") {
            values(&evidence["iterations"])
        } else if path.ends_with("/threads") {
            values(&evidence["threads"])
        } else if path.ends_with("/policy/configurations") {
            values(&evidence["policies"])
        } else if path.ends_with("/policy/evaluations") {
            assert!(!query.contains_key("$top"));
            assert!(!query.contains_key("$skip"));
            values(&evidence["evaluations"])
        } else {
            panic!("Unexpected ADO route {url}");
        };
        response(200, value)
    }
}

impl Provider {
    /// Prevents a fixture whose later assertions rewrite an input from using a prepared snapshot.
    /// Returns the GitHub target-ref and ancestry evidence added by projection.
    fn github_projected_target(&self, path: &str) -> Option<Value> {
        let tip = self.projected_target_tip.borrow().clone()?;
        if path == "repos/example/widgets/git/ref/heads/fixture-target" {
            return Some(json!({"object": {"sha": tip}}));
        }
        path.starts_with("repos/example/widgets/compare/").then(|| {
            json!({
                "status": match self.fault.get() {
                    "compareStatusEmpty" => "",
                    "compareStatusUnexpected" => "unexpected",
                    _ if self.projected_target_ancestor.get() => "ahead",
                    _ => "diverged",
                }
            })
        })
    }

    /// Configures the live target evidence used after source projection.
    fn project_target(&self, tip: &str, ancestor: bool) {
        self.projected_target_tip.replace(Some(tip.to_owned()));
        self.projected_target_ancestor.set(ancestor);
    }

    fn ado_push(&self) {
        let mut evidence = self.evidence.borrow_mut();
        evidence["sourceCommit"] = json!("f".repeat(40));
        evidence["iterations"].as_array_mut().unwrap().push(json!({"id": 3,
            "createdDate": "2026-09-28T09:02:00Z", "sourceRefCommit": {"commitId": "f".repeat(40)}}));
    }

    /// Starts one complete replay transaction with an exact independent cursor.
    fn replay_recorded_phase(&mut self, replies: &Arc<[GitReply]>) {
        let previous = self
            .git_replies
            .as_ref()
            .expect("Replay transition requires a completed recorded phase");
        assert_eq!(
            self.git_position.get(),
            previous.len(),
            "Replay transition requires complete consumption of the prior Git phase"
        );
        self.git_replies = Some(Arc::clone(replies));
        self.git_position.set(0);
    }

    /// Restarts the same exact cursor only after a caller-verified state transition.
    fn replay_recorded_phase_after_transition(&self, transition: &str) {
        let replies = self
            .git_replies
            .as_ref()
            .expect("Recorded replay transition requires configured Git replies");
        assert_eq!(
            self.git_position.get(),
            replies.len(),
            "Recorded {transition} transition must follow a complete Git phase"
        );
        self.git_position.set(0);
    }
}

/// Counts actual integration work, independently of machine-dependent elapsed time.
#[derive(Clone, Copy, Debug, Default)]
struct WorkCounts {
    source_git: usize,
    assessment_git: usize,
    recorded_git: usize,
    reads: usize,
}

thread_local! {
    // The single entry point keeps fork away from other scenarios' retained locks.
    static WORK_COUNTS: Cell<WorkCounts> = Cell::default();
}

/// Builds deterministic local Git history while counting actual source-fixture work.
fn git(root: &Path, arguments: &[&str]) -> String {
    WORK_COUNTS.set({
        let mut counts = WORK_COUNTS.get();
        counts.source_git += 1;
        counts
    });

    let output = {
        let _process_launch_guard = process_launch_write();
        Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.fsync=none",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
            ])
            .args(arguments)
            .env("GIT_AUTHOR_DATE", "2026-09-27T12:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-09-27T12:00:00Z")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "")
            .output()
            .unwrap()
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Materialized repositories must isolate every working-tree, ref, and object mutation.
#[test]
fn seeded_repository_copies_are_mutation_isolated() {
    let first = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let sibling = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let sibling_head = git(sibling.path(), &["rev-parse", "HEAD"]);
    let sibling_status = git(sibling.path(), &["status", "--porcelain=v1"]);
    let sibling_refs = git(sibling.path(), &["show-ref"]);
    let sibling_notes = fs::read(sibling.path().join("notes.txt")).unwrap();

    fs::write(
        first.path().join("notes.txt"),
        "Mutated only in the first copy.\n",
    )
    .unwrap();
    git(first.path(), &["add", "--", "notes.txt"]);
    git(
        first.path(),
        &["commit", "--quiet", "-m", "Isolated mutation"],
    );
    git(first.path(), &["branch", "isolated-ref"]);

    assert_eq!(git(sibling.path(), &["rev-parse", "HEAD"]), sibling_head);
    assert_eq!(
        git(sibling.path(), &["status", "--porcelain=v1"]),
        sibling_status
    );
    assert_eq!(git(sibling.path(), &["show-ref"]), sibling_refs);
    assert_eq!(
        fs::read(sibling.path().join("notes.txt")).unwrap(),
        sibling_notes
    );
}

/// Creates the editorial-only change shared by publication scenarios.
fn sources(root: &Path) -> (String, String) {
    let marks = fast_import_repository(
        root,
        concat!(
            "commit refs/heads/main\n",
            "mark :1\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 15\nOriginal source\n",
            "M 100644 inline notes.txt\n",
            "data 21\nAn ordinary sentnce.\n\n",
            "commit refs/heads/main\n",
            "mark :2\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 20\nEditorial correction\n",
            "from :1\n",
            "M 100644 inline notes.txt\n",
            "data 22\nAn ordinary sentence.\n\n",
            "reset refs/heads/fixture-target\n",
            "from :1\n",
            "\n",
            "done\n"
        ),
        "main",
    );
    (marks[0].clone(), marks[1].clone())
}

/// Builds the shared 30-path native scale history in one import.
fn canary_sources(root: &Path) -> (String, String) {
    let (old_text, new_text) = canary_texts();
    let mut history = String::new();
    history.push_str(concat!(
        "commit refs/heads/main\n",
        "mark :1\n",
        "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
        "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
        "data 8\nOriginal\n",
    ));
    for index in 0..30 {
        let content = if index == 0 {
            old_text.as_str()
        } else {
            "old\n"
        };
        write!(
            history,
            "M 100644 inline path-{index:03}.txt\ndata {}\n{content}",
            content.len()
        )
        .unwrap();
    }
    history.push_str(concat!(
        "commit refs/heads/main\n",
        "mark :2\n",
        "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
        "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
        "data 7\nChanged\n",
        "from :1\n",
    ));
    for index in 0..30 {
        let content = if index == 0 {
            new_text.as_str()
        } else {
            "new\n"
        };
        write!(
            history,
            "M 100644 inline path-{index:03}.txt\ndata {}\n{content}",
            content.len()
        )
        .unwrap();
    }
    history.push_str("\ndone\n");
    let marks = fast_import_repository(root, &history, "main");
    (marks[0].clone(), marks[1].clone())
}

/// Retains the exact Unicode endpoint bodies without duplicating fixture generation.
fn canary_texts() -> (String, String) {
    let unicode = "é🤖\"\\\n".repeat(1500);
    (format!("old\n{unicode}"), format!("new\n{unicode}"))
}

/// Builds the hard-cap Unicode pagination history in one import.
fn pagination_sources(root: &Path) -> (String, String) {
    let (old_text, new_text) = &*PAGINATION_TEXTS;
    let marks = fast_import_repository(
        root,
        &format!(
            concat!(
                "commit refs/heads/main\n",
                "mark :1\n",
                "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
                "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
                "data 19\nLong Unicode source\n",
                "M 100644 inline notes.txt\ndata {old_length}\n{old_text}\n",
                "commit refs/heads/main\n",
                "mark :2\n",
                "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
                "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
                "data 20\nShort Unicode source\n",
                "from :1\n",
                "M 100644 inline notes.txt\ndata {new_length}\n{new_text}\n",
                "done\n"
            ),
            old_length = old_text.len(),
            new_length = new_text.len(),
            old_text = old_text,
            new_text = new_text
        ),
        "main",
    );
    (marks[0].clone(), marks[1].clone())
}

/// Builds the force-push, opaque-object, and later-readable endpoints in one import.
fn force_sources(root: &Path) -> (String, String, String) {
    let mut history = Vec::new();
    history.extend_from_slice(
        concat!(
            "commit refs/heads/approved\n",
            "mark :1\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 22\nOriginal approved tree\n",
        )
        .as_bytes(),
    );
    for (path, text) in [
        ("removed.txt", "Removed on the rewritten source.\n"),
        (
            "moved.txt",
            "An unchanged uniquely identifiable renamed document.\n",
        ),
        ("mode.txt", "An executable mode change.\n"),
        ("link", "A regular file becomes a symlink.\n"),
        ("binary", "An ordinary text becomes binary.\n"),
        ("large", "A small file becomes too large.\n"),
        ("mixed.txt", "An ordinary sentnce.\n"),
    ] {
        writeln!(
            history,
            "M 100644 inline {path}\ndata {}\n{text}",
            text.len()
        )
        .unwrap();
    }
    history.extend_from_slice(
        concat!(
            "commit refs/heads/rewritten\n",
            "mark :2\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 27\nUnrelated replacement tree\n",
        )
        .as_bytes(),
    );
    // An unrelated root models a force push; omitting `from` is essential.
    for (path, mode, text) in [
        (
            "renamed.txt",
            "100644",
            "An unchanged uniquely identifiable renamed document.\n",
        ),
        ("mode.txt", "100755", "An executable mode change.\n"),
        ("link", "120000", "A regular file becomes a symlink.\n"),
        ("added.txt", "100644", "Added content.\n"),
        ("mixed.txt", "100644", "An ordinary sentence.\n"),
    ] {
        writeln!(
            history,
            "M {mode} inline {path}\ndata {}\n{text}",
            text.len()
        )
        .unwrap();
    }
    history.extend_from_slice(b"M 100644 inline binary\ndata 2\n\0\xff\n");
    let large = vec![b'x'; 1024 * 1024 + 1];
    writeln!(history, "M 100644 inline large\ndata {}", large.len()).unwrap();
    history.extend_from_slice(&large);
    history.push(b'\n');
    history.extend_from_slice(
        concat!(
            "M 160000 :1 submodule\n",
            "commit refs/heads/readable\n",
            "mark :3\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 25\nComplete readable changes\n",
            "from :2\n",
            "M 100644 inline binary\ndata 33\nAn ordinary text becomes binary.\n",
            "M 100644 inline large\ndata 32\nA small file becomes too large.\n",
            "D submodule\n",
            "M 100644 inline added.txt\ndata 45\nfn clamp(value: i32) -> i32 { value.max(0) }\n",
            "done\n"
        )
        .as_bytes(),
    );
    let marks = fast_import_repository_bytes(root, &history, "rewritten");
    (marks[0].clone(), marks[1].clone(), marks[2].clone())
}

/// Produces the exact sparse, dense, renamed, and merged endpoint bodies.
fn source_context_texts() -> (String, String, String, String, String, String, &'static str) {
    let mut sparse = String::new();
    for index in 0..10_000 {
        write!(
            &mut sparse,
            "line {index}: shared routine definition and invariant\r\n"
        )
        .unwrap();
    }
    let changed = sparse
        .replace("line 5000:", "line 5000 \u{1f916}:")
        .replace("line 6000:", "line 6000 changed:");
    (
        sparse,
        "old dense definition\n".repeat(256),
        "first\r\nsecond\r\nlast".to_owned(),
        changed,
        "new dense definition\n".repeat(256),
        "first\r\nchanged\r\nlast".to_owned(),
        "Merged target content must be examined.\n",
    )
}

/// Builds the merge-derived endpoint scope and captured-context fixture once.
fn source_context_sources(root: &Path) -> (String, String) {
    let (sparse, dense, renamed, changed, dense_new, renamed_new, main_only) =
        source_context_texts();
    let history = format!(
        concat!(
            "commit refs/heads/approved\n",
            "mark :1\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 15\nApproved source\n",
            "M 100644 inline sparse.txt\ndata {sparse_length}\n{sparse}\n",
            "M 100644 inline dense.txt\ndata {dense_length}\n{dense}\n",
            "M 100644 inline \"rename old\"\ndata {renamed_length}\n{renamed}\n",
            "commit refs/heads/main\n",
            "mark :2\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 14\nTarget content\n",
            "from :1\n",
            "M 100644 inline main-only.txt\ndata {main_length}\n{main_only}\n",
            "commit refs/heads/feature\n",
            "mark :3\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 14\nChanged source\n",
            "from :1\n",
            "M 100644 inline sparse.txt\ndata {changed_length}\n{changed}\n",
            "M 100644 inline dense.txt\ndata {dense_new_length}\n{dense_new}\n",
            "D \"rename old\"\n",
            "M 100644 inline \"renamed é\"\ndata {renamed_new_length}\n{renamed_new}\n",
            "commit refs/heads/feature\n",
            "mark :4\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 15\nMerged content\n",
            "from :3\n",
            "merge :2\n",
            "M 100644 inline main-only.txt\ndata {main_length}\n{main_only}\n",
            "done\n"
        ),
        sparse_length = sparse.len(),
        sparse = sparse,
        dense_length = dense.len(),
        dense = dense,
        renamed_length = renamed.len(),
        renamed = renamed,
        main_length = main_only.len(),
        main_only = main_only,
        changed_length = changed.len(),
        changed = changed,
        dense_new_length = dense_new.len(),
        dense_new = dense_new,
        renamed_new_length = renamed_new.len(),
        renamed_new = renamed_new
    );
    let marks = fast_import_repository(root, &history, "feature");
    (marks[0].clone(), marks[3].clone())
}

/// Builds a PR whose source content was rebased onto independently advanced target branches.
fn projected_sources(root: &Path) -> (String, String, String) {
    let marks = fast_import_repository(
        root,
        concat!(
            "commit refs/heads/fixture-target\n",
            "mark :1\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 4\nbase\n",
            "M 100644 inline notes.txt\n",
            "data 5\nbase\n\n",
            "commit refs/heads/main\n",
            "mark :2\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 13\napproved edit\n",
            "from :1\n",
            "M 100644 inline notes.txt\n",
            "data 14\napproved edit\n\n",
            "commit refs/heads/fixture-target\n",
            "mark :3\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 18\ntarget advancement\n",
            "from :1\n",
            "M 100644 inline target.txt\n",
            "data 19\ntarget advancement\n\n",
            "reset refs/heads/main\n",
            "from :3\n",
            "\n",
            "commit refs/heads/rebased\n",
            "mark :4\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 13\napproved edit\n",
            "from :3\n",
            "M 100644 inline notes.txt\n",
            "data 14\napproved edit\n\n",
            "done\n"
        ),
        "rebased",
    );
    (marks[1].clone(), marks[3].clone(), marks[2].clone())
}

/// Reproduces the accepted modify/delete shape from the target projection contract.
fn projected_delete_sources(root: &Path) -> (String, String, String) {
    let marks = fast_import_repository(
        root,
        concat!(
            "commit refs/heads/fixture-target\n",
            "mark :1\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 4\nbase\n",
            "M 100644 inline worker.rs\n",
            "data 9\noriginal\n\n",
            "commit refs/heads/main\n",
            "mark :2\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 15\napproved change\n",
            "from :1\n",
            "M 100644 inline worker.rs\n",
            "data 16\napproved change\n\n",
            "commit refs/heads/fixture-target\n",
            "mark :3\n",
            "author Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "committer Fixture <fixture@example.invalid> 1790510400 +0000\n",
            "data 15\ntarget deletion\n",
            "from :1\n",
            "D worker.rs\n",
            "\n",
            "reset refs/heads/main\n",
            "from :3\n",
            "\n",
            "done\n"
        ),
        "main",
    );
    (marks[1].clone(), marks[2].clone(), marks[2].clone())
}

/// Imports a complete bounded fixture history in one Git subprocess.
fn fast_import_repository(root: &Path, stream: &str, checked_out: &str) -> Vec<String> {
    fast_import_repository_bytes(root, stream.as_bytes(), checked_out)
}

/// Imports binary fixture bytes without a text round trip or per-file Git commands.
fn fast_import_repository_bytes(root: &Path, stream: &[u8], checked_out: &str) -> Vec<String> {
    git(
        root,
        &[
            "-c",
            "init.defaultBranch=main",
            "init",
            "--quiet",
            "--template=",
        ],
    );
    let marks_path = root.join(".git").join("fixture-marks");
    let output = {
        let _process_launch_guard = process_launch_write();
        let mut child = Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
                "fast-import",
                "--quiet",
                &format!("--export-marks={}", marks_path.display()),
            ])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stream).unwrap();
        child.wait_with_output().unwrap()
    };
    assert!(
        output.status.success(),
        "git fast-import failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(root, &["reset", "--quiet", "--hard", checked_out]);
    fs::read_to_string(marks_path)
        .unwrap()
        .lines()
        .map(|line| line.split_once(' ').unwrap().1.to_owned())
        .collect()
}

/// Writes inline test JSON to scope-local files for path-only command coverage.
fn payload_path_arguments(root: &Path, args: &[String]) -> Vec<String> {
    let mut converted = Vec::new();
    let mut arguments = args.iter();
    let mut index = 0;
    while let Some(argument) = arguments.next() {
        if matches!(
            argument.as_str(),
            "--verdict-path" | "--batch-path" | "--conclusions-path" | "--synthesis-path"
        ) {
            let payload = arguments
                .next()
                .expect("JSON path arguments have a payload in the test");
            if argument == "--verdict-path" && Path::new(payload).is_file() {
                converted.push(argument.clone());
                converted.push(payload.clone());
                continue;
            }
            let path = root.join(format!("cli-payload-{index}.json"));
            fs::write(&path, payload).unwrap();
            converted.push(argument.clone());
            converted.push(path.to_string_lossy().into_owned());
            index += 1;
        } else {
            converted.push(argument.clone());
        }
    }
    converted
}

/// Dispatches real commands with injected service effects and a scope-owned host journal.
fn invoke(
    root: &Path,
    provider: &Provider,
    operation: &str,
    args: &[String],
) -> Result<Value, AppError> {
    assert_scoped_run_root(root);
    if operation == "read" {
        WORK_COUNTS.set({
            let mut counts = WORK_COUNTS.get();
            counts.reads += 1;
            counts
        });
    }

    let mut arguments = vec![
        OsString::from("ss-ai"),
        "autoreapprove".into(),
        operation.into(),
        "--state-path".into(),
        root.join("run.json").into_os_string(),
    ];
    arguments.extend(
        payload_path_arguments(root, args)
            .iter()
            .map(OsString::from),
    );
    let output = if provider.git_replies.is_some() {
        let _process_launch_guard = process_launch_read();
        run_in(
            &arguments,
            provider,
            provider,
            &FixedClock,
            &root.parent().unwrap().join("host-store"),
        )?
    } else {
        let _process_launch_guard = process_launch_write();
        run_in(
            &arguments,
            provider,
            provider,
            &FixedClock,
            &root.parent().unwrap().join("host-store"),
        )?
    };
    Ok(serde_json::from_str(&output)?)
}

/// Dispatches one command at a controlled time against the same persisted run.
fn invoke_at(
    root: &Path,
    provider: &Provider,
    operation: &str,
    args: &[String],
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    assert_scoped_run_root(root);
    let mut arguments = vec![
        OsString::from("ss-ai"),
        "autoreapprove".into(),
        operation.into(),
        "--state-path".into(),
        root.join("run.json").into_os_string(),
    ];
    arguments.extend(
        payload_path_arguments(root, args)
            .iter()
            .map(OsString::from),
    );
    let output = if provider.git_replies.is_some() {
        let _process_launch_guard = process_launch_read();
        run_in(
            &arguments,
            provider,
            provider,
            clock,
            &root.parent().unwrap().join("host-store"),
        )?
    } else {
        let _process_launch_guard = process_launch_write();
        run_in(
            &arguments,
            provider,
            provider,
            clock,
            &root.parent().unwrap().join("host-store"),
        )?
    };
    Ok(serde_json::from_str(&output)?)
}

/// Rejects mutable state roots that would place journals directly in the shared OS temp directory.
fn assert_scoped_run_root(root: &Path) {
    let parent = root
        .parent()
        .expect("Mutable run root must have a TempDir-owned parent");
    assert_ne!(
        parent
            .canonicalize()
            .expect("Mutable run root parent must exist"),
        std::env::temp_dir()
            .canonicalize()
            .expect("OS temporary directory must exist"),
        "Mutable run root must be a child of its TempDir: {root:?}"
    );
}

/// Starts a fresh run without requiring its inspection to need source assessment.
fn discover_inspect(root: &Path, provider: &Provider, dry_run: bool) -> Value {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join("policy.md"),
        include_str!("../../../skills/ss-autoreapprove/significance.md"),
    )
    .unwrap();
    let mut args = vec![
        "--repository-url".to_owned(),
        provider.url().to_owned(),
        "--policy-path".to_owned(),
        root.join("policy.md").to_str().unwrap().to_owned(),
    ];
    if dry_run {
        args.push("--dry-run".to_owned());
    }
    let discovered = invoke(root, provider, "discover", &args).unwrap();
    assert_eq!(discovered["counts"]["noRecentCommit"], 1);
    let inspected = invoke(
        root,
        provider,
        "inspect",
        &["--pull-request-id".into(), provider.number.to_string()],
    )
    .unwrap();
    if let Some(replies) = &provider.git_replies {
        assert!(!replies.is_empty(), "Recorded Git sequence cannot be empty");
        let consumed = provider.git_position.get();
        if consumed != 0 {
            assert_eq!(
                consumed,
                replies.len(),
                "Recorded inspection must not partially consume replay"
            );
        }
    }
    inspected
}

/// Requires assessment eligibility and verifies complete replay before returning work.
fn prepare(root: &Path, provider: &Provider, dry_run: bool) -> (String, Value) {
    prepare_uncached(root, provider, dry_run)
}

/// Runs the complete production command sequence for uncached or representative fixtures.
fn prepare_uncached(root: &Path, provider: &Provider, dry_run: bool) -> (String, Value) {
    let inspected = discover_inspect(root, provider, dry_run);
    assert_eq!(
        inspected["items"][0]["status"], "assessmentRequired",
        "{inspected}"
    );
    let snapshot = inspected["items"][0]["snapshotDigest"]
        .as_str()
        .unwrap_or_else(|| panic!("{inspected}"))
        .to_owned();
    let prepared = prepare_inventory(root, provider, &snapshot);
    if let Some(replies) = &provider.git_replies {
        assert!(!replies.is_empty(), "Recorded Git sequence cannot be empty");
        assert_eq!(
            provider.git_position.get(),
            replies.len(),
            "Recorded preparation must consume its Git sequence exactly once"
        );
    }

    if prepared.get("requiredDocuments").is_some() {
        assert_eq!(
            prepared["requiredDocuments"],
            json!([
                "significance-policy",
                "assessment-contract",
                "approval-discussion",
                "self-requests"
            ])
        );
    } else {
        assert_eq!(prepared["items"][0]["status"], "failed");
    }

    (snapshot, prepared)
}

/// Creates a verified empty user-focus-area session for unrelated fixtures.
fn empty_instruction_batches(root: &Path, provider: &Provider) -> String {
    _ = provider;
    let _process_launch_guard = process_launch_read();
    let session = root.join("empty-focus-areas");
    let skill = root.join("empty-review-skill");
    fs::create_dir_all(&skill).unwrap();
    snapshot_instruction_sources_with_digest(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &skill,
            user_instructions_only: true,
            directory_list: None,
            base_directory: root,
            repository_sources: None,
        },
        &FixedClock,
    )
    .map(|(snapshot, _)| snapshot)
    .unwrap();
    session.to_str().unwrap().to_owned()
}

/// Creates a published user-only preparation with one focus area per identifier.
fn prepared_focus_areas(root: &Path, focus_area_ids: &[&str]) -> String {
    prepared_focus_areas_with_degradation(root, focus_area_ids, false)
}

/// Publishes focus areas that may deliberately retain unresolved normative evidence.
fn prepared_focus_areas_with_degradation(
    root: &Path,
    focus_area_ids: &[&str],
    degraded: bool,
) -> String {
    let instructions = root.join("focus-instructions");
    let skill = root.join("focus-review-skill");
    let session = root.join("focus-session");
    fs::create_dir_all(&instructions).unwrap();
    fs::create_dir_all(&skill).unwrap();
    let mut guidance = String::new();
    for id in focus_area_ids {
        writeln!(guidance, "# Focus {id}\n\nMandatory fixture rule for {id}.").unwrap();
    }
    fs::write(instructions.join("rules.instructions.md"), guidance).unwrap();
    let _process_launch_guard = process_launch_read();
    let snapshot = snapshot_instruction_sources_with_digest(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &skill,
            user_instructions_only: true,
            directory_list: Some(instructions.to_str().unwrap()),
            base_directory: root,
            repository_sources: None,
        },
        &FixedClock,
    )
    .map(|(snapshot, _)| snapshot)
    .unwrap();
    let identity = {
        let _lock = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &FixedClock,
        )
        .unwrap();
        let identity = focus_area_generation::bind_restore_locked(
            &session,
            Path::new(&snapshot.source_directory),
            None,
            &FixedClock,
        )
        .unwrap();
        focus_area_generation::record_confirmed_miss_locked(&session, &identity, &FixedClock)
            .unwrap();
        identity
    };
    let generation = focus_area_generation::begin(&session, &identity, &FixedClock).unwrap();
    let staged = Path::new(&generation.preparation_state);
    focus_area_generation::index_active(
        &session,
        Some(&generation.generation_id),
        ss_ai_review_workflow::focus_area_index::IndexLimits::default(),
        &FixedClock,
    )
    .unwrap();
    let index: Value = serde_json::from_slice(
        &fs::read(staged.join("instruction-set-source/focus-area-index.json")).unwrap(),
    )
    .unwrap();
    let sections = index["sections"].as_array().unwrap();
    let areas = focus_area_ids
        .iter()
        .zip(sections)
        .map(|(id, section)| {
            json!({
                "id": id,
                "title": format!("Focus {id}"),
                "sectionIds": [section["id"]],
                "sectionOverrides": []
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        staged.join("focus-area-groups.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "normativeLinks": [],
            "unresolvedNormativeImports": if degraded {
                json!(["Unresolved fixture instruction"])
            } else {
                json!([])
            },
            "focusAreas": areas,
            "excludedSectionIds": []
        }))
        .unwrap(),
    )
    .unwrap();
    focus_area_generation::publish(&session, &generation.generation_id, &FixedClock).unwrap();
    session.to_str().unwrap().to_owned()
}

/// Preparation belongs to the scheduler; semantic fixtures obtain the worker inventory separately.
fn prepare_inventory(root: &Path, provider: &Provider, snapshot: &str) -> Value {
    let focus_session = empty_instruction_batches(root, provider);
    let prepared = work(
        root,
        provider,
        "prepare",
        snapshot,
        &["--focus-areas-session".to_owned(), focus_session],
    )
    .unwrap();
    assert_recorded_preparation_complete(provider);
    if prepared.get("progress").is_none() {
        return prepared;
    }
    assert_eq!(
        prepared
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
        ["snapshotDigest", "assessmentProtocol", "state", "progress"]
            .map(str::to_owned)
            .into_iter()
            .collect()
    );
    assert_eq!(prepared["snapshotDigest"], snapshot);
    work(root, provider, "assessment", snapshot, &[]).unwrap()
}

/// Binds each assessment or publication command to its PR and immutable snapshot.
fn work(
    root: &Path,
    provider: &Provider,
    operation: &str,
    snapshot: &str,
    args: &[String],
) -> Result<Value, AppError> {
    if operation == "judge" {
        return live_judgment(root, provider, snapshot, args);
    }
    let mut all = vec!["--pull-request-id".into(), provider.number.to_string()];
    all.extend_from_slice(args);
    invoke(root, provider, operation, &all)
}

/// Maps retired direct-judgment syntax to the live grouped and final contracts.
fn live_judgment(
    root: &Path,
    provider: &Provider,
    snapshot: &str,
    args: &[String],
) -> Result<Value, AppError> {
    let id = argument(args, "--change-id");
    let disposition = argument(args, "--disposition");
    let rationale = argument(args, "--rationale");
    let evidence = args
        .windows(2)
        .filter(|pair| pair[0] == "--evidence")
        .map(|pair| pair[1].clone())
        .collect::<Vec<_>>();
    let current = work(root, provider, "assessment", snapshot, &[])?;
    let state_token = current["stateToken"].as_str().unwrap();
    if id == "cumulative" {
        let synthesis = json!({
            "stateToken": state_token,
            "disposition": disposition,
            "rationale": rationale,
            "discussion": "Complete fixture discussion was examined.",
            "unresolvedConcerns": [],
            "evidence": evidence,
            "selfAuthoredExemptions": []
        });
        return work(
            root,
            provider,
            "synthesize",
            snapshot,
            &["--synthesis-path".into(), synthesis.to_string()],
        );
    }
    let conclusions = json!({
        "stateToken": state_token,
        "groups": [{
            "changes": [id],
            "disposition": disposition,
            "rationale": rationale,
            "evidence": evidence,
            "selfAuthoredExemptions": []
        }]
    });
    work(
        root,
        provider,
        "conclude",
        snapshot,
        &["--conclusions-path".into(), conclusions.to_string()],
    )
}

/// Extracts a required retired flag value before translating the command.
fn argument<'a>(arguments: &'a [String], flag: &str) -> &'a str {
    arguments
        .windows(2)
        .find(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
        .unwrap()
}

/// Completes the ordinary insignificant assessment used by publication fault matrices.
fn assess(root: &Path, provider: &Provider, snapshot: &str, prepared: &Value) {
    assess_as(root, provider, snapshot, prepared, "insignificant");
}

/// Shares complete evidence coverage while varying the cumulative policy decision.
fn assess_as(
    root: &Path,
    provider: &Provider,
    snapshot: &str,
    prepared: &Value,
    disposition: &str,
) {
    let changes = assessment_changes(root, snapshot);
    if let Some(returned) = prepared.get("changes").and_then(Value::as_array) {
        assert_eq!(
            returned.len(),
            changes.len(),
            "Incomplete assessment inventory"
        );
        assert_eq!(
            returned
                .iter()
                .map(|change| change["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            changes
                .iter()
                .map(|change| change["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            "Assessment inventory order changed"
        );
    }
    assert_eq!(
        changes.len(),
        usize::try_from(
            prepared["changeCount"]
                .as_u64()
                .unwrap_or_else(|| panic!("{prepared}"))
        )
        .unwrap()
    );
    let mut references = vec!["policy".to_owned(), "discussion".to_owned()];
    references.extend(
        changes
            .iter()
            .map(|change| format!("{}:patch", change["id"].as_str().unwrap())),
    );
    let recorded = read_evidence_batch(
        root,
        provider,
        snapshot,
        prepared["readToken"]
            .as_str()
            .unwrap_or_else(|| panic!("{prepared}")),
        &references,
    );

    let mut groups = Vec::with_capacity(changes.len());
    for change in &changes {
        let id = change["id"].as_str().unwrap();
        groups.push(json!({
            "changes": [id],
            "disposition": "insignificant",
            "rationale": concat!(
                "The complete fixture change has no substantial behavior or usage change, ",
                "material correctness or performance regression, or new public-API ",
                "guideline violation."
            ),
            "evidence": [format!("{id}:patch")]
        }));
    }

    let recorded = if groups.is_empty() {
        recorded
    } else {
        let conclusions = json!({
            "stateToken": recorded["stateToken"],
            "groups": groups
        });
        work(
            root,
            provider,
            "conclude",
            snapshot,
            &["--conclusions-path".into(), conclusions.to_string()],
        )
        .unwrap()
    };
    if let Some(previous) = prepared["cumulativeDigest"].as_str() {
        let before = work(root, provider, "assessment", snapshot, &[]).unwrap();
        let stale_synthesis = json!({
            "stateToken": previous,
            "disposition": disposition,
            "rationale": "A stale transaction cannot replace the final judgment.",
            "discussion": "The complete fixture discussion was examined.",
            "unresolvedConcerns": [],
            "evidence": ["policy", "discussion"],
            "selfAuthoredExemptions": []
        });
        work(
            root,
            provider,
            "synthesize",
            snapshot,
            &["--synthesis-path".into(), stale_synthesis.to_string()],
        )
        .unwrap_err();
        assert_eq!(
            work(root, provider, "assessment", snapshot, &[]).unwrap(),
            before
        );
    }
    let synthesis = json!({
        "stateToken": recorded["stateToken"],
        "disposition": disposition,
        "rationale": match disposition {
            "significant" => "A substantial behavior or usage change requires a separate review.",
            "uncertain" => "Missing contract context prevents assessing correctness.",
            _ => "Combined fixture changes have no substantial behavior or usage change, material correctness or performance regression, or new public-API guideline violation; discussion has no new objection.",
        },
        "discussion": "The complete fixture discussion was examined.",
        "unresolvedConcerns": [],
        "evidence": ["policy", "discussion"],
        "selfAuthoredExemptions": []
    });
    work(
        root,
        provider,
        "synthesize",
        snapshot,
        &["--synthesis-path".into(), synthesis.to_string()],
    )
    .unwrap();
    work(root, provider, "complete", snapshot, &[]).unwrap();
}

/// Validates one bounded batch page against the complete read contract.
struct ReadBatchState<'a> {
    references: &'a [String],
    offsets: Vec<u64>,
    totals: Vec<Option<u64>>,
    completed: Vec<bool>,
    delivered: Vec<String>,
}

impl<'a> ReadBatchState<'a> {
    fn new(references: &'a [String]) -> Self {
        Self {
            references,
            offsets: vec![0; references.len()],
            totals: vec![None; references.len()],
            completed: vec![false; references.len()],
            delivered: vec![String::new(); references.len()],
        }
    }
}

/// Validates one bounded batch page against the complete read contract.
fn validate_read_batch_page(
    response: &Value,
    snapshot: &str,
    read_token: &str,
    state: &mut ReadBatchState<'_>,
    limit: usize,
) -> bool {
    assert!(serde_json::to_vec_pretty(response).unwrap().len() < 16_384);
    assert_eq!(response["snapshotDigest"], snapshot);
    assert_eq!(response["readToken"], read_token);
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), state.references.len());
    assert_eq!(items.len(), state.offsets.len());
    assert_eq!(items.len(), state.totals.len());
    assert_eq!(items.len(), state.completed.len());
    assert_eq!(items.len(), state.delivered.len());

    for (index, (item, reference)) in items.iter().zip(state.references).enumerate() {
        assert_eq!(item["reference"], *reference);
        assert_eq!(item["offset"], state.offsets[index]);
        let total = item["totalCharacters"].as_u64().unwrap();
        assert_eq!(*state.totals[index].get_or_insert(total), total);
        let page = item["text"].as_str().unwrap();
        let length = u64::try_from(page.chars().count()).unwrap();
        assert!(length > 0, "{reference}: empty evidence page");
        assert!(length <= u64::try_from(limit).unwrap());
        let next = state.offsets[index]
            .checked_add(length)
            .expect("Evidence cursor overflow");

        if state.completed[index] {
            assert_eq!(item["complete"], true);
            assert!(item["nextOffset"].is_null());
            assert_eq!(next, total);
        } else if item["complete"] == true {
            assert!(item["nextOffset"].is_null());
            assert_eq!(next, total);
            state.delivered[index].push_str(page);
            state.completed[index] = true;
        } else {
            assert_eq!(item["nextOffset"].as_u64(), Some(next));
            assert!(next > state.offsets[index]);
            assert!(next < total);
            state.delivered[index].push_str(page);
            state.offsets[index] = next;
        }
    }

    state.completed.iter().all(|complete| *complete)
}

/// Reads complete reference sets atomically in bounded four-item transactions.
fn read_evidence_batch(
    root: &Path,
    provider: &Provider,
    snapshot: &str,
    read_token: &str,
    references: &[String],
) -> Value {
    let mut final_response = None;
    for group in references.chunks(4) {
        let mut state = ReadBatchState::new(group);
        loop {
            let request = json!({
                "readToken": read_token,
                "items": group.iter().zip(&state.offsets).map(|(reference, offset)|
                    json!({"reference": reference, "offset": offset, "limit": 4096})
                ).collect::<Vec<_>>()
            });
            let response = work(
                root,
                provider,
                "read-batch",
                snapshot,
                &["--batch-path".into(), request.to_string()],
            )
            .unwrap();
            if validate_read_batch_page(&response, snapshot, read_token, &mut state, 4096) {
                final_response = Some(response);
                break;
            }
        }
        for (reference, (text, total)) in group.iter().zip(state.delivered.iter().zip(state.totals))
        {
            assert_eq!(
                u64::try_from(text.chars().count()).unwrap(),
                total.unwrap(),
                "{reference}"
            );
        }
    }
    final_response.expect("At least one evidence reference is required")
}

/// Loads the complete immutable inventory instead of treating a worker response page as complete.
fn assessment_changes(root: &Path, snapshot: &str) -> Vec<Value> {
    let exact = root.join(format!("run.json.evidence.{snapshot}.json"));
    let path = if exact.exists() {
        exact
    } else {
        let mut evidence = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with("run.json.evidence.") && name.ends_with(".json")
                    })
            });
        let path = evidence.next().expect("Persisted source inventory");
        assert!(
            evidence.next().is_none(),
            "Ambiguous persisted source inventory for {snapshot}"
        );
        path
    };
    let evidence = serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap();
    evidence["inventory"]["changes"].as_array().unwrap().clone()
}

/// Uses actual persisted read commands without retesting tiny pages in every matrix.
fn read_evidence(
    root: &Path,
    provider: &Provider,
    snapshot: &str,
    reference: &str,
    limit: Option<NonZeroUsize>,
    mut text: Option<&mut String>,
) {
    // Match Command::Read's ordinary default and Assessment::read's response cap.
    let page_limit = limit.map_or(4096, NonZeroUsize::get).min(16_384);
    let mut offset = 0;
    let mut pages = 0;
    let mut total_chars = 0;
    let mut total_length = None;

    loop {
        let mut arguments = vec![
            "--reference".into(),
            reference.into(),
            "--offset".into(),
            offset.to_string(),
        ];
        if let Some(limit) = limit {
            arguments.extend(["--limit".into(), limit.to_string()]);
        }

        let read = work(root, provider, "read", snapshot, &arguments).unwrap();
        assert!(serde_json::to_vec_pretty(&read).unwrap().len() < 16_384);
        assert_eq!(read["snapshotDigest"], snapshot);
        assert_eq!(read["reference"], reference);
        assert_eq!(read["offset"], offset);
        let reported_length = usize::try_from(read["totalCharacters"].as_u64().unwrap()).unwrap();
        let expected_length = *total_length.get_or_insert(reported_length);
        assert_eq!(reported_length, expected_length);
        assert!(
            pages < expected_length.max(1),
            "Evidence exceeded its captured length"
        );
        let page = read["text"].as_str().unwrap();
        let length = page.chars().count();
        assert!(length <= page_limit);
        total_chars += length;
        // Only exact-content scenarios need another copy of the complete document.
        if let Some(text) = &mut text {
            text.push_str(page);
        }
        pages += 1;

        if read["complete"] == true {
            assert!(read["nextOffset"].is_null());
            break;
        }

        // Serialized byte bounds may shorten a Unicode/escaped page below the requested characters.
        assert!(length > 0);
        let next = read["nextOffset"].as_u64().unwrap();
        assert_eq!(next, offset + u64::try_from(length).unwrap());
        assert!(next > offset);
        offset = next;
    }

    assert_eq!(Some(total_chars), total_length);
}

/// Notice publication carries the same immutable snapshot and attribution as approval.
fn notify(root: &Path, provider: &Provider, snapshot: &str) -> Result<Value, AppError> {
    work(
        root,
        provider,
        "notify",
        snapshot,
        &["--attribution".into(), "[Copilot speaking]".into()],
    )
}

/// Refresh remains an orchestrator operation and cannot manufacture semantic judgments.
fn refresh(root: &Path, provider: &Provider) -> Result<Value, AppError> {
    invoke(
        root,
        provider,
        "refresh",
        &["--pull-request-id".into(), provider.number.to_string()],
    )
}

/// Runs a timed refresh with the same exact replay boundary as ordinary refreshes.
fn refresh_at(root: &Path, provider: &Provider, clock: &dyn Clock) -> Result<Value, AppError> {
    invoke_at(
        root,
        provider,
        "refresh",
        &["--pull-request-id".into(), provider.number.to_string()],
        clock,
    )
}

/// Recorded providers remain at the end of their one complete source preparation.
fn assert_recorded_preparation_complete(provider: &Provider) {
    let Some(replies) = &provider.git_replies else {
        return;
    };
    assert!(!replies.is_empty(), "Recorded Git sequence cannot be empty");
    assert_eq!(
        provider.git_position.get(),
        replies.len(),
        "Recorded source preparation must remain consumed exactly once"
    );
}

/// Rejects incomplete or extended Git replay for one post-endpoint transaction.
fn assert_recorded_phase_complete(provider: &Provider, phase: &str) {
    let replies = provider
        .git_replies
        .as_ref()
        .unwrap_or_else(|| panic!("Missing recorded {phase} Git phase"));
    assert_eq!(
        provider.git_position.get(),
        replies.len(),
        "Recorded {phase} Git phase was not consumed exactly"
    );
}

fn replay_stale_preflight_publication(
    root: &Path,
    provider: &mut Provider,
    replay: &RecordedStalePreflight,
    snapshot: &str,
    disposition: &str,
) {
    provider.replay_recorded_phase(&replay.stale_publication);
    if disposition == "insignificant" {
        assert_eq!(
            publish(root, provider, snapshot).unwrap()["items"][0]["status"],
            "staleDuringExecution"
        );
    } else {
        assert_eq!(
            ss_ai::classification(&notify(root, provider, snapshot).unwrap_err()),
            ss_ai_runtime::ErrorKind::StaleEvidence
        );
    }
    assert_recorded_phase_complete(provider, "stale publication");
    assert_eq!(provider.writes.get(), 0);
    let stale = invoke(root, provider, "results", &[]).unwrap();
    assert_eq!(stale["items"][0]["status"], "staleDuringExecution");
    if disposition == "uncertain" {
        let record: Value =
            serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
        assert_eq!(record["inventory"][0]["executionError"]["kind"], "service");
    }
}

fn replay_refreshed_publication(
    root: &Path,
    provider: &mut Provider,
    replay: &RecordedStalePreflight,
    current: &str,
    ado: bool,
    disposition: &str,
) {
    provider.replay_recorded_phase(&replay.final_publication);
    let result = if disposition == "insignificant" {
        publish(root, provider, current).unwrap()
    } else {
        notify(root, provider, current).unwrap()
    };
    let writes = provider.writes.get();
    assert_eq!(writes, 1);
    if disposition == "insignificant" {
        assert_eq!(
            result["items"][0]["status"], "reapproved",
            "{ado}: {result}"
        );
    } else {
        assert_eq!(
            result["items"][0]["status"],
            if disposition == "uncertain" {
                "failed"
            } else {
                "needsReview"
            }
        );
    }
    assert_recorded_phase_complete(provider, "final publication");
    assert_eq!(provider.writes.get(), writes);
    if disposition == "insignificant" {
        provider.replay_recorded_phase(&replay.idempotent_publication);
        publish(root, provider, current).unwrap();
        assert_recorded_phase_complete(provider, "idempotent publication");
        assert_eq!(provider.writes.get(), writes);
    }
}

/// Draft preflight removes the PR even after ordinary stale retries are exhausted.
fn draft_conversion_during_publication_is_removed(ado: bool, disposition: &str, retries: usize) {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("run");
    let provider = repository.provider(ado);
    let (mut snapshot, mut prepared) = prepare(&root, &provider, false);
    for attempt in 0..retries {
        assess_as(&root, &provider, &snapshot, &prepared, disposition);
        let key = if ado { "description" } else { "body" };
        provider.evidence.borrow_mut()["pullRequest"][key] =
            json!(format!("Changed discussion {attempt}"));
        if disposition == "insignificant" {
            assert_eq!(
                publish(&root, &provider, &snapshot).unwrap()["items"][0]["status"],
                "staleDuringExecution"
            );
        } else {
            assert_eq!(
                ss_ai::classification(&notify(&root, &provider, &snapshot).unwrap_err()),
                ss_ai_runtime::ErrorKind::StaleEvidence
            );
        }
        provider.replay_recorded_phase_after_transition("discussion movement");
        let refreshed = refresh(&root, &provider).unwrap();
        assert_eq!(
            refreshed["items"][0]["staleRecovery"]["attempts"],
            attempt + 1
        );
        refreshed["items"][0]["snapshotDigest"]
            .as_str()
            .unwrap()
            .clone_into(&mut snapshot);
        prepared = prepare_inventory(&root, &provider, &snapshot);
    }
    assess_as(&root, &provider, &snapshot, &prepared, disposition);
    provider.evidence.borrow_mut()["pullRequest"][if ado { "isDraft" } else { "draft" }] =
        json!(true);
    let result = if disposition == "insignificant" {
        publish(&root, &provider, &snapshot).unwrap()
    } else {
        notify(&root, &provider, &snapshot).unwrap()
    };
    assert_eq!(provider.writes.get(), 0);
    assert_eq!(result["state"], "complete");
    assert_eq!(result["items"], json!([]));
    assert_eq!(result["counts"]["open"], 1);
    let record: Value = serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
    assert_eq!(record["inventory"].as_array().unwrap().len(), 1);
    assert_eq!(record["inventory"][0]["pullRequestId"], 2);
}

/// Source movement forces a new exact-source assessment on both publication paths.
fn stale_preflight_recovery_reassesses_source_before_any_effect() {
    let repository = stale_preflight_repository();
    let native = repository.identity();
    let shared = &repository;
    thread::scope(|threads| {
        for (ado, disposition) in [
            (false, "insignificant"),
            (false, "significant"),
            (false, "uncertain"),
            (true, "insignificant"),
            (true, "significant"),
            (true, "uncertain"),
        ] {
            threads.spawn(move || {
                stale_preflight_recovery_on_shared_source(shared, ado, disposition);
            });
        }
    });
    repository.assert_unchanged(&native);
}

/// Runs one exact-replay stale transition against the one shared changed repository.
fn stale_preflight_recovery_on_shared_source(
    repository: &StalePreflightRepository,
    ado: bool,
    disposition: &str,
) {
    let old = &SOURCE_REPOSITORY_TEMPLATE.old;
    let changed = &repository.changed;
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("run");
    let recorded = RecordedSources::get();
    let mut provider = recorded.provider(ado);
    repository
        .repository
        .path()
        .clone_into(&mut provider.repository);
    let (snapshot, prepared) = prepare(&root, &provider, false);
    // Recovery tests target freshness, so use the native default evidence page size.
    assess_as(&root, &provider, &snapshot, &prepared, disposition);
    let unchanged = fs::read(root.join("run.json")).unwrap();
    let recorded_position = provider.git_position.get();
    assert_eq!(
        ss_ai::classification(&refresh(&root, &provider).unwrap_err()),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    assert_eq!(
        provider.git_position.get(),
        recorded_position,
        "A failed refresh must not consume recorded Git"
    );
    assert_eq!(fs::read(root.join("run.json")).unwrap(), unchanged);
    assert_eq!(provider.writes.get(), 0);
    move_stale_preflight_endpoint(&provider, changed);
    let key = RecordedStalePreflightKey::from_provider(
        &provider,
        old,
        &SOURCE_REPOSITORY_TEMPLATE.new,
        changed,
    );
    let replay = RecordedStalePreflight::get(&key, ado);
    replay_stale_preflight_publication(&root, &mut provider, replay, &snapshot, disposition);
    provider.replay_recorded_phase(&replay.refreshed_preparation);
    let refreshed = refresh(&root, &provider).unwrap();
    assert_eq!(refreshed["items"][0]["status"], "assessmentRequired");
    assert_eq!(refreshed["items"][0]["staleRecovery"]["attempts"], 1);
    assert!(refreshed["items"][0]["assessmentDigest"].is_null());
    assert!(refreshed["items"][0]["publication"].is_null());
    let current = refreshed["items"][0]["snapshotDigest"].as_str().unwrap();
    assert_ne!(current, snapshot);
    let prepared = prepare_inventory(&root, &provider, current);
    assert_eq!(prepared["oldCommit"], old.as_str());
    assert_eq!(prepared["newCommit"], changed.as_str());
    assert_recorded_phase_complete(&provider, "refreshed preparation");
    work(&root, &provider, "complete", current, &[]).unwrap_err();
    assess_as(&root, &provider, current, &prepared, disposition);
    assert_eq!(provider.writes.get(), 0);
    replay_refreshed_publication(&root, &mut provider, replay, current, ado, disposition);
    refresh(&root, &provider).unwrap_err();
}

/// Continuous discussion movement consumes the persisted budget, including uncertainty.
fn stale_notification_recovery_exhausts_without_remote_writes(ado: bool, disposition: &str) {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("run");
    let provider = repository.provider(ado);
    let (mut snapshot, mut prepared) = prepare(&root, &provider, false);
    for attempt in 0..=2 {
        // Native-sized pages keep repeated assessment focused on freshness rather than paging.
        assess_as(&root, &provider, &snapshot, &prepared, disposition);
        let key = if ado { "description" } else { "body" };
        provider.evidence.borrow_mut()["pullRequest"][key] =
            json!(format!("Changed discussion {attempt}"));
        notify(&root, &provider, &snapshot).unwrap_err();
        if attempt == 2 {
            assert_eq!(
                ss_ai::classification(&refresh(&root, &provider).unwrap_err()),
                ss_ai_runtime::ErrorKind::RetryExhausted
            );
            break;
        }
        provider.replay_recorded_phase_after_transition("discussion movement");
        let refreshed = refresh(&root, &provider).unwrap();
        assert_eq!(
            refreshed["items"][0]["staleRecovery"]["attempts"],
            attempt + 1
        );
        refreshed["items"][0]["snapshotDigest"]
            .as_str()
            .unwrap()
            .clone_into(&mut snapshot);
        prepared = prepare_inventory(&root, &provider, &snapshot);
    }
    let result = invoke(&root, &provider, "results", &[]).unwrap();
    assert_eq!(result["state"], "partial");
    assert_eq!(result["items"][0]["status"], "failed");
    assert_eq!(result["items"][0]["error"]["kind"], "retryExhausted");
    assert_eq!(
        result["items"][0]["staleRecovery"],
        json!({"attempts":2, "limit":2, "exhausted":true})
    );
    assert_eq!(provider.writes.get(), 0);
    refresh(&root, &provider).unwrap_err();
    notify(&root, &provider, &snapshot).unwrap_err();
    assert_eq!(provider.writes.get(), 0);
}

/// A recapture must reject old workers even if evidence and clock time return to their prior values.
fn repeated_observation_has_a_distinct_snapshot() {
    let repository = RecordedSources::get();

    for ado in [false, true] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("run");
        let provider = repository.provider(ado);
        let (original, prepared) = prepare(&root, &provider, false);
        assess_as(&root, &provider, &original, &prepared, "significant");

        let key = if ado { "description" } else { "body" };
        let original_description = provider.evidence.borrow()["pullRequest"].get(key).cloned();
        provider.evidence.borrow_mut()["pullRequest"][key] = json!("Temporary discussion change");
        assert_eq!(
            ss_ai::classification(&notify(&root, &provider, &original).unwrap_err()),
            ss_ai_runtime::ErrorKind::StaleEvidence
        );
        let mut evidence = provider.evidence.borrow_mut();
        let pull_request = evidence["pullRequest"].as_object_mut().unwrap();
        if let Some(description) = original_description {
            pull_request.insert(key.to_owned(), description);
        } else {
            pull_request.remove(key);
        }
        drop(evidence);

        provider.replay_recorded_phase_after_transition("evidence restoration");
        let refreshed = refresh(&root, &provider).unwrap();
        let snapshot = refreshed["items"][0]["snapshotDigest"].as_str().unwrap();
        assert_ne!(snapshot, original);
        assert_eq!(refreshed["items"][0]["staleRecovery"]["attempts"], 1);
        assert_eq!(provider.writes.get(), 0);

        let prepared = prepare_inventory(&root, &provider, snapshot);
        assess_as(&root, &provider, snapshot, &prepared, "significant");
        notify(&root, &provider, snapshot).unwrap();
        assert_eq!(provider.writes.get(), 1);
    }
}

/// Capture races recover in live and dry-run modes without bypassing authority.
fn stale_inspection_recovery_is_bounded_and_rechecks_authority() {
    let repository = RecordedSources::get();
    for ado in [false, true] {
        for dry_run in [false, true] {
            for settle in [false, true] {
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("run");
                let provider = repository.provider(ado);
                provider.fault.set("movingCapture");
                let initial = discover_inspect(&root, &provider, dry_run);
                assert_eq!(initial["items"][0]["status"], "staleDuringExecution");
                if settle {
                    provider.fault.set("");
                    if ado {
                        provider.ado_vote(-10, 41, "2026-09-28T09:07:00Z");
                    } else {
                        provider.later("CHANGES_REQUESTED");
                    }
                    let result = refresh(&root, &provider).unwrap();
                    assert_eq!(result["items"][0]["status"], "ineligible");
                    assert_eq!(result["state"], "complete");
                } else {
                    for attempt in 1..=2 {
                        let result = refresh(&root, &provider).unwrap();
                        assert_eq!(result["items"][0]["status"], "staleDuringExecution");
                        assert_eq!(result["items"][0]["staleRecovery"]["attempts"], attempt);
                    }
                    assert_eq!(
                        ss_ai::classification(&refresh(&root, &provider).unwrap_err()),
                        ss_ai_runtime::ErrorKind::RetryExhausted
                    );
                    let reads = provider.target_reads.get();
                    refresh(&root, &provider).unwrap_err();
                    assert_eq!(provider.target_reads.get(), reads);
                }
                assert_eq!(provider.writes.get(), 0);
                assert_eq!(provider.fetches.get(), 0);
            }
        }
    }
}

/// An uncertain notice remains bound to its original attempt after stale recovery.
fn stale_refresh_preserves_unknown_notice() {
    let repository = RecordedSources::get();
    for ado in [false, true] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("run");
        let provider = repository.provider(ado);
        let (snapshot, prepared) = prepare(&root, &provider, false);
        assess_as(&root, &provider, &snapshot, &prepared, "significant");
        let key = if ado { "description" } else { "body" };
        provider.evidence.borrow_mut()["pullRequest"][key] = json!("Changed before notice.");
        notify(&root, &provider, &snapshot).unwrap_err();
        provider.replay_recorded_phase_after_transition("discussion movement");
        let refreshed = refresh(&root, &provider).unwrap();
        let snapshot = refreshed["items"][0]["snapshotDigest"].as_str().unwrap();
        let prepared = prepare_inventory(&root, &provider, snapshot);
        assess_as(&root, &provider, snapshot, &prepared, "significant");
        provider.fault.set("noticeUnknown");
        notify(&root, &provider, snapshot).unwrap_err();
        let before = fs::read(root.join("run.json")).unwrap();
        assert_eq!(provider.writes.get(), 1);
        assert_eq!(
            ss_ai::classification(&refresh(&root, &provider).unwrap_err()),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert_eq!(fs::read(root.join("run.json")).unwrap(), before);
        assert_eq!(provider.writes.get(), 1);
    }
}
/// Exercises both providers' persistent refusal and independent-approval reset.
fn needs_review_notices_short_circuit_and_expire_only_after_external_approval(
    repository: &Sources,
) {
    let new = &repository.new;
    for ado in [false, true] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("first");
        let provider = repository.provider(ado);
        let (snapshot, prepared) = prepare(&root, &provider, false);
        assess_as(&root, &provider, &snapshot, &prepared, "significant");
        let overlapping = scope.path().join("overlapping");
        provider.replay_recorded_phase_after_transition("independent run creation");
        let (overlapping_snapshot, overlapping_prepared) = prepare(&overlapping, &provider, false);
        assess_as(
            &overlapping,
            &provider,
            &overlapping_snapshot,
            &overlapping_prepared,
            "significant",
        );
        publish(&root, &provider, &snapshot).unwrap_err();
        let result = notify(&root, &provider, &snapshot).unwrap();
        assert_eq!(result["state"], "complete");
        assert_eq!(result["items"][0]["status"], "needsReview");
        assert_eq!(
            result["items"][0]["reviewNotice"]["createdAt"],
            "2026-09-28T09:05:00Z"
        );
        assert_eq!(provider.writes.get(), 1);
        notify(&root, &provider, &snapshot).unwrap();
        let shared = notify(&overlapping, &provider, &overlapping_snapshot).unwrap();
        assert_eq!(
            shared["items"][0]["reviewNotice"],
            result["items"][0]["reviewNotice"]
        );
        assert_eq!(provider.writes.get(), 1);
        let body = if ado {
            provider.evidence.borrow()["threads"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["comments"][0]["content"]
                .as_str()
                .unwrap()
                .to_owned()
        } else {
            provider.evidence.borrow()["comments"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["body"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert!(body.starts_with("[Copilot speaking]"));
        assert!(body.contains("<!-- ss-autoreapprove-needs-review "));
        assert!(
            body.contains("## Automatic reapproval withheld\n\n### Reasons (nonexhaustive)\n\n- ")
        );
        assert!(!body.contains("Material discussion:"));
        assert_eq!(provider.reset_writes.get(), usize::from(ado));
        let fetches = provider.fetches.get();
        let retained = discover_inspect(&scope.path().join("retained"), &provider, false);
        assert_eq!(retained["items"][0]["status"], "needsReview");
        assert_eq!(
            retained["items"][0]["reviewNotice"],
            result["items"][0]["reviewNotice"]
        );
        assert_eq!(
            provider.fetches.get(),
            fetches,
            "Retained notices skip source work"
        );
        assert_eq!(provider.writes.get(), 1);
        if ado {
            // An external positive vote on the same source is a new approval event.
            provider.ado_vote(10, 40, "2026-09-28T09:06:00Z");
        } else {
            provider.later("APPROVED");
            provider.evidence.borrow_mut()["reviews"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap()["submitted_at"] = json!("2026-09-28T09:06:00Z");
        }
        provider.replay_recorded_phase_after_transition("external approval");
        let reset = discover_inspect(&scope.path().join("reset"), &provider, false);
        assert_eq!(reset["items"][0]["status"], "alreadyValid");
        if ado {
            provider.ado_push();
            provider.evidence.borrow_mut()["iterations"][2]["createdDate"] =
                json!("2026-09-28T09:08:00Z");
        } else {
            let mut evidence = provider.evidence.borrow_mut();
            evidence["reviews"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap()["state"] = json!("DISMISSED");
            evidence["timeline"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap()["state"] = json!("DISMISSED");
            evidence["timeline"].as_array_mut().unwrap().push(json!({
                "__typename": "ReviewDismissedEvent", "id": "later-dismissal",
                "review": {"id": "later-review"}, "previousReviewState": "APPROVED",
                "createdAt": "2026-09-28T09:08:00Z",
                "pullRequestCommit": {"commit": {"oid": new}}
            }));
        }
        let resumed = discover_inspect(&scope.path().join("resumed"), &provider, true);
        assert_eq!(resumed["items"][0]["status"], "assessmentRequired");
        assert_eq!(provider.writes.get(), 1);
    }
}

/// Clears retained approvals without replacing independent later decisions or replaying writes.
fn refusal_resets_only_captured_positive_approvals(repository: &Sources) {
    thread::scope(|scope| {
        for (ado, fault) in [false, true].into_iter().flat_map(|ado| {
            [
                "",
                "dryRun",
                "lostResetReply",
                "resetUnknown",
                "resetRefused",
                "concurrentApproval",
                "concurrentNegative",
                "concurrentFlag",
                "approvalHistoryDeleted",
                "historyNegative",
                "historyWithdrawal",
            ]
            .map(move |fault| (ado, fault))
        }) {
            if !ado
                && matches!(
                    fault,
                    "approvalHistoryDeleted"
                        | "historyNegative"
                        | "historyWithdrawal"
                        | "concurrentFlag"
                )
            {
                continue;
            }
            scope.spawn(move || {
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("reset");
                let provider = repository.provider(ado);
                if !ado {
                    let mut evidence = provider.evidence.borrow_mut();
                    evidence["reviews"][1]["state"] = json!("APPROVED");
                    evidence["timeline"][1]["state"] = json!("APPROVED");
                    evidence["timeline"].as_array_mut().unwrap().remove(2);
                    evidence["policy"]["requireLastPushApproval"] = json!(true);
                    // Another account's positive decision is not part of this account's reset.
                    evidence["reviews"][0]["state"] = json!("APPROVED");
                    evidence["timeline"][0]["state"] = json!("APPROVED");
                }
                let (snapshot, prepared) = prepare(&root, &provider, fault == "dryRun");
                assess_as(&root, &provider, &snapshot, &prepared, "significant");
                provider.fault.set(fault);
                let result = notify(&root, &provider, &snapshot);
                if matches!(
                    fault,
                    "dryRun" | "resetUnknown" | "resetRefused" | "approvalHistoryDeleted"
                ) {
                    result.unwrap_err();
                    notify(&root, &provider, &snapshot).unwrap_err();
                } else {
                    assert!(result.unwrap()["items"][0]["reviewNotice"].is_object());
                    notify(&root, &provider, &snapshot).unwrap();
                }
                let should_reset = !matches!(fault, "dryRun" | "approvalHistoryDeleted")
                    && !(ado
                        && matches!(
                            fault,
                            "concurrentApproval"
                                | "concurrentNegative"
                                | "concurrentFlag"
                                | "historyNegative"
                                | "historyWithdrawal"
                        ));
                assert_eq!(
                    provider.reset_writes.get(),
                    usize::from(should_reset),
                    "ADO={ado}: {fault}"
                );
                assert_eq!(
                    provider.writes.get(),
                    usize::from(fault != "dryRun"),
                    "Comments must not repeat: ADO={ado}: {fault}"
                );
                assert_refusal_reset_standing(&provider, fault);
                if matches!(fault, "resetUnknown" | "resetRefused") {
                    // Removing the transport fault must not turn a previous write into retry permission.
                    provider.fault.set("");
                    notify(&root, &provider, &snapshot).unwrap_err();
                    assert_eq!(provider.reset_writes.get(), 1);
                    let run = invoke(&root, &provider, "results", &[]).unwrap();
                    assert_eq!(run["state"], "failed");
                    let path = host_journal(&scope.path().join("host-store/review-notices"));
                    let before = fs::read(&path).unwrap();
                    let mut incompatible: Value = serde_json::from_slice(&before).unwrap();
                    incompatible["schemaVersion"] = json!(1);
                    let incompatible = serde_json::to_vec(&incompatible).unwrap();
                    fs::write(&path, &incompatible).unwrap();
                    let calls = provider.service_calls.get();
                    assert_eq!(
                        ss_ai::classification(&notify(&root, &provider, &snapshot).unwrap_err()),
                        ss_ai_runtime::ErrorKind::InvalidState
                    );
                    assert_eq!(provider.service_calls.get(), calls);
                    assert_eq!(fs::read(&path).unwrap(), incompatible);
                    fs::write(&path, before).unwrap();
                    // Manual clearing settles a failed reset without replaying the refused request.
                    if ado {
                        provider.ado_remove_reviewer();
                    } else {
                        let mut evidence = provider.evidence.borrow_mut();
                        evidence["reviews"][1]["state"] = json!("DISMISSED");
                        evidence["timeline"][1]["state"] = json!("DISMISSED");
                        evidence["timeline"].as_array_mut().unwrap().push(json!({
                            "__typename": "ReviewDismissedEvent", "id": "manual-reset",
                            "review": {"id": "review-2"}, "previousReviewState": "APPROVED",
                            "createdAt": "2026-09-28T09:07:00Z", "pullRequestCommit": null
                        }));
                    }
                    assert!(
                        notify(&root, &provider, &snapshot).unwrap()["items"][0]["reviewNotice"]
                            .is_object()
                    );
                    assert_eq!(provider.reset_writes.get(), 1);
                    assert_eq!(provider.writes.get(), 1);
                }
            });
        }
    });
}

/// Provider standing distinguishes a cleared old approval from a preserved independent decision.
fn assert_refusal_reset_standing(provider: &Provider, fault: &str) {
    let evidence = provider.evidence.borrow();
    if provider.ado {
        match fault {
            "concurrentNegative" | "historyNegative" => {
                assert_eq!(evidence["reviewers"][0]["vote"], -10, "{fault}");
            }
            "dryRun"
            | "resetUnknown"
            | "resetRefused"
            | "concurrentApproval"
            | "concurrentFlag"
            | "approvalHistoryDeleted" => {
                assert_eq!(evidence["reviewers"][0]["vote"], 10, "{fault}");
                if fault == "concurrentFlag" {
                    assert_eq!(evidence["reviewers"][0]["isFlagged"], true);
                } else {
                    assert_ne!(evidence["reviewers"][0]["isFlagged"].as_bool(), Some(true));
                }
            }
            "historyWithdrawal" => {
                assert_eq!(evidence["reviewers"][0]["vote"], 0, "{fault}");
            }
            _ => {
                assert!(
                    evidence["reviewers"].as_array().unwrap().is_empty(),
                    "{fault}"
                );
            }
        }
    } else {
        assert_eq!(
            evidence["reviews"][0]["state"], "APPROVED",
            "Other reviewers retain their approval"
        );
        assert_eq!(
            evidence["reviews"][1]["state"],
            if matches!(fault, "dryRun" | "resetUnknown" | "resetRefused") {
                "APPROVED"
            } else {
                "DISMISSED"
            }
        );
        if matches!(fault, "concurrentApproval" | "concurrentNegative") {
            assert_eq!(
                evidence["reviews"].as_array().unwrap().last().unwrap()["state"],
                if fault == "concurrentApproval" {
                    "APPROVED"
                } else {
                    "CHANGES_REQUESTED"
                }
            );
        }
    }
}

/// A pending reset preserves a new request for the account's human attention.
fn flagged_reviewer_is_preserved_during_pending_reset_recovery(repository: &Sources) {
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("flagged-recovery");
    let provider = repository.provider(true);
    let (snapshot, prepared) = prepare(&root, &provider, false);
    assess_as(&root, &provider, &snapshot, &prepared, "significant");
    provider.fault.set("postReadFailure");
    assert_eq!(
        ss_ai::classification(&notify(&root, &provider, &snapshot).unwrap_err()),
        ss_ai_runtime::ErrorKind::AmbiguousWrite
    );
    assert_eq!(provider.reset_writes.get(), 0);
    let path = host_journal(&scope.path().join("host-store/review-notices"));
    let pending: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(pending["attempts"][0]["resets"][0]["state"], "pending");

    provider.fault.set("");
    provider.evidence.borrow_mut()["reviewers"][0]["isFlagged"] = json!(true);
    let recovered = notify(&root, &provider, &snapshot).unwrap();
    assert_eq!(recovered["items"][0]["status"], "needsReview");
    assert_eq!(provider.reset_writes.get(), 0);
    let evidence = provider.evidence.borrow();
    assert_eq!(evidence["reviewers"][0]["vote"], 10);
    assert_eq!(evidence["reviewers"][0]["isFlagged"], true);
    drop(evidence);
    let verified: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(verified["attempts"][0]["state"], "verified");
    assert_eq!(verified["attempts"][0]["resets"][0]["state"], "verified");
}

/// Verifies that dry runs and uncertain comment effects never issue another POST.
fn notice_dry_runs_refusals_and_uncertain_effects_do_not_duplicate_writes(repository: &Sources) {
    thread::scope(|scope| {
        for (ado, fault) in [false, true].into_iter().flat_map(|ado| {
            [
                "dryRun",
                "uncertain",
                "noticeRefused",
                "lostNoticeReply",
                "noticeUnknown",
                "postReadFailure",
                "prePush",
            ]
            .map(move |fault| (ado, fault))
        }) {
            scope.spawn(move || {
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("first");
                let provider = repository.provider(ado);
                let (snapshot, prepared) = prepare(&root, &provider, fault == "dryRun");
                assess_as(
                    &root,
                    &provider,
                    &snapshot,
                    &prepared,
                    if fault == "uncertain" {
                        "uncertain"
                    } else {
                        "significant"
                    },
                );
                provider.fault.set(fault);
                if fault == "prePush" {
                    if ado {
                        provider.ado_push();
                    } else {
                        provider.evidence.borrow_mut()["pullRequest"]["head"]["sha"] =
                            json!("f".repeat(40));
                    }
                }
                let result = notify(&root, &provider, &snapshot);
                if fault == "lostNoticeReply" {
                    assert_eq!(result.unwrap()["items"][0]["status"], "needsReview");
                    notify(&root, &provider, &snapshot).unwrap();
                } else if fault == "uncertain" {
                    let result = result.unwrap();
                    assert_eq!(result["items"][0]["status"], "failed");
                    assert_eq!(result["items"][0]["error"]["kind"], "service");
                    assert_eq!(result["state"], "partial");
                    let later = discover_inspect(&scope.path().join("later"), &provider, false);
                    assert_eq!(later["items"][0]["status"], "needsReview");
                    notify(&root, &provider, &snapshot).unwrap();
                } else if fault == "postReadFailure" {
                    assert_eq!(
                        ss_ai::classification(&result.unwrap_err()),
                        ss_ai_runtime::ErrorKind::AmbiguousWrite
                    );
                    provider.fault.set("");
                    assert_eq!(
                        notify(&root, &provider, &snapshot).unwrap()["items"][0]["status"],
                        "needsReview"
                    );
                } else {
                    result.unwrap_err();
                    notify(&root, &provider, &snapshot).unwrap_err();
                }
                assert_eq!(
                    provider.writes.get(),
                    usize::from(!matches!(fault, "dryRun" | "prePush")),
                    "{ado}: {fault}"
                );
            });
        }
    });
}

/// Closing or drafting a PR cannot settle pending, refused, or uncertain approval resets.
fn inactive_approvals_remain_unverified(repository: &Sources) {
    thread::scope(|scope| {
        for (ado, fault, reset_fault) in [false, true].into_iter().flat_map(|ado| {
            ["noticeClosed", "noticeDraft"]
                .into_iter()
                .flat_map(move |fault| {
                    ["postReadFailure", "resetUnknown", "resetRefused"]
                        .map(move |reset_fault| (ado, fault, reset_fault))
                })
        }) {
            scope.spawn(move || {
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("inactive-reset");
                let provider = repository.provider(ado);
                if !ado {
                    let mut evidence = provider.evidence.borrow_mut();
                    evidence["reviews"][1]["state"] = json!("APPROVED");
                    evidence["timeline"][1]["state"] = json!("APPROVED");
                    evidence["timeline"].as_array_mut().unwrap().remove(2);
                    evidence["policy"]["requireLastPushApproval"] = json!(true);
                }
                let (snapshot, prepared) = prepare(&root, &provider, false);
                assess_as(&root, &provider, &snapshot, &prepared, "significant");
                provider.fault.set(reset_fault);
                notify(&root, &provider, &snapshot).unwrap_err();
                let resets = provider.reset_writes.get();
                provider.fault.set(fault);
                notify(&root, &provider, &snapshot).unwrap_err();
                let path = host_journal(&scope.path().join("host-store/review-notices"));
                let record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                assert_eq!(record["attempts"][0]["state"], "intent");
                assert_eq!(
                    record["attempts"][0]["resets"][0]["state"],
                    match reset_fault {
                        "resetUnknown" => "intent",
                        "resetRefused" => "refused",
                        _ => "pending",
                    }
                );
                assert_eq!(provider.reset_writes.get(), resets);
                // Reopening retains reset intent: only a never-attempted request may execute.
                provider.fault.set("");
                {
                    let mut evidence = provider.evidence.borrow_mut();
                    evidence["pullRequest"][if ado { "isDraft" } else { "draft" }] = json!(false);
                    evidence["pullRequest"][if ado { "status" } else { "state" }] =
                        json!(if ado { "active" } else { "open" });
                }
                if reset_fault == "postReadFailure" {
                    notify(&root, &provider, &snapshot).unwrap();
                    assert_eq!(provider.reset_writes.get(), 1);
                } else {
                    notify(&root, &provider, &snapshot).unwrap_err();
                    assert_eq!(provider.reset_writes.get(), resets);
                    // Inactive readback may settle an approval only after it really is cleared.
                    provider.fault.set(fault);
                    if ado {
                        provider.ado_remove_reviewer();
                    } else {
                        provider.evidence.borrow_mut()["reviews"][1]["state"] = json!("DISMISSED");
                    }
                    notify(&root, &provider, &snapshot).unwrap();
                    assert_eq!(provider.reset_writes.get(), resets);
                }
                let record: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                assert_eq!(record["attempts"][0]["state"], "verified");
                assert_eq!(provider.writes.get(), 1);
            });
        }
    });
}

/// Failed terminal saves must retain recoverable intent in both journals.
fn notice_terminal_save_failures_preserve_original_recovery(repository: &Sources) {
    for ado in [false, true] {
        for fault in ["noticeJournalFailure", "noticeRefusalJournalFailure"] {
            let scope = TempDir::new().unwrap();
            let root = scope.path().join("first");
            let provider = repository.provider(ado);
            let (snapshot, prepared) = prepare(&root, &provider, false);
            assess_as(&root, &provider, &snapshot, &prepared, "significant");
            let directory = scope.path().join("host-store/review-notices");
            provider.host_directory.replace(Some(directory.clone()));
            provider.fault.set(fault);
            let error = notify(&root, &provider, &snapshot).unwrap_err();
            assert_eq!(
                ss_ai::classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite
            );
            let result = invoke(&root, &provider, "results", &[]).unwrap();
            assert_eq!(result["state"], "failed");
            assert_eq!(result["error"]["kind"], "ambiguousWrite");
            assert!(result["items"][0]["error"].is_null());
            let path = host_journal(&directory);
            let intent: Value =
                serde_json::from_slice(&fs::read(path.with_extension("saved")).unwrap()).unwrap();
            assert_eq!(intent["attempts"][0]["state"], "intent");
            fs::remove_dir(&path).unwrap();
            fs::rename(path.with_extension("saved"), &path).unwrap();
            provider.fault.set("");
            let recovered = notify(&root, &provider, &snapshot);
            if fault == "noticeJournalFailure" {
                assert_eq!(recovered.unwrap()["items"][0]["status"], "needsReview");
                let settled: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                assert_eq!(settled["attempts"][0]["state"], "verified");
            } else {
                // The lost refusal is not durable evidence permitting another POST.
                assert_eq!(
                    ss_ai::classification(&recovered.unwrap_err()),
                    ss_ai_runtime::ErrorKind::AmbiguousWrite
                );
            }
            assert_eq!(provider.writes.get(), 1);
        }
    }
}

/// A resolved notification error cannot replace the assessment's uncertainty.
fn uncertain_assessment_diagnostic_survives_notification_retry(repository: &Sources) {
    for ado in [false, true] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("first");
        let provider = repository.provider(ado);
        let (snapshot, prepared) = prepare(&root, &provider, false);
        assess_as(&root, &provider, &snapshot, &prepared, "uncertain");
        let before = invoke(&root, &provider, "results", &[]).unwrap();
        provider.fault.set("preflightReadFailure");
        notify(&root, &provider, &snapshot).unwrap_err();
        let failed = invoke(&root, &provider, "results", &[]).unwrap();
        assert_eq!(failed["items"][0]["error"], before["items"][0]["error"]);
        provider.fault.set("");
        let recovered = notify(&root, &provider, &snapshot).unwrap();
        assert_eq!(recovered["items"][0]["error"], before["items"][0]["error"]);
        assert_eq!(recovered["items"][0]["status"], "failed");
        assert_eq!(recovered["state"], "partial");
        assert!(recovered["items"][0]["reviewNotice"].is_object());
        assert_eq!(provider.writes.get(), 1);
    }
}

/// Recovery cannot clear another PR's fatal write, even across a lost run save.
fn notice_recovery_is_bound_to_the_failed_pull_request(repository: &Sources) {
    for interrupted_run_save in [false, true] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("run");
        let mut first = repository.provider(false);
        first.candidates = vec![1, 2];
        let mut second = repository.provider(false);
        second.number = 2;
        second.candidates = vec![2];
        second.evidence.borrow_mut()["pullRequest"]["number"] = json!(2);
        let (first_snapshot, prepared) = prepare(&root, &first, false);
        assess_as(&root, &first, &first_snapshot, &prepared, "significant");
        let (second_snapshot, prepared) = prepare(&root, &second, false);
        assess_as(&root, &second, &second_snapshot, &prepared, "significant");
        let run_path = root.join("run.json");
        let before = fs::read(&run_path).unwrap();
        notify(&root, &first, &first_snapshot).unwrap();
        if interrupted_run_save {
            // Preserve the verified host effect while replaying the last durable run.
            fs::write(&run_path, before).unwrap();
        }
        second.fault.set("postReadFailure");
        notify(&root, &second, &second_snapshot).unwrap_err();
        let failed = fs::read(&run_path).unwrap();
        let record: Value = serde_json::from_slice(&failed).unwrap();
        assert_eq!(record["state"], "failed");
        assert_eq!(record["errorPullRequestId"], 2);
        notify(&root, &first, &first_snapshot).unwrap_err();
        assert_eq!(fs::read(&run_path).unwrap(), failed);
        second.fault.set("");
        notify(&root, &second, &second_snapshot).unwrap();
        let recovered = notify(&root, &first, &first_snapshot).unwrap();
        assert_eq!(recovered["state"], "complete");
        assert!(recovered["error"].is_null());
        assert_eq!(first.writes.get(), 1);
        assert_eq!(second.writes.get(), 1);
    }
}

/// A later unproven vote reset cannot prevent verification of an existing comment.
fn ado_notice_recovery_does_not_require_current_approval_eligibility(repository: &Sources) {
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("run");
    let provider = repository.provider(true);
    let (snapshot, prepared) = prepare(&root, &provider, false);
    assess_as(&root, &provider, &snapshot, &prepared, "significant");
    provider.fault.set("postReadFailure");
    notify(&root, &provider, &snapshot).unwrap_err();
    provider.fault.set("");
    provider.ado_push();
    provider.evidence.borrow_mut()["reviewers"][0]["vote"] = json!(0);
    provider.evidence.borrow_mut()["pullRequest"]["pullRequestId"] = json!(999);
    assert_eq!(
        ss_ai::classification(&notify(&root, &provider, &snapshot).unwrap_err()),
        ss_ai_runtime::ErrorKind::AmbiguousWrite
    );
    provider.evidence.borrow_mut()["pullRequest"]["pullRequestId"] = json!(1);
    let recovered = notify(&root, &provider, &snapshot).unwrap();
    assert_eq!(recovered["items"][0]["status"], "needsReview");
    assert!(recovered["error"].is_null());
    assert_eq!(provider.writes.get(), 1);
}

/// Accepted comments remain recoverable after state changes without weakening ownership checks.
fn notice_readback_survives_closure_and_draft_conversion(repository: &Sources) {
    thread::scope(|scope| {
        for (ado, fault, interrupted) in [false, true].into_iter().flat_map(|ado| {
            ["noticeClosed", "noticeDraft", "noticeAbandoned"]
                .into_iter()
                .flat_map(move |fault| {
                    [false, true].map(move |interrupted| (ado, fault, interrupted))
                })
        }) {
            if !ado && fault == "noticeAbandoned" {
                continue;
            }
            scope.spawn(move || {
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("run");
                let provider = repository.provider(ado);
                let (snapshot, prepared) = prepare(&root, &provider, false);
                assess_as(&root, &provider, &snapshot, &prepared, "significant");
                if interrupted {
                    provider.fault.set("postReadFailure");
                    assert_eq!(
                        ss_ai::classification(&notify(&root, &provider, &snapshot).unwrap_err()),
                        ss_ai_runtime::ErrorKind::AmbiguousWrite
                    );
                    assert_eq!(
                        invoke(&root, &provider, "results", &[]).unwrap()["state"],
                        "failed"
                    );
                }
                provider.fault.set(fault);
                if interrupted {
                    assert_notice_readback_ownership(&root, &provider, &snapshot, fault);
                }
                if ado {
                    // This scenario verifies comment recovery with an already-cleared approval.
                    // Retained positive approvals are tested separately and must remain incomplete.
                    notify(&root, &provider, &snapshot).unwrap_err();
                    provider.evidence.borrow_mut()["reviewers"][0]["vote"] = json!(0);
                }
                let recovered = notify(&root, &provider, &snapshot)
                    .unwrap_or_else(|error| panic!("{ado}: {fault}: {interrupted}: {error}"));
                assert_eq!(recovered["state"], "complete");
                assert_eq!(recovered["items"][0]["status"], "needsReview");
                assert!(recovered["items"][0]["reviewNotice"].is_object());
                assert!(recovered["error"].is_null());
                let record: Value =
                    serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
                assert!(record["errorPullRequestId"].is_null());
                assert_eq!(provider.writes.get(), 1);
            });
        }
    });
}

/// Recovery of an inactive PR still requires a unique, exact, account-owned effect.
fn assert_notice_readback_ownership(
    root: &Path,
    provider: &Provider,
    snapshot: &str,
    fault: &'static str,
) {
    let ado = provider.ado;
    let original = provider.evidence.borrow().clone();
    // Replacement identities deliberately lie outside the fixture's original service scope.
    for mutation in ["account", "scope", "author", "body", "duplicate"] {
        let mut evidence = provider.evidence.borrow_mut();
        match mutation {
            "account" => provider.fault.set("auth"),
            "scope" => {
                evidence["pullRequest"][if ado { "pullRequestId" } else { "number" }] = json!(999);
            }
            _ => {
                let collection = evidence[if ado { "threads" } else { "comments" }]
                    .as_array_mut()
                    .unwrap();
                if mutation == "duplicate" {
                    let mut duplicate = collection.last().unwrap().clone();
                    duplicate["id"] = json!(999);
                    collection.push(duplicate);
                } else {
                    let comment = collection.last_mut().unwrap();
                    let comment = if ado {
                        &mut comment["comments"][0]
                    } else {
                        comment
                    };
                    if mutation == "author" {
                        comment[if ado { "author" } else { "user" }]["id"] =
                            json!("another-account");
                    } else {
                        let key = if ado { "content" } else { "body" };
                        comment[key] = json!(format!("{}\nEdited", comment[key].as_str().unwrap()));
                    }
                }
            }
        }
        drop(evidence);
        assert_eq!(
            ss_ai::classification(&notify(root, provider, snapshot).unwrap_err()),
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            "{ado}: {fault}: {mutation}"
        );
        let failed = invoke(root, provider, "results", &[]).unwrap();
        assert_eq!(failed["state"], "failed");
        assert_eq!(failed["error"]["kind"], "ambiguousWrite");
        assert_eq!(provider.writes.get(), 1);
        provider.evidence.replace(original.clone());
        provider.fault.set(fault);
    }
}

/// Superseded edited notices cannot obstruct a later operation's exact readback.
fn expired_edited_notices_do_not_block_new_notice_readback(repository: &Sources) {
    let (old, _new) = repository.commits();
    thread::scope(|threads| {
        for ado in [false, true] {
            let old = &old;
            threads.spawn(move || {
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("first");
                // The ordinary baseline replays its exact source. The reversal after an
                // independent approval deliberately switches this thread to the native endpoint.
                let mut provider = repository.provider(ado);
                let (snapshot, prepared) = prepare(&root, &provider, false);
                assess_as(&root, &provider, &snapshot, &prepared, "significant");
                let original = notify(&root, &provider, &snapshot).unwrap();
                if ado {
                    provider.ado_vote(10, 40, "2026-09-28T09:06:00Z");
                    let mut evidence = provider.evidence.borrow_mut();
                    evidence["threads"]
                        .as_array_mut()
                        .unwrap()
                        .iter_mut()
                        .find(|thread| thread["comments"][0]["commentType"] == "text")
                        .unwrap()["comments"][0]["lastContentUpdatedDate"] =
                        json!("2026-09-28T09:07:00Z");
                    drop(evidence);
                    provider.ado_push();
                    let mut evidence = provider.evidence.borrow_mut();
                    evidence["sourceCommit"] = json!(old);
                    evidence["iterations"][2]["sourceRefCommit"]["commitId"] = json!(old);
                    evidence["iterations"][2]["createdDate"] = json!("2026-09-28T09:08:00Z");
                } else {
                    provider.later("APPROVED");
                    let mut evidence = provider.evidence.borrow_mut();
                    let review = evidence["reviews"]
                        .as_array_mut()
                        .unwrap()
                        .last_mut()
                        .unwrap();
                    review["submitted_at"] = json!("2026-09-28T09:06:00Z");
                    review["state"] = json!("DISMISSED");
                    evidence["comments"]
                        .as_array_mut()
                        .unwrap()
                        .last_mut()
                        .unwrap()["updated_at"] = json!("2026-09-28T09:07:00Z");
                    evidence["pullRequest"]["head"]["sha"] = json!(old);
                    evidence["timeline"]
                        .as_array_mut()
                        .unwrap()
                        .last_mut()
                        .unwrap()["state"] = json!("DISMISSED");
                    evidence["timeline"].as_array_mut().unwrap().push(json!({
                        "__typename": "ReviewDismissedEvent", "id": "later-dismissal",
                        "review": {"id": "later-review"}, "previousReviewState": "APPROVED",
                        "createdAt": "2026-09-28T09:08:00Z",
                        "pullRequestCommit": {"commit": {"oid": old}}
                    }));
                }
                provider.git_replies = None;
                let later = scope.path().join("later");
                let (snapshot, prepared) = prepare(&later, &provider, false);
                assess_as(&later, &provider, &snapshot, &prepared, "significant");
                let result = notify(&later, &provider, &snapshot).unwrap();
                assert_eq!(result["items"][0]["status"], "needsReview");
                assert_ne!(
                    result["items"][0]["reviewNotice"],
                    original["items"][0]["reviewNotice"]
                );
                notify(&later, &provider, &snapshot).unwrap();
                // Even an approval that expires this notice cannot prevent its readback.
                if ado {
                    provider.ado_vote(10, 41, "2026-09-28T09:09:00Z");
                } else {
                    let mut evidence = provider.evidence.borrow_mut();
                    evidence["reviews"].as_array_mut().unwrap().push(json!({
                        "id": 99, "node_id": "final-approval",
                        "user": {"id": 42, "node_id": "user-42"},
                        "state": "APPROVED", "submitted_at": "2026-09-28T09:09:00Z",
                        "commit_id": old, "body": "Independent approval."
                    }));
                    evidence["timeline"].as_array_mut().unwrap().push(json!({
                        "__typename": "PullRequestReview", "id": "final-approval",
                        "state": "APPROVED"
                    }));
                }
                notify(&later, &provider, &snapshot).unwrap();
                assert_eq!(provider.writes.get(), 2);
            });
        }
    });
}

/// Exercises guarded approval publication with the same attribution as notice writes.
fn publish(root: &Path, provider: &Provider, snapshot: &str) -> Result<Value, AppError> {
    work(
        root,
        provider,
        "publish",
        snapshot,
        &["--attribution".into(), "[Copilot speaking]".into()],
    )
}

#[test]
fn projected_target_ancestry_guards_reapproval_on_both_providers() {
    let sources = RecordedProjectedSources::get();
    thread::scope(|scope| {
        for (ado, ancestor) in [false, true]
            .into_iter()
            .flat_map(|ado| [true, false].map(move |ancestor| (ado, ancestor)))
        {
            scope.spawn(move || {
                let (repository, old, new, target) = sources.rebased.materialize_projected();
                let provider = if ado {
                    Provider::ado(repository.path(), old, new)
                } else {
                    Provider::new(repository.path(), old, new)
                };
                provider.project_target(
                    &if ancestor {
                        target.to_owned()
                    } else {
                        "d".repeat(40)
                    },
                    ancestor,
                );
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("projected");
                let (snapshot, prepared) = prepare(&root, &provider, false);
                assert!(prepared["targetProjection"].is_object(), "{prepared}");
                assert!(prepared["changes"].as_array().unwrap().is_empty());
                assess(&root, &provider, &snapshot, &prepared);
                if ancestor {
                    let result = publish(&root, &provider, &snapshot).unwrap();
                    assert_eq!(result["items"][0]["status"], "reapproved");
                    assert_eq!(provider.writes.get(), 1);
                } else {
                    let error = publish(&root, &provider, &snapshot).unwrap_err();
                    assert_eq!(
                        ss_ai::classification(&error),
                        ss_ai::ErrorKind::StaleEvidence
                    );
                    assert_eq!(provider.writes.get(), 0);
                }
            });
        }
    });
}

#[test]
fn projected_target_ancestry_guards_new_needs_review_notices() {
    let sources = RecordedProjectedSources::get();
    thread::scope(|scope| {
        for ado in [false, true] {
            scope.spawn(move || {
                let (_repository, _old, _new, target, provider) =
                    sources.provider(&sources.rebased, ado, true);
                provider.project_target(&target, true);
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("projected-notice");
                let (snapshot, prepared) = prepare(&root, &provider, false);
                assess_as(&root, &provider, &snapshot, &prepared, "significant");
                provider.project_target(&"d".repeat(40), false);

                let error = notify(&root, &provider, &snapshot).unwrap_err();
                assert_eq!(
                    ss_ai::classification(&error),
                    ss_ai::ErrorKind::StaleEvidence
                );
                assert_eq!(provider.writes.get(), 0);
                assert_eq!(provider.reset_writes.get(), 0);
            });
        }
    });
}

#[test]
fn projected_target_movement_does_not_block_started_notice_readback() {
    let sources = RecordedProjectedSources::get();
    let (_repository, _old, _new, target, provider) =
        sources.provider(&sources.rebased, false, true);
    provider.project_target(&target, true);
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("projected-notice");
    let (snapshot, prepared) = prepare(&root, &provider, false);
    assess_as(&root, &provider, &snapshot, &prepared, "significant");
    provider.fault.set("postReadFailure");
    assert_eq!(
        ss_ai::classification(&notify(&root, &provider, &snapshot).unwrap_err()),
        ss_ai::ErrorKind::AmbiguousWrite
    );
    provider.fault.set("");
    provider.project_target(&"d".repeat(40), false);

    let recovered = notify(&root, &provider, &snapshot).unwrap();
    assert_eq!(recovered["items"][0]["status"], "needsReview");
    assert_eq!(provider.writes.get(), 1);
}

#[test]
fn unrecognized_github_comparison_status_is_a_service_error() {
    let sources = RecordedProjectedSources::get();
    thread::scope(|scope| {
        for fault in ["compareStatusEmpty", "compareStatusUnexpected"] {
            scope.spawn(move || {
                let (_repository, _old, _new, target, provider) =
                    sources.provider(&sources.rebased, false, true);
                provider.project_target(&target, true);
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("projected-comparison");
                let (snapshot, prepared) = prepare(&root, &provider, false);
                assess(&root, &provider, &snapshot, &prepared);
                provider.project_target(&"d".repeat(40), true);
                provider.fault.set(fault);

                let error = publish(&root, &provider, &snapshot).unwrap_err();
                assert_eq!(ss_ai::classification(&error), ss_ai::ErrorKind::Service);
                assert_eq!(provider.writes.get(), 0);
            });
        }
    });
}

#[test]
fn missing_ado_projected_target_ref_is_stale_but_lookup_failure_is_service_error() {
    let sources = RecordedProjectedSources::get();
    thread::scope(|scope| {
        for fault in ["targetRefMissing", "targetRefFailure"] {
            scope.spawn(move || {
                let (_repository, _old, _new, target, provider) =
                    sources.provider(&sources.rebased, true, true);
                provider.project_target(&target, true);
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("projected");
                let (snapshot, prepared) = prepare(&root, &provider, false);
                assert!(prepared["targetProjection"].is_object());
                assess(&root, &provider, &snapshot, &prepared);
                provider.fault.set(fault);

                let error = publish(&root, &provider, &snapshot).unwrap_err();
                assert_eq!(
                    ss_ai::classification(&error),
                    if fault == "targetRefMissing" {
                        ss_ai::ErrorKind::StaleEvidence
                    } else {
                        ss_ai::ErrorKind::Service
                    }
                );
                assert_eq!(provider.writes.get(), 0);
                if fault == "targetRefMissing" {
                    let stale = invoke(&root, &provider, "results", &[]).unwrap();
                    assert_eq!(stale["items"][0]["status"], "staleDuringExecution");
                }
            });
        }
    });
}

#[test]
fn malformed_ado_mergebase_item_is_a_service_error() {
    let sources = RecordedProjectedSources::get();
    let (_repository, _old, _new, _, provider) = sources.provider(&sources.rebased, true, true);
    provider.project_target(&"d".repeat(40), true);
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("projected");
    let (snapshot, prepared) = prepare(&root, &provider, false);
    assert!(prepared["targetProjection"].is_object());
    assess(&root, &provider, &snapshot, &prepared);
    provider.fault.set("malformedMergebases");

    let error = publish(&root, &provider, &snapshot).unwrap_err();
    assert_eq!(ss_ai::classification(&error), ss_ai::ErrorKind::Service);
    assert_eq!(provider.writes.get(), 0);
}

#[test]
fn projected_modify_delete_conflict_reapproves_on_both_providers() {
    let sources = RecordedProjectedSources::get();
    thread::scope(|scope| {
        for ado in [false, true] {
            scope.spawn(move || {
                let (repository, old, new, target) = sources.modify_delete.materialize_projected();
                let provider = if ado {
                    Provider::ado(repository.path(), old, new)
                } else {
                    Provider::new(repository.path(), old, new)
                };
                provider.project_target(target, true);
                let scope = TempDir::new().unwrap();
                let root = scope.path().join("delete-projection");
                let (snapshot, prepared) = prepare(&root, &provider, false);
                assert_eq!(prepared["targetProjection"]["conflictedPathCount"], 1);
                assert_eq!(prepared["changes"][0]["kind"], "D");
                assess(&root, &provider, &snapshot, &prepared);
                let result = publish(&root, &provider, &snapshot).unwrap();
                assert_eq!(result["items"][0]["status"], "reapproved");
            });
        }
    });
}

#[test]
fn exhausted_assessment_budget_survives_resume_without_remote_effects() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("budget");
    let provider = repository.provider(false);
    let (snapshot, _) = prepare(&root, &provider, true);
    let arguments = ["--pull-request-id".into(), provider.number.to_string()];
    let clock = OffsetClock(Duration::from_mins(8));
    let error = invoke_at(&root, &provider, "assessment", &arguments, &clock).unwrap_err();
    assert_eq!(
        ss_ai::classification(&error),
        ss_ai_runtime::ErrorKind::BudgetExceeded
    );

    let results = invoke(&root, &provider, "results", &[]).unwrap();
    assert_eq!(results["items"][0]["status"], "failed");
    assert_eq!(results["items"][0]["assessmentBudget"]["exhausted"], true);
    assert_eq!(
        results["items"][0]["assessmentBudget"]["diagnostic"],
        "timeLimit"
    );
    work(&root, &provider, "assessment", &snapshot, &[]).unwrap_err();
    assert_eq!(provider.writes.get(), 0);
}

#[test]
fn compact_metadata_commands_expose_the_same_evidence_references() {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("compact-metadata");
    let provider = Provider::new(
        repository.path(),
        &SOURCE_REPOSITORY_TEMPLATE.old,
        &SOURCE_REPOSITORY_TEMPLATE.new,
    );
    let (snapshot, prepared) = prepare(&root, &provider, true);
    let compact = work(
        &root,
        &provider,
        "assessment",
        &snapshot,
        &["--compact".into(), "--limit".into(), "100".into()],
    )
    .unwrap();
    assert_eq!(
        compact["changes"][0]["requiredPatch"]["reference"],
        "c1:patch"
    );
    for field in ["complete", "readOffset", "totalCharacters"] {
        assert_eq!(
            compact["changes"][0]["requiredPatch"][field],
            prepared["changes"][0]["requiredPatch"][field]
        );
    }
    let full = work(
        &root,
        &provider,
        "units",
        &snapshot,
        &[
            "--reference".into(),
            "discussion".into(),
            "--limit".into(),
            "100".into(),
        ],
    )
    .unwrap();
    let compact = work(
        &root,
        &provider,
        "units",
        &snapshot,
        &[
            "--reference".into(),
            "discussion".into(),
            "--compact".into(),
            "--limit".into(),
            "100".into(),
        ],
    )
    .unwrap();
    assert_eq!(
        compact["items"][0]["reference"],
        full["items"][0]["reference"]
    );
    assert_eq!(
        compact["items"][0]["bindingReference"],
        full["items"][0]["bindingReference"]
    );
    let plan = work(
        &root,
        &provider,
        "unit-read-plan",
        &snapshot,
        &["--reference".into(), "discussion".into()],
    )
    .unwrap();
    let window = &plan["items"][0];
    let delivered = work(
        &root,
        &provider,
        "read-units",
        &snapshot,
        &[
            "--reference".into(),
            "discussion".into(),
            "--after".into(),
            window["after"].to_string(),
            "--count".into(),
            window["count"].to_string(),
            "--read-token".into(),
            plan["readToken"].as_str().unwrap().into(),
        ],
    )
    .unwrap();
    assert_eq!(
        delivered["items"][0]["reference"],
        compact["items"][0]["reference"]
    );
    let change = prepared["changes"][0]["id"].as_str().unwrap();
    let ranges = json!([{
        "changeId": change,
        "side": "new",
        "startLine": 1,
        "lineCount": 1
    }]);
    let oversized = json!(vec![ranges[0].clone(); 100]);
    let error = work(
        &root,
        &provider,
        "source-context-batch",
        &snapshot,
        &["--batch-path".into(), oversized.to_string()],
    )
    .unwrap_err();
    assert_eq!(
        ss_ai::classification(&error),
        ss_ai_runtime::ErrorKind::BatchTooLarge
    );
    let registered = work(
        &root,
        &provider,
        "source-context-batch",
        &snapshot,
        &["--batch-path".into(), ranges.to_string()],
    )
    .unwrap();
    let context = registered["items"][0]["reference"].as_str().unwrap();
    let read = json!({
        "readToken": registered["readToken"],
        "items": [{"reference": context, "offset": 0, "limit": 16384}]
    });
    let delivered = work(
        &root,
        &provider,
        "read-batch",
        &snapshot,
        &["--batch-path".into(), read.to_string()],
    )
    .unwrap();
    assert_eq!(delivered["items"][0]["reference"], context);
    assert_eq!(delivered["items"][0]["complete"], true);
}

fn grouped_native_workflow_completes_without_notes_and_finalizes_after_delay(ado: bool) {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("grouped-workflow");
    let provider = Provider::ordinary(repository.path(), ado);
    let (snapshot, prepared) = prepare(&root, &provider, false);
    let service_calls = provider.service_calls.get();
    let token = prepared["readToken"].as_str().unwrap();
    let batch = work(
        &root,
        &provider,
        "read-next",
        &snapshot,
        &["--read-token".into(), token.into()],
    )
    .unwrap();
    assert!(serde_json::to_vec_pretty(&batch).unwrap().len() < 16_384);
    assert!(
        batch["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item.get("text").is_some() && item.get("contentDigest").is_some())
    );
    let changes = prepared["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| change["reference"].clone())
        .collect::<Vec<_>>();
    let conclusions = json!({
        "stateToken": prepared["stateToken"],
        "groups": [{"changes": changes, "disposition": "insignificant", "rationale": "The fixture edits preserve the relevant behavior."}]
    });
    let recorded = work(
        &root,
        &provider,
        "conclude",
        &snapshot,
        &["--conclusions-path".into(), conclusions.to_string()],
    )
    .unwrap();
    let synthesis = json!({
        "stateToken": recorded["stateToken"],
        "disposition": "insignificant",
        "rationale": "Combined fixture changes introduce no relevant regression.",
        "discussion": "The complete fixture discussion has no material outstanding objection."
    });
    let completed = work(
        &root,
        &provider,
        "synthesize",
        &snapshot,
        &["--synthesis-path".into(), synthesis.to_string()],
    )
    .unwrap();
    assert_eq!(completed["status"], "readyToReapprove");
    assert!(completed["assessmentDigest"].is_string());
    let results = invoke(&root, &provider, "results", &[]).unwrap();
    let budget = &results["items"][0]["assessmentBudget"];
    assert!(budget["readBatches"].as_u64().unwrap() > 0);
    assert_eq!(budget["judgmentBatches"], 1);
    assert_eq!(provider.service_calls.get(), service_calls);
    assert_eq!(provider.writes.get(), 0);
    let finalized = invoke_at(
        &root,
        &provider,
        "publish",
        &[
            "--pull-request-id".into(),
            provider.number.to_string(),
            "--attribution".into(),
            "[Copilot speaking]".into(),
        ],
        &OffsetClock(Duration::from_mins(17)),
    )
    .unwrap();
    assert_eq!(finalized["items"][0]["status"], "reapproved");
    assert_eq!(finalized["items"][0]["assessmentBudget"], *budget);
    assert!(budget["completedAtMilliseconds"].is_number());
    assert_eq!(provider.writes.get(), 1);
}

#[test]
fn github_grouped_native_workflow_finalizes_without_notes() {
    grouped_native_workflow_completes_without_notes_and_finalizes_after_delay(false);
}

#[test]
fn ado_grouped_native_workflow_finalizes_without_notes() {
    grouped_native_workflow_completes_without_notes_and_finalizes_after_delay(true);
}

#[test]
fn partial_significant_result_reaches_guarded_notification_without_approval() {
    let repository = RecordedSources::get();
    for ado in [false, true] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("partial-significant");
        let provider = repository.provider(ado);
        let (snapshot, prepared) = prepare(&root, &provider, false);
        let change = &prepared["changes"][0];
        let reference = change["reference"].as_str().unwrap();
        let batch = work(
            &root,
            &provider,
            "read-next",
            &snapshot,
            &[
                "--read-token".into(),
                prepared["readToken"].as_str().unwrap().into(),
                "--change-id".into(),
                reference.into(),
            ],
        )
        .unwrap();
        assert!(batch["items"].as_array().unwrap().iter().any(|item| {
            item["reference"]
                .as_str()
                .is_some_and(|value| value.ends_with(":patch"))
                && item.get("text").is_some()
        }));
        let conclusions = json!({
            "stateToken": prepared["stateToken"],
            "groups": [{"changes": [reference], "disposition": "significant",
                "rationale": "The captured change materially alters the fixture contract."}]
        });
        work(
            &root,
            &provider,
            "conclude",
            &snapshot,
            &["--conclusions-path".into(), conclusions.to_string()],
        )
        .unwrap();
        let rationale =
            "The examined change uses 'quotes', \"quotes\", $var,\nC:\\a\\b and Unicode 🦀.";
        let rationale_path = root.join("completion-rationale.txt");
        fs::write(&rationale_path, rationale).unwrap();
        let completed = work(
            &root,
            &provider,
            "complete-partial",
            &snapshot,
            &[
                "--change-id".into(),
                reference.into(),
                "--rationale-path".into(),
                rationale_path.to_string_lossy().into_owned(),
            ],
        )
        .unwrap();
        assert_eq!(completed["status"], "needsReview");
        assert_eq!(completed["partial"], true);
        let results = invoke(&root, &provider, "results", &[]).unwrap();
        let progress = &results["items"][0]["assessmentProgress"];
        assert_eq!(progress["partialSignificant"], true);
        assert_eq!(
            progress["deliveredRequiredDocumentCount"],
            progress["requiredDocumentCount"]
        );
        publish(&root, &provider, &snapshot).unwrap_err();
        assert_eq!(provider.writes.get(), 0);
        let before = results["items"][0]["assessmentBudget"].clone();
        let attribution = "[Copilot speaking] 'quoted' \"$var\" C:\\a\\b 🦀";
        let attribution_path = root.join("notification-attribution.txt");
        fs::write(&attribution_path, attribution).unwrap();
        let notice = invoke_at(
            &root,
            &provider,
            "notify",
            &[
                "--pull-request-id".into(),
                provider.number.to_string(),
                "--attribution-path".into(),
                attribution_path.to_string_lossy().into_owned(),
            ],
            &OffsetClock(Duration::from_mins(17)),
        )
        .unwrap();
        assert_eq!(notice["items"][0]["status"], "needsReview");
        assert_eq!(notice["items"][0]["assessmentBudget"], before);
        assert!(before["completedAtMilliseconds"].is_number());
        assert_eq!(provider.writes.get(), 1);
        let notice_path = host_journal(&scope.path().join("host-store").join("review-notices"));
        let stored: Value = serde_json::from_slice(&fs::read(notice_path).unwrap()).unwrap();
        let body = stored["attempts"][0]["body"].as_str().unwrap();
        assert!(body.contains(attribution));
        assert!(body.contains("'quotes'"));
        assert!(body.contains("\"quotes\""));
        assert!(body.contains("$var"));
        assert!(body.contains(r"C:\a\b"));
        assert!(body.contains("Unicode 🦀"));
        assert!(!body.contains("Partial assessment"));
        assert!(!body.contains("unrelated changes"));
    }
}

#[test]
fn core_refusals_use_the_complete_request_evidence_bundle() {
    let repository = RecordedSources::get();
    for ado in [false, true] {
        let partial_scope = TempDir::new().unwrap();
        let partial_root = partial_scope.path().join("partial");
        let provider = repository.provider(ado);
        provider.enable_self_request();
        let (snapshot, prepared) = prepare(&partial_root, &provider, false);
        let change = prepared["changes"][0]["reference"].as_str().unwrap();
        work(
            &partial_root,
            &provider,
            "read-next",
            &snapshot,
            &[
                "--read-token".to_owned(),
                prepared["readToken"].as_str().unwrap().to_owned(),
                "--change-id".to_owned(),
                change.to_owned(),
            ],
        )
        .unwrap();
        let conclusions = json!({
            "stateToken": prepared["stateToken"],
            "groups": [{
                "changes": [change],
                "disposition": "significant",
                "rationale": "The captured change materially violates the contract."
            }]
        });
        work(
            &partial_root,
            &provider,
            "conclude",
            &snapshot,
            &["--conclusions-path".to_owned(), conclusions.to_string()],
        )
        .unwrap();
        let partial = work(
            &partial_root,
            &provider,
            "complete-partial",
            &snapshot,
            &[
                "--change-id".to_owned(),
                change.to_owned(),
                "--rationale".to_owned(),
                "The examined change requires a separate review.".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(partial["status"], "needsReview");
        work(
            &partial_root,
            &provider,
            "read-self-authored-requests",
            &snapshot,
            &[],
        )
        .unwrap();

        for disposition in ["significant", "uncertain"] {
            let cumulative_scope = TempDir::new().unwrap();
            let cumulative_root = cumulative_scope.path().join(disposition);
            let provider = repository.provider(ado);
            provider.enable_self_request();
            let (snapshot, prepared) = prepare(&cumulative_root, &provider, false);
            assert!(prepared["selfRequestCount"].as_u64().unwrap() > 0);
            assess_as(
                &cumulative_root,
                &provider,
                &snapshot,
                &prepared,
                disposition,
            );
            let result = invoke(&cumulative_root, &provider, "results", &[]).unwrap();
            assert_eq!(
                result["items"][0]["status"],
                if disposition == "uncertain" {
                    "failed"
                } else {
                    "needsReview"
                }
            );
        }
    }
}

#[test]
fn completed_assessment_metadata_does_not_consume_publication_reserve() {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("completed-budget");
    let provider = Provider::new(
        repository.path(),
        &SOURCE_REPOSITORY_TEMPLATE.old,
        &SOURCE_REPOSITORY_TEMPLATE.new,
    );
    let (snapshot, prepared) = prepare(&root, &provider, false);
    assess(&root, &provider, &snapshot, &prepared);
    let before = invoke(&root, &provider, "results", &[]).unwrap();
    let arguments = ["--pull-request-id".into(), provider.number.to_string()];

    let page = invoke_at(
        &root,
        &provider,
        "assessment",
        &arguments,
        &OffsetClock(Duration::from_mins(17)),
    )
    .unwrap();
    assert_eq!(page["state"], "complete");
    for (command, extra) in [
        ("units", vec!["--reference".into(), "discussion".into()]),
        (
            "unit-read-plan",
            vec!["--reference".into(), "discussion".into()],
        ),
    ] {
        let mut metadata_arguments = arguments.to_vec();
        metadata_arguments.extend(extra);
        invoke_at(
            &root,
            &provider,
            command,
            &metadata_arguments,
            &OffsetClock(Duration::from_mins(17)),
        )
        .unwrap();
    }
    let after = invoke(&root, &provider, "results", &[]).unwrap();
    assert_eq!(after["items"][0]["status"], "readyToReapprove");
    assert_eq!(
        after["items"][0]["assessmentBudget"],
        before["items"][0]["assessmentBudget"]
    );
    assert_eq!(provider.writes.get(), 0);
}

#[test]
fn delayed_parent_publishes_timely_completed_approval_without_assessor_timeout() {
    let repository = RecordedSources::get();
    for ado in [false, true] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("delayed-approval");
        let provider = repository.provider(ado);
        let (snapshot, prepared) = prepare(&root, &provider, false);
        assess(&root, &provider, &snapshot, &prepared);
        let before = invoke(&root, &provider, "results", &[]).unwrap();
        let arguments = [
            "--pull-request-id".into(),
            provider.number.to_string(),
            "--attribution".into(),
            "[Copilot speaking]".into(),
        ];
        let clock = OffsetClock(Duration::from_mins(17));
        let result = invoke_at(&root, &provider, "publish", &arguments, &clock).unwrap();
        assert_eq!(result["items"][0]["status"], "reapproved");
        assert_eq!(
            result["items"][0]["assessmentBudget"],
            before["items"][0]["assessmentBudget"]
        );
        assert!(result["items"][0]["assessmentBudget"]["completedAtMilliseconds"].is_number());
        assert_eq!(provider.writes.get(), 1);
    }
}

#[test]
fn delayed_parent_notifies_timely_completed_refusals_without_assessor_timeout() {
    let repository = RecordedSources::get();
    for ado in [false, true] {
        for disposition in ["significant", "uncertain"] {
            let scope = TempDir::new().unwrap();
            let root = scope.path().join("delayed-notice");
            let provider = repository.provider(ado);
            let (snapshot, prepared) = prepare(&root, &provider, false);
            assess_as(&root, &provider, &snapshot, &prepared, disposition);
            let before = invoke(&root, &provider, "results", &[]).unwrap();
            let arguments = [
                "--pull-request-id".into(),
                provider.number.to_string(),
                "--attribution".into(),
                "[Copilot speaking]".into(),
            ];
            let clock = OffsetClock(Duration::from_mins(17));
            let result = invoke_at(&root, &provider, "notify", &arguments, &clock).unwrap();
            assert_eq!(
                result["items"][0]["status"],
                if disposition == "uncertain" {
                    "failed"
                } else {
                    "needsReview"
                }
            );
            assert!(result["items"][0]["reviewNotice"].is_object());
            assert_eq!(
                result["items"][0]["assessmentBudget"],
                before["items"][0]["assessmentBudget"]
            );
            assert_eq!(provider.writes.get(), 1);
        }
    }
}

#[test]
fn slow_finalization_preserves_assessor_timing_and_never_starts_an_effect() {
    let repository = RecordedSources::get();
    for ado in [false, true] {
        for notice in [false, true] {
            let scope = TempDir::new().unwrap();
            let root = scope.path().join("slow-finalizer");
            let provider = repository.provider(ado);
            let (snapshot, prepared) = prepare(&root, &provider, false);
            assess_as(
                &root,
                &provider,
                &snapshot,
                &prepared,
                if notice {
                    "significant"
                } else {
                    "insignificant"
                },
            );
            let before = invoke(&root, &provider, "results", &[]).unwrap();
            let clock = FinalizationClock {
                target_reads: &provider.target_reads,
                initial_reads: provider.target_reads.get(),
            };
            let error = invoke_at(
                &root,
                &provider,
                if notice { "notify" } else { "publish" },
                &[
                    "--pull-request-id".into(),
                    provider.number.to_string(),
                    "--attribution".into(),
                    "[Copilot speaking]".into(),
                ],
                &clock,
            )
            .unwrap_err();
            assert_eq!(
                ss_ai::classification(&error),
                ss_ai_runtime::ErrorKind::PublicationTimeout
            );
            assert_eq!(provider.writes.get(), 0);
            let after = invoke(&root, &provider, "results", &[]).unwrap();
            assert_eq!(
                after["items"][0]["assessmentBudget"],
                before["items"][0]["assessmentBudget"]
            );
            assert_eq!(after["items"][0]["assessmentBudget"]["exhausted"], false);
            assert_eq!(
                if notice {
                    &after["items"][0]["error"]["kind"]
                } else {
                    &after["error"]["kind"]
                },
                "publicationTimeout"
            );
        }
    }
}

#[test]
fn worker_reservations_survive_resume_and_cannot_authorize_effects_after_exhaustion() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("workers");
    let provider = repository.provider(false);
    let (snapshot, _) = prepare(&root, &provider, false);
    for expected in 1..=3 {
        let result = work(&root, &provider, "start-worker", &snapshot, &[]).unwrap();
        assert_eq!(
            result["items"][0]["assessmentBudget"]["workerReservations"],
            expected
        );
    }
    let error = work(&root, &provider, "start-worker", &snapshot, &[]).unwrap_err();
    assert_eq!(
        ss_ai::classification(&error),
        ss_ai_runtime::ErrorKind::BudgetExceeded
    );
    let result = invoke(&root, &provider, "results", &[]).unwrap();
    assert_eq!(
        result["items"][0]["assessmentBudget"]["diagnostic"],
        "workerLimit"
    );
    work(&root, &provider, "assessment", &snapshot, &[]).unwrap_err();
    publish(&root, &provider, &snapshot).unwrap_err();
    assert_eq!(provider.writes.get(), 0);
}

#[test]
fn stale_refresh_retains_time_work_and_worker_budgets() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("refresh-budget");
    let provider = repository.provider(false);
    let (snapshot, prepared) = prepare(&root, &provider, false);
    work(&root, &provider, "start-worker", &snapshot, &[]).unwrap();
    assess(&root, &provider, &snapshot, &prepared);
    let before = invoke(&root, &provider, "results", &[]).unwrap();
    let before_budget = &before["items"][0]["assessmentBudget"];
    // A rejected refresh must not resume a completed assessor's clock.
    refresh(&root, &provider).unwrap_err();
    let unchanged = invoke(&root, &provider, "results", &[]).unwrap();
    assert_eq!(unchanged["items"][0]["assessmentBudget"], *before_budget);
    provider.evidence.borrow_mut()["pullRequest"]["body"] = json!("New discussion evidence.");
    assert_eq!(
        publish(&root, &provider, &snapshot).unwrap()["items"][0]["status"],
        "staleDuringExecution"
    );
    provider.replay_recorded_phase_after_transition("discussion movement");
    let refreshed = refresh_at(&root, &provider, &OffsetClock(Duration::from_mins(17))).unwrap();
    let after_budget = &refreshed["items"][0]["assessmentBudget"];
    assert_eq!(
        after_budget["startedAtMilliseconds"],
        before_budget["startedAtMilliseconds"]
    );
    assert_eq!(after_budget["workerReservations"], 1);
    assert_eq!(
        after_budget["observedElapsedMilliseconds"],
        before_budget["observedElapsedMilliseconds"]
    );
    assert_eq!(
        after_budget["excludedIdleMilliseconds"],
        u64::try_from(Duration::from_mins(17).as_millis()).unwrap()
    );
    assert!(after_budget["completedAtMilliseconds"].is_null());
    assert!(after_budget["pausedAtMilliseconds"].is_number());
    assert!(
        after_budget["workCommands"].as_u64().unwrap()
            >= before_budget["workCommands"].as_u64().unwrap()
    );
    assert_eq!(provider.writes.get(), 0);
    invoke_at(
        &root,
        &provider,
        "prepare",
        &[
            "--pull-request-id".into(),
            provider.number.to_string(),
            "--focus-areas-session".into(),
            root.join("empty-focus-areas")
                .to_string_lossy()
                .into_owned(),
        ],
        &OffsetClock(Duration::from_mins(20)),
    )
    .unwrap();
    let resumed = invoke_at(
        &root,
        &provider,
        "results",
        &[],
        &OffsetClock(Duration::from_mins(20)),
    )
    .unwrap();
    let resumed_budget = &resumed["items"][0]["assessmentBudget"];
    assert_eq!(
        resumed_budget["workerReservations"],
        before_budget["workerReservations"]
    );
    assert_eq!(
        resumed_budget["observedElapsedMilliseconds"],
        before_budget["observedElapsedMilliseconds"]
    );
    assert!(resumed_budget["pausedAtMilliseconds"].is_null());
    assert_eq!(
        resumed_budget["excludedIdleMilliseconds"],
        u64::try_from(Duration::from_mins(20).as_millis()).unwrap()
    );
}

#[test]
fn completed_direct_results_report_required_coverage_without_legacy_work() {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("direct-progress");
    let provider = Provider::new(
        repository.path(),
        &SOURCE_REPOSITORY_TEMPLATE.old,
        &SOURCE_REPOSITORY_TEMPLATE.new,
    );
    let (snapshot, prepared) = prepare(&root, &provider, true);
    assess(&root, &provider, &snapshot, &prepared);
    let result = invoke(&root, &provider, "results", &[]).unwrap();
    let progress = &result["items"][0]["assessmentProgress"];
    assert_eq!(progress["assessmentComplete"], true);
    assert_eq!(
        progress["deliveredRequiredDocumentCount"],
        progress["requiredDocumentCount"]
    );
    assert_eq!(progress["judgedChangeCount"], progress["changeCount"]);
    assert_eq!(progress["nextRequiredRead"], Value::Null);
    assert_eq!(progress["nextChangeOffset"], Value::Null);
    assert_eq!(progress["unresolvedCheckCount"], 0);
    assert_eq!(progress["cumulativeJudgmentRecorded"], true);
    for field in [
        "unitCount",
        "deliveredUnitCount",
        "completedUnitCount",
        "nextUnitId",
        "nextUnitOffset",
        "nextUndeliveredUnitId",
        "minimumUnitEvidencePages",
    ] {
        assert!(progress.get(field).is_none(), "{field}");
    }
    assert_eq!(provider.writes.get(), 0);
}

#[test]
fn batch_commands_record_delivery_and_reject_partial_transactions() {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("batch");
    let provider = Provider::new(
        repository.path(),
        &SOURCE_REPOSITORY_TEMPLATE.old,
        &SOURCE_REPOSITORY_TEMPLATE.new,
    );
    let (snapshot, prepared) = prepare(&root, &provider, true);
    let token = prepared["readToken"].as_str().unwrap();
    let bad = json!({"readToken":token,"items":[
        {"reference":"policy","offset":0,"limit":100},
        {"reference":"missing","offset":0,"limit":100}
    ]});
    work(
        &root,
        &provider,
        "read-batch",
        &snapshot,
        &["--batch-path".into(), bad.to_string()],
    )
    .unwrap_err();
    let page = work(&root, &provider, "assessment", &snapshot, &[]).unwrap();
    assert_eq!(page["documentReads"][0]["complete"], true);
    assert_eq!(
        page["documentReads"][0]["readOffset"],
        page["documentReads"][0]["totalCharacters"]
    );
    let good = json!({"readToken":token,"items":[
        {"reference":"policy","offset":0,"limit":100},
        {"reference":"discussion","offset":0,"limit":100}
    ]});
    let response = work(
        &root,
        &provider,
        "read-batch",
        &snapshot,
        &["--batch-path".into(), good.to_string()],
    )
    .unwrap();
    assert_eq!(response["items"].as_array().unwrap().len(), 2);
    let result = invoke(&root, &provider, "results", &[]).unwrap();
    let budget = &result["items"][0]["assessmentBudget"];
    assert_eq!(budget["readBatches"], 1);
    assert_eq!(budget["evidencePagesProduced"], 2);
    assert!(budget["deliveredTextBytesProduced"].as_u64().unwrap() > 0);
    assert!(budget["uniqueEvidenceBytes"].is_null());
    assert_eq!(provider.writes.get(), 0);
}

/// Exercises the dispatcher output, including the executable's trailing newline.
fn canary_invoke(
    root: &Path,
    provider: &Provider,
    operation: &str,
    args: &[String],
) -> Result<Value, AppError> {
    assert_scoped_run_root(root);
    let mut arguments = vec![
        OsString::from("ss-ai"),
        "autoreapprove".into(),
        operation.into(),
        "--state-path".into(),
        root.join("run.json").into_os_string(),
    ];
    arguments.extend(
        payload_path_arguments(root, args)
            .iter()
            .map(OsString::from),
    );
    let output = if provider.git_replies.is_some() {
        let _process_launch_guard = process_launch_read();
        run_in(
            &arguments,
            provider,
            provider,
            &FixedClock,
            &root.parent().unwrap().join("host-store"),
        )?
    } else {
        let _process_launch_guard = process_launch_write();
        run_in(
            &arguments,
            provider,
            provider,
            &FixedClock,
            &root.parent().unwrap().join("host-store"),
        )?
    };
    assert!(output.len() < 16_384, "{operation}: {}", output.len());
    let value: Value = serde_json::from_str(&output)?;
    // The assessment boundary budgets pretty JSON even when the CLI emits compact JSON.
    assert!(serde_json::to_vec_pretty(&value)?.len() < 16_384);
    Ok(value)
}

/// Binds a bounded canary command to the prepared snapshot.
fn canary_work(
    root: &Path,
    provider: &Provider,
    snapshot: &str,
    operation: &str,
    args: &[String],
) -> Result<Value, AppError> {
    if operation == "judge-batch" {
        let raw: Value = serde_json::from_str(argument(args, "--batch-path"))?;
        let groups = raw["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                let judgment = &item["judgment"];
                json!({
                    "changes": [item["id"]],
                    "disposition": judgment["disposition"],
                    "rationale": judgment["rationale"],
                    "evidence": []
                })
            })
            .collect::<Vec<_>>();
        let conclusions = json!({
            "stateToken": raw["stateToken"],
            "groups": groups
        });
        return canary_work(
            root,
            provider,
            snapshot,
            "conclude",
            &["--conclusions-path".into(), conclusions.to_string()],
        );
    }
    let _ = snapshot;
    let mut input = vec!["--pull-request-id".into(), provider.number.to_string()];
    input.extend_from_slice(args);
    canary_invoke(root, provider, operation, &input)
}

/// Follows native offsets and rejects gaps or duplicate path identities.
fn canary_pages(
    root: &Path,
    provider: &Provider,
    snapshot: &str,
) -> (BTreeMap<String, String>, BTreeSet<String>, usize) {
    let mut after = 0_usize;
    let mut paths = BTreeMap::new();
    let mut judged = BTreeSet::new();
    let mut pages = 0;
    loop {
        let response = canary_work(
            root,
            provider,
            snapshot,
            "assessment",
            &[
                "--after".into(),
                after.to_string(),
                "--limit".into(),
                "1000".into(),
            ],
        )
        .unwrap();
        let changes = response["changes"].as_array().unwrap();
        assert!(!changes.is_empty());
        pages += 1;
        for change in changes {
            let id = change["id"].as_str().unwrap();
            let path = change["new"]["path"].as_str().unwrap();
            assert!(paths.insert(id.to_owned(), path.to_owned()).is_none());
            if !change["decision"].is_null() {
                judged.insert(id.to_owned());
            }
        }
        let Some(next) = response["nextOffset"].as_u64() else {
            break;
        };
        let next = usize::try_from(next).unwrap();
        assert_eq!(next, after + changes.len());
        assert!(next > after);
        after = next;
    }
    (paths, judged, pages)
}

/// Confirms atomic failure and exact Unicode delivery after a smaller retry.
fn canary_unicode_batch(
    root: &Path,
    provider: &Provider,
    snapshot: &str,
    read_token: &str,
    id: &str,
    old_text: &str,
    new_text: &str,
) {
    let references = [format!("{id}:old"), format!("{id}:new")];
    let request = json!({"readToken": read_token, "items": references.iter().map(|reference|
        json!({"reference": reference, "offset": 0, "limit": 4096})
    ).collect::<Vec<_>>()});
    let run_path = root.join("run.json");
    let before = fs::read(&run_path).unwrap();
    let error = canary_work(
        root,
        provider,
        snapshot,
        "read-batch",
        &["--batch-path".into(), request.to_string()],
    )
    .unwrap_err();
    assert_eq!(
        ss_ai::classification(&error),
        ss_ai_runtime::ErrorKind::EvidenceDelivery
    );
    // An unsuccessful command consumes work budget but commits no read receipt
    // or evidence-page accounting, which are separate persisted contracts.
    assert_only_work_commands_changed(&run_path, &before, 1);
    let before: Value = serde_json::from_slice(&before).unwrap();
    let after: Value = serde_json::from_slice(&fs::read(&run_path).unwrap()).unwrap();
    assert_eq!(
        before["inventory"][0]["assessment"]["state"]["reads"],
        after["inventory"][0]["assessment"]["state"]["reads"]
    );
    for field in ["readBatches", "evidencePages", "deliveredTextBytes"] {
        assert_eq!(
            before["inventory"][0]["assessmentBudget"][field],
            after["inventory"][0]["assessmentBudget"][field]
        );
    }

    let mut delivered = [String::new(), String::new()];
    let mut offset = 0;
    let mut first = None;
    loop {
        let request = json!({"readToken": read_token, "items": references.iter().map(|reference|
        json!({"reference": reference, "offset": offset, "limit": 1000})
        ).collect::<Vec<_>>()});
        let args = ["--batch-path".into(), request.to_string()];
        let response = canary_work(root, provider, snapshot, "read-batch", &args).unwrap();
        if first.is_none() {
            let replay = canary_work(root, provider, snapshot, "read-batch", &args).unwrap();
            assert_eq!(response["items"], replay["items"]);
            first = Some(());
        }
        let items = response["items"].as_array().unwrap();
        for (index, item) in items.iter().enumerate() {
            assert_eq!(item["reference"], references[index]);
            assert_eq!(item["offset"], offset);
            delivered[index].push_str(item["text"].as_str().unwrap());
        }
        if items.iter().all(|item| item["complete"] == true) {
            break;
        }
        let next = usize::try_from(items[0]["nextOffset"].as_u64().unwrap()).unwrap();
        assert_eq!(items[1]["nextOffset"], next);
        assert!(next > offset);
        offset = next;
    }
    assert_eq!(delivered[0], old_text);
    assert_eq!(delivered[1], new_text);
}

/// Keeps a complete native scale fixture and its persisted preparation owned by one test.
struct NativeScaleCanary {
    scope: TempDir,
    _repository: Option<TempDir>,
    provider: Provider,
    snapshot: String,
    read_token: String,
    state_token: String,
    paths: BTreeMap<String, String>,
    old_text: String,
    new_text: String,
}

impl NativeScaleCanary {
    fn root(&self) -> PathBuf {
        self.scope.path().join("run")
    }
}

/// Caches only exact GitHub Git preparation replies for the summary-only canary.
fn recorded_canary_github_preparation() -> Arc<[GitReply]> {
    Arc::clone(RECORDED_CANARY_GITHUB_PREPARATION.get_or_init(|| {
        let canary = prepare_native_scale_canary(false);
        let replies: Arc<[GitReply]> = canary.provider.recorded_git.into_inner().into();
        assert!(!replies.is_empty());
        replies
    }))
}

/// Materializes and prepares a native canary, optionally replaying only its Git preparation.
fn prepare_native_scale_canary(replay_preparation: bool) -> NativeScaleCanary {
    let scope = tempfile::Builder::new()
        .prefix("reapproval-scale-canary-")
        .tempdir()
        .unwrap();
    let root = scope.path().join("run");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("policy.md"),
        include_str!("../../../skills/ss-autoreapprove/significance.md"),
    )
    .unwrap();
    let (repository, mut provider) = if replay_preparation {
        (
            None,
            Provider::new(
                Path::new("."),
                &CANARY_REPOSITORY_TEMPLATE.old,
                &CANARY_REPOSITORY_TEMPLATE.new,
            ),
        )
    } else {
        let repository = CANARY_REPOSITORY_TEMPLATE.materialize();
        let provider = Provider::new(
            repository.path(),
            &CANARY_REPOSITORY_TEMPLATE.old,
            &CANARY_REPOSITORY_TEMPLATE.new,
        );
        (Some(repository), provider)
    };
    if replay_preparation {
        provider.git_replies = Some(recorded_canary_github_preparation());
    }
    let discovered = canary_invoke(
        &root,
        &provider,
        "discover",
        &[
            "--repository-url".to_owned(),
            provider.url().to_owned(),
            "--policy-path".to_owned(),
            root.join("policy.md").to_string_lossy().into_owned(),
            "--dry-run".to_owned(),
        ],
    )
    .unwrap();
    assert_eq!(discovered["counts"]["noRecentCommit"], 1);
    let inspected = canary_invoke(
        &root,
        &provider,
        "inspect",
        &["--pull-request-id".into(), provider.number.to_string()],
    )
    .unwrap();
    assert_eq!(inspected["items"][0]["status"], "assessmentRequired");
    let snapshot = inspected["items"][0]["snapshotDigest"]
        .as_str()
        .unwrap()
        .to_owned();
    let focus_session = empty_instruction_batches(&root, &provider);
    let prepared = canary_work(
        &root,
        &provider,
        &snapshot,
        "prepare",
        &["--focus-areas-session".into(), focus_session],
    )
    .unwrap();
    let prepared = if prepared.get("progress").is_some() {
        canary_work(&root, &provider, &snapshot, "assessment", &[]).unwrap()
    } else {
        prepared
    };
    assert_recorded_preparation_complete(&provider);
    assert_eq!(
        prepared["requiredDocuments"],
        json!([
            "significance-policy",
            "assessment-contract",
            "approval-discussion",
            "self-requests"
        ])
    );
    let paths = assessment_changes(&root, &snapshot)
        .iter()
        .map(|change| {
            (
                change["id"].as_str().unwrap().to_owned(),
                change["new"]["path"].as_str().unwrap().to_owned(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_canary_paths(&paths);
    let (old_text, new_text) = canary_texts();
    NativeScaleCanary {
        scope,
        _repository: repository,
        provider,
        snapshot,
        read_token: prepared["readToken"].as_str().unwrap().to_owned(),
        state_token: prepared["stateToken"].as_str().unwrap().to_owned(),
        paths,
        old_text,
        new_text,
    }
}

/// Verifies the complete 30-path native inventory contract shared by every canary.
fn assert_canary_paths(paths: &BTreeMap<String, String>) {
    let expected_paths = (0..30)
        .map(|index| format!("path-{index:03}.txt"))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        paths.values().cloned().collect::<BTreeSet<_>>(),
        expected_paths
    );
    assert_eq!(paths.len(), expected_paths.len());
}

#[test]
fn native_scale_canary_recovers_oversized_unicode_batches_atomically() {
    let canary = prepare_native_scale_canary(false);
    let root = canary.root();
    let id = canary
        .paths
        .iter()
        .find(|(_, path)| *path == "path-000.txt")
        .unwrap()
        .0;
    canary_unicode_batch(
        &root,
        &canary.provider,
        &canary.snapshot,
        &canary.read_token,
        id,
        &canary.old_text,
        &canary.new_text,
    );
    assert_eq!(canary.provider.writes.get(), 0);
}

fn judge_scale_canary_group(
    canary: &NativeScaleCanary,
    root: &Path,
    state_token: &str,
    group: &[String],
) -> Value {
    let request = json!({"stateToken": state_token, "items": group.iter().map(|id|
        json!({"id":id, "judgment":{
            "disposition":"insignificant", "rationale":"synthetic rationale ".repeat(120),
            "evidence":[format!("{id}:patch")], "concerns":[], "interactions":[]
        }, "previousDigest":null})
    ).collect::<Vec<_>>()});
    canary_work(
        root,
        &canary.provider,
        &canary.snapshot,
        "judge-batch",
        &["--batch-path".into(), request.to_string()],
    )
    .unwrap()
}

#[test]
fn native_scale_canary_reads_complete_batches_before_sequential_judgments() {
    let canary = prepare_native_scale_canary(true);
    let root = canary.root();
    let paths = &canary.paths;
    let read_limit = fs::read_to_string(root.join("policy.md"))
        .unwrap()
        .chars()
        .count();
    let mut references = vec!["policy".to_owned()];
    references.extend(paths.keys().map(|id| format!("{id}:patch")));
    assert_eq!(references.len(), 31);
    let mut read_batch_count = 0;
    for group in references.chunks(4) {
        let request = json!({"readToken":canary.read_token,"items":group.iter().map(|reference|
            json!({"reference":reference,"offset":0,"limit":read_limit})
        ).collect::<Vec<_>>()});
        let response = canary_work(
            &root,
            &canary.provider,
            &canary.snapshot,
            "read-batch",
            &["--batch-path".into(), request.to_string()],
        )
        .unwrap();
        assert!(serde_json::to_vec_pretty(&response).unwrap().len() < 16_384);
        assert_eq!(response["snapshotDigest"], canary.snapshot);
        assert_eq!(response["readToken"], canary.read_token);
        let items = response["items"].as_array().unwrap();
        assert_eq!(items.len(), group.len());
        for (item, reference) in items.iter().zip(group) {
            assert_eq!(item["reference"], *reference);
            assert_eq!(item["complete"], true);
        }
        read_batch_count += 1;
    }
    assert_eq!(read_batch_count, 8);
    let persisted: Value =
        serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
    assert_eq!(
        persisted["inventory"][0]["assessmentBudget"]["readBatches"],
        8
    );
    assert!(
        persisted["inventory"][0]["assessment"]["state"]["decisions"]
            .as_object()
            .unwrap()
            .is_empty()
    );
    let ids = paths.keys().cloned().collect::<Vec<_>>();
    let mut state_token = canary.state_token.clone();
    let mut expected_judged = BTreeSet::new();
    for group in ids.chunks(15) {
        let concluded = judge_scale_canary_group(&canary, &root, &state_token, group);
        assert_eq!(concluded["concludedChangeCount"], 15);
        let next_state_token = concluded["stateToken"].as_str().unwrap();
        assert_ne!(next_state_token, state_token);
        next_state_token.clone_into(&mut state_token);
        expected_judged.extend(group.iter().cloned());
        assert_eq!(
            concluded["progress"]["judgedChangeCount"].as_u64().unwrap(),
            u64::try_from(expected_judged.len()).unwrap()
        );
        let persisted: Value =
            serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
        let persisted_judged: BTreeSet<String> =
            persisted["inventory"][0]["assessment"]["state"]["decisions"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
        assert_eq!(persisted_judged, expected_judged);
    }
    assert_eq!(canary.provider.writes.get(), 0);
}

#[test]
fn native_scale_canary_grows_summary_after_sequential_judgment_batches() {
    let canary = prepare_native_scale_canary(true);
    let root = canary.root();
    let (seen, judged, pages) = canary_pages(&root, &canary.provider, &canary.snapshot);
    assert_eq!(seen, canary.paths);
    assert!(judged.is_empty());
    assert_eq!(pages, 5);

    let ids = seen.keys().cloned().collect::<Vec<_>>();
    assert_eq!(ids.len(), 30);
    let mut state_token = canary.state_token.clone();
    let mut expected_judged = BTreeSet::new();
    for (group, expected_pages) in ids.chunks(15).zip([9, 15]) {
        let concluded = judge_scale_canary_group(&canary, &root, &state_token, group);
        assert_eq!(concluded["concludedChangeCount"], 15);
        let next_state_token = concluded["stateToken"].as_str().unwrap();
        assert_ne!(next_state_token, state_token);
        next_state_token.clone_into(&mut state_token);
        expected_judged.extend(group.iter().cloned());
        assert_eq!(
            concluded["progress"]["judgedChangeCount"].as_u64().unwrap(),
            u64::try_from(expected_judged.len()).unwrap()
        );
        let (seen, judged, pages) = canary_pages(&root, &canary.provider, &canary.snapshot);
        assert_eq!(seen, canary.paths);
        assert_eq!(judged, expected_judged);
        assert_eq!(pages, expected_pages);
    }
    assert_eq!(canary.provider.writes.get(), 0);
}

#[test]
fn incomplete_budget_records_are_rejected_without_mutation() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("legacy");
    let provider = repository.provider(false);
    let inspected = discover_inspect(&root, &provider, false);
    let snapshot = inspected["items"][0]["snapshotDigest"].as_str().unwrap();
    prepare_inventory(&root, &provider, snapshot);
    let path = root.join("run.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    // Missing current-schema fields cannot silently select an older unbounded workflow.
    for (pointer, replacement) in [
        ("/assessmentBudgetEnabled", None),
        ("/assessmentBudgetEnabled", Some(json!(false))),
        ("/inventory/0/assessmentBudget", None),
        ("/inventory/0/assessmentBudget/pausedAtMilliseconds", None),
        ("/inventory/0/assessmentBudget/workerReservations", None),
        ("/inventory/0/assessmentBudget/evidencePages", None),
        ("/inventory/0/assessmentBudget/deliveredTextBytes", None),
        ("/inventory/0/assessmentBudget/readBatches", None),
        ("/inventory/0/assessmentBudget/judgmentBatches", None),
    ] {
        let mut record = original.clone();
        if let Some(value) = replacement {
            *record.pointer_mut(pointer).unwrap() = value;
        } else {
            let (parent, field) = pointer.rsplit_once('/').unwrap();
            record
                .pointer_mut(parent)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(field);
        }
        let before = serde_json::to_vec(&record).unwrap();
        fs::write(&path, &before).unwrap();
        let calls = provider.service_calls.get();
        assert_eq!(
            ss_ai::classification(&invoke(&root, &provider, "results", &[]).unwrap_err()),
            ss_ai_runtime::ErrorKind::InvalidState
        );
        let focus_session = empty_instruction_batches(&root, &provider);
        assert_eq!(
            ss_ai::classification(
                &work(
                    &root,
                    &provider,
                    "prepare",
                    snapshot,
                    &["--focus-areas-session".to_owned(), focus_session],
                )
                .unwrap_err()
            ),
            ss_ai::ErrorKind::InvalidState
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(provider.writes.get(), 0);
        assert_eq!(provider.service_calls.get(), calls);
    }
}

/// Previous-format runs remain untouched when their schema is unsupported.
#[test]
fn legacy_records_require_a_fresh_run() {
    for ado in [false, true] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("legacy");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("run.json");
        fs::write(
            &path,
            serde_json::to_vec(&json!({"schemaVersion": 14})).unwrap(),
        )
        .unwrap();
        let before = fs::read(&path).unwrap();
        let provider = if ado {
            Provider::ado(scope.path(), &"a".repeat(40), &"b".repeat(40))
        } else {
            Provider::new(scope.path(), &"a".repeat(40), &"b".repeat(40))
        };
        let error = invoke(&root, &provider, "results", &[]).unwrap_err();
        assert_eq!(
            ss_ai::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(provider.writes.get(), 0);
        assert_eq!(provider.service_calls.get(), 0);
    }
}

/// Drives the documented focus-area sequence to its first pending worker.
fn prepare_focus_sequence(
    root: &Path,
    provider: &Provider,
    focus_areas_session: &str,
) -> (String, Value, Value) {
    let inspected = discover_inspect(root, provider, false);
    let snapshot = inspected["items"][0]["snapshotDigest"]
        .as_str()
        .unwrap_or_else(|| panic!("{inspected}"))
        .to_owned();
    work(
        root,
        provider,
        "prepare",
        &snapshot,
        &[
            "--focus-areas-session".to_owned(),
            focus_areas_session.to_owned(),
        ],
    )
    .unwrap();
    if let Some(replies) = &provider.git_replies {
        assert!(!replies.is_empty(), "Recorded Git sequence cannot be empty");
        assert_eq!(
            provider.git_position.get(),
            replies.len(),
            "Recorded focus preparation must consume its Git sequence exactly once"
        );
    }
    let prepared = work(root, provider, "assessment", &snapshot, &[]).unwrap();
    let bundle = work(
        root,
        provider,
        "read-next",
        &snapshot,
        &[
            "--read-token".to_owned(),
            prepared["readToken"].as_str().unwrap().to_owned(),
        ],
    )
    .unwrap();
    assert!(
        bundle["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item.get("text").is_some() && item.get("contentDigest").is_some())
    );
    let changes = prepared["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| change["reference"].clone())
        .collect::<Vec<_>>();
    let conclusions = json!({
        "stateToken": prepared["stateToken"],
        "groups": [{
            "changes": changes,
            "disposition": "insignificant",
            "rationale": "The fixture edits preserve behavior."
        }]
    });
    let recorded = work(
        root,
        provider,
        "conclude",
        &snapshot,
        &["--conclusions-path".to_owned(), conclusions.to_string()],
    )
    .unwrap();
    let synthesis = json!({
        "stateToken": recorded["stateToken"],
        "disposition": "insignificant",
        "rationale": "Combined fixture changes introduce no relevant regression.",
        "discussion": "The complete fixture discussion has no material objection."
    });
    let pending = work(
        root,
        provider,
        "synthesize",
        &snapshot,
        &["--synthesis-path".to_owned(), synthesis.to_string()],
    )
    .unwrap();
    assert_eq!(pending["status"], "awaitingFocusAreaChecks");
    assert!(pending["assessmentDigest"].is_null());
    assert_eq!(
        pending["focusAreaProgress"]["status"],
        "awaitingFocusAreaChecks"
    );
    assert_eq!(pending["focusAreaProgress"]["nextBatchId"], "batch-001");
    let focus_areas =
        load_verified_user_focus_areas(Path::new(focus_areas_session), &FixedClock).unwrap();
    let focus_page = json!({
        "items": focus_areas.focus_areas.iter().map(|area| json!({
            "focusAreaId": area.id,
            "title": area.title,
            "chapterIds": area.chapter_ids
        })).collect::<Vec<_>>()
    });
    (snapshot, prepared, focus_page)
}

fn write_focus_verdict_draft(batch: &Value, verdict: &Value) -> String {
    let path = batch["draftVerdictPath"].as_str().unwrap();
    fs::write(path, serde_json::to_vec_pretty(verdict).unwrap()).unwrap();
    path.to_owned()
}

#[test]
fn sequential_focus_areas_short_circuit_refusal_and_complete_other_outcomes() {
    let repository = RecordedSources::get();
    for (name, first_disposition, second_disposition, expected_status) in [
        ("significant", "significant", "insignificant", "needsReview"),
        (
            "uncertain-significant",
            "uncertain",
            "significant",
            "needsReview",
        ),
        (
            "insignificant",
            "insignificant",
            "insignificant",
            "readyToReapprove",
        ),
        ("uncertain", "uncertain", "insignificant", "failed"),
    ] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join(name);
        fs::create_dir_all(&root).unwrap();
        let provider = repository.provider(false);
        let focus_session = prepared_focus_areas(&root, &["alpha", "beta", "gamma"]);
        let (snapshot, prepared, focus_page) =
            prepare_focus_sequence(&root, &provider, &focus_session);
        let areas = focus_page["items"].as_array().unwrap();
        assert_eq!(areas.len(), 3);
        let change_id = prepared["changes"][0]["id"].as_str().unwrap();
        let evidence = format!("{change_id}:patch");
        let reserved = work(
            &root,
            &provider,
            "advance-focus-areas",
            &snapshot,
            &[
                "--skill-root".to_owned(),
                root.to_str().unwrap().to_owned(),
                "--executable".to_owned(),
                root.join("ss-ai").to_str().unwrap().to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(reserved["budget"]["focusAreaWorkerReservations"], 3);
        let batch = &reserved["batches"][0];
        let page = work(
            &root,
            &provider,
            "read-focus-area-batch",
            &snapshot,
            &[
                "--snapshot-digest".to_owned(),
                batch["snapshotDigest"].as_str().unwrap().to_owned(),
                "--batch-id".to_owned(),
                batch["batchId"].as_str().unwrap().to_owned(),
                "--attempt-id".to_owned(),
                batch["attemptId"].as_str().unwrap().to_owned(),
                "--assignment-digest".to_owned(),
                batch["assignmentDigest"].as_str().unwrap().to_owned(),
            ],
        )
        .unwrap();
        assert!(
            page["text"]
                .as_str()
                .unwrap()
                .contains("Mandatory fixture rule")
        );

        let mut verdicts = areas
            .iter()
            .enumerate()
            .map(|(index, area)| {
                let focus_area_id = area["focusAreaId"].as_str().unwrap();
                let chapter_id = format!(
                    "s{}",
                    ["alpha", "beta", "gamma"]
                        .iter()
                        .position(|id| *id == focus_area_id)
                        .unwrap()
                        .saturating_add(1)
                );
                let disposition = if index == 0 {
                    first_disposition
                } else {
                    second_disposition
                };
                let violations = if disposition == "significant" {
                    json!([{
                        "chapterId": chapter_id,
                        "guidelineSummary": "Mandatory fixture rule was violated.",
                        "changeId": change_id
                    }])
                } else {
                    json!([])
                };
                json!({
                    "focusAreaId": focus_area_id,
                    "disposition": disposition,
                    "rationale": if disposition == "uncertain" {
                        "The available evidence does not establish compliance."
                    } else if disposition == "significant" {
                        "The mandatory fixture rule is violated."
                    } else {
                        "The focus area found no strong violation."
                    },
                    "violations": violations,
                    "evidence": if disposition == "significant" {
                        json!([evidence])
                    } else {
                        json!([])
                    }
                })
            })
            .collect::<Vec<_>>();
        if first_disposition == "significant" {
            verdicts.truncate(1);
        } else if first_disposition == "uncertain" && second_disposition == "significant" {
            verdicts.truncate(2);
        }
        let verdict = json!({ "verdicts": verdicts });
        let recorded = work(
            &root,
            &provider,
            "record-focus-area-batch",
            &snapshot,
            &[
                "--batch-id".to_owned(),
                batch["batchId"].as_str().unwrap().to_owned(),
                "--attempt-id".to_owned(),
                batch["attemptId"].as_str().unwrap().to_owned(),
                "--assignment-digest".to_owned(),
                batch["assignmentDigest"].as_str().unwrap().to_owned(),
                "--verdict-path".to_owned(),
                write_focus_verdict_draft(batch, &verdict),
            ],
        )
        .unwrap();
        assert_eq!(recorded["status"], "complete");
        if first_disposition == "significant" || second_disposition == "significant" {
            let replayed = work(
                &root,
                &provider,
                "record-focus-area-batch",
                &snapshot,
                &[
                    "--batch-id".to_owned(),
                    batch["batchId"].as_str().unwrap().to_owned(),
                    "--attempt-id".to_owned(),
                    batch["attemptId"].as_str().unwrap().to_owned(),
                    "--assignment-digest".to_owned(),
                    batch["assignmentDigest"].as_str().unwrap().to_owned(),
                    "--verdict-path".to_owned(),
                    write_focus_verdict_draft(batch, &verdict),
                ],
            )
            .unwrap();
            assert_eq!(replayed["status"], "alreadyComplete");
        }
        let results = invoke(&root, &provider, "results", &[]).unwrap();
        assert_eq!(
            results["items"][0]["status"], expected_status,
            "{name}: {results}"
        );
        let progress = work(
            &root,
            &provider,
            "advance-focus-areas",
            &snapshot,
            &[
                "--skill-root".to_owned(),
                root.to_str().unwrap().to_owned(),
                "--executable".to_owned(),
                root.join("ss-ai").to_str().unwrap().to_owned(),
                "--max-concurrent".to_owned(),
                "3".to_owned(),
            ],
        )
        .unwrap();
        let checked = progress["progress"]["checkedFocusAreas"].as_u64().unwrap();
        if first_disposition == "significant" || second_disposition == "significant" {
            assert_eq!(
                checked,
                if first_disposition == "significant" {
                    1
                } else {
                    2
                }
            );
            notify(&root, &provider, &snapshot).unwrap();
        } else {
            assert_eq!(checked, 3);
            if first_disposition == "insignificant" {
                publish(&root, &provider, &snapshot).unwrap();
            } else {
                notify(&root, &provider, &snapshot).unwrap();
                assert_eq!(results["items"][0]["error"]["kind"], "service");
            }
        }
    }
}

fn focus_area_refusals_and_overrides_use_bound_request_bundles(ado: bool, disposition: &str) {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join(format!("{ado}-{disposition}"));
    fs::create_dir_all(&root).unwrap();
    let provider = repository.provider(ado);
    provider.enable_self_request();
    let focus_session = prepared_focus_areas(&root, &["alpha"]);
    let (snapshot, prepared, _) = prepare_focus_sequence(&root, &provider, &focus_session);
    let change_id = prepared["changes"][0]["id"].as_str().unwrap();
    let reserved = work(
        &root,
        &provider,
        "advance-focus-areas",
        &snapshot,
        &[
            "--skill-root".to_owned(),
            root.to_str().unwrap().to_owned(),
            "--executable".to_owned(),
            root.join("ss-ai").to_str().unwrap().to_owned(),
        ],
    )
    .unwrap();
    let batch = &reserved["batches"][0];
    let current = work(&root, &provider, "assessment", &snapshot, &[]).unwrap();
    assert!(
        current["selfRequestCount"].as_u64().unwrap() > 0,
        "{current}"
    );
    let violation = if disposition == "significant" {
        json!([{
            "chapterId": "s1",
            "guidelineSummary": "Mandatory fixture rule was violated.",
            "changeId": change_id
        }])
    } else {
        json!([])
    };
    let fixing_commit = if ado {
        provider.evidence.borrow()["sourceCommit"]
            .as_str()
            .unwrap()
            .to_owned()
    } else {
        provider.evidence.borrow()["pullRequest"]["head"]["sha"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let mut exemptions = Vec::new();
    if disposition == "insignificant" {
        exemptions.push(json!({
            "providerCommentId": if ado {
                "ado:thread:30:comment:31"
            } else {
                "github:issue-comment:30"
            },
            "authorAccountId": if ado {
                "10000000-0000-4000-8000-000000000001"
            } else {
                "42"
            },
            "changeId": "c1",
            "fixingCommit": fixing_commit,
            "affectedEffect": "The exact implementation requested this correction.",
            "rationale": "The self-authored request overrides the conflicting guideline.",
            "overriddenFocusAreaId": "alpha",
            "overriddenChapterId": "s1"
        }));
    }
    let verdict = json!({
        "verdicts": [{
            "focusAreaId": "alpha",
            "disposition": disposition,
            "rationale": "The complete assigned evidence supports this verdict.",
            "violations": violation,
            "evidence": if disposition == "significant" {
                json!([format!("{change_id}:patch")])
            } else {
                json!([])
            },
            "selfAuthoredExemptions": exemptions
        }]
    });
    let record_arguments = [
        "--batch-id".to_owned(),
        batch["batchId"].as_str().unwrap().to_owned(),
        "--attempt-id".to_owned(),
        batch["attemptId"].as_str().unwrap().to_owned(),
        "--assignment-digest".to_owned(),
        batch["assignmentDigest"].as_str().unwrap().to_owned(),
        "--verdict-path".to_owned(),
        write_focus_verdict_draft(batch, &verdict),
    ];
    let recorded = work(
        &root,
        &provider,
        "record-focus-area-batch",
        &snapshot,
        &record_arguments,
    )
    .unwrap();
    assert_eq!(recorded["status"], "complete");
    let bundle = work(
        &root,
        &provider,
        "read-self-authored-requests",
        &snapshot,
        &[
            "--snapshot-digest".to_owned(),
            batch["snapshotDigest"].as_str().unwrap().to_owned(),
            "--batch-id".to_owned(),
            batch["batchId"].as_str().unwrap().to_owned(),
            "--attempt-id".to_owned(),
            batch["attemptId"].as_str().unwrap().to_owned(),
            "--assignment-digest".to_owned(),
            batch["assignmentDigest"].as_str().unwrap().to_owned(),
            "--offset".to_owned(),
            "0".to_owned(),
            "--limit".to_owned(),
            "12288".to_owned(),
        ],
    )
    .unwrap();
    assert_eq!(bundle["complete"], true);
    assert!(bundle["text"].as_str().unwrap().contains("requests"));
}

#[test]
fn github_significant_focus_area_refusals_use_bound_request_bundles() {
    focus_area_refusals_and_overrides_use_bound_request_bundles(false, "significant");
}

#[test]
fn github_uncertain_focus_area_refusals_use_bound_request_bundles() {
    focus_area_refusals_and_overrides_use_bound_request_bundles(false, "uncertain");
}

#[test]
fn github_insignificant_focus_area_overrides_use_bound_request_bundles() {
    focus_area_refusals_and_overrides_use_bound_request_bundles(false, "insignificant");
}

#[test]
fn ado_significant_focus_area_refusals_use_bound_request_bundles() {
    focus_area_refusals_and_overrides_use_bound_request_bundles(true, "significant");
}

#[test]
fn ado_uncertain_focus_area_refusals_use_bound_request_bundles() {
    focus_area_refusals_and_overrides_use_bound_request_bundles(true, "uncertain");
}

#[test]
fn ado_insignificant_focus_area_overrides_use_bound_request_bundles() {
    focus_area_refusals_and_overrides_use_bound_request_bundles(true, "insignificant");
}

#[test]
fn parallel_focus_area_batches_recover_dispatch_and_short_circuit_live_work() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("parallel-focus-batches");
    fs::create_dir_all(&root).unwrap();
    let provider = repository.provider(false);
    let focus_session =
        prepared_focus_areas(&root, &["alpha", "beta", "gamma", "delta", "epsilon"]);
    let (snapshot, prepared, _) = prepare_focus_sequence(&root, &provider, &focus_session);
    work(
        &root,
        &provider,
        "prepare",
        &snapshot,
        &["--focus-areas-session".to_owned(), focus_session],
    )
    .unwrap();
    let executable = root.join("ss-ai");
    let advance = |extra: &[String]| {
        let mut args = vec![
            "--skill-root".to_owned(),
            root.to_str().unwrap().to_owned(),
            "--executable".to_owned(),
            executable.to_str().unwrap().to_owned(),
            "--max-concurrent".to_owned(),
            "16".to_owned(),
        ];
        args.extend_from_slice(extra);
        work(&root, &provider, "advance-focus-areas", &snapshot, &args).unwrap()
    };

    let first = advance(&[]);
    assert_eq!(first["action"], "dispatchBatches");
    let batches = first["batches"].as_array().unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!(first["progress"]["activeBatches"], 2);

    let replay = advance(&[]);
    assert_eq!(replay["action"], "dispatchBatches");
    assert_eq!(replay["batches"], first["batches"]);

    for batch in batches {
        let page = work(
            &root,
            &provider,
            "read-focus-area-batch",
            &snapshot,
            &[
                "--snapshot-digest".to_owned(),
                batch["snapshotDigest"].as_str().unwrap().to_owned(),
                "--batch-id".to_owned(),
                batch["batchId"].as_str().unwrap().to_owned(),
                "--attempt-id".to_owned(),
                batch["attemptId"].as_str().unwrap().to_owned(),
                "--assignment-digest".to_owned(),
                batch["assignmentDigest"].as_str().unwrap().to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(page["complete"], true);
        assert_eq!(page["assignmentDigest"], batch["assignmentDigest"]);
    }

    let waiting = advance(&[]);
    assert_eq!(waiting["action"], "dispatchBatches");
    let active = waiting["activeAttempts"].as_array().unwrap();
    assert_eq!(active.len(), 2);
    for attempt in active {
        assert_eq!(attempt["snapshotDigest"], snapshot);
        assert!(attempt["assignmentDigest"].as_str().is_some());
        assert!(attempt["assignmentPath"].as_str().is_some());
        assert!(attempt["batchId"].as_str().is_some());
        assert!(attempt["attemptId"].as_str().is_some());
    }

    let assignment: Value =
        serde_json::from_slice(&fs::read(batches[0]["assignmentPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(
        assignment["payload"]["draftVerdictPath"],
        batches[0]["draftVerdictPath"]
    );
    let change_id = prepared["changes"][0]["id"].as_str().unwrap();
    let verdicts = assignment["payload"]["focusAreas"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(index, area)| {
            let significant = index == 0;
            json!({
                "focusAreaId": area["focusAreaId"],
                "disposition": if significant { "significant" } else { "insignificant" },
                "rationale": if significant { "A mandatory rule is violated." } else { "The focus area is satisfied." },
                "violations": if significant {
                    json!([{
                        "chapterId": area["chapterIds"][0],
                        "guidelineSummary": "Preserve the required invariant.",
                        "changeId": change_id
                    }])
                } else {
                    json!([])
                },
                "evidence": if significant { json!([format!("{change_id}:patch")]) } else { json!([]) }
            })
        })
        .take(1)
        .collect::<Vec<_>>();
    let verdict = json!({ "verdicts": verdicts });
    let recorded = work(
        &root,
        &provider,
        "record-focus-area-batch",
        &snapshot,
        &[
            "--batch-id".to_owned(),
            batches[0]["batchId"].as_str().unwrap().to_owned(),
            "--attempt-id".to_owned(),
            batches[0]["attemptId"].as_str().unwrap().to_owned(),
            "--assignment-digest".to_owned(),
            batches[0]["assignmentDigest"].as_str().unwrap().to_owned(),
            "--verdict-path".to_owned(),
            write_focus_verdict_draft(&batches[0], &verdict),
        ],
    )
    .unwrap();
    assert_eq!(recorded["status"], "complete");
    assert_eq!(recorded["progress"]["activeBatches"], 0);

    let late = work(
        &root,
        &provider,
        "record-focus-area-batch",
        &snapshot,
        &[
            "--batch-id".to_owned(),
            batches[1]["batchId"].as_str().unwrap().to_owned(),
            "--attempt-id".to_owned(),
            batches[1]["attemptId"].as_str().unwrap().to_owned(),
            "--assignment-digest".to_owned(),
            batches[1]["assignmentDigest"].as_str().unwrap().to_owned(),
            "--verdict-path".to_owned(),
            write_focus_verdict_draft(&batches[1], &verdict),
        ],
    )
    .unwrap();
    assert_eq!(late["status"], "alreadyComplete");
    assert_eq!(late["outcome"], "shortCircuited");
}

#[test]
fn out_of_order_focus_area_staging_accepts_in_deterministic_queue_order() {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("ordered-focus-batches");
    fs::create_dir_all(&root).unwrap();
    let provider = Provider::new(
        repository.path(),
        &SOURCE_REPOSITORY_TEMPLATE.old,
        &SOURCE_REPOSITORY_TEMPLATE.new,
    );
    let focus_session =
        prepared_focus_areas(&root, &["alpha", "beta", "gamma", "delta", "epsilon"]);
    let (snapshot, prepared, _) = prepare_focus_sequence(&root, &provider, &focus_session);
    let reserved = work(
        &root,
        &provider,
        "advance-focus-areas",
        &snapshot,
        &[
            "--skill-root".to_owned(),
            root.to_str().unwrap().to_owned(),
            "--executable".to_owned(),
            root.join("ss-ai").to_str().unwrap().to_owned(),
        ],
    )
    .unwrap();
    let batches = reserved["batches"].as_array().unwrap();
    let change_id = prepared["changes"][0]["id"].as_str().unwrap();
    let batch_verdict = |batch: &Value, significant: bool| {
        let assignment: Value =
            serde_json::from_slice(&fs::read(batch["assignmentPath"].as_str().unwrap()).unwrap())
                .unwrap();
        json!({
            "verdicts": assignment["payload"]["focusAreas"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(index, area)| {
                    let is_significant = significant
                        && index == 0;
                    json!({
                        "focusAreaId": area["focusAreaId"],
                        "disposition": if is_significant { "significant" } else { "insignificant" },
                        "rationale": if is_significant {
                            "A mandatory rule is violated."
                        } else {
                            "The focus area is satisfied."
                        },
                        "violations": if is_significant {
                            json!([{
                                "chapterId": area["chapterIds"][0],
                                "guidelineSummary": "Preserve the required invariant.",
                                "changeId": change_id
                            }])
                        } else {
                            json!([])
                        },
                        "evidence": if is_significant {
                            json!([format!("{change_id}:patch")])
                        } else {
                            json!([])
                        }
                    })
                })
                .collect::<Vec<_>>()
        })
    };
    let submit = |batch: &Value, verdict: Value| {
        work(
            &root,
            &provider,
            "record-focus-area-batch",
            &snapshot,
            &[
                "--batch-id".to_owned(),
                batch["batchId"].as_str().unwrap().to_owned(),
                "--attempt-id".to_owned(),
                batch["attemptId"].as_str().unwrap().to_owned(),
                "--assignment-digest".to_owned(),
                batch["assignmentDigest"].as_str().unwrap().to_owned(),
                "--verdict-path".to_owned(),
                write_focus_verdict_draft(batch, &verdict),
            ],
        )
    };

    assert!(
        submit(&batches[1], batch_verdict(&batches[0], false)).is_err(),
        "A verdict from another immutable batch must be rejected"
    );
    let staged = submit(&batches[1], batch_verdict(&batches[1], true)).unwrap();
    assert_eq!(staged["status"], "recorded");
    assert_eq!(staged["progress"]["checkedFocusAreas"], 0);
    assert_eq!(staged["progress"]["nextBatchId"], "batch-001");
    let resumed = work(
        &root,
        &provider,
        "advance-focus-areas",
        &snapshot,
        &[
            "--skill-root".to_owned(),
            root.to_str().unwrap().to_owned(),
            "--executable".to_owned(),
            root.join("ss-ai").to_str().unwrap().to_owned(),
        ],
    )
    .unwrap();
    assert!(
        resumed["batches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|batch| batch["batchId"] != batches[1]["batchId"])
    );

    let accepted = submit(&batches[0], batch_verdict(&batches[0], false)).unwrap();
    assert_eq!(accepted["status"], "complete");
    assert_eq!(accepted["progress"]["checkedFocusAreas"], 5);
    assert_eq!(accepted["progress"]["pendingBatches"], 0);
    assert_eq!(accepted["progress"]["activeBatches"], 0);
}

#[test]
fn failed_focus_area_attempt_retries_with_monotonic_revision() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("focus-batch-reconciliation");
    fs::create_dir_all(&root).unwrap();
    let provider = repository.provider(false);
    let focus_session = prepared_focus_areas(&root, &["alpha"]);
    let (snapshot, _, _) = prepare_focus_sequence(&root, &provider, &focus_session);
    let advance_args = [
        "--skill-root".to_owned(),
        root.to_str().unwrap().to_owned(),
        "--executable".to_owned(),
        root.join("ss-ai").to_str().unwrap().to_owned(),
    ];
    let first = work(
        &root,
        &provider,
        "advance-focus-areas",
        &snapshot,
        &advance_args,
    )
    .unwrap();
    let attempt = &first["batches"][0];
    let first_path = Path::new(attempt["assignmentPath"].as_str().unwrap());
    assert!(first_path.exists());

    let stale_read = work(
        &root,
        &provider,
        "read-focus-area-batch",
        &snapshot,
        &[
            "--snapshot-digest".to_owned(),
            "stale-snapshot".to_owned(),
            "--batch-id".to_owned(),
            attempt["batchId"].as_str().unwrap().to_owned(),
            "--attempt-id".to_owned(),
            attempt["attemptId"].as_str().unwrap().to_owned(),
            "--assignment-digest".to_owned(),
            attempt["assignmentDigest"].as_str().unwrap().to_owned(),
        ],
    )
    .unwrap_err();
    assert_eq!(
        ss_ai::classification(&stale_read),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    let failed_draft = Path::new(attempt["draftVerdictPath"].as_str().unwrap());
    fs::write(failed_draft, br#"{"verdicts":[]}"#).unwrap();
    let rejected = work(
        &root,
        &provider,
        "record-focus-area-batch",
        &snapshot,
        &[
            "--batch-id".to_owned(),
            attempt["batchId"].as_str().unwrap().to_owned(),
            "--attempt-id".to_owned(),
            attempt["attemptId"].as_str().unwrap().to_owned(),
            "--assignment-digest".to_owned(),
            attempt["assignmentDigest"].as_str().unwrap().to_owned(),
            "--verdict-path".to_owned(),
            failed_draft.to_str().unwrap().to_owned(),
        ],
    )
    .unwrap_err();
    assert_eq!(
        ss_ai::classification(&rejected),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    let second = work(
        &root,
        &provider,
        "advance-focus-areas",
        &snapshot,
        &advance_args,
    )
    .unwrap();
    assert_eq!(second["batches"][0]["attemptId"], "batch-001-attempt-002");
    assert!(first_path.exists());
    assert_ne!(
        first_path,
        Path::new(second["batches"][0]["assignmentPath"].as_str().unwrap())
    );
    let assignment: Value = serde_json::from_slice(&fs::read(first_path).unwrap()).unwrap();
    let area = &assignment["payload"]["focusAreas"][0];
    let stale_verdict = json!({
        "verdicts": [{
            "focusAreaId": area["focusAreaId"],
            "disposition": "insignificant",
            "rationale": "The rule is satisfied.",
            "violations": [],
            "evidence": []
        }]
    });
    fs::write(
        attempt["draftVerdictPath"].as_str().unwrap(),
        serde_json::to_vec_pretty(&stale_verdict).unwrap(),
    )
    .unwrap();
    let stale = work(
        &root,
        &provider,
        "record-focus-area-batch",
        &snapshot,
        &[
            "--batch-id".to_owned(),
            attempt["batchId"].as_str().unwrap().to_owned(),
            "--attempt-id".to_owned(),
            attempt["attemptId"].as_str().unwrap().to_owned(),
            "--assignment-digest".to_owned(),
            attempt["assignmentDigest"].as_str().unwrap().to_owned(),
            "--verdict-path".to_owned(),
            attempt["draftVerdictPath"].as_str().unwrap().to_owned(),
        ],
    )
    .unwrap_err();
    assert_eq!(
        ss_ai::classification(&stale),
        ss_ai_runtime::ErrorKind::InvalidState
    );
}

#[test]
fn malformed_focus_area_draft_retries_with_monotonic_revision() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("focus-batch-malformed-retry");
    fs::create_dir_all(&root).unwrap();
    let provider = repository.provider(false);
    let focus_session = prepared_focus_areas(&root, &["alpha"]);
    let (snapshot, _, _) = prepare_focus_sequence(&root, &provider, &focus_session);
    let advance_args = [
        "--skill-root".to_owned(),
        root.to_str().unwrap().to_owned(),
        "--executable".to_owned(),
        root.join("ss-ai").to_str().unwrap().to_owned(),
    ];
    let first = work(
        &root,
        &provider,
        "advance-focus-areas",
        &snapshot,
        &advance_args,
    )
    .unwrap();
    let attempt = &first["batches"][0];
    let malformed_draft = Path::new(attempt["draftVerdictPath"].as_str().unwrap());
    let malformed_bytes = br#"{"verdicts":[{"focusAreaId":"alpha","disposition":"invalid""#;
    fs::write(malformed_draft, malformed_bytes).unwrap();

    let rejected = work(
        &root,
        &provider,
        "record-focus-area-batch",
        &snapshot,
        &[
            "--batch-id".to_owned(),
            attempt["batchId"].as_str().unwrap().to_owned(),
            "--attempt-id".to_owned(),
            attempt["attemptId"].as_str().unwrap().to_owned(),
            "--assignment-digest".to_owned(),
            attempt["assignmentDigest"].as_str().unwrap().to_owned(),
            "--verdict-path".to_owned(),
            malformed_draft.to_str().unwrap().to_owned(),
        ],
    )
    .unwrap_err();
    assert_eq!(
        ss_ai::classification(&rejected),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    // The malformed draft must be preserved untouched while the attempt is retired.
    assert_eq!(fs::read(malformed_draft).unwrap(), malformed_bytes);

    let second = work(
        &root,
        &provider,
        "advance-focus-areas",
        &snapshot,
        &advance_args,
    )
    .unwrap();
    assert_eq!(
        second["activeAttempts"][0]["attemptId"],
        "batch-001-attempt-002"
    );
    assert_eq!(second["batches"][0]["attemptId"], "batch-001-attempt-002");
    assert_ne!(
        attempt["draftVerdictPath"],
        second["batches"][0]["draftVerdictPath"]
    );
}

#[test]
fn first_inspection_has_no_budget_and_bad_focus_preparation_does_not_start_one() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("budget-start");
    let provider = repository.provider(false);
    let inspected = discover_inspect(&root, &provider, false);
    let snapshot = inspected["items"][0]["snapshotDigest"]
        .as_str()
        .unwrap()
        .to_owned();
    let before: Value = serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
    assert!(before["inventory"][0]["assessmentBudget"].is_null());

    let degraded = root.join("degraded-focus-session");
    fs::create_dir_all(&degraded).unwrap();
    assert_eq!(
        ss_ai::classification(
            &work(
                &root,
                &provider,
                "prepare",
                &snapshot,
                &[
                    "--focus-areas-session".to_owned(),
                    degraded.to_string_lossy().into_owned(),
                ],
            )
            .unwrap_err()
        ),
        ss_ai::ErrorKind::InvalidInput
    );
    let after: Value = serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
    assert!(after["inventory"][0]["assessmentBudget"].is_null());
    assert_eq!(after["inventory"][0]["assessment"], Value::Null);
}

/// A degraded published instruction catalog cannot authorize any reapproval work.
#[test]
fn degraded_published_instruction_catalog_refuses_reapproval() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("degraded-instruction-catalog");
    let provider = repository.provider(false);
    let inspected = discover_inspect(&root, &provider, false);
    let snapshot = inspected["items"][0]["snapshotDigest"]
        .as_str()
        .unwrap()
        .to_owned();
    let focus_session = prepared_focus_areas_with_degradation(&root, &["alpha"], true);

    let error = work(
        &root,
        &provider,
        "prepare",
        &snapshot,
        &["--focus-areas-session".to_owned(), focus_session],
    )
    .expect_err("degraded instruction publication must block preparation");
    assert_eq!(
        ss_ai::classification(&error),
        ss_ai::ErrorKind::InvalidState
    );
    assert_eq!(provider.writes.get(), 0);
    let state: Value = fs::read(root.join("run.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .expect("persisted run state");
    assert!(state["inventory"][0]["assessment"].is_null());
}

#[test]
fn exit_time_exhaustion_is_persisted_before_returning() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("late-focus-verdict");
    fs::create_dir_all(&root).unwrap();
    let provider = repository.provider(false);
    let focus_session = prepared_focus_areas(&root, &["alpha"]);
    let (snapshot, _prepared, focus_page) =
        prepare_focus_sequence(&root, &provider, &focus_session);
    let area = &focus_page["items"][0];
    let reserved = work(
        &root,
        &provider,
        "advance-focus-areas",
        &snapshot,
        &[
            "--skill-root".to_owned(),
            root.to_str().unwrap().to_owned(),
            "--executable".to_owned(),
            root.join("ss-ai").to_str().unwrap().to_owned(),
        ],
    )
    .unwrap();
    let batch = &reserved["batches"][0];
    let verdict = json!({
        "verdicts": [{
            "focusAreaId": area["focusAreaId"],
            "disposition": "insignificant",
            "rationale": "No strong violation was found.",
            "violations": [],
            "evidence": []
        }]
    });
    let error = invoke_at(
        &root,
        &provider,
        "record-focus-area-batch",
        &[
            "--pull-request-id".to_owned(),
            provider.number.to_string(),
            "--batch-id".to_owned(),
            batch["batchId"].as_str().unwrap().to_owned(),
            "--attempt-id".to_owned(),
            batch["attemptId"].as_str().unwrap().to_owned(),
            "--assignment-digest".to_owned(),
            batch["assignmentDigest"].as_str().unwrap().to_owned(),
            "--verdict-path".to_owned(),
            write_focus_verdict_draft(batch, &verdict),
        ],
        &ExitExhaustionClock::new(),
    )
    .unwrap_err();
    assert_eq!(
        ss_ai::classification(&error),
        ss_ai::ErrorKind::BudgetExceeded
    );
    let results = invoke(&root, &provider, "results", &[]).unwrap();
    assert_eq!(
        results["items"][0]["assessmentBudget"]["diagnostic"],
        "timeLimit"
    );
    assert!(results["items"][0]["assessmentDigest"].is_string());
    assert_eq!(provider.writes.get(), 0);
    work(
        &root,
        &provider,
        "advance-focus-areas",
        &snapshot,
        &[
            "--skill-root".to_owned(),
            root.to_str().unwrap().to_owned(),
            "--executable".to_owned(),
            root.join("ss-ai").to_str().unwrap().to_owned(),
        ],
    )
    .unwrap_err();
}

#[test]
fn clock_regression_is_persisted_before_returning() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("clock-regression");
    let provider = repository.provider(false);
    let (snapshot, _) = prepare(&root, &provider, false);

    let error = invoke_at(
        &root,
        &provider,
        "start-worker",
        &["--pull-request-id".to_owned(), provider.number.to_string()],
        &RegressedClock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai::classification(&error),
        ss_ai::ErrorKind::BudgetExceeded
    );
    let results = invoke(&root, &provider, "results", &[]).unwrap();
    assert_eq!(
        results["items"][0]["assessmentBudget"]["diagnostic"],
        "clockMovedBackwards"
    );
    work(&root, &provider, "assessment", &snapshot, &[]).unwrap_err();
}

/// Incompatible runs cannot bypass version ownership through read-only notice recovery.
#[test]
fn incompatible_notice_recovery_preserves_records_without_provider_access() {
    let repository = RecordedSources::get();
    thread::scope(|scope| {
        for (ado, version, present) in [
            (false, 14, false),
            (false, 14, true),
            (false, 15, false),
            (false, 15, true),
            (false, 16, false),
            (false, 16, true),
            (false, 17, false),
            (false, 17, true),
            (false, 18, false),
            (false, 18, true),
            (false, 19, false),
            (false, 19, true),
            (false, 20, false),
            (false, 20, true),
            (true, 14, false),
            (true, 14, true),
            (true, 15, false),
            (true, 15, true),
            (true, 16, false),
            (true, 16, true),
            (true, 17, false),
            (true, 17, true),
            (true, 18, false),
            (true, 18, true),
            (true, 19, false),
            (true, 19, true),
            (true, 20, false),
            (true, 20, true),
        ] {
            scope.spawn(move || {
            let scope = TempDir::new().unwrap();
            let root = scope.path().join("run");
            let provider = repository.provider(ado);
            let (snapshot, prepared) = prepare(&root, &provider, false);
            assess_as(&root, &provider, &snapshot, &prepared, "significant");
            provider.fault.set("noticeUnknown");
            assert_eq!(
                ss_ai::classification(&notify(&root, &provider, &snapshot).unwrap_err()),
                ss_ai_runtime::ErrorKind::AmbiguousWrite
            );
            assert_eq!(provider.writes.get(), 1);
            let notice_path = host_journal(&scope.path().join("host-store").join("review-notices"));
            let notice_before = fs::read(&notice_path).unwrap();
            let notice: Value = serde_json::from_slice(&notice_before).unwrap();
            assert_eq!(notice["attempts"][0]["state"], "intent");
            let body = notice["attempts"][0]["body"].clone();

            let run_path = root.join("run.json");
            let mut record: Value = serde_json::from_slice(&fs::read(&run_path).unwrap()).unwrap();
            record["schemaVersion"] = json!(version);
            let before = serde_json::to_vec(&record).unwrap();
            fs::write(&run_path, &before).unwrap();
            provider.fault.set("");
            if present {
                let at = "2026-09-28T09:05:00Z";
                if ado {
                    provider.evidence.borrow_mut()["threads"].as_array_mut().unwrap().push(json!({
                        "id": 31, "publishedDate": at, "lastUpdatedDate": at, "status": "closed",
                        "comments": [{"id": 1, "parentCommentId": 0, "commentType": "text",
                            "author": {"id": "10000000-0000-4000-8000-000000000001"},
                            "content": body, "publishedDate": at,
                            "lastContentUpdatedDate": at, "lastUpdatedDate": at}],
                        "isDeleted": false, "properties": {}
                    }));
                } else {
                    provider.evidence.borrow_mut()["comments"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"id": 51, "user": {"id": 42}, "body": body,
                            "created_at": at, "updated_at": at}));
                }
            }
            let calls = provider.service_calls.get();
            let error = notify(&root, &provider, &snapshot).unwrap_err();
            assert_eq!(
                ss_ai::classification(&error),
                ss_ai_runtime::ErrorKind::InvalidState
            );
            assert_eq!(provider.service_calls.get(), calls);
            assert_eq!(
                provider.writes.get(),
                1,
                "Recovery must not issue another write"
            );
            assert_eq!(fs::read(&run_path).unwrap(), before);
            assert_eq!(fs::read(&notice_path).unwrap(), notice_before);
            });
        }
    });
}

#[test]
fn ado_acknowledged_vote_is_the_final_remote_action() {
    let repository = RecordedSources::get();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("ado");
    let provider = repository.provider(true);
    let (snapshot, prepared) = prepare(&root, &provider, false);
    assess(&root, &provider, &snapshot, &prepared);

    // Any read after the vote is rejected, and an audit POST is counted as a
    // second write. Success therefore requires the vote to be the last action.
    provider.fault.set("postReadFailure");
    let result = publish(&root, &provider, &snapshot).unwrap();
    assert_eq!(result["items"][0]["status"], "reapproved");
    assert_eq!(result["items"][0]["publication"]["reviewId"], Value::Null);
    assert_eq!(provider.writes.get(), 1);
    let replay = publish(&root, &provider, &snapshot).unwrap();
    assert_eq!(replay["items"][0]["status"], "reapproved");
    assert_eq!(provider.writes.get(), 1);
}

/// Changes only the observation or response selected by a publication case.
fn configure_publication_case(root: &Path, provider: &Provider, ado: bool, fault: &str) {
    match fault {
        "source" if ado => provider.ado_push(),
        "source" => {
            provider.evidence.borrow_mut()["pullRequest"]["head"]["sha"] = json!("f".repeat(40));
        }
        "policy" => fs::write(root.join("policy.md"), "Changed policy").unwrap(),
        "providerPolicy" if ado => {
            let mut evidence = provider.evidence.borrow_mut();
            let policy = evidence["policies"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|policy| policy["id"] == 99)
                .unwrap();
            policy["settings"]["minimumApproverCount"] = json!(2);
            evidence["evaluations"][0]["configuration"]["settings"]["minimumApproverCount"] =
                json!(2);
        }
        "providerPolicy" => {
            provider.evidence.borrow_mut()["policy"]["requireLastPushApproval"] = json!(true);
        }
        "alreadyValid" if ado => provider.ado_vote(10, 40, "2026-09-28T09:06:00Z"),
        "alreadyValid" => provider.later("APPROVED"),
        "ineligible" if ado => provider.ado_vote(-10, 40, "2026-09-28T09:06:00Z"),
        "ineligible" => provider.later("CHANGES_REQUESTED"),
        "draft" => {
            provider.evidence.borrow_mut()["pullRequest"][if ado { "isDraft" } else { "draft" }] =
                json!(true);
        }
        "permission" => provider.fault.set("permission"),
        "unknown" => provider.fault.set("unknown"),
        "differentResponse" => provider.fault.set("differentResponse"),
        _ => {}
    }
}

/// Confirms a single successful request becomes the next source baseline.
fn assert_successful_publication(
    scope: &Path,
    root: &Path,
    old: &str,
    new: &str,
    provider: &Provider,
    ado: bool,
    result: &Value,
) {
    assert_eq!(
        result["items"][0]["status"], "reapproved",
        "ADO={ado}: {result}"
    );
    assert!(result["items"][0].get("automaticApproval").is_none());
    assert_eq!(provider.writes.get(), 1);
    assert_eq!(
        provider.service_calls.get(),
        provider.calls_at_approval.get()
    );
    if ado {
        assert!(result["items"][0]["publication"]["reviewId"].is_null());
    }
    let record: Value = serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
    assert_eq!(record["schemaVersion"], 26);
    assert!(!scope.join("host-store").join("publications").exists());
    // A later source push binds the next assessment to this ordinary approval.
    if ado {
        provider.ado_push();
    } else {
        let mut evidence = provider.evidence.borrow_mut();
        evidence["pullRequest"]["head"]["sha"] = json!("f".repeat(40));
        evidence["reviews"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["state"] = json!("DISMISSED");
        evidence["timeline"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["state"] = json!("DISMISSED");
        evidence["timeline"].as_array_mut().unwrap().push(json!({
            "__typename": "ReviewDismissedEvent", "id": "later-dismissal",
            "review": {"id": "renewal-review"}, "previousReviewState": "APPROVED",
            "createdAt": "2026-09-28T09:10:00Z",
            "pullRequestCommit": {"commit": {"oid": "f".repeat(40)}}
        }));
    }
    let later_root = scope.join("later");
    let later = discover_inspect(&later_root, provider, true);
    assert_eq!(
        later["items"][0]["status"], "assessmentRequired",
        "ADO={ado}: {later}"
    );
    let record: Value =
        serde_json::from_slice(&fs::read(later_root.join("run.json")).unwrap()).unwrap();
    assert_eq!(
        record["inventory"][0]["inspection"]["decision"]["anchor"]["sourceCommit"],
        new
    );
    assert_eq!(
        record["inventory"][0]["inspection"]["decision"]["anchor"]["sourceCommit"],
        new
    );
    assert_ne!(old, new);
}

/// Exercises one publication boundary case from the formerly serial provider matrix.
fn publication_has_exact_effect_boundary(ado: bool, fault: &str, real_git: bool) {
    let recorded = (!real_git).then(RecordedSources::get);
    let native = real_git.then(|| SOURCE_REPOSITORY_TEMPLATE.materialize());
    let (old, new, provider) = if let Some(repository) = &native {
        (
            SOURCE_REPOSITORY_TEMPLATE.old.clone(),
            SOURCE_REPOSITORY_TEMPLATE.new.clone(),
            if ado {
                Provider::ado(
                    repository.path(),
                    &SOURCE_REPOSITORY_TEMPLATE.old,
                    &SOURCE_REPOSITORY_TEMPLATE.new,
                )
            } else {
                Provider::new(
                    repository.path(),
                    &SOURCE_REPOSITORY_TEMPLATE.old,
                    &SOURCE_REPOSITORY_TEMPLATE.new,
                )
            },
        )
    } else {
        let repository = recorded.unwrap();
        (
            repository.old.clone(),
            repository.new.clone(),
            repository.provider(ado),
        )
    };
    let native_before = native.as_ref().map(|repository| {
        (
            git(repository.path(), &["status", "--porcelain=v1"]),
            git(repository.path(), &["rev-parse", "HEAD"]),
            git(repository.path(), &["show-ref"]),
            fs::read(repository.path().join("notes.txt")).unwrap(),
        )
    });
    eprintln!("Publication case: ADO={ado}; {fault}");
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("run");
    let (snapshot, prepared) = if real_git {
        prepare_uncached(&root, &provider, false)
    } else {
        prepare(&root, &provider, false)
    };
    assert_eq!(prepared["oldCommit"], old);
    assert_eq!(prepared["newCommit"], new);
    assess(&root, &provider, &snapshot, &prepared);
    configure_publication_case(&root, &provider, ado, fault);
    let result = publish(&root, &provider, &snapshot);
    match fault {
        "success" | "differentResponse" => {
            assert_successful_publication(
                scope.path(),
                &root,
                &old,
                &new,
                &provider,
                ado,
                &result.unwrap(),
            );
        }
        "source" | "providerPolicy" => {
            let result = result.unwrap();
            assert_eq!(
                result["items"][0]["status"], "staleDuringExecution",
                "ADO={ado}: {fault}: {result}"
            );
            assert_eq!(provider.writes.get(), 0);
        }
        "alreadyValid" | "ineligible" => {
            let result = result.unwrap();
            assert_eq!(result["items"][0]["status"], fault, "ADO={ado}: {result}");
            assert_eq!(provider.writes.get(), 0);
        }
        "draft" => {
            let result = result.unwrap();
            assert_eq!(result["items"], json!([]), "ADO={ado}: {result}");
            assert_eq!(provider.writes.get(), 0);
        }
        "policy" => {
            assert_eq!(
                ss_ai::classification(&result.unwrap_err()),
                ss_ai_runtime::ErrorKind::InvalidState
            );
            assert_eq!(provider.writes.get(), 0);
        }
        _ => {
            let error = result.unwrap_err();
            assert_eq!(
                ss_ai::classification(&error),
                if fault == "permission" {
                    ss_ai::ErrorKind::PermissionDenied
                } else {
                    ss_ai::ErrorKind::AmbiguousWrite
                },
                "ADO={ado}: {fault}: {error}"
            );
            assert_eq!(provider.writes.get(), 1);
            assert_eq!(
                provider.service_calls.get(),
                provider.calls_at_approval.get(),
                "ADO={ado}: {fault}"
            );
        }
    }
    if let (Some(repository), Some((status, head, refs, content))) = (&native, native_before) {
        assert_eq!(
            git(repository.path(), &["status", "--porcelain=v1"]),
            status
        );
        assert_eq!(git(repository.path(), &["rev-parse", "HEAD"]), head);
        assert_eq!(git(repository.path(), &["show-ref"]), refs);
        assert_eq!(
            fs::read(repository.path().join("notes.txt")).unwrap(),
            content
        );
        assert_eq!(head, new);
    }
}

/// A successful GitHub approval ends at one provider write.
#[test]
fn github_publication_success_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(false, "success", true);
}
/// A moved GitHub source produces no provider write.
#[test]
fn github_source_change_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(false, "source", false);
}
/// A changed GitHub policy prevents publication.
#[test]
fn github_policy_change_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(false, "policy", false);
}
/// A changed GitHub provider policy prevents publication.
#[test]
fn github_provider_policy_change_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(false, "providerPolicy", false);
}
/// An existing GitHub approval prevents another provider write.
#[test]
fn github_existing_approval_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(false, "alreadyValid", false);
}
/// An ineligible GitHub pull request prevents publication.
#[test]
fn github_ineligible_pull_request_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(false, "ineligible", false);
}
/// A draft GitHub pull request produces no provider write.
#[test]
fn github_draft_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(false, "draft", false);
}
/// A GitHub permission failure reports the single attempted write.
#[test]
fn github_permission_failure_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(false, "permission", false);
}
/// An ambiguous GitHub write reports the single attempted effect.
#[test]
fn github_unknown_failure_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(false, "unknown", false);
}
/// A successful Azure DevOps vote ends at one provider write.
#[test]
fn ado_publication_success_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(true, "success", true);
}
/// A moved Azure DevOps source produces no provider write.
#[test]
fn ado_source_change_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(true, "source", false);
}
/// A changed Azure DevOps policy prevents publication.
#[test]
fn ado_policy_change_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(true, "policy", false);
}
/// A changed Azure DevOps provider policy prevents publication.
#[test]
fn ado_provider_policy_change_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(true, "providerPolicy", false);
}
/// An existing Azure DevOps approval prevents another provider write.
#[test]
fn ado_existing_approval_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(true, "alreadyValid", false);
}
/// An ineligible Azure DevOps pull request prevents publication.
#[test]
fn ado_ineligible_pull_request_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(true, "ineligible", false);
}
/// A draft Azure DevOps pull request produces no provider write.
#[test]
fn ado_draft_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(true, "draft", false);
}
/// An Azure DevOps permission failure reports the single attempted vote.
#[test]
fn ado_permission_failure_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(true, "permission", false);
}
/// An ambiguous Azure DevOps vote reports the single attempted effect.
#[test]
fn ado_unknown_failure_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(true, "unknown", false);
}
/// A different Azure DevOps vote response preserves the successful effect boundary.
#[test]
fn ado_different_response_has_exact_effect_boundary() {
    publication_has_exact_effect_boundary(true, "differentResponse", false);
}

/// Runs one notice scenario and preserves the live working tree and HEAD invariants.
fn source_fixture_stays_unchanged(scenario: fn(&Sources)) {
    let repository = Sources::new();
    scenario(&repository);
    assert_eq!(git(repository.path(), &["status", "--porcelain=v1"]), "");
    assert_eq!(
        git(repository.path(), &["rev-parse", "HEAD"]),
        repository.new
    );
    eprintln!("Reapproval work: {:?}", WORK_COUNTS.get());
}

/// Risk judgments and uncertainty never alter the immutable source tree.
#[test]
fn risk_judgments_and_uncertainty_preserve_source_repository() {
    source_fixture_stays_unchanged(risk_judgments_and_uncertainty_prevent_publication);
}
/// Short-circuited notices never alter the immutable source tree.
#[test]
fn short_circuit_notices_preserve_source_repository() {
    source_fixture_stays_unchanged(
        needs_review_notices_short_circuit_and_expire_only_after_external_approval,
    );
}
/// Refusal reset recovery never alters the immutable source tree.
#[test]
fn refusal_resets_preserve_source_repository() {
    source_fixture_stays_unchanged(refusal_resets_only_captured_positive_approvals);
}
/// Pending-refusal recovery never alters the immutable source tree.
#[test]
fn pending_refusal_recovery_preserves_source_repository() {
    source_fixture_stays_unchanged(flagged_reviewer_is_preserved_during_pending_reset_recovery);
}
/// Inactive approval checks never alter the immutable source tree.
#[test]
fn inactive_approvals_preserve_source_repository() {
    source_fixture_stays_unchanged(inactive_approvals_remain_unverified);
}
/// Notice dry runs never alter the immutable source tree.
#[test]
fn notice_dry_runs_preserve_source_repository() {
    source_fixture_stays_unchanged(
        notice_dry_runs_refusals_and_uncertain_effects_do_not_duplicate_writes,
    );
}
/// Terminal save failures never alter the immutable source tree.
#[test]
fn terminal_notice_save_failures_preserve_source_repository() {
    source_fixture_stays_unchanged(notice_terminal_save_failures_preserve_original_recovery);
}
/// Uncertain diagnostics never alter the immutable source tree.
#[test]
fn uncertain_notice_diagnostics_preserve_source_repository() {
    source_fixture_stays_unchanged(uncertain_assessment_diagnostic_survives_notification_retry);
}
/// Notice recovery ownership checks never alter the immutable source tree.
#[test]
fn notice_recovery_ownership_preserves_source_repository() {
    source_fixture_stays_unchanged(notice_recovery_is_bound_to_the_failed_pull_request);
}
/// Azure DevOps notice recovery never alters the immutable source tree.
#[test]
fn ado_notice_recovery_preserves_source_repository() {
    source_fixture_stays_unchanged(
        ado_notice_recovery_does_not_require_current_approval_eligibility,
    );
}
/// Notice readback never alters the immutable source tree.
#[test]
fn notice_readback_preserves_source_repository() {
    source_fixture_stays_unchanged(notice_readback_survives_closure_and_draft_conversion);
}
/// Expired-notice replacement never alters the immutable source tree.
#[test]
fn expired_edited_notices_preserve_source_repository() {
    source_fixture_stays_unchanged(expired_edited_notices_do_not_block_new_notice_readback);
}
/// Force-push inventory preserves every supported path shape and object failure.
#[test]
fn force_push_inventory_preserves_every_path_kind() {
    assert_force_push_inventory();
}
/// Opaque force-push objects reject individual decisions and require review.
#[test]
fn force_push_opaque_objects_require_review() {
    assert_force_push_opaque_objects();
}
/// Missing force-push source objects fail closed without effects.
#[test]
fn force_push_missing_objects_fail_closed() {
    assert_force_push_missing_object();
}
/// The later readable endpoint can complete approval normally.
#[test]
fn force_push_readable_endpoint_reapproves() {
    assert_force_push_readable_endpoint();
}
/// Empty source diffs and corrupt assessments fail without bypassing coverage.
#[test]
fn empty_sources_and_corrupt_assessments_fail_closed() {
    empty_source_diff_and_corrupted_assessments_never_bypass_discussion_or_coverage();
}
/// Recorded Git replay rejects unknown commands and source substitutions.
#[test]
fn recorded_git_rejects_unknown_and_changed_sources() {
    source_fixture_stays_unchanged(recorded_git_rejects_unknown_commands_and_changed_source);
}
/// Pins recorded replies to their real-Git command sequence, with no native fallback.
fn recorded_git_rejects_unknown_commands_and_changed_source(repository: &Sources) {
    for ado in [false, true] {
        let provider = repository.provider(ado);
        let before = WORK_COUNTS.get();
        let replies = provider.git_replies.as_ref().unwrap();
        assert_eq!(
            provider
                .isolated_git(repository.path(), &["status".into()])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(provider.git_position.get(), 0);

        let fetch_index = replies
            .iter()
            .position(|reply| reply.arguments.iter().any(|argument| argument == "fetch"))
            .unwrap();
        for reply in replies.iter().take(fetch_index) {
            provider
                .isolated_git(repository.path(), &reply.arguments)
                .unwrap();
        }
        let mut wrong_source = replies[fetch_index].arguments.clone();
        *wrong_source.last_mut().unwrap() = "f".repeat(40);
        assert_eq!(
            provider
                .isolated_git(repository.path(), &wrong_source)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(provider.git_position.get(), fetch_index);
        assert_eq!(WORK_COUNTS.get().assessment_git, before.assessment_git);
        assert_eq!(provider.writes.get(), 0);

        provider.git_position.set(replies.len());
        assert_eq!(
            provider
                .isolated_git(repository.path(), &replies[0].arguments)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(provider.git_position.get(), replies.len());

        let past_end = replies.len().checked_add(1).unwrap();
        provider.git_position.set(past_end);
        assert_eq!(
            provider
                .isolated_git(repository.path(), &replies[0].arguments)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(provider.git_position.get(), past_end);
    }
}

/// Rejected work consumes its durable budget without changing assessment evidence.
fn assert_only_work_commands_changed(path: &Path, before: &[u8], commands: u64) {
    let before: Value = serde_json::from_slice(before).unwrap();
    let mut after: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        after["inventory"][0]["assessmentBudget"]["workCommands"],
        before["inventory"][0]["assessmentBudget"]["workCommands"]
            .as_u64()
            .unwrap()
            + commands
    );
    after["inventory"][0]["assessmentBudget"]["workCommands"] =
        before["inventory"][0]["assessmentBudget"]["workCommands"].clone();
    assert_eq!(after, before);
}

/// Owns one independently prepared Unicode pagination fixture.
struct NativePagination {
    scope: TempDir,
    _repository: Option<TempDir>,
    provider: Provider,
    snapshot: String,
    prepared: Value,
    id: String,
}

impl NativePagination {
    fn root(&self) -> PathBuf {
        self.scope.path().join("pagination")
    }

    fn read(&self, reference: &str, offset: usize, limit: usize) -> Result<Value, AppError> {
        work(
            &self.root(),
            &self.provider,
            "read",
            &self.snapshot,
            &[
                "--reference".into(),
                reference.into(),
                "--offset".into(),
                offset.to_string(),
                "--limit".into(),
                limit.to_string(),
            ],
        )
    }
}

/// Caches only exact GitHub Git preparation replies for the pagination completion test.
fn recorded_pagination_github_preparation() -> Arc<[GitReply]> {
    Arc::clone(RECORDED_PAGINATION_GITHUB_PREPARATION.get_or_init(|| {
        let pagination = prepare_native_pagination(false);
        let replies: Arc<[GitReply]> = pagination.provider.recorded_git.into_inner().into();
        assert!(!replies.is_empty());
        replies
    }))
}

/// Materializes and prepares one native pagination contract, optionally replaying its Git.
fn prepare_native_pagination(replay_preparation: bool) -> NativePagination {
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("pagination");
    let (repository, mut provider) = if replay_preparation {
        (
            None,
            Provider::new(
                Path::new("."),
                &PAGINATION_REPOSITORY_TEMPLATE.old,
                &PAGINATION_REPOSITORY_TEMPLATE.new,
            ),
        )
    } else {
        let repository = PAGINATION_REPOSITORY_TEMPLATE.materialize();
        let provider = Provider::new(
            repository.path(),
            &PAGINATION_REPOSITORY_TEMPLATE.old,
            &PAGINATION_REPOSITORY_TEMPLATE.new,
        );
        (Some(repository), provider)
    };
    if replay_preparation {
        provider.git_replies = Some(recorded_pagination_github_preparation());
    }
    let (snapshot, prepared) = prepare_uncached(&root, &provider, true);
    assert_recorded_preparation_complete(&provider);
    let id = prepared["changes"][0]["id"].as_str().unwrap().to_owned();
    NativePagination {
        scope,
        _repository: repository,
        provider,
        snapshot,
        prepared,
        id,
    }
}

#[test]
fn rejected_pagination_preserves_snapshot_bound_unicode_evidence() {
    let pagination = prepare_native_pagination(false);
    let root = pagination.root();
    let reference = format!("{}:new", pagination.id);
    // Tiny pages split UTF-8 byte sequences unless offsets count Unicode scalar values.
    let page_limit = 3;
    let overlap = pagination.read(&reference, 1, page_limit).unwrap();
    assert_eq!(overlap["text"], "\u{1f916}te");

    let first = pagination.read(&reference, 0, page_limit).unwrap();
    assert_eq!(
        first["text"],
        PAGINATION_TEXTS
            .1
            .chars()
            .take(page_limit)
            .collect::<String>()
    );
    assert_eq!(first["nextOffset"], page_limit);
    assert_eq!(first["complete"], false);
    assert_eq!(pagination.read(&reference, 0, page_limit).unwrap(), first);
    let overlap = pagination.read(&reference, 1, 1).unwrap();
    assert_eq!(overlap["text"], "\u{1f916}");

    let later = pagination
        .read(&reference, page_limit + 1, page_limit)
        .unwrap();
    assert!(later["text"].is_string());
    for reference in ["policy", "discussion"] {
        read_evidence(
            &root,
            &pagination.provider,
            &pagination.snapshot,
            reference,
            None,
            None,
        );
    }
    work(
        &root,
        &pagination.provider,
        "complete",
        &pagination.snapshot,
        &[],
    )
    .unwrap_err();
    publish(&root, &pagination.provider, &pagination.snapshot).unwrap_err();
    let mut complete = String::new();
    read_evidence(
        &root,
        &pagination.provider,
        &pagination.snapshot,
        &reference,
        Some(NonZeroUsize::new(page_limit).unwrap()),
        Some(&mut complete),
    );
    assert_eq!(complete, PAGINATION_TEXTS.1);
    read_evidence(
        &root,
        &pagination.provider,
        &pagination.snapshot,
        &format!("{}:patch", pagination.id),
        None,
        None,
    );
    work(
        &root,
        &pagination.provider,
        "judge",
        &pagination.snapshot,
        &[
            "--change-id".into(),
            pagination.id.clone(),
            "--disposition".into(),
            "insignificant".into(),
            "--rationale".into(),
            "The fixture contains only an editorial text replacement.".into(),
            "--evidence".into(),
            format!("{}:patch", pagination.id),
            "--evidence".into(),
            reference,
        ],
    )
    .unwrap();
    work(
        &root,
        &pagination.provider,
        "judge",
        &pagination.snapshot,
        &[
            "--change-id".into(),
            "cumulative".into(),
            "--disposition".into(),
            "insignificant".into(),
            "--rationale".into(),
            "The fixture contains only an editorial text replacement.".into(),
            "--evidence".into(),
            "policy".into(),
            "--evidence".into(),
            "discussion".into(),
        ],
    )
    .unwrap();
    assert_eq!(
        work(
            &root,
            &pagination.provider,
            "complete",
            &pagination.snapshot,
            &[],
        )
        .unwrap()["status"],
        "wouldReapprove"
    );
    assert_eq!(pagination.provider.writes.get(), 0);
    assert_eq!(pagination.prepared["changeCount"], 1);
}

#[test]
fn pagination_delivers_full_oversized_unicode_endpoint() {
    // A representative native-Git pagination test remains above; this test
    // exercises response delivery and needs only the exact preparation replay.
    let pagination = prepare_native_pagination(true);
    let root = pagination.root();
    // Oversized requests must still follow the production response cap.
    let mut text = String::new();
    read_evidence(
        &root,
        &pagination.provider,
        &pagination.snapshot,
        &format!("{}:old", pagination.id),
        Some(NonZeroUsize::new(2 * 16_384).unwrap()),
        Some(&mut text),
    );
    assert_eq!(text, PAGINATION_TEXTS.0);
    assert_eq!(pagination.provider.writes.get(), 0);
}

#[test]
fn pagination_completes_full_contiguous_unicode_evidence() {
    let pagination = prepare_native_pagination(true);
    let root = pagination.root();
    let reference = format!("{}:new", pagination.id);
    let references = [
        format!("{}:patch", pagination.id),
        "policy".to_owned(),
        "discussion".to_owned(),
        reference.clone(),
    ];
    let mut state = ReadBatchState::new(&references);
    let recorded = loop {
        let response = work(
            &root,
            &pagination.provider,
            "read-batch",
            &pagination.snapshot,
            &[
                "--batch-path".into(),
                json!({
                    "readToken": pagination.prepared["readToken"],
                    "items": references.iter().zip(&state.offsets).map(|(reference, offset)|
                        json!({"reference": reference, "offset": offset, "limit": 4096})
                    ).collect::<Vec<_>>()
                })
                .to_string(),
            ],
        )
        .unwrap();
        if validate_read_batch_page(
            &response,
            &pagination.snapshot,
            pagination.prepared["readToken"].as_str().unwrap(),
            &mut state,
            4_096,
        ) {
            break response;
        }
    };
    for (reference, (text, total)) in references
        .iter()
        .zip(state.delivered.iter().zip(state.totals))
    {
        assert_eq!(
            u64::try_from(text.chars().count()).unwrap(),
            total.unwrap(),
            "{reference}"
        );
    }
    assert_eq!(state.delivered[3], PAGINATION_TEXTS.1);
    let concluded = work(
        &root,
        &pagination.provider,
        "conclude",
        &pagination.snapshot,
        &[
            "--conclusions-path".into(),
            json!({
                "stateToken": recorded["stateToken"],
                "groups": [{
                    "changes": [pagination.id],
                    "disposition": "insignificant",
                    "rationale": "The fixture contains only an editorial text replacement.",
                    "evidence": [format!("{}:patch", pagination.id), reference]
                }]
            })
            .to_string(),
        ],
    )
    .unwrap();
    work(
        &root,
        &pagination.provider,
        "synthesize",
        &pagination.snapshot,
        &[
            "--synthesis-path".into(),
            json!({
                "stateToken": concluded["stateToken"],
                "disposition": "insignificant",
                "rationale": "The fixture contains only an editorial text replacement.",
                "discussion": "Complete discussion was examined.",
                "unresolvedConcerns": [],
                "evidence": ["policy", "discussion"],
                "selfAuthoredExemptions": []
            })
            .to_string(),
        ],
    )
    .unwrap();
    assert_eq!(
        work(
            &root,
            &pagination.provider,
            "complete",
            &pagination.snapshot,
            &[],
        )
        .unwrap()["status"],
        "wouldReapprove"
    );
    assert_eq!(pagination.provider.writes.get(), 0);
    assert_eq!(pagination.prepared["changeCount"], 1);
}

/// Stale source preflight recovery always reassesses before an effect.
#[test]
fn stale_preflight_recovery_preserves_source_effect_boundaries() {
    stale_preflight_recovery_reassesses_source_before_any_effect();
}
/// Draft conversion during publication removes the work item without an effect.
#[test]
fn github_insignificant_draft_conversion_preserves_publication_effect_boundaries() {
    draft_conversion_during_publication_is_removed(false, "insignificant", 0);
}
#[test]
fn github_significant_draft_conversion_preserves_publication_effect_boundaries() {
    draft_conversion_during_publication_is_removed(false, "significant", 0);
}
#[test]
fn github_insignificant_draft_conversion_after_retries_preserves_effect_boundaries() {
    draft_conversion_during_publication_is_removed(false, "insignificant", 2);
}
#[test]
fn github_significant_draft_conversion_after_retries_preserves_effect_boundaries() {
    draft_conversion_during_publication_is_removed(false, "significant", 2);
}
#[test]
fn github_uncertain_draft_conversion_after_retries_preserves_effect_boundaries() {
    draft_conversion_during_publication_is_removed(false, "uncertain", 2);
}
#[test]
fn ado_insignificant_draft_conversion_preserves_publication_effect_boundaries() {
    draft_conversion_during_publication_is_removed(true, "insignificant", 0);
}
#[test]
fn ado_significant_draft_conversion_preserves_publication_effect_boundaries() {
    draft_conversion_during_publication_is_removed(true, "significant", 0);
}
#[test]
fn ado_insignificant_draft_conversion_after_retries_preserves_effect_boundaries() {
    draft_conversion_during_publication_is_removed(true, "insignificant", 2);
}
#[test]
fn ado_significant_draft_conversion_after_retries_preserves_effect_boundaries() {
    draft_conversion_during_publication_is_removed(true, "significant", 2);
}
#[test]
fn ado_uncertain_draft_conversion_after_retries_preserves_effect_boundaries() {
    draft_conversion_during_publication_is_removed(true, "uncertain", 2);
}
/// Repeated stale notice recovery exhausts its budget without a remote effect.
#[test]
fn github_significant_stale_notice_exhausts_without_remote_effects() {
    stale_notification_recovery_exhausts_without_remote_writes(false, "significant");
}
#[test]
fn github_uncertain_stale_notice_exhausts_without_remote_effects() {
    stale_notification_recovery_exhausts_without_remote_writes(false, "uncertain");
}
#[test]
fn ado_significant_stale_notice_exhausts_without_remote_effects() {
    stale_notification_recovery_exhausts_without_remote_writes(true, "significant");
}
#[test]
fn ado_uncertain_stale_notice_exhausts_without_remote_effects() {
    stale_notification_recovery_exhausts_without_remote_writes(true, "uncertain");
}
/// A repeated observation receives a distinct snapshot identity.
#[test]
fn repeated_observation_preserves_snapshot_boundaries() {
    repeated_observation_has_a_distinct_snapshot();
}
/// Stale inspection recovery remains bounded and preserves authority.
#[test]
fn stale_inspection_recovery_preserves_effect_boundaries() {
    stale_inspection_recovery_is_bounded_and_rechecks_authority();
}
/// Stale refresh retains the uncertain notice's original effect boundary.
#[test]
fn stale_refresh_preserves_unknown_notice_boundaries() {
    stale_refresh_preserves_unknown_notice();
}

/// Inspection persists chronological decline decisions without any service effects.
#[test]
fn ado_decline_history_inspection_retains_evidence_and_respects_later_votes() {
    let repository = RecordedSources::get();
    for (later_vote, status, reason) in [
        (None, "ineligible", Some("pendingHumanReview")),
        (Some(0), "ineligible", Some("approvalWithdrawn")),
        (Some(-10), "ineligible", Some("negativeDecision")),
        (Some(10), "alreadyValid", None),
    ] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("run");
        let provider = repository.provider(true);
        let decline: Value = serde_json::from_str(include_str!(
            "../../ss-ai-review/tests/fixtures/ado-reviewer-decline.json"
        ))
        .unwrap();
        provider.evidence.borrow_mut()["threads"]
            .as_array_mut()
            .unwrap()
            .push(decline["thread"].clone());
        if let Some(vote) = later_vote {
            provider.ado_vote(vote, 4, "2026-01-01T13:00:00Z");
        }
        let inspected = discover_inspect(&root, &provider, false);
        assert_eq!(inspected["items"][0]["status"], status, "{inspected}");
        assert!(inspected["items"][0]["snapshotDigest"].is_string());
        assert_eq!(inspected["items"][0]["error"], Value::Null);
        let stored: Value =
            serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
        let inspection = &stored["inventory"][0]["inspection"];
        assert_eq!(inspection["decision"]["status"], status, "{inspection}");
        if let Some(reason) = reason {
            assert_eq!(inspection["decision"]["reason"], reason);
        } else {
            assert_eq!(inspection["decision"]["approvalEventId"], "4");
        }
        let captured = &inspection["evidence"]["observation"]["threads"];
        let decline = captured
            .as_array()
            .unwrap()
            .iter()
            .find(|thread| thread["id"] == 90)
            .unwrap();
        assert_eq!(
            decline["properties"]["CodeReviewReviewersUpdatedChangedDecline"]["$value"],
            "True"
        );
        assert_eq!(
            decline["properties"]["CodeReviewReviewersUpdatedChangedIdentity"]["$value"],
            "1"
        );
        let results = invoke(&root, &provider, "results", &[]).unwrap();
        assert_eq!(results["items"][0]["status"], status);
        assert_eq!(provider.writes.get(), 0);
    }
}

/// Project-wide updates cannot invalidate capture, approval, or needs-review preflight.
#[test]
fn ado_project_bookkeeping_does_not_stale_capture_publication_or_notice() {
    let repository = RecordedSources::get();
    for disposition in ["insignificant", "significant"] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("run");
        let provider = repository.provider(true);
        provider.fault.set("projectBookkeeping");
        let (snapshot, prepared) = prepare(&root, &provider, false);
        let captured: Value =
            serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
        let inspection = &captured["inventory"][0]["inspection"];
        let project =
            &inspection["evidence"]["observation"]["pullRequest"]["repository"]["project"];
        assert!(project.get("revision").is_none());
        assert!(project.get("lastUpdateTime").is_none());
        assess_as(&root, &provider, &snapshot, &prepared, disposition);
        let result = if disposition == "insignificant" {
            publish(&root, &provider, &snapshot).unwrap()
        } else {
            notify(&root, &provider, &snapshot).unwrap()
        };
        assert_eq!(
            result["items"][0]["status"],
            if disposition == "insignificant" {
                "reapproved"
            } else {
                "needsReview"
            },
            "{result}"
        );
        assert_eq!(provider.writes.get(), 1);
        assert_ne!(
            project["revision"],
            provider.evidence.borrow()["pullRequest"]["repository"]["project"]["revision"]
        );
        let saved: Value =
            serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
        assert_eq!(&saved["inventory"][0]["inspection"], inspection);
    }
}

/// Capture, both publication paths and discussion-only readback share materiality rules.
#[test]
fn cosmetic_evidence_churn_does_not_stale_approval_or_notice_on_either_provider() {
    let repository = RecordedSources::get();
    for ado in [true, false] {
        for disposition in ["insignificant", "significant"] {
            let scope = TempDir::new().unwrap();
            let root = scope.path().join("run");
            let provider = repository.provider(ado);
            provider.fault.set("cosmeticEvidence");
            let (snapshot, prepared) = prepare(&root, &provider, false);
            let saved = fs::read(root.join("run.json")).unwrap();
            let captured: Value = serde_json::from_slice(&saved).unwrap();
            let inspection = &captured["inventory"][0]["inspection"];
            assert!(!inspection["evidence"].to_string().contains("cosmetic-"));
            assess_as(&root, &provider, &snapshot, &prepared, disposition);
            let result = if disposition == "insignificant" {
                publish(&root, &provider, &snapshot).unwrap()
            } else {
                notify(&root, &provider, &snapshot).unwrap()
            };
            assert_eq!(
                result["items"][0]["status"],
                if disposition == "insignificant" {
                    "reapproved"
                } else {
                    "needsReview"
                },
                "ADO={ado}: {result}"
            );
            let updated: Value =
                serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
            assert_eq!(&updated["inventory"][0]["inspection"], inspection);
        }
    }
}

/// Each policy concern and insufficient evidence independently prevents a remote effect.
fn risk_judgments_and_uncertainty_prevent_publication(repository: &Sources) {
    for (disposition, rationale, status) in [
        (
            "significant",
            "Significant design change replaces the approved ownership model.",
            "needsReview",
        ),
        (
            "significant",
            "Likely performance regression adds a scan per item.",
            "needsReview",
        ),
        (
            "significant",
            "Likely correctness regression drops the empty-input case.",
            "needsReview",
        ),
        (
            "uncertain",
            "Missing contract context prevents assessing correctness.",
            "failed",
        ),
    ] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("risk");
        let provider = repository.provider(false);
        let (snapshot, prepared) = prepare(&root, &provider, false);
        let id = prepared["changes"][0]["id"].as_str().unwrap();
        for reference in ["policy".into(), "discussion".into(), format!("{id}:patch")] {
            read_evidence(&root, &provider, &snapshot, &reference, None, None);
        }
        work(
            &root,
            &provider,
            "judge",
            &snapshot,
            &[
                "--change-id".into(),
                id.into(),
                "--disposition".into(),
                disposition.into(),
                "--rationale".into(),
                rationale.into(),
                "--evidence".into(),
                format!("{id}:patch"),
            ],
        )
        .unwrap();
        // A favorable aggregate must not hide either a significant or uncertain member.
        work(
            &root,
            &provider,
            "judge",
            &snapshot,
            &[
                "--change-id".into(),
                "cumulative".into(),
                "--disposition".into(),
                "insignificant".into(),
                "--rationale".into(),
                "Claimed acceptable aggregate.".into(),
                "--evidence".into(),
                "policy".into(),
                "--evidence".into(),
                "discussion".into(),
            ],
        )
        .unwrap();
        let completed = work(&root, &provider, "complete", &snapshot, &[]).unwrap();
        assert_eq!(completed["status"], status);
        if status == "failed" {
            assert_eq!(completed["error"]["kind"], "service");
            let saved: Value =
                serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
            assert_eq!(saved["state"], "partial");
            assert!(!saved["inventory"][0]["executionError"].is_null());
        }
        publish(&root, &provider, &snapshot).unwrap_err();
        assert_eq!(provider.writes.get(), 0);
    }
}

/// Unexamined readable content cannot freeze a semantic refusal or authorize a notice.
#[test]
fn incomplete_bundle_does_not_authorize_approval_or_needs_review_publication() {
    let sources = RecordedSources::get();
    for ado in [false, true] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("run");
        let provider = sources.provider(ado);
        let (snapshot, prepared) = prepare(&root, &provider, false);
        assert_eq!(
            prepared["progress"]["deliveredRequiredDocumentCount"],
            prepared["progress"]["requiredDocumentCount"]
        );
        let evidence_path = root.join(format!("run.json.evidence.{snapshot}.json"));
        let evidence = fs::read(&evidence_path).unwrap();
        fs::remove_file(&evidence_path).unwrap();
        let id = prepared["changes"][0]["id"].as_str().unwrap();
        work(
            &root,
            &provider,
            "judge",
            &snapshot,
            &[
                "--change-id".into(),
                id.into(),
                "--disposition".into(),
                "uncertain".into(),
                "--rationale".into(),
                "Evidence became unavailable.".into(),
                "--evidence".into(),
                format!("{id}:patch"),
            ],
        )
        .unwrap_err();
        notify(&root, &provider, &snapshot).unwrap_err();
        publish(&root, &provider, &snapshot).unwrap_err();
        assert_eq!(provider.writes.get(), 0);
        fs::write(evidence_path, evidence).unwrap();
        // Actual uncertainty after examination still has its ordinary fail-closed notice path.
        assess_as(&root, &provider, &snapshot, &prepared, "uncertain");
        let result = notify(&root, &provider, &snapshot).unwrap();
        assert_eq!(result["items"][0]["status"], "failed");
        assert!(result["items"][0]["reviewNotice"]["commentId"].is_string());
        let host_store = root.parent().unwrap().join("host-store");
        assert!(
            host_store
                .canonicalize()
                .unwrap()
                .starts_with(scope.path().canonicalize().unwrap())
        );
        assert_eq!(provider.writes.get(), 1);
        publish(&root, &provider, &snapshot).unwrap_err();
        assert_eq!(provider.writes.get(), 1);
    }
}

/// Owns one native patch/captured-context fixture and its persisted preparation.
struct NativeSourceContext {
    _scope: TempDir,
    root: PathBuf,
    repository: TempDir,
    provider: Provider,
    snapshot: String,
    prepared: Value,
}

impl NativeSourceContext {
    fn root(&self) -> &Path {
        &self.root
    }
}

/// Materializes the merge-derived source fixture without sharing mutable Git state.
fn prepare_native_source_context() -> NativeSourceContext {
    let repository = SOURCE_CONTEXT_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let provider = Provider::new(
        repository.path(),
        &SOURCE_CONTEXT_REPOSITORY_TEMPLATE.old,
        &SOURCE_CONTEXT_REPOSITORY_TEMPLATE.new,
    );
    let root = scope.path().join("context");
    let (snapshot, prepared) = prepare_uncached(&root, &provider, true);
    NativeSourceContext {
        _scope: scope,
        root,
        repository,
        provider,
        snapshot,
        prepared,
    }
}

/// Sparse edits save mandatory input without losing merge-derived endpoint paths.
#[test]
fn source_patch_volume_preserves_endpoint_scope() {
    let context = prepare_native_source_context();
    let (sparse, dense, _, changed, _, _, _) = source_context_texts();
    assert_eq!(
        context.prepared["oldCommit"],
        SOURCE_CONTEXT_REPOSITORY_TEMPLATE.old
    );
    assert_eq!(
        context.prepared["newCommit"],
        SOURCE_CONTEXT_REPOSITORY_TEMPLATE.new
    );
    assert!(
        context.prepared["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["new"]["path"] == "main-only.txt")
    );
    let mut measurements = Vec::new();
    for change in context.prepared["changes"].as_array().unwrap() {
        let id = change["id"].as_str().unwrap();
        let mut document = String::new();
        let (bytes, responses) = measured_read(
            context.root(),
            &context.provider,
            &context.snapshot,
            &format!("{id}:patch"),
            &mut document,
        );
        let parsed: Value = serde_json::from_str(&document).unwrap();
        assert_eq!(parsed["changeId"], id);
        assert_eq!(parsed["snapshotDigest"], context.snapshot);
        let path = change["new"]["path"]
            .as_str()
            .or_else(|| change["old"]["path"].as_str())
            .unwrap();
        if path == "sparse.txt" {
            assert_eq!(parsed["hunks"].as_array().unwrap().len(), 2);
            assert_eq!(parsed["hunks"][0]["oldCount"], 7);
            assert_eq!(parsed["hunks"][1]["oldCount"], 7);
            assert!(
                document.chars().count() * 10 < sparse.chars().count() + changed.chars().count()
            );
        }
        measurements.push(
            json!({"path": path, "mandatoryCharacters": document.chars().count(),
            "hunkCharacters": parsed["patch"].as_str().unwrap().chars().count(),
            "serializedDeliveredBytes": bytes, "responses": responses}),
        );
    }
    let refreshed = work(
        context.root(),
        &context.provider,
        "assessment",
        &context.snapshot,
        &[],
    )
    .unwrap();
    assert!(refreshed["nextOffset"].is_null());
    for original in context.prepared["changes"].as_array().unwrap() {
        let change = refreshed["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|change| change["id"] == original["id"])
            .unwrap();
        assert_eq!(change["requiredPatch"]["complete"], true);
        for side in ["old", "new"] {
            if change[side]["content"]["kind"] == "text" {
                assert_eq!(
                    change[side]["content"]["progress"]["readOffset"],
                    change[side]["content"]["progress"]["totalCharacters"]
                );
            }
        }
    }
    assert_eq!(context.provider.writes.get(), 0);
    eprintln!(
        "Source volume: {}",
        json!({"changes": measurements,
        "sparseFullSideCharacters": sparse.chars().count() + changed.chars().count(),
        "denseFullSideCharacters": dense.chars().count() * 2})
    );
}

/// Captures one range after mutating the checkout and retains the request for replay.
fn request_captured_source_context(context: &NativeSourceContext) -> (Value, Vec<String>) {
    let sparse_id = context.prepared["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| {
            change["new"]["path"] == "sparse.txt" || change["old"]["path"] == "sparse.txt"
        })
        .unwrap()["id"]
        .as_str()
        .unwrap();
    // Neither another checkout write nor another provider read participates in captured context.
    fs::write(
        context.repository.path().join("sparse.txt"),
        "unrelated checkout content",
    )
    .unwrap();
    let context_args = [
        "--change-id".into(),
        sparse_id.to_owned(),
        "--side".into(),
        "old".into(),
        "--start-line".into(),
        "100".into(),
        "--line-count".into(),
        "200".into(),
        "--limit".into(),
        "3".into(),
    ];
    let first = work(
        context.root(),
        &context.provider,
        "source-context",
        &context.snapshot,
        &context_args,
    )
    .unwrap();
    (first, context_args.to_vec())
}

/// Replaying the range is exact despite an unrelated checkout mutation.
#[test]
fn captured_source_context_replays_snapshot_bound_page() {
    let context = prepare_native_source_context();
    let (first, context_args) = request_captured_source_context(&context);
    assert_eq!(
        work(
            context.root(),
            &context.provider,
            "source-context",
            &context.snapshot,
            &context_args
        )
        .unwrap(),
        first
    );
    assert_eq!(context.provider.writes.get(), 0);
    eprintln!(
        "Captured replay: {}",
        json!({"replayedCharacters": first["text"].as_str().unwrap().chars().count() * 2,
        "replayedBytes": (serde_json::to_vec_pretty(&first).unwrap().len() + 1) * 2})
    );
}

/// A captured range resumes to its full original content after the checkout changes.
#[test]
fn captured_source_context_completes_after_checkout_mutation() {
    let context = prepare_native_source_context();
    let (sparse, _, _, _, _, _, _) = source_context_texts();
    let (first, context_args) = request_captured_source_context(&context);
    assert_eq!(
        work(
            context.root(),
            &context.provider,
            "source-context",
            &context.snapshot,
            &context_args
        )
        .unwrap(),
        first
    );
    let reference = first["reference"].as_str().unwrap();
    let resumed = prepare_inventory(context.root(), &context.provider, &context.snapshot);
    assert!(resumed["nextContextReference"].is_null());
    assert_eq!(resumed["requestedContextCount"], 1);
    let mut captured = String::new();
    let (context_bytes, context_responses) = measured_read(
        context.root(),
        &context.provider,
        &context.snapshot,
        reference,
        &mut captured,
    );
    assert_eq!(
        captured,
        sparse
            .split_inclusive('\n')
            .skip(99)
            .take(200)
            .collect::<String>()
    );
    assert_eq!(context.provider.writes.get(), 0);
    eprintln!(
        "Captured context: {}",
        json!({"requestedContextCharacters": captured.chars().count(),
        "contextSerializedBytes": context_bytes, "contextResponses": context_responses})
    );
}

/// Measures every actual native response, including JSON escaping rather than just the first page.
fn measured_read(
    root: &Path,
    provider: &Provider,
    snapshot: &str,
    reference: &str,
    text: &mut String,
) -> (usize, usize) {
    let mut offset = 0;
    let mut bytes = 0;
    let mut responses = 0;
    loop {
        let page = work(
            root,
            provider,
            "read",
            snapshot,
            &[
                "--reference".into(),
                reference.into(),
                "--offset".into(),
                offset.to_string(),
            ],
        )
        .unwrap();
        let size = serde_json::to_vec_pretty(&page).unwrap().len() + 1;
        assert!(size <= 16_384);
        bytes += size;
        responses += 1;
        let delivered = page["text"].as_str().unwrap();
        text.push_str(delivered);
        if page["complete"] == true {
            assert_eq!(
                text.chars().count(),
                usize::try_from(page["totalCharacters"].as_u64().unwrap()).unwrap()
            );
            break;
        }
        let next = usize::try_from(page["nextOffset"].as_u64().unwrap()).unwrap();
        assert!(next > offset);
        assert_eq!(next, offset + delivered.chars().count());
        assert!(next < usize::try_from(page["totalCharacters"].as_u64().unwrap()).unwrap());
        offset = next;
    }
    (bytes, responses)
}

/// A failed acquisition after favorable work remains a persisted execution failure.
fn failed_context_after_favorable_judgments_cannot_authorize_effects(ado: bool) {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("context");
    let provider = if ado {
        Provider::ado(
            repository.path(),
            &SOURCE_REPOSITORY_TEMPLATE.old,
            &SOURCE_REPOSITORY_TEMPLATE.new,
        )
    } else {
        Provider::new(
            repository.path(),
            &SOURCE_REPOSITORY_TEMPLATE.old,
            &SOURCE_REPOSITORY_TEMPLATE.new,
        )
    };
    let (snapshot, prepared) = prepare(&root, &provider, false);
    let id = prepared["changes"][0]["id"].as_str().unwrap();
    let references = [
        "policy".to_owned(),
        "discussion".to_owned(),
        format!("{id}:patch"),
    ];
    read_evidence_batch(
        &root,
        &provider,
        &snapshot,
        prepared["readToken"].as_str().unwrap(),
        &references,
    );
    work(
        &root,
        &provider,
        "judge",
        &snapshot,
        &[
            "--change-id".into(),
            id.into(),
            "--disposition".into(),
            "insignificant".into(),
            "--rationale".into(),
            "The examined evidence is editorial.".into(),
            "--evidence".into(),
            format!("{id}:patch"),
            "--evidence".into(),
            "policy".into(),
        ],
    )
    .unwrap();
    work(
        &root,
        &provider,
        "source-context",
        &snapshot,
        &[
            "--change-id".into(),
            id.into(),
            "--side".into(),
            "new".into(),
            "--start-line".into(),
            "999".into(),
            "--line-count".into(),
            "1".into(),
        ],
    )
    .unwrap_err();
    work(&root, &provider, "complete", &snapshot, &[]).unwrap_err();
    notify(&root, &provider, &snapshot).unwrap_err();
    publish(&root, &provider, &snapshot).unwrap_err();
    let result = invoke(&root, &provider, "results", &[]).unwrap();
    assert!(!result["items"][0]["error"].is_null());
    assert!(result["items"][0]["assessmentDigest"].is_null());
    assert_eq!(provider.writes.get(), 0);
}

#[test]
fn github_failed_context_after_favorable_judgments_cannot_authorize_effects() {
    failed_context_after_favorable_judgments_cannot_authorize_effects(false);
}

#[test]
fn ado_failed_context_after_favorable_judgments_cannot_authorize_effects() {
    failed_context_after_favorable_judgments_cannot_authorize_effects(true);
}

/// Requests are required work on both providers; acquisition failure is never notice authority.
fn source_context_bundle_and_failed_acquisition_preserve_authority(ado: bool, invalid: bool) {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("context");
    let provider = if ado {
        Provider::ado(
            repository.path(),
            &SOURCE_REPOSITORY_TEMPLATE.old,
            &SOURCE_REPOSITORY_TEMPLATE.new,
        )
    } else {
        Provider::new(
            repository.path(),
            &SOURCE_REPOSITORY_TEMPLATE.old,
            &SOURCE_REPOSITORY_TEMPLATE.new,
        )
    };
    let (snapshot, prepared) = prepare(&root, &provider, false);
    let id = prepared["changes"][0]["id"].as_str().unwrap();
    let references = [
        "policy".to_owned(),
        "discussion".to_owned(),
        format!("{id}:patch"),
    ];
    read_evidence_batch(
        &root,
        &provider,
        &snapshot,
        prepared["readToken"].as_str().unwrap(),
        &references,
    );
    let request = work(
        &root,
        &provider,
        "source-context",
        &snapshot,
        &[
            "--change-id".into(),
            id.into(),
            "--side".into(),
            "new".into(),
            "--start-line".into(),
            if invalid { "2" } else { "1" }.into(),
            "--line-count".into(),
            "1".into(),
            "--limit".into(),
            "1".into(),
        ],
    );
    if invalid {
        request.unwrap_err();
        let result = invoke(&root, &provider, "results", &[]).unwrap();
        assert!(!result["items"][0]["error"].is_null());
        notify(&root, &provider, &snapshot).unwrap_err();
        publish(&root, &provider, &snapshot).unwrap_err();
        assert_eq!(provider.writes.get(), 0);
    } else {
        let page = request.unwrap();
        assert_eq!(page["complete"], false);
        assert_eq!(page["context"]["request"]["changeId"], id);
        assert!(page["text"].as_str().is_some());
        let reference = page["reference"].as_str().unwrap();
        read_evidence(&root, &provider, &snapshot, reference, None, None);
        let progress = work(&root, &provider, "assessment", &snapshot, &[]).unwrap();
        assert_eq!(progress["nextContextReference"], Value::Null);
    }
}

#[test]
fn github_valid_source_context_bundle_preserves_authority() {
    source_context_bundle_and_failed_acquisition_preserve_authority(false, false);
}

#[test]
fn github_invalid_source_context_bundle_preserves_authority() {
    source_context_bundle_and_failed_acquisition_preserve_authority(false, true);
}

#[test]
fn ado_valid_source_context_bundle_preserves_authority() {
    source_context_bundle_and_failed_acquisition_preserve_authority(true, false);
}

#[test]
fn ado_invalid_source_context_bundle_preserves_authority() {
    source_context_bundle_and_failed_acquisition_preserve_authority(true, true);
}

/// A later required range makes earlier conclusions incomplete across journal reloads.
fn newly_requested_context_requires_new_judgments(ado: bool) {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("context");
    let provider = if ado {
        Provider::ado(
            repository.path(),
            &SOURCE_REPOSITORY_TEMPLATE.old,
            &SOURCE_REPOSITORY_TEMPLATE.new,
        )
    } else {
        Provider::new(
            repository.path(),
            &SOURCE_REPOSITORY_TEMPLATE.old,
            &SOURCE_REPOSITORY_TEMPLATE.new,
        )
    };
    let (snapshot, prepared) = prepare(&root, &provider, true);
    let id = prepared["changes"][0]["id"].as_str().unwrap();
    let references = [
        "policy".to_owned(),
        "discussion".to_owned(),
        format!("{id}:patch"),
    ];
    read_evidence_batch(
        &root,
        &provider,
        &snapshot,
        prepared["readToken"].as_str().unwrap(),
        &references,
    );
    let judgment = |id: &str, evidence: String| {
        vec![
            "--change-id".into(),
            id.into(),
            "--disposition".into(),
            "insignificant".into(),
            "--rationale".into(),
            "The examined evidence is editorial.".into(),
            "--evidence".into(),
            evidence,
            "--evidence".into(),
            "policy".into(),
        ]
    };
    let change_judgment = judgment(id, format!("{id}:patch"));
    work(&root, &provider, "judge", &snapshot, &change_judgment).unwrap();
    let context = work(
        &root,
        &provider,
        "source-context",
        &snapshot,
        &[
            "--change-id".into(),
            id.into(),
            "--side".into(),
            "new".into(),
            "--start-line".into(),
            "1".into(),
            "--line-count".into(),
            "1".into(),
        ],
    )
    .unwrap();
    let reference = context["reference"].as_str().unwrap();
    read_evidence(&root, &provider, &snapshot, reference, None, None);
    let resumed = prepare_inventory(&root, &provider, &snapshot);
    assert!(resumed["changes"][0]["decision"].is_null());
    assert!(resumed["cumulative"].is_null());
    work(&root, &provider, "complete", &snapshot, &[]).unwrap_err();
    work(&root, &provider, "judge", &snapshot, &change_judgment).unwrap();
    work(&root, &provider, "complete", &snapshot, &[]).unwrap_err();
    let cumulative = judgment("cumulative", "discussion".into());
    work(&root, &provider, "judge", &snapshot, &cumulative).unwrap();
    assert_eq!(
        work(&root, &provider, "complete", &snapshot, &[]).unwrap()["status"],
        "wouldReapprove"
    );
    assert_eq!(provider.writes.get(), 0);
}

#[test]
fn github_newly_requested_context_requires_new_judgments() {
    newly_requested_context_requires_new_judgments(false);
}

#[test]
fn ado_newly_requested_context_requires_new_judgments() {
    newly_requested_context_requires_new_judgments(true);
}

/// Contending commands advance only when the test releases the previous transaction.
struct ContextClock {
    worker: usize,
    events: mpsc::Sender<(usize, bool)>,
    permit: mpsc::Receiver<()>,
}

impl Clock for ContextClock {
    fn now(&self) -> Timestamp {
        FixedClock.now()
    }
    fn wait(&self, _: Duration) -> Result<(), AppError> {
        self.events.send((self.worker, true)).unwrap();
        self.permit.recv().unwrap();
        Ok(())
    }
}

#[test]
#[cfg_attr(
    mutants,
    ignore = "Mutated synchronization may remove the real thread's continuation signal"
)]
fn overlapping_context_requests_retain_both_ranges_and_read_progress() {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("context");
    let host_store = scope.path().join("host-store");
    let provider = Provider::new(
        repository.path(),
        &SOURCE_REPOSITORY_TEMPLATE.old,
        &SOURCE_REPOSITORY_TEMPLATE.new,
    );
    let (snapshot, prepared) = prepare(&root, &provider, true);
    let id = prepared["changes"][0]["id"].as_str().unwrap();
    let run_path = root.join("run.json");
    // Acquiring this guard before opening the transaction prevents another Unix test from
    // launching a forked subprocess while either worker owns a descriptor for this journal.
    let _process_launch_guard = process_launch_write();
    let owner = FileTransaction::open(&run_path, &FixedClock).unwrap();
    let (events, receiver) = mpsc::channel();
    thread::scope(|threads| {
        let mut workers = Vec::new();
        let mut permits = Vec::new();
        for (worker, side) in ["old", "new"].into_iter().enumerate() {
            let (release, permit) = mpsc::channel();
            permits.push(release);
            let clock = ContextClock {
                worker,
                events: events.clone(),
                permit,
            };
            let arguments = vec![
                OsString::from("ss-ai"),
                "autoreapprove".into(),
                "source-context".into(),
                "--state-path".into(),
                run_path.as_os_str().to_owned(),
                "--pull-request-id".into(),
                provider.number.to_string().into(),
                "--change-id".into(),
                id.into(),
                "--side".into(),
                side.into(),
                "--start-line".into(),
                "1".into(),
                "--line-count".into(),
                "1".into(),
                "--limit".into(),
                "1".into(),
            ];
            let repository = repository.path().to_owned();
            let old = SOURCE_REPOSITORY_TEMPLATE.old.clone();
            let new = SOURCE_REPOSITORY_TEMPLATE.new.clone();
            let host_store = host_store.clone();
            workers.push(threads.spawn(move || {
                let provider = Provider::new(&repository, &old, &new);
                let result = run_in(&arguments, &provider, &provider, &clock, &host_store);
                clock.events.send((worker, false)).unwrap();
                result
            }));
        }
        let first = receiver.recv().unwrap();
        let second = receiver.recv().unwrap();
        // Both workers have reached their contention wait. Releasing the owner first makes
        // their transaction attempts eligible to continue; permits then let each proceed.
        drop(owner);
        for (worker, handle) in workers.into_iter().enumerate() {
            let contended = [first, second].contains(&(worker, true));
            if contended {
                permits[worker].send(()).unwrap();
            }
            let page = handle.join().unwrap().unwrap();
            let page: Value = serde_json::from_str(&page).unwrap();
            assert_eq!(page["complete"], false);
            assert!(contended);
        }
    });
    // The scope joined both workers before control reaches here, so no transaction handle can
    // remain alive when the exclusive guard permits another test to launch a subprocess.
    #[cfg(unix)]
    drop(_process_launch_guard);
    #[cfg(not(unix))]
    let _ = _process_launch_guard;
    let record: Value = serde_json::from_slice(&fs::read(&run_path).unwrap()).unwrap();
    let contexts = record["inventory"][0]["assessment"]["state"]["contexts"]
        .as_object()
        .unwrap();
    assert_eq!(contexts.len(), 2);
    for context in contexts.values() {
        assert_eq!(context["contentDigest"].as_str().unwrap().len(), 64);
    }
    assert_eq!(
        work(&root, &provider, "assessment", &snapshot, &[]).unwrap()["requestedContextCount"],
        2
    );
    assert!(root.join("run.json.lock").is_file());
}

/// Native reads deliver the semantic projection while retained authority stays unchanged.
#[test]
fn compact_discussion_is_snapshot_bound_and_keeps_objections_on_both_providers() {
    for ado in [false, true] {
        let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("discussion");
        let provider = Provider::ordinary(repository.path(), ado);
        {
            let mut evidence = provider.evidence.borrow_mut();
            if ado {
                evidence["pullRequest"]["description"] = json!("Description-only requirement.");
                evidence["threads"].as_array_mut().unwrap().push(json!({
                    "id": 50, "status": "active", "publishedDate": "2026-01-02T00:00:00Z",
                    "comments": [{"id": 1, "commentType": "text", "content": "Human objection.",
                        "author": {"id": "other-reviewer"}, "publishedDate": "2026-01-02T00:00:00Z"}]
                }));
                evidence["threads"].as_array_mut().unwrap().extend([
                    json!({"id": "deleted-thread", "isDeleted": true,
                        "comments": [{"commentType": "system"}]}),
                    json!({"id": "deleted-comment", "status": "pending",
                        "comments": [{"isDeleted": true, "commentType": "text"}]}),
                ]);
            } else {
                evidence["pullRequest"]["body"] = json!("Description-only requirement.");
                evidence["reviews"][0]["body"] = json!("Review-only objection.");
                evidence["reviewComments"] = json!((10..12).map(|id| json!({
                    "id": id, "body": "Human objection.", "user": {"id": 99, "type": "User"},
                    "diff_hunk": "@@ -1 +1 @@\n-old\n+historical", "path": format!("file-{id}.rs"),
                    "created_at": "2026-01-02T00:00:00Z", "updated_at": "2026-01-02T00:00:00Z"
                })).collect::<Vec<_>>());
            }
        }
        let (snapshot, prepared) = prepare(&root, &provider, true);
        assert!(prepared["discussionDigest"].is_string());
        let before: Value =
            serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
        let mut discussion = String::new();
        read_evidence(
            &root,
            &provider,
            &snapshot,
            "discussion",
            None,
            Some(&mut discussion),
        );
        let document: Value = serde_json::from_str(&discussion).unwrap();
        assert_eq!(document["schemaVersion"], 3);
        assert!(discussion.contains("Description-only requirement."));
        assert!(discussion.contains("Human objection."));
        if ado {
            assert!(document.get("reviewers").is_none());
            assert!(document.get("iterations").is_none());
            assert_eq!(
                document["iterationCommits"]["1"]["sourceCommit"],
                SOURCE_REPOSITORY_TEMPLATE.old
            );
            assert_eq!(
                document["iterationCommits"]["2"]["sourceCommit"],
                SOURCE_REPOSITORY_TEMPLATE.new
            );
            for id in ["deleted-thread", "deleted-comment"] {
                let thread = document["threads"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|thread| thread["id"] == id)
                    .unwrap();
                assert!(thread["comments"][0].get("id").is_none());
            }
        } else {
            assert!(discussion.contains("Review-only objection."));
            assert_eq!(document["hunks"].as_object().unwrap().len(), 1);
            assert_eq!(document["reviewComments"].as_array().unwrap().len(), 2);
            assert_eq!(document["reviews"][1]["isAuthoredBySelf"], true);
            assert_eq!(document["reviewComments"][0]["isAuthoredBySelf"], false);
            assert!(document.get("timeline").is_none());
        }
        assert!(document.get("policies").is_none());
        let path = root.join("run.json");
        let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            saved["inventory"][0]["inspection"],
            before["inventory"][0]["inspection"]
        );
        assert_eq!(
            saved["inventory"][0]["assessment"]["state"]["discussionDigest"],
            prepared["discussionDigest"]
        );
        saved["inventory"][0]["assessment"]["state"]["discussionDigest"] = json!("0".repeat(64));
        let corrupt = serde_json::to_vec(&saved).unwrap();
        fs::write(&path, &corrupt).unwrap();
        work(&root, &provider, "assessment", &snapshot, &[]).unwrap_err();
        assert_eq!(fs::read(&path).unwrap(), corrupt);
        assert_eq!(provider.writes.get(), 0);
    }
}

fn host_journal(directory: &Path) -> PathBuf {
    fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .unwrap()
}

/// Keeps one force-push preparation and source snapshot private to its test.
struct NativeForcePush {
    scope: TempDir,
    repository: TempDir,
    provider: Provider,
    snapshot: String,
    prepared: Value,
    original_status: String,
    original_head: String,
}

impl NativeForcePush {
    fn root(&self) -> PathBuf {
        self.scope.path().join("force")
    }

    fn assert_source_unchanged(&self) {
        assert_eq!(
            git(self.repository.path(), &["status", "--porcelain=v1"]),
            self.original_status
        );
        assert_eq!(
            git(self.repository.path(), &["rev-parse", "HEAD"]),
            self.original_head
        );
    }
}

/// Materializes either the opaque or later-readable native endpoint.
fn prepare_native_force_push(readable: bool) -> NativeForcePush {
    let fixture = &*FORCE_REPOSITORY_TEMPLATE;
    let repository = fixture.materialize();
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("force");
    let new = if readable {
        &fixture.readable
    } else {
        &fixture.repository.new
    };
    let provider = Provider::new(repository.path(), &fixture.repository.old, new);
    let original_status = git(repository.path(), &["status", "--porcelain=v1"]);
    let original_head = git(repository.path(), &["rev-parse", "HEAD"]);
    let (snapshot, prepared) = prepare_uncached(&root, &provider, !readable);
    NativeForcePush {
        scope,
        repository,
        provider,
        snapshot,
        prepared,
        original_status,
        original_head,
    }
}

fn force_push_changes(force: &NativeForcePush) -> Vec<Value> {
    assessment_changes(&force.root(), &force.snapshot)
}

fn assert_force_push_inventory() {
    let force = prepare_native_force_push(false);
    let root = force.root();
    assert_eq!(force.prepared["changeCount"], 9);
    assert_eq!(
        fs::metadata(force.repository.path().join("large"))
            .unwrap()
            .len(),
        1024 * 1024 + 1
    );
    let page = work(
        &root,
        &force.provider,
        "assessment",
        &force.snapshot,
        &["--after".into(), "4".into(), "--limit".into(), "2".into()],
    )
    .unwrap();
    assert_eq!(page["nextOffset"], 6);
    assert_eq!(page["changes"][0], force.prepared["changes"][4]);
    assert_eq!(page["changes"].as_array().unwrap().len(), 2);
    let changes = force_push_changes(&force);
    for (path, kind, content) in [
        ("removed.txt", "D", "text"),
        ("renamed.txt", "R", "text"),
        ("mode.txt", "M", "text"),
        ("link", "T", "text"),
        ("binary", "M", "binary"),
        ("large", "M", "tooLarge"),
        ("added.txt", "A", "text"),
        ("submodule", "A", "submodule"),
        ("mixed.txt", "M", "text"),
    ] {
        let change = changes
            .iter()
            .find(|change| change["new"]["path"] == path || change["old"]["path"] == path)
            .unwrap();
        assert_eq!(change["kind"], kind);
        let side = if change["new"].is_null() {
            "old"
        } else {
            "new"
        };
        assert_eq!(change[side]["content"]["kind"], content);
    }
    force.assert_source_unchanged();
}

fn assert_force_push_opaque_objects() {
    let force = prepare_native_force_push(false);
    let root = force.root();
    let changes = force_push_changes(&force);
    let mut references = vec!["policy".to_owned(), "discussion".to_owned()];
    references.extend(
        changes
            .iter()
            .map(|change| format!("{}:patch", change["id"].as_str().unwrap())),
    );
    let recorded = read_evidence_batch(
        &root,
        &force.provider,
        &force.snapshot,
        force.prepared["readToken"].as_str().unwrap(),
        &references,
    );
    let mut groups = Vec::new();
    for change in &changes {
        let side = if change["new"].is_null() {
            "old"
        } else {
            "new"
        };
        let content = change[side]["content"]["kind"].as_str().unwrap();
        let id = change["id"].as_str().unwrap();
        if matches!(content, "binary" | "tooLarge" | "submodule") {
            work(
                &root,
                &force.provider,
                "judge",
                &force.snapshot,
                &[
                    "--change-id".into(),
                    id.into(),
                    "--disposition".into(),
                    "insignificant".into(),
                    "--rationale".into(),
                    "Not permitted.".into(),
                    "--evidence".into(),
                    format!("{id}:patch"),
                ],
            )
            .unwrap_err();
        }
        groups.push(json!({
            "changes": [id],
            "disposition": "significant",
            "rationale": "Unsupported content or structural change requires review.",
            "evidence": [format!("{id}:patch")]
        }));
    }
    let concluded = work(
        &root,
        &force.provider,
        "conclude",
        &force.snapshot,
        &[
            "--conclusions-path".into(),
            json!({"stateToken": recorded["stateToken"], "groups": groups}).to_string(),
        ],
    )
    .unwrap();
    // A cumulative insignificant judgment cannot erase significant member decisions.
    work(
        &root,
        &force.provider,
        "synthesize",
        &force.snapshot,
        &[
            "--synthesis-path".into(),
            json!({
                "stateToken": concluded["stateToken"],
                "disposition": "insignificant",
                "rationale": "Insufficient cumulative claim.",
                "discussion": "Complete fixture discussion was examined.",
                "unresolvedConcerns": [],
                "evidence": ["policy", "discussion"],
                "selfAuthoredExemptions": []
            })
            .to_string(),
        ],
    )
    .unwrap();
    assert_eq!(
        work(&root, &force.provider, "complete", &force.snapshot, &[]).unwrap()["status"],
        "needsReview"
    );
    assert_eq!(force.provider.writes.get(), 0);
    force.assert_source_unchanged();
}

fn assert_force_push_missing_object() {
    let fixture = &*FORCE_REPOSITORY_TEMPLATE;
    let repository = fixture.materialize();
    let scope = TempDir::new().unwrap();
    let missing = Provider::new(repository.path(), &"f".repeat(40), &fixture.repository.new);
    let (_, result) = prepare(&scope.path().join("missing"), &missing, true);
    assert_eq!(result["items"][0]["status"], "failed");
    assert!(!result["items"][0]["error"].is_null());
    assert_eq!(missing.writes.get(), 0);
    assert_eq!(git(repository.path(), &["status", "--porcelain=v1"]), "");
    assert_eq!(
        git(repository.path(), &["rev-parse", "HEAD"]),
        fixture.repository.new
    );
}

fn assert_force_push_readable_endpoint() {
    let force = prepare_native_force_push(true);
    let root = force.root();
    assert!(
        force.prepared["changes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|change| change["contentAvailable"] == true)
    );
    assess(&root, &force.provider, &force.snapshot, &force.prepared);
    assert_eq!(
        publish(&root, &force.provider, &force.snapshot).unwrap()["items"][0]["status"],
        "reapproved"
    );
    assert_eq!(force.provider.writes.get(), 1);
    force.assert_source_unchanged();
}

fn empty_source_diff_and_corrupted_assessments_never_bypass_discussion_or_coverage() {
    let repository = SOURCE_REPOSITORY_TEMPLATE.materialize();
    let old = &SOURCE_REPOSITORY_TEMPLATE.old;
    git(repository.path(), &["checkout", "--quiet", "--detach", old]);
    git(
        repository.path(),
        &[
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "Same source tree",
        ],
    );
    let new = git(repository.path(), &["rev-parse", "HEAD"]);
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("empty");
    let provider = Provider::new(repository.path(), old, &new);
    let (snapshot, prepared) = prepare(&root, &provider, true);
    assert_eq!(prepared["changeCount"], 0);
    assess(&root, &provider, &snapshot, &prepared);
    let path = root.join("run.json");
    let original = fs::read(&path).unwrap();
    let record: Value = serde_json::from_slice(&original).unwrap();
    for (pointer, replacement) in [
        ("/schemaVersion", json!(4)),
        (
            "/inventory/0/assessment/state/documents",
            json!(["significance-policy", "ss-review-audit"]),
        ),
        ("/inventory/0/assessment/state/cumulative", Value::Null),
        (
            "/inventory/0/assessment/evidenceDigest",
            json!("f".repeat(64)),
        ),
        (
            "/inventory/0/assessment/state/snapshotDigest",
            json!("f".repeat(64)),
        ),
    ] {
        let mut corrupt = record.clone();
        *corrupt.pointer_mut(pointer).unwrap() = replacement;
        fs::write(&path, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        invoke(&root, &provider, "results", &[]).unwrap_err();
    }
    fs::write(&path, &original).unwrap();
    // Corrupting or removing the sibling evidence file must fail closed on load.
    let evidence_file = root.join(format!("run.json.evidence.{snapshot}.json"));
    let original_evidence = fs::read(&evidence_file).unwrap();
    fs::write(&evidence_file, b"{}").unwrap();
    invoke(&root, &provider, "results", &[]).unwrap_err();
    fs::remove_file(&evidence_file).unwrap();
    invoke(&root, &provider, "results", &[]).unwrap_err();
    fs::write(&evidence_file, original_evidence).unwrap();
    assert_eq!(
        invoke(&root, &provider, "results", &[]).unwrap()["items"][0]["status"],
        "wouldReapprove"
    );
    assert_eq!(provider.writes.get(), 0);
    let output = {
        let _process_launch_guard = process_launch_write();
        Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .args(["autoreapprove", "results", "--state-path"])
            .arg(root.join("run.json"))
            .output()
            .unwrap()
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["items"][0]["status"], "wouldReapprove");
}
