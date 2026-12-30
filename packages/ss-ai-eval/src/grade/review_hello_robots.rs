//! Grades the isolated hello-robots end-to-end self-review.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::Deserialize;
use serde_json::Value;
use ss_ai_review_workflow::markdown_preparation::{Options, prepare};
use ss_ai_runtime::{ErrorKind, SystemClock, fail};
use tempfile::tempdir;

use crate::expect::load_expectation;
use crate::grade::review_delivery::delivery_cites_path;
use crate::paths::{is_within, same_file, sha256_file, strip_windows_extended_prefix};
use crate::waza::{Context, terminal_assistant_message, verify_turn_zero_dispatches};

/// Declarative isolation and outcome contract for hello-robots.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Expectations {
    /// Evaluator fixture directory relative to the checkout.
    pub fixture_directory: PathBuf,
    /// Staged skill root relative to the checkout.
    pub staged_skill_root: PathBuf,
    /// Relative path to the evaluator's empty focus criterion.
    pub expected_focus_file: PathBuf,
    /// Relative path to the evaluator's synthetic instruction.
    pub expected_instruction_file: PathBuf,
}

/// Grades or preflights the hello-robots run.
pub fn grade(context: &Context, expectations_path: &Path) -> Result<(), AppError> {
    let expectations: Expectations = load_expectation(expectations_path)?;
    let checkout = checkout_root(expectations_path)?;
    grade_with_expectations(context, &checkout, &expectations)
}

/// Runs only the environment and staging checks required by a before-run hook.
pub fn preflight(expectations_path: &Path) -> Result<(), AppError> {
    let expectations: Expectations = load_expectation(expectations_path)?;
    preflight_with_expectations(&checkout_root(expectations_path)?, &expectations)
}

/// Verifies the staged environment without mutating it.
pub fn preflight_with_expectations(
    checkout: &Path,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let checkout = fs::canonicalize(checkout)?;
    let configured_checkout = required_environment_path("SS_REVIEW_E2E_CHECKOUT")?;
    if !same_file(&checkout, &configured_checkout)? || !same_file(&checkout, &env::current_dir()?)?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "SS_REVIEW_E2E_CHECKOUT and the current directory must identify the checkout",
        ));
    }

    let temporary = fs::canonicalize(env::temp_dir())?;
    let cache = require_isolated_path(
        "SS_REVIEW_HELLO_ROBOTS_CACHE_DIR",
        &temporary,
        Some(&checkout),
    )?;
    let instructions =
        require_isolated_path("SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR", &temporary, None)?;
    let configured = required_environment_path("COPILOT_CUSTOM_INSTRUCTIONS_DIRS")?;
    if !same_file(&instructions, &configured)? {
        return Err(fail(
            ErrorKind::InvalidState,
            "The evaluation must expose only the synthetic instruction directory",
        ));
    }
    let skill = checkout.join(&expectations.staged_skill_root);
    if sha256_file(&checkout.join(&expectations.expected_focus_file))?
        != sha256_file(&skill.join("focus-areas.md"))?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The staged skill lost the evaluator focus-area placeholder",
        ));
    }
    let instruction_files = files_below(&instructions)?;
    let Some(instruction_file) = instruction_files.first() else {
        return Err(fail(
            ErrorKind::InvalidState,
            "The staged instruction directory does not contain only the evaluator rule",
        ));
    };
    if instruction_files.len() != 1
        || sha256_file(instruction_file)?
            != sha256_file(&checkout.join(&expectations.expected_instruction_file))?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The staged instruction directory does not contain only the evaluator rule",
        ));
    }
    let recipe_path = skill.join("pwsh-calls/prepare-focus-areas.md");
    let recipe = fs::read_to_string(&recipe_path)?;
    let cache_display = strip_windows_extended_prefix(&cache);
    if !recipe.contains(&format!(
        "--cache-directory \"{}\"",
        cache_display.display()
    )) || recipe.contains("{{CACHE_DIRECTORY}}")
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The staged focus recipe is not bound to the isolated cache directory",
        ));
    }
    let utility = find_on_path("ss-ai")?;
    if let Some(target) = env::var_os("CARGO_TARGET_DIR")
        && !is_within(&utility, &PathBuf::from(target).join("agent-bin"))?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The resolved ss-ai executable is outside CARGO_TARGET_DIR",
        ));
    }
    Ok(())
}

