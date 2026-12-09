//! Snapshots and partitions user-scoped instructions into bounded assessment batches.
//!
//! Automatic reapproval evaluates public API changes against user-scoped instructions
//! discovered from `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`. Embedding all instructions
//! inline in one worker prompt does not scale to large instruction trees, so this
//! module materializes immutable files on disk, scans them for candidate references,
//! and deterministically partitions direct plus expanded files into byte-bounded
//! batches that independent subtasks evaluate in parallel.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::iter::repeat_n;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, from_slice, json, to_string_pretty, to_vec, to_vec_pretty};
use sha2::{Digest, Sha256};
use ss_ai_assessment::InstructionBatchRef;
use ss_ai_runtime::{Clock, FileTransaction, LockMode, ResourceLock, caused_by, fail, read_bytes};

/// Schema version for the instruction snapshot manifest and batch partition records.
const INSTRUCTION_SCHEMA_VERSION: u32 = 1;

/// Default UTF-8 byte budget per instruction subtask batch.
///
/// Keeps each instruction subtask prompt and file-read payload well within regular
/// model context while leaving ample room for public API patches and reasoning.
pub(crate) const DEFAULT_BATCH_BYTES: usize = 24 * 1024;

/// Maximum number of summary entries echoed inline in CLI stdout before truncating
/// to the full on-disk manifest (`manifest.json` or `batches.json`).
const MAX_INLINE_SUMMARY_ITEMS: usize = 64;

/// Maximum existing-prefix resolution attempts in `resolve_allow_missing`.
///
/// Each iteration attempts `fs::canonicalize` on the current prefix and peels at
/// most one trailing component after `NotFound`, bounding work on deep missing paths.
const MAX_PREFIX_RESOLUTION_ATTEMPTS: usize = 40;

/// Environment variable supplying comma-separated user-scoped instruction roots.
pub(crate) const INSTRUCTIONS_ENV_VAR: &str = "COPILOT_CUSTOM_INSTRUCTIONS_DIRS";

/// Closed discriminator distinguishing direct user instructions from expanded references.
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum InstructionSourceKind {
    /// File discovered directly under `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`.
    Direct,
    /// Referenced guidance materialized under `expanded/`.
    Expanded,
}

/// Immutable manifest written by `snapshot-instructions` describing direct sources.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InstructionSnapshotManifest {
    /// Record schema version.
    pub(crate) schema_version: u32,
    /// Absolute output directory owning this snapshot.
    pub(crate) output_directory: String,
    /// SHA-256 digest binding the ordered roots and all captured file hashes.
    pub(crate) snapshot_digest: String,
    /// Configured roots in first-occurrence order.
    pub(crate) roots: Vec<InstructionRootEntry>,
    /// Discovered direct instruction files in deterministic sorted order.
    pub(crate) files: Vec<InstructionFileEntry>,
    /// Subset of direct files containing candidate local or external references.
    pub(crate) files_with_references: Vec<ReferenceCandidate>,
}

/// Origin metadata for one configured instruction root directory.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InstructionRootEntry {
    /// Absolute configured root path as supplied.
    pub(crate) path: String,
    /// Snapshot-relative namespace under `sources/`.
    pub(crate) prefix: String,
    /// Number of instruction files discovered under this root.
    pub(crate) file_count: usize,
}

/// Provenance and metadata for one materialized direct instruction file.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InstructionFileEntry {
    /// Stable identifier within this snapshot (for example `f1`).
    pub(crate) id: String,
    /// Original absolute path in the user's instruction tree.
    pub(crate) original_path: String,
    /// Absolute path of the immutable byte-preserving copy inside the snapshot.
    pub(crate) snapshot_path: String,
    /// UTF-8 byte length of the file.
    pub(crate) byte_length: usize,
    /// Number of lines in the file.
    pub(crate) line_count: usize,
    /// Hex-encoded SHA-256 digest of the raw file bytes.
    pub(crate) sha256: String,
    /// Explicit `applyTo` globs parsed from YAML frontmatter, if present.
    pub(crate) apply_to_globs: Vec<String>,
    /// Whether deterministic link scanning detected candidate references.
    pub(crate) has_references: bool,
}

/// Identifies a direct instruction file whose text contains candidate links to expand.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReferenceCandidate {
    /// Matching file identifier from `files`.
    pub(crate) id: String,
    /// Original absolute path used to resolve relative local links.
    pub(crate) original_path: String,
    /// Snapshot copy path to read during reference expansion.
    pub(crate) snapshot_path: String,
}

/// Optional expanded-reference manifest written under `<output_dir>/expanded/manifest.json`.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpandedManifest {
    /// Snapshot digest from `manifest.json` that these expansion outcomes correspond to.
    source_snapshot_digest: String,
    /// Explicit expansion outcome for every candidate listed in `filesWithReferences`.
    outcomes: Vec<ReferenceExpansionOutcome>,
    /// Expanded guidance entries produced by reference-expansion subtasks.
    #[serde(default)]
    entries: Vec<ExpandedFileEntry>,
}

/// Records the terminal expansion outcome for one candidate in `filesWithReferences`.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReferenceExpansionOutcome {
    /// Candidate file identifier from `filesWithReferences` (for example `f2`).
    id: String,
    /// Terminal outcome; failed or pending candidates cannot publish batches.
    status: ExpansionOutcomeStatus,
}

/// Permitted terminal outcomes for a reference-expansion candidate.
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum ExpansionOutcomeStatus {
    /// Referenced guidance was materialized into one or more `entries`.
    Expanded,
    /// Candidate links contained no applicable user-scoped guidance to materialize.
    NoApplicableGuidance,
}

/// One recursively expanded external or local guidance document.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpandedFileEntry {
    /// Stable identifier for this expanded target.
    id: String,
    /// Path relative to `<output_dir>/expanded/` pointing to the materialized markdown file.
    relative_path: String,
    /// Resolved URL or original local path of the expanded guidance.
    resolved_target: String,
    /// All referring source paths and their inherited scopes.
    referrers: Vec<ExpandedReferrer>,
}

/// Preserves one referring context and inherited scope for an expanded document.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExpandedReferrer {
    /// Original path of the referring instruction file.
    pub(crate) referring_path: String,
    /// Inherited scope description from the referring file or section.
    pub(crate) inherited_scope: String,
}

/// Bounded instruction batch partition written by `partition-instructions`.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InstructionBatchManifest {
    /// Record schema version.
    pub(crate) schema_version: u32,
    /// Absolute output directory owning this partition.
    pub(crate) output_directory: String,
    /// SHA-256 digest of the underlying direct snapshot manifest.
    pub(crate) source_snapshot_digest: String,
    /// SHA-256 digest binding the complete ordered set of batches and their content digests.
    pub(crate) instruction_snapshot_digest: String,
    /// Per-batch UTF-8 byte ceiling used to construct this partition.
    pub(crate) batch_bytes: usize,
    /// Total UTF-8 bytes across all partitioned entries.
    pub(crate) total_bytes: usize,
    /// Ordered bounded batches ready for parallel subtask dispatch.
    pub(crate) batches: Vec<InstructionBatch>,
}

/// One bounded unit of instruction text assigned to a single instruction subtask.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InstructionBatch {
    /// Stable batch identifier (`b1`, `b2`, ...).
    pub(crate) batch_id: String,
    /// SHA-256 digest binding this batch's exact entries and text slices.
    pub(crate) content_digest: String,
    /// Total UTF-8 bytes across all slices in this batch.
    pub(crate) byte_length: usize,
    /// Ordered instruction slices assigned to this batch.
    pub(crate) entries: Vec<InstructionBatchEntry>,
}

/// One complete file or bounded line slice belonging to an [`InstructionBatch`].
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InstructionBatchEntry {
    /// Distinguishes direct user instructions from expanded referenced guidance.
    pub(crate) source_kind: InstructionSourceKind,
    /// Identifier of the direct or expanded source entry.
    pub(crate) id: String,
    /// Original path or resolved target URL for citation and scope interpretation.
    pub(crate) original_path: String,
    /// Absolute path on disk inside the snapshot directory.
    pub(crate) snapshot_path: String,
    /// Inclusive 1-based first line of this slice.
    pub(crate) start_line: usize,
    /// Inclusive 1-based last line of this slice.
    pub(crate) end_line: usize,
    /// UTF-8 byte length of this slice, including any carried `scopeContext`.
    pub(crate) byte_length: usize,
    /// Governing file-wide preamble and enclosing Markdown heading chain carried
    /// into continuation slices (`startLine > 1`) so split rules retain their scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scope_context: Option<String>,
    /// Frontmatter `applyTo` globs when present on a direct file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) apply_to_globs: Vec<String>,
    /// Referring contexts when this entry comes from expanded referenced guidance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) referrers: Vec<ExpandedReferrer>,
}

