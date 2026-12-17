//! Isolates focus-area preparation and publishes only the active generation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, ResourceLock, caused_by, fail, read_bytes, rename_directory,
    require_existing_directory,
};
use uuid::Uuid;

use crate::focus_area_expansion::Expansion;
use crate::focus_area_map::{CompleteMap, retry_contention};
use crate::focus_area_source::SourceSnapshot;
use crate::focus_area_verify;
use crate::focus_cache::read_generation_key_locked;
use crate::instruction_sources;
use crate::instruction_sources::InstructionSourceRoot;

/// The files that form a complete published preparation.
const OUTPUTS: [&str; 5] = [
    "instruction-set-raw",
    "focus-area-expansion-status.json",
    "focus-area-map.json",
    "instruction-set-categories.md",
    "focus-areas",
];
/// Rendered files whose exact bytes the semantic scope verdict authorizes.
const ASSEMBLED_RENDERED_OUTPUTS: [&str; 2] = ["instruction-set-categories.md", "focus-areas"];
/// A restored cache entry does not include preparation records.
const HIT_OUTPUTS: [&str; 3] = [
    "instruction-set-raw",
    "instruction-set-categories.md",
    "focus-areas",
];
const ACTIVE: &str = "focus-area-generation.json";
const SNAPSHOT: &str = "focus-area-source-identity.json";
const GENERATIONS: &str = ".focus-area-generations";
/// Shared session-relative lock name coordinating restore, store, validation, generation, and source snapshots.
pub(crate) const OPERATION_LOCK: &str = "focus-area-cache-operation";

/// Active preparation records persist resolved cache options alongside generation state.
const ACTIVE_GENERATION_SCHEMA_VERSION: u32 = 3;

/// Exclusive session operation lock paired with its canonical session path.
///
/// Active-state lookup helpers borrow this guard so callers cannot perform
/// lock-dependent lookups without holding the shared session operation lock
/// across all dependent work (skills/ss-review/docs/implementation.md, focus-area coordination).
pub(crate) struct OperationLock {
    session: PathBuf,
    _guard: ResourceLock,
}

impl OperationLock {
    /// Canonicalizes the session directory and acquires its exclusive operation lock.
    pub(crate) fn exclusive(session: &Path, clock: &dyn Clock) -> Result<Self, AppError> {
        let session = canonical_session(session)?;
        let guard = ResourceLock::open_existing_parent(
            &session.join(OPERATION_LOCK),
            LockMode::Exclusive,
            clock,
        )?;
        Ok(Self {
            session,
            _guard: guard,
        })
    }

    /// Returns the canonical session path protected by this lock.
    pub(crate) fn session(&self) -> &Path {
        &self.session
    }
}

/// The private session assigned to one preparation attempt.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Generation {
    /// Opaque identifier supplied when publishing.
    pub generation_id: String,
    /// Absolute path passed to the existing preparation commands.
    pub session_state: String,
}

/// The persisted generation schema, validated before conversion to live state.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ActiveGenerationRecord {
    schema_version: u32,
    preparation_identity: Option<String>,
    generation_id: Option<String>,
    restore_status: Option<RestoreStatus>,
    source_digest: Option<String>,
    cache_key: Option<String>,
    cache_config: Option<CacheConfig>,
    receipt: Option<String>,
    hit_receipt: Option<String>,
}

/// Provides a borrowed persistence view without cloning active string fields.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ActiveGenerationRecordRef<'a> {
    schema_version: u32,
    preparation_identity: Option<&'a str>,
    generation_id: Option<&'a str>,
    restore_status: Option<RestoreStatus>,
    source_digest: Option<&'a str>,
    cache_key: Option<&'a str>,
    cache_config: Option<&'a CacheConfig>,
    receipt: Option<&'a str>,
    hit_receipt: Option<&'a str>,
}

/// Bindings for one active focus-area generation after state validation.
pub(crate) struct ActiveGenerationBinding {
    /// Identity of the preparation that authorized this generation.
    pub(crate) preparation_identity: String,
    /// Opaque identifier of the active generation.
    pub(crate) generation_id: String,
    /// Canonical private directory containing the active generation.
    pub(crate) preparation_state: PathBuf,
}

/// Verified Stage 1 inputs that authorize an initial focus-area owner.
pub(crate) struct FocusAreasMissBinding {
    /// Opaque identity that must authorize the subsequent generation.
    pub(crate) preparation_identity: String,
    /// Canonical directory containing the materialized instruction tree.
    pub(crate) source_directory: String,
    /// Source roots and their snapshot namespaces.
    pub(crate) roots: Vec<InstructionSourceRoot>,
    /// Optional repository root included in the snapshot.
    pub(crate) repository_root: Option<InstructionSourceRoot>,
}

/// Durable outcome of the restore stage for one preparation identity.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
enum RestoreStatus {
    /// The restore attempt has not durably completed.
    Pending,
    /// Restore found and published a verified cache entry.
    Hit,
    /// Restore durably diagnosed a miss and unlocked generation.
    ConfirmedMiss,
}

/// In-memory restore state corresponding to the persisted restore status.
enum RestoreOutcome {
    /// Restore is still pending durable completion.
    Pending,
    /// Restore published the cache payload identified by this receipt.
    Hit { receipt: String },
    /// Restore durably confirmed that no cache payload is available.
    ConfirmedMiss,
}

impl ActiveGenerationRecord {
    /// Rejects records that cannot describe one coherent generation.
    fn validate(&self) -> Result<(), AppError> {
        if self.schema_version != ACTIVE_GENERATION_SCHEMA_VERSION
            || self.preparation_identity.is_some() != self.source_digest.is_some()
            || self.preparation_identity.is_none()
                && (self.generation_id.is_some()
                    || self.restore_status.is_some()
                    || self.cache_key.is_some()
                    || self.cache_config.is_some()
                    || self.receipt.is_some()
                    || self.hit_receipt.is_some())
            || self.preparation_identity.is_some()
                && (self.generation_id.is_some() == self.restore_status.is_some())
            || self.generation_id.is_none() && self.receipt.is_some()
            || self.generation_id.is_some() && self.hit_receipt.is_some()
            || self.hit_receipt.is_some() != (self.restore_status == Some(RestoreStatus::Hit))
            || self
                .preparation_identity
                .as_ref()
                .is_some_and(|id| !valid_epoch(id))
            || self.generation_id.as_ref().is_some_and(|id| !valid_id(id))
            || self
                .source_digest
                .as_ref()
                .is_some_and(|digest| !valid_digest(digest))
            || self
                .cache_key
                .as_ref()
                .is_some_and(|digest| !valid_digest(digest))
            || self
                .receipt
                .as_ref()
                .is_some_and(|digest| !valid_digest(digest))
            || self
                .hit_receipt
                .as_ref()
                .is_some_and(|digest| !valid_digest(digest))
            || self
                .cache_config
                .as_ref()
                .is_some_and(|config| !config.is_valid())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid preparation generation record",
            ));
        }
        Ok(())
    }
}

/// Fences old workers and binds a successful publication to its inputs.
struct ActiveGeneration {
    preparation: Option<Preparation>,
}

/// Keeps the identity, its source, and its publication state together.
struct Preparation {
    identity: String,
    source_digest: String,
    cache_key: Option<String>,
    /// Cache restore binds resolved cache options for that preparation's state-backed save;
    /// a preparation bound without configuration (`None`) does not support that save path.
    cache_config: Option<CacheConfig>,
    work: PreparationWork,
}

/// A restore and a generation have mutually exclusive receipt types.
enum PreparationWork {
    Restore { outcome: RestoreOutcome },
    Generation { id: String, receipt: Option<String> },
}

/// Resolved focus-area cache options persisted once during restore for later save.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The crate is unpublished and CacheConfig has no downstream compatibility commitment"
)]
pub struct CacheConfig {
    /// Materialized source snapshot directory.
    pub input_directory: String,
    /// Installed skill directory containing the generation contract.
    pub skill_root: String,
    /// Generation recipe path.
    pub recipe_path: String,
    /// Private cache root directory.
    pub cache_directory: String,
    /// Model profile for generated guidance.
    pub generator_profile: String,
    /// Positive external-reference refresh interval in days.
    pub freshness_days: NonZeroU32,
}

impl CacheConfig {
    /// Matches the focus-cache descriptor's maximum accepted freshness interval in days.
    const MAX_FRESHNESS_DAYS: u32 = 3650;

    /// Verifies that persisted paths are absolute and cache options satisfy descriptor bounds.
    fn is_valid(&self) -> bool {
        Path::new(&self.input_directory).is_absolute()
            && Path::new(&self.skill_root).is_absolute()
            && Path::new(&self.recipe_path).is_absolute()
            && Path::new(&self.cache_directory).is_absolute()
            && !self.generator_profile.trim().is_empty()
            && self.freshness_days.get() <= Self::MAX_FRESHNESS_DAYS
    }
}

impl ActiveGeneration {
    /// Represents a session with no preparation authorized to publish.
    fn invalidated() -> Self {
        Self { preparation: None }
    }

