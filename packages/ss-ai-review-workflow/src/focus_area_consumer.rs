//! Verifies and loads user-scoped focus areas for downstream assessment.
#![allow(
    clippy::indexing_slicing,
    reason = "Path glob matching indexes only allocated dynamic-programming tables"
)]
#![allow(
    clippy::arithmetic_side_effects,
    reason = "Path glob matching bounds offsets and table sizes by validated input lengths"
)]

use std::fs;
use std::mem;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde_json::Value;
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{Clock, LockMode, ResourceLock, fail};

use crate::focus_area_generation::{self, OperationLock};
use crate::focus_area_map::{read_applicability, validate_applicability_map};
use crate::focus_cache::{self, EMPTY_FOCUS_AREAS_MARKER};

/// One digest-bound reviewer document and its validated applicability map.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal consumer exposes the verified preparation as a fixed record"
)]
pub struct PreparedFocusArea {
    /// Stable identifier derived from the generated filename.
    pub id: String,
    /// User-visible category title from the applicability metadata.
    pub title: String,
    /// Absolute generated document path.
    pub file_path: PathBuf,
    /// SHA-256 of the complete file, including its applicability header.
    pub file_sha256: String,
    /// Validated applicability metadata embedded in the document.
    pub applicability_map: Value,
}

/// A source-bound set of verified user instruction focus areas.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal consumer exposes the verified preparation as a fixed record"
)]
pub struct VerifiedUserFocusAreas {
    /// SHA-256 identity of the verified instruction source tree.
    pub source_digest: String,
    /// Focus areas ordered by identifier.
    pub focus_areas: Vec<PreparedFocusArea>,
}

/// Loads only verified user-scoped focus-area artifacts.
///
/// This acquires both coordination locks and keeps them across source,
/// preparation, artifact, and document verification.
///
/// # Errors
///
/// Returns an error for stale, degraded, mixed-scope, or tampered preparation.
pub fn load_verified_user_focus_areas(
    focus_session_dir: &Path,
    clock: &dyn Clock,
) -> Result<VerifiedUserFocusAreas, AppError> {
    let operation = OperationLock::exclusive(focus_session_dir, clock)?;
    let session = operation.session();
    let source_digest = focus_area_generation::verified_source_digest_locked(&operation, clock)?;
    let _artifacts = ResourceLock::open_existing_parent(
        &session.join("focus-areas"),
        LockMode::Exclusive,
        clock,
    )?;
    let source = focus_area_generation::active_source_directory_locked(&operation, clock)?;
    let user_file_count = user_source_file_count(&source)?;
    if user_file_count == 0 {
        return Ok(VerifiedUserFocusAreas {
            source_digest,
            focus_areas: Vec::new(),
        });
    }

    let preparation = focus_area_generation::active_preparation_identity_locked(&operation, clock)?;
    if !focus_area_generation::verify_complete_ready_locked(session, &preparation, clock)? {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Focus-area artifacts are not ready",
        ));
    }
    let published = focus_area_generation::active_publication_directory_locked(session, clock)?;
    focus_cache::check_artifacts(&published)?;

    let category_bytes = fs::read(published.join("instruction-set-categories.md"))?;
    let category_text = String::from_utf8(category_bytes)?;
    let focus_directory = published.join("focus-areas");
    let paths = focus_files(&focus_directory)?;
    if paths.is_empty() {
        if !category_text
            .lines()
            .any(|line| line.trim() == EMPTY_FOCUS_AREAS_MARKER)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Empty focus-area set is not verified",
            ));
        }
        return Ok(VerifiedUserFocusAreas {
            source_digest,
            focus_areas: Vec::new(),
        });
    }

    let mut focus_areas = Vec::with_capacity(paths.len());
    for path in &paths {
        let bytes = fs::read(path)?;
        let text = String::from_utf8(bytes.clone())?;
        let applicability_map = read_applicability(&text)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Focus-area document lacks applicability metadata",
            )
        })?;
        let id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.strip_prefix("focus-"))
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid focus-area filename",
                )
            })?
            .to_owned();
        let title = applicability_map
            .get("categories")
            .and_then(Value::as_array)
            .and_then(|categories| categories.first())
            .and_then(|category| category.get("title"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Applicability map lacks a category title",
                )
            })?
            .to_owned();
        focus_areas.push(PreparedFocusArea {
            id,
            title,
            file_path: path.clone(),
            file_sha256: bytes_hash(&bytes).to_ascii_lowercase(),
            applicability_map,
        });
    }
    focus_areas.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(VerifiedUserFocusAreas {
        source_digest,
        focus_areas,
    })
}

