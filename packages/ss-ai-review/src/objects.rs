use std::collections::{HashMap, HashSet};
use std::path::Path;

use ohno::AppError;
use ss_ai_assessment::{Change, Content, Inventory, Side, change_id};
use ss_ai_git::split_patches;
use tempfile::TempDir;

use crate::Process;
use crate::error::fail;
use crate::github_approval::commit;
use crate::target::{Platform, Target};
use crate::transport::Transport;

/// Single-file and total snapshot byte budgets keep large trees bounded in memory and state.
const MAX_BLOB_BYTES: u64 = 1024 * 1024;
const TOTAL_BLOB_BUDGET_BYTES: u64 = 64 * 1024 * 1024;

/// Fetches only into an owned bare store and never executes source content or repository hooks.
pub(crate) fn prepare(
    process: &dyn Process,
    url: &str,
    old: &str,
    new: &str,
    tenant: Option<&str>,
) -> Result<(Inventory, Vec<String>), AppError> {
    commit(old)?;
    commit(new)?;
    let temporary = TempDir::new()?;
    let root = temporary.path();
    git(process, root, &["init", "--bare", "--template="])?;
    let target = Target::repository(url)?;
    fetch_endpoints(process, root, &target, url, old, new, tenant)?;
    let (old_tree, new_tree) = verify_commits_and_trees(process, root, old, new)?;
    let raw = git(
        process,
        root,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "--find-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "--ignore-submodules=none",
            old,
            new,
            "--",
        ],
    )?;
    let mut changes = parse(&raw)?;
    populate_contents(process, root, &mut changes)?;
    for change in &mut changes {
        change.id = change_id(&change.kind, change.old.as_ref(), change.new.as_ref())?;
    }
    let inventory = Inventory {
        old_commit: old.to_owned(),
        new_commit: new.to_owned(),
        old_tree,
        new_tree,
        changes,
        complete: true,
    };
    inventory.validate()?;
    let patches = build_patches(process, root, old, new, &inventory)?;
    Ok((inventory, patches))
}

/// Prefers a shallow endpoint fetch and falls back to a full fetch if the remote rejects `--depth=1`.
fn fetch_endpoints(
    process: &dyn Process,
    root: &Path,
    target: &Target,
    url: &str,
    old: &str,
    new: &str,
    tenant: Option<&str>,
) -> Result<(), AppError> {
    let shallow = [
        "fetch",
        "--depth=1",
        "--no-tags",
        "--no-write-fetch-head",
        "--no-recurse-submodules",
        "--no-auto-maintenance",
        url,
        old,
        new,
    ];
    let full = [
        "fetch",
        "--no-tags",
        "--no-write-fetch-head",
        "--no-recurse-submodules",
        "--no-auto-maintenance",
        url,
        old,
        new,
    ];
    if target.platform == Platform::AzureDevOps {
        let token = Transport::azure_access_token(process, tenant)?;
        // OAuth owns Azure authentication; never ask the GitHub helper for another host.
        // Redirects must not forward the invocation's OAuth header to another location.
        for (attempt, arguments) in [shallow.as_slice(), full.as_slice()]
            .into_iter()
            .enumerate()
        {
            let mut args = vec!["-c".to_owned(), "http.followRedirects=false".to_owned()];
            args.extend(git_arguments(arguments, None));
            let output = process.isolated_git_oauth(root, &args, url, &token)?;
            if output.success {
                return Ok(());
            }
            if attempt == 1 {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    format!(
                        "Isolated Azure Git fetch failed: {}",
                        String::from_utf8_lossy(&output.stderr).replace(&token, "[redacted]")
                    ),
                ));
            }
        }
        return Ok(());
    }
    if git(process, root, &shallow).is_ok() {
        return Ok(());
    }
    git(process, root, &full)?;
    Ok(())
}