    /// Converts the checked wire record without accepting partial identities.
    fn from_record(record: ActiveGenerationRecord) -> Result<Self, AppError> {
        record.validate()?;
        let preparation = match (record.preparation_identity, record.source_digest) {
            (Some(identity), Some(source_digest)) => Some(Preparation {
                identity,
                source_digest,
                cache_key: record.cache_key,
                cache_config: record.cache_config,
                work: match (record.generation_id, record.restore_status) {
                    (Some(id), None) => PreparationWork::Generation {
                        id,
                        receipt: record.receipt,
                    },
                    (None, Some(RestoreStatus::Pending)) => PreparationWork::Restore {
                        outcome: RestoreOutcome::Pending,
                    },
                    (None, Some(RestoreStatus::Hit)) => PreparationWork::Restore {
                        outcome: RestoreOutcome::Hit {
                            receipt: record.hit_receipt.ok_or_else(|| {
                                fail(
                                    ss_ai_runtime::ErrorKind::InvalidInput,
                                    "Invalid preparation generation record",
                                )
                            })?,
                        },
                    },
                    (None, Some(RestoreStatus::ConfirmedMiss)) => PreparationWork::Restore {
                        outcome: RestoreOutcome::ConfirmedMiss,
                    },
                    _ => {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Invalid preparation generation record",
                        ));
                    }
                },
            }),
            (None, None) => None,
            _ => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid preparation generation record",
                ));
            }
        };
        Ok(Self { preparation })
    }

    /// Produces the established flat JSON record for persistence.
    fn to_record(&self) -> ActiveGenerationRecordRef<'_> {
        let mut record = ActiveGenerationRecordRef {
            schema_version: ACTIVE_GENERATION_SCHEMA_VERSION,
            preparation_identity: None,
            generation_id: None,
            restore_status: None,
            source_digest: None,
            cache_key: None,
            cache_config: None,
            receipt: None,
            hit_receipt: None,
        };
        if let Some(preparation) = &self.preparation {
            record.preparation_identity = Some(&preparation.identity);
            record.source_digest = Some(&preparation.source_digest);
            record.cache_key = preparation.cache_key.as_deref();
            record.cache_config = preparation.cache_config.as_ref();
            match &preparation.work {
                PreparationWork::Restore { outcome } => match outcome {
                    RestoreOutcome::Pending => {
                        record.restore_status = Some(RestoreStatus::Pending);
                    }
                    RestoreOutcome::Hit { receipt } => {
                        record.restore_status = Some(RestoreStatus::Hit);
                        record.hit_receipt = Some(receipt);
                    }
                    RestoreOutcome::ConfirmedMiss => {
                        record.restore_status = Some(RestoreStatus::ConfirmedMiss);
                    }
                },
                PreparationWork::Generation { id, receipt } => {
                    record.generation_id = Some(id);
                    record.receipt = receipt.as_deref();
                }
            }
        }
        record
    }

    /// Updates the publication receipt only for the active generation.
    fn set_generation_receipt(&mut self, receipt: Option<String>) -> Result<(), AppError> {
        let Some(Preparation {
            work: PreparationWork::Generation {
                receipt: current, ..
            },
            ..
        }) = &mut self.preparation
        else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation generation is not active",
            ));
        };
        *current = receipt;
        Ok(())
    }
}

/// Binds the discovery mapping returned by a successful source snapshot.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SnapshotIdentity {
    schema_version: u32,
    identity: Option<String>,
    source_revision_id: Option<String>,
    source_relative_dir: Option<String>,
    source_digest: Option<String>,
    /// Digest binding the exact persisted instruction snapshot record.
    snapshot_digest: Option<String>,
    roots: Vec<InstructionSourceRoot>,
    repository_root: Option<InstructionSourceRoot>,
}

/// Invalidates source discovery before attempting a new snapshot.
///
/// # Errors
///
/// Returns an error when the invalidation cannot be published.
pub fn invalidate_snapshot_locked(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&session.join(SNAPSHOT), clock)?;
    read_snapshot_record(&transaction)?;
    transaction.write_bytes(&serde_json::to_vec(&SnapshotIdentity {
        schema_version: 4,
        identity: None,
        source_revision_id: None,
        source_relative_dir: None,
        source_digest: None,
        snapshot_digest: None,
        roots: Vec::new(),
        repository_root: None,
    })?)?;
    Ok(())
}

/// Binds source discovery to the exact successfully published source tree.
///
/// # Errors
///
/// Returns an error if sources cannot be identified or the record cannot be published.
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

/// Binds source discovery and returns the digest of the committed source tree.
pub(crate) fn bind_snapshot_with_digest_locked(
    session: &Path,
    revision_id: &str,
    source_relative_dir: &str,
    roots: &[InstructionSourceRoot],
    repository_root: Option<&InstructionSourceRoot>,
    clock: &dyn Clock,
    record: impl FnOnce(&str) -> Result<Vec<u8>, AppError>,
) -> Result<(String, String), AppError> {
    validate_source_revision(revision_id, source_relative_dir)?;
    let source_directory = session.join(source_relative_dir);
    let source_digest = tree_digest(&source_directory, clock)?;
    let identity = new_epoch(session)?;
    let snapshot_bytes = record(&identity)?;
    let snapshot_record = instruction_sources::read_snapshot_record_bytes(&snapshot_bytes)?;
    if snapshot_record.snapshot_identity != identity
        || snapshot_record.revision_id != revision_id
        || snapshot_record.source_relative_dir != source_relative_dir
        || snapshot_record.roots != roots
        || snapshot_record.repository_root.as_ref() != repository_root
        || fs::canonicalize(&snapshot_record.source_directory)?
            != fs::canonicalize(&source_directory)?
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source snapshot record does not match its revision",
        ));
    }
    FileTransaction::open(
        &session.join(instruction_sources::SNAPSHOT_RECORD_FILE),
        clock,
    )?
    .write_bytes(&snapshot_bytes)?;
    let transaction = FileTransaction::open(&session.join(SNAPSHOT), clock)?;
    read_snapshot_record(&transaction)?;
    let snapshot = SnapshotIdentity {
        schema_version: 4,
        identity: Some(identity.clone()),
        source_revision_id: Some(revision_id.to_owned()),
        source_relative_dir: Some(source_relative_dir.to_owned()),
        source_digest: Some(source_digest.clone()),
        snapshot_digest: Some(bytes_hash(&snapshot_bytes).to_ascii_lowercase()),
        roots: roots.to_vec(),
        repository_root: repository_root.cloned(),
    };
    validate_snapshot_record(&snapshot)?;
    validate_snapshot_live_tree(session, &snapshot)?;
    transaction.write_bytes(&serde_json::to_vec(&snapshot)?)?;
    Ok((identity, source_digest))
}

/// Checks whether the persisted snapshot digest still matches the materialized source tree.
fn snapshot_matches_source_tree(
    session: &Path,
    snapshot: &SnapshotIdentity,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let Some(source_relative_dir) = &snapshot.source_relative_dir else {
        return Ok(false);
    };
    let Some(persisted_digest) = &snapshot.source_digest else {
        return Ok(false);
    };
    Ok(tree_digest(&session.join(source_relative_dir), clock)? == *persisted_digest)
}

/// Verifies a caller's source discovery identity without adopting a newer one.
///
/// # Errors
///
/// Returns an error for malformed records or unreadable sources.
pub fn verify_snapshot_locked(
    session: &Path,
    expected: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let Some((snapshot, _)) = validated_snapshot_record_at_locked(
        session,
        &session.join(instruction_sources::SNAPSHOT_RECORD_FILE),
        clock,
    )?
    else {
        return Ok(false);
    };
    Ok(snapshot.snapshot_identity == expected)
}

/// Returns the active persisted source snapshot identity if sources are unchanged.
///
/// Callers must hold the exclusive session operation lock (`OperationLock`)
/// across this lookup and all dependent work.
///
/// # Errors
///
/// Returns an error for malformed records or unreadable sources.
pub(crate) fn active_snapshot_identity_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<Option<String>, AppError> {
    Ok(active_snapshot_locked(lock, clock)?.map(|(snapshot, _)| snapshot.snapshot_identity))
}

/// Returns the immutable source revision bound to the active snapshot identity.
pub(crate) fn active_source_directory_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<PathBuf, AppError> {
    let Some((_, _)) = active_snapshot_locked(lock, clock)? else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is not active",
        ));
    };
    let snapshot = read_snapshot_identity(lock.session(), clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is missing",
        )
    })?;
    source_directory_from_identity(lock.session(), &snapshot)
}

/// Returns the active snapshot after validating its exact persisted record.
pub(crate) fn active_snapshot_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<Option<(instruction_sources::InstructionSourceSnapshot, Vec<u8>)>, AppError> {
    let path = lock
        .session()
        .join(instruction_sources::SNAPSHOT_RECORD_FILE);
    validated_snapshot_record_locked(lock, &path, clock)
}

/// Validates exact snapshot bytes against the retained session binding.
///
/// Callers must hold the supplied exclusive session operation lock across this
/// lookup and all work that consumes the returned snapshot.
///
/// # Errors
///
/// Returns an error when the snapshot record is missing, malformed, stale, or
/// different from the exact bytes retained by the session binding.
pub(crate) fn validated_snapshot_record_locked(
    lock: &OperationLock,
    path: &Path,
    clock: &dyn Clock,
) -> Result<Option<(instruction_sources::InstructionSourceSnapshot, Vec<u8>)>, AppError> {
    validated_snapshot_record_at_locked(lock.session(), path, clock)
}