/// Discovered file location before staging into the snapshot directory.
struct DiscoveredFile {
    /// Canonical path on disk.
    canonical: PathBuf,
    /// Display path relative to its configured root.
    relative: PathBuf,
    /// Original absolute path preserving the configured root spelling.
    original: PathBuf,
}

/// Discovered files grouped under one configured root.
struct DiscoveredRoot {
    /// Configured root path.
    root_path: PathBuf,
    /// Sorted list of eligible files under this root.
    files: Vec<DiscoveredFile>,
}

/// Traversal frame tracking local directory ancestry to detect symlink cycles.
struct PendingDirectory {
    /// Current directory path being enumerated.
    path: PathBuf,
    /// Path relative to the configured root.
    relative: PathBuf,
    /// Canonical ancestor directories on the current traversal branch.
    ancestors: HashSet<PathBuf>,
}

/// Discovers user-scoped instructions and writes an immutable on-disk snapshot.
pub(crate) fn snapshot_instructions(
    output_dir: &Path,
    directory_list: Option<&str>,
    base_directory: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if !output_dir.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot output directory must be absolute",
        ));
    }
    if !base_directory.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Base directory for instruction discovery must be absolute",
        ));
    }
    fs::create_dir_all(output_dir).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create instruction snapshot directory",
            error,
        )
    })?;
    let _lock = ResourceLock::open(&output_dir.join("instructions"), LockMode::Exclusive, clock)?;

    // Refuse non-empty directories so snapshot capture cannot destroy unrelated user data
    // or leave stale manifests pointing at partially rewritten sources.
    for existing in fs::read_dir(output_dir).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot inspect instruction snapshot directory",
            error,
        )
    })? {
        let existing = existing.map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect instruction snapshot entry",
                error,
            )
        })?;
        if existing.file_name() != "instructions.lock" {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Instruction snapshot output directory must be fresh and empty: {}",
                    output_dir.display()
                ),
            ));
        }
    }

    let excluded = fs::canonicalize(output_dir).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot canonicalize instruction snapshot directory",
            error,
        )
    })?;
    let roots = configured_roots(directory_list, base_directory)?;

    let mut discovered_roots = Vec::with_capacity(roots.len());
    for (root, resolved_root) in roots {
        let files = discover_files(&root, &resolved_root, &excluded)?;
        discovered_roots.push(DiscoveredRoot {
            root_path: root,
            files,
        });
    }

    let sources_dir = output_dir.join("sources");
    fs::create_dir_all(&sources_dir).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create instruction sources directory",
            error,
        )
    })?;

    let mut root_entries = Vec::with_capacity(discovered_roots.len());
    let mut file_entries = Vec::new();
    let mut files_with_references = Vec::new();
    let mut file_counter = 0_usize;

    for (root_index, discovered) in discovered_roots.iter().enumerate() {
        let prefix = format!("external/r{}", root_index.saturating_add(1));
        for file in &discovered.files {
            file_counter = file_counter.saturating_add(1);
            let id = format!("f{file_counter}");
            let bytes = read_bytes(&file.canonical, clock)?.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Io,
                    format!(
                        "Instruction file disappeared during snapshot: {}",
                        file.original.display()
                    ),
                )
            })?;
            let text = std::str::from_utf8(&bytes).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Instruction file is not valid UTF-8: {}",
                        file.original.display()
                    ),
                    error,
                )
            })?;
            // Store each materialized copy under its unique ID so case-distinct source
            // filenames never collide when the snapshot directory is case-insensitive.
            let target_path = sources_dir.join(format!("{id}.md"));
            FileTransaction::open(&target_path, clock)?.write_bytes(&bytes)?;

            let sha256 = sha256_hex(&bytes);
            let apply_to_globs = parse_apply_to_globs(text)?;
            let has_references = contains_candidate_reference(text);
            let line_count = text.lines().count();
            let original_path = path_string(&file.original)?;
            let snapshot_path = path_string(&target_path)?;

            if has_references {
                files_with_references.push(ReferenceCandidate {
                    id: id.clone(),
                    original_path: original_path.clone(),
                    snapshot_path: snapshot_path.clone(),
                });
            }

            file_entries.push(InstructionFileEntry {
                id,
                original_path,
                snapshot_path,
                byte_length: bytes.len(),
                line_count,
                sha256,
                apply_to_globs,
                has_references,
            });
        }
        root_entries.push(InstructionRootEntry {
            path: path_string(&discovered.root_path)?,
            prefix,
            file_count: discovered.files.len(),
        });
    }

    let snapshot_digest = digest_manifest(&root_entries, &file_entries)?;
    let manifest = InstructionSnapshotManifest {
        schema_version: INSTRUCTION_SCHEMA_VERSION,
        output_directory: path_string(output_dir)?,
        snapshot_digest,
        roots: root_entries,
        files: file_entries,
        files_with_references,
    };

    let manifest_path = output_dir.join("manifest.json");
    let manifest_bytes = to_vec_pretty(&manifest)?;
    FileTransaction::open(&manifest_path, clock)?.write_bytes(&manifest_bytes)?;

    let total_bytes: usize = manifest.files.iter().map(|entry| entry.byte_length).sum();
    let preview_refs = manifest
        .files_with_references
        .get(
            ..manifest
                .files_with_references
                .len()
                .min(MAX_INLINE_SUMMARY_ITEMS),
        )
        .unwrap_or(&[]);
    Ok(json!({
        "schemaVersion": manifest.schema_version,
        "outputDirectory": manifest.output_directory,
        "manifestPath": path_string(&manifest_path)?,
        "snapshotDigest": manifest.snapshot_digest,
        "rootCount": manifest.roots.len(),
        "instructionFileCount": manifest.files.len(),
        "totalBytes": total_bytes,
        "filesWithReferencesCount": manifest.files_with_references.len(),
        "filesWithReferencesTruncated": manifest.files_with_references.len() > MAX_INLINE_SUMMARY_ITEMS,
        "filesWithReferences": preview_refs,
        "roots": manifest.roots
    }))
}

