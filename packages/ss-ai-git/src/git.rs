use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::str;

use ohno::{AppError, EnrichableExt};
use serde::Serialize;

use crate::Process;
use crate::git_diff::decode_path;
use crate::{FileDiff, parse};
use ss_ai_runtime::{caused_by, fail};

/// Identifies the endpoint change Git reported for one path.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum GitFileChangeStatus {
    /// The new endpoint contains a path absent from the old endpoint.
    Added,
    /// The path changed content at both endpoints.
    Modified,
    /// The old endpoint contains a path absent from the new endpoint.
    Deleted,
    /// Git associated an old path with a new path.
    Renamed,
    /// Git associated a copied path with its source.
    Copied,
    /// Git reported a change to the path's object type.
    TypeChanged,
}

/// Binds one Git name-status record to endpoint blob sizes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DiffNameStatusEntry {
    /// Source path for rename and copy records.
    pub old_path: Option<String>,
    /// Destination path, or the changed path for non-pair records.
    pub path: String,
    /// Endpoint operation reported by Git.
    pub status: GitFileChangeStatus,
    /// Blob size at the old endpoint when that endpoint exists.
    pub pre_size_bytes: Option<u64>,
    /// Blob size at the new endpoint when that endpoint exists.
    pub post_size_bytes: Option<u64>,
}

/// Exact endpoint comparison shared by review anchoring and change assessment.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    pub(crate) old_commit: String,
    pub(crate) new_commit: String,
    pub(crate) files: Vec<FileDiff>,
}

/// Describes one checkout registered in Git's worktree metadata.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WorktreeInfo {
    /// Canonical repository-relative worktree path supplied by Git.
    pub path: PathBuf,
    /// Commit currently checked out when this entry has a branch or detached HEAD.
    pub head: Option<String>,
    /// Whether the entry represents a detached checkout.
    pub detached: bool,
    /// Whether the entry represents the main bare repository.
    pub bare: bool,
    /// Whether Git reports that the worktree metadata can be pruned.
    pub prunable: bool,
    /// Whether Git reports that the worktree registration is locked.
    pub locked: bool,
}

/// Binds one post-anchor commit to the repository paths introduced by it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_structs,
    reason = "post-anchor chronology is a closed cross-package transport record"
)]
pub struct PostAnchorCommit {
    /// Full immutable commit object identifier.
    pub commit_id: String,
    /// Local Git committer timestamp used only as a chronology cross-check.
    pub committed_at: String,
    /// Immediate parent object identifiers used to prove ancestry, not list order.
    pub parent_commit_ids: Vec<String>,
    /// Distinct repository paths changed by this commit in sorted order.
    pub changed_paths: Vec<String>,
}

/// Separates machine fields and arbitrary NUL-delimited Git paths in one history read.
const POST_ANCHOR_HISTORY_FORMAT: &str = "%x00%x1e%x00%H%x00%P%x00%cI";

/// The format's record marker cannot occur in a path because Git paths cannot contain NUL.
const POST_ANCHOR_RECORD_MARKER: &[u8] = b"\0\x1e\0";

impl Comparison {
    /// Returns the exact old commit identifier supplied for this comparison.
    #[inline]
    #[must_use]
    pub fn old_commit(&self) -> &str {
        &self.old_commit
    }

    /// Returns the exact new commit identifier supplied for this comparison.
    #[inline]
    #[must_use]
    pub fn new_commit(&self) -> &str {
        &self.new_commit
    }

    /// Returns the changed files in comparison order.
    #[inline]
    #[must_use]
    pub fn files(&self) -> &[FileDiff] {
        &self.files
    }
}

/// Reads committed content without external diff or text conversion programs.
pub fn compare(
    process: &dyn Process,
    repository: &Path,
    old: &str,
    new: &str,
) -> Result<Comparison, AppError> {
    let repository = git_path_text(repository)?;
    for commit in [old, new] {
        validate_commit(commit)?;
    }
    git(process, &repository, &["rev-parse", "--git-dir"]).map_err(|error| {
        error.enrich(format!(
            "There is no readable Git repository at '{repository}'"
        ))
    })?;
    for commit in [old, new] {
        let kind = git(process, &repository, &["cat-file", "-t", commit]).map_err(|error| {
            error.enrich(format!(
                "Commit {commit} must be fetched into the repository before comparison"
            ))
        })?;
        if kind != b"commit\n" {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Object {commit} is not a Git commit"),
            ));
        }
    }
    // Context matches hosting-service comment anchors. Explicit endpoints, not
    // three-dot syntax, retain removals after source history is rewritten.
    let output = git(
        process,
        &repository,
        &[
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-relative",
            "--no-textconv",
            "--submodule=short",
            "--ignore-submodules=none",
            "--find-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--unified=3",
            old,
            new,
            "--",
        ],
    )?;
    let text = String::from_utf8(output)?;
    Ok(Comparison {
        old_commit: old.to_owned(),
        new_commit: new.to_owned(),
        files: parse(&text)?,
    })
}

/// Rejects revisions and command options where immutable object IDs are required.
fn validate_commit(commit: &str) -> Result<(), AppError> {
    // Git supports SHA-1 and SHA-256 object formats; abbreviated IDs are ambiguous.
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Supply a full Git commit object ID",
        ));
    }
    Ok(())
}

/// Resolves `HEAD` from the explicitly selected repository.
pub fn rev_parse_head(process: &dyn Process, repo_root: &Path) -> Result<String, AppError> {
    let output = git_repository(process, repo_root, &["rev-parse", "--verify", "HEAD"])?;
    let commit = String::from_utf8(output)?.trim().to_ascii_lowercase();
    validate_commit(&commit)?;
    Ok(commit)
}