/// Validates exact snapshot bytes for a caller already holding the operation lock.
fn validated_snapshot_record_at_locked(
    session: &Path,
    path: &Path,
    clock: &dyn Clock,
) -> Result<Option<(instruction_sources::InstructionSourceSnapshot, Vec<u8>)>, AppError> {
    let Some(value) = read_snapshot_identity(session, clock)? else {
        return Ok(None);
    };
    validate_snapshot_live_tree(session, &value)?;
    let (
        Some(identity),
        Some(revision_id),
        Some(source_relative_dir),
        Some(_source_digest),
        Some(snapshot_digest),
    ) = (
        value.identity.as_deref(),
        value.source_revision_id.as_deref(),
        value.source_relative_dir.as_deref(),
        value.source_digest.as_deref(),
        value.snapshot_digest.as_deref(),
    )
    else {
        return Ok(None);
    };
    if !snapshot_matches_source_tree(session, &value, clock)? {
        return Ok(None);
    }
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source snapshot record is missing",
        )
    })?;
    if bytes_hash(&bytes).to_ascii_lowercase() != snapshot_digest {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source snapshot record does not match its retained identity",
        ));
    }
    let snapshot = instruction_sources::read_snapshot_record_bytes(&bytes)?;
    if snapshot.snapshot_identity != identity
        || snapshot.revision_id != revision_id
        || snapshot.source_relative_dir != source_relative_dir
        || snapshot.roots != value.roots
        || snapshot.repository_root != value.repository_root
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source snapshot record does not match active identity",
        ));
    }
    let source_directory = fs::canonicalize(&snapshot.source_directory).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve instruction source snapshot directory",
            error,
        )
    })?;
    if source_directory
        != fs::canonicalize(session.join(source_relative_dir)).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Cannot resolve session instruction sources",
                error,
            )
        })?
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source snapshot record does not match session sources",
        ));
    }
    Ok(Some((snapshot, bytes)))
}

/// Returns the verified digest binding the current source tree.
///
/// # Errors
///
/// Returns an error for missing, malformed, or stale snapshot identity data.
pub(crate) fn verified_source_digest_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let session = lock.session();
    if active_snapshot_locked(lock, clock)?.is_none() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is not active",
        ));
    }
    let value = read_snapshot_identity(session, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is missing",
        )
    })?;
    let digest = value.source_digest.as_deref().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is incomplete",
        )
    })?;
    validate_snapshot_live_tree(session, &value)?;
    if value.identity.is_none() || !snapshot_matches_source_tree(session, &value, clock)? {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity does not match",
        ));
    }
    Ok(digest.to_owned())
}

/// Returns the active preparation identity persisted in the session.
///
/// Callers must hold the exclusive session operation lock (`OperationLock`)
/// across this lookup and all dependent work.
///
/// # Errors
///
/// Returns an error when no active preparation exists or state is malformed.
pub(crate) fn active_preparation_identity_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let transaction = FileTransaction::open(&lock.session().join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    active
        .preparation
        .map(|preparation| preparation.identity)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation identity is not active",
            )
        })
}

/// Returns the active preparation identity while acquiring the session operation lock.
///
/// # Errors
///
/// Returns an error when no active preparation exists or state is malformed.
pub fn active_preparation_identity(session: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let lock = OperationLock::exclusive(session, clock)?;
    active_preparation_identity_locked(&lock, clock)
}

/// Returns the active preparation identity and persisted cache options.
///
/// Callers must hold the exclusive session operation lock (`OperationLock`)
/// across this lookup and all dependent work.
///
/// # Errors
///
/// Returns an error when no active preparation or cache configuration is stored.
pub(crate) fn active_cache_config_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<(String, CacheConfig), AppError> {
    let transaction = FileTransaction::open(&lock.session().join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let preparation = active.preparation.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation identity is not active",
        )
    })?;
    let config = preparation.cache_config.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Active preparation has no persisted cache configuration",
        )
    })?;
    Ok((preparation.identity, config))
}

/// Issues a fresh restore identity for exact matching source inputs.
///
/// Callers that intend to save through the session-only cache must pass
/// resolved `cache_config`; callers preparing or testing generation transitions
/// without that save path may pass `None`.
///
/// # Errors
///
/// Returns an error when the input differs from the materialized source.
pub fn bind_restore_locked(
    session: &Path,
    input_directory: &Path,
    cache_config: Option<CacheConfig>,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    if cache_config
        .as_ref()
        .is_some_and(|config| !config.is_valid())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid cache configuration",
        ));
    }
    let (_, _) = validated_snapshot_record_at_locked(
        session,
        &session.join(instruction_sources::SNAPSHOT_RECORD_FILE),
        clock,
    )?
    .ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is not active",
        )
    })?;
    let snapshot = read_snapshot_identity(session, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is missing",
        )
    })?;
    validate_snapshot_live_tree(session, &snapshot)?;
    let source_directory = source_directory_from_identity(session, &snapshot)?;
    let source_digest = tree_digest(&source_directory, clock)?;
    let input_directory = fs::canonicalize(input_directory).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve cache input directory",
            error,
        )
    })?;
    if snapshot.source_digest.as_deref() != Some(&source_digest)
        || input_directory != source_directory
        || tree_digest(&input_directory, clock)? != source_digest
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cache inputs do not match instruction sources",
        ));
    }
    let identity = new_epoch(session)?;
    let cache_key = read_generation_key_locked(session, clock)?;
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    write_active(
        &transaction,
        &ActiveGeneration {
            preparation: Some(Preparation {
                identity: identity.clone(),
                source_digest,
                cache_key,
                cache_config,
                work: PreparationWork::Restore {
                    outcome: RestoreOutcome::Pending,
                },
            }),
        },
    )?;
    Ok(identity)
}

/// Reads the persisted source identity without accepting malformed records.
fn read_snapshot_identity(
    session: &Path,
    clock: &dyn Clock,
) -> Result<Option<SnapshotIdentity>, AppError> {
    let transaction = FileTransaction::open(&session.join(SNAPSHOT), clock)?;
    read_snapshot_record(&transaction)
}

/// Validates the existing source identity under its retained record lock without reading live sources.
fn read_snapshot_record(
    transaction: &FileTransaction<'_>,
) -> Result<Option<SnapshotIdentity>, AppError> {
    let Some(bytes) = transaction.read_bytes()? else {
        return Ok(None);
    };
    let value: SnapshotIdentity = serde_json::from_slice(&bytes)?;
    validate_snapshot_record(&value)?;
    Ok(Some(value))
}

/// Validates the persisted snapshot record without consulting materialized sources.
fn validate_snapshot_record(value: &SnapshotIdentity) -> Result<(), AppError> {
    if value.schema_version != 4
        || value.identity.is_some() != value.source_digest.is_some()
        || value.identity.is_some() != value.snapshot_digest.is_some()
        || value.identity.is_some() != value.source_revision_id.is_some()
        || value.identity.is_some() != value.source_relative_dir.is_some()
        || value.identity.is_none() && (!value.roots.is_empty() || value.repository_root.is_some())
        || value.identity.as_ref().is_some_and(|id| !valid_epoch(id))
        || value
            .source_digest
            .as_ref()
            .is_some_and(|digest| !valid_digest(digest))
        || value
            .snapshot_digest
            .as_ref()
            .is_some_and(|digest| !valid_digest(digest))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid instruction source identity",
        ));
    }
    if let (Some(revision_id), Some(source_relative_dir)) = (
        value.source_revision_id.as_deref(),
        value.source_relative_dir.as_deref(),
    ) {
        validate_source_revision(revision_id, source_relative_dir)?;
    }

    let mut prefixes = BTreeSet::new();
    for root in &value.roots {
        validate_source_root(root, "external", &mut prefixes)?;
    }
    if let Some(root) = &value.repository_root {
        validate_source_root(root, "review-repository", &mut prefixes)?;
    }
    Ok(())
}

/// Verifies that persisted roots exactly describe the materialized source namespaces.
fn validate_snapshot_live_tree(
    session: &Path,
    snapshot: &SnapshotIdentity,
) -> Result<(), AppError> {
    if snapshot.identity.is_none() {
        return Ok(());
    }

    let mut expected = BTreeMap::new();
    for root in snapshot.roots.iter().chain(snapshot.repository_root.iter()) {
        expected.insert(root.prefix.clone(), root.file_count);
    }
    let source = source_directory_from_identity(session, snapshot)?;
    let mut materialized = BTreeMap::new();
    for namespace in ["external", "review-repository"] {
        let namespace_path = source.join(namespace);
        let entries = match fs::read_dir(&namespace_path) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot inspect instruction source mappings",
                    error,
                )
                .into());
            }
        };
        for entry in entries {
            let entry = entry?;
            let metadata = fs::symlink_metadata(entry.path())?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Instruction source mapping is not an ordinary directory",
                ));
            }
            let name = entry.file_name().into_string().map_err(|_non_utf8| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Instruction source mapping prefix is not valid UTF-8",
                )
            })?;
            let prefix = format!("{namespace}/{name}");
            materialized.insert(prefix, count_source_files(&entry.path())?);
        }
    }

    for (prefix, expected_count) in &expected {
        let materialized_count = materialized.get(prefix).copied().unwrap_or(0);
        if *expected_count != materialized_count {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Instruction source mapping file count does not match the materialized source tree: {prefix} claims {expected_count}, found {materialized_count}"
                ),
            ));
        }
    }
    if materialized
        .keys()
        .any(|prefix| !expected.contains_key(prefix))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source mappings do not match the materialized source tree",
        ));
    }
    Ok(())
}

/// Resolves one authoritative source revision while rejecting path escapes and aliases.
fn source_directory_from_identity(
    session: &Path,
    snapshot: &SnapshotIdentity,
) -> Result<PathBuf, AppError> {
    let revision_id = snapshot.source_revision_id.as_deref().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is incomplete",
        )
    })?;
    let relative = snapshot.source_relative_dir.as_deref().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is incomplete",
        )
    })?;
    validate_source_revision(revision_id, relative)?;
    let path = session.join(relative);
    let canonical_session = fs::canonicalize(session).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve session state",
            error,
        )
    })?;
    let canonical = fs::canonicalize(&path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve active instruction source revision",
            error,
        )
    })?;
    if !canonical.starts_with(&canonical_session)
        || canonical.parent() != Some(canonical_session.join("is").as_path())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction source revision escapes session state",
        ));
    }
    Ok(canonical)
}