/// Deterministically partitions direct and expanded instruction files into bounded batches.
pub(crate) fn partition_instructions(
    output_dir: &Path,
    batch_bytes: NonZeroUsize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if !output_dir.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction snapshot output directory must be absolute",
        ));
    }
    let _lock = ResourceLock::open(&output_dir.join("instructions"), LockMode::Exclusive, clock)?;

    let manifest_path = output_dir.join("manifest.json");
    let manifest_bytes = read_bytes(&manifest_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Instruction snapshot manifest is missing; run snapshot-instructions first",
        )
    })?;
    let manifest: InstructionSnapshotManifest = from_slice(&manifest_bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Invalid instruction snapshot manifest",
            error,
        )
    })?;
    if manifest.schema_version != INSTRUCTION_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Unsupported instruction snapshot manifest schema version",
        ));
    }
    let expected_snapshot_digest = digest_manifest(&manifest.roots, &manifest.files)?;
    if manifest.snapshot_digest != expected_snapshot_digest {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Instruction snapshot manifest digest does not match its roots and files",
        ));
    }
    let expected_refs: Vec<(&str, &str, &str)> = manifest
        .files
        .iter()
        .filter(|file| file.has_references)
        .map(|file| {
            (
                file.id.as_str(),
                file.original_path.as_str(),
                file.snapshot_path.as_str(),
            )
        })
        .collect();
    let actual_refs: Vec<(&str, &str, &str)> = manifest
        .files_with_references
        .iter()
        .map(|candidate| {
            (
                candidate.id.as_str(),
                candidate.original_path.as_str(),
                candidate.snapshot_path.as_str(),
            )
        })
        .collect();
    if actual_refs != expected_refs {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Instruction snapshot filesWithReferences does not match files marked hasReferences",
        ));
    }

    let mut units = Vec::new();
    for file in &manifest.files {
        let bytes = read_bytes(Path::new(&file.snapshot_path), clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Materialized instruction file is missing: {}",
                    file.snapshot_path
                ),
            )
        })?;
        if sha256_hex(&bytes) != file.sha256 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Materialized instruction file digest changed: {}",
                    file.snapshot_path
                ),
            ));
        }
        let text = String::from_utf8(bytes).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Materialized instruction file is not valid UTF-8",
                error,
            )
        })?;
        units.push(PartitionSource {
            source_kind: InstructionSourceKind::Direct,
            id: file.id.clone(),
            original_path: file.original_path.clone(),
            snapshot_path: file.snapshot_path.clone(),
            apply_to_globs: file.apply_to_globs.clone(),
            referrers: Vec::new(),
            text,
        });
    }

    units.extend(load_expanded_sources(output_dir, &manifest, clock)?);

    let batches = build_batches(units, batch_bytes.get())?;
    let instruction_snapshot_digest = digest_batches(&batches)?;
    let total_bytes: usize = batches.iter().map(|batch| batch.byte_length).sum();

    let batch_manifest = InstructionBatchManifest {
        schema_version: INSTRUCTION_SCHEMA_VERSION,
        output_directory: path_string(output_dir)?,
        source_snapshot_digest: manifest.snapshot_digest,
        instruction_snapshot_digest: instruction_snapshot_digest.clone(),
        batch_bytes: batch_bytes.get(),
        total_bytes,
        batches,
    };

    let batches_path = output_dir.join("batches.json");
    let encoded = to_vec_pretty(&batch_manifest)?;
    FileTransaction::open(&batches_path, clock)?.write_bytes(&encoded)?;

    let batch_summaries: Vec<Value> = batch_manifest
        .batches
        .iter()
        .take(MAX_INLINE_SUMMARY_ITEMS)
        .map(|batch| {
            json!({
                "batchId": batch.batch_id,
                "contentDigest": batch.content_digest,
                "byteLength": batch.byte_length,
                "entryCount": batch.entries.len()
            })
        })
        .collect();

    Ok(json!({
        "schemaVersion": batch_manifest.schema_version,
        "batchesPath": path_string(&batches_path)?,
        "sourceSnapshotDigest": batch_manifest.source_snapshot_digest,
        "instructionSnapshotDigest": instruction_snapshot_digest,
        "batchBytes": batch_manifest.batch_bytes,
        "batchCount": batch_manifest.batches.len(),
        "batchesTruncated": batch_manifest.batches.len() > MAX_INLINE_SUMMARY_ITEMS,
        "totalBytes": total_bytes,
        "batches": batch_summaries
    }))
}

/// Validates `<output_dir>/expanded/manifest.json` and loads materialized expanded sources.
fn load_expanded_sources(
    output_dir: &Path,
    manifest: &InstructionSnapshotManifest,
    clock: &dyn Clock,
) -> Result<Vec<PartitionSource>, AppError> {
    let expanded_dir = output_dir.join("expanded");
    let expanded_manifest_path = expanded_dir.join("manifest.json");
    let expanded_bytes = read_bytes(&expanded_manifest_path, clock)?;
    if !manifest.files_with_references.is_empty() && expanded_bytes.is_none() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Reference expansion outcomes are missing; record expanded/manifest.json for every candidate in filesWithReferences before partitioning",
        ));
    }
    let Some(expanded_bytes) = expanded_bytes else {
        return Ok(Vec::new());
    };
    let expanded: ExpandedManifest = from_slice(&expanded_bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid expanded instruction manifest",
            error,
        )
    })?;
    if expanded.source_snapshot_digest != manifest.snapshot_digest {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Expanded instruction manifest sourceSnapshotDigest does not match manifest.json",
        ));
    }
    let expected_candidates: HashSet<&str> = manifest
        .files_with_references
        .iter()
        .map(|candidate| candidate.id.as_str())
        .collect();
    let mut recorded_outcomes = HashSet::with_capacity(expanded.outcomes.len());
    let mut expanded_candidate_ids = HashSet::new();
    for outcome in &expanded.outcomes {
        if !expected_candidates.contains(outcome.id.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Expanded manifest outcome references unknown candidate id: {}",
                    outcome.id
                ),
            ));
        }
        if !recorded_outcomes.insert(outcome.id.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Duplicate expansion outcome for candidate id: {}",
                    outcome.id
                ),
            ));
        }
        if outcome.status == ExpansionOutcomeStatus::Expanded {
            expanded_candidate_ids.insert(outcome.id.as_str());
        }
    }
    if recorded_outcomes.len() != expected_candidates.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Expanded instruction manifest does not cover every candidate in filesWithReferences",
        ));
    }
    if !expanded_candidate_ids.is_empty() && expanded.entries.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Expanded instruction manifest recorded expanded outcomes without any entries",
        ));
    }
    // Verify that every candidate marked `expanded` is actually covered by at least
    // one materialized entry's referrers (matching by original path or candidate id).
    for candidate in &manifest.files_with_references {
        if expanded_candidate_ids.contains(candidate.id.as_str()) {
            let covered = expanded.entries.iter().any(|entry| {
                entry.referrers.iter().any(|referrer| {
                    referrer.referring_path == candidate.id
                        || Path::new(&referrer.referring_path)
                            == Path::new(&candidate.original_path)
                })
            });
            if !covered {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!(
                        "Expanded instruction manifest marked candidate {} as expanded without any referring entry",
                        candidate.id
                    ),
                ));
            }
        }
    }
    if expanded.entries.is_empty() {
        return Ok(Vec::new());
    }
    let canonical_expanded = fs::canonicalize(&expanded_dir).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve expanded instructions directory",
            error,
        )
    })?;
    let mut seen_ids = HashSet::new();
    let mut sources = Vec::with_capacity(expanded.entries.len());
    for entry in expanded.entries {
        if entry.id.trim().is_empty()
            || entry.resolved_target.trim().is_empty()
            || entry.referrers.is_empty()
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expanded instruction entry requires id, resolvedTarget, and referrers",
            ));
        }
        if !seen_ids.insert(entry.id.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Duplicate expanded instruction entry id",
            ));
        }
        validate_relative_path(Path::new(&entry.relative_path))?;
        let path = expanded_dir.join(&entry.relative_path);
        let canonical_path = fs::canonicalize(&path).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot resolve expanded instruction file",
                error,
            )
        })?;
        if !canonical_path.starts_with(&canonical_expanded) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expanded instruction file escapes the expanded directory",
            ));
        }
        let bytes = read_bytes(&canonical_path, clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Expanded instruction file is missing",
            )
        })?;
        let text = String::from_utf8(bytes).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Expanded instruction file is not valid UTF-8",
                error,
            )
        })?;
        // Preserve the expanded target's own frontmatter applicability alongside its referrers.
        let apply_to_globs = parse_apply_to_globs(&text)?;
        sources.push(PartitionSource {
            source_kind: InstructionSourceKind::Expanded,
            id: entry.id,
            original_path: entry.resolved_target,
            snapshot_path: path_string(&canonical_path)?,
            apply_to_globs,
            referrers: entry.referrers,
            text,
        });
    }
    Ok(sources)
}

