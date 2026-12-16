//! Immutable endpoint resolution and full-document change attribution.

use std::fs::{canonicalize, read_to_string};
use std::mem::swap;
use std::path::{Path, PathBuf};

use ohno::AppError;
use sha2::{Digest, Sha256};
use ss_ai_git::compare;
use ss_ai_runtime::{ErrorKind, Process, caused_by, fail};

use crate::prose::{is_rust_source, rust_doc_comment_lines};
use crate::scopes::{
    full_document_scope, markdown_deletion_anchor, markdown_touched_scopes,
    rust_line_opens_item_body, rust_touched_scopes,
};
use crate::{Comparison, ComparisonKind, Genre, ReadingUnit, SupportingSource};

/// Carries complete documents into one audit initialization.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct FileInput {
    /// Names the audited file on disk.
    pub path: PathBuf,
    /// Overrides the persisted logical evidence path.
    pub label: Option<String>,
}

impl FileInput {
    /// Creates one explicitly labeled audited file.
    #[must_use]
    pub fn new(path: PathBuf, label: Option<String>) -> Self {
        Self { path, label }
    }
}

/// Resolves local Git refs and reads complete changed-document snapshots once.
pub(crate) fn from_git(
    repository: &Path,
    base: &str,
    head: &str,
    requested_comparison: &str,
    process: &dyn Process,
) -> Result<(Comparison, Vec<ReadingUnit>), AppError> {
    let repository = canonicalize(repository).map_err(|error| {
        caused_by(
            ErrorKind::InvalidInput,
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
            ErrorKind::InvalidInput,
            "Comparison must be 'merge-base' or 'exact'",
        ));
    };
    let immutable = compare(process, &repository, &comparison_base, &head_commit)?;
    let mut units = Vec::new();
    for file in immutable.files() {
        let source_path = file.path().to_owned();
        if !is_markdown_source(&source_path) && !is_rust_source(&source_path) {
            continue;
        }
        let baseline_path = file.previous_path().unwrap_or(&source_path);
        let baseline =
            git_blob(&repository, &comparison_base, baseline_path, process)?.unwrap_or_default();
        let content =
            git_blob(&repository, &head_commit, &source_path, process)?.unwrap_or_default();
        let mut changed_baseline_lines = file
            .old_changed_lines()
            .iter()
            .map(|line| usize::try_from(*line).unwrap_or(0))
            .collect::<Vec<_>>();
        let mut changed_head_lines = file
            .new_changed_lines()
            .iter()
            .map(|line| usize::try_from(*line).unwrap_or(0))
            .collect::<Vec<_>>();
        include_deletion_anchors(
            &repository,
            (&comparison_base, &head_commit),
            (baseline_path, &source_path),
            (&baseline, &content, is_rust_source(&source_path)),
            &mut changed_head_lines,
            process,
        )?;
        let touched_scopes = if is_rust_source(&source_path) {
            include_changed_doc_comment_lines(
                &baseline,
                &content,
                &mut changed_baseline_lines,
                &mut changed_head_lines,
            );
            rust_touched_scopes(&content, &changed_head_lines)
        } else {
            markdown_touched_scopes(&content, &changed_head_lines)
        };
        if touched_scopes.is_empty() {
            continue;
        }
        units.push(reading_unit(
            source_path,
            content,
            changed_head_lines,
            touched_scopes,
        ));
    }
    let comparison = Comparison {
        kind: if requested_comparison == "merge-base" {
            ComparisonKind::MergeBase
        } else {
            ComparisonKind::Exact
        },
        base_revision: Some(comparison_base),
        head_revision: Some(head_commit),
        base_ref: Some(base.to_owned()),
        head_ref: Some(head.to_owned()),
        repository: Some(repository.to_string_lossy().into_owned()),
        merge_base,
    };
    Ok((comparison, units))
}

/// Reads complete explicit files into full-document audit scopes.
pub(crate) fn from_files(files: &[FileInput]) -> Result<(Comparison, Vec<ReadingUnit>), AppError> {
    if files.is_empty() {
        return Err(fail(
            ErrorKind::InvalidInput,
            "At least one --file is required",
        ));
    }
    let mut units = Vec::new();
    for file in files {
        let content = read_to_string(&file.path).map_err(|error| {
            caused_by(
                ErrorKind::Io,
                format!("Cannot read {}", file.path.display()),
                error,
            )
        })?;
        let source_path = file
            .label
            .clone()
            .unwrap_or_else(|| file.path.to_string_lossy().into_owned());
        let touched_scopes = full_document_scope(&content);
        let changed_head_lines = (1..=content.lines().count()).collect();
        units.push(reading_unit(
            source_path,
            content,
            changed_head_lines,
            touched_scopes,
        ));
    }
    let comparison = Comparison {
        kind: ComparisonKind::Files,
        base_revision: None,
        head_revision: None,
        base_ref: None,
        head_ref: None,
        repository: None,
        merge_base: None,
    };
    Ok((comparison, units))
}