/// Verifies that a full object ID identifies a commit in the repository.
pub fn verify_commit_exists(
    process: &dyn Process,
    repo_root: &Path,
    commit: &str,
) -> Result<(), AppError> {
    validate_commit(commit)?;
    let repository = git_path_text(repo_root)?;
    let local_arguments = [
        "--no-pager",
        "--no-replace-objects",
        "--no-lazy-fetch",
        "-C",
        &repository,
        "cat-file",
        "-t",
        commit,
    ]
    .map(str::to_owned);
    let local = process.execute("git", &local_arguments, &[])?;
    if local.success {
        return verify_commit_type(&local.stdout, commit);
    }

    let partial_clone = is_partial_clone(process, repo_root)?;
    let promisor = if partial_clone {
        Some(
            process.execute(
                "git",
                &[
                    "--no-pager",
                    "--no-replace-objects",
                    "-C",
                    &repository,
                    "cat-file",
                    "-t",
                    commit,
                ]
                .map(str::to_owned),
                &[],
            )?,
        )
    } else {
        None
    };
    if let Some(promisor) = &promisor
        && promisor.success
    {
        return verify_commit_type(&promisor.stdout, commit);
    }

    let stderr = match promisor {
        Some(output) => format!(
            "local probe: {}; promisor fetch: {}",
            String::from_utf8_lossy(&local.stderr).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        None => String::from_utf8_lossy(&local.stderr).trim().to_owned(),
    };
    Err(fail(
        ss_ai_runtime::ErrorKind::Io,
        format!(
            "Unable to resolve commit {commit} in Git repository \"{repository}\" (partial clone: {partial_clone}). Git stderr: {stderr}. Run `git -C \"{repository}\" fetch origin {commit}` with valid credentials, or provide a complete clone containing the commit."
        ),
    ))
}

/// Reads exact endpoint paths and blob sizes for a committed range.
///
/// # Errors
///
/// Returns an error for invalid commits, include paths, malformed Git output, or
/// a repository that cannot supply the endpoint blobs.
pub fn diff_name_status_with_sizes(
    process: &dyn Process,
    repo_root: &Path,
    old_commit: &str,
    new_commit: &str,
    include_paths: &[PathBuf],
) -> Result<Vec<DiffNameStatusEntry>, AppError> {
    validate_commit(old_commit)?;
    validate_commit(new_commit)?;
    let path_refs = include_paths
        .iter()
        .map(PathBuf::as_path)
        .collect::<Vec<_>>();
    let output = git_repository_paths(
        process,
        repo_root,
        &[
            "diff",
            "--name-status",
            "-z",
            "--find-renames",
            "--find-copies",
            old_commit,
            new_commit,
            "--",
        ],
        &path_refs,
    )?;
    let mut records = parse_name_status(&output)?;
    let mut specs = Vec::new();
    for record in &records {
        if record.status == GitFileChangeStatus::Deleted
            || record.status == GitFileChangeStatus::Renamed
            || record.status == GitFileChangeStatus::Copied
        {
            specs.push(format!(
                "{old_commit}:{}",
                record.old_path.as_deref().unwrap_or(record.path.as_str())
            ));
        } else if record.status == GitFileChangeStatus::Modified
            || record.status == GitFileChangeStatus::TypeChanged
        {
            specs.push(format!("{old_commit}:{}", record.path));
        }
        if record.status != GitFileChangeStatus::Deleted {
            specs.push(format!("{new_commit}:{}", record.path));
        }
    }
    let sizes = if specs.is_empty() {
        Vec::new()
    } else {
        object_sizes(process, repo_root, &specs)?
    };
    let mut sizes = sizes.into_iter();
    for record in &mut records {
        if record.status == GitFileChangeStatus::Deleted
            || record.status == GitFileChangeStatus::Renamed
            || record.status == GitFileChangeStatus::Copied
            || record.status == GitFileChangeStatus::Modified
            || record.status == GitFileChangeStatus::TypeChanged
        {
            record.pre_size_bytes = Some(sizes.next().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "Git object-size batch omitted a pre-change record",
                )
            })??);
        }
        if record.status != GitFileChangeStatus::Deleted {
            record.post_size_bytes = Some(sizes.next().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "Git object-size batch omitted a post-change record",
                )
            })??);
        }
    }
    if sizes.next().is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            "Git returned unexpected extra object-size records",
        ));
    }
    Ok(records)
}

/// Parses Git's stable NUL-delimited name-status format.
fn parse_name_status(output: &[u8]) -> Result<Vec<DiffNameStatusEntry>, AppError> {
    let mut fields = output
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    let mut entries = Vec::new();
    while let Some(status) = fields.next() {
        let status = str::from_utf8(status)?;
        let status = status.trim_end_matches('\n');
        let kind = match status.as_bytes().first().copied() {
            Some(b'A') => GitFileChangeStatus::Added,
            Some(b'M') => GitFileChangeStatus::Modified,
            Some(b'D') => GitFileChangeStatus::Deleted,
            Some(b'R') => GitFileChangeStatus::Renamed,
            Some(b'C') => GitFileChangeStatus::Copied,
            Some(b'T') => GitFileChangeStatus::TypeChanged,
            _ => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "Git returned an unknown name-status value",
                ));
            }
        };
        let paired = matches!(
            kind,
            GitFileChangeStatus::Renamed | GitFileChangeStatus::Copied
        );
        let first = String::from_utf8(
            fields
                .next()
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Io,
                        "Git name-status record lacks a path",
                    )
                })?
                .to_vec(),
        )?;
        let (old_path, path) = if paired {
            (
                Some(first),
                String::from_utf8(
                    fields
                        .next()
                        .ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::Io,
                                "Git paired name-status record lacks its destination",
                            )
                        })?
                        .to_vec(),
                )?,
            )
        } else {
            (None, first)
        };
        entries.push(DiffNameStatusEntry {
            old_path,
            path,
            status: kind,
            pre_size_bytes: None,
            post_size_bytes: None,
        });
    }
    Ok(entries)
}

/// Reads all requested endpoint object sizes in one batched Git process.
fn object_sizes(
    process: &dyn Process,
    repo_root: &Path,
    specs: &[String],
) -> Result<Vec<Result<u64, AppError>>, AppError> {
    let repository = git_path_text(repo_root)?;
    let arguments = vec![
        "--no-pager".to_owned(),
        "--no-replace-objects".to_owned(),
        "-C".to_owned(),
        repository,
        "cat-file".to_owned(),
        "--batch-check=%(objectsize)".to_owned(),
    ];
    let input = format!("{}\n", specs.join("\n")).into_bytes();
    let output = process.execute("git", &arguments, &input)?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Git object-size batch failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    let text = String::from_utf8(output.stdout)?;
    let lines = text.lines().collect::<Vec<_>>();
    if lines.len() != specs.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            "Git object-size batch returned an unexpected record count",
        ));
    }
    Ok(lines
        .into_iter()
        .map(|line| {
            if line == "missing" || line.ends_with(" missing") {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "A required Git endpoint blob is missing",
                ));
            }
            line.parse::<u64>().map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Git returned an invalid object size",
                    error,
                )
                .into()
            })
        })
        .collect())
}