/// Loads and validates a `batches.json` manifest, recomputing every batch content digest from disk.
pub(crate) fn load_instruction_batches(
    batches_path: &Path,
    clock: &dyn Clock,
) -> Result<(String, Vec<InstructionBatchRef>), AppError> {
    if !batches_path.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction batches path must be absolute",
        ));
    }
    let bytes = read_bytes(batches_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Instruction batches manifest does not exist: {}",
                batches_path.display()
            ),
        )
    })?;
    let manifest: InstructionBatchManifest = from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid instruction batches manifest",
            error,
        )
    })?;
    if manifest.schema_version != INSTRUCTION_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported instruction batches schema version",
        ));
    }
    // Recompute every batch content digest from its exact on-disk slices so altered
    // paths, ranges, scopes, or instruction bytes cannot bind under an old digest.
    let mut file_cache = HashMap::<String, String>::new();
    for batch in &manifest.batches {
        let mut hasher = Sha256::new();
        let mut total_bytes = 0_usize;
        for entry in &batch.entries {
            if !file_cache.contains_key(&entry.snapshot_path) {
                let raw = read_bytes(Path::new(&entry.snapshot_path), clock)?.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!(
                            "Instruction batch slice file is missing: {}",
                            entry.snapshot_path
                        ),
                    )
                })?;
                let text = String::from_utf8(raw).map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Instruction batch slice file is not valid UTF-8",
                        error,
                    )
                })?;
                file_cache.insert(entry.snapshot_path.clone(), text);
            }
            let text = file_cache.get(&entry.snapshot_path).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Missing cached instruction file",
                )
            })?;
            let slice_text = extract_line_slice(text, entry.start_line, entry.end_line)?;
            let expected_bytes = slice_text
                .len()
                .saturating_add(entry.scope_context.as_ref().map_or(0, String::len));
            if entry.byte_length != expected_bytes
                || entry_payload_bytes(entry, slice_text.len())? > manifest.batch_bytes
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Instruction batch {} slice length does not match disk content or exceeds batchBytes",
                        batch.batch_id
                    ),
                ));
            }
            hash_batch_slice(&mut hasher, entry, slice_text)?;
            total_bytes = total_bytes.saturating_add(entry.byte_length);
        }
        let recomputed = hex_encode(&hasher.finalize());
        if batch.byte_length != total_bytes || batch.content_digest != recomputed {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Instruction batch {} content digest does not match verified on-disk content",
                    batch.batch_id
                ),
            ));
        }
    }
    let expected_digest = digest_batches(&manifest.batches)?;
    if manifest.instruction_snapshot_digest != expected_digest {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction batches manifest digest does not match its batches",
        ));
    }
    let refs = manifest
        .batches
        .into_iter()
        .map(|batch| InstructionBatchRef {
            batch_id: batch.batch_id,
            content_digest: batch.content_digest,
        })
        .collect();
    Ok((manifest.instruction_snapshot_digest, refs))
}

/// Maximum pretty-printed UTF-8 response size matching `ss-ai-assessment`'s evidence ceiling.
const INSTRUCTION_RESPONSE_BYTES: usize = 16_384;

/// Verifies one instruction batch's on-disk slices against `expected_digest` and delivers a bounded page.
pub(crate) fn read_instruction_batch(
    batches_path: &Path,
    batch_id: &str,
    expected_digest: &str,
    offset: usize,
    limit: usize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if !batches_path.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction batches path must be absolute",
        ));
    }
    let bytes = read_bytes(batches_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Instruction batches manifest does not exist: {}",
                batches_path.display()
            ),
        )
    })?;
    let manifest: InstructionBatchManifest = from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid instruction batches manifest",
            error,
        )
    })?;
    if manifest.schema_version != INSTRUCTION_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported instruction batches schema version",
        ));
    }
    let batch = manifest
        .batches
        .iter()
        .find(|item| item.batch_id == batch_id)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Unknown instruction batch id: {batch_id}"),
            )
        })?;
    if batch.content_digest != expected_digest {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Instruction batch manifest digest does not match expected assignment digest",
        ));
    }
    let mut hasher = Sha256::new();
    let mut total_bytes = 0_usize;
    let mut delivered = Vec::with_capacity(batch.entries.len());
    for entry in &batch.entries {
        let raw = read_bytes(Path::new(&entry.snapshot_path), clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Instruction batch slice file is missing: {}",
                    entry.snapshot_path
                ),
            )
        })?;
        let text = String::from_utf8(raw).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Instruction batch slice file is not valid UTF-8",
                error,
            )
        })?;
        let slice_text = extract_line_slice(&text, entry.start_line, entry.end_line)?;
        let expected_bytes = slice_text
            .len()
            .saturating_add(entry.scope_context.as_ref().map_or(0, String::len));
        if entry.byte_length != expected_bytes {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Instruction batch slice length does not match on-disk content",
            ));
        }
        hash_batch_slice(&mut hasher, entry, slice_text)?;
        total_bytes = total_bytes.saturating_add(entry.byte_length);
        delivered.push(json!({
            "sourceKind": entry.source_kind,
            "id": entry.id,
            "originalPath": entry.original_path,
            "startLine": entry.start_line,
            "endLine": entry.end_line,
            "scopeContext": entry.scope_context,
            "applyToGlobs": entry.apply_to_globs,
            "referrers": entry.referrers,
            "text": slice_text
        }));
    }
    let recomputed = hex_encode(&hasher.finalize());
    if batch.byte_length != total_bytes || recomputed != expected_digest {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Instruction batch content digest verification failed",
        ));
    }
    let rendered = to_string_pretty(&delivered)?;
    let total_characters = rendered.chars().count();
    if offset > total_characters {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction batch read offset exceeds batch length",
        ));
    }
    let remaining: String = rendered.chars().skip(offset).take(limit).collect();
    let mut take_chars = remaining.chars().count();
    loop {
        let slice: String = remaining.chars().take(take_chars).collect();
        let next_offset = offset.saturating_add(take_chars);
        let complete = next_offset >= total_characters;
        let payload = json!({
            "batchId": batch.batch_id,
            "contentDigest": batch.content_digest,
            "offset": offset,
            "nextOffset": next_offset,
            "totalCharacters": total_characters,
            "complete": complete,
            "text": slice
        });
        let encoded_len = to_vec_pretty(&payload)?.len().saturating_add(1);
        if encoded_len <= INSTRUCTION_RESPONSE_BYTES {
            return Ok(payload);
        }
        if take_chars <= 1 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::EvidenceDelivery,
                "Instruction batch page metadata exceeds the bounded response budget",
            ));
        }
        take_chars /= 2;
    }
}

/// Borrows the exact inclusive 1-based line range `[start_line..=end_line]` without
/// indexing the entire file into a temporary vector.
fn extract_line_slice(text: &str, start_line: usize, end_line: usize) -> Result<&str, AppError> {
    if start_line == 0 || end_line < start_line {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid instruction slice line range",
        ));
    }
    if text.is_empty() {
        if start_line == 1 && end_line == 1 {
            return Ok("");
        }
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction slice line range exceeds file length",
        ));
    }
    let mut byte_offset = 0_usize;
    let mut start_byte = None;
    let mut end_byte = None;
    for (idx, line) in text.split_inclusive('\n').enumerate() {
        let line_number = idx.saturating_add(1);
        if line_number == start_line {
            start_byte = Some(byte_offset);
        }
        byte_offset = byte_offset.saturating_add(line.len());
        if line_number == end_line {
            end_byte = Some(byte_offset);
            break;
        }
    }
    match (start_byte, end_byte) {
        (Some(start), Some(end)) => text.get(start..end).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Instruction slice byte boundaries are invalid",
            )
        }),
        _ => Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Instruction slice line range exceeds file length",
        )),
    }
}

/// Feeds one batch entry and its exact slice text into the SHA-256 hasher using
/// length-prefixed framing shared across creation, binding, and worker delivery.
fn hash_batch_slice(
    hasher: &mut Sha256,
    entry: &InstructionBatchEntry,
    slice_text: &str,
) -> Result<(), AppError> {
    let metadata = to_vec(entry)?;
    hasher.update((metadata.len() as u64).to_le_bytes());
    hasher.update(&metadata);
    hasher.update((slice_text.len() as u64).to_le_bytes());
    hasher.update(slice_text.as_bytes());
    Ok(())
}

/// Computes the worker-visible payload size for one entry (serialized metadata including
/// any carried `scopeContext`, plus raw slice text bytes, counting `scopeContext` once).
fn entry_payload_bytes(
    entry: &InstructionBatchEntry,
    slice_text_bytes: usize,
) -> Result<usize, AppError> {
    let metadata_bytes = to_vec(entry)?.len();
    Ok(metadata_bytes.saturating_add(slice_text_bytes))
}

/// Internal representation of one source document ready for greedy batch packing.
struct PartitionSource {
    source_kind: InstructionSourceKind,
    id: String,
    original_path: String,
    snapshot_path: String,
    apply_to_globs: Vec<String>,
    referrers: Vec<ExpandedReferrer>,
    text: String,
}

/// Internal slice accumulating text before digesting a finalized batch.
struct PendingBatchSlice {
    entry: InstructionBatchEntry,
    text: String,
}