/// Reports whether a focus area must be retained for changed paths.
///
/// Uncertain applicability remains applicable so downstream assessment does
/// not discard guidance on incomplete path evidence.
///
/// # Errors
///
/// Returns an error when an applicability map or path-scope expression is invalid.
pub fn focus_area_applies_to_paths(
    applicability_map: Option<&Value>,
    changed_paths: &[&str],
) -> Result<bool, AppError> {
    let Some(map) = applicability_map else {
        return Ok(true);
    };
    validate_applicability_map(map)?;
    let chapters = map
        .get("chapters")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_applicability("Missing chapters"))?;
    let mut contexts = Vec::new();
    for chapter in chapters {
        let chapter_contexts = chapter
            .get("applicability")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid_applicability("Missing applicability"))?;
        contexts.extend(chapter_contexts);
    }
    if contexts.is_empty()
        || contexts.iter().any(|context| {
            context.get("pathScope").is_none_or(Value::is_null)
                || context
                    .get("uncertainties")
                    .and_then(Value::as_array)
                    .is_none_or(|entries| !entries.is_empty())
                || context
                    .get("declarations")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)
        })
        || changed_paths
            .iter()
            .any(|path| !path.replace('\\', "/").is_ascii())
    {
        return Ok(true);
    }
    for path in changed_paths {
        let path = path.replace('\\', "/");
        for context in &contexts {
            if scope_matches(
                context
                    .get("pathScope")
                    .ok_or_else(|| invalid_applicability("Missing path scope"))?,
                &path,
            )? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Matches the intentionally small path-scope glob language.
fn scope_matches(scope: &Value, path: &str) -> Result<bool, AppError> {
    let scope = scope
        .as_object()
        .ok_or_else(|| invalid_applicability("Invalid path scope"))?;
    let base = scope
        .get("base")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_applicability("Missing path-scope base"))?;
    let patterns = scope
        .get("include")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_applicability("Missing path alternatives"))?;
    let path: Vec<_> = path.split('/').collect();
    for pattern in patterns {
        let pattern = pattern
            .as_str()
            .filter(|pattern| !pattern.is_empty())
            .ok_or_else(|| invalid_applicability("Invalid path alternative"))?;
        let full = if base == "." {
            pattern.to_owned()
        } else {
            format!("{base}/{pattern}")
        };
        let segments: Vec<_> = full.split('/').collect();
        if segments.iter().any(|segment| {
            segment.is_empty()
                || *segment == "."
                || *segment == ".."
                || (segment.contains("**") && *segment != "**")
        }) {
            return Err(invalid_applicability("Unsupported path-scope pattern"));
        }
        if match_segments(&segments, &path) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Matches path segments with a table so globstars always make progress.
fn match_segments(pattern: &[&str], path: &[&str]) -> bool {
    let mut previous = vec![false; path.len() + 1];
    let mut next = vec![false; path.len() + 1];
    previous[0] = true;
    for segment in pattern {
        next.fill(false);
        if *segment == "**" {
            next[0] = previous[0];
            for index in 1..=path.len() {
                next[index] = previous[index] || next[index - 1];
            }
        } else {
            for index in 1..=path.len() {
                next[index] = previous[index - 1] && match_segment(segment, path[index - 1]);
            }
        }
        mem::swap(&mut previous, &mut next);
    }
    previous[path.len()]
}

/// Matches one case-insensitive segment without crossing path separators.
fn match_segment(pattern: &str, path: &str) -> bool {
    let chars: Vec<_> = path.chars().flat_map(char::to_lowercase).collect();
    let mut previous = vec![false; chars.len() + 1];
    let mut next = vec![false; chars.len() + 1];
    previous[0] = true;
    for token in pattern.chars().flat_map(char::to_lowercase) {
        next.fill(false);
        if token == '*' {
            next[0] = previous[0];
            for index in 1..=chars.len() {
                next[index] = previous[index] || next[index - 1];
            }
        } else {
            for index in 1..=chars.len() {
                next[index] = previous[index - 1] && (token == '?' || token == chars[index - 1]);
            }
        }
        mem::swap(&mut previous, &mut next);
    }
    previous[chars.len()]
}

/// Counts source files while rejecting all non-user snapshot namespaces.
fn user_source_file_count(source: &Path) -> Result<usize, AppError> {
    let mut count = 0_usize;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        if entry.file_name() != "external" {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "User focus areas cannot include skill or repository instructions",
            ));
        }
        count = count
            .checked_add(count_files(&entry.path())?)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Instruction file count exceeds the supported range",
                )
            })?;
    }
    Ok(count)
}

/// Counts ordinary files recursively without accepting links in a snapshot.
fn count_files(path: &Path) -> Result<usize, AppError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(invalid_snapshot_file());
    }
    if metadata.is_file() {
        return Ok(1);
    }
    if !metadata.is_dir() {
        return Err(invalid_snapshot_file());
    }
    let mut count = 0_usize;
    for entry in fs::read_dir(path)? {
        count = count
            .checked_add(count_files(&entry?.path())?)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Instruction file count exceeds the supported range",
                )
            })?;
    }
    Ok(count)
}

/// Lists only expected generated focus-area files in stable order.
fn focus_files(directory: &Path) -> Result<Vec<PathBuf>, AppError> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(invalid_focus_file)?;
        if !name.starts_with("focus-") || !name.ends_with(".md") {
            return Err(invalid_focus_file());
        }
        if !fs::symlink_metadata(entry.path())?.is_file() {
            return Err(invalid_focus_file());
        }
        paths.push(entry.path());
    }
    paths.sort();
    Ok(paths)
}

/// Reports a source entry that cannot belong to the published external tree.
fn invalid_snapshot_file() -> AppError {
    fail(
        ss_ai_runtime::ErrorKind::InvalidInput,
        "Instruction snapshot contains an unsupported entry",
    )
}

/// Reports an artifact that cannot be consumed as a focus-area document.
fn invalid_focus_file() -> AppError {
    fail(
        ss_ai_runtime::ErrorKind::InvalidInput,
        "Unexpected focus-area artifact",
    )
}

/// Reports missing structure that a validated applicability map must provide.
fn invalid_applicability(message: &'static str) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message)
}