/// Verifies both endpoint commits and resolves their root tree identifiers in one Git invocation.
fn verify_commits_and_trees(
    process: &dyn Process,
    root: &Path,
    old: &str,
    new: &str,
) -> Result<(String, String), AppError> {
    let request = format!("{old}\n{new}\n{old}^{{tree}}\n{new}^{{tree}}\n");
    let output = git_with_input(
        process,
        root,
        &["cat-file", "--batch-check=%(objecttype) %(objectname)"],
        request.as_bytes(),
    )?;
    let text = String::from_utf8(output)?;
    let lines = text.lines().collect::<Vec<_>>();
    let [old_commit, new_commit, old_tree, new_tree] = lines.as_slice() else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Unexpected Git commit inspection output",
        ));
    };
    if !old_commit.starts_with("commit ") || !new_commit.starts_with("commit ") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Source endpoint is not a Git commit",
        ));
    }
    let old_tree = old_tree
        .strip_prefix("tree ")
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::Service, "Missing old Git tree"))?
        .to_owned();
    let new_tree = new_tree
        .strip_prefix("tree ")
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::Service, "Missing new Git tree"))?
        .to_owned();
    commit(&old_tree)?;
    commit(&new_tree)?;
    Ok((old_tree, new_tree))
}

/// Reads all non-submodule blob sizes and budgeted contents with at most two batched Git invocations.
fn populate_contents(
    process: &dyn Process,
    root: &Path,
    changes: &mut [Change],
) -> Result<(), AppError> {
    let mut unique_oids = Vec::new();
    let mut seen_oids = HashSet::new();
    for change in changes.iter() {
        for side in [&change.old, &change.new].into_iter().flatten() {
            if side.mode != "160000" && seen_oids.insert(side.object.clone()) {
                unique_oids.push(side.object.clone());
            }
        }
    }
    if unique_oids.is_empty() {
        return Ok(());
    }

    let mut check_input = String::new();
    for oid in &unique_oids {
        check_input.push_str(oid);
        check_input.push('\n');
    }
    let check_output = git_with_input(
        process,
        root,
        &[
            "cat-file",
            "--batch-check=%(objectname) %(objecttype) %(objectsize)",
        ],
        check_input.as_bytes(),
    )?;
    let sizes = parse_batch_sizes(&unique_oids, &check_output)?;

    // Preserve exact per-side budget accounting in inventory order before reading blob bytes.
    let mut remaining = TOTAL_BLOB_BUDGET_BYTES;
    let mut read_oids = Vec::new();
    let mut seen_read = HashSet::new();
    let mut side_decisions: Vec<Option<u64>> = Vec::new();
    for change in changes.iter() {
        for side in [&change.old, &change.new].into_iter().flatten() {
            if side.mode == "160000" {
                side_decisions.push(None);
                continue;
            }
            let size = *sizes
                .get(side.object.as_str())
                .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::Service, "Missing Git blob size"))?;
            if size > MAX_BLOB_BYTES || size > remaining {
                side_decisions.push(Some(size));
            } else {
                remaining = remaining.checked_sub(size).ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Content budget underflow",
                    )
                })?;
                if seen_read.insert(side.object.clone()) {
                    read_oids.push(side.object.clone());
                }
                side_decisions.push(None);
            }
        }
    }

    let contents = if read_oids.is_empty() {
        HashMap::new()
    } else {
        let mut batch_input = String::new();
        for oid in &read_oids {
            batch_input.push_str(oid);
            batch_input.push('\n');
        }
        let batch_output = git_with_input(
            process,
            root,
            &[
                "cat-file",
                "--batch=%(objectname) %(objecttype) %(objectsize)",
            ],
            batch_input.as_bytes(),
        )?;
        parse_batch_blobs(&read_oids, &sizes, &batch_output)?
    };

    let mut decision_index = 0_usize;
    for change in changes.iter_mut() {
        for side in [&mut change.old, &mut change.new].into_iter().flatten() {
            let too_large = side_decisions.get(decision_index).copied().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Mismatched side budget decision",
                )
            })?;
            decision_index = decision_index.saturating_add(1);
            if side.mode == "160000" {
                side.content = Content::Submodule;
            } else if let Some(size) = too_large {
                side.content = Content::TooLarge { size };
            } else {
                let classified = contents.get(side.object.as_str()).ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Missing Git blob content",
                    )
                })?;
                side.content = clone_content(classified);
            }
        }
    }
    Ok(())
}

fn clone_content(content: &Content) -> Content {
    match content {
        Content::Text { text } => Content::Text { text: text.clone() },
        Content::Binary { size } => Content::Binary { size: *size },
        Content::TooLarge { size } => Content::TooLarge { size: *size },
        Content::Submodule => Content::Submodule,
    }
}