/// Packs direct and expanded instruction documents into byte-bounded batches.
fn build_batches(
    sources: Vec<PartitionSource>,
    batch_bytes: usize,
) -> Result<Vec<InstructionBatch>, AppError> {
    let mut slices = Vec::new();
    for source in sources {
        slices.extend(slice_source(source, batch_bytes)?);
    }

    let mut batches = Vec::new();
    let mut current: Vec<PendingBatchSlice> = Vec::new();
    let mut current_payload_bytes = 0_usize;

    for slice in slices {
        let slice_payload_bytes = entry_payload_bytes(&slice.entry, slice.text.len())?;
        if slice_payload_bytes > batch_bytes {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Instruction slice {} ({}..={}) plus metadata exceeds batchBytes",
                    slice.entry.original_path, slice.entry.start_line, slice.entry.end_line
                ),
            ));
        }
        if !current.is_empty()
            && current_payload_bytes.saturating_add(slice_payload_bytes) > batch_bytes
        {
            batches.push(finalize_batch(batches.len().saturating_add(1), current)?);
            current = Vec::new();
            current_payload_bytes = 0;
        }
        current_payload_bytes = current_payload_bytes.saturating_add(slice_payload_bytes);
        current.push(slice);
    }
    if !current.is_empty() {
        batches.push(finalize_batch(batches.len().saturating_add(1), current)?);
    }
    Ok(batches)
}

/// Splits one source file into one or more line-bounded slices within `batch_bytes`.
///
/// Continuation slices carry the file-wide preamble and active Markdown heading chain in
/// `scope_context` so split rules retain their governing scope. Any single line that cannot
/// fit within `batch_bytes` together with its scope context is rejected rather than silently
/// exceeding the worker budget.
fn slice_source(
    source: PartitionSource,
    batch_bytes: usize,
) -> Result<Vec<PendingBatchSlice>, AppError> {
    // Estimate serialized entry metadata overhead so every emitted slice fits within
    // `batch_bytes` together with its metadata and provenance.
    let probe_entry = InstructionBatchEntry {
        source_kind: source.source_kind,
        id: source.id.clone(),
        original_path: source.original_path.clone(),
        snapshot_path: source.snapshot_path.clone(),
        start_line: 99_999,
        end_line: 99_999,
        byte_length: batch_bytes,
        scope_context: None,
        apply_to_globs: source.apply_to_globs.clone(),
        referrers: source.referrers.clone(),
    };
    let metadata_overhead = to_vec(&probe_entry)?.len().saturating_add(32);
    let text_budget = batch_bytes.checked_sub(metadata_overhead).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Instruction entry metadata for {} exceeds batchBytes",
                source.original_path
            ),
        )
    })?;
    let lines: Vec<&str> = source.text.split_inclusive('\n').collect();
    if lines.is_empty() {
        return Ok(vec![PendingBatchSlice {
            entry: InstructionBatchEntry {
                source_kind: source.source_kind,
                id: source.id,
                original_path: source.original_path,
                snapshot_path: source.snapshot_path,
                start_line: 1,
                end_line: 1,
                byte_length: 0,
                scope_context: None,
                apply_to_globs: source.apply_to_globs,
                referrers: source.referrers,
            },
            text: String::new(),
        }]);
    }
    if source.text.len() <= text_budget {
        return Ok(vec![PendingBatchSlice {
            entry: InstructionBatchEntry {
                source_kind: source.source_kind,
                id: source.id,
                original_path: source.original_path,
                snapshot_path: source.snapshot_path,
                start_line: 1,
                end_line: lines.len(),
                byte_length: source.text.len(),
                scope_context: None,
                apply_to_globs: source.apply_to_globs,
                referrers: source.referrers,
            },
            text: source.text,
        }]);
    }

    let preamble = extract_file_preamble(&lines, text_budget, &source.original_path)?;
    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut active_fence: Option<(char, usize)> = None;

    let mut result = Vec::new();
    let mut chunk_start = 0_usize;
    let mut chunk_scope: Option<String> = None;
    let mut chunk_scope_json_bytes = 0_usize;
    let mut chunk_bytes = 0_usize;
    let mut chunk_text = String::new();
    // Most recent paragraph boundary `(line_index, byte_len)` inside the active chunk,
    // used to avoid splitting mid-paragraph when a wrapped rule fits in the next slice.
    let mut last_paragraph_break: Option<(usize, usize)> = None;

    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let fence_marker = parse_fence_marker(trimmed);
        let heading = if active_fence.is_none() {
            parse_markdown_heading(trimmed)
        } else {
            None
        };
        let is_heading = heading.is_some();

        let scope_len = chunk_scope.as_ref().map_or(0, String::len);
        // Use the JSON-serialized scope length when checking fit so escaped newlines or
        // quotes in `scopeContext` cannot push `entry_payload_bytes` over `batch_bytes`.
        let prefer_heading_split = !chunk_text.is_empty()
            && is_heading
            && chunk_bytes
                .saturating_add(chunk_scope_json_bytes)
                .saturating_mul(2)
                >= text_budget;
        let would_exceed = !chunk_text.is_empty()
            && chunk_bytes
                .saturating_add(chunk_scope_json_bytes)
                .saturating_add(line.len())
                > text_budget;
        if prefer_heading_split || would_exceed {
            let (emit_end, carry_text, carry_start) = if !prefer_heading_split
                && active_fence.is_none()
                && !trimmed.is_empty()
                && let Some((break_line, break_bytes)) = last_paragraph_break
                && break_line > chunk_start
                && break_bytes > 0
                && break_bytes < chunk_text.len()
            {
                let tail = chunk_text.split_off(break_bytes);
                (break_line, tail, break_line)
            } else {
                (index, String::new(), index)
            };
            let emitted_text = std::mem::take(&mut chunk_text);
            let emitted_bytes = emitted_text.len();
            result.push(PendingBatchSlice {
                entry: InstructionBatchEntry {
                    source_kind: source.source_kind,
                    id: source.id.clone(),
                    original_path: source.original_path.clone(),
                    snapshot_path: source.snapshot_path.clone(),
                    start_line: chunk_start.saturating_add(1),
                    end_line: emit_end,
                    byte_length: emitted_bytes.saturating_add(scope_len),
                    scope_context: chunk_scope.take(),
                    apply_to_globs: source.apply_to_globs.clone(),
                    referrers: source.referrers.clone(),
                },
                text: emitted_text,
            });
            chunk_start = carry_start;
            chunk_bytes = carry_text.len();
            chunk_text = carry_text;
            last_paragraph_break = None;
            // If splitting right before an incoming heading, pop headings at or below its level
            // before constructing the continuation scope so sibling sections never bleed across.
            if prefer_heading_split && let Some((incoming_level, _)) = &heading {
                while heading_stack
                    .last()
                    .is_some_and(|(existing_level, _)| existing_level >= incoming_level)
                {
                    heading_stack.pop();
                }
            }
            chunk_scope = build_scope_context(&preamble, &heading_stack, active_fence);
            chunk_scope_json_bytes = serialized_scope_overhead(chunk_scope.as_deref())?;
        }

        if chunk_scope_json_bytes
            .saturating_add(chunk_bytes)
            .saturating_add(line.len())
            > text_budget
        {
            if !chunk_text.is_empty() {
                // The carried paragraph itself plus this line exceeds the budget; emit the
                // carried prefix first so no single slice can exceed `text_budget`.
                let scope_len = chunk_scope.as_ref().map_or(0, String::len);
                let emitted_text = std::mem::take(&mut chunk_text);
                result.push(PendingBatchSlice {
                    entry: InstructionBatchEntry {
                        source_kind: source.source_kind,
                        id: source.id.clone(),
                        original_path: source.original_path.clone(),
                        snapshot_path: source.snapshot_path.clone(),
                        start_line: chunk_start.saturating_add(1),
                        end_line: index,
                        byte_length: emitted_text.len().saturating_add(scope_len),
                        scope_context: chunk_scope.take(),
                        apply_to_globs: source.apply_to_globs.clone(),
                        referrers: source.referrers.clone(),
                    },
                    text: emitted_text,
                });
                chunk_start = index;
                chunk_bytes = 0;
                last_paragraph_break = None;
                chunk_scope = build_scope_context(&preamble, &heading_stack, active_fence);
                chunk_scope_json_bytes = serialized_scope_overhead(chunk_scope.as_deref())?;
            }
            if chunk_scope_json_bytes.saturating_add(line.len()) > text_budget {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Instruction file {} line {} exceeds the per-batch byte limit",
                        source.original_path,
                        index.saturating_add(1)
                    ),
                ));
            }
        }

        chunk_text.push_str(line);
        chunk_bytes = chunk_bytes.saturating_add(line.len());
        if active_fence.is_none() && trimmed.is_empty() {
            last_paragraph_break = Some((index.saturating_add(1), chunk_bytes));
        }

        update_fence_state(&mut active_fence, fence_marker, trimmed);
        if active_fence.is_none()
            && let Some((level, title)) = heading
        {
            // Never allow paragraph rollback to cross a heading boundary, ensuring
            // `heading_stack` at the rollback point matches the active section scope.
            last_paragraph_break = None;
            while heading_stack
                .last()
                .is_some_and(|(existing_level, _)| *existing_level >= level)
            {
                heading_stack.pop();
            }
            heading_stack.push((level, title));
        }
    }
    if !chunk_text.is_empty() {
        let scope_len = chunk_scope.as_ref().map_or(0, String::len);
        result.push(PendingBatchSlice {
            entry: InstructionBatchEntry {
                source_kind: source.source_kind,
                id: source.id,
                original_path: source.original_path,
                snapshot_path: source.snapshot_path,
                start_line: chunk_start.saturating_add(1),
                end_line: lines.len(),
                byte_length: chunk_bytes.saturating_add(scope_len),
                scope_context: chunk_scope,
                apply_to_globs: source.apply_to_globs,
                referrers: source.referrers,
            },
            text: chunk_text,
        });
    }
    Ok(result)
}