/// Recognizes Markdown reading units independently of path suffix casing.
fn is_markdown_source(source_path: &str) -> bool {
    source_path.rsplit_once('.').is_some_and(|(_, extension)| {
        extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
    })
}

/// Maps zero-context deletion hunks to surviving head lines at their deletion points.
fn include_deletion_anchors(
    repository: &Path,
    revisions: (&str, &str),
    paths: (&str, &str),
    documents: (&str, &str, bool),
    changed_head_lines: &mut Vec<usize>,
    process: &dyn Process,
) -> Result<(), AppError> {
    let (baseline, content, rust) = documents;
    let (baseline_revision, head_revision) = revisions;
    let (baseline_path, head_path) = paths;
    if content.is_empty() {
        return Ok(());
    }
    let mut arguments = vec![
        "diff".to_owned(),
        "--no-color".to_owned(),
        "--no-ext-diff".to_owned(),
        "--no-textconv".to_owned(),
        "--unified=0".to_owned(),
        "--find-renames".to_owned(),
        baseline_revision.to_owned(),
        head_revision.to_owned(),
        "--".to_owned(),
        baseline_path.to_owned(),
    ];
    if baseline_path != head_path {
        arguments.push(head_path.to_owned());
    }
    let references = arguments.iter().map(String::as_str).collect::<Vec<_>>();
    let output = immutable_git(repository, &references, process)?;
    if !output.success {
        return Err(git_failure(
            "Cannot inspect zero-context Git diff",
            &output.stderr,
        ));
    }
    let diff = String::from_utf8(output.stdout)?;
    append_deletion_anchors(&diff, baseline, content, rust, changed_head_lines);
    Ok(())
}

/// Appends surviving lines that represent pure-deletion hunk locations.
fn append_deletion_anchors(
    diff: &str,
    baseline: &str,
    content: &str,
    rust: bool,
    changed_head_lines: &mut Vec<usize>,
) {
    for line in diff.lines() {
        let Some(hunk) = deletion_hunk(line) else {
            continue;
        };
        if rust {
            append_rust_deletion_anchor(hunk, baseline, content, changed_head_lines);
        } else if let Some(anchor) = markdown_deletion_anchor(content, hunk.new_start) {
            changed_head_lines.push(anchor);
        }
    }
    changed_head_lines.sort_unstable();
    changed_head_lines.dedup();
}

/// Adds the documentation-relevant surviving line for one Rust deletion hunk.
fn append_rust_deletion_anchor(
    hunk: DeletionHunk,
    baseline: &str,
    content: &str,
    changed_head_lines: &mut Vec<usize>,
) {
    let baseline_documentation = rust_doc_comment_lines(baseline);
    let deleted_documentation = baseline_documentation
        .iter()
        .enumerate()
        .skip(hunk.old_start.saturating_sub(1))
        .take(hunk.old_count)
        .any(|(_, documented)| *documented);
    let content_lines = content.lines().collect::<Vec<_>>();
    let content_documentation = rust_doc_comment_lines(content);

    if deleted_documentation {
        for candidate in [hunk.new_start, hunk.new_start.saturating_add(1)] {
            if candidate > 0
                && content_documentation
                    .get(candidate.saturating_sub(1))
                    .copied()
                    .unwrap_or(false)
            {
                changed_head_lines.push(candidate);
            }
        }
        return;
    }

    if hunk
        .new_start
        .checked_sub(1)
        .and_then(|index| content_lines.get(index))
        .is_some_and(|line| rust_line_opens_item_body(line))
    {
        return;
    }
    changed_head_lines.push(hunk.new_start.max(1).min(content_lines.len()));
}

/// Extracts both ranges from a deletion-only unified hunk header.
fn deletion_hunk(line: &str) -> Option<DeletionHunk> {
    let header = line.strip_prefix("@@ -")?;
    let mut ranges = header.split_ascii_whitespace();
    let old_range = ranges.next()?;
    let new_range = ranges.next()?.strip_prefix('+')?;
    let (old_start, old_count) = line_range(old_range)?;
    let (new_start, new_count) = line_range(new_range)?;
    (old_count > 0 && new_count == 0).then_some(DeletionHunk {
        old_start,
        old_count,
        new_start,
    })
}

