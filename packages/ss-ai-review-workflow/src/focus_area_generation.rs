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
    Clock, FileTransaction, LockMode, ResourceLock, caused_by, fail, read_bytes,
    require_existing_directory,
};
use uuid::Uuid;

use crate::focus_area_expansion::Expansion;
use crate::focus_area_map::CompleteMap;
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
const FOCUS_AREAS: &str = "fa";
const EPOCHS: &str = ".focus-area-epochs";
/// Shared session-relative lock name coordinating restore, store, validation, generation, and source snapshots.
pub(crate) const OPERATION_LOCK: &str = "focus-area-cache-operation";

/// Active preparation records persist resolved cache options alongside generation state.
const ACTIVE_GENERATION_SCHEMA_VERSION: u32 = 4;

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
    /// Canonicalizes the session directory and acquires a shared operation lock.
    pub(crate) fn shared(session: &Path, clock: &dyn Clock) -> Result<Self, AppError> {
        let session = canonical_session(session)?;
        let guard = ResourceLock::open_existing_parent(
            &session.join(OPERATION_LOCK),
            LockMode::Shared,
            clock,
        )?;
        Ok(Self {
            session,
            _guard: guard,
        })
    }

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
    source_revision_id: Option<String>,
    source_digest: Option<String>,
    cache_key: Option<String>,
    cache_config: Option<CacheConfig>,
    publication_revision_id: Option<String>,
    publication_relative_dir: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    skeleton_path: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    skeleton_sha256: Option<String>,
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
    source_revision_id: Option<&'a str>,
    source_digest: Option<&'a str>,
    cache_key: Option<&'a str>,
    cache_config: Option<&'a CacheConfig>,
    publication_revision_id: Option<&'a str>,
    publication_relative_dir: Option<&'a str>,
    skeleton_path: Option<&'a str>,
    skeleton_sha256: Option<&'a str>,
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
    Hit {
        revision_id: String,
        relative_dir: String,
        receipt: String,
    },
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
                    || self.source_revision_id.is_some()
                    || self.publication_revision_id.is_some()
                    || self.publication_relative_dir.is_some()
                    || self.skeleton_path.is_some()
                    || self.skeleton_sha256.is_some()
                    || self.receipt.is_some()
                    || self.hit_receipt.is_some())
            || self.preparation_identity.is_some()
                && (self.generation_id.is_some() == self.restore_status.is_some())
            || self.generation_id.is_none() && self.receipt.is_some()
            || self.generation_id.is_some() && self.hit_receipt.is_some()
            || self.preparation_identity.is_some() != self.source_revision_id.is_some()
            || self.publication_revision_id.is_some()
                != (self.receipt.is_some() || self.hit_receipt.is_some())
            || self.publication_relative_dir.is_some() != self.publication_revision_id.is_some()
            || (self.restore_status == Some(RestoreStatus::Hit)) != self.hit_receipt.is_some()
            || self
                .skeleton_path
                .as_deref()
                .is_some_and(|path| !Path::new(path).is_absolute())
            || self
                .skeleton_sha256
                .as_deref()
                .is_some_and(|digest| !valid_digest(digest))
            || self.skeleton_path.is_some() != self.skeleton_sha256.is_some()
            || self.skeleton_path.is_some() && self.generation_id.is_none()
            || self
                .preparation_identity
                .as_ref()
                .is_some_and(|id| !valid_epoch(id))
            || self.generation_id.as_ref().is_some_and(|id| !valid_id(id))
            || self
                .source_revision_id
                .as_deref()
                .is_some_and(|id| !valid_short_id(id))
            || self
                .publication_revision_id
                .as_deref()
                .is_some_and(|id| !valid_publication_id(id))
            || self
                .publication_relative_dir
                .as_deref()
                .zip(self.publication_revision_id.as_deref())
                .is_some_and(|(relative, revision)| relative != format!("fa/{revision}"))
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
            || self
                .generation_id
                .as_ref()
                .zip(self.publication_revision_id.as_deref())
                .is_some_and(|(_, revision)| !revision.starts_with("p-"))
            || (self.restore_status == Some(RestoreStatus::Hit)
                && self
                    .publication_revision_id
                    .as_deref()
                    .is_some_and(|revision| !revision.starts_with("c-")))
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
    source_revision_id: String,
    source_digest: String,
    cache_key: Option<String>,
    /// Cache restore binds resolved cache options for that preparation's state-backed save;
    /// a preparation bound without configuration (`None`) does not support that save path.
    cache_config: Option<CacheConfig>,
    work: PreparationWork,
}