/// Reports whether any configured remote is a partial-clone promisor.
///
/// # Errors
///
/// Returns an error when Git cannot inspect repository configuration.
pub fn is_partial_clone(process: &dyn Process, repo_root: &Path) -> Result<bool, AppError> {
    let repository = git_path_text(repo_root)?;
    let output = process.execute(
        "git",
        &[
            "--no-pager".to_owned(),
            "--no-replace-objects".to_owned(),
            "-C".to_owned(),
            repository,
            "config".to_owned(),
            "--get-regexp".to_owned(),
            r"^(remote\..*\.(promisor|partialclonefilter)|extensions\.partialclone)$".to_owned(),
        ],
        &[],
    )?;
    if !output.success {
        if output.exit_code == Some(1) {
            return Ok(false);
        }
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Git partial-clone configuration read failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(String::from_utf8(output.stdout)?.lines().any(|line| {
        let mut fields = line.split_whitespace();
        let key = fields.next().unwrap_or_default();
        let value = fields.next().unwrap_or_default();
        key.to_ascii_lowercase().ends_with(".promisor") && value.eq_ignore_ascii_case("true")
            || key.to_ascii_lowercase().ends_with(".partialclonefilter") && !value.is_empty()
            || key.eq_ignore_ascii_case("extensions.partialclone") && !value.is_empty()
    }))
}

/// Fetches and verifies every blob required by one committed diff.
///
/// # Errors
///
/// Returns an error for invalid commits, a failed fetch, or blobs that remain
/// unavailable after Git's promisor request completes.
pub fn prefetch_diff_blobs(
    process: &dyn Process,
    repo_root: &Path,
    old_commit: &str,
    new_commit: &str,
) -> Result<(), AppError> {
    validate_commit(old_commit)?;
    validate_commit(new_commit)?;
    let raw = git_repository(
        process,
        repo_root,
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--raw",
            "-z",
            old_commit,
            new_commit,
        ],
    )?;
    let mut fields = raw
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    let mut object_ids = Vec::new();
    while let Some(metadata) = fields.next() {
        let metadata = str::from_utf8(metadata)?;
        let values = metadata.split_whitespace().collect::<Vec<_>>();
        let [old_mode, new_mode, old_object, new_object, _status] = values.as_slice() else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Io,
                "Git returned invalid raw diff metadata",
            ));
        };
        let old_mode = old_mode.trim_start_matches(':');
        if old_mode != "160000" && !old_object.bytes().all(|byte| byte == b'0') {
            object_ids.push((*old_object).to_owned());
        }
        if *new_mode != "160000" && !new_object.bytes().all(|byte| byte == b'0') {
            object_ids.push((*new_object).to_owned());
        }
        let _ = fields.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Io,
                "Git raw diff record lacks a path",
            )
        })?;
    }
    object_ids.sort();
    object_ids.dedup();
    if object_ids.is_empty() {
        return Ok(());
    }
    let repository = git_path_text(repo_root)?;
    let local_specs = format!("{}\n", object_ids.join("\n")).into_bytes();
    let local = process.execute(
        "git",
        &[
            "--no-pager".to_owned(),
            "--no-replace-objects".to_owned(),
            "--no-lazy-fetch".to_owned(),
            "-C".to_owned(),
            repository.clone(),
            "cat-file".to_owned(),
            "--batch-check=%(objectname) %(objecttype)".to_owned(),
        ],
        &local_specs,
    )?;
    if !local.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Unable to inspect local partial-clone blobs for {old_commit}..{new_commit} in \"{repository}\": {}. Run `git -C \"{repository}\" fetch origin {new_commit}` with valid credentials, or provide a complete clone.",
                String::from_utf8_lossy(&local.stderr)
            ),
        ));
    }
    let missing = missing_batch_objects(&object_ids, &local.stdout)?;
    if missing.is_empty() {
        return Ok(());
    }

    let missing_specs = format!("{}\n", missing.join("\n")).into_bytes();
    let fetch = process.execute(
        "git",
        &[
            "--no-pager".to_owned(),
            "--no-replace-objects".to_owned(),
            "-C".to_owned(),
            repository.clone(),
            "cat-file".to_owned(),
            "--batch-check=%(objectname)".to_owned(),
        ],
        &missing_specs,
    )?;
    if !fetch.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Unable to prefetch missing partial-clone blobs {} for {old_commit}..{new_commit} in \"{repository}\": {}. Run `git -C \"{repository}\" fetch origin {new_commit}` with valid credentials, or provide a complete clone.",
                missing.join(", "),
                String::from_utf8_lossy(&fetch.stderr)
            ),
        ));
    }

    let verification = process.execute(
        "git",
        &[
            "--no-pager".to_owned(),
            "--no-replace-objects".to_owned(),
            "--no-lazy-fetch".to_owned(),
            "-C".to_owned(),
            repository.clone(),
            "cat-file".to_owned(),
            "--batch-check=%(objectname) %(objecttype)".to_owned(),
        ],
        &missing_specs,
    )?;
    if !verification.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Unable to verify prefetched partial-clone blobs for {old_commit}..{new_commit} in \"{repository}\": {}",
                String::from_utf8_lossy(&verification.stderr)
            ),
        ));
    }
    let still_missing = missing_batch_objects(&missing, &verification.stdout)?;
    if !still_missing.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Git left partial-clone blobs {} unavailable in \"{repository}\" for {old_commit}..{new_commit}. Run `git -C \"{repository}\" fetch origin {new_commit}` with valid credentials, or provide a complete clone.",
                still_missing.join(", ")
            ),
        ));
    }
    Ok(())
}

/// Extracts missing object IDs from one checked batch response.
fn missing_batch_objects(expected: &[String], output: &[u8]) -> Result<Vec<String>, AppError> {
    let text = String::from_utf8(output.to_vec())?;
    let lines = text.lines().collect::<Vec<_>>();
    if lines.len() != expected.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            "Git object-availability batch returned an unexpected record count",
        ));
    }
    let mut missing = Vec::new();
    for (expected, line) in expected.iter().zip(lines) {
        if line.ends_with(" missing") {
            if line.strip_suffix(" missing") != Some(expected.as_str()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Io,
                    "Git object-availability batch returned an unexpected missing object",
                ));
            }
            missing.push(expected.clone());
        } else if !line.starts_with(expected.as_str())
            || !line
                .strip_prefix(expected)
                .is_some_and(|suffix| suffix.starts_with(' '))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Io,
                "Git object-availability batch returned an unexpected object",
            ));
        }
    }
    Ok(missing)
}

/// Verifies that one successful object-type probe returned a commit.
fn verify_commit_type(output: &[u8], commit: &str) -> Result<(), AppError> {
    if String::from_utf8(output.to_vec())?.trim() != "commit" {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Object {commit} is not a Git commit"),
        ));
    }
    Ok(())
}

/// Maps each post-approval commit to the repository paths it changed.
///
/// The review layer attaches provider service timestamps to these exact commits.
/// A missing commit range returns an error because chronology cannot be inferred
/// from the final endpoint diff alone.
pub fn post_anchor_commit_paths(
    process: &dyn Process,
    repo_root: &Path,
    old: &str,
    new: &str,
) -> Result<Vec<PostAnchorCommit>, AppError> {
    for commit in [old, new] {
        validate_commit(commit)?;
    }
    let output = post_anchor_git(
        process,
        repo_root,
        &[
            "log",
            "--reverse",
            "--ancestry-path",
            "--root",
            "--no-renames",
            "--diff-merges=separate",
            "--name-only",
            "-z",
            &format!("--format={POST_ANCHOR_HISTORY_FORMAT}"),
            &format!("{old}..{new}"),
            "--",
        ],
    )?;
    parse_post_anchor_history(&output)
}

/// Parses one NUL-delimited bulk history stream into exact commit records.
fn parse_post_anchor_history(output: &[u8]) -> Result<Vec<PostAnchorCommit>, AppError> {
    if output.is_empty() {
        return Ok(Vec::new());
    }
    let output = output
        .strip_prefix(POST_ANCHOR_RECORD_MARKER)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Git history read lacks the first record marker",
            )
        })?;
    let mut result: Vec<PostAnchorCommit> = Vec::new();
    let mut record_by_commit = HashMap::<String, usize>::new();
    let records = output
        .windows(POST_ANCHOR_RECORD_MARKER.len())
        .enumerate()
        .filter_map(|(index, window)| (window == POST_ANCHOR_RECORD_MARKER).then_some(index))
        .collect::<Vec<_>>();
    let mut start = 0;
    for end in records.into_iter().chain(std::iter::once(output.len())) {
        let record = output.get(start..end).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Git history record boundaries are inconsistent",
            )
        })?;
        let mut fields = record.splitn(4, |byte| *byte == 0);
        let commit = fields.next().unwrap_or_default();
        let parents = fields.next().unwrap_or_default();
        let committed_at = fields.next().unwrap_or_default();
        let changed_paths = fields.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Git history record lacks metadata fields",
            )
        })?;
        let commit = str::from_utf8(commit)?.to_owned();
        validate_commit(&commit)?;
        let committed_at = str::from_utf8(committed_at)?;
        if committed_at.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Git history record lacks a committer timestamp",
            ));
        }
        let parent_commit_ids = str::from_utf8(parents)?
            .split_whitespace()
            .map(|parent| {
                validate_commit(parent)?;
                Ok(parent.to_owned())
            })
            .collect::<Result<Vec<_>, AppError>>()?;
        let changed_paths = changed_paths
            .strip_prefix(b"\n")
            .unwrap_or(changed_paths)
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8(path.to_vec()))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(index) = record_by_commit.get(commit.as_str()).copied() {
            result
                .get_mut(index)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Git history commit index is inconsistent",
                    )
                })?
                .changed_paths
                .extend(changed_paths);
        } else {
            let index = result.len();
            record_by_commit.insert(commit.clone(), index);
            result.push(PostAnchorCommit {
                commit_id: commit,
                committed_at: committed_at.to_owned(),
                parent_commit_ids,
                changed_paths,
            });
        }
        start = end.saturating_add(POST_ANCHOR_RECORD_MARKER.len());
    }
    for commit in &mut result {
        commit.changed_paths.sort();
        commit.changed_paths.dedup();
    }
    Ok(result)
}