/// Parses the start and optional count of one unified hunk range.
fn line_range(range: &str) -> Option<(usize, usize)> {
    let (start, count) = range
        .split_once(',')
        .map_or((range, "1"), |(start, count)| (start, count));
    Some((start.parse::<usize>().ok()?, count.parse::<usize>().ok()?))
}

/// Describes the old and new coordinates of a pure-deletion hunk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DeletionHunk {
    /// One-based first deleted baseline line.
    old_start: usize,
    /// Number of baseline lines removed by the hunk.
    old_count: usize,
    /// Head-side boundary after which the deletion occurred.
    new_start: usize,
}

/// Extracts the new-side start only from a deletion-only unified hunk header.
#[cfg(test)]
fn deletion_hunk_new_start(line: &str) -> Option<usize> {
    deletion_hunk(line).map(|hunk| hunk.new_start)
}

/// Adds source coordinates where lexical context changes documentation status or text.
fn include_changed_doc_comment_lines(
    baseline: &str,
    content: &str,
    changed_baseline_lines: &mut Vec<usize>,
    changed_head_lines: &mut Vec<usize>,
) {
    let baseline_projection = rust_doc_comment_projection(baseline);
    let head_projection = rust_doc_comment_projection(content);
    let (projected_baseline, projected_head) =
        changed_lines(&baseline_projection.join("\n"), &head_projection.join("\n"));
    changed_baseline_lines.extend(projected_baseline);
    changed_head_lines.extend(projected_head);
    changed_baseline_lines.sort_unstable();
    changed_baseline_lines.dedup();
    changed_head_lines.sort_unstable();
    changed_head_lines.dedup();
}

/// Projects each source line to either its complete documentation marker and text or blank.
fn rust_doc_comment_projection(source: &str) -> Vec<String> {
    source
        .lines()
        .zip(rust_doc_comment_lines(source))
        .map(|(line, documentation)| {
            if !documentation {
                return String::new();
            }
            let trimmed = line.trim_start();
            if trimmed.starts_with("///") {
                format!(
                    "///{}",
                    trimmed.strip_prefix("///").expect("marker is present")
                )
            } else {
                format!(
                    "//!{}",
                    trimmed.strip_prefix("//!").expect("marker is present")
                )
            }
        })
        .collect()
}

/// Returns exact changed line numbers for a complete old/new pair.
///
/// Hirschberg's divide-and-conquer LCS keeps trace storage linear in one
/// document dimension rather than retaining a dense table for the whole diff.
/// The tuple is `(baseline, head)`, using one-based lines in each document.
#[must_use]
#[expect(
    clippy::indexing_slicing,
    reason = "prefix and suffix lengths bound both line slices, and recursive slice ends are selected from their own lengths"
)]
pub(crate) fn changed_lines(baseline: &str, content: &str) -> (Vec<usize>, Vec<usize>) {
    let baseline = baseline.lines().collect::<Vec<_>>();
    let content = content.lines().collect::<Vec<_>>();
    let mut old_changed = Vec::new();
    let mut new_changed = Vec::new();
    let common_prefix = baseline
        .iter()
        .zip(content.iter())
        .take_while(|(old, new)| old == new)
        .count();
    let old_suffix = &baseline[common_prefix..];
    let new_suffix = &content[common_prefix..];
    let common_suffix = baseline
        .iter()
        .rev()
        .zip(content.iter().rev())
        .take(old_suffix.len().min(new_suffix.len()))
        .take_while(|(old, new)| old == new)
        .count();
    let old_middle = &baseline[common_prefix..baseline.len().saturating_sub(common_suffix)];
    let new_middle = &content[common_prefix..content.len().saturating_sub(common_suffix)];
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
    reason = "length-one guards bound element zero, the old midpoint bounds old slices, inclusive new splits bound new slices, and score rows contain new.len() + 1 entries"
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
        // Retain the first maximum split so repeated lines have stable coordinates.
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
        swap(&mut previous, &mut current);
    }
    previous
}

/// Computes LCS suffix scores indexed by the reversed-new prefix length.
#[expect(
    clippy::indexing_slicing,
    reason = "score rows are constructed with new.len() + 1 entries and next never exceeds new.len()"
)]
fn reverse_lcs_lengths(old: &[&str], new: &[&str]) -> Vec<usize> {
    let mut previous = vec![0_usize; new.len().saturating_add(1)];
    let mut current = previous.clone();
    for old_line in old.iter().rev() {
        current.fill(0);
        for (index, new_line) in new.iter().rev().enumerate() {
            let next = index.saturating_add(1);
            current[next] = if old_line == new_line {
                previous[index].saturating_add(1)
            } else {
                previous[next].max(current[index])
            };
        }
        swap(&mut previous, &mut current);
    }
    previous
}

