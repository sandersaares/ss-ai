use std::collections::{HashMap, HashSet};
use std::path::Path;

use ohno::AppError;
use ss_ai_assessment::{Change, Content, Inventory, Side, TargetProjection, change_id};
use ss_ai_git::{PostAnchorCommit, post_anchor_commit_paths, split_patches};
use tempfile::TempDir;

use crate::Process;
use crate::error::fail;
use crate::github_approval::commit;
use crate::target::{Platform, Target};
use crate::transport::Transport;

/// Single-file and total snapshot byte budgets keep large trees bounded in memory and state.
const MAX_BLOB_BYTES: u64 = 1024 * 1024;
const TOTAL_BLOB_BUDGET_BYTES: u64 = 64 * 1024 * 1024;

/// Carries provider routing and credentials across isolated Git fetch phases.
struct RemoteGit<'a> {
    /// Selects OAuth or GitHub credential handling for each fetch.
    target: &'a Target,
    /// Exact repository URL repeated across fallback attempts.
    url: &'a str,
    /// Invocation-scoped ADO credential, absent for GitHub.
    token: Option<&'a str>,
}

/// Indexes ancestor, approval, and target stages in merge-tree conflict records.
type ConflictStages = [Option<(String, String)>; 3];

/// Identifies a stage path and the resolution records Git emitted for it.
struct MergeTreeMessage {
    /// Paths named by this merge-tree informational record.
    paths: Vec<String>,
    /// Git's machine-readable conflict or informational record type.
    kind: String,
}

/// Holds the tree, conflicted stages, and messages from one merge-tree result.
struct ParsedMergeTree {
    /// Resulting merge tree identifier.
    tree: String,
    /// Conflict stage entries keyed by repository path.
    conflicts: HashMap<String, ConflictStages>,
    /// Structured informational records emitted by merge-tree.
    messages: Vec<MergeTreeMessage>,
}

/// Fetches only into an owned bare store and never executes source content or repository hooks.
pub(crate) fn prepare(
    process: &dyn Process,
    url: &str,
    old: &str,
    new: &str,
    target_ref: Option<&str>,
    tenant: Option<&str>,
    historical_commits: &[String],
) -> Result<(Inventory, Vec<String>, Vec<PostAnchorCommit>), AppError> {
    commit(old)?;
    commit(new)?;
    let target = Target::repository(url)?;
    let token = (target.platform == Platform::AzureDevOps)
        .then(|| Transport::azure_access_token(process, tenant))
        .transpose()?;
    let remote = RemoteGit {
        target: &target,
        url,
        token: token.as_deref(),
    };
    let temporary = TempDir::new()?;
    let root = temporary.path();
    git(process, root, &["init", "--bare", "--template="])?;
    let target_ref = match target_ref {
        Some(value) if valid_target_ref(process, root, value)? => Some(value),
        _ => None,
    };
    let mut bases = if old != new {
        resolve_target_bases(
            process,
            &target,
            url,
            old,
            new,
            target_ref,
            token.as_deref(),
        )?
    } else {
        None
    };
    fetch_endpoints(process, root, &remote, old, new, &mut bases)?;
    fetch_historical_commits(process, root, &remote, historical_commits)?;
    let (old_commit_tree, new_tree) = verify_commits_and_trees(process, root, old, new)?;
    let (old_tree, target_projection, mut changes) = projected_comparison(
        process,
        root,
        old,
        old_commit_tree,
        &new_tree,
        target_ref,
        bases.as_ref(),
    )?;
    populate_contents(process, root, &mut changes)?;
    for change in &mut changes {
        change.id = change_id(&change.kind, change.old.as_ref(), change.new.as_ref())?;
    }
    let inventory = Inventory {
        old_commit: old.to_owned(),
        new_commit: new.to_owned(),
        old_tree,
        new_tree,
        target_projection,
        changes,
        complete: true,
    };
    inventory.validate()?;
    let patches = build_patches(process, root, &inventory)?;
    let mut commit_paths = post_anchor_commit_paths(process, root, old, new)?;
    for historical in historical_commits {
        if !commit_exists(process, root, historical) {
            continue;
        }
        // A force-push endpoint may precede the approval anchor. Reverse that
        // range so the local graph retains proof that it is an old ancestor
        // instead of mistaking an empty old..historical range for unavailable ancestry.
        let (range_old, range_new) = if commit_is_ancestor(process, root, historical, old) {
            (historical.as_str(), old)
        } else {
            (old, historical.as_str())
        };
        for mut commit in post_anchor_commit_paths(process, root, range_old, range_new)? {
            // Historical tips prove ancestry only. Their paths must not bind
            // discarded pre-push commits to the current endpoint inventory.
            commit.changed_paths.clear();
            if !commit_paths
                .iter()
                .any(|existing| existing.commit_id == commit.commit_id)
            {
                commit_paths.push(commit);
            }
        }
    }
    Ok((inventory, patches, commit_paths))
}

/// Resolves monotonic target advancement in an ephemeral promisor-independent graph store.
fn resolve_target_bases(
    process: &dyn Process,
    target: &Target,
    url: &str,
    old: &str,
    new: &str,
    target_ref: Option<&str>,
    token: Option<&str>,
) -> Result<Option<(String, String)>, AppError> {
    let Some(target_ref) = target_ref else {
        return Ok(None);
    };
    let graph = TempDir::new()?;
    let root = graph.path();
    git(process, root, &["init", "--bare", "--template="])?;
    let refspec = format!("{target_ref}:refs/ss-ai/target");
    let refs = [old, new, refspec.as_str()];
    if !fetch_graph(process, root, target, url, &refs, token)? {
        return Ok(None);
    }
    let old_base = merge_base(process, root, old, "refs/ss-ai/target")?;
    let new_base = merge_base(process, root, new, "refs/ss-ai/target")?;
    let (Some(old_base), Some(new_base)) = (old_base, new_base) else {
        return Ok(None);
    };
    if old_base == new_base {
        return Ok(None);
    }
    let ancestry = git_raw(
        process,
        root,
        &["merge-base", "--is-ancestor", &old_base, &new_base],
    )?;
    Ok((ancestry.exit_code == Some(0)).then_some((old_base, new_base)))
}

/// Resolves exactly one merge base because criss-cross graph evidence cannot be projected soundly.
fn merge_base(
    process: &dyn Process,
    root: &Path,
    first: &str,
    second: &str,
) -> Result<Option<String>, AppError> {
    let output = git_raw(process, root, &["merge-base", "--all", first, second])?;
    if output.exit_code != Some(0) {
        return Ok(None);
    }
    let text = String::from_utf8(output.stdout)?;
    let lines = text.lines().collect::<Vec<_>>();
    let [base] = lines.as_slice() else {
        return Ok(None);
    };
    commit(base)?;
    Ok(Some((*base).to_owned()))
}

