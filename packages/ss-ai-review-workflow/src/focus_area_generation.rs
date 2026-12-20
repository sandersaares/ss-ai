//! Coordinates immutable Phase 1 indexing, publication, and session state.
#![allow(
    clippy::create_dir,
    reason = "Create-new ownership is part of immutable revision allocation"
)]

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, ResourceLock, fail, read_bytes, require_existing_directory,
};
use uuid::Uuid;

use crate::focus_area_groups::FocusAreaGroups;
use crate::focus_area_index::{DisabledRemoteFetcher, FocusAreaIndex, IndexLimits, write_index};
use crate::focus_area_render;
use crate::instruction_sources;
use crate::instruction_sources::{InstructionSourceRoot, InstructionSourceSnapshot};

/// Session-relative lock coordinating source snapshots, generations, and publication.
pub const OPERATION_LOCK: &str = "focus-area-cache-operation";

const ACTIVE_FILE: &str = "focus-area-generation.json";
const SOURCE_IDENTITY_FILE: &str = "focus-area-source-identity.json";
const MANAGED_ROOT: &str = "fa";
const ACTIVE_SCHEMA_VERSION: u32 = 5;
const SOURCE_SCHEMA_VERSION: u32 = 5;

/// Holds a canonical session path and its acquired focus-area operation lock.
pub struct OperationLock {
    session: PathBuf,
    _guard: ResourceLock,
}

impl std::fmt::Debug for OperationLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperationLock")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

impl OperationLock {
    /// Acquires a shared operation lock after canonicalizing the session.
    ///
    /// # Errors
    ///
    /// Returns an error for a redirected, missing, or contended session path.
    pub fn shared(session: &Path, clock: &dyn Clock) -> Result<Self, AppError> {
        Self::acquire(session, LockMode::Shared, clock)
    }

    /// Acquires an exclusive operation lock after canonicalizing the session.
    ///
    /// # Errors
    ///
    /// Returns an error for a redirected, missing, or contended session path.
    pub fn exclusive(session: &Path, clock: &dyn Clock) -> Result<Self, AppError> {
        Self::acquire(session, LockMode::Exclusive, clock)
    }

    /// Returns the canonical session path protected by the lock.
    #[must_use]
    pub fn session(&self) -> &Path {
        &self.session
    }

    /// Acquires the requested retained lock.
    fn acquire(session: &Path, mode: LockMode, clock: &dyn Clock) -> Result<Self, AppError> {
        if !session.is_absolute() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Session path must be absolute",
            ));
        }
        require_existing_directory(session)?;
        let session = fs::canonicalize(session)?;
        let guard = ResourceLock::open_existing_parent(&session.join(OPERATION_LOCK), mode, clock)?;
        Ok(Self {
            session,
            _guard: guard,
        })
    }
}

/// Private directory assigned to one focus-area generation.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Generation {
    /// Opaque generation identifier.
    pub generation_id: String,
    /// Absolute private preparation directory.
    pub session_state: String,
}

/// Persisted cache configuration bound to one restore operation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "Cache restore persists one fixed configuration schema"
)]
pub struct CacheConfig {
    /// Materialized immutable source snapshot.
    pub input_directory: String,
    /// Installed skill root.
    pub skill_root: String,
    /// Selected grouping recipe.
    pub recipe_path: String,
    /// External focus-area cache root.
    pub cache_directory: String,
    /// Selected grouping profile.
    pub generator_profile: String,
    /// Positive cache freshness interval in days.
    pub freshness_days: NonZeroU32,
}

/// Identifies the currently active generation for internal consumers.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ActiveGenerationBinding {
    /// Restore or generation preparation identity.
    pub preparation_identity: String,
    /// Active generation identifier.
    pub generation_id: String,
    /// Canonical generation directory.
    pub preparation_state: PathBuf,
}

/// Durable source mapping committed independently of a focus-area generation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SourceIdentity {
    schema_version: u32,
    identity: Option<String>,
    source_revision_id: Option<String>,
    source_relative_dir: Option<String>,
    source_digest: Option<String>,
    snapshot_digest: Option<String>,
    roots: Vec<InstructionSourceRoot>,
    repository_root: Option<InstructionSourceRoot>,
}

/// Active preparation state consumed by cache and publication commands.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ActiveRecord {
    schema_version: u32,
    preparation_identity: String,
    source_revision_id: String,
    source_digest: String,
    cache_key: Option<String>,
    cache_config: Option<CacheConfig>,
    work: ActiveWork,
}

/// Exactly one active restore or generation state.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
enum ActiveWork {
    #[serde(rename = "restore")]
    Restore { status: RestoreStatus },
    #[serde(rename = "generation")]
    Generation {
        #[serde(rename = "generationId")]
        generation_id: String,
        publication: Option<Publication>,
    },
}

/// Restore states owned by the native cache transaction.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
enum RestoreStatus {
    Pending,
    Hit,
    ConfirmedMiss,
}

/// One immutable committed publication pointer.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Publication {
    revision_id: String,
    relative_dir: String,
    receipt: String,
    degraded: bool,
}