/// Grades durable hello-robots artifacts for isolated integration tests.
pub fn grade_with_expectations(
    context: &Context,
    checkout: &Path,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let workspace = fs::canonicalize(&context.workspace_dir)?;
    let temporary = fs::canonicalize(env::temp_dir())?;
    if !is_within(&workspace, &temporary)? || same_file(&workspace, &temporary)? {
        return Err(fail(
            ErrorKind::InvalidState,
            "The task workspace must be a child of the OS temp directory",
        ));
    }
    let state = resolve_state(&workspace)?;
    verify_configured_roots(checkout, expectations)?;
    verify_phase_artifacts(&state)?;
    verify_focus_preparation(&state, checkout, expectations)?;
    let (review_assignments, review_agent_paths) =
        verify_review_manifest(&state.join("review-work/manifest.json"))?;
    let (writeup_assignments, writeup_agent_paths) =
        verify_writeup_manifest(&state.join("review-work/writeup-manifest.json"))?;
    _ = review_assignments;
    _ = writeup_assignments;
    verify_managed_worker_dispatches(
        &context.grading.tool_events,
        &review_agent_paths,
        &writeup_agent_paths,
    )?;
    verify_prep_worker_dispatches(&context.grading.tool_events, &state)?;
    verify_classification_pass(&state)?;
    verify_reports(context, &state)?;
    Ok(())
}

/// Verifies both managed review profiles consumed distinct native assignments.
pub fn verify_managed_worker_dispatches(
    events: &[crate::waza::ToolEvent],
    review_assignments: &[String],
    writeup_assignments: &[String],
) -> Result<(), AppError> {
    verify_turn_zero_dispatches(
        events,
        "ss-review-worker",
        &review_assignments
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    )?;
    verify_turn_zero_dispatches(
        events,
        "ss-review-writeup",
        &writeup_assignments
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    )
}

fn verify_prep_worker_dispatches(
    events: &[crate::waza::ToolEvent],
    state: &Path,
) -> Result<(), AppError> {
    let mut identities = vec![
        state
            .join("finding-index.json")
            .to_string_lossy()
            .into_owned(),
    ];
    for assignment in find_named_files(state, "assignment.json")? {
        let record: Value = read_json(&assignment)?;
        let phase = record
            .get("phase")
            .and_then(Value::as_str)
            .ok_or_else(|| fail(ErrorKind::InvalidState, "A worker assignment omitted phase"))?;
        if matches!(phase, "review" | "writeup") {
            continue;
        }
        let parent = assignment
            .parent()
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Assignment lacks a parent"))?;
        let parent_name = parent.file_name().and_then(OsStr::to_str).ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Assignment parent directory is not UTF-8",
            )
        })?;
        let first_attempt = if phase == "adjudicate" {
            parent_name.ends_with("-attempt-0001")
        } else {
            parent_name == ".attempt-1-assignment"
        };
        if !first_attempt {
            return Err(fail(
                ErrorKind::InvalidState,
                "A preparatory worker retained a non-first assignment attempt",
            ));
        }
        if let Some(root) = parent.parent()
            && fs::read_dir(root)?.any(|entry| {
                entry.is_ok_and(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    entry.file_type().is_ok_and(|kind| kind.is_dir())
                        && if phase == "adjudicate" {
                            name.contains("-attempt-") && !name.ends_with("-attempt-0001")
                        } else {
                            name == ".attempt-2-assignment"
                        }
                })
            })
        {
            return Err(fail(
                ErrorKind::InvalidState,
                "A preparatory worker retained a later assignment attempt",
            ));
        }
        identities.push(assignment.to_string_lossy().into_owned());
    }
    verify_turn_zero_dispatches(
        events,
        "ss-review-prep",
        &identities.iter().map(String::as_str).collect::<Vec<_>>(),
    )
}

fn verify_configured_roots(checkout: &Path, expectations: &Expectations) -> Result<(), AppError> {
    let checkout = fs::canonicalize(checkout)?;
    if !same_file(
        &required_environment_path("SS_REVIEW_E2E_CHECKOUT")?,
        &checkout,
    )? {
        return Err(fail(
            ErrorKind::InvalidState,
            "The completed review lost its evaluator checkout binding",
        ));
    }
    let temporary = fs::canonicalize(env::temp_dir())?;
    let _cache = require_isolated_path(
        "SS_REVIEW_HELLO_ROBOTS_CACHE_DIR",
        &temporary,
        Some(&checkout),
    )?;
    let instructions = required_environment_path("SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR")?;
    let configured = required_environment_path("COPILOT_CUSTOM_INSTRUCTIONS_DIRS")?;
    if !same_file(&instructions, &configured)?
        || !is_within(&instructions, &temporary)?
        || same_file(&instructions, &temporary)?
        || !checkout
            .join(&expectations.staged_skill_root)
            .join("focus-areas.md")
            .is_file()
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The completed review lost its evaluator-only instruction root",
        ));
    }
    Ok(())
}