/// A restore and a generation have mutually exclusive receipt types.
enum PreparationWork {
    Restore {
        outcome: RestoreOutcome,
    },
    Generation {
        id: String,
        skeleton: Option<SkeletonBinding>,
        publication: Option<GenerationPublication>,
    },
}

/// Identifies the immutable mechanical chapter skeleton selected for a generation.
struct SkeletonBinding {
    /// Canonical absolute write-once skeleton path.
    path: String,
    /// SHA-256 digest of the exact skeleton bytes.
    sha256: String,
}

/// The committed immutable publication selected by an active generation.
struct GenerationPublication {
    revision_id: String,
    relative_dir: String,
    receipt: String,
}

/// The committed pointer to one generation-local rendered revision.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AssemblyCurrent {
    schema_version: u32,
    revision_id: String,
    focus_area_directory: String,
    categories_path: String,
    assembled_at_utc: String,
    assembly_id: String,
    assembly_relative_dir: String,
    map_sha256: String,
    assembled_outputs_digest: String,
}

/// A generation-local record that prevents mutation after publication starts.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GenerationSeal {
    schema_version: u32,
    generation_id: String,
    sealed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    publication_revision_id: Option<String>,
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
                source_revision_id: record.source_revision_id.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid preparation generation record",
                    )
                })?,
                source_digest,
                cache_key: record.cache_key,
                cache_config: record.cache_config,
                work: match (record.generation_id, record.restore_status) {
                    (Some(id), None) => PreparationWork::Generation {
                        id,
                        skeleton: match (record.skeleton_path, record.skeleton_sha256) {
                            (None, None) => None,
                            (Some(path), Some(sha256)) => Some(SkeletonBinding { path, sha256 }),
                            _ => {
                                return Err(fail(
                                    ss_ai_runtime::ErrorKind::InvalidInput,
                                    "Invalid preparation generation record",
                                ));
                            }
                        },
                        publication: match (
                            record.publication_revision_id,
                            record.publication_relative_dir,
                            record.receipt,
                        ) {
                            (None, None, None) => None,
                            (Some(revision_id), Some(relative_dir), Some(receipt)) => {
                                Some(GenerationPublication {
                                    revision_id,
                                    relative_dir,
                                    receipt,
                                })
                            }
                            _ => {
                                return Err(fail(
                                    ss_ai_runtime::ErrorKind::InvalidInput,
                                    "Invalid preparation generation record",
                                ));
                            }
                        },
                    },
                    (None, Some(RestoreStatus::Pending)) => PreparationWork::Restore {
                        outcome: RestoreOutcome::Pending,
                    },
                    (None, Some(RestoreStatus::Hit)) => PreparationWork::Restore {
                        outcome: RestoreOutcome::Hit {
                            revision_id: record.publication_revision_id.clone().ok_or_else(
                                || {
                                    fail(
                                        ss_ai_runtime::ErrorKind::InvalidInput,
                                        "Invalid preparation generation record",
                                    )
                                },
                            )?,
                            relative_dir: record.publication_relative_dir.clone().ok_or_else(
                                || {
                                    fail(
                                        ss_ai_runtime::ErrorKind::InvalidInput,
                                        "Invalid preparation generation record",
                                    )
                                },
                            )?,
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
            source_revision_id: None,
            source_digest: None,
            cache_key: None,
            cache_config: None,
            publication_revision_id: None,
            publication_relative_dir: None,
            skeleton_path: None,
            skeleton_sha256: None,
            receipt: None,
            hit_receipt: None,
        };
        if let Some(preparation) = &self.preparation {
            record.preparation_identity = Some(&preparation.identity);
            record.source_revision_id = Some(&preparation.source_revision_id);
            record.source_digest = Some(&preparation.source_digest);
            record.cache_key = preparation.cache_key.as_deref();
            record.cache_config = preparation.cache_config.as_ref();
            match &preparation.work {
                PreparationWork::Restore { outcome } => match outcome {
                    RestoreOutcome::Pending => {
                        record.restore_status = Some(RestoreStatus::Pending);
                    }
                    RestoreOutcome::Hit {
                        revision_id,
                        relative_dir,
                        receipt,
                    } => {
                        record.restore_status = Some(RestoreStatus::Hit);
                        record.publication_revision_id = Some(revision_id);
                        record.publication_relative_dir = Some(relative_dir);
                        record.hit_receipt = Some(receipt);
                    }
                    RestoreOutcome::ConfirmedMiss => {
                        record.restore_status = Some(RestoreStatus::ConfirmedMiss);
                    }
                },
                PreparationWork::Generation {
                    id,
                    skeleton,
                    publication,
                } => {
                    record.generation_id = Some(id);
                    record.skeleton_path = skeleton.as_ref().map(|binding| binding.path.as_str());
                    record.skeleton_sha256 =
                        skeleton.as_ref().map(|binding| binding.sha256.as_str());
                    if let Some(publication) = publication {
                        record.publication_revision_id = Some(&publication.revision_id);
                        record.publication_relative_dir = Some(&publication.relative_dir);
                        record.receipt = Some(&publication.receipt);
                    }
                }
            }
        }
        record
    }

    /// Updates the publication receipt only for the active generation.
    fn set_generation_publication(
        &mut self,
        publication: Option<GenerationPublication>,
    ) -> Result<(), AppError> {
        let Some(Preparation {
            work:
                PreparationWork::Generation {
                    publication: current,
                    ..
                },
            ..
        }) = &mut self.preparation
        else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation generation is not active",
            ));
        };
        *current = publication;
        Ok(())
    }

    /// Commits the content-addressed skeleton selected for the active generation.
    fn set_generation_skeleton(
        &mut self,
        generation_id: &str,
        skeleton: SkeletonBinding,
    ) -> Result<(), AppError> {
        let Some(Preparation {
            work:
                PreparationWork::Generation {
                    id,
                    skeleton: current,
                    publication: None,
                },
            ..
        }) = &mut self.preparation
        else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation generation is not active",
            ));
        };
        if id != generation_id {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Skeleton generationId does not match the active generation",
            ));
        }
        if current.as_ref().is_some_and(|existing| {
            existing.path != skeleton.path || existing.sha256 != skeleton.sha256
        }) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Active generation already binds a different skeleton",
            ));
        }
        *current = Some(skeleton);
        Ok(())
    }

    /// Invalidates a skeleton whose expansion authority is about to reopen.
    fn clear_generation_skeleton(&mut self, generation_id: &str) -> Result<(), AppError> {
        let Some(Preparation {
            work:
                PreparationWork::Generation {
                    id,
                    skeleton,
                    publication: None,
                },
            ..
        }) = &mut self.preparation
        else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation generation is not active",
            ));
        };
        if id != generation_id {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Skeleton generationId does not match the active generation",
            ));
        }
        *skeleton = None;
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