/// Builds a complete reading unit and binds its exact audited bytes.
fn reading_unit(
    source_path: String,
    content: String,
    changed_head_lines: Vec<usize>,
    touched_scopes: Vec<crate::LineRange>,
) -> ReadingUnit {
    let digest = format!("{:x}", Sha256::digest(content.as_bytes()));
    ReadingUnit {
        source_path,
        // This inexpensive keyword rule is provisional; absent signals use the
        // API-reference grammar because the native trigger model is conservative.
        genre: if content.contains("design") || content.contains("implementation") {
            Genre::DesignDoc
        } else {
            Genre::ApiReference
        },
        content,
        content_sha256: digest,
        changed_head_lines,
        touched_scopes,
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
            ErrorKind::InvalidState,
            "Git returned an invalid commit object ID",
        ));
    }
    Ok(commit)
}

/// Reads one complete UTF-8 blob, returning `None` only for a verified absent path.
fn git_blob(
    repository: &Path,
    revision: &str,
    path: &str,
    process: &dyn Process,
) -> Result<Option<String>, AppError> {
    let object = format!("{revision}:{path}");
    let output = immutable_git(repository, &["show", &object], process)?;
    if output.success {
        return Ok(Some(String::from_utf8(output.stdout)?));
    }
    let probe = immutable_git(repository, &["cat-file", "-e", &object], process)?;
    if !probe.success {
        let listing = immutable_git(
            repository,
            &["ls-tree", "-z", revision, "--", path],
            process,
        )?;
        if listing.success && listing.stdout.is_empty() {
            return Ok(None);
        }
    }
    Err(git_failure(
        &format!("Cannot read Git blob {revision}:{path}"),
        &output.stderr,
    ))
}

/// Loads one supporting source from an immutable Git revision.
pub(crate) fn git_supporting_source(
    repository: &Path,
    revision: &str,
    source_path: &str,
    process: &dyn Process,
) -> Result<SupportingSource, AppError> {
    let object = format!("{revision}:{source_path}");
    let type_output = immutable_git(repository, &["cat-file", "-t", &object], process)?;
    if !type_output.success {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Cannot inspect supporting source {source_path}: {}",
                String::from_utf8_lossy(&type_output.stderr).trim()
            ),
        ));
    }
    if String::from_utf8(type_output.stdout)?.trim() != "blob" {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!("Supporting source must be a Git blob: {source_path}"),
        ));
    }
    let output = immutable_git(repository, &["show", &object], process)?;
    if !output.success {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Cannot load supporting source {source_path}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    let content = String::from_utf8(output.stdout)?;
    Ok(SupportingSource {
        source_path: source_path.to_owned(),
        content_sha256: format!("{:x}", Sha256::digest(content.as_bytes())),
        content,
    })
}