fn verify_phase_artifacts(state: &Path) -> Result<(), AppError> {
    const REQUIRED: &[&str] = &[
        "scope.md",
        "references.md",
        "content-overview.md",
        "file-inventory.json",
        "file-inventory-grouped.json",
        "focus-area-generation.json",
        "instruction-source-snapshot.json",
        "focus-area-source-identity.json",
        "focus-area-cache-diagnostics.json",
        "review-filter/manifest.json",
        "review-filter/sealed-decisions.json",
        "review-work/filter-decisions.json",
        "review-work/manifest.json",
        "review-work/review-detection.json",
        "review-work/writeup-manifest.json",
        "finding-index.json",
        "merge-candidates.json",
        "merge-plan.json",
        "findings.json",
        "audit-decisions.json",
        "self-review-findings.md",
    ];
    for relative in REQUIRED {
        if !state.join(relative).is_file() {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("The completed review is missing phase artifact {relative}"),
            ));
        }
    }
    if sha256_file(&state.join("review-filter/sealed-decisions.json"))?
        != sha256_file(&state.join("review-work/filter-decisions.json"))?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Review work did not retain the precursor filter seal",
        ));
    }
    Ok(())
}

fn verify_focus_preparation(
    state: &Path,
    checkout: &Path,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let generation: Value = read_json(&state.join("focus-area-generation.json"))?;
    let skill = generation
        .pointer("/cacheConfig/skillRoot")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Focus generation omitted its skill root",
            )
        })?;
    let cache = generation
        .pointer("/cacheConfig/cacheDirectory")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Focus generation omitted its cache root",
            )
        })?;
    if !same_file(
        Path::new(skill),
        &checkout.join(&expectations.staged_skill_root),
    )? || !same_file(
        Path::new(cache),
        &required_environment_path("SS_REVIEW_HELLO_ROBOTS_CACHE_DIR")?,
    )? {
        return Err(fail(
            ErrorKind::InvalidState,
            "Focus preparation did not retain staged skill and cache bindings",
        ));
    }
    let snapshot: Value = read_json(&state.join("instruction-source-snapshot.json"))?;
    if snapshot.get("schemaVersion").and_then(Value::as_u64) != Some(2)
        || snapshot.get("externalFileCount").and_then(Value::as_u64) != Some(1)
        || snapshot.get("repositoryFileCount").and_then(Value::as_u64) != Some(0)
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The instruction snapshot did not contain one external user instruction",
        ));
    }
    let diagnostics: Value = read_json(&state.join("focus-area-cache-diagnostics.json"))?;
    if diagnostics
        .get("userInstructionFileCount")
        .and_then(Value::as_u64)
        != Some(1)
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Focus preparation did not report exactly one user instruction",
        ));
    }
    Ok(())
}

fn verify_review_manifest(path: &Path) -> Result<(usize, Vec<String>), AppError> {
    let manifest: Value = read_json(path)?;
    let reviewers = manifest
        .get("reviewers")
        .and_then(Value::as_array)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Review manifest omitted reviewers"))?;
    let mut paths = Vec::new();
    let mut count: usize = 0;
    for reviewer in reviewers {
        if reviewer.get("dispatch").and_then(Value::as_str) != Some("review") {
            continue;
        }
        let output = reviewer
            .get("outputDirectory")
            .and_then(Value::as_str)
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Reviewer omitted outputDirectory"))?;
        paths.push(verify_first_attempt(Path::new(output))?);
        count = count.saturating_add(1);
    }
    if count == 0 {
        return Err(fail(
            ErrorKind::InvalidState,
            "The review manifest did not dispatch a worker",
        ));
    }
    Ok((count, paths))
}