/// Commits one immutable generated skeleton as the active generation's authority.
pub(crate) fn record_active_skeleton_locked(
    lock: &OperationLock,
    preparation_state: &Path,
    skeleton_path: &str,
    skeleton_sha256: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    if !valid_digest(skeleton_sha256) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid focus-area skeleton digest",
        ));
    }
    let preparation_state = fs::canonicalize(preparation_state)?;
    let skeleton_path = fs::canonicalize(skeleton_path)?;
    let skeletons = fs::canonicalize(preparation_state.join("skeletons"))?;
    if !skeleton_path.starts_with(&skeletons) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area skeleton escapes its generation",
        ));
    }
    let expected_digest = bytes_hash(&read_bytes(&skeleton_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area skeleton disappeared",
        )
    })?)
    .to_ascii_lowercase();
    if expected_digest != skeleton_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area skeleton digest does not match",
        ));
    }
    let generation_id = preparation_state
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid preparation generation path",
            )
        })?;
    let transaction = FileTransaction::open(&lock.session().join(ACTIVE), clock)?;
    let mut active = read_active(&transaction)?;
    active.set_generation_skeleton(
        generation_id,
        SkeletonBinding {
            path: path_text(&skeleton_path)?.to_owned(),
            sha256: skeleton_sha256.to_owned(),
        },
    )?;
    write_active(&transaction, &active)
}