/// Returns the source revision identified by the current committed identity record.
pub(crate) fn required_source_directory(
    session: &Path,
    clock: &dyn Clock,
) -> Result<PathBuf, AppError> {
    let snapshot = read_snapshot_identity(session, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is missing",
        )
    })?;
    validate_snapshot_live_tree(session, &snapshot)?;
    source_directory_from_identity(session, &snapshot)
}

/// Restricts immutable source revisions to one generated child beneath `is/`.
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

/// Validates one persisted origin and records its globally unique namespace.
fn validate_source_root(
    root: &InstructionSourceRoot,
    expected_namespace: &str,
    prefixes: &mut BTreeSet<String>,
) -> Result<(), AppError> {
    let path = Path::new(&root.path);
    let components: Vec<_> = Path::new(&root.prefix).components().collect();
    if root.path.trim().is_empty()
        || !path.is_absolute()
        || root.prefix.trim().is_empty()
        || components.len() != 2
        || components
            .first()
            .and_then(|component| component.as_os_str().to_str())
            != Some(expected_namespace)
        || !components.iter().all(|component| {
            matches!(
                component,
                std::path::Component::Normal(value) if !value.is_empty()
            )
        })
        || !prefixes.insert(root.prefix.clone())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid instruction source mapping",
        ));
    }
    Ok(())
}

/// Counts materialized files beneath one validated source namespace.
fn count_source_files(root: &Path) -> Result<usize, AppError> {
    let mut count = 0_usize;
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let metadata = fs::symlink_metadata(entry.path())?;
            if metadata.file_type().is_symlink() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Instruction source mapping contains a link",
                ));
            }
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                count = count.checked_add(1).ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Too many source files",
                    )
                })?;
            } else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Instruction source mapping contains a non-file",
                ));
            }
        }
    }
    Ok(count)
}

/// Rejects incompatible preparation records before a multi-record invalidation.
pub(crate) fn validate_session_records_locked(
    session: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    read_active(&transaction)?;
    drop(transaction);
    read_snapshot_identity(session, clock)?;
    instruction_sources::validate_persisted_snapshot(session, clock)?;
    read_generation_key_locked(session, clock)?;
    instruction_sources::validate_snapshot_record_schema_at(
        &session.join(instruction_sources::SNAPSHOT_RECORD_FILE),
        clock,
    )?;
    Ok(())
}

/// Invalidates preparation while the caller owns the real session operation lock.
///
/// # Errors
///
/// Returns an error when the record cannot be published.
pub fn invalidate_locked(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    write_active(&transaction, &ActiveGeneration::invalidated())
}

/// Reports whether the session participates in coordinated preparation.
///
/// The caller holds the real session operation lock.
///
/// # Errors
///
/// Returns an error for malformed state or an unreadable record.
pub fn is_managed_locked(session: &Path, clock: &dyn Clock) -> Result<bool, AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let Some(bytes) = transaction.read_bytes()? else {
        return Ok(false);
    };
    let record: ActiveGenerationRecord = serde_json::from_slice(&bytes)?;
    ActiveGeneration::from_record(record)?;
    Ok(true)
}

/// Verifies a caller's restore identity while the real operation lock is held.
///
/// # Errors
///
/// Returns an error for malformed state or unreadable sources.
pub fn verify_preparation_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let Some(preparation) = active.preparation else {
        return Ok(false);
    };
    let snapshot = read_snapshot_identity(session, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is missing",
        )
    })?;
    validate_snapshot_live_tree(session, &snapshot)?;
    Ok(preparation.identity == expected_identity
        && tree_digest(&source_directory_from_identity(session, &snapshot)?, clock)?
            == preparation.source_digest)
}

/// Computes the exact cache payload identity after staged validation.
///
/// # Errors
///
/// Returns an error if staged artifacts are missing, unsafe, or unreadable.
pub fn staged_hit_digest(staged_root: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    hit_digest(staged_root, clock)
}

/// Binds a verified cache hit to its live artifact bytes.
///
/// The caller holds the real session operation and artifact locks and must
/// roll back the cache swap if this operation fails.
///
/// # Errors
///
/// Returns an error if the identity, key, staged digest, or live files differ.
pub fn record_hit_locked(
    session: &Path,
    expected_identity: &str,
    expected_key: &str,
    staged_digest: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let mut active = read_active(&transaction)?;
    let Some(preparation) = active.preparation.as_mut() else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Cache hit does not match the active preparation",
        ));
    };
    if preparation.identity != expected_identity
        || preparation.cache_key.as_deref() != Some(expected_key)
        || !matches!(
            preparation.work,
            PreparationWork::Restore {
                outcome: RestoreOutcome::Pending
            }
        )
        || !valid_digest(staged_digest)
        || preparation.source_digest
            != tree_digest(&required_source_directory(session, clock)?, clock)?
        || hit_digest(session, clock)? != staged_digest
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Cache hit does not match the active preparation",
        ));
    }
    preparation.work = PreparationWork::Restore {
        outcome: RestoreOutcome::Hit {
            receipt: staged_digest.to_owned(),
        },
    };
    write_active(&transaction, &active)
}

/// Confirms a missed restore only while its exact preparation remains pending.
///
/// # Errors
///
/// Returns an error when the preparation is stale, its sources changed, or the
/// restore is not still pending.
pub fn record_confirmed_miss_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let mut active = read_active(&transaction)?;
    let Some(preparation) = active
        .preparation
        .as_mut()
        .filter(|preparation| preparation.identity == expected_identity)
    else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation identity is not active",
        ));
    };
    if preparation.source_digest != tree_digest(&required_source_directory(session, clock)?, clock)?
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation sources changed",
        ));
    }
    if !matches!(
        preparation.work,
        PreparationWork::Restore {
            outcome: RestoreOutcome::Pending
        }
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Restore is not pending",
        ));
    }
    preparation.work = PreparationWork::Restore {
        outcome: RestoreOutcome::ConfirmedMiss,
    };
    write_active(&transaction, &active)
}

/// Reports whether the active identity still represents a restore operation.
///
/// # Errors
///
/// Returns an error when the active state cannot be read.
pub fn is_restore_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    Ok(active.preparation.is_some_and(|preparation| {
        preparation.identity == expected_identity
            && matches!(preparation.work, PreparationWork::Restore { .. })
    }))
}

/// Reads the durable miss and source mapping for an initial focus-area owner.
///
/// Callers retain the supplied operation lock through all work authorized by
/// the returned binding.
///
/// # Errors
///
/// Returns an error when Stage 1 is missing, incomplete, hit, stale, or has
/// already entered generation.
pub(crate) fn read_confirmed_miss_binding_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<FocusAreasMissBinding, AppError> {
    let transaction = FileTransaction::open(&lock.session().join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let preparation = active.preparation.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area preparation Stage 1 is missing",
        )
    })?;
    if !matches!(
        preparation.work,
        PreparationWork::Restore {
            outcome: RestoreOutcome::ConfirmedMiss
        }
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            if matches!(
                preparation.work,
                PreparationWork::Restore {
                    outcome: RestoreOutcome::Hit { .. }
                }
            ) {
                "Focus-area cache restore hit; initial generation is not required"
            } else if matches!(preparation.work, PreparationWork::Generation { .. }) {
                "Focus-area generation already exists; use a continuation assignment"
            } else {
                "Focus-area cache restore has not confirmed a miss"
            },
        ));
    }

    let snapshot = read_snapshot_identity(lock.session(), clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Instruction snapshot identity is missing",
        )
    })?;
    if snapshot.source_digest.as_deref() != Some(preparation.source_digest.as_str())
        || snapshot.identity.is_none()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Instruction snapshot does not match the active preparation",
        ));
    }
    validate_snapshot_live_tree(lock.session(), &snapshot)?;
    let source_directory = source_directory_from_identity(lock.session(), &snapshot)?;
    let live_digest = tree_digest(&source_directory, clock)?;
    if live_digest != preparation.source_digest {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Instruction snapshot sources changed",
        ));
    }
    Ok(FocusAreasMissBinding {
        preparation_identity: preparation.identity,
        source_directory: path_text(&source_directory)?.to_owned(),
        roots: snapshot.roots,
        repository_root: snapshot.repository_root,
    })
}

/// Checks whether the active preparation has the exact verified live artifacts.
///
/// The caller holds the real session operation and artifact locks.
///
/// # Errors
///
/// Returns an error for malformed state or unreadable files.
pub fn verify_ready_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let Some(preparation) = active.preparation else {
        return Ok(false);
    };
    if preparation.identity != expected_identity {
        return Ok(false);
    }
    if tree_digest(&required_source_directory(session, clock)?, clock)? != preparation.source_digest
    {
        return Ok(false);
    }
    match preparation.work {
        PreparationWork::Generation {
            receipt: Some(receipt),
            ..
        } => {
            if !outputs_present(session, &OUTPUTS)? {
                return Ok(false);
            }
            Ok(publication_digest_split(
                &required_source_directory(session, clock)?,
                session,
                clock,
            )? == receipt)
        }
        PreparationWork::Restore {
            outcome: RestoreOutcome::Hit { receipt },
        } => {
            if !outputs_present(session, &HIT_OUTPUTS)? {
                return Ok(false);
            }
            Ok(hit_digest(session, clock)? == receipt)
        }
        _ => Ok(false),
    }
}

