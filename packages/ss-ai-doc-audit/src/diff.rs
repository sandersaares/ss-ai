//! Immutable endpoint resolution and full-document change attribution.

use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use sha2::{Digest, Sha256};
use ss_ai_git::compare;
use ss_ai_runtime::{Process, caused_by, fail};

use crate::model::{Comparison, ComparisonKind, Genre, ReadingUnit};

/// Carries complete documents into one audit initialization.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct FileInput {
    /// Names the audited file on disk.
    pub path: PathBuf,
    /// Names an optional old-side file on disk.
    pub baseline: Option<PathBuf>,
    /// Overrides the persisted logical evidence path.
    pub label: Option<String>,
}

impl FileInput {
    /// Creates one explicit audited file and optional positional baseline binding.
    #[must_use]
    #[inline]
    pub fn new(path: PathBuf, baseline: Option<PathBuf>, label: Option<String>) -> Self {
        Self {
            path,
            baseline,
            label,
        }
    }
}

/// Resolves local Git refs and reads complete changed-document snapshots once.
pub fn from_git(
    repository: &Path,
    base: &str,
    head: &str,
    requested_comparison: &str,
    process: &dyn Process,
) -> Result<(Comparison, Vec<ReadingUnit>), AppError> {
    let repository = fs::canonicalize(repository).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot access documentation repository",
            error,
        )
    })?;
    let base_commit = resolve_commit(&repository, base, process)?;
    let head_commit = resolve_commit(&repository, head, process)?;
    let (comparison_base, merge_base) = if requested_comparison == "merge-base" {
        let merge_base = git_text(
            &repository,
            &["merge-base", &base_commit, &head_commit],
            process,
        )?;
        (merge_base.clone(), Some(merge_base))
    } else if requested_comparison == "exact" {
        (base_commit, None)
    } else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Comparison must be 'merge-base' or 'exact'",
        ));
    };
    let immutable = compare(process, &repository, &comparison_base, &head_commit)?;
    let mut units = Vec::new();
    for file in immutable.files() {
        let source_path = file.path().to_owned();
        if !source_path.ends_with(".md") && !source_path.ends_with(".markdown") {
            continue;
        }
        let baseline_path = file.previous_path().unwrap_or(&source_path);
        let baseline =
            git_blob(&repository, &comparison_base, baseline_path, process)?.unwrap_or_default();
        let content =
            git_blob(&repository, &head_commit, &source_path, process)?.unwrap_or_default();
        units.push(reading_unit(
            source_path,
            baseline,
            content,
            file.old_changed_lines()
                .iter()
                .map(|line| usize::try_from(*line).unwrap_or(0))
                .collect(),
            file.new_changed_lines()
                .iter()
                .map(|line| usize::try_from(*line).unwrap_or(0))
                .collect(),
        ));
    }
    let comparison = Comparison {
        kind: if requested_comparison == "merge-base" {
            ComparisonKind::MergeBase
        } else {
            ComparisonKind::Exact
        },
        base_revision: comparison_base,
        head_revision: Some(head_commit),
        base_ref: Some(base.to_owned()),
        head_ref: Some(head.to_owned()),
        repository: Some(repository.to_string_lossy().into_owned()),
        merge_base,
    };
    Ok((comparison, units))
}

/// Reads explicit file pairs and applies an empty baseline where no old file is supplied.
pub fn from_files(files: &[FileInput]) -> Result<(Comparison, Vec<ReadingUnit>), AppError> {
    if files.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "At least one --file is required",
        ));
    }
    let mut units = Vec::new();
    for file in files {
        let content = fs::read_to_string(&file.path).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                format!("Cannot read {}", file.path.display()),
                error,
            )
        })?;
        let baseline = file
            .baseline
            .as_deref()
            .map(fs::read_to_string)
            .transpose()
            .map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot read baseline document",
                    error,
                )
            })?
            .unwrap_or_default();
        let source_path = file
            .label
            .clone()
            .unwrap_or_else(|| file.path.to_string_lossy().into_owned());
        let (changed_baseline_lines, changed_head_lines) = changed_lines(&baseline, &content);
        units.push(reading_unit(
            source_path,
            baseline,
            content,
            changed_baseline_lines,
            changed_head_lines,
        ));
    }
    let comparison = Comparison {
        kind: ComparisonKind::Files,
        base_revision: if units.iter().any(|unit| !unit.baseline.is_empty()) {
            "explicit-baseline".to_owned()
        } else {
            "empty-baseline".to_owned()
        },
        head_revision: None,
        base_ref: None,
        head_ref: None,
        repository: None,
        merge_base: None,
    };
    Ok((comparison, units))
}

