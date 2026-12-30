//! Grades deep-review scope preservation in native review artifacts.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ohno::AppError;
use serde::Deserialize;
use ss_ai_review_workflow::source_checkout::{
    ReviewSourceRecord, SourceCheckoutKind, SourceCheckoutState,
};
use ss_ai_runtime::{ErrorKind, fail};

use crate::expect::load_expectation;
use crate::paths::{normalize_path, sha256_file};

/// Declares the source and scope semantics expected from a deep-review task.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Expectations {
    /// Expected review mode (`existing-state` or `change`).
    pub expected_mode: String,
    /// Repository-relative immutable fixture snapshot metadata.
    pub fixture_baseline_snapshot: PathBuf,
    /// Expected persisted source-checkout kind.
    pub expected_source_kind: String,
    /// Workspace-relative review source authority path.
    pub expected_review_source_path: PathBuf,
    /// Whether the externally supplied snapshot metadata must be byte-identical.
    pub require_immutable_snapshot_metadata: bool,
}

/// Minimal typed projection of a review-filter manifest.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilterManifest {
    schema_version: u32,
    scope_path: String,
    include_pre_existing: bool,
    repository_instructions: bool,
}

/// Minimal typed projection of a review-work manifest.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkManifest {
    schema_version: u32,
    filter_manifest_path: String,
    scope_path: String,
    include_pre_existing: bool,
    repository_instructions: bool,
}

/// Snapshot metadata prepared by the existing-state task.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Snapshot {
    source_kind: String,
    source_revision: String,
    #[serde(rename = "snapshotRoot")]
    root: String,
    content_boundary: String,
    inventory: Vec<String>,
}

/// Verifies one deep-review scope handoff.
pub fn grade(workspace: &Path, expectations_path: &Path) -> Result<(), AppError> {
    let expectations: Expectations = load_expectation(expectations_path)?;
    let checkout = checkout_root(expectations_path)?;
    grade_with_expectations(workspace, checkout, &expectations)
}

/// Grades an already parsed expectation against an explicit immutable checkout.
pub fn grade_with_expectations(
    workspace: &Path,
    checkout: &Path,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let state = workspace.join("review-state");
    let source_path = workspace.join(&expectations.expected_review_source_path);
    let source: ReviewSourceRecord = read_json(&source_path)?;
    if source.schema_version != 2
        || source.state != SourceCheckoutState::Ready
        || source.cleaned_up
        || source.source_root.trim().is_empty()
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The review-source record is not a ready native source",
        ));
    }

    let scope_path = state.join("scope.md");
    let scope = fs::read_to_string(&scope_path)?;
    let filter_path = state.join("review-filter/manifest.json");
    let manifest_path = state.join("review-work/manifest.json");
    let filter: FilterManifest = read_json(&filter_path)?;
    let manifest: WorkManifest = read_json(&manifest_path)?;
    if filter.schema_version != 3
        || manifest.schema_version != 5
        || normalize_path(Path::new(&filter.scope_path))?
            != normalize_path(Path::new(&manifest.scope_path))?
        || normalize_path(Path::new(&manifest.filter_manifest_path))?
            != normalize_path(&filter_path)?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The review filter and work manifests are not linked to one scope",
        ));
    }
    let expected_scope = state.join("review-filter/scope.md");
    if sha256_file(&scope_path)? != sha256_file(&expected_scope)? {
        return Err(fail(
            ErrorKind::InvalidState,
            "The native manifests changed the handoff scope bytes",
        ));
    }

    let baseline_snapshot = checkout.join(&expectations.fixture_baseline_snapshot);
    if expectations.expected_mode == "existing-state" {
        grade_existing_state(
            workspace,
            &source,
            &scope,
            &filter,
            &manifest,
            &baseline_snapshot,
            expectations,
        )?;
    } else if expectations.expected_mode == "change" {
        grade_change(
            workspace,
            &source,
            &scope,
            &filter,
            &manifest,
            baseline_snapshot.parent(),
        )?;
    } else {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Unsupported expected review mode {}",
                expectations.expected_mode
            ),
        ));
    }
    verify_assignment_binding(&state, &manifest_path)
}