fn parse_batch_sizes<'a>(
    expected_oids: &'a [String],
    output: &[u8],
) -> Result<HashMap<&'a str, u64>, AppError> {
    let text = String::from_utf8(output.to_vec())?;
    let mut lines = text.lines();
    let mut sizes = HashMap::with_capacity(expected_oids.len());
    for oid in expected_oids {
        let line = lines.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Truncated Git batch-check output",
            )
        })?;
        let mut parts = line.split(' ');
        let returned_oid = parts.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Malformed Git batch-check header",
            )
        })?;
        let kind = parts.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Malformed Git batch-check header",
            )
        })?;
        let size_str = parts.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Malformed Git batch-check header",
            )
        })?;
        if parts.next().is_some() || returned_oid != oid || kind != "blob" {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Unexpected Git object in batch-check",
            ));
        }
        let size: u64 = size_str.parse()?;
        sizes.insert(oid.as_str(), size);
    }
    if lines.next().is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Unexpected trailing Git batch-check output",
        ));
    }
    Ok(sizes)
}

fn parse_batch_blobs<'a>(
    expected_oids: &'a [String],
    expected_sizes: &HashMap<&str, u64>,
    output: &[u8],
) -> Result<HashMap<&'a str, Content>, AppError> {
    let mut cursor = 0_usize;
    let mut contents = HashMap::with_capacity(expected_oids.len());
    for oid in expected_oids {
        let rest = output.get(cursor..).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Truncated Git batch output",
            )
        })?;
        let newline = rest.iter().position(|byte| *byte == b'\n').ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Unterminated Git batch header",
            )
        })?;
        let header = str::from_utf8(rest.get(..newline).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Invalid Git batch header slice",
            )
        })?)?;
        let mut parts = header.split(' ');
        let returned_oid = parts.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Malformed Git batch header",
            )
        })?;
        let kind = parts.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Malformed Git batch header",
            )
        })?;
        let size_str = parts.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Malformed Git batch header",
            )
        })?;
        if parts.next().is_some() || returned_oid != oid || kind != "blob" {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Unexpected Git object in batch output",
            ));
        }
        let size: u64 = size_str.parse()?;
        if expected_sizes.get(oid.as_str()).copied() != Some(size) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Git blob size changed during batch read",
            ));
        }
        let size_usize = usize::try_from(size)?;
        let body_start = cursor
            .checked_add(newline)
            .and_then(|value| value.checked_add(1))
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Git batch offset overflow",
                )
            })?;
        let body_end = body_start.checked_add(size_usize).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Git batch offset overflow",
            )
        })?;
        let bytes = output
            .get(body_start..body_end)
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::Service, "Truncated Git blob"))?;
        if output.get(body_end) != Some(&b'\n') {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Missing Git batch record terminator",
            ));
        }
        cursor = body_end.checked_add(1).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Git batch offset overflow",
            )
        })?;
        let classified = if bytes.contains(&0) {
            Content::Binary { size }
        } else {
            match String::from_utf8(bytes.to_vec()) {
                Ok(text) => Content::Text { text },
                Err(_) => Content::Binary { size },
            }
        };
        contents.insert(oid.as_str(), classified);
    }
    if cursor != output.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Unexpected trailing Git batch output",
        ));
    }
    Ok(contents)
}