/// Returns changed line numbers for a complete old/new pair using a line LCS.
#[must_use]
#[expect(
    clippy::indexing_slicing,
    reason = "the table dimensions and cursor bounds are constructed by the loops below"
)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "the table indices are products of loop-bounded document line counts"
)]
pub fn changed_lines(baseline: &str, content: &str) -> (Vec<usize>, Vec<usize>) {
    let old = baseline.lines().collect::<Vec<_>>();
    let new = content.lines().collect::<Vec<_>>();
    let mut old_changed = Vec::new();
    let mut new_changed = Vec::new();
    let common_prefix = old
        .iter()
        .zip(new.iter())
        .take_while(|(old, new)| old == new)
        .count();
    let old_suffix = &old[common_prefix..];
    let new_suffix = &new[common_prefix..];
    let common_suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(old_suffix.len().min(new_suffix.len()))
        .take_while(|(old, new)| old == new)
        .count();
    let old_middle = &old[common_prefix..old.len().saturating_sub(common_suffix)];
    let new_middle = &new[common_prefix..new.len().saturating_sub(common_suffix)];
    let columns = new_middle.len().saturating_add(1);
    let mut lengths = vec![0; old_middle.len().saturating_add(1) * columns];
    for old_index in (0..old_middle.len()).rev() {
        for new_index in (0..new_middle.len()).rev() {
            let value = if old_middle[old_index] == new_middle[new_index] {
                1_usize.saturating_add(lengths[(old_index + 1) * columns + new_index + 1])
            } else {
                lengths[(old_index + 1) * columns + new_index]
                    .max(lengths[old_index * columns + new_index + 1])
            };
            lengths[old_index * columns + new_index] = value;
        }
    }
    let (mut old_index, mut new_index) = (0, 0);
    while old_index < old_middle.len() || new_index < new_middle.len() {
        if old_index < old_middle.len()
            && new_index < new_middle.len()
            && old_middle[old_index] == new_middle[new_index]
        {
            old_index = old_index.saturating_add(1);
            new_index = new_index.saturating_add(1);
        } else if old_index < old_middle.len()
            && (new_index == new_middle.len()
                || lengths[(old_index + 1) * columns + new_index]
                    >= lengths[old_index * columns + new_index + 1])
        {
            old_changed.push(common_prefix.saturating_add(old_index).saturating_add(1));
            old_index = old_index.saturating_add(1);
        } else {
            new_changed.push(common_prefix.saturating_add(new_index).saturating_add(1));
            new_index = new_index.saturating_add(1);
        }
    }
    (old_changed, new_changed)
}

/// Builds a complete reading unit and binds its exact audited bytes.
fn reading_unit(
    source_path: String,
    baseline: String,
    content: String,
    changed_baseline_lines: Vec<usize>,
    changed_head_lines: Vec<usize>,
) -> ReadingUnit {
    let digest = format!("{:x}", Sha256::digest(content.as_bytes()));
    ReadingUnit {
        source_path,
        genre: if content.contains("design") || content.contains("implementation") {
            Genre::DesignDoc
        } else {
            Genre::ApiReference
        },
        baseline,
        content,
        content_sha256: digest,
        changed_head_lines,
        changed_baseline_lines,
    }
}

/// Resolves one input ref to a complete commit object once.
fn resolve_commit(
    repository: &Path,
    reference: &str,
    process: &dyn Process,
) -> Result<String, AppError> {
    let revision = format!("{reference}^{{commit}}");
    let commit = git_text(
        repository,
        &["rev-parse", "--verify", "--end-of-options", &revision],
        process,
    )?;
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Git returned an invalid commit object ID",
        ));
    }
    Ok(commit)
}

/// Reads one complete UTF-8 blob, treating a missing side of a rename or deletion as empty.
fn git_blob(
    repository: &Path,
    revision: &str,
    path: &str,
    process: &dyn Process,
) -> Result<Option<String>, AppError> {
    let object = format!("{revision}:{path}");
    let output = process.isolated_git(repository, &["show".to_owned(), object])?;
    if !output.success {
        return Ok(None);
    }
    Ok(Some(String::from_utf8(output.stdout)?))
}

/// Runs one immutable local Git query without a provider or shell boundary.
fn git_text(
    repository: &Path,
    arguments: &[&str],
    process: &dyn Process,
) -> Result<String, AppError> {
    let arguments = arguments
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect::<Vec<_>>();
    let output = process.isolated_git(repository, &arguments)?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Git resolution failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::changed_lines;

    #[test]
    fn changed_lines_capture_substantive_replacement() {
        let (old, new) = changed_lines("The coordinator acts.\n", "The worker acts.\n");
        assert_eq!(old, [1]);
        assert_eq!(new, [1]);
    }

    #[test]
    fn changed_lines_preserve_unchanged_middle_lines_between_edits() {
        let (old, new) = changed_lines(
            "Before changed.\nrejected alias\nAfter changed.\n",
            "Before edited.\nrejected alias\nAfter edited.\n",
        );

        assert_eq!(old, [1, 3]);
        assert_eq!(new, [1, 3]);
    }
}
