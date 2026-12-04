//! Snapshots and partitions user-scoped instructions into bounded assessment batches.
//!
//! Automatic reapproval evaluates public API changes against user-scoped instructions
//! discovered from `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`. Embedding all instructions
//! inline in one worker prompt does not scale to large instruction trees, so this
//! module materializes immutable files on disk, scans them for candidate references,
//! and deterministically partitions direct plus expanded files into byte-bounded
//! batches that independent subtasks evaluate in parallel.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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

/// Maximum symlink traversal depth when resolving directory paths for exclusion checks.
const MAX_SYMLINK_DEPTH: usize = 40;

/// Environment variable supplying comma-separated user-scoped instruction roots.
pub(crate) const INSTRUCTIONS_ENV_VAR: &str = "COPILOT_CUSTOM_INSTRUCTIONS_DIRS";

/// Immutable manifest written by `snapshot-instructions` describing direct sources.
#[derive(Debug, Deserialize, Serialize)]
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
#[derive(Debug, Deserialize, Serialize)]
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
#[derive(Debug, Deserialize, Serialize)]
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
#[derive(Debug, Deserialize, Serialize)]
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
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpandedManifest {
    /// Expanded guidance entries produced by reference-expansion subtasks.
    entries: Vec<ExpandedFileEntry>,
}

/// One recursively expanded external or local guidance document.
#[derive(Debug, Deserialize, Serialize)]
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
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ExpandedReferrer {
    /// Original path of the referring instruction file.
    pub(crate) referring_path: String,
    /// Inherited scope description from the referring file or section.
    pub(crate) inherited_scope: String,
}