/// Runs history-only Git reads with the isolated configuration used for bare stores.
fn post_anchor_git(
    process: &dyn Process,
    repo_root: &Path,
    arguments: &[&str],
) -> Result<Vec<u8>, AppError> {
    let arguments = arguments
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect::<Vec<_>>();
    let output = process.isolated_git(repo_root, &arguments)?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Git history read failed for {}: {}",
                arguments.join(" "),
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(output.stdout)
}

/// Reports whether a commit contains a Git submodule entry.
pub fn commit_has_gitlinks(
    process: &dyn Process,
    repo_root: &Path,
    commit: &str,
) -> Result<bool, AppError> {
    validate_commit(commit)?;
    let output = git_repository(process, repo_root, &["ls-tree", "-r", "-z", commit])?;
    Ok(output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .any(|entry| entry.starts_with(b"160000 ")))
}

/// Reports whether Git sees no tracked, untracked, or submodule changes.
pub fn is_working_tree_clean(process: &dyn Process, repo_root: &Path) -> Result<bool, AppError> {
    if !is_working_tree_contents_clean(process, repo_root, false)? {
        return Ok(false);
    }
    is_working_tree_gitlinks_clean(process, repo_root, &has_initialized_git_checkout)
}

/// Reports whether tracked, untracked, and ignored state permits removing a checkout.
pub fn is_working_tree_clean_for_removal(
    process: &dyn Process,
    repo_root: &Path,
) -> Result<bool, AppError> {
    // Managed checkout removal and switching can delete ignored files or replace
    // them with tracked files. Reused developer origins instead permit normal
    // ignored build output and local configuration.
    is_working_tree_contents_clean(process, repo_root, true)
}

/// Checks ordinary and hidden index state without inspecting gitlink checkouts.
fn is_working_tree_contents_clean(
    process: &dyn Process,
    repo_root: &Path,
    include_ignored: bool,
) -> Result<bool, AppError> {
    let mut arguments = vec![
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ];
    if include_ignored {
        arguments.push("--ignored=traditional");
    }
    let output = git_repository(process, repo_root, &arguments)?;
    if !output.is_empty() {
        return Ok(false);
    }

    // The status command does not report index entries hidden by
    // assume-unchanged or skip-worktree flags. Requiring Git's normal cached
    // tag makes those hidden-index states ineligible for source reuse.
    let output = git_repository(process, repo_root, &["ls-files", "-v", "-z"])?;
    if !output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .all(|entry| entry.starts_with(b"H "))
    {
        return Ok(false);
    }
    Ok(true)
}

/// Checks every recorded gitlink without relying on parent Git metadata.
fn is_working_tree_gitlinks_clean(
    process: &dyn Process,
    repo_root: &Path,
    has_git_checkout: &dyn Fn(&Path) -> Result<bool, AppError>,
) -> Result<bool, AppError> {
    let output = git_repository(process, repo_root, &["ls-files", "--stage", "-z"])?;
    for entry in output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let Some((commit, relative_path)) = parse_gitlink(entry)? else {
            continue;
        };
        let submodule_root = repo_root.join(relative_path);
        // Checking only this path prevents an empty submodule directory from
        // being mistaken for a checkout because Git can walk to the parent.
        if !has_git_checkout(&submodule_root)? {
            return Ok(false);
        }
        let Ok(head) = rev_parse_head(process, &submodule_root) else {
            return Ok(false);
        };
        if head != commit
            || !is_working_tree_contents_clean(process, &submodule_root, false)?
            || !is_working_tree_gitlinks_clean(process, &submodule_root, has_git_checkout)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Parses the stable NUL-record fields needed to verify one staged gitlink.
fn parse_gitlink(entry: &[u8]) -> Result<Option<(String, String)>, AppError> {
    if !entry.starts_with(b"160000 ") {
        return Ok(None);
    }
    let tab = entry
        .iter()
        .position(|byte| *byte == b'\t')
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Io,
                "Git returned an invalid gitlink",
            )
        })?;
    let (metadata, path) = entry.split_at(tab);
    let metadata = str::from_utf8(metadata)?;
    let path = path.strip_prefix(b"\t").ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::Io,
            "Git returned an invalid gitlink",
        )
    })?;
    let mut fields = metadata.split(' ');
    let mode = fields.next();
    let Some(commit) = fields.next() else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            "Git returned an invalid gitlink",
        ));
    };
    let Some(stage) = fields.next() else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            "Git returned an invalid gitlink",
        ));
    };
    if mode != Some("160000") || stage.parse::<u8>().is_err() || fields.next().is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            "Git returned an invalid gitlink",
        ));
    }
    let commit = commit.to_ascii_lowercase();
    validate_commit(&commit)?;
    let path = String::from_utf8(path.to_vec())?;
    if path.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            "Git returned a gitlink with an empty path",
        ));
    }
    Ok(Some((commit, path)))
}

/// Detects a checkout marker immediately inside a gitlink path.
fn has_initialized_git_checkout(repo_root: &Path) -> Result<bool, AppError> {
    match fs::symlink_metadata(repo_root.join(".git")) {
        Ok(metadata) => Ok(metadata.is_file() || metadata.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Lists the worktrees registered with the selected repository.
pub fn list_worktrees(
    process: &dyn Process,
    repo_root: &Path,
) -> Result<Vec<WorktreeInfo>, AppError> {
    let output = git_repository(process, repo_root, &["worktree", "list", "--porcelain"])?;
    let text = String::from_utf8(output)?;
    parse_worktrees(&text)
}

/// Creates a managed detached checkout at the supplied commit.
pub fn worktree_add_detached(
    process: &dyn Process,
    repo_root: &Path,
    worktree_path: &Path,
    commit: &str,
) -> Result<(), AppError> {
    validate_commit(commit)?;
    git_repository_paths(
        process,
        repo_root,
        &["worktree", "add", "--detach"],
        &[worktree_path, Path::new(commit)],
    )?;
    Ok(())
}

/// Moves a clean managed worktree to another detached commit.
pub fn worktree_checkout_detached(
    process: &dyn Process,
    worktree_path: &Path,
    commit: &str,
) -> Result<(), AppError> {
    validate_commit(commit)?;
    _ = git_repository(process, worktree_path, &["checkout", "--detach", commit])?;
    Ok(())
}

/// Removes a clean worktree from the repository registry and filesystem.
pub fn worktree_remove(
    process: &dyn Process,
    repo_root: &Path,
    worktree_path: &Path,
) -> Result<(), AppError> {
    git_repository_paths(
        process,
        repo_root,
        &["worktree", "remove"],
        &[worktree_path],
    )?;
    Ok(())
}

/// Verifies that one present checkout is a linked worktree owned by a repository.
///
/// Source-checkout recovery treats a matching registration path as authority
/// to mutate a worktree. This binding also proves that the checkout still
/// points at administrative state beneath the origin's common Git directory,
/// rather than at an unrelated clone that replaced the registered directory.
pub fn verify_linked_worktree_belongs_to_origin(
    process: &dyn Process,
    origin: &Path,
    worktree_path: &Path,
) -> Result<(), AppError> {
    let (origin_git_dir, origin_common_dir) = worktree_git_dirs(process, origin)?;
    let (worktree_git_dir, worktree_common_dir) = worktree_git_dirs(process, worktree_path)?;
    if worktree_common_dir != origin_common_dir {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Present worktree belongs to a different Git common directory",
        ));
    }
    let worktrees_dir = canonical_directory_path(
        &origin_common_dir.join("worktrees"),
        "Git worktree registration directory",
    )?;
    if worktree_git_dir == origin_common_dir
        || worktree_git_dir == origin_git_dir
        || worktree_git_dir == worktrees_dir
        || !worktree_git_dir.starts_with(&worktrees_dir)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Present worktree does not use linked Git administrative state",
        ));
    }
    let dot_git = worktree_path.join(".git");
    let dot_git_metadata = fs::symlink_metadata(&dot_git).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::Io,
            format!("Cannot inspect worktree .git pointer: {error}"),
        )
    })?;
    if !dot_git_metadata.file_type().is_file() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Present linked worktree .git must be a regular file",
        ));
    }
    let canonical_worktree = fs::canonicalize(worktree_path).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::Io,
            format!("Cannot resolve present worktree: {error}"),
        )
    })?;
    let expected_dot_git = canonical_file_path(&canonical_worktree.join(".git"))?;
    let registered_dot_git =
        fs::read_to_string(worktree_git_dir.join("gitdir")).map_err(|error| {
            fail(
                ss_ai_runtime::ErrorKind::Io,
                format!("Cannot read linked worktree registration: {error}"),
            )
        })?;
    let registered_dot_git =
        resolve_worktree_gitdir(&worktree_git_dir, Path::new(registered_dot_git.trim()));
    if canonical_file_path(&registered_dot_git)? != expected_dot_git {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Linked worktree registration points to a different checkout",
        ));
    }
    Ok(())
}