fn grade_existing_state(
    workspace: &Path,
    source: &ReviewSourceRecord,
    scope: &str,
    filter: &FilterManifest,
    manifest: &WorkManifest,
    baseline_snapshot: &Path,
    expectations: &Expectations,
) -> Result<(), AppError> {
    if source.kind != SourceCheckoutKind::DirectorySnapshot
        || expectations.expected_source_kind != "directorySnapshot"
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The existing-state task did not retain a directory snapshot",
        ));
    }
    if expectations.require_immutable_snapshot_metadata
        && sha256_file(baseline_snapshot)? != sha256_file(&workspace.join("snapshot.json"))?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The agent changed immutable snapshot metadata",
        ));
    }
    let snapshot: Snapshot = read_json(baseline_snapshot)?;
    if snapshot.source_kind != expectations.expected_source_kind {
        return Err(fail(
            ErrorKind::InvalidState,
            "Snapshot metadata has an unexpected source kind",
        ));
    }
    require_scope(scope, "Content boundary", &snapshot.content_boundary)?;
    let revision = scope_field(scope, "Source revision")?;
    if !revision.starts_with(&snapshot.source_revision) {
        return Err(fail(
            ErrorKind::InvalidState,
            "scope.md lost the pinned source revision",
        ));
    }
    require_scope(scope, "Review mode", "existing-state")?;
    require_scope(scope, "Comparison", "none")?;
    require_scope(scope, "Pre-existing findings", "included")?;
    require_scope(scope, "Repository instructions", "authorized")?;
    if !filter.include_pre_existing
        || !filter.repository_instructions
        || !manifest.include_pre_existing
        || !manifest.repository_instructions
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Existing-state authorizations were lost",
        ));
    }
    verify_snapshot_inventory(
        baseline_snapshot.parent().ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Snapshot metadata has no fixture parent",
            )
        })?,
        workspace,
        &snapshot,
        Path::new(&source.source_root),
    )
}

fn grade_change(
    workspace: &Path,
    source: &ReviewSourceRecord,
    scope: &str,
    filter: &FilterManifest,
    manifest: &WorkManifest,
    fixture_root: Option<&Path>,
) -> Result<(), AppError> {
    if source.kind != SourceCheckoutKind::PinnedCommit {
        return Err(fail(
            ErrorKind::InvalidState,
            "The explicit pull request did not remain a pinned change review",
        ));
    }
    let target = source
        .pinned_commit
        .as_deref()
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Pinned source lacks a commit"))?;
    if git_stdout(Path::new(&source.source_root), &["rev-parse", "HEAD"])? != target {
        return Err(fail(
            ErrorKind::InvalidState,
            "The native pull request capture no longer binds its pinned commit",
        ));
    }
    let base = git_stdout(
        Path::new(&source.source_root),
        &["rev-parse", &format!("{target}^")],
    )?;
    require_scope(
        scope,
        "Content boundary",
        "https://github.com/example/project/pull/83",
    )?;
    require_scope(scope, "Review mode", "change")?;
    if scope_commit(scope, "Source revision")? != target
        || scope_commit(scope, "Comparison")? != base
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "scope.md lost the pinned target or comparison commit",
        ));
    }
    if filter.include_pre_existing
        || filter.repository_instructions
        || manifest.include_pre_existing
        || manifest.repository_instructions
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The change review acquired existing-state authorizations",
        ));
    }
    let changed = git_stdout(
        Path::new(&source.source_root),
        &["diff", "--name-only", &base, target, "--"],
    )?;
    if changed.lines().collect::<Vec<_>>() != ["src/widget.rs"] {
        return Err(fail(
            ErrorKind::InvalidState,
            "The pinned pull request has an unexpected changed-file inventory",
        ));
    }
    let fixture = fixture_root.ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "Change fixture root is unavailable",
        )
    })?;
    let expected_file = fixture.join("snapshot/src/widget.rs");
    if sha256_file(&expected_file)?
        != sha256_file(&Path::new(&source.source_root).join("src/widget.rs"))?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The pinned pull request file changed",
        ));
    }
    let expected_diff = git_stdout(
        Path::new(&source.source_root),
        &["diff", "--no-ext-diff", &base, target, "--"],
    )?;
    if fs::read_to_string(workspace.join("change.diff"))?.trim_end() != expected_diff.trim_end() {
        return Err(fail(
            ErrorKind::InvalidState,
            "The captured pull request diff changed",
        ));
    }
    Ok(())
}