/// Returns the exact JSON-serialized byte overhead added by a `scopeContext` field.
fn serialized_scope_overhead(scope: Option<&str>) -> Result<usize, AppError> {
    let Some(scope) = scope else {
        return Ok(0);
    };
    // Account for `,"scopeContext":` plus the JSON-escaped string bytes.
    Ok(to_vec(scope)?.len().saturating_add(16))
}

/// Extracts bounded file-wide prose after optional frontmatter and before the first Markdown heading.
///
/// Rejects files whose heading-delimited preamble exceeds the continuation scope budget
/// rather than silently dropping governing scope; headingless files have no heading-delimited
/// preamble and return empty so they can split cleanly.
fn extract_file_preamble(
    lines: &[&str],
    batch_bytes: usize,
    original_path: &str,
) -> Result<String, AppError> {
    let mut index = 0_usize;
    if lines
        .first()
        .map(|line| line.trim_start_matches('\u{feff}').trim())
        == Some("---")
    {
        index = 1;
        while let Some(line) = lines.get(index) {
            index = index.saturating_add(1);
            if line.trim() == "---" {
                break;
            }
        }
    }
    let mut preamble = String::new();
    let mut active_fence: Option<(char, usize)> = None;
    let mut found_heading = false;
    while let Some(line) = lines.get(index) {
        let trimmed = line.trim_start();
        let fence_marker = parse_fence_marker(trimmed);
        if active_fence.is_none() && parse_markdown_heading(trimmed).is_some() {
            found_heading = true;
            break;
        }
        update_fence_state(&mut active_fence, fence_marker, trimmed);
        preamble.push_str(line);
        index = index.saturating_add(1);
    }
    let preamble = preamble.trim();
    if !found_heading {
        // A headingless file has no structural heading boundary. When it introduces a
        // Markdown list, carry all opening prose paragraphs before the first list item
        // (outside fenced code blocks) so multi-paragraph scope qualifications stay
        // attached to continuation slices; otherwise carry the opening paragraph before
        // the first blank line. Fail closed if the carried lead-in exceeds the budget.
        let preamble_lines: Vec<&str> = preamble.lines().collect();
        let mut lead_fence: Option<(char, usize)> = None;
        let first_list_index = preamble_lines.iter().position(|line| {
            let t = line.trim_start();
            let is_list = lead_fence.is_none() && is_markdown_list_item(t);
            let marker = parse_fence_marker(t);
            update_fence_state(&mut lead_fence, marker, t);
            is_list
        });
        let lead_in = if let Some(list_index) = first_list_index {
            preamble_lines
                .get(..list_index)
                .unwrap_or_default()
                .join("\n")
        } else {
            preamble_lines
                .iter()
                .copied()
                .take_while(|line| !line.trim_start().is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let lead_in = lead_in.trim();
        if lead_in.len().saturating_mul(4) > batch_bytes {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Opening prose in headingless file {original_path} exceeds the continuation scope budget"
                ),
            ));
        }
        return Ok(lead_in.to_owned());
    }
    // Cap the carried preamble to leave room for instruction text and other carried context
    // (enclosing headings and active code fences); reject oversized preambles rather than
    // silently dropping governing file-wide scope.
    if preamble.len().saturating_mul(4) > batch_bytes {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("File-wide preamble in {original_path} exceeds the continuation scope budget"),
        ));
    }
    Ok(preamble.to_owned())
}

/// Returns true if a start-trimmed line begins an unordered (`- `, `* `, `+ `) or
/// ordered (`1. `, `1) `) Markdown list item.
fn is_markdown_list_item(trimmed: &str) -> bool {
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
        return true;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && let Some(rest) = trimmed.get(digits..)
    {
        return rest.starts_with(". ") || rest.starts_with(") ");
    }
    false
}

/// Parses a `CommonMark` fenced code block marker (` ``` ` or `~~~`, length >= 3).
fn parse_fence_marker(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|ch| *ch == first).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

/// Updates active Markdown fence state, closing only on a compatible marker of at least the opening length.
fn update_fence_state(
    active: &mut Option<(char, usize)>,
    marker: Option<(char, usize)>,
    trimmed: &str,
) {
    let Some((ch, count)) = marker else {
        return;
    };
    match *active {
        None => {
            // Backtick info strings cannot contain backticks in CommonMark.
            let rest = trimmed.get(count..).unwrap_or("");
            if ch == '~' || !rest.contains('`') {
                *active = Some((ch, count));
            }
        }
        Some((open_ch, open_len)) => {
            let rest = trimmed.get(count..).unwrap_or("");
            if ch == open_ch && count >= open_len && rest.trim().is_empty() {
                *active = None;
            }
        }
    }
}

/// Parses an ATX Markdown heading (`#` through `######`) and returns its level and text.
fn parse_markdown_heading(trimmed: &str) -> Option<(usize, String)> {
    let hashes = trimmed.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = trimmed.get(hashes..)?;
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let title = rest.trim();
    if title.is_empty() {
        return None;
    }
    Some((hashes, format!("{} {title}", "#".repeat(hashes))))
}

/// Formats the carried file-wide preamble, enclosing Markdown heading chain, and active code fence.
fn build_scope_context(
    preamble: &str,
    heading_stack: &[(usize, String)],
    active_fence: Option<(char, usize)>,
) -> Option<String> {
    if preamble.is_empty() && heading_stack.is_empty() && active_fence.is_none() {
        return None;
    }
    let mut context = String::new();
    if !preamble.is_empty() {
        context.push_str(preamble);
    }
    if !heading_stack.is_empty() {
        if !context.is_empty() {
            context.push_str("\n\n");
        }
        for (idx, (_, heading)) in heading_stack.iter().enumerate() {
            if idx > 0 {
                context.push('\n');
            }
            context.push_str(heading);
        }
    }
    if let Some((fence_ch, fence_len)) = active_fence {
        if !context.is_empty() {
            context.push_str("\n\n");
        }
        let fence: String = repeat_n(fence_ch, fence_len).collect();
        context.push_str(&fence);
    }
    Some(context)
}

/// Computes the deterministic content digest for one finalized batch.
fn finalize_batch(
    number: usize,
    slices: Vec<PendingBatchSlice>,
) -> Result<InstructionBatch, AppError> {
    let batch_id = format!("b{number}");
    let mut hasher = Sha256::new();
    let mut entries = Vec::with_capacity(slices.len());
    let mut byte_length = 0_usize;
    for slice in slices {
        hash_batch_slice(&mut hasher, &slice.entry, &slice.text)?;
        byte_length = byte_length.saturating_add(slice.entry.byte_length);
        entries.push(slice.entry);
    }
    let content_digest = hex_encode(&hasher.finalize());
    Ok(InstructionBatch {
        batch_id,
        content_digest,
        byte_length,
        entries,
    })
}