/// Verified Stage 1 inputs needed to start direct focus-area grouping.
#[derive(Debug)]
#[non_exhaustive]
pub struct FocusAreasMissBinding {
    /// Restore identity authorizing the generation.
    pub preparation_identity: String,
    /// Absolute immutable source snapshot.
    pub source_directory: String,
    /// Configured external roots.
    pub roots: Vec<InstructionSourceRoot>,
    /// Selected repository root, when present.
    pub repository_root: Option<InstructionSourceRoot>,
}

/// Validates persisted state records while holding the operation lock.
///
/// # Errors
///
/// Returns an error for incompatible state or an unmanaged focus root.
pub fn check_session_record_schemas_locked(
    session: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    _ = read_active(session, clock)?;
    _ = read_source_identity(session, clock)?;
    _ = crate::focus_cache::read_generation_key_locked(session, clock)?;
    instruction_sources::check_snapshot_record_schema_at(
        &session.join(instruction_sources::SNAPSHOT_RECORD_FILE),
        clock,
    )?;
    validate_managed_root(session)
}

/// Invalidates the active preparation without deleting immutable revisions.
///
/// # Errors
///
/// Returns an error when the state record cannot be replaced atomically.
pub fn invalidate_locked(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE_FILE), clock)?;
    if let Some(bytes) = transaction.read_bytes()? {
        _ = parse_active(&bytes)?;
    }
    transaction.write_bytes(&serde_json::to_vec(&ActiveRecord {
        schema_version: ACTIVE_SCHEMA_VERSION,
        preparation_identity: String::new(),
        source_revision_id: String::new(),
        source_digest: String::new(),
        cache_key: None,
        cache_config: None,
        work: ActiveWork::Restore {
            status: RestoreStatus::Pending,
        },
    })?)
}

/// Invalidates only source identity discovery.
///
/// # Errors
///
/// Returns an error if a strict old record cannot be parsed or replaced.
pub fn invalidate_snapshot_locked(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&session.join(SOURCE_IDENTITY_FILE), clock)?;
    if let Some(bytes) = transaction.read_bytes()? {
        _ = parse_source_identity(&bytes)?;
    }
    transaction.write_bytes(&serde_json::to_vec(&SourceIdentity {
        schema_version: SOURCE_SCHEMA_VERSION,
        identity: None,
        source_revision_id: None,
        source_relative_dir: None,
        source_digest: None,
        snapshot_digest: None,
        roots: Vec::new(),
        repository_root: None,
    })?)
}

/// Commits one immutable source snapshot identity.
///
/// # Errors
///
/// Returns an error for an invalid source revision or changed snapshot.
pub fn bind_snapshot_locked(
    session: &Path,
    revision_id: &str,
    source_relative_dir: &str,
    roots: &[InstructionSourceRoot],
    repository_root: Option<&InstructionSourceRoot>,
    clock: &dyn Clock,
    record: impl FnOnce(&str) -> Result<Vec<u8>, AppError>,
) -> Result<String, AppError> {
    bind_snapshot_with_digest_locked(
        session,
        revision_id,
        source_relative_dir,
        roots,
        repository_root,
        clock,
        record,
    )
    .map(|(identity, _)| identity)
}

/// Commits a source snapshot and returns both identity and exact tree digest.
pub fn bind_snapshot_with_digest_locked(
    session: &Path,
    revision_id: &str,
    source_relative_dir: &str,
    roots: &[InstructionSourceRoot],
    repository_root: Option<&InstructionSourceRoot>,
    clock: &dyn Clock,
    record: impl FnOnce(&str) -> Result<Vec<u8>, AppError>,
) -> Result<(String, String), AppError> {
    validate_source_revision(revision_id, source_relative_dir)?;
    let source = session.join(source_relative_dir);
    let source_digest = tree_digest(&source, clock)?;
    let identity = new_short_id("e", &session.join(".focus-area-epochs"))?;
    let snapshot_bytes = record(&identity)?;
    let snapshot = instruction_sources::read_snapshot_record_bytes(&snapshot_bytes)?;
    if snapshot.snapshot_identity != identity {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source snapshot identity does not match",
        ));
    }
    FileTransaction::open(
        &session.join(instruction_sources::SNAPSHOT_RECORD_FILE),
        clock,
    )?
    .write_bytes(&snapshot_bytes)?;
    FileTransaction::open(&session.join(SOURCE_IDENTITY_FILE), clock)?.write_bytes(
        &serde_json::to_vec(&SourceIdentity {
            schema_version: SOURCE_SCHEMA_VERSION,
            identity: Some(identity.clone()),
            source_revision_id: Some(revision_id.to_owned()),
            source_relative_dir: Some(source_relative_dir.to_owned()),
            source_digest: Some(source_digest.clone()),
            snapshot_digest: Some(bytes_hash(&snapshot_bytes).to_ascii_lowercase()),
            roots: roots.to_vec(),
            repository_root: repository_root.cloned(),
        })?,
    )?;
    Ok((identity, source_digest))
}

/// Verifies a caller's committed source identity.
///
/// # Errors
///
/// Returns an error for malformed or changed source identity.
pub fn verify_snapshot_locked(
    session: &Path,
    expected: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let Some(identity) = read_source_identity(session, clock)? else {
        return Ok(false);
    };
    Ok(identity.identity.as_deref() == Some(expected)
        && source_matches_identity(session, &identity, clock)?
        && snapshot_record_matches(session, &identity, clock)?)
}