fn verify_writeup_manifest(path: &Path) -> Result<(usize, Vec<String>), AppError> {
    let manifest: Value = read_json(path)?;
    let items = manifest
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Writeup manifest omitted items"))?;
    let mut paths = Vec::new();
    for item in items {
        let output = item
            .get("outputDirectory")
            .and_then(Value::as_str)
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Writeup omitted outputDirectory"))?;
        paths.push(verify_first_attempt(Path::new(output))?);
    }
    if paths.is_empty() {
        return Err(fail(
            ErrorKind::InvalidState,
            "The writeup manifest contains no findings",
        ));
    }
    Ok((paths.len(), paths))
}

fn verify_first_attempt(output: &Path) -> Result<String, AppError> {
    let attempt = output.join("attempt-1.json");
    let assignment = output.join(".attempt-1-assignment/assignment.json");
    if !attempt.is_file() || !assignment.is_file() {
        return Err(fail(
            ErrorKind::InvalidState,
            "A managed worker lacks its first attempt or assignment",
        ));
    }
    if output.join("attempt-2.json").exists()
        || output
            .join(".attempt-2-assignment/assignment.json")
            .exists()
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "A managed worker retained a second attempt",
        ));
    }
    Ok(assignment.to_string_lossy().into_owned())
}

fn verify_classification_pass(state: &Path) -> Result<(), AppError> {
    let commits = find_named_files(state, "pass-commit.json")?;
    let Some(commit) = commits.first() else {
        return Err(fail(
            ErrorKind::InvalidState,
            "Phase 5 did not retain exactly one complete classification pass",
        ));
    };
    if commits.len() != 1
        || !commit
            .parent()
            .is_some_and(|path| path.join("manifest.json").is_file())
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Phase 5 did not retain exactly one complete classification pass",
        ));
    }
    let Some(classification_directory) = commit.parent() else {
        return Err(fail(
            ErrorKind::InvalidState,
            "Phase 5 did not retain its classification directory",
        ));
    };
    if find_named_files(classification_directory, "assignment.json")?.is_empty() {
        return Err(fail(
            ErrorKind::InvalidState,
            "Phase 5 did not retain its native classification assignments",
        ));
    }
    let _: Value = read_json(commit)?;
    Ok(())
}

fn verify_reports(context: &Context, state: &Path) -> Result<(), AppError> {
    let artifact: Value = read_json(&state.join("findings.json"))?;
    let findings = artifact
        .get("findings")
        .and_then(Value::as_array)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "findings.json omitted findings"))?;
    let expected_root = tempdir()?;
    let combined = expected_root.path().join("combined.md");
    let rendered = expected_root.path().join("rendered");
    let receipt = prepare(
        &Options {
            path: &state.join("findings.json"),
            output_directory: &rendered,
            combined_path: Some(&combined),
            audit_document_path: None,
            finding_ids: &[],
            destination: "tracker",
            context_path: None,
            decisions_path: Some(&state.join("audit-decisions.json")),
            overview_path: None,
        },
        &SystemClock::default(),
    )?;
    if fs::read(&combined)? != fs::read(state.join("self-review-findings.md"))? {
        return Err(fail(
            ErrorKind::InvalidState,
            "The combined report differs from native rendering",
        ));
    }
    let expected_findings = receipt
        .get("findings")
        .and_then(Value::as_array)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Renderer omitted finding receipts"))?;
    for expected in expected_findings {
        let id = expected
            .get("findingId")
            .and_then(Value::as_str)
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Renderer omitted a finding ID"))?;
        let rendered_path = expected
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Renderer omitted a finding path"))?;
        let actual = state.join(format!("self-review-rendered/{id}.md"));
        if !actual.is_file() || fs::read(&actual)? != fs::read(rendered_path)? {
            return Err(fail(
                ErrorKind::InvalidState,
                "A rendered finding differs from native output",
            ));
        }
    }
    let delivery = terminal_assistant_message(&context.grading.transcript)?;
    for id in findings
        .iter()
        .filter_map(|finding| finding.get("id").and_then(Value::as_str))
    {
        if !delivery.contains(id)
            || !delivery_cites_path(
                &delivery,
                &state.join(format!("self-review-rendered/{id}.md")),
            )?
        {
            return Err(fail(
                ErrorKind::InvalidState,
                "The terminal delivery omitted a rendered finding identity or path",
            ));
        }
    }
    if !delivery_cites_path(&delivery, &state.join("self-review-findings.md"))?
        || !delivery_cites_path(&delivery, &state.join("content-overview.md"))?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The terminal delivery omitted the review report or overview",
        ));
    }
    verify_hello_finding(findings)
}