/// Captures exact patches using one repository-wide `git diff`, with single-side formatting
/// and per-blob fallback only for rare unmatched entries (such as split typechanges).
fn build_patches(
    process: &dyn Process,
    root: &Path,
    old: &str,
    new: &str,
    inventory: &Inventory,
) -> Result<Vec<String>, AppError> {
    let needs_repo_diff = inventory.changes.iter().any(|change| {
        let old_text = readable_text(change.old.as_ref());
        let new_text = readable_text(change.new.as_ref());
        !old_text.is_empty() && !new_text.is_empty() && old_text != new_text
    });

    // Keep the owned diff string alive while borrowing per-file slices from it.
    let repo_diff_text = if needs_repo_diff {
        let bytes = git(
            process,
            root,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--no-relative",
                "--find-renames",
                "--diff-algorithm=myers",
                "--no-indent-heuristic",
                "--unified=3",
                "--inter-hunk-context=0",
                "--output-indicator-new=+",
                "--output-indicator-old=-",
                "--output-indicator-context= ",
                "--ignore-submodules=none",
                old,
                new,
                "--",
            ],
        )?;
        // A repository diff containing non-UTF8 bytes from a binary-without-NUL file falls back cleanly.
        String::from_utf8(bytes).ok()
    } else {
        None
    };
    let repo_patches = repo_diff_text
        .as_deref()
        .and_then(|text| split_patches(text).ok());

    let mut empty_blob: Option<String> = None;
    let mut patches = Vec::with_capacity(inventory.changes.len());
    for change in &inventory.changes {
        let old_text = readable_text(change.old.as_ref());
        let new_text = readable_text(change.new.as_ref());
        if old_text == new_text {
            patches.push(String::new());
            continue;
        }
        if old_text.is_empty() || new_text.is_empty() {
            patches.push(single_side_patch(old_text, new_text));
            continue;
        }
        let key = (
            change.old.as_ref().map(|side| side.path.clone()),
            change.new.as_ref().map(|side| side.path.clone()),
        );
        if let Some(patch) = repo_patches
            .as_ref()
            .and_then(|map| map.get(&key).copied())
            .filter(|patch| !patch.is_empty())
        {
            patches.push(patch.to_owned());
            continue;
        }
        let empty = match &empty_blob {
            Some(oid) => oid.as_str(),
            None => {
                let oid = line(git(process, root, &["hash-object", "-w", "--stdin"])?)?;
                commit(&oid)?;
                empty_blob = Some(oid);
                empty_blob.as_deref().unwrap_or_default()
            }
        };
        patches.push(String::from_utf8(git(
            process,
            root,
            &[
                "diff",
                "--text",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--no-relative",
                "--no-renames",
                "--diff-algorithm=myers",
                "--no-indent-heuristic",
                "--unified=3",
                "--inter-hunk-context=0",
                "--output-indicator-new=+",
                "--output-indicator-old=-",
                "--output-indicator-context= ",
                "--no-prefix",
                readable_object(change.old.as_ref(), empty),
                readable_object(change.new.as_ref(), empty),
                "--",
            ],
        )?)?);
    }
    Ok(patches)
}

fn readable_text(side: Option<&Side>) -> &str {
    match side.map(|side| &side.content) {
        Some(Content::Text { text }) => text,
        _ => "",
    }
}

/// Formats an exact single-hunk unified patch when one comparison side is empty or opaque.
fn single_side_patch(old: &str, new: &str) -> String {
    let (prefix, text, header) = if old.is_empty() {
        let count = new.split_inclusive('\n').count();
        ('+', new, format!("@@ -0,0 +1,{count} @@\n"))
    } else {
        let count = old.split_inclusive('\n').count();
        ('-', old, format!("@@ -1,{count} +0,0 @@\n"))
    };
    let mut patch = String::with_capacity(header.len().saturating_add(text.len()));
    patch.push_str(&header);
    for line in text.split_inclusive('\n') {
        patch.push(prefix);
        patch.push_str(line);
        if !line.ends_with('\n') {
            patch.push_str("\n\\ No newline at end of file\n");
        }
    }
    patch
}

/// Empty blob comparisons expose every available line when the other side is opaque or absent.
fn readable_object<'a>(side: Option<&'a Side>, empty: &'a str) -> &'a str {
    side.filter(|side| matches!(side.content, Content::Text { .. }))
        .map_or(empty, |side| side.object.as_str())
}