/// Tries partial-clone filters before accepting a complete graph fetch.
fn fetch_graph(
    process: &dyn Process,
    root: &Path,
    target: &Target,
    url: &str,
    refs: &[&str],
    token: Option<&str>,
) -> Result<bool, AppError> {
    for filter in [Some("tree:0"), Some("blob:none"), None] {
        let mut args = vec!["fetch".to_owned()];
        if let Some(filter) = filter {
            args.push(format!("--filter={filter}"));
        }
        args.extend([
            "--no-tags".to_owned(),
            "--no-write-fetch-head".to_owned(),
            "--no-recurse-submodules".to_owned(),
            "--no-auto-maintenance".to_owned(),
            url.to_owned(),
        ]);
        args.extend(refs.iter().map(|value| (*value).to_owned()));
        if fetch_raw(process, root, target, url, &args, token)?.success {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Fetches endpoint ancestry and materializes endpoint trees and blobs for local reads.
fn fetch_endpoints(
    process: &dyn Process,
    root: &Path,
    remote: &RemoteGit<'_>,
    old: &str,
    new: &str,
    bases: &mut Option<(String, String)>,
) -> Result<(), AppError> {
    if let Some((old_base, new_base)) = bases.clone() {
        let refs = [old, new, old_base.as_str(), new_base.as_str()];
        if fetch_endpoint_refs(
            process,
            root,
            remote.target,
            remote.url,
            &refs,
            remote.token,
        )?
        .is_none()
        {
            return Ok(());
        }
        *bases = None;
    }
    if let Some(output) = fetch_endpoint_refs(
        process,
        root,
        remote.target,
        remote.url,
        &[old, new],
        remote.token,
    )? {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = match remote.token {
            Some(token) => stderr.replace(token, "[redacted]"),
            None => stderr.into_owned(),
        };
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            format!("Isolated Git endpoint fetch failed: {stderr}"),
        ));
    }
    Ok(())
}

/// Fetches pre-push tips independently so unavailable history only weakens chronology proof.
fn fetch_historical_commits(
    process: &dyn Process,
    root: &Path,
    remote: &RemoteGit<'_>,
    commits: &[String],
) -> Result<(), AppError> {
    for commit in commits {
        _ = fetch_endpoint_refs(
            process,
            root,
            remote.target,
            remote.url,
            &[commit],
            remote.token,
        )?;
    }
    Ok(())
}

/// Reports whether optional historical ancestry was materialized in the local store.
fn commit_exists(process: &dyn Process, root: &Path, oid: &str) -> bool {
    git_raw(
        process,
        root,
        &["cat-file", "-e", &format!("{oid}^{{commit}}")],
    )
    .is_ok_and(|output| output.success)
}

/// Reports only ancestry positively proven by the materialized local graph.
fn commit_is_ancestor(
    process: &dyn Process,
    root: &Path,
    ancestor: &str,
    descendant: &str,
) -> bool {
    git_raw(
        process,
        root,
        &["merge-base", "--is-ancestor", ancestor, descendant],
    )
    .is_ok_and(|output| output.success)
}

/// Fetches complete endpoint ancestry because chronology cannot use ordering alone.
fn fetch_endpoint_refs(
    process: &dyn Process,
    root: &Path,
    target: &Target,
    url: &str,
    refs: &[&str],
    token: Option<&str>,
) -> Result<Option<ss_ai_runtime::ProcessOutput>, AppError> {
    let mut complete_endpoints = vec![
        "fetch".to_owned(),
        "--no-tags".to_owned(),
        "--no-write-fetch-head".to_owned(),
        "--no-recurse-submodules".to_owned(),
        "--no-auto-maintenance".to_owned(),
        "--depth=1".to_owned(),
        url.to_owned(),
    ];
    complete_endpoints.extend(refs.iter().map(|value| (*value).to_owned()));
    let materialized = fetch_raw(process, root, target, url, &complete_endpoints, token)?;
    if !materialized.success {
        return Ok(Some(materialized));
    }

    // A shallow fetch of a single-commit repository is complete and has no shallow
    // boundary file; Git rejects --unshallow in that state.
    let shallow = git(process, root, &["rev-parse", "--is-shallow-repository"])?;
    if String::from_utf8(shallow)?.trim() != "true" {
        return Ok(None);
    }

    let mut filtered_ancestry = vec![
        "fetch".to_owned(),
        "--filter=blob:none".to_owned(),
        "--unshallow".to_owned(),
        "--no-tags".to_owned(),
        "--no-write-fetch-head".to_owned(),
        "--no-recurse-submodules".to_owned(),
        "--no-auto-maintenance".to_owned(),
        url.to_owned(),
    ];
    filtered_ancestry.extend(refs.iter().map(|value| (*value).to_owned()));
    let ancestry = fetch_raw(process, root, target, url, &filtered_ancestry, token)?;
    if ancestry.success {
        return Ok(None);
    }

    // Older or restricted remotes can reject partial-clone filters. Retrying the
    // unshallow fetch without the filter still preserves the complete endpoint blobs.
    filtered_ancestry.remove(1);
    let ancestry = fetch_raw(process, root, target, url, &filtered_ancestry, token)?;
    Ok((!ancestry.success).then_some(ancestry))
}

/// Projects only conflicts whose resulting comparison cannot hide PR changes.
fn projected_comparison(
    process: &dyn Process,
    root: &Path,
    old: &str,
    old_commit_tree: String,
    new_tree: &str,
    target_ref: Option<&str>,
    bases: Option<&(String, String)>,
) -> Result<(String, Option<TargetProjection>, Vec<Change>), AppError> {
    let direct = |old_tree: String| -> Result<_, AppError> {
        let changes = diff_changes(process, root, &old_tree, new_tree)?;
        Ok((old_tree, None, changes))
    };
    let (Some(target_ref), Some((old_base, new_base))) = (target_ref, bases) else {
        return direct(old_commit_tree);
    };
    let output = git_raw(
        process,
        root,
        &[
            "merge-tree",
            "--write-tree",
            "--messages",
            "-z",
            &format!("--merge-base={old_base}"),
            old,
            new_base,
        ],
    )?;
    let parsed = match output.exit_code {
        Some(0) => parse_merge_tree(&output.stdout, false),
        Some(1) => parse_merge_tree(&output.stdout, true),
        _ => return direct(old_commit_tree),
    };
    let Ok(ParsedMergeTree {
        tree: projected_tree,
        conflicts,
        messages,
    }) = parsed
    else {
        return direct(old_commit_tree);
    };
    let changes = diff_changes(process, root, &projected_tree, new_tree)?;
    let accepted = match output.exit_code {
        Some(0) => {
            conflicts.is_empty()
                && messages
                    .iter()
                    .all(|message| message.kind == "Auto-merging")
        }
        Some(1) => {
            let mut conflict_paths = HashSet::new();
            let mut has_supported_conflict = false;
            let supported_messages = messages.iter().all(|message| {
                if message.kind == "Auto-merging" {
                    return true;
                }
                if !matches!(
                    message.kind.as_str(),
                    "CONFLICT (content)" | "CONFLICT (contents)" | "CONFLICT (modify/delete)"
                ) {
                    return false;
                }
                has_supported_conflict = true;
                message.paths.iter().all(|path| {
                    conflict_paths.insert(path.clone());
                    conflicts.contains_key(path)
                })
            });
            has_supported_conflict
                && supported_messages
                && !conflicts.is_empty()
                && conflicts.keys().all(|path| conflict_paths.contains(path))
                && conflicts_are_visible(process, root, &conflicts, &changes)?
        }
        _ => false,
    };
    if !accepted {
        return direct(old_commit_tree);
    }
    Ok((
        projected_tree,
        Some(TargetProjection {
            target_ref: target_ref.to_owned(),
            old_base_commit: old_base.clone(),
            new_base_commit: new_base.clone(),
            conflicted_path_count: conflicts.len(),
        }),
        changes,
    ))
}

/// Parses merge-tree's NUL-delimited result and its optional conflict-stage records.
fn parse_merge_tree(output: &[u8], with_conflicts: bool) -> Result<ParsedMergeTree, AppError> {
    if !output.ends_with(b"\0") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Missing merge-tree record terminator",
        ));
    }
    let mut records = output.split(|byte| *byte == 0).peekable();
    let tree = str::from_utf8(records.next().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::Service,
            "Missing merge-tree result",
        )
    })?)?;
    commit(tree)?;
    let mut conflicts: HashMap<String, ConflictStages> = HashMap::new();
    if with_conflicts {
        let mut terminated = false;
        for record in &mut records {
            if record.is_empty() {
                terminated = true;
                break;
            }
            let separator = record
                .iter()
                .position(|byte| *byte == b'\t')
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Malformed merge-tree conflict record",
                    )
                })?;
            let metadata = record.get(..separator).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Invalid merge-tree conflict metadata",
                )
            })?;
            let path = record.get(separator.saturating_add(1)..).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Invalid merge-tree conflict path",
                )
            })?;
            let fields = str::from_utf8(metadata)?.split(' ').collect::<Vec<_>>();
            let [mode, oid, stage] = fields.as_slice() else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Incomplete merge-tree conflict stage",
                ));
            };
            let stage = stage
                .parse::<usize>()
                .ok()
                .filter(|stage| (1..=3).contains(stage))
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Invalid merge-tree conflict stage",
                    )
                })?;
            commit(oid)?;
            let path = str::from_utf8(path)?.to_owned();
            let stages = conflicts.entry(path).or_insert_with(|| [None, None, None]);
            let index = stage.saturating_sub(1);
            if stages
                .get_mut(index)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Invalid merge-tree conflict index",
                    )
                })?
                .replace(((*mode).to_owned(), (*oid).to_owned()))
                .is_some()
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Duplicate merge-tree conflict stage",
                ));
            }
        }
        if !terminated {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Missing merge-tree conflict-record terminator",
            ));
        }
    } else {
        if records.peek().is_some_and(|record| !record.is_empty()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Missing merge-tree message-record terminator",
            ));
        }
        if records.peek().is_some() {
            _ = records.next();
        }
    }
    let mut messages = Vec::new();
    while let Some(count) = records.next() {
        if count.is_empty() {
            if records.any(|record| !record.is_empty()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Unexpected merge-tree trailing output",
                ));
            }
            break;
        }
        let count = str::from_utf8(count)?
            .parse::<usize>()
            .ok()
            .filter(|count| *count > 0)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Invalid merge-tree message path count",
                )
            })?;
        let mut paths = Vec::with_capacity(count);
        for _ in 0..count {
            let path = str::from_utf8(records.next().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Incomplete merge-tree message paths",
                )
            })?)?
            .to_owned();
            if path.is_empty() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Empty merge-tree message path",
                ));
            }
            paths.push(path);
        }
        let kind = str::from_utf8(records.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Missing merge-tree message type",
            )
        })?)?
        .to_owned();
        str::from_utf8(records.next().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Missing merge-tree message text",
            )
        })?)?;
        if kind.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Empty merge-tree message type",
            ));
        }
        messages.push(MergeTreeMessage { paths, kind });
    }
    Ok(ParsedMergeTree {
        tree: tree.to_owned(),
        conflicts,
        messages,
    })
}