/// Bounded instruction batch partition written by `partition-instructions`.
#[derive(Debug, Deserialize, Serialize)]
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
#[derive(Debug, Deserialize, Serialize)]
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
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InstructionBatchEntry {
    /// Distinguishes direct user instructions from expanded referenced guidance.
    pub(crate) source_kind: String,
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
    /// UTF-8 byte length of this slice.
    pub(crate) byte_length: usize,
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
            "invalidInput",
            "Instruction snapshot output directory must be absolute",
        ));
    }
    if !base_directory.is_absolute() {
        return Err(fail(
            "invalidInput",
            "Base directory for instruction discovery must be absolute",
        ));
    }
    fs::create_dir_all(output_dir)
        .map_err(|error| caused_by("io", "Cannot create instruction snapshot directory", error))?;
    let _lock = ResourceLock::open(
        &output_dir.join("instructions.lock"),
        LockMode::Exclusive,
        clock,
    )?;

    let excluded = resolve_allow_missing(output_dir)?;
    let roots = configured_roots(directory_list, base_directory)?;

    let mut discovered_roots = Vec::with_capacity(roots.len());
    for root in roots {
        let resolved_root = resolve_allow_missing(&root)?;
        let files = discover_files(&root, &resolved_root, &excluded)?;
        discovered_roots.push(DiscoveredRoot {
            root_path: root,
            files,
        });
    }

    let sources_dir = output_dir.join("sources");
    if sources_dir.exists() {
        fs::remove_dir_all(&sources_dir).map_err(|error| {
            caused_by("io", "Cannot replace previous instruction sources", error)
        })?;
    }
    fs::create_dir_all(&sources_dir).map_err(|error| {
        caused_by("io", "Cannot create instruction sources directory", error)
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
                    "io",
                    format!(
                        "Instruction file disappeared during snapshot: {}",
                        file.original.display()
                    ),
                )
            })?;
            let text = std::str::from_utf8(&bytes).map_err(|error| {
                caused_by(
                    "invalidInput",
                    format!(
                        "Instruction file is not valid UTF-8: {}",
                        file.original.display()
                    ),
                    error,
                )
            })?;
            let target_path = sources_dir.join(&prefix).join(&file.relative);
            if let Some(parent) = target_path.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    caused_by("io", "Cannot create instruction snapshot subdirectory", error)
                })?;
            }
            FileTransaction::open(&target_path, clock)?.write_bytes(&bytes)?;

            let sha256 = sha256_hex(&bytes);
            let apply_to_globs = parse_apply_to_globs(text);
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
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    FileTransaction::open(&manifest_path, clock)?.write_bytes(&manifest_bytes)?;

    let total_bytes: usize = manifest.files.iter().map(|entry| entry.byte_length).sum();
    Ok(json!({
        "schemaVersion": manifest.schema_version,
        "outputDirectory": manifest.output_directory,
        "manifestPath": path_string(&manifest_path)?,
        "snapshotDigest": manifest.snapshot_digest,
        "rootCount": manifest.roots.len(),
        "instructionFileCount": manifest.files.len(),
        "totalBytes": total_bytes,
        "filesWithReferences": manifest.files_with_references,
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
            "invalidInput",
            "Instruction snapshot output directory must be absolute",
        ));
    }
    let _lock = ResourceLock::open(
        &output_dir.join("instructions.lock"),
        LockMode::Exclusive,
        clock,
    )?;

    let manifest_path = output_dir.join("manifest.json");
    let manifest_bytes = read_bytes(&manifest_path, clock)?.ok_or_else(|| {
        fail(
            "invalidState",
            "Instruction snapshot manifest is missing; run snapshot-instructions first",
        )
    })?;
    let manifest: InstructionSnapshotManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| caused_by("invalidState", "Invalid instruction snapshot manifest", error))?;
    if manifest.schema_version != INSTRUCTION_SCHEMA_VERSION {
        return Err(fail(
            "invalidState",
            "Unsupported instruction snapshot manifest schema version",
        ));
    }

    let mut units = Vec::new();
    for file in &manifest.files {
        let bytes = read_bytes(Path::new(&file.snapshot_path), clock)?.ok_or_else(|| {
            fail(
                "invalidState",
                format!("Materialized instruction file is missing: {}", file.snapshot_path),
            )
        })?;
        if sha256_hex(&bytes) != file.sha256 {
            return Err(fail(
                "invalidState",
                format!("Materialized instruction file digest changed: {}", file.snapshot_path),
            ));
        }
        let text = String::from_utf8(bytes).map_err(|error| {
            caused_by("invalidState", "Materialized instruction file is not valid UTF-8", error)
        })?;
        units.push(PartitionSource {
            source_kind: "direct".to_owned(),
            id: file.id.clone(),
            original_path: file.original_path.clone(),
            snapshot_path: file.snapshot_path.clone(),
            apply_to_globs: file.apply_to_globs.clone(),
            referrers: Vec::new(),
            text,
        });
    }

    let expanded_dir = output_dir.join("expanded");
    let expanded_manifest_path = expanded_dir.join("manifest.json");
    if let Some(expanded_bytes) = read_bytes(&expanded_manifest_path, clock)? {
        let expanded: ExpandedManifest = serde_json::from_slice(&expanded_bytes).map_err(|error| {
            caused_by("invalidInput", "Invalid expanded instruction manifest", error)
        })?;
        let canonical_expanded = fs::canonicalize(&expanded_dir).map_err(|error| {
            caused_by("io", "Cannot resolve expanded instructions directory", error)
        })?;
        let mut seen_ids = HashSet::new();
        for entry in expanded.entries {
            if entry.id.trim().is_empty()
                || entry.resolved_target.trim().is_empty()
                || entry.referrers.is_empty()
            {
                return Err(fail(
                    "invalidInput",
                    "Expanded instruction entry requires id, resolvedTarget, and referrers",
                ));
            }
            if !seen_ids.insert(entry.id.clone()) {
                return Err(fail("invalidInput", "Duplicate expanded instruction entry id"));
            }
            validate_relative_path(Path::new(&entry.relative_path))?;
            let path = expanded_dir.join(&entry.relative_path);
            let canonical_path = fs::canonicalize(&path).map_err(|error| {
                caused_by("io", "Cannot resolve expanded instruction file", error)
            })?;
            if !canonical_path.starts_with(&canonical_expanded) {
                return Err(fail(
                    "invalidInput",
                    "Expanded instruction file escapes the expanded directory",
                ));
            }
            let bytes = read_bytes(&canonical_path, clock)?.ok_or_else(|| {
                fail("invalidState", "Expanded instruction file is missing")
            })?;
            let text = String::from_utf8(bytes).map_err(|error| {
                caused_by("invalidInput", "Expanded instruction file is not valid UTF-8", error)
            })?;
            units.push(PartitionSource {
                source_kind: "expanded".to_owned(),
                id: entry.id,
                original_path: entry.resolved_target,
                snapshot_path: path_string(&canonical_path)?,
                apply_to_globs: Vec::new(),
                referrers: entry.referrers,
                text,
            });
        }
    }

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
    let encoded = serde_json::to_vec_pretty(&batch_manifest)?;
    FileTransaction::open(&batches_path, clock)?.write_bytes(&encoded)?;

    let batch_summaries: Vec<Value> = batch_manifest
        .batches
        .iter()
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
        "totalBytes": total_bytes,
        "batches": batch_summaries
    }))
}