/// Verifies that ready artifacts represent complete, authoritative preparation.
///
/// Cache restores are complete by construction. Locally published generations
/// additionally require finalized, non-degraded expansion.
///
/// # Errors
///
/// Returns an error for malformed records, missing manifests, or degraded expansion.
pub(crate) fn verify_complete_ready_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let active = {
        let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
        read_active(&transaction)?
    };
    let Some(preparation) = active.preparation else {
        return Ok(false);
    };
    if preparation.identity != expected_identity {
        return Ok(false);
    }
    if matches!(&preparation.work, PreparationWork::Generation { .. }) {
        let expansion = crate::focus_area_expansion::read_locked_split(
            &required_source_directory(session, clock)?,
            session,
            clock,
            true,
        )?;
        if !expansion.is_complete() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Focus-area expansion is degraded; incomplete guidance cannot authorize reapproval",
            ));
        }
    }
    verify_ready_locked(session, expected_identity, clock)
}

/// Clears failed artifact readiness without allowing a stale caller to change it.
///
/// The caller holds the real session operation lock.
///
/// # Errors
///
/// Returns whether the invalidated preparation was a verified restore hit.
///
/// Returns an error if the identity is stale or the record cannot be updated.
pub fn invalidate_ready_locked(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let mut active = read_active(&transaction)?;
    let Some(preparation) = active
        .preparation
        .as_mut()
        .filter(|value| value.identity == expected_identity)
    else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation identity is not active",
        ));
    };
    let was_restore_hit = matches!(
        preparation.work,
        PreparationWork::Restore {
            outcome: RestoreOutcome::Hit { .. }
        }
    );
    match &mut preparation.work {
        PreparationWork::Restore {
            outcome: outcome @ RestoreOutcome::Hit { .. },
        } => *outcome = RestoreOutcome::Pending,
        PreparationWork::Restore { .. } => {}
        PreparationWork::Generation { receipt, .. } => {
            *receipt = None;
        }
    }
    write_active(&transaction, &active)?;
    Ok(was_restore_hit)
}

/// Starts a private preparation from an exact copy of the current sources.
///
/// # Errors
///
/// Returns an error if the session, source snapshot, or publication fails.
#[inline]
pub fn begin(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<Generation, AppError> {
    begin_inner(session, expected_identity, clock)
}

/// Holds one operation lock across preparation lookup and generation creation.
fn begin_inner(
    session: &Path,
    expected_identity: &str,
    clock: &dyn Clock,
) -> Result<Generation, AppError> {
    let lock = OperationLock::exclusive(session, clock)?;
    let session = lock.session();
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let Some(preparation) = active.preparation else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation identity is not active",
        ));
    };
    if preparation.identity != expected_identity {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation identity is not active",
        ));
    }
    if matches!(&preparation.work, PreparationWork::Generation { .. }) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation generation is already active",
        ));
    }
    if !matches!(
        &preparation.work,
        PreparationWork::Restore {
            outcome: RestoreOutcome::ConfirmedMiss
        }
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Preparation has not durably confirmed a cache miss",
        ));
    }
    let snapshot = read_snapshot_identity(session, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Instruction snapshot identity is missing",
        )
    })?;
    if snapshot.identity.is_none()
        || snapshot.source_digest.as_deref() != Some(preparation.source_digest.as_str())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Instruction snapshot does not match the active preparation",
        ));
    }
    validate_snapshot_live_tree(session, &snapshot)?;
    let source = source_directory_from_identity(session, &snapshot)?;
    let before = tree_digest(&source, clock)?;
    if preparation.source_digest != before {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation sources changed",
        ));
    }
    let root = session.join(GENERATIONS);
    ensure_directory(&root)?;
    let (id, generation) = allocate(&root, "generation")?;
    (|| {
        let (_, snapshot_bytes) = active_snapshot_locked(&lock, clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Instruction snapshot identity is not active",
            )
        })?;
        // The operation lock protects the source until these private copies are complete.
        copy_tree(&source, &generation.join("instruction-set-source"), clock)?;
        copy_tree(&source, &generation.join("instruction-set-raw"), clock)?;
        FileTransaction::open(
            &generation.join(instruction_sources::SNAPSHOT_RECORD_FILE),
            clock,
        )?
        .write_bytes(&snapshot_bytes)?;
        let state = ActiveGeneration {
            preparation: Some(Preparation {
                identity: preparation.identity,
                source_digest: before,
                cache_key: preparation.cache_key,
                cache_config: preparation.cache_config,
                work: PreparationWork::Generation {
                    id: id.clone(),
                    receipt: None,
                },
            }),
        };
        write_active(&transaction, &state)?;
        Ok(Generation {
            generation_id: id,
            session_state: path_text(&generation)?.to_owned(),
        })
    })()
}

/// Validates the generation-local snapshot against the locked session identity.
///
/// Callers must retain the real session operation lock across this check and
/// every dependent continuation decision.
///
/// # Errors
///
/// Returns an error if the local record is missing, malformed, or stale.
pub(crate) fn validate_generation_snapshot_locked(
    lock: &OperationLock,
    preparation_state: &Path,
    clock: &dyn Clock,
) -> Result<instruction_sources::InstructionSourceSnapshot, AppError> {
    let path = preparation_state.join(instruction_sources::SNAPSHOT_RECORD_FILE);
    let (snapshot, _) = validated_snapshot_record_locked(lock, &path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot identity is not active",
        )
    })?;
    Ok(snapshot)
}

/// Publishes the active generation persisted in the session.
///
/// # Errors
///
/// Returns an error if no active generation exists or publication fails.
#[inline]
pub fn publish_active(session: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    publish_inner(session, None, clock)
}

/// Publishes a fully validated active generation under the real session lock.
///
/// # Errors
///
/// Returns an error for stale generations, changed sources, invalid artifacts,
/// or a failed publication transaction.
#[inline]
pub fn publish(session: &Path, generation_id: &str, clock: &dyn Clock) -> Result<Value, AppError> {
    publish_inner(session, Some(generation_id), clock)
}

/// Reopens the active unpublished generation after late referral discovery.
///
/// The real-session operation lock is retained across active-state validation and
/// the transition in the private generation. The generation operation lock is
/// acquired second, matching publication's lock order, so an old worker cannot
/// look up a generation, unlock, and mutate a replacement.
///
/// # Errors
///
/// Returns a stale-generation error for a missing, changed, or published
/// generation, and an invalid-input error for a missing, malformed, or open
/// expansion manifest.
pub fn reopen_expansion(
    session: &Path,
    expected_generation_id: Option<&str>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let lock = OperationLock::exclusive(session, clock)?;
    let session = lock.session();
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let (generation_id, preparation_state) = match active.preparation {
        Some(Preparation {
            work: PreparationWork::Generation { id, receipt: None },
            ..
        }) if expected_generation_id.is_none_or(|expected| id == expected) => {
            let preparation_state = session.join(GENERATIONS).join(&id);
            (id, preparation_state)
        }
        _ => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation generation is not active or has already been published",
            ));
        }
    };
    let root = session.join(GENERATIONS);
    match fs::symlink_metadata(&root) {
        Ok(metadata) if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Preparation generation container must not be a link",
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation generation container is missing",
            ));
        }
        Err(error) => {
            return Err(caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect preparation generation container",
                error,
            )
            .into());
        }
    }
    match fs::symlink_metadata(&preparation_state) {
        Ok(metadata) if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Preparation directory must not be a link",
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Active preparation generation directory is missing",
            ));
        }
        Err(error) => {
            return Err(caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect active preparation generation directory",
                error,
            )
            .into());
        }
    }
    let _generation_operation = ResourceLock::open_existing_parent(
        &preparation_state.join(OPERATION_LOCK),
        LockMode::Exclusive,
        clock,
    )?;
    let summary = crate::focus_area_expansion::reopen_locked(&preparation_state, clock)?;
    let reference_count = summary.get("referenceCount").ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Expansion reopen summary is missing referenceCount",
        )
    })?;
    Ok(json!({
        "generationId": generation_id,
        "preparationState": path_text(&fs::canonicalize(preparation_state)?)?,
        "state": "Unknown",
        "referenceCount": reference_count
    }))
}

/// Holds one operation lock across generation lookup and atomic publication.
#[expect(
    clippy::create_dir,
    reason = "The backup must be new inside a private staging directory"
)]
fn publish_inner(
    session: &Path,
    expected_generation_id: Option<&str>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let lock = OperationLock::exclusive(session, clock)?;
    let session = lock.session();
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let mut active = read_active(&transaction)?;
    let (generation_id, expected_source) = match &active.preparation {
        Some(Preparation {
            source_digest,
            work: PreparationWork::Generation { id, .. },
            ..
        }) if expected_generation_id
            .is_none_or(|expected| valid_id(expected) && id == expected) =>
        {
            (id.as_str(), source_digest.as_str())
        }
        _ => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation generation is not active",
            ));
        }
    };
    let root = session.join(GENERATIONS);
    ensure_existing_directory(&root)?;
    let generation = root.join(generation_id);
    ensure_existing_directory(&generation)?;
    let _generation_operation = ResourceLock::open_existing_parent(
        &generation.join(OPERATION_LOCK),
        LockMode::Exclusive,
        clock,
    )?;
    let _generation_artifacts = ResourceLock::open_existing_parent(
        &generation.join("focus-areas"),
        LockMode::Exclusive,
        clock,
    )?;
    let _real_artifacts = ResourceLock::open_existing_parent(
        &session.join("focus-areas"),
        LockMode::Exclusive,
        clock,
    )?;
    // Stage 3 applies to verified empty maps too, so every publication requires
    // the durable semantic verdict rather than inferring coverage from structure.
    let verified_outputs =
        focus_area_verify::verify_publication(&generation, generation_id, clock)?;
    let active_source = required_source_directory(session, clock)?;
    if tree_digest(&active_source, clock)? != expected_source
        || tree_digest(&generation.join("instruction-set-source"), clock)? != expected_source
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation sources changed",
        ));
    }
    let (_, stage) = allocate(session, ".focus-area-publication")?;
    let mut rollback_failed = false;
    let prepared: Result<(String, Value), AppError> = (|| {
        for name in OUTPUTS {
            copy_entry(&generation.join(name), &stage.join(name), clock)?;
        }
        if assembled_outputs_digest(&stage, &stage.join("focus-area-map.json"), clock)?
            != verified_outputs
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Scope verification outputsSha256 does not match the assembled outputs",
            ));
        }
        let staged = publication_digest_split(&active_source, &stage, clock)?;
        if publication_digest_split(
            &generation.join("instruction-set-source"),
            &generation,
            clock,
        )? != staged
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Preparation changed during staging",
            ));
        }
        validate_staged(&active_source, &stage, clock)?;
        if publication_digest_split(&active_source, &stage, clock)? != staged
            || publication_digest_split(
                &generation.join("instruction-set-source"),
                &generation,
                clock,
            )? != staged
            || tree_digest(&active_source, clock)? != expected_source
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Preparation changed during validation",
            ));
        }
        // Build the owned response before mutating `active` so `generation_id` stays borrowed until here.
        let response = json!({"status":"Published","generationId":generation_id});
        Ok((staged, response))
    })();
    let (staged, response) = prepared?;
    active.set_generation_receipt(None)?;
    write_active(&transaction, &active)?;
    let backup = stage.join("backup");
    fs::create_dir(&backup)?;
    swap_with(
        &FilesystemSwap { clock },
        session,
        &stage,
        &backup,
        &mut rollback_failed,
        || {
            active.set_generation_receipt(Some(staged.clone()))?;
            write_active(&transaction, &active)
        },
    )?;
    Ok(response)
}