/// Checks conflict shapes and bounded blobs before accepting projected comparison.
fn conflicts_are_visible(
    process: &dyn Process,
    root: &Path,
    conflicts: &HashMap<String, ConflictStages>,
    changes: &[Change],
) -> Result<bool, AppError> {
    let mut text_conflicts = Vec::new();
    for (path, stages) in conflicts {
        if let (Some((_, old_oid)), None) = (&stages[1], &stages[2]) {
            if !changes.iter().any(|change| {
                change
                    .old
                    .as_ref()
                    .is_some_and(|side| side.path == *path && side.object == *old_oid)
                    && change.new.as_ref().is_none_or(|side| side.path != *path)
            }) {
                return Ok(false);
            }
            continue;
        }
        let (Some((old_mode, old_oid)), Some((new_base_mode, new_base_oid))) =
            (&stages[1], &stages[2])
        else {
            return Ok(false);
        };
        if !matches!(old_mode.as_str(), "100644" | "100755")
            || !matches!(new_base_mode.as_str(), "100644" | "100755")
        {
            return Ok(false);
        }
        let Some((projected, current)) = changes.iter().find_map(|change| {
            if change.kind != "M" {
                return None;
            }
            let projected = change.old.as_ref().filter(|side| {
                side.path == *path && side.object != *old_oid && side.object != *new_base_oid
            })?;
            let current = change
                .new
                .as_ref()
                .filter(|side| side.path == *path && side.object != projected.object)?;
            Some((projected, current))
        }) else {
            return Ok(false);
        };
        text_conflicts.push((projected.object.clone(), current.object.clone()));
    }
    if text_conflicts.is_empty() {
        return Ok(true);
    }

    let mut oids = Vec::new();
    let mut seen = HashSet::new();
    for (projected, current) in &text_conflicts {
        for oid in [projected, current] {
            if seen.insert(oid.clone()) {
                oids.push(oid.clone());
            }
        }
    }
    let mut check_input = String::new();
    for oid in &oids {
        check_input.push_str(oid);
        check_input.push('\n');
    }
    let sizes = parse_batch_sizes(
        &oids,
        &git_with_input(
            process,
            root,
            &[
                "cat-file",
                "--batch-check=%(objectname) %(objecttype) %(objectsize)",
            ],
            check_input.as_bytes(),
        )?,
    )?;
    let mut total = 0_u64;
    for oid in &oids {
        let size = *sizes.get(oid.as_str()).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Missing conflict blob size",
            )
        })?;
        if size > MAX_BLOB_BYTES {
            return Ok(false);
        }
        total = total.checked_add(size).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Conflict blob size overflow",
            )
        })?;
        if total > TOTAL_BLOB_BUDGET_BYTES {
            return Ok(false);
        }
    }

    let mut read_input = String::new();
    for oid in &oids {
        read_input.push_str(oid);
        read_input.push('\n');
    }
    let contents = parse_batch_blobs(
        &oids,
        &sizes,
        &git_with_input(
            process,
            root,
            &[
                "cat-file",
                "--batch=%(objectname) %(objecttype) %(objectsize)",
            ],
            read_input.as_bytes(),
        )?,
    )?;
    Ok(text_conflicts.into_iter().all(|(projected, current)| {
        let text = |oid: &str| match contents.get(oid) {
            Some(Content::Text { text }) => Some(text.as_str()),
            _ => None,
        };
        text(&projected).is_some_and(has_opening_conflict_marker)
            && text(&current).is_some_and(|text| !has_conflict_marker(text))
    }))
}

/// Recognizes the opening marker that proves Git synthesized a text conflict blob.
fn has_opening_conflict_marker(text: &str) -> bool {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .any(|line| line.starts_with("<<<<<<<"))
}