/// Returns the active source identity and snapshot when it remains unchanged.
pub fn active_snapshot_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<Option<(InstructionSourceSnapshot, Vec<u8>)>, AppError> {
    let Some(identity) = read_source_identity(lock.session(), clock)? else {
        return Ok(None);
    };
    if !source_matches_identity(lock.session(), &identity, clock)?
        || !snapshot_record_matches(lock.session(), &identity, clock)?
    {
        return Ok(None);
    }
    let bytes = read_bytes(
        &lock
            .session()
            .join(instruction_sources::SNAPSHOT_RECORD_FILE),
        clock,
    )?
    .ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source snapshot record is missing",
        )
    })?;
    let snapshot = instruction_sources::read_snapshot_record_bytes(&bytes)?;
    Ok(Some((snapshot, bytes)))
}

/// Returns the active immutable source identity.
pub fn active_snapshot_identity_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<Option<String>, AppError> {
    Ok(active_snapshot_locked(lock, clock)?.map(|(snapshot, _)| snapshot.snapshot_identity))
}

/// Reads the exact active snapshot for consumers retaining an operation lock.
pub fn read_active_snapshot_record_locked(
    lock: &OperationLock,
    path: &Path,
    clock: &dyn Clock,
) -> Result<Option<(InstructionSourceSnapshot, Vec<u8>)>, AppError> {
    let Some((snapshot, expected)) = active_snapshot_locked(lock, clock)? else {
        return Ok(None);
    };
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source snapshot record is missing",
        )
    })?;
    if bytes != expected {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Generation snapshot differs from the active immutable source",
        ));
    }
    Ok(Some((snapshot, bytes)))
}

/// Resolves the canonical active immutable source directory.
pub fn active_source_directory_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<PathBuf, AppError> {
    let identity = required_source_identity(lock.session(), clock)?;
    if !source_matches_identity(lock.session(), &identity, clock)? {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Instruction source identity changed",
        ));
    }
    source_directory(lock.session(), &identity)
}

/// Resolves the currently committed immutable source directory.
pub fn required_source_directory(session: &Path, clock: &dyn Clock) -> Result<PathBuf, AppError> {
    source_directory(session, &required_source_identity(session, clock)?)
}

/// Returns the verified source-tree digest for user-scoped consumers.
pub fn verified_source_digest_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let identity = required_source_identity(lock.session(), clock)?;
    if !source_matches_identity(lock.session(), &identity, clock)? {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Instruction sources changed",
        ));
    }
    identity.source_digest.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source digest is missing",
        )
    })
}

/// Starts a restore operation bound to an immutable source snapshot.
///
/// # Errors
///
/// Returns an error for stale sources or malformed cache configuration.
pub fn bind_restore_locked(
    session: &Path,
    input_directory: &Path,
    cache_config: Option<CacheConfig>,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let identity = required_source_identity(session, clock)?;
    let source = source_directory(session, &identity)?;
    if fs::canonicalize(input_directory)? != source
        || !source_matches_identity(session, &identity, clock)?
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cache input does not match the active instruction snapshot",
        ));
    }
    let preparation_identity = new_short_id("r", &session.join(".focus-area-epochs"))?;
    write_active(
        session,
        &ActiveRecord {
            schema_version: ACTIVE_SCHEMA_VERSION,
            preparation_identity: preparation_identity.clone(),
            source_revision_id: identity.source_revision_id.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Instruction source revision is missing",
                )
            })?,
            source_digest: identity.source_digest.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Instruction source digest is missing",
                )
            })?,
            cache_key: None,
            cache_config,
            work: ActiveWork::Restore {
                status: RestoreStatus::Pending,
            },
        },
        clock,
    )?;
    Ok(preparation_identity)
}

/// Records a confirmed cache miss and enables generation.
///
/// # Errors
///
/// Returns an error for stale or non-restore state.
pub fn record_confirmed_miss_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let mut active = required_active(session, clock)?;
    if active.preparation_identity != expected_identity
        || !matches!(
            active.work,
            ActiveWork::Restore {
                status: RestoreStatus::Pending
            }
        )
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Restore identity is not pending",
        ));
    }
    active.work = ActiveWork::Restore {
        status: RestoreStatus::ConfirmedMiss,
    };
    write_active(session, &active, clock)
}

/// Returns the active cache configuration for store operations.
pub fn active_cache_config_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<(String, CacheConfig), AppError> {
    let active = required_active(lock.session(), clock)?;
    Ok((
        active.preparation_identity.clone(),
        active.cache_config.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Active preparation has no cache configuration",
            )
        })?,
    ))
}

/// Binds the discovery key observed before generation to active state.
pub fn bind_cache_key_locked(
    session: &Path,
    expected_identity: &str,
    key: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let mut active = required_active(session, clock)?;
    require_preparation(&active, expected_identity)?;
    active.cache_key = Some(key.to_owned());
    write_active(session, &active, clock)
}