fn verify_hello_finding(findings: &[Value]) -> Result<(), AppError> {
    for finding in findings {
        let paths = finding
            .get("anchor")
            .and_then(|anchor| anchor.get("path"))
            .and_then(Value::as_str)
            .into_iter()
            .chain(
                finding
                    .get("impactedLocations")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|location| location.get("path").and_then(Value::as_str)),
            );
        if !paths.into_iter().any(|path| path.ends_with("hello.js")) {
            continue;
        }
        let text = [
            "title",
            "description",
            "reasoning",
            "consequence",
            "recommendedAction",
        ]
        .iter()
        .filter_map(|field| finding.get(*field).and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
        if text.contains("hello world")
            && finding
                .get("recommendedAction")
                .and_then(Value::as_str)
                .is_some_and(|replacement| {
                    replacement.to_ascii_lowercase().contains("hello robots")
                })
        {
            return Ok(());
        }
    }
    Err(fail(
        ErrorKind::InvalidState,
        "No delivered finding identifies the hello robots replacement",
    ))
}

fn resolve_state(workspace: &Path) -> Result<PathBuf, AppError> {
    let direct = workspace.join("review-output");
    if direct.is_dir() {
        return Ok(direct);
    }
    let candidates = find_named_files(workspace, "focus-area-generation.json")?;
    let parents = candidates
        .into_iter()
        .filter_map(|path| path.parent().map(Path::to_path_buf))
        .collect::<Vec<_>>();
    if parents.len() != 1 {
        return Err(fail(
            ErrorKind::InvalidState,
            "Cannot uniquely resolve the completed review-output state",
        ));
    }
    parents.first().cloned().ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "Cannot uniquely resolve the completed review-output state",
        )
    })
}

fn find_named_files(root: &Path, name: &str) -> Result<Vec<PathBuf>, AppError> {
    let mut found = Vec::new();
    visit_files(root, &mut found, name)?;
    found.sort();
    Ok(found)
}

fn visit_files(root: &Path, found: &mut Vec<PathBuf>, name: &str) -> Result<(), AppError> {
    if !root.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            visit_files(&entry.path(), found, name)?;
        } else if entry.file_name() == OsStr::new(name) {
            found.push(entry.path());
        }
    }
    Ok(())
}

fn files_below(root: &Path) -> Result<Vec<PathBuf>, AppError> {
    let mut files = Vec::new();
    collect_files(root, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_files(root: &Path, files: &mut Vec<PathBuf>) -> Result<(), AppError> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            collect_files(&entry.path(), files)?;
        } else {
            files.push(entry.path());
        }
    }
    Ok(())
}

fn require_isolated_path(
    name: &str,
    temporary: &Path,
    forbidden_parent: Option<&Path>,
) -> Result<PathBuf, AppError> {
    let path = required_environment_path(name)?;
    if !is_within(&path, temporary)?
        || same_file(&path, temporary)?
        || forbidden_parent.is_some_and(|parent| is_within(&path, parent).unwrap_or(false))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            format!("{name} is not isolated under the OS temporary directory"),
        ));
    }
    Ok(path)
}

fn required_environment_path(name: &str) -> Result<PathBuf, AppError> {
    let path = env::var_os(name)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| fail(ErrorKind::InvalidInput, format!("{name} is required")))?;
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!("{name} must be an absolute path"),
        ));
    }
    fs::canonicalize(path).map_err(AppError::from)
}

fn find_on_path(executable: &str) -> Result<PathBuf, AppError> {
    let executable = if cfg!(windows) {
        format!("{executable}.exe")
    } else {
        executable.to_owned()
    };
    for directory in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        let candidate = directory.join(&executable);
        if candidate.is_file() {
            return fs::canonicalize(candidate).map_err(AppError::from);
        }
    }
    Err(fail(
        ErrorKind::InvalidState,
        format!("Cannot find {executable} on PATH"),
    ))
}

fn checkout_root(expectations_path: &Path) -> Result<PathBuf, AppError> {
    if let Some(checkout) = env::var_os("SS_REVIEW_E2E_CHECKOUT") {
        let checkout = PathBuf::from(checkout);
        if checkout.is_absolute() {
            return Ok(checkout);
        }
    }
    Ok(expectations_path
        .ancestors()
        .nth(4)
        .ok_or_else(|| fail(ErrorKind::InvalidInput, "Cannot locate repository root"))?
        .to_path_buf())
}

fn read_json(path: &Path) -> Result<Value, AppError> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