/// Reads an active generation while the caller retains the session operation lock.
pub(crate) fn read_active_generation_locked(
    lock: &OperationLock,
    clock: &dyn Clock,
) -> Result<ActiveGenerationBinding, AppError> {
    let session = lock.session();
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let Some(Preparation {
        identity,
        work: PreparationWork::Generation { id, .. },
        ..
    }) = active.preparation
    else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Preparation generation is not active",
        ));
    };
    let preparation_state =
        fs::canonicalize(session.join(GENERATIONS).join(&id)).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Cannot resolve the active preparation generation directory",
                error,
            )
        })?;
    Ok(ActiveGenerationBinding {
        preparation_identity: identity,
        generation_id: id,
        preparation_state,
    })
}

/// Validates that one directory is the generation currently owned by the session.
pub(crate) fn validate_active_generation_locked(
    lock: &OperationLock,
    preparation_state: &Path,
    clock: &dyn Clock,
) -> Result<ActiveGenerationBinding, AppError> {
    let preparation_state = fs::canonicalize(preparation_state).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve preparation generation directory",
            error,
        )
    })?;
    let active = read_active_generation_locked(lock, clock)?;
    if active.preparation_state != preparation_state {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation state does not match the active focus-area generation",
        ));
    }
    Ok(active)
}

/// Checks a published receipt while operation and artifact locks are held.
///
/// # Errors
///
/// Returns an error for malformed records or unreadable source or artifact data.
pub fn validate_published_locked(
    session: &Path,
    input_directory: &Path,
    expected_key: &str,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let Some(Preparation {
        source_digest: source,
        cache_key,
        work:
            PreparationWork::Generation {
                receipt: Some(receipt),
                ..
            },
        ..
    }) = &active.preparation
    else {
        return Ok(false);
    };
    if cache_key.as_deref() != Some(expected_key)
        || tree_digest(&required_source_directory(session, clock)?, clock)? != *source
        || tree_digest(input_directory, clock)? != *source
    {
        return Ok(false);
    }
    Ok(
        publication_digest_split(&required_source_directory(session, clock)?, session, clock)?
            == *receipt,
    )
}

/// Validates the staged manifest, map, and exact renderer output.
fn validate_staged(
    source_root: &Path,
    output_root: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let sources =
        SourceSnapshot::read_split(source_root, &output_root.join("instruction-set-raw"), clock)?;
    let expansion = required_bytes(&output_root.join("focus-area-expansion-status.json"), clock)?;
    let expansion = Expansion::parse(&expansion, &sources, true)?;
    let map = required_bytes(&output_root.join("focus-area-map.json"), clock)?;
    let map = CompleteMap::parse(&map, &sources, &expansion)?;
    let documents = map.render(&sources)?;
    let mut actual = BTreeMap::new();
    collect_files(
        output_root,
        &output_root.join("focus-areas"),
        clock,
        &mut actual,
    )?;
    actual.insert(
        "instruction-set-categories.md".to_owned(),
        required_bytes(&output_root.join("instruction-set-categories.md"), clock)?,
    );
    if documents.len() != actual.len()
        || documents.iter().any(|(path, text)| {
            actual
                .get(path)
                .is_none_or(|bytes| bytes != text.as_bytes())
        })
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Published documents do not match the validated map",
        ));
    }
    Ok(())
}

/// Reads and validates the current fencing record.
fn read_active(transaction: &FileTransaction<'_>) -> Result<ActiveGeneration, AppError> {
    let Some(bytes) = transaction.read_bytes()? else {
        return Ok(ActiveGeneration::invalidated());
    };
    let value: ActiveGenerationRecord = serde_json::from_slice(&bytes)?;
    ActiveGeneration::from_record(value)
}

/// Publishes an internally consistent fencing record.
fn write_active(
    transaction: &FileTransaction<'_>,
    value: &ActiveGeneration,
) -> Result<(), AppError> {
    // Refuse to replace an incompatible stored record, even when invalidating it.
    read_active(transaction)?;
    transaction.write_bytes(&serde_json::to_vec(&value.to_record())?)
}

/// Identifies source and output files by logical spelling, kind, and bytes.
fn publication_digest_split(
    source_root: &Path,
    output_root: &Path,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let mut entries = BTreeMap::new();
    collect_named_entry(
        source_root,
        source_root,
        "instruction-set-source",
        clock,
        &mut entries,
    )?;
    for name in OUTPUTS {
        collect_entry(output_root, &output_root.join(name), clock, &mut entries)?;
    }
    Ok(bytes_hash(&serde_json::to_vec(&entries)?).to_ascii_lowercase())
}

/// Binds the complete map and rendered documents to one semantic scope verdict.
pub(crate) fn assembled_outputs_digest(
    root: &Path,
    map_path: &Path,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let map_sha256 = bytes_hash(&required_bytes(map_path, clock)?).to_ascii_lowercase();
    assembled_outputs_digest_from_map_sha256(root, &map_sha256, clock)
}

/// Binds an already-read map and the complete rendered output tree.
pub(crate) fn assembled_outputs_digest_from_map_sha256(
    root: &Path,
    map_sha256: &str,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let mut entries = BTreeMap::new();
    entries.insert(
        "focus-area-map.json".to_owned(),
        format!("file:{map_sha256}"),
    );
    for name in ASSEMBLED_RENDERED_OUTPUTS {
        collect_entry(root, &root.join(name), clock, &mut entries)?;
    }
    Ok(bytes_hash(&serde_json::to_vec(&entries)?).to_ascii_lowercase())
}

/// Identifies exactly the reusable outputs without requiring preparation records.
fn hit_digest(root: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let mut entries = BTreeMap::new();
    for name in HIT_OUTPUTS {
        collect_entry(root, &root.join(name), clock, &mut entries)?;
    }
    Ok(bytes_hash(&serde_json::to_vec(&entries)?).to_ascii_lowercase())
}

/// Treats a missing output as an unready preparation rather than valid coverage.
fn outputs_present(root: &Path, outputs: &[&str]) -> Result<bool, AppError> {
    for name in outputs {
        match fs::symlink_metadata(root.join(name)) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

/// Identifies a source tree without depending on its absolute location.
fn tree_digest(path: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    ensure_existing_directory(path)?;
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(path)? {
        collect_entry(path, &entry?.path(), clock, &mut entries)?;
    }
    Ok(bytes_hash(&serde_json::to_vec(&entries)?).to_ascii_lowercase())
}

/// Records files and directories without following links.
fn collect_entry(
    root: &Path,
    path: &Path,
    clock: &dyn Clock,
    entries: &mut BTreeMap<String, String>,
) -> Result<(), AppError> {
    let metadata = fs::symlink_metadata(path)?;
    let relative = path.strip_prefix(root).map_err(|_error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid artifact path",
        )
    })?;
    let name = relative_name(relative)?;
    if metadata.file_type().is_symlink() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation trees must not contain links",
        ));
    }
    if metadata.is_dir() {
        entries.insert(name, "directory".to_owned());
        for entry in fs::read_dir(path)? {
            collect_entry(root, &entry?.path(), clock, entries)?;
        }
    } else if metadata.is_file() {
        let bytes = required_bytes(path, clock)?;
        entries.insert(
            name,
            format!("file:{}", bytes_hash(&bytes).to_ascii_lowercase()),
        );
    } else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation entries must be files or directories",
        ));
    }
    Ok(())
}