/// Records a verified cache hit as the active publication.
#[expect(
    clippy::too_many_arguments,
    reason = "The cache transaction binds each independent identity field to prevent stale-hit promotion"
)]
pub fn record_hit_locked(
    session: &Path,
    expected_identity: &str,
    expected_key: &str,
    revision_id: &str,
    relative_dir: &str,
    receipt: &str,
    degraded: bool,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let mut active = required_active(session, clock)?;
    require_preparation(&active, expected_identity)?;
    if active.cache_key.as_deref() != Some(expected_key)
        || !valid_revision(revision_id, "c")
        || relative_dir != format!("{MANAGED_ROOT}/{revision_id}")
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Cache hit does not match active restore state",
        ));
    }
    if !matches!(
        active.work,
        ActiveWork::Restore {
            status: RestoreStatus::Pending
        }
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Cache hit restore is not pending",
        ));
    }
    active.work = ActiveWork::Generation {
        generation_id: revision_id.to_owned(),
        publication: Some(Publication {
            revision_id: revision_id.to_owned(),
            relative_dir: relative_dir.to_owned(),
            receipt: receipt.to_owned(),
            degraded,
        }),
    };
    write_active(session, &active, clock)
}

/// Invalidates a failed publication readiness record.
pub fn invalidate_ready_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let mut active = required_active(session, clock)?;
    require_preparation(&active, expected_identity)?;
    let restored = matches!(
        active.work,
        ActiveWork::Generation {
            generation_id: ref id,
            publication: Some(_),
        } if id.starts_with("c-")
    );
    active.work = ActiveWork::Restore {
        status: RestoreStatus::Pending,
    };
    write_active(session, &active, clock)?;
    Ok(restored)
}

/// Verifies that an active preparation still binds current source bytes.
pub fn verify_preparation_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let Some(active) = read_active(session, clock)? else {
        return Ok(false);
    };
    let identity = required_source_identity(session, clock)?;
    Ok(active.preparation_identity == expected_identity
        && identity.source_digest.as_deref() == Some(active.source_digest.as_str())
        && source_matches_identity(session, &identity, clock)?)
}

/// Starts one private generation from an exact source snapshot copy.
///
/// # Errors
///
/// Returns an error unless the active restore has durably confirmed a miss.
pub fn begin(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<Generation, AppError> {
    let lock = OperationLock::exclusive(session, clock)?;
    let session = lock.session();
    let active = required_active(session, clock)?;
    require_preparation(&active, expected_identity)?;
    if !matches!(
        active.work,
        ActiveWork::Restore {
            status: RestoreStatus::ConfirmedMiss
        }
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area restore has not confirmed a cache miss",
        ));
    }
    let source = required_source_directory(session, clock)?;
    if tree_digest(&source, clock)? != active.source_digest {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Instruction sources changed before generation",
        ));
    }
    ensure_managed_root(session)?;
    let (generation_id, generation) = allocate_revision(session, "g")?;
    copy_tree(&source, &generation.join("instruction-set-source"), clock)?;
    let bytes = read_bytes(
        &session.join(instruction_sources::SNAPSHOT_RECORD_FILE),
        clock,
    )?
    .ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source snapshot record is missing",
        )
    })?;
    fs::write(
        generation.join(instruction_sources::SNAPSHOT_RECORD_FILE),
        bytes,
    )?;
    let mut next = active;
    next.work = ActiveWork::Generation {
        generation_id: generation_id.clone(),
        publication: None,
    };
    write_active(session, &next, clock)?;
    Ok(Generation {
        generation_id,
        session_state: path_text(&generation)?.to_owned(),
    })
}

/// Indexes the active generation without performing LLM grouping.
///
/// # Errors
///
/// Returns an error if the active source copy changed or cannot be indexed.
pub fn index_active(
    session: &Path,
    expected_generation_id: Option<&str>,
    limits: IndexLimits,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let lock = OperationLock::exclusive(session, clock)?;
    let active = read_active_generation_locked(&lock, clock)?;
    if expected_generation_id.is_some_and(|expected| expected != active.generation_id) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Focus-area generation is not active",
        ));
    }
    let snapshot = validate_generation_snapshot_locked(&lock, &active.preparation_state, clock)?;
    let source = active.preparation_state.join("instruction-set-source");
    let index = write_index(&source, &snapshot, limits, &DisabledRemoteFetcher, clock)?;
    Ok(json!({
        "generationId": active.generation_id,
        "indexPath": path_text(&source.join("focus-area-index.json"))?,
        "documentCount": index.documents.len(),
        "sectionCount": index.sections.len(),
        "linkCount": index.links.len(),
        "truncated": index.truncated
    }))
}