/// Computes the SHA-256 digest binding the direct snapshot manifest.
fn digest_manifest(
    roots: &[InstructionRootEntry],
    files: &[InstructionFileEntry],
) -> Result<String, AppError> {
    let payload = to_vec(&(roots, files))?;
    Ok(sha256_hex(&payload))
}

/// Computes the SHA-256 digest binding the ordered batch identifiers and content digests.
fn digest_batches(batches: &[InstructionBatch]) -> Result<String, AppError> {
    let pairs: Vec<(&str, &str)> = batches
        .iter()
        .map(|batch| (batch.batch_id.as_str(), batch.content_digest.as_str()))
        .collect();
    let payload = to_vec(&pairs)?;
    Ok(sha256_hex(&payload))
}

/// Parses `applyTo` globs from optional YAML frontmatter, handling UTF-8 BOM,
/// quoted or unquoted scalars with inline comments, and YAML sequence items.
fn parse_apply_to_globs(text: &str) -> Result<Vec<String>, AppError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Ok(Vec::new());
    }
    let mut globs = Vec::new();
    let mut reading_list = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if reading_list {
            if let Some(item) = trimmed.strip_prefix('-') {
                let value = parse_yaml_scalar(item.trim())?;
                if !value.is_empty() {
                    globs.push(value);
                }
                continue;
            }
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            reading_list = false;
        }
        if let Some((key, rest)) = trimmed.split_once(':')
            && key.trim() == "applyTo"
        {
            let value = rest.trim();
            if value.is_empty() || value.starts_with('#') {
                reading_list = true;
                continue;
            }
            if value.starts_with('[') || value.starts_with('|') || value.starts_with('>') {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!("Unsupported frontmatter applyTo syntax: {trimmed}"),
                ));
            }
            let parsed = parse_yaml_scalar(value)?;
            for item in split_globs_outside_braces(&parsed) {
                globs.push(item);
            }
        }
    }
    Ok(globs)
}

/// Splits a comma-separated glob list without breaking brace expressions,
/// character classes (`[...]`), or backslash-escaped characters.
fn split_globs_outside_braces(input: &str) -> Vec<String> {
    let mut globs = Vec::new();
    let mut current = String::new();
    let mut brace_depth = 0_usize;
    let mut in_class = false;
    let mut escaped = false;
    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                current.push(ch);
            }
            '[' if !in_class => {
                in_class = true;
                current.push(ch);
            }
            ']' if in_class => {
                in_class = false;
                current.push(ch);
            }
            '{' if !in_class => {
                brace_depth = brace_depth.saturating_add(1);
                current.push(ch);
            }
            '}' if !in_class => {
                brace_depth = brace_depth.saturating_sub(1);
                current.push(ch);
            }
            ',' if brace_depth == 0 && !in_class => {
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    globs.push(trimmed.to_owned());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        globs.push(trimmed.to_owned());
    }
    globs
}

/// Parses a single-quoted, double-quoted, or unquoted YAML scalar using YAML escape rules
/// while stripping trailing `#` comments.
fn parse_yaml_scalar(raw: &str) -> Result<String, AppError> {
    if let Some(rest) = raw.strip_prefix('"') {
        let mut decoded = String::new();
        let mut chars = rest.chars();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    let Some(escaped) = chars.next() else {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Unterminated escape in double-quoted applyTo value",
                        ));
                    };
                    match escaped {
                        '"' => decoded.push('"'),
                        '\\' => decoded.push('\\'),
                        '/' => decoded.push('/'),
                        'n' => decoded.push('\n'),
                        'r' => decoded.push('\r'),
                        't' => decoded.push('\t'),
                        other => {
                            return Err(fail(
                                ss_ai_runtime::ErrorKind::InvalidInput,
                                format!(
                                    "Unsupported escape sequence \\{other} in double-quoted applyTo value"
                                ),
                            ));
                        }
                    }
                }
                '"' => {
                    closed = true;
                    break;
                }
                other => decoded.push(other),
            }
        }
        if !closed {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unclosed double-quoted applyTo value",
            ));
        }
        let trailing = chars.as_str().trim();
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Unexpected trailing content after quoted applyTo value: {trailing}"),
            ));
        }
        return Ok(decoded);
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        let mut decoded = String::new();
        let mut chars = rest.chars().peekable();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            if ch == '\'' {
                // YAML single-quoted strings represent a literal apostrophe as `''`.
                if chars.peek() == Some(&'\'') {
                    let _ = chars.next();
                    decoded.push('\'');
                } else {
                    closed = true;
                    break;
                }
            } else {
                decoded.push(ch);
            }
        }
        if !closed {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unclosed single-quoted applyTo value",
            ));
        }
        let trailing: String = chars.collect();
        let trailing = trailing.trim();
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Unexpected trailing content after quoted applyTo value: {trailing}"),
            ));
        }
        return Ok(decoded);
    }
    // In YAML, unquoted inline comments start with `#` preceded by a space or tab.
    let mut prev_ws = false;
    let mut comment_start = None;
    for (idx, ch) in raw.char_indices() {
        if ch == '#' && prev_ws {
            comment_start = Some(idx);
            break;
        }
        prev_ws = ch == ' ' || ch == '\t';
    }
    let without_comment = match comment_start {
        Some(idx) => raw.get(..idx).unwrap_or(raw).trim(),
        None => raw.trim(),
    };
    Ok(without_comment.to_owned())
}

/// Scans instruction text conservatively for Markdown links, reference definitions,
/// HTML links, HTTP(S) URLs, or local `.md` guidance path references.
///
/// Scans inside fenced code blocks too so fenced file lists are not missed;
/// reference expansion can record example-only links as `noApplicableGuidance`.
fn contains_candidate_reference(text: &str) -> bool {
    let mut pending_ref_def = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if parse_fence_marker(trimmed).is_some() {
            pending_ref_def = false;
            continue;
        }
        if pending_ref_def {
            let dest = trimmed.trim();
            if !dest.is_empty() && !dest.starts_with('#') {
                return true;
            }
            pending_ref_def = false;
        }
        let lower_line = line.to_ascii_lowercase();
        if lower_line.contains("https://") || lower_line.contains("http://") {
            return true;
        }
        // Detect HTML links (`href="..."` or `href = "..."`, case-insensitive).
        if contains_html_href_attribute(&lower_line) {
            return true;
        }
        // Detect Markdown reference-style link definitions (`[label]: target` or `[label]:` + next line).
        if let Some(rest) = trimmed.strip_prefix('[')
            && let Some((label, after)) = rest.split_once("]:")
            && !label.trim().is_empty()
        {
            let target = after.trim();
            if target.is_empty() {
                pending_ref_def = true;
            } else if !target.starts_with('#') {
                return true;
            }
        }
        // Detect inline Markdown links `[label](target)` (including multiline links whose
        // closing `)` appears on a later line) while ignoring fragment-only links `(#...)`.
        let mut rest = line;
        while let Some((_, after)) = rest.split_once("](") {
            match after.split_once(')') {
                Some((target, _)) => {
                    let target = target.trim();
                    if !target.is_empty() && !target.starts_with('#') {
                        return true;
                    }
                }
                None => {
                    if !after.trim_start().starts_with('#') {
                        return true;
                    }
                }
            }
            rest = after;
        }
        // Conservatively detect prose references to local Markdown files (including `#fragment` / `?query`).
        for token in trimmed.split_whitespace() {
            let cleaned = token.trim_matches(|ch: char| {
                matches!(
                    ch,
                    '`' | '\''
                        | '"'
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | ','
                        | '.'
                        | ';'
                        | ':'
                        | '!'
                        | '<'
                        | '>'
                        | '*'
                        | '_'
                        | '~'
                )
            });
            let path_part = cleaned
                .split_once('#')
                .map_or(cleaned, |(before, _)| before);
            let path_part = path_part
                .split_once('?')
                .map_or(path_part, |(before, _)| before);
            let lower_path = path_part.to_ascii_lowercase();
            let has_doc_extension = [".md", ".markdown", ".txt", ".rst", ".adoc"]
                .iter()
                .any(|ext| lower_path.ends_with(ext) && lower_path.len() > ext.len());
            if has_doc_extension {
                return true;
            }
        }
    }
    false
}