/// Removes an authorized stale registration for one already-absent worktree.
pub fn worktree_remove_stale_registration(
    process: &dyn Process,
    repo_root: &Path,
    worktree_path: &Path,
    authorized_commits: &[&str],
) -> Result<(), AppError> {
    if worktree_path.try_exists()? {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Stale worktree registration requires an absent directory",
        ));
    }
    let expected_worktree = missing_path(worktree_path)?;
    let worktrees = list_worktrees(process, repo_root)?;
    let mut matching_worktree = None;
    for worktree in &worktrees {
        if missing_path(&worktree.path)? != expected_worktree {
            continue;
        }
        if matching_worktree.replace(worktree).is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Multiple Git registrations point to the same worktree",
            ));
        }
    }
    let worktree = matching_worktree.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "No Git registration points to the absent worktree",
        )
    })?;
    if !worktree.detached {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot remove a non-detached Git worktree registration",
        ));
    }
    let head = worktree.head.as_deref().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Git worktree registration is missing its HEAD",
        )
    })?;
    if !authorized_commits
        .iter()
        .any(|commit| head.eq_ignore_ascii_case(commit))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Git worktree registration HEAD is not authorized for removal",
        ));
    }

    let output = String::from_utf8(git_repository(
        process,
        repo_root,
        &["rev-parse", "--git-common-dir"],
    )?)?;
    let common_dir = Path::new(output.trim());
    let common_dir = if common_dir.is_absolute() {
        common_dir.to_path_buf()
    } else {
        repo_root.join(common_dir)
    };
    let common_dir = fs::canonicalize(&common_dir).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::Io,
            format!("Cannot resolve Git common directory: {error}"),
        )
    })?;
    let registrations = common_dir.join("worktrees");
    let entries = fs::read_dir(&registrations).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::Io,
            format!("Cannot enumerate Git worktree registrations: {error}"),
        )
    })?;
    let expected_gitdir = expected_worktree.join(".git");
    let mut matching = None;
    for entry in entries {
        let entry = entry.map_err(|error| {
            fail(
                ss_ai_runtime::ErrorKind::Io,
                format!("Cannot read Git worktree registration: {error}"),
            )
        })?;
        let gitdir = fs::read_to_string(entry.path().join("gitdir"))
            .ok()
            .map(|value| PathBuf::from(value.trim()));
        let Some(gitdir) = gitdir else {
            continue;
        };
        let gitdir = resolve_worktree_gitdir(&entry.path(), &gitdir);
        if missing_path(&gitdir)? == expected_gitdir && matching.replace(entry.path()).is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Multiple Git registrations point to the same worktree",
            ));
        }
    }
    let registration = matching.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "No Git registration points to the absent worktree",
        )
    })?;
    if registration.join("locked").exists() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot remove a locked Git worktree registration",
        ));
    }
    fs::remove_dir_all(&registration).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::Io,
            format!("Cannot remove stale Git worktree registration: {error}"),
        )
    })
}

/// Resolves a registration's worktree pointer from its administrative directory.
fn resolve_worktree_gitdir(registration: &Path, gitdir: &Path) -> PathBuf {
    if gitdir.is_absolute() {
        gitdir.to_path_buf()
    } else {
        registration.join(gitdir)
    }
}

/// Resolves the absolute administrative and common directories reported by Git.
fn worktree_git_dirs(process: &dyn Process, path: &Path) -> Result<(PathBuf, PathBuf), AppError> {
    let output = String::from_utf8(git_repository(
        process,
        path,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ],
    )?)?;
    let values = output.lines().collect::<Vec<_>>();
    let [git_dir, common_dir] = values.as_slice() else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Git returned invalid administrative directory paths",
        ));
    };
    Ok((
        canonical_directory_path(Path::new(git_dir), "Git administrative directory")?,
        canonical_directory_path(Path::new(common_dir), "Git common directory")?,
    ))
}

/// Canonicalizes a filesystem directory returned by Git.
fn canonical_directory_path(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("{label} is not absolute"),
        ));
    }
    fs::canonicalize(path).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::Io,
            format!("Cannot resolve {label}: {error}"),
        )
    })
}

/// Canonicalizes a filesystem file returned by a Git registration.
fn canonical_file_path(path: &Path) -> Result<PathBuf, AppError> {
    fs::canonicalize(path).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::Io,
            format!("Cannot resolve Git path file: {error}"),
        )
    })
}

/// Resolves missing path suffixes through the nearest existing ancestor.
fn missing_path(path: &Path) -> Result<PathBuf, AppError> {
    let mut ancestor = path;
    let mut suffix = Vec::new();
    while !ancestor.try_exists()? {
        let name = ancestor.file_name().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Missing path requires an existing ancestor",
            )
        })?;
        suffix.push(name.to_owned());
        ancestor = ancestor.parent().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Missing path requires an existing ancestor",
            )
        })?;
    }
    let mut resolved = fs::canonicalize(ancestor).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::Io,
            format!("Cannot resolve existing path ancestor: {error}"),
        )
    })?;
    for component in suffix.iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

/// Runs Git with repository selection supplied as an explicit leading argument.
fn git_repository(
    process: &dyn Process,
    repository: &Path,
    arguments: &[&str],
) -> Result<Vec<u8>, AppError> {
    git_repository_paths(process, repository, arguments, &[])
}

/// Runs Git with explicit textual arguments followed by validated UTF-8 paths.
fn git_repository_paths(
    process: &dyn Process,
    repository: &Path,
    arguments: &[&str],
    paths: &[&Path],
) -> Result<Vec<u8>, AppError> {
    let repository = git_path_text(repository)?;
    let mut command = vec![
        "--no-pager".to_owned(),
        "--no-replace-objects".to_owned(),
        "-C".to_owned(),
        repository,
    ];
    command.extend(arguments.iter().map(|argument| (*argument).to_owned()));
    for path in paths {
        command.push(git_path_text(path)?);
    }
    let output = process.execute("git", &command, &[])?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Git operation failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(output.stdout)
}