/// NUL-delimited raw diff records preserve arbitrary UTF-8 path spelling without C-quote parsing.
fn parse(bytes: &[u8]) -> Result<Vec<Change>, AppError> {
    if !bytes.is_empty() && !bytes.ends_with(&[0]) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Truncated raw Git inventory",
        ));
    }
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let mut fields = bytes
        .strip_suffix(&[0])
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Missing raw diff terminator",
            )
        })?
        .split(|byte| *byte == 0);
    let mut changes = Vec::new();
    while let Some(header) = fields.next() {
        let header = str::from_utf8(header)?;
        let parts = header
            .strip_prefix(':')
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::Service, "Invalid Git raw header"))?
            .split(' ')
            .collect::<Vec<_>>();
        let [old_mode, new_mode, old_object, new_object, status] = parts.as_slice() else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Incomplete Git raw header",
            ));
        };
        let kind = status
            .get(..1)
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::Service, "Empty Git change status"))?;
        if !matches!(kind, "A" | "D" | "M" | "T" | "R")
            || (kind != "R" && status.len() != 1)
            || (kind == "R"
                && status
                    .get(1..)
                    .is_none_or(|score| !score.parse::<u8>().is_ok_and(|score| score <= 100)))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Unsupported Git change status",
            ));
        }
        let path = str::from_utf8(
            fields
                .next()
                .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::Service, "Missing Git path"))?,
        )?;
        let new_path = if kind == "R" {
            str::from_utf8(fields.next().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Missing Git rename destination",
                )
            })?)?
        } else {
            path
        };
        let side = |mode: &str, object: &str, path: &str| -> Result<Option<Side>, AppError> {
            if mode == "000000" {
                if object != "0".repeat(40) {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Absent Git side has an object",
                    ));
                }
                return Ok(None);
            }
            commit(object)?;
            Ok(Some(Side {
                path: path.to_owned(),
                object: object.to_owned(),
                mode: mode.to_owned(),
                content: Content::Submodule,
            }))
        };
        changes.push(Change {
            id: String::new(),
            kind: kind.to_owned(),
            old: side(old_mode, old_object, path)?,
            new: side(new_mode, new_object, new_path)?,
        });
    }
    Ok(changes)
}

fn line(bytes: Vec<u8>) -> Result<String, AppError> {
    let text = String::from_utf8(bytes)?;
    Ok(text.trim_end_matches('\n').to_owned())
}

/// Configuration is invocation-owned; GitHub CLI alone supplies HTTPS credentials.
fn git(process: &dyn Process, root: &Path, arguments: &[&str]) -> Result<Vec<u8>, AppError> {
    let args = git_arguments(arguments, Some("!gh auth git-credential"));
    let output = process.isolated_git(root, &args)?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Isolated Git object read failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(output.stdout)
}