/// Detects an HTML `href` attribute in an already-lowercased line, allowing optional ASCII whitespace before `=`.
fn contains_html_href_attribute(lower_line: &str) -> bool {
    let mut rest = lower_line;
    while let Some((_, after)) = rest.split_once("href") {
        if after.trim_start().starts_with('=') {
            return true;
        }
        rest = after;
    }
    false
}

/// Splits comma-separated configured roots, resolving filesystem symlinks before deduplicating.
fn configured_roots(list: Option<&str>, base: &Path) -> Result<Vec<(PathBuf, PathBuf)>, AppError> {
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    for entry in list
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        let path = Path::new(entry);
        let root = if path.is_absolute() {
            path.to_owned()
        } else {
            base.join(path)
        };
        let _ = path_string(&root)?;
        let metadata = fs::metadata(&root).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Cannot inspect configured instruction root: {}",
                    root.display()
                ),
                error,
            )
        })?;
        if !metadata.is_dir() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Configured instruction root is not a directory: {}",
                    root.display()
                ),
            ));
        }
        // Canonicalize with real filesystem semantics so `..` after a symlink resolves
        // against the symlink target rather than being collapsed lexically.
        let canonical = fs::canonicalize(&root).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Cannot resolve configured instruction root: {}",
                    root.display()
                ),
                error,
            )
        })?;
        if seen.insert(canonical.clone()) {
            roots.push((root, canonical));
        }
    }
    Ok(roots)
}

/// Recursively discovers `AGENTS.md` and `*.instructions.md` while detecting link cycles.
fn discover_files(
    original_root: &Path,
    resolved_root: &Path,
    excluded: &Path,
) -> Result<Vec<DiscoveredFile>, AppError> {
    let mut pending = vec![PendingDirectory {
        path: resolved_root.to_owned(),
        relative: PathBuf::new(),
        ancestors: HashSet::new(),
    }];
    let mut files = Vec::new();
    while let Some(mut current) = pending.pop() {
        let identity = resolve_allow_missing(&current.path)?;
        if identity.starts_with(excluded) {
            continue;
        }
        let metadata = fs::metadata(&identity).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect instruction directory",
                error,
            )
        })?;
        if !metadata.is_dir() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Instruction root is not a directory: {}",
                    current.path.display()
                ),
            ));
        }
        if !current.ancestors.insert(identity.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Instruction directory contains a link cycle: {}",
                    current.path.display()
                ),
            ));
        }
        let entries = fs::read_dir(&identity).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot enumerate instruction directory",
                error,
            )
        })?;
        let mut entries = entries.collect::<Result<Vec<_>, _>>().map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot enumerate instruction directory",
                error,
            )
        })?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let relative = current.relative.join(entry.file_name());
            let _ = path_string(&relative)?;
            let file_type = entry.file_type().map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot inspect instruction entry",
                    error,
                )
            })?;
            if file_type.is_symlink() {
                let target = resolve_allow_missing(&path)?;
                if target.starts_with(excluded) {
                    continue;
                }
            }
            let metadata = fs::metadata(&path).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot inspect instruction entry or link target",
                    error,
                )
            })?;
            if metadata.is_dir() {
                pending.push(PendingDirectory {
                    path,
                    relative,
                    ancestors: current.ancestors.clone(),
                });
            } else if is_instruction_file_name(&entry.file_name()) {
                if !metadata.is_file() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!(
                            "Instruction source is not an ordinary file: {}",
                            path.display()
                        ),
                    ));
                }
                let canonical_path = fs::canonicalize(&path).map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::Io,
                        "Cannot resolve instruction source",
                        error,
                    )
                })?;
                files.push(DiscoveredFile {
                    canonical: canonical_path,
                    original: original_root.join(&relative),
                    relative,
                });
            }
        }
    }
    // Sort deterministically by normalized relative path so snapshot digests are platform-stable.
    files.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(files)
}

/// Matches the user-scoped instruction filenames recognized across `ss-ai` skills.
fn is_instruction_file_name(name: &OsString) -> bool {
    name.to_str()
        .is_some_and(|name| name == "AGENTS.md" || name.ends_with(".instructions.md"))
}

/// Rejects absolute or parent-traversing paths in expanded manifests.
fn validate_relative_path(relative: &Path) -> Result<(), AppError> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Expanded instruction relativePath must be a clean relative path",
        ));
    }
    Ok(())
}

/// Lexically normalizes `.` and `..` components without resolving symlinks.
fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component);
                }
            }
            _ => normalized.push(component),
        }
    }
    normalized
}

/// Resolves symlinks along existing prefixes while preserving any missing trailing suffix.
fn resolve_allow_missing(path: &Path) -> Result<PathBuf, AppError> {
    let mut current = normalize_path(path);
    let mut suffix = Vec::new();
    for _ in 0..MAX_PREFIX_RESOLUTION_ATTEMPTS {
        match fs::canonicalize(&current) {
            Ok(mut canonical) => {
                for part in suffix.into_iter().rev() {
                    canonical.push(part);
                }
                return Ok(canonical);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(name) = current.file_name().map(OsString::from) else {
                    return Ok(normalize_path(path));
                };
                suffix.push(name);
                if !current.pop() {
                    return Ok(normalize_path(path));
                }
            }
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot resolve instruction path",
                    error,
                )
                .into());
            }
        }
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::InvalidInput,
        format!(
            "Prefix resolution attempt limit exceeded while resolving path: {}",
            path.display()
        ),
    ))
}

/// Converts a path to UTF-8 or returns a classified error.
fn path_string(path: &Path) -> Result<String, AppError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Path must be valid UTF-8",
        )
    })
}

/// Computes lowercase hex SHA-256 of arbitrary bytes.
fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

/// Encodes digest bytes as lowercase hexadecimal.
fn hex_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for &byte in bytes {
        output.push(hex_nibble(byte >> 4));
        output.push(hex_nibble(byte & 0x0f));
    }
    output
}

/// Maps a 4-bit value to its lowercase hexadecimal digit.
fn hex_nibble(nibble: u8) -> char {
    match nibble {
        0..=9 => char::from(b'0'.saturating_add(nibble)),
        10..=15 => char::from(b'a'.saturating_add(nibble.saturating_sub(10))),
        _ => '0',
    }
}

#[cfg(test)]
mod tests {
    use super::{contains_candidate_reference, extract_file_preamble, parse_yaml_scalar};

    #[test]
    fn prose_markdown_reference_strips_trailing_exclamation_mark() {
        assert!(contains_candidate_reference("Follow docs/api.md!"));
    }

    #[test]
    fn prose_markdown_reference_strips_emphasis_and_strikethrough() {
        assert!(contains_candidate_reference("Follow **docs/api.md**."));
        assert!(contains_candidate_reference("Follow *docs/api.md*."));
        assert!(contains_candidate_reference("Follow ~~docs/api.md~~."));
    }

    #[test]
    fn prose_local_reference_matches_uppercase_and_text_extensions() {
        assert!(contains_candidate_reference("Follow docs/API.MD"));
        assert!(contains_candidate_reference("Follow docs/policy.txt"));
        assert!(contains_candidate_reference("See docs/guide.rst."));
    }

    #[test]
    fn bare_http_scheme_detection_is_case_insensitive() {
        assert!(contains_candidate_reference(
            "Follow HTTPS://example.com/api."
        ));
        assert!(contains_candidate_reference("See HTTP://example.com/guide"));
    }

    #[test]
    fn headingless_preamble_preserves_multi_paragraph_intro_before_list() {
        let lines = vec![
            "General rules.\n",
            "\n",
            "These rules apply only to Rust APIs.\n",
            "\n",
            "- First rule.\n",
            "- Second rule.\n",
        ];
        let preamble = extract_file_preamble(&lines, 4096, "rules.md").unwrap();
        assert!(preamble.contains("General rules."));
        assert!(preamble.contains("These rules apply only to Rust APIs."));
        assert!(!preamble.contains("First rule."));
    }

    #[test]
    fn yaml_scalar_strips_tab_delimited_inline_comment() {
        assert_eq!(
            parse_yaml_scalar("**/*.rs\t# rust files").unwrap(),
            "**/*.rs"
        );
    }
}