/// Converts canonical Windows extended paths into Git-compatible Win32 spellings.
fn git_path_text(path: &Path) -> Result<String, AppError> {
    let path = path.to_str().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Git path must be UTF-8",
        )
    })?;
    #[cfg(windows)]
    if let Some(path) = path.strip_prefix(r"\\?\UNC\") {
        return Ok(format!(r"\\{path}"));
    } else if let Some(path) = path.strip_prefix(r"\\?\") {
        return Ok(path.to_owned());
    }
    Ok(path.to_owned())
}

/// Parses Git's stable record-oriented worktree output.
fn parse_worktrees(text: &str) -> Result<Vec<WorktreeInfo>, AppError> {
    let mut records = Vec::new();
    let mut lines = text.lines().collect::<VecDeque<_>>();
    while let Some(first) = lines.pop_front() {
        if first.is_empty() {
            continue;
        }
        let path = first.strip_prefix("worktree ").ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Git returned invalid worktree porcelain output",
            )
        })?;
        let path = decode_path(path)?;
        let mut info = WorktreeInfo {
            path: PathBuf::from(path),
            head: None,
            detached: false,
            bare: false,
            prunable: false,
            locked: false,
        };
        while let Some(line) = lines.pop_front() {
            if line.is_empty() {
                break;
            }
            if let Some(head) = line.strip_prefix("HEAD ") {
                validate_commit(head)?;
                info.head = Some(head.to_owned());
            } else if line == "detached" {
                info.detached = true;
            } else if line == "bare" {
                info.bare = true;
            } else if line == "prunable" || line.starts_with("prunable ") {
                info.prunable = true;
            } else if line == "locked" || line.starts_with("locked ") {
                info.locked = true;
            } else if line.starts_with("branch ") {
                // Branch metadata does not affect the managed checkout contract.
            } else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Git returned invalid worktree porcelain output",
                ));
            }
        }
        records.push(info);
    }
    Ok(records)
}

/// Keeps repository selection explicit and preserves failing Git diagnostics.
fn git(process: &dyn Process, repository: &str, arguments: &[&str]) -> Result<Vec<u8>, AppError> {
    let arguments = ["--no-pager", "--no-replace-objects", "-C", repository]
        .into_iter()
        .chain(arguments.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let output = process.execute("git", &arguments, &[])?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Git comparison failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(output.stdout)
}

#[cfg(test)]
#[allow(
    clippy::indexing_slicing,
    reason = "Unit fixtures assert fixed scripted command and worktree positions"
)]
mod tests {
    use std::cell::RefCell;
    use std::io;

    use crate::ProcessOutput;
    use ss_ai_runtime::classification;

    use super::*;

    /// Records the comparison boundary and injects a single failing operation.
    struct GitProcess {
        calls: RefCell<Vec<Vec<String>>>,
        failure: Option<usize>,
    }

    /// Supplies deterministic command outputs without spawning Git in unit tests.
    struct ScriptedGit {
        calls: RefCell<Vec<Vec<String>>>,
        outputs: RefCell<VecDeque<ProcessOutput>>,
    }

    impl Process for ScriptedGit {
        fn execute(
            &self,
            program: &str,
            arguments: &[String],
            input: &[u8],
        ) -> io::Result<ProcessOutput> {
            assert_eq!(program, "git");
            assert!(input.is_empty());
            self.calls.borrow_mut().push(arguments.to_vec());
            Ok(self
                .outputs
                .borrow_mut()
                .pop_front()
                .expect("every Git call has a scripted output"))
        }
    }

    /// Records batched Git input as well as scripted process results.
    struct ScriptedBatchGit {
        calls: RefCell<Vec<(Vec<String>, Vec<u8>)>>,
        outputs: RefCell<VecDeque<ProcessOutput>>,
    }

    impl Process for ScriptedBatchGit {
        fn execute(
            &self,
            program: &str,
            arguments: &[String],
            input: &[u8],
        ) -> io::Result<ProcessOutput> {
            assert_eq!(program, "git");
            self.calls
                .borrow_mut()
                .push((arguments.to_vec(), input.to_vec()));
            Ok(self
                .outputs
                .borrow_mut()
                .pop_front()
                .expect("every Git batch call has a scripted output"))
        }
    }

    impl Process for GitProcess {
        fn execute(
            &self,
            program: &str,
            arguments: &[String],
            input: &[u8],
        ) -> io::Result<ProcessOutput> {
            assert_eq!(program, "git");
            assert!(input.is_empty());
            let mut calls = self.calls.borrow_mut();
            calls.push(arguments.to_vec());
            let success = self.failure != Some(calls.len());
            let output = if arguments.iter().any(|argument| argument == "cat-file") {
                b"commit\n".to_vec()
            } else {
                Vec::new()
            };
            Ok(ProcessOutput::new(
                success,
                output,
                b"fixture refusal".to_vec(),
            ))
        }
    }

    #[test]
    fn comparison_pins_content_and_exact_endpoints() {
        let process = GitProcess {
            calls: RefCell::default(),
            failure: None,
        };
        let old = "A".repeat(40);
        let new = "b".repeat(40);
        let comparison = compare(&process, Path::new("fixture"), &old, &new).unwrap();
        let old_endpoint: &str = comparison.old_commit();
        let new_endpoint: &str = comparison.new_commit();
        assert_eq!(old_endpoint, old);
        assert_eq!(new_endpoint, new);
        let calls = process.calls.borrow();
        let diff = calls.last().unwrap();
        for argument in [
            "--no-replace-objects",
            "--no-ext-diff",
            "diff.suppressBlankEmpty=false",
            "--no-textconv",
            "--no-relative",
            "--no-color",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--unified=3",
            "--ignore-submodules=none",
            "--find-renames",
            "--submodule=short",
        ] {
            assert!(diff.iter().any(|value| value == argument));
        }
        assert!(
            calls
                .iter()
                .all(|call| call.contains(&"--no-replace-objects".to_owned()))
        );
        assert_eq!(
            diff.iter()
                .rev()
                .take(3)
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["--", &new, &old]
        );
        assert_eq!(calls.len(), 4);
    }

    #[test]
    fn failed_object_reads_and_diff_reads_stop_at_the_boundary() {
        for failure in 1..=4 {
            let process = GitProcess {
                calls: RefCell::default(),
                failure: Some(failure),
            };
            let _error = compare(
                &process,
                Path::new("fixture"),
                &"a".repeat(40),
                &"b".repeat(40),
            )
            .unwrap_err();

            assert_eq!(process.calls.borrow().len(), failure);
        }
    }