/// Publishes the active generation's validated grouping in one native command.
///
/// # Errors
///
/// Returns an error for incompatible index/grouping, stale state, or changed
/// immutable source bytes.
pub fn publish(session: &Path, generation_id: &str, clock: &dyn Clock) -> Result<Value, AppError> {
    let lock = OperationLock::exclusive(session, clock)?;
    let session = lock.session();
    let active = read_active_generation_locked(&lock, clock)?;
    if active.generation_id != generation_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Focus-area generation is not active",
        ));
    }
    let generation = &active.preparation_state;
    let source = generation.join("instruction-set-source");
    let index_bytes = required_bytes(&source.join("focus-area-index.json"), clock)?;
    let index = FocusAreaIndex::parse(&index_bytes)?;
    let groups_bytes = required_bytes(&generation.join("focus-area-groups.json"), clock)?;
    let groups = FocusAreaGroups::parse(&groups_bytes)?;
    let rendered =
        focus_area_render::render(&source, &index, &index_bytes, &groups, &groups_bytes, clock)?;
    let (revision_id, published) = allocate_revision(session, "p")?;
    let prepared = focus_area_render::publish_directory(&published, &rendered);
    if let Err(error) = prepared {
        _ = fs::remove_dir_all(&published);
        return Err(error);
    }
    copy_tree(&source, &published.join("instruction-set-source"), clock)?;
    let receipt = publication_receipt(&published, &rendered.catalog, clock)?;
    let mut record = required_active(session, clock)?;
    require_preparation(&record, &active.preparation_identity)?;
    record.work = ActiveWork::Generation {
        generation_id: generation_id.to_owned(),
        publication: Some(Publication {
            revision_id: revision_id.clone(),
            relative_dir: format!("{MANAGED_ROOT}/{revision_id}"),
            receipt,
            degraded: rendered.catalog.degraded,
        }),
    };
    write_active(session, &record, clock)?;
    Ok(json!({
        "status": "Published",
        "generationId": generation_id,
        "revisionId": revision_id,
        "focusAreaDirectory": path_text(&published.join("focus-areas"))?,
        "catalogPath": path_text(&published.join("catalog.json"))?,
        "sourceDirectory": path_text(&source)?,
        "expansionComplete": rendered.catalog.expansion_complete,
        "degraded": rendered.catalog.degraded
    }))
}

/// Publishes the sole active unpublished generation.
pub fn publish_active(session: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let lock = OperationLock::exclusive(session, clock)?;
    let generation = read_active_generation_locked(&lock, clock)?;
    drop(lock);
    publish(session, &generation.generation_id, clock)
}

/// Returns the active preparation identity.
pub fn active_preparation_identity(session: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let lock = OperationLock::exclusive(session, clock)?;
    active_preparation_identity_locked(&lock, clock)
}

/// Returns the active preparation identity under the retained operation lock.
pub fn active_preparation_identity_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    Ok(required_active(lock.session(), clock)?.preparation_identity)
}

/// Resolves the active generation and preparation binding.
pub fn read_active_generation_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<ActiveGenerationBinding, AppError> {
    let active = required_active(lock.session(), clock)?;
    let ActiveWork::Generation { generation_id, .. } = active.work else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Focus-area generation is not active",
        ));
    };
    let preparation_state =
        fs::canonicalize(lock.session().join(MANAGED_ROOT).join(&generation_id))?;
    Ok(ActiveGenerationBinding {
        preparation_identity: active.preparation_identity,
        generation_id,
        preparation_state,
    })
}

/// Validates that a supplied generation directory is currently active.
pub fn validate_active_generation_locked(
    lock: &OperationLock,
    preparation_state: &Path,
    clock: &dyn Clock,
) -> Result<ActiveGenerationBinding, AppError> {
    let active = read_active_generation_locked(lock, clock)?;
    if fs::canonicalize(preparation_state)? != active.preparation_state {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation state is not the active generation",
        ));
    }
    Ok(active)
}

/// Validates a generation-local copy of the active source snapshot record.
pub fn validate_generation_snapshot_locked(
    lock: &OperationLock,
    preparation_state: &Path,
    clock: &dyn Clock,
) -> Result<InstructionSourceSnapshot, AppError> {
    let Some((snapshot, session_bytes)) = active_snapshot_locked(lock, clock)? else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Instruction source snapshot is not active",
        ));
    };
    let local_bytes = read_bytes(
        &preparation_state.join(instruction_sources::SNAPSHOT_RECORD_FILE),
        clock,
    )?
    .ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Generation source snapshot record is missing",
        )
    })?;
    if local_bytes != session_bytes {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Generation source snapshot differs from active state",
        ));
    }
    Ok(snapshot)
}

/// Returns the active committed publication directory.
pub fn active_publication_directory_locked(
    session: &Path,
    clock: &dyn Clock,
) -> Result<PathBuf, AppError> {
    let active = required_active(session, clock)?;
    let ActiveWork::Generation {
        publication: Some(publication),
        ..
    } = active.work
    else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area publication is not committed",
        ));
    };
    let path = fs::canonicalize(session.join(&publication.relative_dir))?;
    if path.parent() != Some(fs::canonicalize(session.join(MANAGED_ROOT))?.as_path()) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area publication escapes the managed root",
        ));
    }
    Ok(path)
}

/// Resolves the active committed focus-area directory.
pub fn active_focus_area_directory(session: &Path, clock: &dyn Clock) -> Result<PathBuf, AppError> {
    let lock = OperationLock::exclusive(session, clock)?;
    let preparation = active_preparation_identity_locked(&lock, clock)?;
    if !verify_ready_locked(lock.session(), &preparation, clock)? {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area publication is not ready",
        ));
    }
    Ok(active_publication_directory_locked(lock.session(), clock)?.join("focus-areas"))
}

/// Verifies a managed focus directory still matches the active pointer.
pub fn verify_active_focus_area_directory_locked(
    session: &Path,
    focus_directory: &Path,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let Some(active) = read_active(session, clock)? else {
        return Ok(false);
    };
    if !verify_ready_locked(session, &active.preparation_identity, clock)? {
        return Ok(false);
    }
    Ok(
        fs::canonicalize(active_publication_directory_locked(session, clock)?.join("focus-areas"))?
            == fs::canonicalize(focus_directory)?,
    )
}