/// Records one tree beneath an explicit logical root name.
fn collect_named_entry(
    root: &Path,
    path: &Path,
    logical_root: &str,
    clock: &dyn Clock,
    entries: &mut BTreeMap<String, String>,
) -> Result<(), AppError> {
    let metadata = fs::symlink_metadata(path)?;
    let relative = path.strip_prefix(root).map_err(|_error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid artifact path",
        )
    })?;
    let name = if relative.as_os_str().is_empty() {
        logical_root.to_owned()
    } else {
        format!("{logical_root}/{}", relative_name(relative)?)
    };
    if metadata.file_type().is_symlink() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation trees must not contain links",
        ));
    }
    if metadata.is_dir() {
        entries.insert(name, "directory".to_owned());
        for entry in fs::read_dir(path)? {
            collect_named_entry(root, &entry?.path(), logical_root, clock, entries)?;
        }
    } else if metadata.is_file() {
        let bytes = required_bytes(path, clock)?;
        entries.insert(
            name,
            format!("file:{}", bytes_hash(&bytes).to_ascii_lowercase()),
        );
    } else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation entries must be files or directories",
        ));
    }
    Ok(())
}

/// Collects renderer documents by their relative paths.
fn collect_files(
    root: &Path,
    path: &Path,
    clock: &dyn Clock,
    entries: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), AppError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation trees must not contain links",
        ));
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            collect_files(root, &entry?.path(), clock, entries)?;
        }
    } else if metadata.is_file() {
        let name = relative_name(path.strip_prefix(root).map_err(|_error| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid document path",
            )
        })?)?;
        entries.insert(name, required_bytes(path, clock)?);
    } else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid document entry",
        ));
    }
    Ok(())
}

/// Copies a complete source tree without following links.
#[expect(
    clippy::create_dir,
    reason = "Copies must not reuse a pre-existing directory"
)]
fn copy_tree(source: &Path, destination: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    ensure_existing_directory(source)?;
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        copy_entry(&entry.path(), &destination.join(entry.file_name()), clock)?;
    }
    Ok(())
}

/// Copies one file or directory into a private staging tree.
fn copy_entry(source: &Path, destination: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation trees must not contain links",
        ));
    }
    if metadata.is_dir() {
        copy_tree(source, destination, clock)
    } else if metadata.is_file() {
        fs::write(destination, required_bytes(source, clock)?)?;
        Ok(())
    } else {
        Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation entries must be files or directories",
        ))
    }
}

/// Reads a required file with the runtime's shared-reader behavior.
fn required_bytes(path: &Path, clock: &dyn Clock) -> Result<Vec<u8>, AppError> {
    read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Missing {}", path.display()),
        )
    })
}

/// Rejects redirected or non-directory session roots.
fn canonical_session(path: &Path) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Session path must be absolute",
        ));
    }
    require_existing_directory(path)?;
    let path = fs::canonicalize(path)?;
    ensure_existing_directory(&path)?;
    Ok(path)
}

/// Creates or validates the private generation container.
#[expect(
    clippy::create_dir,
    reason = "An existing container must be checked instead of silently reused"
)]
fn ensure_directory(path: &Path) -> Result<(), AppError> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => ensure_existing_directory(path),
        Err(error) => Err(error.into()),
    }
}

/// Refuses links and other entries where a directory is required.
fn ensure_existing_directory(path: &Path) -> Result<(), AppError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation directory must not be a link",
        ));
    }
    Ok(())
}

/// Creates a unique directory without reusing another attempt's files.
#[expect(
    clippy::create_dir,
    reason = "A collision must never reuse another generation's directory"
)]
fn allocate(parent: &Path, prefix: &str) -> Result<(String, PathBuf), AppError> {
    loop {
        let id = format!("{prefix}-{}", Uuid::new_v4());
        let path = parent.join(&id);
        match fs::create_dir(&path) {
            Ok(()) => return Ok((id, path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Reserves an identity permanently so process restarts cannot reuse it.
fn new_epoch(session: &Path) -> Result<String, AppError> {
    let root = session.join(GENERATIONS);
    ensure_directory(&root)?;
    let (identity, _) = allocate(&root, "epoch")?;
    Ok(identity)
}

/// Checks the syntax of a reserved identity.
fn valid_epoch(id: &str) -> bool {
    id.starts_with("epoch-")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase() || byte == b'-')
}

/// Restricts generation identifiers to generated single path components.
fn valid_id(id: &str) -> bool {
    id.starts_with("generation-")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase() || byte == b'-')
}

/// Rejects malformed stored hash values.
fn valid_digest(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Requires stable Unicode spelling for serialized paths.
fn path_text(path: &Path) -> Result<&str, AppError> {
    path.to_str().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation path is not Unicode",
        )
    })
}

/// Preserves path component boundaries on case-sensitive and case-insensitive filesystems.
fn relative_name(path: &Path) -> Result<String, AppError> {
    path.components()
        .map(|component| {
            let name = path_text(Path::new(component.as_os_str()))?;
            if name.contains('\\') {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Preparation path contains an ambiguous separator",
                ));
            }
            Ok(name)
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|components| components.join("/"))
}

/// Supplies filesystem effects to the same swap logic used in fault tests.
trait Swap {
    fn exists(&self, path: &Path) -> Result<bool, AppError>;
    fn rename(&self, from: &Path, to: &Path) -> Result<(), AppError>;
}

/// Applies the generation swap to real files.
struct FilesystemSwap<'a> {
    clock: &'a dyn Clock,
}

impl Swap for FilesystemSwap<'_> {
    fn exists(&self, path: &Path) -> Result<bool, AppError> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Publication destination must not be a link",
            )),
            Ok(_) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), AppError> {
        // Access-denied retries are specific to directory handles; file moves
        // retain the existing narrow filesystem transaction behavior.
        if fs::symlink_metadata(from)?.is_dir() {
            rename_directory(from, to, self.clock)
        } else {
            retry_contention(self.clock, || fs::rename(from, to))
        }
    }
}