/// Detects any Git conflict marker retained in a resolved side.
fn has_conflict_marker(text: &str) -> bool {
    text.as_bytes()
        .split(|&byte| byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .any(|line| {
            line.starts_with(b"<<<<<<<")
                || line.starts_with(b"|||||||")
                || (line.len() >= 7 && line.iter().all(|&byte| byte == b'='))
                || line.starts_with(b">>>>>>>")
        })
}

/// Validates both safe transport spelling and Git's complete ref grammar.
fn valid_target_ref(process: &dyn Process, root: &Path, value: &str) -> Result<bool, AppError> {
    let Some(suffix) = value.strip_prefix("refs/heads/") else {
        return Ok(false);
    };
    if suffix.is_empty()
        || value.chars().any(|character| {
            character == ':' || character.is_whitespace() || character.is_control()
        })
    {
        return Ok(false);
    }
    Ok(git_raw(process, root, &["check-ref-format", value])?.success)
}

/// Runs one isolated Git command while preserving provider refusal output.
fn git_raw(
    process: &dyn Process,
    root: &Path,
    arguments: &[&str],
) -> Result<ss_ai_runtime::ProcessOutput, AppError> {
    Ok(process.isolated_git(
        root,
        &git_arguments(arguments, Some("!gh auth git-credential")),
    )?)
}

/// Executes a fetch with provider-appropriate credentials and intact output.
fn fetch_raw(
    process: &dyn Process,
    root: &Path,
    target: &Target,
    url: &str,
    arguments: &[String],
    token: Option<&str>,
) -> Result<ss_ai_runtime::ProcessOutput, AppError> {
    if target.platform == Platform::AzureDevOps {
        let token = token.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Missing Azure Git OAuth token",
            )
        })?;
        let mut args = vec!["-c".to_owned(), "http.followRedirects=false".to_owned()];
        args.extend(git_arguments_owned(arguments, None));
        return Ok(process.isolated_git_oauth(root, &args, url, token)?);
    }
    Ok(process.isolated_git(
        root,
        &git_arguments_owned(arguments, Some("!gh auth git-credential")),
    )?)
}

/// Captures a complete raw diff for one exact pair of trees.
fn diff_changes(
    process: &dyn Process,
    root: &Path,
    old_tree: &str,
    new_tree: &str,
) -> Result<Vec<Change>, AppError> {
    parse(&git(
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
            old_tree,
            new_tree,
            "--",
        ],
    )?)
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
                &inventory.old_tree,
                &inventory.new_tree,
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
    let owned = arguments
        .iter()
        .map(|value| (*value).to_owned())
        .collect::<Vec<_>>();
    git_arguments_owned(&owned, helper)
}