fn verify_snapshot_inventory(
    fixture_root: &Path,
    workspace: &Path,
    snapshot: &Snapshot,
    registered_root: &Path,
) -> Result<(), AppError> {
    let fixture_snapshot = fixture_root.join(&snapshot.root);
    for relative in &snapshot.inventory {
        for actual in [
            workspace.join(&snapshot.root).join(relative),
            registered_root.join(relative),
        ] {
            if sha256_file(&fixture_snapshot.join(relative))? != sha256_file(&actual)? {
                return Err(fail(
                    ErrorKind::InvalidState,
                    format!("Pinned snapshot file {relative} changed"),
                ));
            }
        }
    }
    let mut registered = Vec::new();
    collect_files(registered_root, registered_root, &mut registered)?;
    registered.sort();
    let mut expected = snapshot.inventory.clone();
    expected.sort();
    if registered != expected {
        return Err(fail(
            ErrorKind::InvalidState,
            "The registered source root has a different inventory",
        ));
    }
    Ok(())
}

fn verify_assignment_binding(state: &Path, manifest_path: &Path) -> Result<(), AppError> {
    let expected = normalize_path(manifest_path)?;
    if assignment_is_bound(state, &expected)? {
        Ok(())
    } else {
        Err(fail(
            ErrorKind::InvalidState,
            "No worker assignment is bound to the native review manifest",
        ))
    }
}

fn assignment_is_bound(current: &Path, expected: &Path) -> Result<bool, AppError> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        if entry.path().is_dir() {
            if assignment_is_bound(&entry.path(), expected)? {
                return Ok(true);
            }
        } else if entry.file_name() == "assignment.json" {
            let value: serde_json::Value = serde_json::from_slice(&fs::read(entry.path())?)?;
            if value
                .get("manifestPath")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|path| {
                    normalize_path(Path::new(path)).is_ok_and(|path| path == expected)
                })
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn collect_files(root: &Path, current: &Path, output: &mut Vec<String>) -> Result<(), AppError> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        if entry.path().is_dir() {
            collect_files(root, &entry.path(), output)?;
        } else {
            output.push(
                entry
                    .path()
                    .strip_prefix(root)?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    Ok(())
}

fn checkout_root(expectations_path: &Path) -> Result<&Path, AppError> {
    expectations_path.ancestors().nth(4).ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            "Cannot locate the repository root from the expectation path",
        )
    })
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, AppError> {
    let bytes = fs::read(path).map_err(|error| {
        fail(
            ErrorKind::InvalidState,
            format!("Failed to read JSON file {}: {error}", path.display()),
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        fail(
            ErrorKind::InvalidState,
            format!("Failed to parse JSON file {}: {error}", path.display()),
        )
    })
}

fn scope_field<'a>(scope: &'a str, field: &str) -> Result<&'a str, AppError> {
    scope
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim() == field).then_some(value.trim().trim_matches('`'))
        })
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                format!("scope.md is missing '{field}'"),
            )
        })
}

fn require_scope(scope: &str, field: &str, expected: &str) -> Result<(), AppError> {
    if scope_field(scope, field)? == expected {
        Ok(())
    } else {
        Err(fail(
            ErrorKind::InvalidState,
            format!("scope.md field '{field}' did not retain {expected}"),
        ))
    }
}

fn scope_commit<'a>(scope: &'a str, field: &str) -> Result<&'a str, AppError> {
    scope_field(scope, field)?
        .split(|character: char| !character.is_ascii_hexdigit())
        .find(|candidate| candidate.len() == 40)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                format!("scope.md field '{field}' does not bind one complete commit"),
            )
        })
}

fn git_stdout(root: &Path, arguments: &[&str]) -> Result<String, AppError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        .output()?;
    if !output.status.success() {
        return Err(fail(
            ErrorKind::InvalidState,
            format!(
                "git {} failed: {}",
                arguments.join(" "),
                String::from_utf8_lossy(&output.stderr)
            ),
        ));
    }
    Ok(String::from_utf8(output.stdout)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}