/// Resolves the immutable skeleton bound to one active generation.
pub(crate) fn active_skeleton_locked(
    lock: &OperationLock,
    preparation_state: &Path,
    clock: &dyn Clock,
) -> Result<(PathBuf, String), AppError> {
    active_skeleton_if_present_locked(lock, preparation_state, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Active focus-area generation does not bind a skeleton",
        )
    })
}

/// Resolves the immutable skeleton when the active generation already binds one.
pub(crate) fn active_skeleton_if_present_locked(
    lock: &OperationLock,
    preparation_state: &Path,
    clock: &dyn Clock,
) -> Result<Option<(PathBuf, String)>, AppError> {
    let preparation_state = fs::canonicalize(preparation_state)?;
    let transaction = FileTransaction::open(&lock.session().join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let binding = active
        .preparation
        .and_then(|preparation| match preparation.work {
            PreparationWork::Generation {
                id,
                skeleton: Some(binding),
                publication: None,
            } if id
                == preparation_state
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("") =>
            {
                Some(binding)
            }
            _ => None,
        });
    let Some(binding) = binding else {
        return Ok(None);
    };
    let path = fs::canonicalize(&binding.path)?;
    if !path.starts_with(preparation_state.join("skeletons")) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Active skeleton path escapes its generation",
        ));
    }
    let bytes = read_bytes(&path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Active skeleton is missing",
        )
    })?;
    if bytes_hash(&bytes).to_ascii_lowercase() != binding.sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Active skeleton digest does not match",
        ));
    }
    Ok(Some((path, binding.sha256)))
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
                source_revision_id: snapshot.source_revision_id.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Instruction snapshot identity is incomplete",
                    )
                })?,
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
    validate_managed_focus_root(session)?;
    Ok(())
}

/// Resolves the immutable directory selected by the committed readiness record.
pub(crate) fn active_publication_directory_locked(
    session: &Path,
    clock: &dyn Clock,
) -> Result<PathBuf, AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let relative = active
        .preparation
        .and_then(|preparation| match preparation.work {
            PreparationWork::Generation {
                publication: Some(publication),
                ..
            } => Some(publication.relative_dir),
            PreparationWork::Restore {
                outcome: RestoreOutcome::Hit { relative_dir, .. },
            } => Some(relative_dir),
            _ => None,
        })
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Focus-area publication is not committed",
            )
        })?;
    let canonical_session = fs::canonicalize(session)?;
    let published = fs::canonicalize(session.join(&relative))?;
    if published.parent() != Some(canonical_session.join(FOCUS_AREAS).as_path())
        || !published.starts_with(&canonical_session)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Committed focus-area publication escapes session state",
        ));
    }
    Ok(published)
}

/// Resolves the immutable focus-area directory committed by the active preparation.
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

/// Checks a focus-area directory while the session operation lock is retained.
pub(crate) fn verify_active_focus_area_directory_locked(
    session: &Path,
    focus_directory: &Path,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let preparation = {
        let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
        let active = read_active(&transaction)?;
        let Some(preparation) = active.preparation else {
            return Ok(false);
        };
        preparation
    };
    if !verify_ready_locked(session, &preparation.identity, clock)? {
        return Ok(false);
    }
    let expected = active_publication_directory_locked(session, clock)?.join("focus-areas");
    Ok(fs::canonicalize(expected)? == fs::canonicalize(focus_directory)?)
}

