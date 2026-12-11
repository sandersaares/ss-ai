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

/// Returns exact changed line numbers for a complete old/new pair.
///
/// Hirschberg's divide-and-conquer LCS keeps trace storage linear in one
/// document dimension rather than retaining a dense table for the whole diff.
#[must_use]
#[expect(
    clippy::indexing_slicing,
    reason = "common-prefix and common-suffix lengths are bounded by both line slices"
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
    record_changed_lines(
        old_middle,
        new_middle,
        common_prefix,
        common_prefix,
        &mut old_changed,
        &mut new_changed,
    );
    (old_changed, new_changed)
}

/// Recursively partitions one LCS problem while retaining only a pair of linear scores.
#[expect(
    clippy::indexing_slicing,
    reason = "the split is selected from old indices and terminates on length-one bases"
)]
fn record_changed_lines(
    old: &[&str],
    new: &[&str],
    old_offset: usize,
    new_offset: usize,
    old_changed: &mut Vec<usize>,
    new_changed: &mut Vec<usize>,
) {
    if old.is_empty() {
        new_changed
            .extend((0..new.len()).map(|index| new_offset.saturating_add(index).saturating_add(1)));
        return;
    }
    if new.is_empty() {
        old_changed
            .extend((0..old.len()).map(|index| old_offset.saturating_add(index).saturating_add(1)));
        return;
    }
    if old.len() == 1 {
        if let Some(position) = new.iter().position(|line| *line == old[0]) {
            new_changed.extend(
                (0..position).map(|index| new_offset.saturating_add(index).saturating_add(1)),
            );
            new_changed.extend(
                (position.saturating_add(1)..new.len())
                    .map(|index| new_offset.saturating_add(index).saturating_add(1)),
            );
        } else {
            old_changed.push(old_offset.saturating_add(1));
            new_changed.extend(
                (0..new.len()).map(|index| new_offset.saturating_add(index).saturating_add(1)),
            );
        }
        return;
    }
    if new.len() == 1 {
        if let Some(position) = old.iter().position(|line| *line == new[0]) {
            old_changed.extend(
                (0..position).map(|index| old_offset.saturating_add(index).saturating_add(1)),
            );
            old_changed.extend(
                (position.saturating_add(1)..old.len())
                    .map(|index| old_offset.saturating_add(index).saturating_add(1)),
            );
        } else {
            old_changed.extend(
                (0..old.len()).map(|index| old_offset.saturating_add(index).saturating_add(1)),
            );
            new_changed.push(new_offset.saturating_add(1));
        }
        return;
    }

    let old_split = old
        .len()
        .checked_div(2)
        .expect("division by the nonzero midpoint divisor is always defined");
    let new_split = {
        let forward = lcs_lengths(&old[..old_split], new);
        let backward = reverse_lcs_lengths(&old[old_split..], new);
        let mut best_split = 0;
        let mut best_length = 0;
        for split in 0..=new.len() {
            let length = forward[split].saturating_add(backward[new.len().saturating_sub(split)]);
            if length > best_length {
                best_split = split;
                best_length = length;
            }
        }
        best_split
    };
    record_changed_lines(
        &old[..old_split],
        &new[..new_split],
        old_offset,
        new_offset,
        old_changed,
        new_changed,
    );
    record_changed_lines(
        &old[old_split..],
        &new[new_split..],
        old_offset.saturating_add(old_split),
        new_offset.saturating_add(new_split),
        old_changed,
        new_changed,
    );
}

/// Computes LCS prefix lengths while retaining only the current and previous rows.
#[expect(
    clippy::indexing_slicing,
    reason = "every row access is bounded by the constructed row length"
)]
fn lcs_lengths(old: &[&str], new: &[&str]) -> Vec<usize> {
    let mut previous = vec![0_usize; new.len().saturating_add(1)];
    let mut current = previous.clone();
    for old_line in old {
        current.fill(0);
        for (index, new_line) in new.iter().enumerate() {
            let next = index.saturating_add(1);
            current[next] = if old_line == new_line {
                previous[index].saturating_add(1)
            } else {
                previous[next].max(current[index])
            };
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous
}

/// Computes LCS suffix scores indexed by the reversed-new prefix length.
fn reverse_lcs_lengths(old: &[&str], new: &[&str]) -> Vec<usize> {
    let new_reversed = new.iter().rev().copied().collect::<Vec<_>>();
    let old_reversed = old.iter().rev().copied().collect::<Vec<_>>();
    lcs_lengths(&old_reversed, &new_reversed)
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

    #[test]
    fn changed_lines_handle_distant_edits_with_bounded_memory() {
        let line_count = 5_002;
        let old = (0..line_count)
            .map(|index| match index {
                0 => "old first".to_owned(),
                5_001 => "old last".to_owned(),
                _ => format!("unchanged line {index}"),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let new = (0..line_count)
            .map(|index| match index {
                0 => "new first".to_owned(),
                5_001 => "new last".to_owned(),
                _ => format!("unchanged line {index}"),
            })
            .collect::<Vec<_>>()
            .join("\n");

        let (old_changed, new_changed) = changed_lines(&old, &new);

        assert_eq!(old_changed, [1, line_count]);
        assert_eq!(new_changed, [1, line_count]);
    }
}
