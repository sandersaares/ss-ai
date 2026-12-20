//! Verifies and loads content-bound user focus areas for downstream assessment.
#![allow(
    clippy::indexing_slicing,
    reason = "Glob matching indexes tables bounded by validated path lengths"
)]
#![allow(
    clippy::arithmetic_side_effects,
    reason = "Glob counters are bounded by the loaded path and pattern lengths"
)]

use std::fs;
use std::mem;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde_json::Value;
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{Clock, LockMode, ResourceLock, fail};

use crate::focus_area_generation::{self, OperationLock};
use crate::focus_area_groups::NecessaryPathScope;
use crate::focus_area_render::{
    ApplicabilityAlternative, FocusAreaCatalog, catalog_area, complete_for_autoreapprove,
};

/// One verified reviewer document and its catalog applicability alternatives.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal consumer exposes a fixed verified preparation record"
)]
pub struct PreparedFocusArea {
    /// Stable published focus-area identifier.
    pub id: String,
    /// User-visible focus-area title.
    pub title: String,
    /// Absolute immutable rendered document path.
    pub file_path: PathBuf,
    /// SHA-256 of the complete rendered file.
    pub file_sha256: String,
    /// Included immutable source section identifiers.
    pub chapter_ids: Vec<String>,
    /// Serialized catalog alternatives used by downstream path filtering.
    pub applicability_map: Value,
}

/// A source-bound set of complete user-instruction focus areas.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal consumer exposes a fixed verified preparation record"
)]
pub struct VerifiedUserFocusAreas {
    /// SHA-256 identity of the verified instruction source tree.
    pub source_digest: String,
    /// Focus areas ordered by identifier.
    pub focus_areas: Vec<PreparedFocusArea>,
}

/// Loads only complete, user-scoped, content-bound focus-area artifacts.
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
    let catalog = FocusAreaCatalog::parse(&fs::read(published.join("catalog.json"))?)?;
    if !complete_for_autoreapprove(&catalog) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Degraded focus-area publication cannot authorize reapproval",
        ));
    }
    let focus_directory = published.join("focus-areas");
    let paths = focus_files(&focus_directory)?;
    let mut focus_areas = Vec::with_capacity(paths.len());
    for path in paths {
        let id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.strip_prefix("focus-"))
            .ok_or_else(invalid_focus_file)?
            .to_owned();
        let area = catalog_area(&catalog, &id)?;
        let bytes = fs::read(&path)?;
        if bytes_hash(&bytes).to_ascii_lowercase() != area.sha256 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Focus-area document differs from its catalog identity",
            ));
        }
        focus_areas.push(PreparedFocusArea {
            id,
            title: area.title.clone(),
            file_path: path,
            file_sha256: area.sha256.clone(),
            chapter_ids: area.section_ids.clone(),
            applicability_map: serde_json::to_value(&area.applicability)?,
        });
    }
    if catalog.focus_areas.len() != focus_areas.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Published focus areas differ from catalog entries",
        ));
    }
    focus_areas.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(VerifiedUserFocusAreas {
        source_digest,
        focus_areas,
    })
}

/// Reports whether a focus area applies to any changed path.
///
/// Missing scope or uncertainty remains applicable so incomplete evidence never
/// causes semantic guidance to be discarded.
///
/// # Errors
///
/// Returns an error for a malformed catalog alternative or unsupported glob.
pub fn focus_area_applies_to_paths(
    applicability_map: Option<&Value>,
    changed_paths: &[&str],
) -> Result<bool, AppError> {
    let Some(map) = applicability_map else {
        return Ok(true);
    };
    let contexts: Vec<ApplicabilityAlternative> =
        serde_json::from_value(map.clone()).map_err(|error| {
            ss_ai_runtime::caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid focus-area applicability catalog",
                error,
            )
        })?;
    if contexts.is_empty()
        || contexts.iter().any(|context| {
            !context.uncertainties.is_empty() || context.necessary_path_scope.is_none()
        })
        || changed_paths
            .iter()
            .any(|path| !path.replace('\\', "/").is_ascii())
    {
        return Ok(true);
    }
    for changed in changed_paths {
        let changed = changed.replace('\\', "/");
        for context in &contexts {
            let scope = context
                .necessary_path_scope
                .as_ref()
                .ok_or_else(|| invalid_applicability("Missing necessary path scope"))?;
            if scope_matches(scope, &changed)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Matches the intentionally small repository path glob language.
fn scope_matches(scope: &NecessaryPathScope, path: &str) -> Result<bool, AppError> {
    let path: Vec<_> = path.split('/').collect();
    for pattern in &scope.include {
        if pattern.is_empty() {
            return Err(invalid_applicability("Invalid path alternative"));
        }
        let full = if scope.base == "." {
            pattern.clone()
        } else {
            format!("{}/{}", scope.base, pattern)
        };
        let segments: Vec<_> = full.split('/').collect();
        if segments.iter().any(|segment| {
            segment.is_empty()
                || matches!(*segment, "." | "..")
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

/// Matches a path segment without crossing directory separators.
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

/// Counts files while rejecting all source namespaces except `external`.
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

/// Counts ordinary files recursively without accepting links.
fn count_files(path: &Path) -> Result<usize, AppError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || (!metadata.is_file() && !metadata.is_dir()) {
        return Err(invalid_snapshot_file());
    }
    if metadata.is_file() {
        return Ok(1);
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

/// Lists only expected generated focus-area Markdown files.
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

fn invalid_snapshot_file() -> AppError {
    fail(
        ss_ai_runtime::ErrorKind::InvalidInput,
        "Instruction snapshot contains an unsupported entry",
    )
}

fn invalid_focus_file() -> AppError {
    fail(
        ss_ai_runtime::ErrorKind::InvalidInput,
        "Unexpected focus-area artifact",
    )
}

fn invalid_applicability(message: &'static str) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message)
}