/// Invalidates preparation while the caller owns the real session operation lock.
///
/// # Errors
///
/// Returns an error when the record cannot be published.
pub fn invalidate_locked(session: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    seal_active_generation_locked(session, None, clock)?;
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
    revision_id: &str,
    relative_dir: &str,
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
        || !valid_publication_id(revision_id)
        || !revision_id.starts_with("c-")
        || relative_dir != format!("fa/{revision_id}")
        || !valid_digest(staged_digest)
        || preparation.source_digest
            != tree_digest(&required_source_directory(session, clock)?, clock)?
        || hit_digest(&session.join(relative_dir), clock)? != staged_digest
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Cache hit does not match the active preparation",
        ));
    }
    preparation.work = PreparationWork::Restore {
        outcome: RestoreOutcome::Hit {
            revision_id: revision_id.to_owned(),
            relative_dir: relative_dir.to_owned(),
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
            publication: Some(publication),
            ..
        } => {
            let published = session.join(&publication.relative_dir);
            if !outputs_present(&published, &OUTPUTS)? {
                return Ok(false);
            }
            Ok(publication_digest_split(
                &required_source_directory(session, clock)?,
                &published,
                clock,
            )? == publication.receipt)
        }
        PreparationWork::Restore {
            outcome:
                RestoreOutcome::Hit {
                    relative_dir,
                    receipt,
                    ..
                },
        } => {
            let published = session.join(relative_dir);
            if !outputs_present(&published, &HIT_OUTPUTS)? {
                return Ok(false);
            }
            Ok(hit_digest(&published, clock)? == receipt)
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
            &session.join(match &preparation.work {
                PreparationWork::Generation {
                    publication: Some(publication),
                    ..
                } => &publication.relative_dir,
                _ => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Focus-area generation is not published",
                    ));
                }
            }),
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
        PreparationWork::Generation { publication, .. } => {
            *publication = None;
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
    match &preparation.work {
        PreparationWork::Generation {
            id,
            publication: None,
            ..
        } => {
            let generation = session.join(FOCUS_AREAS).join(id);
            ensure_existing_directory(&generation)?;
            let seal =
                read_bytes(&generation.join("generation-seal.json"), clock)?.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::StaleGeneration,
                        "Preparation generation is already active",
                    )
                })?;
            parse_generation_seal(&generation, &seal)?;
        }
        PreparationWork::Generation {
            publication: Some(_),
            ..
        } => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation generation is already published",
            ));
        }
        PreparationWork::Restore {
            outcome: RestoreOutcome::ConfirmedMiss,
        } => {}
        _ => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Preparation has not durably confirmed a cache miss",
            ));
        }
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
    ensure_managed_focus_root(session)?;
    let root = session.join(FOCUS_AREAS);
    let (id, generation) = allocate_short(&root, "g")?;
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
                source_revision_id: preparation.source_revision_id,
                source_digest: before,
                cache_key: preparation.cache_key,
                cache_config: preparation.cache_config,
                work: PreparationWork::Generation {
                    id: id.clone(),
                    skeleton: None,
                    publication: None,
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
    let mut active = read_active(&transaction)?;
    let (generation_id, preparation_state) = match &active.preparation {
        Some(Preparation {
            work:
                PreparationWork::Generation {
                    id,
                    publication: None,
                    ..
                },
            ..
        }) if expected_generation_id.is_none_or(|expected| id == expected) => {
            let preparation_state = session.join(FOCUS_AREAS).join(id);
            (id.clone(), preparation_state)
        }
        _ => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation generation is not active or has already been published",
            ));
        }
    };
    let root = session.join(FOCUS_AREAS);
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
    crate::focus_area_expansion::validate_reopen_locked(&preparation_state, clock)?;
    active.clear_generation_skeleton(&generation_id)?;
    write_active(&transaction, &active)?;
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
            (id.clone(), source_digest.clone())
        }
        _ => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleGeneration,
                "Preparation generation is not active",
            ));
        }
    };
    let root = session.join(FOCUS_AREAS);
    ensure_existing_directory(&root)?;
    let generation = root.join(&generation_id);
    ensure_existing_directory(&generation)?;
    let _session_artifacts = ResourceLock::open_existing_parent(
        &session.join("focus-areas"),
        LockMode::Exclusive,
        clock,
    )?;
    let _generation_operation = ResourceLock::open_existing_parent(
        &generation.join(OPERATION_LOCK),
        LockMode::Exclusive,
        clock,
    )?;
    ensure_generation_unsealed(&generation, clock)?;
    let _generation_artifacts = ResourceLock::open_existing_parent(
        &generation.join("focus-areas"),
        LockMode::Shared,
        clock,
    )?;
    let _canonical_map = ResourceLock::open(
        &generation.join("focus-area-map.json"),
        LockMode::Shared,
        clock,
    )?;
    let _verification = ResourceLock::open_existing_parent(
        &generation.join("scope-verification.json"),
        LockMode::Shared,
        clock,
    )?;
    // Stage 3 applies to verified empty maps too, so every publication requires
    // the durable semantic verdict rather than inferring coverage from structure.
    let verified_outputs =
        focus_area_verify::verify_publication(&generation, &generation_id, clock)?;
    let active_source = required_source_directory(session, clock)?;
    if tree_digest(&active_source, clock)? != expected_source
        || tree_digest(&generation.join("instruction-set-source"), clock)? != expected_source
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Preparation sources changed",
        ));
    }
    let assembly = read_assembly_current(&generation, clock)?;
    let assembly_dir = generation.join(&assembly.assembly_relative_dir);
    if assembly.map_sha256
        != bytes_hash(&required_bytes(
            &generation.join("focus-area-map.json"),
            clock,
        )?)
        .to_ascii_lowercase()
        || assembly.assembled_outputs_digest != verified_outputs
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Committed assembly does not match the active map and verification",
        ));
    }
    let (revision_id, published) = allocate_focus_revision(session, "p", clock)?;
    write_generation_seal(&generation, &generation_id, Some(&revision_id), clock)?;
    let prepared: Result<String, AppError> = (|| {
        copy_entry(
            &generation.join("instruction-set-raw"),
            &published.join("instruction-set-raw"),
            clock,
        )?;
        copy_entry(
            &assembly_dir.join("focus-areas"),
            &published.join("focus-areas"),
            clock,
        )?;
        copy_entry(
            &assembly_dir.join("instruction-set-categories.md"),
            &published.join("instruction-set-categories.md"),
            clock,
        )?;
        for name in ["focus-area-map.json", "focus-area-expansion-status.json"] {
            copy_entry(&generation.join(name), &published.join(name), clock)?;
        }
        if assembled_outputs_digest(&published, &published.join("focus-area-map.json"), clock)?
            != verified_outputs
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Scope verification outputsSha256 does not match the assembled outputs",
            ));
        }
        let staged = publication_digest_split(&active_source, &published, clock)?;
        if publication_digest_generation(
            &generation.join("instruction-set-source"),
            &generation,
            &assembly_dir,
            clock,
        )? != staged
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Preparation changed during staging",
            ));
        }
        validate_staged(&active_source, &published, clock)?;
        if publication_digest_split(&active_source, &published, clock)? != staged
            || publication_digest_generation(
                &generation.join("instruction-set-source"),
                &generation,
                &assembly_dir,
                clock,
            )? != staged
            || tree_digest(&active_source, clock)? != expected_source
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Preparation changed during validation",
            ));
        }
        Ok(staged)
    })();
    let staged = prepared?;
    active.set_generation_publication(Some(GenerationPublication {
        revision_id: revision_id.clone(),
        relative_dir: format!("fa/{revision_id}"),
        receipt: staged,
    }))?;
    write_active(&transaction, &active)?;
    Ok(json!({
        "status": "Published",
        "generationId": generation_id,
        "focusAreaDirectory": path_text(&published.join("focus-areas"))?,
        "categoriesPath": path_text(&published.join("instruction-set-categories.md"))?,
        "rawDirectory": path_text(&published.join("instruction-set-raw"))?,
        "sourceDirectory": path_text(&active_source)?,
        "revisionId": revision_id
    }))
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
        fs::canonicalize(session.join(FOCUS_AREAS).join(&id)).map_err(|error| {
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
                publication: Some(publication),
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
    let published = session.join(&publication.relative_dir);
    Ok(publication_digest_split(
        &required_source_directory(session, clock)?,
        &published,
        clock,
    )? == publication.receipt)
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

/// Rejects generation-local mutations after publication has sealed the directory.
pub(crate) fn ensure_generation_unsealed(
    generation: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&generation.join("generation-seal.json"), clock)?;
    let Some(bytes) = transaction.read_bytes()? else {
        return Ok(());
    };
    parse_generation_seal(generation, &bytes)?;
    Err(fail(
        ss_ai_runtime::ErrorKind::StaleGeneration,
        "Focus-area generation is sealed",
    ))
}

/// Parses one seal and binds it to the generation directory it protects.
fn parse_generation_seal(generation: &Path, bytes: &[u8]) -> Result<GenerationSeal, AppError> {
    let seal: GenerationSeal = serde_json::from_slice(bytes)?;
    let generation_id = generation
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if seal.schema_version != 1
        || !seal.sealed
        || seal.generation_id != generation_id
        || seal
            .publication_revision_id
            .as_deref()
            .is_some_and(|id| !valid_publication_id(id))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid generation seal",
        ));
    }
    Ok(seal)
}