/// Verifies readiness by rehashing the publication and catalog.
pub fn verify_ready_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let Some(active) = read_active(session, clock)? else {
        return Ok(false);
    };
    if active.preparation_identity != expected_identity {
        return Ok(false);
    }
    let source_identity = required_source_identity(session, clock)?;
    if source_identity.source_digest.as_deref() != Some(active.source_digest.as_str())
        || !source_matches_identity(session, &source_identity, clock)?
    {
        return Ok(false);
    }
    let ActiveWork::Generation {
        publication: Some(publication),
        ..
    } = &active.work
    else {
        return Ok(false);
    };
    let directory = session.join(&publication.relative_dir);
    let catalog = fs::read(directory.join("catalog.json"))?;
    let parsed = focus_area_render::FocusAreaCatalog::parse(&catalog)?;
    Ok(parsed.degraded == publication.degraded
        && publication.receipt == publication_receipt(&directory, &parsed, clock)?)
}

/// Rejects degraded readiness for complete autoreapproval.
pub fn verify_complete_ready_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    if !verify_ready_locked(session, expected_identity, clock)? {
        return Ok(false);
    }
    let publication = active_publication_directory_locked(session, clock)?;
    let catalog = focus_area_render::FocusAreaCatalog::parse(&required_bytes(
        &publication.join("catalog.json"),
        clock,
    )?)?;
    if !focus_area_render::complete_for_autoreapprove(&catalog) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area expansion is degraded; incomplete guidance cannot authorize reapproval",
        ));
    }
    Ok(true)
}

/// Verifies that published artifacts still bind the requested cache key.
pub fn validate_published_locked(
    session: &Path,
    input_directory: &Path,
    expected_key: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let Some(active) = read_active(session, clock)? else {
        return Ok(false);
    };
    if active.cache_key.as_deref() != Some(expected_key)
        || tree_digest(input_directory, clock)? != active.source_digest
    {
        return Ok(false);
    }
    verify_ready_locked(session, &active.preparation_identity, clock)
}

/// Returns the exact digest of a cache-staged publication.
pub fn staged_hit_digest(staged_root: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let catalog = focus_area_render::FocusAreaCatalog::parse(&required_bytes(
        &staged_root.join("catalog.json"),
        clock,
    )?)?;
    publication_receipt(staged_root, &catalog, clock)
}

/// Reads a confirmed cache miss and its exact immutable source binding.
pub fn read_confirmed_miss_binding_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<FocusAreasMissBinding, AppError> {
    let active = required_active(lock.session(), clock)?;
    if !matches!(
        active.work,
        ActiveWork::Restore {
            status: RestoreStatus::ConfirmedMiss
        }
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area restore has not confirmed a miss",
        ));
    }
    let identity = required_source_identity(lock.session(), clock)?;
    if identity.source_digest.as_deref() != Some(active.source_digest.as_str())
        || !source_matches_identity(lock.session(), &identity, clock)?
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Instruction source snapshot changed",
        ));
    }
    Ok(FocusAreasMissBinding {
        preparation_identity: active.preparation_identity,
        source_directory: path_text(&source_directory(lock.session(), &identity)?)?.to_owned(),
        roots: identity.roots,
        repository_root: identity.repository_root,
    })
}

/// Returns whether an operation is still a restore.
pub fn is_restore_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    Ok(read_active(session, clock)?.is_some_and(|active| {
        active.preparation_identity == expected_identity
            && matches!(active.work, ActiveWork::Restore { .. })
    }))
}

/// Reports whether a managed focus state record exists.
pub fn is_managed_locked(session: &Path, clock: &dyn Clock) -> Result<bool, AppError> {
    Ok(read_active(session, clock)?.is_some())
}

/// Allocates a managed cache or publication revision directory.
pub fn allocate_focus_revision(
    session: &Path,
    prefix: &str,
    _clock: &dyn Clock,
) -> Result<(String, PathBuf), AppError> {
    if !matches!(prefix, "p" | "c") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid focus-area revision prefix",
        ));
    }
    ensure_managed_root(session)?;
    allocate_revision(session, prefix)
}

/// Validates the managed focus-area root shape.
pub fn validate_focus_area_root(session: &Path) -> Result<(), AppError> {
    validate_managed_root(session)
}

/// Builds an exact machine-readable cache lookup key from session identity.
pub fn read_generation_key_locked(
    session: &Path,
    clock: &dyn Clock,
) -> Result<Option<String>, AppError> {
    Ok(read_active(session, clock)?.and_then(|active| active.cache_key))
}

/// Reads the active publication's degraded marker.
pub fn active_publication_is_degraded(session: &Path, clock: &dyn Clock) -> Result<bool, AppError> {
    let active = required_active(session, clock)?;
    match active.work {
        ActiveWork::Generation {
            publication: Some(publication),
            ..
        } => Ok(publication.degraded),
        _ => Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area publication is not committed",
        )),
    }
}

/// Computes a content receipt for a complete publication directory.
fn publication_receipt(
    directory: &Path,
    catalog: &focus_area_render::FocusAreaCatalog,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let mut entries = BTreeMap::new();
    collect_tree(directory, directory, clock, &mut entries)?;
    entries.insert(
        "catalog-identity".to_owned(),
        catalog.publication_sha256.clone(),
    );
    Ok(bytes_hash(&serde_json::to_vec(&entries)?).to_ascii_lowercase())
}