/// Swaps every output, rolling back failures including receipt publication.
fn swap_with(
    io: &impl Swap,
    session: &Path,
    stage: &Path,
    backup: &Path,
    rollback_failed: &mut bool,
    publish_receipt: impl FnOnce() -> Result<(), AppError>,
) -> Result<(), AppError> {
    let mut moved = Vec::new();
    let mut installed = Vec::new();
    let result = (|| {
        for name in OUTPUTS {
            let destination = session.join(name);
            if io.exists(&destination)? {
                io.rename(&destination, &backup.join(name))?;
                moved.push(name);
            }
            io.rename(&stage.join(name), &destination)?;
            installed.push(name);
        }
        publish_receipt()
    })();
    let Err(error) = result else { return Ok(()) };
    let mut occupied = BTreeSet::new();
    for name in installed.iter().rev() {
        if io.rename(&session.join(name), &stage.join(name)).is_err() {
            *rollback_failed = true;
            occupied.insert(*name);
        }
    }
    for name in moved.iter().rev() {
        if occupied.contains(name) {
            continue;
        }
        *rollback_failed |= io.rename(&backup.join(name), &session.join(name)).is_err();
    }
    if *rollback_failed {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Publication failed: {error}; rollback incomplete; backups remain at {}",
                backup.display()
            ),
        ));
    }
    Err(error)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use ohno::AppError;
    use serde_json::{Value, from_value, json, to_value, to_vec};
    use ss_ai_runtime::fail;

    use super::{ActiveGeneration, ActiveGenerationRecord, OUTPUTS, Swap, allocate, swap_with};

    #[test]
    fn generation_records_preserve_wire_shape_and_reject_incoherent_states() {
        let digest = "a".repeat(64);
        for mask in 0..256 {
            let present = |bit| mask & (1 << bit) != 0;
            let restore_hit = present(6) && present(7);
            let record = json!({
                "schemaVersion": 3,
                "preparationIdentity": present(0).then_some("epoch-1"),
                "generationId": present(1).then_some("generation-1"),
                "restoreStatus": present(6).then_some(if restore_hit { "hit" } else { "pending" }),
                "sourceDigest": present(2).then_some(&digest),
                "cacheKey": present(3).then_some(&digest),
                "cacheConfig": Value::Null,
                "receipt": present(4).then_some(&digest),
                "hitReceipt": present(5).then_some(&digest),
            });
            // The persisted optional-field combinations require preparation identity
            // and source digest together. Other work requires preparation; a
            // generation and restore status are mutually exclusive, while a hit
            // receipt is present only for a hit restore. Accepted records retain
            // their flat JSON and bytes.
            let expected = present(0) == present(2)
                && (present(0)
                    || !(present(1) || present(3) || present(4) || present(5) || present(6)))
                && (!present(0) || (present(1) != present(6)))
                && (present(1) || !present(4))
                && (!present(1) || !present(5))
                && (present(5) == restore_hit);
            let wire: ActiveGenerationRecord = from_value(record.clone()).unwrap();
            let wire_bytes = to_vec(&wire).unwrap();
            let active = ActiveGeneration::from_record(wire);
            assert_eq!(active.is_ok(), expected, "record: {record}");
            if let Ok(active) = active {
                let serialized_record = active.to_record();
                assert_eq!(to_vec(&serialized_record).unwrap(), wire_bytes);
                let serialized = to_value(serialized_record).unwrap();
                assert_eq!(serialized, record);
            }
        }

        let mut record = json!({"schemaVersion":3,"preparationIdentity":"epoch-1",
            "generationId":null,"restoreStatus":"pending","sourceDigest":digest,
            "cacheKey":null,"cacheConfig":null,"receipt":null,"hitReceipt":null});
        for (field, invalid) in [
            ("schemaVersion", json!(2)),
            ("preparationIdentity", json!("bad")),
            ("generationId", json!("bad")),
            ("sourceDigest", json!("bad")),
            ("cacheKey", json!("bad")),
            ("receipt", json!("bad")),
            ("hitReceipt", json!("bad")),
        ] {
            let original = record.get(field).unwrap().clone();
            *record.get_mut(field).unwrap() = invalid;
            let wire: ActiveGenerationRecord = from_value(record.clone()).unwrap();
            assert!(ActiveGeneration::from_record(wire).is_err(), "{field}");
            *record.get_mut(field).unwrap() = original;
        }
        *record.get_mut("restoreStatus").unwrap() = json!("unknown");
        assert!(from_value::<ActiveGenerationRecord>(record.clone()).is_err());
        *record.get_mut("restoreStatus").unwrap() = json!("pending");
        *record.get_mut("generationId").unwrap() = json!("generation-1");
        *record.get_mut("restoreStatus").unwrap() = Value::Null;
        *record.get_mut("receipt").unwrap() = json!("bad");
        assert!(ActiveGeneration::from_record(from_value(record.clone()).unwrap()).is_err());
        *record.get_mut("generationId").unwrap() = Value::Null;
        *record.get_mut("receipt").unwrap() = Value::Null;
        *record.get_mut("restoreStatus").unwrap() = json!("hit");
        *record.get_mut("hitReceipt").unwrap() = json!("bad");
        assert!(ActiveGeneration::from_record(from_value(record.clone()).unwrap()).is_err());
        *record.get_mut("hitReceipt").unwrap() = Value::Null;
        assert!(ActiveGeneration::from_record(from_value(record.clone()).unwrap()).is_err());
        *record.get_mut("restoreStatus").unwrap() = json!("confirmedMiss");
        let root = std::env::temp_dir();
        let valid_config = json!({
            "inputDirectory": root.join("inputs"),
            "skillRoot": root.join("skill"),
            "recipePath": root.join("recipe.md"),
            "cacheDirectory": root.join("cache"),
            "generatorProfile": "profile",
            "freshnessDays": 7
        });
        *record.get_mut("cacheConfig").unwrap() = valid_config.clone();
        let wire: ActiveGenerationRecord = from_value(record.clone()).unwrap();
        let wire_bytes = to_vec(&wire).unwrap();
        let active = ActiveGeneration::from_record(wire).unwrap();
        assert_eq!(to_vec(&active.to_record()).unwrap(), wire_bytes);
        assert_eq!(to_value(active.to_record()).unwrap(), record);

        for (field, invalid) in [
            ("inputDirectory", json!("relative/inputs")),
            ("skillRoot", json!("relative/skill")),
            ("recipePath", json!("relative/recipe.md")),
            ("cacheDirectory", json!("relative/cache")),
            ("generatorProfile", json!("   ")),
            ("freshnessDays", json!(3651)),
        ] {
            let mut bad_config = valid_config.clone();
            *bad_config.get_mut(field).unwrap() = invalid;
            *record.get_mut("cacheConfig").unwrap() = bad_config;
            let wire: ActiveGenerationRecord = from_value(record.clone()).unwrap();
            assert!(ActiveGeneration::from_record(wire).is_err(), "{field}");
        }
        let mut zero_freshness = valid_config.clone();
        *zero_freshness.get_mut("freshnessDays").unwrap() = json!(0);
        *record.get_mut("cacheConfig").unwrap() = zero_freshness;
        assert!(from_value::<ActiveGenerationRecord>(record.clone()).is_err());

        let orphan_config = json!({
            "schemaVersion": 2,
            "preparationIdentity": null,
            "generationId": null,
            "sourceDigest": null,
            "cacheKey": null,
            "cacheConfig": valid_config,
            "receipt": null,
            "hitReceipt": null
        });
        assert!(
            ActiveGeneration::from_record(from_value(orphan_config).unwrap()).is_err(),
            "cacheConfig without preparation must be rejected"
        );

        *record.get_mut("cacheConfig").unwrap() = Value::Null;
        record
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), Value::Bool(true));
        assert!(from_value::<ActiveGenerationRecord>(record).is_err());
    }

    /// Simulates the filesystem while injecting one or more rename failures.
    struct FakeSwap {
        paths: RefCell<BTreeMap<PathBuf, &'static str>>,
        calls: Cell<usize>,
        failures: BTreeSet<usize>,
        replace_destinations: bool,
    }

    impl FakeSwap {
        fn new(failures: impl IntoIterator<Item = usize>) -> Self {
            let mut paths = BTreeMap::new();
            for name in OUTPUTS {
                paths.insert(Path::new("session").join(name), "old");
                paths.insert(Path::new("stage").join(name), "new");
            }
            Self {
                paths: RefCell::new(paths),
                calls: Cell::new(0),
                failures: failures.into_iter().collect(),
                replace_destinations: false,
            }
        }

        fn replacing(failures: impl IntoIterator<Item = usize>) -> Self {
            Self {
                replace_destinations: true,
                ..Self::new(failures)
            }
        }
    }

    impl Swap for FakeSwap {
        fn exists(&self, path: &Path) -> Result<bool, AppError> {
            Ok(self.paths.borrow().contains_key(path))
        }

        fn rename(&self, from: &Path, to: &Path) -> Result<(), AppError> {
            let call = self.calls.get().checked_add(1).unwrap();
            self.calls.set(call);
            if self.failures.contains(&call) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "Injected rename failure",
                ));
            }
            let mut paths = self.paths.borrow_mut();
            if paths.contains_key(to) && !self.replace_destinations {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "Unexpected simulated destination",
                ));
            }
            let Some(contents) = paths.remove(from) else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "Unexpected simulated rename",
                ));
            };
            paths.insert(to.to_owned(), contents);
            Ok(())
        }
    }

    /// Verifies the complete old set survives each swap or receipt failure.
    fn assert_rollback(io: &FakeSwap, receipt_error: bool) {
        let mut rollback_failed = false;
        let result = swap_with(
            io,
            Path::new("session"),
            Path::new("stage"),
            Path::new("backup"),
            &mut rollback_failed,
            || {
                if receipt_error {
                    Err(fail(
                        ss_ai_runtime::ErrorKind::Io,
                        "Injected receipt failure",
                    ))
                } else {
                    Ok(())
                }
            },
        );
        assert!(result.is_err());
        assert!(!rollback_failed);
        for name in OUTPUTS {
            assert_eq!(
                io.paths.borrow().get(&Path::new("session").join(name)),
                Some(&"old")
            );
            assert!(
                !io.paths
                    .borrow()
                    .contains_key(&Path::new("backup").join(name))
            );
            assert_eq!(
                io.paths.borrow().get(&Path::new("stage").join(name)),
                Some(&"new")
            );
        }
    }

    #[test]
    fn every_partial_swap_and_receipt_failure_restores_old_outputs() {
        // Each existing output requires one backup rename and one installation rename.
        for failed_call in 1..=OUTPUTS.len() * 2 {
            assert_rollback(&FakeSwap::new([failed_call]), false);
        }
        assert_rollback(&FakeSwap::new([]), true);
    }

    #[test]
    fn rollback_failure_retains_the_backup() {
        // Fail installation after the first backup, then fail its restoration.
        let io = FakeSwap::new([2, 3]);
        let mut rollback_failed = false;
        let _error = swap_with(
            &io,
            Path::new("session"),
            Path::new("stage"),
            Path::new("backup"),
            &mut rollback_failed,
            || Ok(()),
        )
        .unwrap_err();
        assert!(rollback_failed);

        assert!(
            io.paths
                .borrow()
                .contains_key(&Path::new("backup").join(OUTPUTS[0]))
        );
    }

    #[test]
    fn rollback_rename_failure_retains_the_backup_and_installed_output() {
        let io = FakeSwap::new([3, 4]);
        let mut rollback_failed = false;
        assert!(
            swap_with(
                &io,
                Path::new("session"),
                Path::new("stage"),
                Path::new("backup"),
                &mut rollback_failed,
                || Ok(()),
            )
            .is_err()
        );
        assert!(rollback_failed);
        assert_eq!(
            io.paths.borrow().get(&Path::new("backup").join(OUTPUTS[0])),
            Some(&"old")
        );
        assert_eq!(
            io.paths
                .borrow()
                .get(&Path::new("session").join(OUTPUTS[0])),
            Some(&"new")
        );
    }

    #[test]
    fn failed_vacation_preserves_installed_output_when_rename_replaces_destinations() {
        let first_rollback_call = OUTPUTS.len() * 2 + 1;
        let io = FakeSwap::replacing([first_rollback_call]);
        let mut rollback_failed = false;
        let error = swap_with(
            &io,
            Path::new("session"),
            Path::new("stage"),
            Path::new("backup"),
            &mut rollback_failed,
            || {
                Err(fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "Injected receipt failure",
                ))
            },
        )
        .unwrap_err();
        assert!(rollback_failed);
        assert!(error.to_string().contains("rollback incomplete"));
        let (last, earlier) = OUTPUTS.split_last().unwrap();
        assert_eq!(
            io.paths.borrow().get(&Path::new("session").join(last)),
            Some(&"new")
        );
        assert_eq!(
            io.paths.borrow().get(&Path::new("backup").join(last)),
            Some(&"old")
        );
        for name in earlier {
            assert_eq!(
                io.paths.borrow().get(&Path::new("session").join(name)),
                Some(&"old")
            );
        }
    }

    #[test]
    fn allocation_ignores_legacy_pid_slots() {
        let parent = tempfile::tempdir().unwrap();
        let legacy = parent
            .path()
            .join(format!("generation-{}-0", std::process::id()));
        let legacy_publication = parent
            .path()
            .join(format!(".focus-area-publication-{}-0", std::process::id()));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::create_dir_all(&legacy_publication).unwrap();

        let (id, path) = allocate(parent.path(), "generation").unwrap();
        let (_, publication) = allocate(parent.path(), ".focus-area-publication").unwrap();

        assert!(id.starts_with("generation-"));
        assert_ne!(path, legacy);
        assert_ne!(publication, legacy_publication);
        assert!(path.is_dir());
        assert!(publication.is_dir());
    }
}