/// Commits the generation-local seal before publication contents are copied.
fn write_generation_seal(
    generation: &Path,
    generation_id: &str,
    publication_revision_id: Option<&str>,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&generation.join("generation-seal.json"), clock)?;
    if transaction.read_bytes()?.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleGeneration,
            "Focus-area generation is already sealed",
        ));
    }
    transaction.write_bytes(&serde_json::to_vec(&GenerationSeal {
        schema_version: 1,
        generation_id: generation_id.to_owned(),
        sealed: true,
        publication_revision_id: publication_revision_id.map(str::to_owned),
    })?)
}

/// Reads the authoritative generation-local assembly pointer.
pub(crate) fn read_assembly_current(
    generation: &Path,
    clock: &dyn Clock,
) -> Result<AssemblyBinding, AppError> {
    let bytes = read_bytes(&generation.join("assembly-current.json"), clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Generation assembly has not been committed",
        )
    })?;
    let record: AssemblyCurrent = serde_json::from_slice(&bytes)?;
    if record.schema_version != 1
        || record.revision_id != record.assembly_id
        || !record.assembly_relative_dir.starts_with("a-")
        || !valid_short_id(
            record
                .assembly_relative_dir
                .strip_prefix("a-")
                .unwrap_or_default(),
        )
        || record.assembly_id != record.assembly_relative_dir
        || !valid_digest(&record.map_sha256)
        || !valid_digest(&record.assembled_outputs_digest)
        || record.assembled_at_utc.trim().is_empty()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid generation assembly record",
        ));
    }
    let assembly = fs::canonicalize(generation)?.join(&record.assembly_relative_dir);
    if Path::new(&record.focus_area_directory) != assembly.join("focus-areas")
        || Path::new(&record.categories_path) != assembly.join("instruction-set-categories.md")
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Generation assembly paths do not match its revision",
        ));
    }
    Ok(AssemblyBinding {
        assembly_relative_dir: record.assembly_relative_dir,
        map_sha256: record.map_sha256,
        assembled_outputs_digest: record.assembled_outputs_digest,
    })
}