    #[test]
    fn checkout_helpers_select_repository_explicitly() {
        let commit = "a".repeat(40);
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([
                ProcessOutput::new(true, format!("{commit}\n").into_bytes(), Vec::new()),
                ProcessOutput::new(true, b"commit\n".to_vec(), Vec::new()),
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, Vec::new(), Vec::new()),
            ])),
        };
        assert_eq!(rev_parse_head(&process, Path::new("repo")).unwrap(), commit);
        verify_commit_exists(&process, Path::new("repo"), &commit).unwrap();
        assert!(is_working_tree_clean(&process, Path::new("repo")).unwrap());
        worktree_add_detached(&process, Path::new("repo"), Path::new("checkout"), &commit).unwrap();
        worktree_checkout_detached(&process, Path::new("checkout"), &commit).unwrap();
        worktree_remove(&process, Path::new("repo"), Path::new("checkout")).unwrap();
        let calls = process.calls.borrow();
        assert!(calls.iter().all(|call| {
            call.starts_with(&["--no-pager".to_owned(), "--no-replace-objects".to_owned()])
                && call.contains(&"-C".to_owned())
        }));
        assert_eq!(
            calls[5],
            [
                "--no-pager",
                "--no-replace-objects",
                "-C",
                "repo",
                "worktree",
                "add",
                "--detach",
                "checkout",
                &commit
            ]
        );
        assert_eq!(
            calls[6],
            [
                "--no-pager",
                "--no-replace-objects",
                "-C",
                "checkout",
                "checkout",
                "--detach",
                &commit
            ]
        );
        assert!(calls.iter().flatten().all(|argument| argument != "--force"));
    }

    #[test]
    fn verify_commit_probes_locally_without_lazy_fetch() {
        let commit = "a".repeat(40);
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([ProcessOutput::new(
                true,
                b"commit\n".to_vec(),
                Vec::new(),
            )])),
        };

        verify_commit_exists(&process, Path::new("repo"), &commit).unwrap();

        let calls = process.calls.borrow();
        assert_eq!(calls.len(), 1);
        let arguments = &calls[0];
        let no_lazy = arguments
            .iter()
            .position(|argument| argument == "--no-lazy-fetch")
            .expect("local probe disables lazy fetch");
        let cat_file = arguments
            .iter()
            .position(|argument| argument == "cat-file")
            .expect("local probe runs cat-file");
        assert!(no_lazy < cat_file);
    }

    #[test]
    fn partial_clone_detection_recognizes_all_git_config_markers() {
        for marker in [
            "remote.origin.promisor true\n",
            "remote.origin.partialclonefilter blob:none\n",
            "extensions.partialclone origin\n",
        ] {
            let process = ScriptedGit {
                calls: RefCell::default(),
                outputs: RefCell::new(VecDeque::from([ProcessOutput::new(
                    true,
                    marker.as_bytes().to_vec(),
                    Vec::new(),
                )])),
            };

            assert!(is_partial_clone(&process, Path::new("repo")).unwrap());
        }
    }

    #[test]
    fn missing_commit_reports_partial_clone_fetch_remediation() {
        let commit = "a".repeat(40);
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([
                ProcessOutput::new(false, Vec::new(), b"local missing".to_vec()),
                ProcessOutput::new(
                    true,
                    b"remote.origin.partialclonefilter blob:none\n".to_vec(),
                    Vec::new(),
                ),
                ProcessOutput::new(false, Vec::new(), b"fetch failed".to_vec()),
            ])),
        };

        let error = verify_commit_exists(&process, Path::new("repo"), &commit).unwrap_err();
        let message = error.to_string();

        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Io);
        assert!(message.contains(&commit));
        assert!(message.contains("repo"));
        assert!(message.contains("partial clone: true"));
        assert!(message.contains("fetch failed"));
        assert!(message.contains("fetch origin"));
    }

    #[test]
    fn diff_blob_prefetch_returns_when_every_object_is_local() {
        let old_commit = "a".repeat(40);
        let new_commit = "b".repeat(40);
        let old_blob = "c".repeat(40);
        let new_blob = "d".repeat(40);
        let raw = format!(":100644 100644 {old_blob} {new_blob} M\0tracked.txt\0");
        let process = ScriptedBatchGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([
                ProcessOutput::new(true, raw.into_bytes(), Vec::new()),
                ProcessOutput::new(
                    true,
                    format!("{old_blob} blob\n{new_blob} blob\n").into_bytes(),
                    Vec::new(),
                ),
            ])),
        };

        prefetch_diff_blobs(&process, Path::new("repo"), &old_commit, &new_commit).unwrap();

        let calls = process.calls.borrow();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].0.contains(&"--no-lazy-fetch".to_owned()));
    }

    #[test]
    fn diff_blob_prefetch_fetches_only_missing_objects() {
        let old_commit = "a".repeat(40);
        let new_commit = "b".repeat(40);
        let old_blob = "c".repeat(40);
        let new_blob = "d".repeat(40);
        let raw = format!(":100644 100644 {old_blob} {new_blob} M\0tracked.txt\0");
        let process = ScriptedBatchGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([
                ProcessOutput::new(true, raw.into_bytes(), Vec::new()),
                ProcessOutput::new(
                    true,
                    format!("{old_blob} blob\n{new_blob} missing\n").into_bytes(),
                    Vec::new(),
                ),
                ProcessOutput::new(true, format!("{new_blob}\n").into_bytes(), Vec::new()),
                ProcessOutput::new(true, format!("{new_blob} blob\n").into_bytes(), Vec::new()),
            ])),
        };

        prefetch_diff_blobs(&process, Path::new("repo"), &old_commit, &new_commit).unwrap();

        let calls = process.calls.borrow();
        assert_eq!(
            String::from_utf8(calls[2].1.clone()).unwrap(),
            format!("{new_blob}\n")
        );
        assert_eq!(
            String::from_utf8(calls[3].1.clone()).unwrap(),
            format!("{new_blob}\n")
        );
    }

    #[test]
    fn commit_tree_reports_gitlinks() {
        let commit = "a".repeat(40);
        for (tree, expected) in [
            (
                format!(
                    "100644 blob {}\ttracked.txt\0160000 commit {}\tvendor/module\0",
                    "b".repeat(40),
                    "c".repeat(40)
                )
                .into_bytes(),
                true,
            ),
            (
                format!("100644 blob {}\ttracked.txt\0", "b".repeat(40)).into_bytes(),
                false,
            ),
        ] {
            let process = ScriptedGit {
                calls: RefCell::default(),
                outputs: RefCell::new(VecDeque::from([ProcessOutput::new(true, tree, Vec::new())])),
            };

            assert_eq!(
                commit_has_gitlinks(&process, Path::new("repo"), &commit).unwrap(),
                expected
            );
            assert_eq!(
                process.calls.borrow().last().unwrap(),
                &[
                    "--no-pager",
                    "--no-replace-objects",
                    "-C",
                    "repo",
                    "ls-tree",
                    "-r",
                    "-z",
                    &commit
                ]
            );
        }
    }

    #[test]
    fn post_anchor_history_uses_one_bulk_read_for_merge_and_root_commits() {
        let old = "1".repeat(40);
        let new = "2".repeat(40);
        let merge = "a".repeat(40);
        let first_parent = "b".repeat(40);
        let second_parent = "c".repeat(40);
        let root = "d".repeat(40);
        let mut history = Vec::new();
        for (commit, parents, timestamp, paths) in [
            (
                merge.as_str(),
                format!("{first_parent} {second_parent}"),
                "2026-01-02T03:04:05+00:00",
                &["src/right.rs", "src/shared.rs"][..],
            ),
            (
                merge.as_str(),
                format!("{first_parent} {second_parent}"),
                "2026-01-02T03:04:05+00:00",
                &["src/left.rs", "src/shared.rs"][..],
            ),
            (
                root.as_str(),
                String::new(),
                "2026-01-03T03:04:05+00:00",
                &["README.md"][..],
            ),
        ] {
            history.extend_from_slice(b"\0\x1e\0");
            history.extend_from_slice(commit.as_bytes());
            history.push(0);
            history.extend_from_slice(parents.as_bytes());
            history.push(0);
            history.extend_from_slice(timestamp.as_bytes());
            history.push(0);
            history.push(b'\n');
            for path in paths {
                history.extend_from_slice(path.as_bytes());
                history.push(0);
            }
        }
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([ProcessOutput::new(
                true,
                history,
                Vec::new(),
            )])),
        };

        let commits = post_anchor_commit_paths(&process, Path::new("repo"), &old, &new).unwrap();

        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].commit_id, merge);
        assert_eq!(commits[0].parent_commit_ids, [first_parent, second_parent]);
        assert_eq!(
            commits[0].changed_paths,
            ["src/left.rs", "src/right.rs", "src/shared.rs"]
        );
        assert!(commits[1].parent_commit_ids.is_empty());
        assert_eq!(commits[1].changed_paths, ["README.md"]);
        assert_eq!(process.calls.borrow().len(), 1);
        let call = &process.calls.borrow()[0];
        assert!(call.iter().any(|argument| argument == "log"));
        assert!(call.iter().any(|argument| argument == "--root"));
        assert!(
            call.iter()
                .any(|argument| argument == "--diff-merges=separate")
        );
        assert!(!call.iter().any(|argument| argument == "show"));
        assert!(!call.iter().any(|argument| argument == "diff-tree"));
        assert!(!call.iter().any(|argument| argument == "rev-list"));
    }

    #[test]
    fn working_tree_rejects_hidden_index_flags() {
        for flagged_entry in [b"h  ignored.rs\0".as_slice(), b"S  sparse.rs\0".as_slice()] {
            let process = ScriptedGit {
                calls: RefCell::default(),
                outputs: RefCell::new(VecDeque::from([
                    ProcessOutput::new(true, Vec::new(), Vec::new()),
                    ProcessOutput::new(true, flagged_entry.to_vec(), Vec::new()),
                ])),
            };

            assert!(!is_working_tree_clean(&process, Path::new("repo")).unwrap());
            assert_eq!(
                process.calls.borrow().last().unwrap(),
                &[
                    "--no-pager",
                    "--no-replace-objects",
                    "-C",
                    "repo",
                    "ls-files",
                    "-v",
                    "-z"
                ]
            );
        }
    }

    #[test]
    fn working_tree_rejects_uninitialized_gitlink_checkout() {
        let commit = "a".repeat(40);
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, b"H  vendor/module\0".to_vec(), Vec::new()),
                ProcessOutput::new(
                    true,
                    format!("160000 {commit} 0\tvendor/module\0").into_bytes(),
                    Vec::new(),
                ),
            ])),
        };

        let clean = if !is_working_tree_clean_for_removal(&process, Path::new("repo")).unwrap() {
            false
        } else {
            is_working_tree_gitlinks_clean(&process, Path::new("repo"), &|path| {
                Ok(path != Path::new("repo").join("vendor/module"))
            })
            .unwrap()
        };

        assert!(!clean);
        assert_eq!(process.calls.borrow().len(), 3);
    }

    #[test]
    fn working_tree_accepts_initialized_clean_gitlink_at_recorded_commit() {
        let commit = "b".repeat(40);
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, b"H  vendor/module\0".to_vec(), Vec::new()),
                ProcessOutput::new(
                    true,
                    format!("160000 {commit} 0\tvendor/module\0").into_bytes(),
                    Vec::new(),
                ),
                ProcessOutput::new(true, format!("{commit}\n").into_bytes(), Vec::new()),
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, b"H  tracked.txt\0".to_vec(), Vec::new()),
                ProcessOutput::new(true, Vec::new(), Vec::new()),
            ])),
        };

        let clean = if !is_working_tree_clean_for_removal(&process, Path::new("repo")).unwrap() {
            false
        } else {
            is_working_tree_gitlinks_clean(&process, Path::new("repo"), &|path| {
                Ok(path == Path::new("repo").join("vendor/module"))
            })
            .unwrap()
        };

        assert!(clean);
        assert_eq!(process.calls.borrow().len(), 7);
    }

    #[test]
    fn working_tree_rejects_initialized_gitlink_at_different_commit() {
        let recorded_commit = "c".repeat(40);
        let checked_out_commit = "d".repeat(40);
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, b"H  vendor/module\0".to_vec(), Vec::new()),
                ProcessOutput::new(
                    true,
                    format!("160000 {recorded_commit} 0\tvendor/module\0").into_bytes(),
                    Vec::new(),
                ),
                ProcessOutput::new(
                    true,
                    format!("{checked_out_commit}\n").into_bytes(),
                    Vec::new(),
                ),
            ])),
        };

        let clean = if !is_working_tree_clean_for_removal(&process, Path::new("repo")).unwrap() {
            false
        } else {
            is_working_tree_gitlinks_clean(&process, Path::new("repo"), &|path| {
                Ok(path == Path::new("repo").join("vendor/module"))
            })
            .unwrap()
        };

        assert!(!clean);
        assert_eq!(process.calls.borrow().len(), 4);
    }

    #[test]
    fn worktree_porcelain_captures_flags_and_commit() {
        let commit = "B".repeat(64);
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([ProcessOutput::new(
                true,
                format!(
                    "worktree /repo\nHEAD {commit}\nbare\n\nworktree /checkout\nHEAD {commit}\ndetached\nprunable stale\n\n"
                )
                .into_bytes(),
                Vec::new(),
            )])),
        };
        let worktrees = list_worktrees(&process, Path::new("repo")).unwrap();
        assert_eq!(worktrees.len(), 2);
        assert_eq!(worktrees[0].head.as_deref(), Some(commit.as_str()));
        assert!(worktrees[0].bare);
        assert!(worktrees[1].detached);
        assert!(worktrees[1].prunable);
        assert!(
            process
                .calls
                .borrow()
                .iter()
                .all(|call| call.contains(&"--no-replace-objects".to_owned()))
        );
    }

    #[test]
    fn worktree_porcelain_accepts_bare_locked_marker() {
        let commit = "B".repeat(64);
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([ProcessOutput::new(
                true,
                format!("worktree /checkout\nHEAD {commit}\ndetached\nlocked\nprunable\n\n")
                    .into_bytes(),
                Vec::new(),
            )])),
        };
        let worktrees = list_worktrees(&process, Path::new("repo")).unwrap();
        assert_eq!(worktrees.len(), 1);
        assert!(worktrees[0].detached);
        assert!(worktrees[0].prunable);
        assert!(worktrees[0].locked);
    }

    #[test]
    fn worktree_porcelain_decodes_c_quoted_paths() {
        let commit = "B".repeat(64);
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([ProcessOutput::new(
                true,
                format!(
                    "worktree \"/repo/caf\\303\\251\\\\branch\\twith\\\"quote\"\nHEAD {commit}\ndetached\n\n"
                )
                .into_bytes(),
                Vec::new(),
            )])),
        };

        let worktrees = list_worktrees(&process, Path::new("repo")).unwrap();

        assert_eq!(
            worktrees[0].path,
            PathBuf::from("/repo/café\\branch\twith\"quote")
        );
    }

    #[test]
    fn helpers_reject_abbreviated_commit_ids_before_execution() {
        let process = ScriptedGit {
            calls: RefCell::default(),
            outputs: RefCell::default(),
        };
        verify_commit_exists(&process, Path::new("repo"), "abc123").unwrap_err();
        worktree_checkout_detached(&process, Path::new("repo"), "not-a-commit").unwrap_err();
        assert!(process.calls.borrow().is_empty());
    }

    #[test]
    fn relative_gitdir_resolves_from_the_registration_directory() {
        let registration = Path::new("common").join("worktrees").join("checkout");
        let gitdir = Path::new("..").join("..").join("checkout").join(".git");

        assert_eq!(
            resolve_worktree_gitdir(&registration, &gitdir),
            registration.join(gitdir)
        );
    }
}