/// Computes a publication receipt independent of a publication caller.
fn read_active(session: &Path, clock: &dyn Clock) -> Result<Option<ActiveRecord>, AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE_FILE), clock)?;
    let active = transaction
        .read_bytes()?
        .map(|bytes| parse_active(&bytes))
        .transpose()?;
    Ok(active.filter(|active| !active.preparation_identity.is_empty()))
}

/// Parses one strict active state record.
fn parse_active(bytes: &[u8]) -> Result<ActiveRecord, AppError> {
    let active: ActiveRecord = serde_json::from_slice(bytes)?;
    if active.schema_version != ACTIVE_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported focus-area generation schema version",
        ));
    }
    Ok(active)
}

/// Requires and returns the active state record.
fn required_active(session: &Path, clock: &dyn Clock) -> Result<ActiveRecord, AppError> {
    read_active(session, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area preparation is not active",
        )
    })
}

/// Publishes one strict active state record atomically.
fn write_active(session: &Path, active: &ActiveRecord, clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE_FILE), clock)?;
    if let Some(bytes) = transaction.read_bytes()? {
        _ = parse_active(&bytes)?;
    }
    transaction.write_bytes(&serde_json::to_vec(active)?)
}

/// Reads one strict source identity record.
fn read_source_identity(
    session: &Path,
    clock: &dyn Clock,
) -> Result<Option<SourceIdentity>, AppError> {
    let transaction = FileTransaction::open(&session.join(SOURCE_IDENTITY_FILE), clock)?;
    transaction
        .read_bytes()?
        .map(|bytes| parse_source_identity(&bytes))
        .transpose()
}

/// Parses one strict source identity record.
fn parse_source_identity(bytes: &[u8]) -> Result<SourceIdentity, AppError> {
    let identity: SourceIdentity = serde_json::from_slice(bytes)?;
    if identity.schema_version != SOURCE_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported instruction source identity schema version",
        ));
    }
    Ok(identity)
}

/// Requires the active source identity to be populated.
fn required_source_identity(session: &Path, clock: &dyn Clock) -> Result<SourceIdentity, AppError> {
    let identity = read_source_identity(session, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source identity is missing",
        )
    })?;
    if identity.identity.is_none()
        || identity.source_revision_id.is_none()
        || identity.source_relative_dir.is_none()
        || identity.source_digest.is_none()
        || identity.snapshot_digest.is_none()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source identity is incomplete",
        ));
    }
    Ok(identity)
}

/// Verifies a committed identity against its exact source and snapshot bytes.
fn source_matches_identity(
    session: &Path,
    identity: &SourceIdentity,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let source = source_directory(session, identity)?;
    Ok(identity.source_digest.as_deref() == Some(tree_digest(&source, clock)?.as_str()))
}

/// Verifies the committed snapshot record digest and identity.
fn snapshot_record_matches(
    session: &Path,
    identity: &SourceIdentity,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let Some(bytes) = read_bytes(
        &session.join(instruction_sources::SNAPSHOT_RECORD_FILE),
        clock,
    )?
    else {
        return Ok(false);
    };
    let snapshot = instruction_sources::read_snapshot_record_bytes(&bytes)?;
    Ok(
        snapshot.snapshot_identity == identity.identity.clone().unwrap_or_default()
            && identity.snapshot_digest.as_deref()
                == Some(bytes_hash(&bytes).to_ascii_lowercase().as_str()),
    )
}

/// Resolves one committed immutable source directory and rejects escapes.
fn source_directory(session: &Path, identity: &SourceIdentity) -> Result<PathBuf, AppError> {
    let revision_id = identity.source_revision_id.as_deref().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source revision is missing",
        )
    })?;
    let relative = identity.source_relative_dir.as_deref().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source path is missing",
        )
    })?;
    validate_source_revision(revision_id, relative)?;
    let session = fs::canonicalize(session)?;
    let source = fs::canonicalize(session.join(relative))?;
    if source.parent() != Some(session.join("is").as_path()) || !source.starts_with(&session) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source revision escapes session state",
        ));
    }
    Ok(source)
}

/// Restricts immutable source revisions to one generated child below `is/`.
fn validate_source_revision(revision_id: &str, relative: &str) -> Result<(), AppError> {
    if revision_id.len() != 8
        || !revision_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || relative != format!("is/{revision_id}")
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid instruction source revision path",
        ));
    }
    Ok(())
}

/// Enforces the caller's exact preparation identity.
fn require_preparation(active: &ActiveRecord, expected_identity: &str) -> Result<(), AppError> {
    if active.preparation_identity != expected_identity {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation identity is not active",
        ));
    }
    Ok(())
}

/// Creates or validates the managed `fa/` revision root.
fn ensure_managed_root(session: &Path) -> Result<(), AppError> {
    let root = session.join(MANAGED_ROOT);
    match fs::create_dir(&root) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    validate_managed_root(session)
}

/// Rejects redirected and unmanaged entries in the focus revision root.
fn validate_managed_root(session: &Path) -> Result<(), AppError> {
    let root = session.join(MANAGED_ROOT);
    let metadata = match fs::symlink_metadata(&root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Managed focus-area root must be an ordinary directory",
        ));
    }
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Managed focus-area entry is not Unicode",
            )
        })?;
        let valid = ["g-", "p-", "c-"]
            .iter()
            .filter_map(|prefix| name.strip_prefix(prefix))
            .any(valid_short_id);
        let metadata = entry.file_type()?;
        if !valid || !metadata.is_dir() || metadata.is_symlink() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Managed focus-area root contains an unmanaged entry",
            ));
        }
    }
    Ok(())
}