/// Validated projection of the committed assembly record.
pub(crate) struct AssemblyBinding {
    pub(crate) assembly_relative_dir: String,
    pub(crate) map_sha256: String,
    pub(crate) assembled_outputs_digest: String,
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

/// Identifies one generation before its split assembly is committed as a publication.
fn publication_digest_generation(
    source_root: &Path,
    generation: &Path,
    assembly: &Path,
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
    for name in [
        "instruction-set-raw",
        "focus-area-expansion-status.json",
        "focus-area-map.json",
    ] {
        collect_entry(generation, &generation.join(name), clock, &mut entries)?;
    }
    for name in ["instruction-set-categories.md", "focus-areas"] {
        collect_entry(assembly, &assembly.join(name), clock, &mut entries)?;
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

/// Creates the managed revision root and rejects entries outside its owned layout.
fn ensure_managed_focus_root(session: &Path) -> Result<(), AppError> {
    let root = session.join(FOCUS_AREAS);
    ensure_directory(&root)?;
    validate_managed_focus_root(session)
}

/// Rejects unmanaged entries without creating a focus-area root during reads.
fn validate_managed_focus_root(session: &Path) -> Result<(), AppError> {
    let root = session.join(FOCUS_AREAS);
    match fs::symlink_metadata(&root) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(_) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Managed focus-area root must be an ordinary directory",
            ));
        }
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|_non_unicode| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Managed focus-area entry name is not valid Unicode",
            )
        })?;
        let metadata = entry.file_type()?;
        let valid = (name.starts_with("g-") || name.starts_with("p-") || name.starts_with("c-"))
            && name.get(2..).is_some_and(valid_short_id);
        if !valid || !metadata.is_dir() || metadata.is_symlink() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Focus-area revision root contains an unmanaged entry",
            ));
        }
    }
    Ok(())
}