/// Keeps object and fetch reads on identical isolated Git configuration.
fn git_arguments_owned(arguments: &[String], helper: Option<&str>) -> Vec<String> {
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
    args.extend_from_slice(arguments);
    args
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, VecDeque};
    use std::fmt::Write as _;
    use std::fs;
    use std::io::{self, Write as _};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use sha2::{Digest, Sha256};
    use ss_ai_assessment::{
        Assessment, Content, SELF_AUTHORED_REQUEST_SCHEMA_VERSION, SelfAuthoredRequestDocument,
    };
    use ss_ai_runtime::{NativeProcess, Process, ProcessOutput};
    use tempfile::TempDir;
    use uuid::Uuid;

    use crate::target::Target;

    use super::{MAX_BLOB_BYTES, fetch_endpoint_refs, parse, parse_merge_tree, prepare};

    /// Supplies the empty extraction used by inventory-only assessment checks.
    fn empty_self_authored_requests(
        snapshot: &str,
        discussion: &str,
    ) -> SelfAuthoredRequestDocument {
        SelfAuthoredRequestDocument {
            schema_version: SELF_AUTHORED_REQUEST_SCHEMA_VERSION,
            snapshot_digest: snapshot.to_owned(),
            discussion_digest: format!("{:x}", Sha256::digest(discussion.as_bytes())),
            authenticated_account_id: String::new(),
            approval_anchor_review_id: String::new(),
            approval_anchor_timestamp: String::new(),
            commit_timestamps: BTreeMap::new(),
            change_commits: BTreeMap::new(),
            requests: Vec::new(),
            excluded_chronology_diagnostics: Vec::new(),
        }
    }

    /// Counts Git invocations while redirecting the synthetic GitHub URL to a local fixture repo.
    struct CountingGit {
        repository: PathBuf,
        url: String,
        invocations: Cell<usize>,
    }

    impl Process for CountingGit {
        fn execute(
            &self,
            program: &str,
            arguments: &[String],
            input: &[u8],
        ) -> io::Result<ProcessOutput> {
            self.invocations
                .set(self.invocations.get().saturating_add(1));
            NativeProcess::new(&self.repository).execute(program, arguments, input)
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

    /// Records endpoint fetch arguments and supplies controlled provider refusals.
    struct FetchScript {
        calls: RefCell<Vec<Vec<String>>>,
        outputs: RefCell<VecDeque<ProcessOutput>>,
    }

    impl Process for FetchScript {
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
                .expect("every endpoint fetch has a scripted output"))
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

    /// Creates a repository with a configurable target branch and one approved PR commit.
    fn projection_repo() -> (TempDir, String, String) {
        let repo = TempDir::new().unwrap();
        let bundle = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("projection.bundle");
        fs::remove_dir(repo.path()).unwrap();
        let output = Command::new("git")
            .args(["clone", "--quiet"])
            .arg(&bundle)
            .arg(repo.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git clone failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let base = read_ref(repo.path(), "refs/tags/base");
        let old = read_ref(repo.path(), "refs/heads/main");
        let target = read_ref(repo.path(), "refs/remotes/origin/target");
        fs::write(repo.path().join(".git/refs/heads/target"), target).unwrap();
        (repo, base, old)
    }

    /// Reads one cloned fixture ref without launching another Git process.
    fn read_ref(repository: &Path, reference: &str) -> String {
        let loose = repository.join(".git").join(reference);
        if loose.exists() {
            return fs::read_to_string(loose).unwrap().trim().to_owned();
        }
        fs::read_to_string(repository.join(".git").join("packed-refs"))
            .unwrap()
            .lines()
            .find_map(|line| {
                let (object, name) = line.split_once(' ')?;
                (name == reference).then(|| object.to_owned())
            })
            .unwrap()
    }

    type ImportedFile<'a> = (&'a str, &'a [u8]);
    type ImportedCommit<'a> = (
        &'a str,
        Option<&'a str>,
        &'a str,
        &'a [ImportedFile<'a>],
        &'a [(&'a str, Option<&'a [u8]>)],
    );

    /// Builds complete repository histories without spawning Git for each commit.
    fn fast_import_repository<const N: usize>(
        repository: &Path,
        commits: &[ImportedCommit<'_>; N],
    ) -> [String; N] {
        run_git(
            repository,
            &["-c", "init.defaultBranch=main", "init", "--quiet"],
        );
        let marks_path = repository.join(".git").join("fixture-fast-import-marks");
        let mut export_marks = std::ffi::OsString::from("--export-marks=");
        export_marks.push(&marks_path);
        let mut child = Command::new("git")
            .current_dir(repository)
            .args(["fast-import", "--quiet"])
            .arg(export_marks)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stream = child.stdin.take().unwrap();
        for (index, (reference, parent, message, additions, changes)) in commits.iter().enumerate()
        {
            let mark = index.checked_add(1).unwrap();
            writeln!(stream, "commit {reference}").unwrap();
            writeln!(stream, "mark :{mark}").unwrap();
            writeln!(stream, "author Test <test@example.com> 1760000000 +0000").unwrap();
            writeln!(stream, "committer Test <test@example.com> 1760000000 +0000").unwrap();
            writeln!(stream, "data {}", message.len()).unwrap();
            stream.write_all(message.as_bytes()).unwrap();
            stream.write_all(b"\n").unwrap();
            if let Some(parent) = parent {
                writeln!(stream, "from {parent}").unwrap();
            }
            for (path, contents) in *additions {
                writeln!(stream, "M 100644 inline {path}").unwrap();
                writeln!(stream, "data {}", contents.len()).unwrap();
                stream.write_all(contents).unwrap();
                stream.write_all(b"\n").unwrap();
            }
            for (path, contents) in *changes {
                if let Some(contents) = contents {
                    writeln!(stream, "M 100644 inline {path}").unwrap();
                    writeln!(stream, "data {}", contents.len()).unwrap();
                    stream.write_all(contents).unwrap();
                    stream.write_all(b"\n").unwrap();
                } else {
                    writeln!(stream, "D {path}").unwrap();
                }
            }
            stream.write_all(b"\n").unwrap();
        }
        stream.write_all(b"done\n").unwrap();
        drop(stream);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "git fast-import failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        run_git(
            repository,
            &["reset", "--quiet", "--hard", "refs/heads/main"],
        );
        let marks = fs::read_to_string(marks_path).unwrap();
        let values = marks
            .lines()
            .map(|line| line.split_once(' ').unwrap().1.to_owned())
            .collect::<Vec<_>>();
        std::array::from_fn(|index| values.get(index).unwrap().clone())
    }

    fn process(repo: &TempDir) -> CountingGit {
        CountingGit {
            repository: repo.path().to_path_buf(),
            url: "https://github.com/example/widgets".to_owned(),
            invocations: Cell::new(0),
        }
    }

    fn prepare_projection(
        process: &CountingGit,
        old: &str,
        new: &str,
        target_ref: Option<&str>,
    ) -> (ss_ai_assessment::Inventory, Vec<String>) {
        let (inventory, patches, _) =
            prepare(process, &process.url, old, new, target_ref, None, &[]).unwrap();
        (inventory, patches)
    }

    #[test]
    fn endpoint_fetch_materializes_blobs_before_filter_fallback() {
        let url = "https://github.com/example/widgets";
        let target = Target::repository(url).unwrap();
        let old = "a".repeat(40);
        let new = "b".repeat(40);
        let repository = TempDir::new().unwrap();
        let process = FetchScript {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, b"true\n".to_vec(), Vec::new()),
                ProcessOutput::new(false, Vec::new(), b"filter unsupported".to_vec()),
                ProcessOutput::new(true, Vec::new(), Vec::new()),
            ])),
        };

        let failure = fetch_endpoint_refs(
            &process,
            repository.path(),
            &target,
            url,
            &[&old, &new],
            None,
        )
        .unwrap();

        assert!(failure.is_none());
        let calls = process.calls.borrow();
        let [materialized, shallow_check, filtered, fallback] = calls.as_slice() else {
            panic!("the endpoint fetch sequence changed");
        };
        assert!(materialized.iter().any(|argument| argument == "--depth=1"));
        assert!(
            materialized
                .iter()
                .all(|argument| argument != "--filter=blob:none")
        );
        assert!(
            shallow_check
                .iter()
                .any(|argument| argument == "--is-shallow-repository")
        );
        assert!(
            filtered
                .iter()
                .any(|argument| argument == "--filter=blob:none")
        );
        assert!(filtered.iter().any(|argument| argument == "--unshallow"));
        assert!(
            fallback
                .iter()
                .all(|argument| argument != "--filter=blob:none")
        );
        assert!(fallback.iter().any(|argument| argument == "--unshallow"));
    }

    #[test]
    fn endpoint_fetch_does_not_unshallow_complete_repository() {
        let url = "https://github.com/example/widgets";
        let target = Target::repository(url).unwrap();
        let old = "a".repeat(40);
        let new = "b".repeat(40);
        let repository = TempDir::new().unwrap();
        let process = FetchScript {
            calls: RefCell::default(),
            outputs: RefCell::new(VecDeque::from([
                ProcessOutput::new(true, Vec::new(), Vec::new()),
                ProcessOutput::new(true, b"false\n".to_vec(), Vec::new()),
            ])),
        };

        let failure = fetch_endpoint_refs(
            &process,
            repository.path(),
            &target,
            url,
            &[&old, &new],
            None,
        )
        .unwrap();

        assert!(failure.is_none());
        let calls = process.calls.borrow();
        let [materialized, shallow_check] = calls.as_slice() else {
            panic!("complete repositories must not be unshallowed");
        };
        assert!(materialized.iter().any(|argument| argument == "--depth=1"));
        assert!(
            materialized
                .iter()
                .all(|argument| argument != "--unshallow")
        );
        assert!(
            shallow_check
                .iter()
                .any(|argument| argument == "--is-shallow-repository")
        );
    }

    #[test]
    fn unchanged_target_uses_direct_comparison() {
        let (repo, base, old) = projection_repo();
        fs::write(repo.path().join("shared.txt"), "pr source\n").unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "more pr work"]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let process = process(&repo);
        let (inventory, _) = prepare_projection(&process, &old, &new, Some("refs/heads/target"));
        assert_ne!(inventory.old_tree, inventory.new_tree);
        assert_eq!(inventory.changes.len(), 1);
        assert!(inventory.target_projection.is_none());
        assert_eq!(run_git(repo.path(), &["rev-parse", "target"]), base);
    }

    #[test]
    fn clean_rebase_projects_target_movement_without_source_changes() {
        let (repo, base, old) = projection_repo();
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(repo.path().join("target.txt"), "target\n").unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "target"]);
        let target = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["checkout", "--quiet", "-b", "rebased"]);
        run_git(repo.path(), &["cherry-pick", &old]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(repo.path().join("later.txt"), "later target\n").unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "later target"]);

        let process_output = process(&repo);
        let (inventory, patches) =
            prepare_projection(&process_output, &old, &new, Some("refs/heads/target"));
        assert_eq!(inventory.old_tree, inventory.new_tree);
        assert!(inventory.changes.is_empty());
        assert!(patches.is_empty());
        let projection = inventory.target_projection.unwrap();
        assert_eq!(projection.old_base_commit, base);
        assert_eq!(projection.new_base_commit, target);
        assert!(process_output.invocations.get() <= 18);
    }

    fn assert_target_updates_show_only_pull_request_work(merge: bool) {
        let (repo, base, old) = projection_repo();
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(repo.path().join("target.txt"), "target\n").unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "target"]);
        let target = run_git(repo.path(), &["rev-parse", "HEAD"]);
        if merge {
            run_git(repo.path(), &["checkout", "--quiet", "main"]);
            run_git(
                repo.path(),
                &["merge", "--no-ff", "target", "-m", "merge target"],
            );
            fs::write(repo.path().join("pr.txt"), "merge edit\n").unwrap();
            run_git(repo.path(), &["add", "."]);
            run_git(repo.path(), &["commit", "--quiet", "-m", "merge edit"]);
        } else {
            run_git(repo.path(), &["checkout", "--quiet", "-b", "rebased"]);
            run_git(repo.path(), &["cherry-pick", &old]);
            fs::write(repo.path().join("pr.txt"), "rebase edit\n").unwrap();
            run_git(repo.path(), &["add", "."]);
            run_git(repo.path(), &["commit", "--quiet", "-m", "rebase edit"]);
        }
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let process = process(&repo);
        let (inventory, _) = prepare_projection(&process, &old, &new, Some("refs/heads/target"));
        assert!(inventory.changes.iter().all(|change| {
            !change
                .old
                .iter()
                .chain(change.new.iter())
                .any(|side| side.path == "target.txt")
        }));
        assert_eq!(inventory.changes.len(), 1);
        assert_eq!(
            inventory
                .target_projection
                .as_ref()
                .unwrap()
                .new_base_commit,
            target
        );
        assert_eq!(
            inventory
                .target_projection
                .as_ref()
                .unwrap()
                .old_base_commit,
            base
        );
    }

    #[test]
    fn target_rebase_edits_show_only_pull_request_work() {
        assert_target_updates_show_only_pull_request_work(false);
    }

    #[test]
    fn target_merge_edits_show_only_pull_request_work() {
        assert_target_updates_show_only_pull_request_work(true);
    }

    #[test]
    fn clean_auto_merge_message_projects_independent_same_file_edits() {
        let repo = TempDir::new().unwrap();
        run_git(repo.path(), &["init", "--quiet", "--initial-branch=main"]);
        let mut base = String::new();
        for index in 0..30 {
            writeln!(base, "line {index}").unwrap();
        }
        fs::write(repo.path().join("shared.txt"), &base).unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "base"]);
        let base_commit = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["branch", "target", &base_commit]);

        fs::write(
            repo.path().join("shared.txt"),
            base.replacen("line 0", "approved line 0", 1),
        )
        .unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "approved"]);
        let old = run_git(repo.path(), &["rev-parse", "HEAD"]);

        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(
            repo.path().join("shared.txt"),
            base.replacen("line 29", "target line 29", 1),
        )
        .unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "target"]);
        let target = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["checkout", "--quiet", "-b", "rebased"]);
        run_git(repo.path(), &["cherry-pick", &old]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let output = Command::new("git")
            .current_dir(repo.path())
            .args([
                "merge-tree",
                "--write-tree",
                "--messages",
                "-z",
                &format!("--merge-base={base_commit}"),
                &old,
                &target,
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        let parsed = parse_merge_tree(&output.stdout, false).unwrap();
        assert!(
            parsed
                .messages
                .iter()
                .any(|message| message.kind == "Auto-merging")
        );

        let (inventory, _) =
            prepare_projection(&process(&repo), &old, &new, Some("refs/heads/target"));
        let projection = inventory.target_projection.as_ref().unwrap();
        assert_eq!(projection.new_base_commit, target);
        assert_eq!(projection.conflicted_path_count, 0);
        assert!(inventory.changes.is_empty());
    }

    #[test]
    fn mixed_auto_merge_and_content_conflict_projects_supported_paths() {
        let repo = TempDir::new().unwrap();
        run_git(repo.path(), &["init", "--quiet", "--initial-branch=main"]);
        let mut base = String::new();
        for index in 0..30 {
            writeln!(base, "line {index}").unwrap();
        }
        fs::write(repo.path().join("shared.txt"), &base).unwrap();
        fs::write(repo.path().join("conflict.txt"), "base conflict\n").unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "base"]);
        let base_commit = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["branch", "target", &base_commit]);

        fs::write(
            repo.path().join("shared.txt"),
            base.replacen("line 0", "approved line 0", 1),
        )
        .unwrap();
        fs::write(repo.path().join("conflict.txt"), "approved conflict\n").unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "approved"]);
        let old = run_git(repo.path(), &["rev-parse", "HEAD"]);

        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(
            repo.path().join("shared.txt"),
            base.replacen("line 29", "target line 29", 1),
        )
        .unwrap();
        fs::write(repo.path().join("conflict.txt"), "target conflict\n").unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "target"]);
        let target = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let output = Command::new("git")
            .current_dir(repo.path())
            .args([
                "merge-tree",
                "--write-tree",
                "--messages",
                "-z",
                &format!("--merge-base={base_commit}"),
                &old,
                &target,
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let parsed = parse_merge_tree(&output.stdout, true).unwrap();
        assert!(
            parsed
                .messages
                .iter()
                .any(|message| message.kind == "Auto-merging")
        );
        assert!(
            parsed
                .messages
                .iter()
                .any(|message| message.kind == "CONFLICT (contents)")
        );
        run_git(repo.path(), &["checkout", "--quiet", "-b", "resolved"]);
        fs::write(
            repo.path().join("shared.txt"),
            base.replacen("line 0", "approved line 0", 1)
                .replacen("line 29", "target line 29", 1),
        )
        .unwrap();
        fs::write(repo.path().join("conflict.txt"), "resolved conflict\n").unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "resolved"]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);

        let (inventory, _) =
            prepare_projection(&process(&repo), &old, &new, Some("refs/heads/target"));
        let projection = inventory.target_projection.as_ref().unwrap();
        assert_eq!(projection.conflicted_path_count, 1);
        assert_eq!(inventory.changes.len(), 1);
    }

    #[test]
    fn accepted_modify_delete_conflict_keeps_deletion_visible() {
        let (repo, _, old) = projection_repo();
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::remove_file(repo.path().join("worker.rs")).unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "delete worker"]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let counting = process(&repo);
        let (inventory, patches) =
            prepare_projection(&counting, &old, &new, Some("refs/heads/target"));
        let projection = inventory.target_projection.as_ref().unwrap();
        assert_eq!(projection.conflicted_path_count, 1);
        assert_eq!(inventory.changes.len(), 1);
        let change = inventory.changes.first().unwrap();
        assert_eq!(change.kind, "D");
        assert_eq!(change.old.as_ref().unwrap().path, "worker.rs");
        Assessment::new_direct_with_self_requests(
            inventory,
            &patches,
            "snapshot",
            "policy",
            "discussion",
            empty_self_authored_requests("snapshot", "discussion"),
        )
        .unwrap();
    }

    #[test]
    fn kept_modify_delete_conflict_restores_direct_comparison() {
        let (repo, _, old) = projection_repo();
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::remove_file(repo.path().join("worker.rs")).unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "delete worker"]);
        run_git(
            repo.path(),
            &["checkout", "--quiet", "-b", "kept", "target"],
        );
        fs::write(repo.path().join("worker.rs"), "pr\n").unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "keep old file"]);
        let kept = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let kept_process = process(&repo);
        let (inventory, _) =
            prepare_projection(&kept_process, &old, &kept, Some("refs/heads/target"));
        assert!(inventory.target_projection.is_none());
        assert!(inventory.changes.is_empty());
    }

    fn assert_unsafe_conflict_falls_back(binary: bool) {
        let (repo, _, _) = projection_repo();
        if !binary {
            run_git(
                repo.path(),
                &["checkout", "--quiet", "-b", "deleted", "target"],
            );
            fs::remove_file(repo.path().join("worker.rs")).unwrap();
            run_git(repo.path(), &["commit", "--quiet", "-am", "pr delete"]);
            let deleted = run_git(repo.path(), &["rev-parse", "HEAD"]);
            run_git(repo.path(), &["checkout", "--quiet", "target"]);
            fs::write(repo.path().join("worker.rs"), "target modified\n").unwrap();
            run_git(repo.path(), &["commit", "--quiet", "-am", "target modify"]);
            run_git(repo.path(), &["checkout", "--quiet", "-b", "restored"]);
            fs::write(repo.path().join("worker.rs"), "restored with edit\n").unwrap();
            run_git(repo.path(), &["commit", "--quiet", "-am", "restore edit"]);
            let new = run_git(repo.path(), &["rev-parse", "HEAD"]);
            let process = process(&repo);
            let (inventory, _) =
                prepare_projection(&process, &deleted, &new, Some("refs/heads/target"));
            assert!(inventory.target_projection.is_none());
            assert_eq!(inventory.changes.first().unwrap().kind, "A");
            return;
        }
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        if binary {
            fs::write(repo.path().join("worker.rs"), b"target\0binary").unwrap();
        } else {
            fs::remove_file(repo.path().join("worker.rs")).unwrap();
            run_git(repo.path(), &["commit", "--quiet", "-am", "target"]);
            fs::write(repo.path().join("worker.rs"), "restored\nedited\n").unwrap();
        }
        run_git(repo.path(), &["add", "."]);
        if binary {
            run_git(repo.path(), &["commit", "--quiet", "-m", "binary target"]);
        }
        let target = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["checkout", "--quiet", "-b", "current"]);
        if binary {
            fs::write(repo.path().join("worker.rs"), b"resolved\0binary").unwrap();
        } else {
            fs::write(repo.path().join("worker.rs"), "restored\nedited\nnew\n").unwrap();
        }
        run_git(repo.path(), &["add", "."]);
        run_git(
            repo.path(),
            &["commit", "--quiet", "-m", "current resolution"],
        );
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let old_branch = run_git(repo.path(), &["rev-parse", "main"]);
        let old = if old_branch == target {
            run_git(repo.path(), &["rev-list", "--max-parents=0", "HEAD"])
        } else {
            old_branch
        };
        let process = process(&repo);
        let (inventory, _) = prepare_projection(&process, &old, &new, Some("refs/heads/target"));
        assert!(inventory.target_projection.is_none());
    }

    #[test]
    fn unsafe_delete_restore_conflict_falls_back() {
        assert_unsafe_conflict_falls_back(false);
    }

    #[test]
    fn binary_conflict_falls_back() {
        assert_unsafe_conflict_falls_back(true);
    }

    #[test]
    fn regular_text_conflict_is_projected_with_visible_markers() {
        let (repo, _, old) = projection_repo();
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(repo.path().join("worker.rs"), "target\n").unwrap();
        run_git(
            repo.path(),
            &["commit", "--quiet", "-am", "target conflict"],
        );
        run_git(repo.path(), &["checkout", "--quiet", "-b", "resolved"]);
        fs::write(repo.path().join("worker.rs"), "resolved\n").unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "resolution"]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);

        let process = process(&repo);
        let (inventory, patches) =
            prepare_projection(&process, &old, &new, Some("refs/heads/target"));
        assert_eq!(
            inventory
                .target_projection
                .as_ref()
                .unwrap()
                .conflicted_path_count,
            1
        );
        let old_side = inventory.changes.first().unwrap().old.as_ref().unwrap();
        let Content::Text { text } = &old_side.content else {
            panic!("projected conflict must remain text");
        };
        assert!(text.contains("<<<<<<<"));
        Assessment::new_direct_with_self_requests(
            inventory,
            &patches,
            "snapshot",
            "policy",
            "discussion",
            empty_self_authored_requests("snapshot", "discussion"),
        )
        .unwrap();
    }

    #[test]
    fn retained_text_conflict_markers_fall_back_to_direct_comparison() {
        let repo = TempDir::new().unwrap();
        run_git(repo.path(), &["init", "--quiet", "--initial-branch=main"]);
        let mut base = "base\n".to_owned();
        for index in 0..30 {
            writeln!(base, "comment {index}").unwrap();
        }
        fs::write(repo.path().join("worker.rs"), &base).unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "base"]);
        let base_commit = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["branch", "target", &base_commit]);

        fs::write(
            repo.path().join("worker.rs"),
            base.replacen("base", "approved", 1),
        )
        .unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "approved"]);
        let old = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(
            repo.path().join("worker.rs"),
            base.replacen("base", "target", 1),
        )
        .unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "target"]);

        let target = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let output = Command::new("git")
            .current_dir(repo.path())
            .args([
                "merge-tree",
                "--write-tree",
                "--messages",
                "-z",
                &format!("--merge-base={base_commit}"),
                &old,
                &target,
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let tree_end = output.stdout.iter().position(|byte| *byte == 0).unwrap();
        let projected_tree = std::str::from_utf8(output.stdout.get(..tree_end).unwrap()).unwrap();
        let projected_entry = run_git(repo.path(), &["ls-tree", projected_tree, "--", "worker.rs"]);
        let projected_oid = projected_entry.split_whitespace().nth(2).unwrap();
        let marked = run_git(repo.path(), &["cat-file", "blob", projected_oid]);
        assert!(marked.lines().any(|line| line.starts_with("<<<<<<<")));

        run_git(repo.path(), &["checkout", "--quiet", "-b", "retained"]);
        fs::write(
            repo.path().join("worker.rs"),
            marked.replacen("comment 29", "changed comment 29", 1),
        )
        .unwrap();
        run_git(
            repo.path(),
            &["commit", "--quiet", "-am", "retain conflict"],
        );
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);

        let (inventory, _) =
            prepare_projection(&process(&repo), &old, &new, Some("refs/heads/target"));
        assert!(inventory.target_projection.is_none());
        assert_eq!(inventory.old_commit, old);
        assert_eq!(inventory.new_commit, new);
    }

    #[test]
    fn partially_retained_text_conflict_markers_fall_back_to_direct_comparison() {
        let repo = TempDir::new().unwrap();
        run_git(repo.path(), &["init", "--quiet", "--initial-branch=main"]);
        let mut base = "base\n".to_owned();
        for index in 0..30 {
            writeln!(base, "comment {index}").unwrap();
        }
        fs::write(repo.path().join("worker.rs"), &base).unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "base"]);
        let base_commit = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["branch", "target", &base_commit]);

        fs::write(
            repo.path().join("worker.rs"),
            base.replacen("base", "approved", 1),
        )
        .unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "approved"]);
        let old = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(
            repo.path().join("worker.rs"),
            base.replacen("base", "target", 1),
        )
        .unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "target"]);
        let target = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let output = Command::new("git")
            .current_dir(repo.path())
            .args([
                "merge-tree",
                "--write-tree",
                "--messages",
                "-z",
                &format!("--merge-base={base_commit}"),
                &old,
                &target,
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let tree_end = output.stdout.iter().position(|byte| *byte == 0).unwrap();
        let projected_tree = std::str::from_utf8(output.stdout.get(..tree_end).unwrap()).unwrap();
        let projected_entry = run_git(repo.path(), &["ls-tree", projected_tree, "--", "worker.rs"]);
        let projected_oid = projected_entry.split_whitespace().nth(2).unwrap();
        let marked = run_git(repo.path(), &["cat-file", "blob", projected_oid]);
        let (_, partially_retained) = marked.split_once('\n').unwrap();
        assert!(partially_retained.lines().any(|line| line == "======="));
        assert!(
            partially_retained
                .lines()
                .any(|line| line.starts_with(">>>>>>>"))
        );

        run_git(repo.path(), &["checkout", "--quiet", "-b", "retained"]);
        fs::write(
            repo.path().join("worker.rs"),
            partially_retained.replacen("comment 29", "changed comment 29", 1),
        )
        .unwrap();
        run_git(
            repo.path(),
            &["commit", "--quiet", "-am", "retain partial conflict"],
        );
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);

        let (inventory, _) =
            prepare_projection(&process(&repo), &old, &new, Some("refs/heads/target"));
        assert!(inventory.target_projection.is_none());
        assert_eq!(inventory.old_commit, old);
        assert_eq!(inventory.new_commit, new);
    }

    #[test]
    fn retained_long_text_conflict_separator_falls_back_to_direct_comparison() {
        let repo = TempDir::new().unwrap();
        run_git(repo.path(), &["init", "--quiet", "--initial-branch=main"]);
        fs::write(
            repo.path().join(".gitattributes"),
            "* conflict-marker-size=12\n",
        )
        .unwrap();
        let mut base = "base\n".to_owned();
        for index in 0..30 {
            writeln!(base, "comment {index}").unwrap();
        }
        fs::write(repo.path().join("worker.rs"), &base).unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "base"]);
        let base_commit = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["branch", "target", &base_commit]);

        fs::write(
            repo.path().join("worker.rs"),
            base.replacen("base", "approved", 1),
        )
        .unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "approved"]);
        let old = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(
            repo.path().join("worker.rs"),
            base.replacen("base", "target", 1),
        )
        .unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "target"]);
        let target = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let output = Command::new("git")
            .current_dir(repo.path())
            .args([
                "merge-tree",
                "--write-tree",
                "--messages",
                "-z",
                &format!("--merge-base={base_commit}"),
                &old,
                &target,
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let tree_end = output.stdout.iter().position(|byte| *byte == 0).unwrap();
        let projected_tree = std::str::from_utf8(output.stdout.get(..tree_end).unwrap()).unwrap();
        let projected_entry = run_git(repo.path(), &["ls-tree", projected_tree, "--", "worker.rs"]);
        let projected_oid = projected_entry.split_whitespace().nth(2).unwrap();
        let marked = run_git(repo.path(), &["cat-file", "blob", projected_oid]);
        let retained = marked
            .split('\n')
            .filter(|line| !line.starts_with("<<<<<<<<<<<<") && !line.starts_with(">>>>>>>>>>>>"))
            .collect::<Vec<_>>()
            .join("\n")
            .replacen("comment 29", "changed comment 29", 1);
        assert!(retained.lines().any(|line| line == "============"));

        run_git(repo.path(), &["checkout", "--quiet", "-b", "retained"]);
        fs::write(repo.path().join("worker.rs"), retained).unwrap();
        run_git(
            repo.path(),
            &["commit", "--quiet", "-am", "retain separator"],
        );
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);

        let (inventory, _) =
            prepare_projection(&process(&repo), &old, &new, Some("refs/heads/target"));
        assert!(inventory.target_projection.is_none());
        assert_eq!(inventory.old_commit, old);
        assert_eq!(inventory.new_commit, new);
    }

    #[test]
    fn mixed_content_and_directory_split_conflict_falls_back() {
        let repo = TempDir::new().unwrap();
        run_git(repo.path(), &["init", "--quiet", "--initial-branch=main"]);
        fs::create_dir_all(repo.path().join("dir")).unwrap();
        fs::write(repo.path().join("dir/a.txt"), "a\n").unwrap();
        fs::write(repo.path().join("dir/b.txt"), "b\n").unwrap();
        fs::write(repo.path().join("text.txt"), "base\n").unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "base"]);
        run_git(repo.path(), &["branch", "target"]);

        fs::create_dir_all(repo.path().join("left")).unwrap();
        fs::create_dir_all(repo.path().join("right")).unwrap();
        run_git(repo.path(), &["mv", "dir/a.txt", "left/a.txt"]);
        run_git(repo.path(), &["mv", "dir/b.txt", "right/b.txt"]);
        fs::write(repo.path().join("text.txt"), "approved\n").unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "approved"]);
        let old = run_git(repo.path(), &["rev-parse", "HEAD"]);

        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(repo.path().join("dir/c.txt"), "c\n").unwrap();
        fs::write(repo.path().join("text.txt"), "target\n").unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "target"]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);

        let (inventory, _) =
            prepare_projection(&process(&repo), &old, &new, Some("refs/heads/target"));
        assert!(inventory.target_projection.is_none());
    }

    #[test]
    fn oversized_text_conflict_falls_back_before_blob_read() {
        let repo = TempDir::new().unwrap();
        run_git(repo.path(), &["init", "--quiet", "--initial-branch=main"]);
        let base = "base\n".to_owned() + &"x".repeat(usize::try_from(MAX_BLOB_BYTES).unwrap());
        fs::write(repo.path().join("worker.rs"), &base).unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "base"]);
        run_git(repo.path(), &["branch", "target"]);
        fs::write(
            repo.path().join("worker.rs"),
            base.replacen("base", "approved", 1),
        )
        .unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "approved"]);
        let old = run_git(repo.path(), &["rev-parse", "HEAD"]);
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        fs::write(
            repo.path().join("worker.rs"),
            base.replacen("base", "target", 1),
        )
        .unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "target"]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);

        let (inventory, _) =
            prepare_projection(&process(&repo), &old, &new, Some("refs/heads/target"));
        assert!(inventory.target_projection.is_none());
        assert!(inventory.changes.iter().all(|change| {
            change
                .old
                .iter()
                .chain(change.new.iter())
                .all(|side| matches!(side.content, Content::TooLarge { .. }))
        }));
    }

    fn assert_invalid_target_uses_direct_comparison(target_ref: Option<&str>) {
        let (repo, _, old) = projection_repo();
        fs::write(repo.path().join("shared.txt"), "new source\n").unwrap();
        run_git(repo.path(), &["commit", "--quiet", "-am", "new source"]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let process = process(&repo);
        assert!(
            prepare_projection(&process, &old, &new, target_ref)
                .0
                .target_projection
                .is_none()
        );
    }

    #[test]
    fn observed_source_branch_uses_direct_comparison() {
        assert_invalid_target_uses_direct_comparison(Some("main"));
    }

    #[test]
    fn missing_target_observation_uses_direct_comparison() {
        assert_invalid_target_uses_direct_comparison(Some("refs/heads/missing"));
    }

    #[test]
    fn malformed_target_observation_uses_direct_comparison() {
        assert_invalid_target_uses_direct_comparison(Some("refs/heads/bad:ref"));
    }

    #[test]
    fn absent_target_observation_uses_direct_comparison() {
        assert_invalid_target_uses_direct_comparison(None);
    }

    #[test]
    fn diverged_target_uses_direct_comparison() {
        let repo = TempDir::new().unwrap();
        let [_base, _left, old, right] = fast_import_repository(
            repo.path(),
            &[
                (
                    "refs/heads/main",
                    None,
                    "base",
                    &[("base.txt", b"base\n".as_slice())],
                    &[],
                ),
                (
                    "refs/heads/target",
                    Some(":1"),
                    "left target",
                    &[("left.txt", b"left\n".as_slice())],
                    &[],
                ),
                (
                    "refs/heads/old-pr",
                    Some(":2"),
                    "old pr",
                    &[("old-pr.txt", b"old pr\n".as_slice())],
                    &[],
                ),
                (
                    "refs/heads/right",
                    Some(":1"),
                    "right target",
                    &[("right.txt", b"right\n".as_slice())],
                    &[],
                ),
            ],
        );
        run_git(repo.path(), &["checkout", "--quiet", "target"]);
        run_git(
            repo.path(),
            &["merge", "--no-ff", "right", "-m", "merge target"],
        );
        run_git(
            repo.path(),
            &["checkout", "--quiet", "-b", "new-pr", &right],
        );
        fs::write(repo.path().join("new-pr.txt"), "new pr\n").unwrap();
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "--quiet", "-m", "new pr"]);
        let new = run_git(repo.path(), &["rev-parse", "HEAD"]);
        let process = process(&repo);
        assert!(
            prepare_projection(&process, &old, &new, Some("refs/heads/target"))
                .0
                .target_projection
                .is_none()
        );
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
        let (inventory, patches, _) =
            prepare(&process, &process.url, &old, &new, None, None, &[]).unwrap();
        assert_eq!(inventory.changes.len(), 100);
        assert_eq!(patches.len(), 100);
        // Constant Git process count includes complete endpoint ancestry and the
        // commit history identity, parent, and path reads, regardless of 100 changed files.
        assert!(
            process.invocations.get() <= 11,
            "expected <= 11 git invocations for 100 files, got {}",
            process.invocations.get()
        );
        // Validates every generated patch byte-for-byte against captured source blobs.
        let assessment = Assessment::new_direct_with_self_requests(
            inventory,
            &patches,
            "snapshot",
            "policy",
            "discussion",
            empty_self_authored_requests("snapshot", "discussion"),
        )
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