/// Loads and validates a `batches.json` manifest for binding into an assessment.
pub(crate) fn load_instruction_batches(
    batches_path: &Path,
    clock: &dyn Clock,
) -> Result<(String, Vec<InstructionBatchRef>), AppError> {
    if !batches_path.is_absolute() {
        return Err(fail(
            "invalidInput",
            "Instruction batches path must be absolute",
        ));
    }
    let bytes = read_bytes(batches_path, clock)?.ok_or_else(|| {
        fail(
            "invalidInput",
            format!(
                "Instruction batches manifest does not exist: {}",
                batches_path.display()
            ),
        )
    })?;
    let manifest: InstructionBatchManifest = serde_json::from_slice(&bytes)
        .map_err(|error| caused_by("invalidInput", "Invalid instruction batches manifest", error))?;
    if manifest.schema_version != INSTRUCTION_SCHEMA_VERSION {
        return Err(fail(
            "invalidInput",
            "Unsupported instruction batches schema version",
        ));
    }
    let expected_digest = digest_batches(&manifest.batches)?;
    if manifest.instruction_snapshot_digest != expected_digest {
        return Err(fail(
            "invalidInput",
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

/// Internal representation of one source document ready for greedy batch packing.
struct PartitionSource {
    source_kind: String,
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
        slices.extend(slice_source(source, batch_bytes));
    }

    let mut batches = Vec::new();
    let mut current: Vec<PendingBatchSlice> = Vec::new();
    let mut current_bytes = 0_usize;

    for slice in slices {
        let slice_bytes = slice.entry.byte_length;
        // Start a new batch before exceeding the byte ceiling whenever the current batch is non-empty.
        if !current.is_empty() && current_bytes.saturating_add(slice_bytes) > batch_bytes {
            batches.push(finalize_batch(batches.len().saturating_add(1), current)?);
            current = Vec::new();
            current_bytes = 0;
        }
        current_bytes = current_bytes.saturating_add(slice_bytes);
        current.push(slice);
    }
    if !current.is_empty() {
        batches.push(finalize_batch(batches.len().saturating_add(1), current)?);
    }
    Ok(batches)
}

/// Splits one source file into one or more line-bounded slices within `batch_bytes`.
fn slice_source(source: PartitionSource, batch_bytes: usize) -> Vec<PendingBatchSlice> {
    let lines: Vec<&str> = source.text.split_inclusive('\n').collect();
    if lines.is_empty() {
        return vec![PendingBatchSlice {
            entry: InstructionBatchEntry {
                source_kind: source.source_kind,
                id: source.id,
                original_path: source.original_path,
                snapshot_path: source.snapshot_path,
                start_line: 1,
                end_line: 1,
                byte_length: 0,
                apply_to_globs: source.apply_to_globs,
                referrers: source.referrers,
            },
            text: String::new(),
        }];
    }
    if source.text.len() <= batch_bytes {
        return vec![PendingBatchSlice {
            entry: InstructionBatchEntry {
                source_kind: source.source_kind,
                id: source.id,
                original_path: source.original_path,
                snapshot_path: source.snapshot_path,
                start_line: 1,
                end_line: lines.len(),
                byte_length: source.text.len(),
                apply_to_globs: source.apply_to_globs,
                referrers: source.referrers,
            },
            text: source.text,
        }];
    }

    let mut result = Vec::new();
    let mut chunk_start = 0_usize;
    let mut chunk_bytes = 0_usize;
    let mut chunk_text = String::new();

    for (index, line) in lines.iter().enumerate() {
        let is_heading = line.starts_with('#');
        // Prefer splitting at a Markdown heading once a chunk is at least half full,
        // or before any line that would exceed the byte ceiling.
        let prefer_heading_split =
            !chunk_text.is_empty() && is_heading && chunk_bytes.saturating_mul(2) >= batch_bytes;
        let would_exceed =
            !chunk_text.is_empty() && chunk_bytes.saturating_add(line.len()) > batch_bytes;
        if prefer_heading_split || would_exceed {
            result.push(PendingBatchSlice {
                entry: InstructionBatchEntry {
                    source_kind: source.source_kind.clone(),
                    id: source.id.clone(),
                    original_path: source.original_path.clone(),
                    snapshot_path: source.snapshot_path.clone(),
                    start_line: chunk_start.saturating_add(1),
                    end_line: index,
                    byte_length: chunk_bytes,
                    apply_to_globs: source.apply_to_globs.clone(),
                    referrers: source.referrers.clone(),
                },
                text: std::mem::take(&mut chunk_text),
            });
            chunk_start = index;
            chunk_bytes = 0;
        }
        chunk_text.push_str(line);
        chunk_bytes = chunk_bytes.saturating_add(line.len());
    }
    if !chunk_text.is_empty() {
        result.push(PendingBatchSlice {
            entry: InstructionBatchEntry {
                source_kind: source.source_kind,
                id: source.id,
                original_path: source.original_path,
                snapshot_path: source.snapshot_path,
                start_line: chunk_start.saturating_add(1),
                end_line: lines.len(),
                byte_length: chunk_bytes,
                apply_to_globs: source.apply_to_globs,
                referrers: source.referrers,
            },
            text: chunk_text,
        });
    }
    result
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
        let metadata = serde_json::to_vec(&slice.entry)?;
        hasher.update((metadata.len() as u64).to_le_bytes());
        hasher.update(&metadata);
        hasher.update((slice.text.len() as u64).to_le_bytes());
        hasher.update(slice.text.as_bytes());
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
    let payload = serde_json::to_vec(&(roots, files))?;
    Ok(sha256_hex(&payload))
}

/// Computes the SHA-256 digest binding the ordered batch identifiers and content digests.
fn digest_batches(batches: &[InstructionBatch]) -> Result<String, AppError> {
    let pairs: Vec<(&str, &str)> = batches
        .iter()
        .map(|batch| (batch.batch_id.as_str(), batch.content_digest.as_str()))
        .collect();
    let payload = serde_json::to_vec(&pairs)?;
    Ok(sha256_hex(&payload))
}

/// Parses comma-separated `applyTo` globs from optional YAML frontmatter.
fn parse_apply_to_globs(text: &str) -> Vec<String> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Vec::new();
    }
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("applyTo:") {
            let value = rest.trim().trim_matches(|ch| ch == '\'' || ch == '"');
            return value
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect();
        }
    }
    Vec::new()
}