/// Rejects unmanaged entries beneath a session's managed focus-area root.
pub fn validate_focus_area_root(session: &Path) -> Result<(), AppError> {
    let session = canonical_session(session)?;
    validate_managed_focus_root(&session)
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

/// Allocates one compact write-once revision directory.
#[expect(
    clippy::create_dir,
    reason = "A collision must never reuse another immutable revision"
)]
fn allocate_short(parent: &Path, prefix: &str) -> Result<(String, PathBuf), AppError> {
    loop {
        let short = Uuid::new_v4().simple().to_string();
        let short = short.get(..8).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Generated revision ID is incomplete",
            )
        })?;
        let id = format!("{prefix}-{short}");
        let path = parent.join(&id);
        match fs::create_dir(&path) {
            Ok(()) => return Ok((id, path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Allocates one managed publication or cache revision under the session focus root.
pub(crate) fn allocate_focus_revision(
    session: &Path,
    prefix: &str,
    _clock: &dyn Clock,
) -> Result<(String, PathBuf), AppError> {
    if !matches!(prefix, "p" | "c") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid focus-area publication prefix",
        ));
    }
    ensure_managed_focus_root(session)?;
    allocate_short(&session.join(FOCUS_AREAS), prefix)
}

/// Seals an active unpublished generation before a cache restore supersedes it.
pub(crate) fn seal_active_generation_for_restore_locked(
    session: &Path,
    revision_id: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    if !valid_publication_id(revision_id) || !revision_id.starts_with("c-") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid cache restore revision",
        ));
    }
    seal_active_generation_locked(session, Some(revision_id), clock)
}

/// Seals the active private generation before its session pointer is replaced.
fn seal_active_generation_locked(
    session: &Path,
    publication_revision_id: Option<&str>,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let transaction = FileTransaction::open(&session.join(ACTIVE), clock)?;
    let active = read_active(&transaction)?;
    let Some(Preparation {
        work: PreparationWork::Generation { id, .. },
        ..
    }) = active.preparation
    else {
        return Ok(());
    };
    drop(transaction);
    let generation = session.join(FOCUS_AREAS).join(&id);
    let _operation = ResourceLock::open_existing_parent(
        &generation.join(OPERATION_LOCK),
        LockMode::Exclusive,
        clock,
    )?;
    let seal_path = generation.join("generation-seal.json");
    if let Some(bytes) = read_bytes(&seal_path, clock)? {
        parse_generation_seal(&generation, &bytes)?;
        return Ok(());
    }
    write_generation_seal(&generation, &id, publication_revision_id, clock)
}

/// Reserves an identity permanently so process restarts cannot reuse it.
fn new_epoch(session: &Path) -> Result<String, AppError> {
    let root = session.join(EPOCHS);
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

/// Deserializes a required nullable authority field without accepting omission.
fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

/// Restricts generation identifiers to generated single path components.
fn valid_id(id: &str) -> bool {
    id.strip_prefix("g-").is_some_and(valid_short_id)
}

/// Restricts compact revision identifiers to lowercase hexadecimal.
fn valid_short_id(id: &str) -> bool {
    id.len() == 8
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Restricts committed publication revisions to generation or cache prefixes.
fn valid_publication_id(id: &str) -> bool {
    id.strip_prefix("p-")
        .or_else(|| id.strip_prefix("c-"))
        .is_some_and(valid_short_id)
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "The test mutates one exact JSON field in a fixed record"
    )]

    use serde_json::{from_value, json, to_value};

    use super::{ActiveGeneration, ActiveGenerationRecord};

    #[test]
    fn generation_records_require_schema_four_publication_identity() {
        let digest = "a".repeat(64);
        let record = json!({
            "schemaVersion": 4,
            "preparationIdentity": "epoch-1",
            "generationId": "g-a1b2c3d4",
            "restoreStatus": null,
            "sourceRevisionId": "10203040",
            "sourceDigest": digest,
            "cacheKey": null,
            "cacheConfig": null,
            "publicationRevisionId": "p-abcdef12",
            "publicationRelativeDir": "fa/p-abcdef12",
            "skeletonPath": null,
            "skeletonSha256": null,
            "receipt": digest,
            "hitReceipt": null
        });
        let active = ActiveGeneration::from_record(
            from_value::<ActiveGenerationRecord>(record.clone()).unwrap(),
        )
        .unwrap();
        assert_eq!(to_value(active.to_record()).unwrap(), record);

        let mut incompatible = record;
        incompatible["schemaVersion"] = json!(3);
        assert!(
            ActiveGeneration::from_record(
                from_value::<ActiveGenerationRecord>(incompatible).unwrap()
            )
            .is_err()
        );
    }
}