/// Runs one immutable local Git query without a provider or shell boundary.
fn git_text(
    repository: &Path,
    arguments: &[&str],
    process: &dyn Process,
) -> Result<String, AppError> {
    let output = immutable_git(repository, arguments, process)?;
    if !output.success {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Git resolution failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Runs immutable Git queries with repository replacement objects disabled.
fn immutable_git(
    repository: &Path,
    arguments: &[&str],
    process: &dyn Process,
) -> Result<ss_ai_runtime::ProcessOutput, AppError> {
    let mut complete = vec!["-c".to_owned(), "core.replaceRefs=false".to_owned()];
    complete.extend(arguments.iter().map(|argument| (*argument).to_owned()));
    Ok(process.isolated_git(repository, &complete)?)
}

/// Converts one failed Git operation into a contextual input error.
fn git_failure(operation: &str, stderr: &[u8]) -> AppError {
    fail(
        ErrorKind::InvalidInput,
        format!("{operation}: {}", String::from_utf8_lossy(stderr).trim()),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        append_deletion_anchors, changed_lines, deletion_hunk_new_start,
        include_changed_doc_comment_lines,
    };
    use crate::scopes::{markdown_touched_scopes, rust_touched_scopes};

    #[test]
    fn changed_lines_capture_substantive_replacement() {
        let (old, new) = changed_lines("The coordinator acts.\n", "The worker acts.\n");
        assert_eq!(old, [1]);
        assert_eq!(new, [1]);
    }

    #[test]
    fn deletion_hunk_headers_supply_new_side_anchor() {
        assert_eq!(deletion_hunk_new_start("@@ -4 +3,0 @@"), Some(3));
        assert_eq!(deletion_hunk_new_start("@@ -1 +0,0 @@"), Some(0));
        assert_eq!(deletion_hunk_new_start("@@ -1,2 +1,3 @@"), None);
        assert_eq!(deletion_hunk_new_start("-ordinary deleted line"), None);
    }

    #[test]
    fn markdown_deletion_after_blank_line_touches_surviving_section() {
        let baseline = "# Section\nIntro\n\nDeleted prose\nTail\n";
        let content = "# Section\nIntro\n\nTail\n";
        let mut changed = Vec::new();

        append_deletion_anchors("@@ -4 +3,0 @@", baseline, content, false, &mut changed);

        assert_eq!(
            markdown_touched_scopes(content, &changed),
            ranges(&[(1, 4)])
        );
    }

    #[test]
    fn rust_deletion_of_first_doc_line_touches_surviving_doc_block() {
        let baseline = "fn ordinary() {}\n/// Deleted\n/// Survives\nfn item() {}\n";
        let content = "fn ordinary() {}\n/// Survives\nfn item() {}\n";
        let mut changed = Vec::new();

        append_deletion_anchors("@@ -2 +1,0 @@", baseline, content, true, &mut changed);

        assert_eq!(rust_touched_scopes(content, &changed), ranges(&[(2, 2)]));
    }

    #[test]
    fn rust_deletion_inside_item_body_does_not_touch_item_documentation() {
        let baseline = "/// Contract\nfn item() {\n    deleted();\n}\n";
        let content = "/// Contract\nfn item() {\n}\n";
        let mut changed = Vec::new();

        append_deletion_anchors("@@ -3 +2,0 @@", baseline, content, true, &mut changed);

        assert!(rust_touched_scopes(content, &changed).is_empty());
    }

    #[test]
    fn rust_deletion_inside_generic_item_body_does_not_touch_documentation() {
        let baseline = "/// Contract\nfn item<T, U>() {\n    deleted();\n}\n";
        let content = "/// Contract\nfn item<T, U>() {\n}\n";
        let mut changed = Vec::new();

        append_deletion_anchors("@@ -3 +2,0 @@", baseline, content, true, &mut changed);

        assert!(rust_touched_scopes(content, &changed).is_empty());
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
    fn changed_lines_identify_distant_edits_in_large_inputs() {
        #[cfg(miri)]
        let line_count = 202;
        #[cfg(not(miri))]
        let line_count = 5_002;
        let old = (0..line_count)
            .map(|index| match index {
                0 => "old first".to_owned(),
                _ if index == line_count - 1 => "old last".to_owned(),
                _ => format!("unchanged line {index}"),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let new = (0..line_count)
            .map(|index| match index {
                0 => "new first".to_owned(),
                _ if index == line_count - 1 => "new last".to_owned(),
                _ => format!("unchanged line {index}"),
            })
            .collect::<Vec<_>>()
            .join("\n");

        let (old_changed, new_changed) = changed_lines(&old, &new);

        assert_eq!(old_changed, [1, line_count]);
        assert_eq!(new_changed, [1, line_count]);
    }

    #[test]
    fn lexical_context_changes_include_exposed_and_hidden_doc_comment_lines() {
        for (baseline, content, expected_old, expected_new) in [
            (
                "/*\n/// Contract\n*/\n",
                "/// Contract\n",
                vec![1, 2, 3],
                vec![1],
            ),
            (
                "/// Contract\n",
                "const TEXT: &str = r#\"\n/// Contract\n\"#;\n",
                vec![1],
                vec![1, 2, 3],
            ),
        ] {
            let mut old_lines = changed_lines(baseline, content).0;
            let mut new_lines = changed_lines(baseline, content).1;
            include_changed_doc_comment_lines(baseline, content, &mut old_lines, &mut new_lines);
            assert_eq!(old_lines, expected_old);
            assert_eq!(new_lines, expected_new);
        }
    }

    /// Builds concise expected scopes while keeping tests independent of constructors.
    fn ranges(values: &[(usize, usize)]) -> Vec<crate::LineRange> {
        values
            .iter()
            .map(|(start, end)| crate::LineRange {
                start_line: std::num::NonZeroUsize::new(*start).unwrap(),
                end_line: std::num::NonZeroUsize::new(*end).unwrap(),
            })
            .collect()
    }
}