/// Allocates one compact immutable revision under the managed root.
fn allocate_revision(session: &Path, prefix: &str) -> Result<(String, PathBuf), AppError> {
    let root = session.join(MANAGED_ROOT);
    loop {
        let id = format!("{prefix}-{}", short_hex());
        let path = root.join(&id);
        match fs::create_dir(&path) {
            Ok(()) => return Ok((id, path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Reserves one compact identity in a created-once directory.
fn new_short_id(prefix: &str, root: &Path) -> Result<String, AppError> {
    match fs::create_dir(root) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    loop {
        let id = format!("{prefix}-{}", Uuid::new_v4());
        let path = root.join(&id);
        match fs::create_dir(&path) {
            Ok(()) => return Ok(id),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Generates a bounded lowercase hexadecimal revision suffix.
fn short_hex() -> String {
    Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect()
}

/// Validates generated publication IDs.
fn valid_revision(id: &str, prefix: &str) -> bool {
    id.strip_prefix(&format!("{prefix}-"))
        .is_some_and(valid_short_id)
}

/// Validates one compact hexadecimal suffix.
fn valid_short_id(id: &str) -> bool {
    id.len() == 8
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Copies a complete ordinary directory without following links.
fn copy_tree(source: &Path, destination: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Immutable source contains a link",
        ));
    }
    if metadata.is_dir() {
        fs::create_dir(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_tree(&entry.path(), &destination.join(entry.file_name()), clock)?;
        }
    } else if metadata.is_file() {
        let bytes = read_bytes(source, clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Immutable source disappeared",
            )
        })?;
        fs::write(destination, bytes)?;
    } else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Immutable source contains a special entry",
        ));
    }
    Ok(())
}

/// Hashes one complete ordinary directory in stable portable spelling.
fn tree_digest(root: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let mut entries = BTreeMap::new();
    collect_tree(root, root, clock, &mut entries)?;
    Ok(bytes_hash(&serde_json::to_vec(&entries)?).to_ascii_lowercase())
}

/// Collects stable path and byte identities for an immutable tree.
fn collect_tree(
    root: &Path,
    current: &Path,
    clock: &dyn Clock,
    entries: &mut BTreeMap<String, String>,
) -> Result<(), AppError> {
    let metadata = fs::symlink_metadata(current)?;
    let relative = current.strip_prefix(root).map_err(|_error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Artifact path escapes its root",
        )
    })?;
    let mut components = Vec::new();
    for component in relative.components() {
        let component = component.as_os_str().to_str().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Immutable tree contains a non-UTF-8 path component",
            )
        })?;
        if component.contains('/') || component.contains('\\') {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Immutable tree path component contains a path separator",
            ));
        }
        components.push(component);
    }
    let name = components.join("/");
    if metadata.file_type().is_symlink() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Immutable tree contains a link",
        ));
    }
    if metadata.is_dir() {
        if !name.is_empty() {
            entries.insert(name, "directory".to_owned());
        }
        for entry in fs::read_dir(current)? {
            collect_tree(root, &entry?.path(), clock, entries)?;
        }
    } else if metadata.is_file() {
        let bytes = required_bytes(current, clock)?;
        entries.insert(
            name,
            format!("file:{}", bytes_hash(&bytes).to_ascii_lowercase()),
        );
    } else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Immutable tree contains a special entry",
        ));
    }
    Ok(())
}

/// Reads one required file with shared-reader semantics.
fn required_bytes(path: &Path, clock: &dyn Clock) -> Result<Vec<u8>, AppError> {
    read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Missing required file: {}", path.display()),
        )
    })
}

/// Requires UTF-8 for serialized absolute paths.
fn path_text(path: &Path) -> Result<&str, AppError> {
    path.to_str().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area path is not Unicode",
        )
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::{ACTIVE_SCHEMA_VERSION, ActiveRecord, ActiveWork, Publication};

    #[test]
    fn generation_work_serializes_generation_id_in_camel_case() {
        let record = ActiveRecord {
            schema_version: ACTIVE_SCHEMA_VERSION,
            preparation_identity: "preparation".into(),
            source_revision_id: "10203040".into(),
            source_digest: "a".repeat(64),
            cache_key: Some("b".repeat(64)),
            cache_config: None,
            work: ActiveWork::Generation {
                generation_id: "g-11223344".into(),
                publication: Some(Publication {
                    revision_id: "p-22334455".into(),
                    relative_dir: "fa/p-22334455".into(),
                    receipt: "c".repeat(64),
                    degraded: false,
                }),
            },
        };
        let serialized = serde_json::to_value(record).unwrap();
        assert_eq!(
            serialized.get("work").unwrap(),
            &json!({
                "kind": "generation",
                "generationId": "g-11223344",
                "publication": {
                    "revisionId": "p-22334455",
                    "relativeDir": "fa/p-22334455",
                    "receipt": "c".repeat(64),
                    "degraded": false
                }
            })
        );
    }
}