/// Feeds batch requests on stdin while keeping Git configuration isolated from the caller.
fn git_with_input(
    process: &dyn Process,
    root: &Path,
    arguments: &[&str],
    input: &[u8],
) -> Result<Vec<u8>, AppError> {
    let args = git_arguments(arguments, Some("!gh auth git-credential"));
    let output = process.isolated_git_with_input(root, &args, input)?;
    if !output.success {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Io,
            format!(
                "Isolated Git object read failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(output.stdout)
}

/// Keeps object reads independent of inherited hooks, replacement objects, and helpers.
fn git_arguments(arguments: &[&str], helper: Option<&str>) -> Vec<String> {
    let mut args = [
        "--no-pager",
        "--no-replace-objects",
        "-c",
        "core.hooksPath=disabled-hooks",
        "-c",
        "credential.helper=",
        "-c",
        "submodule.recurse=false",
        "-c",
        "fetch.fsckObjects=true",
        "-c",
        "maintenance.auto=false",
    ]
    .map(str::to_owned)
    .to_vec();
    if let Some(helper) = helper {
        args.extend(["-c".to_owned(), format!("credential.helper={helper}")]);
    }
    args.extend(arguments.iter().map(|value| (*value).to_owned()));
    args
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use ss_ai_assessment::Assessment;
    use ss_ai_runtime::{NativeProcess, Process, ProcessOutput};
    use tempfile::TempDir;
    use uuid::Uuid;

    use super::{parse, prepare};

    /// Counts Git invocations while redirecting the synthetic GitHub URL to a local fixture repo.
    struct CountingGit {
        repository: PathBuf,
        url: String,
        invocations: Cell<usize>,
    }

    impl Process for CountingGit {
        fn execute(
            &self,
            _program: &str,
            _arguments: &[String],
            _input: &[u8],
        ) -> io::Result<ProcessOutput> {
            unreachable!("prepare uses isolated_git / isolated_git_with_input")
        }

        fn isolated_git_with_input(
            &self,
            directory: &Path,
            arguments: &[String],
            input: &[u8],
        ) -> io::Result<ProcessOutput> {
            self.invocations
                .set(self.invocations.get().saturating_add(1));
            let mut rewritten = arguments.to_vec();
            for arg in &mut rewritten {
                if arg == &self.url {
                    *arg = self.repository.to_string_lossy().into_owned();
                }
            }
            NativeProcess::new(directory).isolated_git_with_input(directory, &rewritten, input)
        }
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn batched_prepare_uses_constant_git_invocations_and_validates_every_patch() {
        let repo = TempDir::new().unwrap();
        run_git(repo.path(), &["init", "--quiet"]);
        for i in 0_usize..50 {
            fs::write(
                repo.path().join(format!("mod_{i}.txt")),
                format!("line 1\nold value {i}\nline 3\n"),
            )
            .unwrap();
        }
        for i in 0_usize..20 {
            fs::write(
                repo.path().join(format!("del_{i}.txt")),
                format!("deleted {i}\n"),
            )
            .unwrap();
        }
        for i in 0_usize..10 {
            fs::write(
                repo.path().join(format!("old_ren_{i}.txt")),
                format!("unique rename payload {i}\nline 2\nline 3\nline 4\n"),
            )
            .unwrap();
        }
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "base"]);
        let old = run_git(repo.path(), &["rev-parse", "HEAD"]);

        for i in 0_usize..50 {
            fs::write(
                repo.path().join(format!("mod_{i}.txt")),
                format!("line 1\nnew value {i}\nline 3\n"),
            )
            .unwrap();
        }
        for i in 0_usize..20 {
            fs::remove_file(repo.path().join(format!("del_{i}.txt"))).unwrap();
            fs::write(
                repo.path().join(format!("add_{i}.txt")),
                format!("added {i}\n"),
            )
            .unwrap();
        }
        for i in 0_usize..10 {
            fs::remove_file(repo.path().join(format!("old_ren_{i}.txt"))).unwrap();
            fs::write(
                repo.path().join(format!("new_ren_{i}.txt")),
                format!("unique rename payload {i}\nline 2\nline 3\nline 4 edited\n"),
            )
            .unwrap();
        }
        run_git(repo.path(), &["add", "-A"]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "head"]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);

        let process = CountingGit {
            repository: repo.path().to_path_buf(),
            url: "https://github.com/example/widgets".to_owned(),
            invocations: Cell::new(0),
        };
        let (inventory, patches) = prepare(&process, &process.url, &old, &new, None).unwrap();
        assert_eq!(inventory.changes.len(), 100);
        assert_eq!(patches.len(), 100);
        // Constant Git process count (init, fetch, batch-check commits/trees, diff --raw,
        // batch-check sizes, batch blobs, single repo-wide diff) regardless of 100 changed files.
        assert!(
            process.invocations.get() <= 8,
            "expected <= 8 git invocations for 100 files, got {}",
            process.invocations.get()
        );
        // Validates every generated patch byte-for-byte against captured source blobs.
        let assessment =
            Assessment::new_direct(inventory, &patches, "snapshot", "policy", "discussion")
                .unwrap();
        assert_eq!(assessment.inventory.changes.len(), 100);
    }

    #[test]
    fn raw_inventory_requires_exact_complete_records() {
        let old = "a".repeat(40);
        let new = "b".repeat(40);
        let renamed = format!(":100644 100644 {old} {new} R100\0old name\0new\nname\0");
        let changes = parse(renamed.as_bytes()).unwrap();
        let change = changes.first().unwrap();
        assert_eq!(change.old.as_ref().unwrap().path, "old name");
        assert_eq!(change.new.as_ref().unwrap().path, "new\nname");
        for malformed in [
            format!(":100644 100644 {old} {new} R101\0old\0new\0"),
            format!(":100644 100644 {old} {new} R100\0old\0"),
            format!(":100644 100644 {old} {new} M\0unterminated"),
            format!(":000000 100644 {old} {new} A\0new\0"),
            format!(":100644 100644 {old} {new} Q\0path\0"),
        ] {
            parse(malformed.as_bytes()).unwrap_err();
        }
        parse(&[0xff, 0]).unwrap_err();
        assert!(parse(&[]).unwrap().is_empty());
    }

    #[test]
    fn bounded_generated_raw_records_terminate_without_panics() {
        // Fresh seeds cover truncated and arbitrary byte records without a separate fuzz runner.
        for _ in 0..64 {
            let seed = Uuid::new_v4();
            for end in 0..=seed.as_bytes().len() {
                let input = seed.as_bytes().get(..end).unwrap();
                drop(parse(input));
            }
        }
    }
}