/// Scans outside fenced code blocks for Markdown links or HTTP(S) URLs.
///
/// Used as a conservative pre-filter so reference expansion only inspects files
/// that can plausibly link to external or local guidance documents.
fn contains_candidate_reference(text: &str) -> bool {
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if line.contains("https://") || line.contains("http://") {
            return true;
        }
        // Detect inline Markdown links `[label](target)` while ignoring fragment-only links `(#...)`.
        let mut rest = line;
        while let Some((_, after)) = rest.split_once("](") {
            if let Some((target, _)) = after.split_once(')') {
                let target = target.trim();
                if !target.is_empty() && !target.starts_with('#') {
                    return true;
                }
            }
            rest = after;
        }
    }
    false
}

/// Splits comma-separated configured roots, deduplicating identical normalized paths.
fn configured_roots(list: Option<&str>, base: &Path) -> Result<Vec<PathBuf>, AppError> {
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
        let root = normalize_path(&root);
        let _ = path_string(&root)?;
        if seen.insert(root.clone()) {
            let metadata = fs::metadata(&root).map_err(|error| {
                caused_by(
                    "invalidInput",
                    format!("Cannot inspect configured instruction root: {}", root.display()),
                    error,
                )
            })?;
            if !metadata.is_dir() {
                return Err(fail(
                    "invalidInput",
                    format!("Configured instruction root is not a directory: {}", root.display()),
                ));
            }
            roots.push(root);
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
        let metadata = fs::metadata(&identity)
            .map_err(|error| caused_by("io", "Cannot inspect instruction directory", error))?;
        if !metadata.is_dir() {
            return Err(fail(
                "invalidInput",
                format!("Instruction root is not a directory: {}", current.path.display()),
            ));
        }
        if !current.ancestors.insert(identity.clone()) {
            return Err(fail(
                "invalidInput",
                format!("Instruction directory contains a link cycle: {}", current.path.display()),
            ));
        }
        let entries = fs::read_dir(&identity)
            .map_err(|error| caused_by("io", "Cannot enumerate instruction directory", error))?;
        let mut entries = entries
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| caused_by("io", "Cannot enumerate instruction directory", error))?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let relative = current.relative.join(entry.file_name());
            let _ = path_string(&relative)?;
            let file_type = entry
                .file_type()
                .map_err(|error| caused_by("io", "Cannot inspect instruction entry", error))?;
            if file_type.is_symlink() {
                let target = resolve_allow_missing(&path)?;
                if target.starts_with(excluded) {
                    continue;
                }
            }
            let metadata = fs::metadata(&path).map_err(|error| {
                caused_by("io", "Cannot inspect instruction entry or link target", error)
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
                        "invalidInput",
                        format!("Instruction source is not an ordinary file: {}", path.display()),
                    ));
                }
                let canonical_path = fs::canonicalize(&path)
                    .map_err(|error| caused_by("io", "Cannot resolve instruction source", error))?;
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
            "invalidInput",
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
    for _ in 0..MAX_SYMLINK_DEPTH {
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
                return Err(caused_by("io", "Cannot resolve instruction path", error).into());
            }
        }
    }
    Err(fail(
        "invalidInput",
        format!("Symlink resolution depth exceeded: {}", path.display()),
    ))
}

/// Converts a path to UTF-8 or returns a classified error.
fn path_string(path: &Path) -> Result<String, AppError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| fail("invalidInput", "Path must be valid UTF-8"))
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
