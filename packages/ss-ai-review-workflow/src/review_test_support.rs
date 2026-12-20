//! Test-only constructors for real sealed precursor matrices.

use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_runtime::{Clock, NativeProcess};

use crate::completion::{VerifyCompleteOptions, verify_terminal_mode};
use crate::report_tools;
use crate::review_filter::{self, CreateOptions, PreparationBinding};
use crate::review_work;
use crate::source_checkout::{PrepareSourceOptions, SourceCheckoutKind, prepare_source};

/// Verifies only terminal completion authority for integration fixtures.
///
/// The complete command validates precursor phases separately. This helper lets
/// terminal-record tests isolate publication authority without reproducing
/// unrelated worker journals.
pub fn verify_completion_terminal(
    options: &VerifyCompleteOptions<'_>,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let session = fs::canonicalize(options.session_state).map_err(|error| {
        ss_ai_runtime::fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot resolve session state: {error}"),
        )
    })?;
    let mut failures = Vec::new();
    verify_terminal_mode(options, &session, clock, &mut failures);
    if failures.is_empty() {
        Ok(())
    } else {
        Err(ss_ai_runtime::fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            failures.join("\n"),
        ))
    }
}

/// Returns the nvm directory selected from the current environment.
///
/// The review test feature exposes this selection boundary so integration
/// fixtures can verify XDG and home fallback precedence without requiring a
/// POSIX shell on every supported platform.
#[must_use]
pub fn nvm_directory() -> Option<PathBuf> {
    report_tools::nvm_directory()
}

/// Creates review work through a real sealed all-relevant filter run.
#[expect(
    clippy::too_many_arguments,
    reason = "The helper mirrors the complete preparation inputs used by integration fixtures"
)]
pub fn create_review_work(
    inventory: &Path,
    groups: &Path,
    focus_areas: &Path,
    output: &Path,
    repository_root: Option<&Path>,
    artifact_directory: Option<&Path>,
    max_groups_per_reviewer: NonZeroUsize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    create_review_work_with_preparation(
        inventory,
        groups,
        focus_areas,
        output,
        repository_root,
        artifact_directory,
        max_groups_per_reviewer,
        None,
        clock,
    )
}

/// Creates review work while binding precursor focus areas to a generation.
#[expect(
    clippy::too_many_arguments,
    reason = "The helper mirrors the complete preparation inputs used by integration fixtures"
)]
pub fn create_review_work_with_preparation(
    inventory: &Path,
    groups: &Path,
    focus_areas: &Path,
    output: &Path,
    repository_root: Option<&Path>,
    artifact_directory: Option<&Path>,
    max_groups_per_reviewer: NonZeroUsize,
    preparation: Option<&PreparationBinding<'_>>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let parent = output
        .parent()
        .ok_or_else(|| invalid("Output requires a parent"))?;
    fs::create_dir_all(parent).map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create review test parent",
            error,
        )
    })?;
    let output_name = output
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("review-work");
    let prefix = parent.join(format!("{output_name}-filter-test"));
    let filter_output = prefix.join("review-filter");
    if prefix.exists() {
        fs::remove_dir_all(&prefix).map_err(|error| {
            ss_ai_runtime::caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot reset review test precursor",
                error,
            )
        })?;
    }
    fs::create_dir_all(&prefix).map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create review test precursor",
            error,
        )
    })?;
    let scope = prefix.join("scope.md");
    let overview = prefix.join("content-overview.md");
    fs::write(&scope, "# Review scope\n\nReview the supplied inputs.\n").map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot write review test scope",
            error,
        )
    })?;
    fs::write(&overview, "# Content overview\n\nTest fixture inputs.\n").map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot write review test overview",
            error,
        )
    })?;
    let repository_root = repository_root.unwrap_or(parent);
    prepare_source(
        &PrepareSourceOptions {
            worktree_root_override: None,
            session_state: &prefix,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(repository_root),
            pinned_commit: None,
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(&prefix),
        clock,
    )?;
    let created = review_filter::create(
        &CreateOptions {
            session_state: &prefix,
            scope_path: &scope,
            overview_path: &overview,
            inventory_path: inventory,
            file_groups_path: groups,
            focus_area_directory: focus_areas,
            repository_root,
            output_directory: &filter_output,
            include_pre_existing: false,
            repository_instructions: false,
            preparation,
            context_path: None,
        },
        clock,
    )?;
    let manifest_path = PathBuf::from(
        created
            .get("manifestPath")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Filter creation did not return a manifest"))?,
    );
    let manifest: Value = review_filter::read_manifest(&manifest_path, clock)?;
    for group in manifest
        .get("groups")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("Filter manifest lacks groups"))?
    {
        let group_id = group
            .get("groupId")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Filter group lacks ID"))?;
        let decisions = manifest
            .get("focusAreas")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("Filter manifest lacks focus areas"))?
            .iter()
            .map(|focus| {
                json!({
                    "focusAreaId":focus["focusAreaId"],
                    "relevant":true,
                    "reason":"Integration fixture selects every valid focus area."
                })
            })
            .collect::<Vec<_>>();
        let output_directory = Path::new(
            group
                .get("outputDirectory")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("Filter group lacks output directory"))?,
        );
        crate::private_outputs::publish_attempt(
            output_directory,
            "",
            1,
            &json!({
                "schemaVersion":3,
                "groupId":group_id,
                "inspectedFileContents":false,
                "decisions":decisions
            }),
            clock,
        )?;
    }
    review_filter::validate(&manifest_path, true, clock)?;
    let artifacts = artifact_directory.map_or_else(|| prefix.join("artifacts"), PathBuf::from);
    fs::create_dir_all(&artifacts).map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot create review test artifacts",
            error,
        )
    })?;
    review_work::create_from_filter(
        &manifest_path,
        &artifacts,
        output,
        max_groups_per_reviewer,
        clock,
    )
}

/// Classifies an invalid test setup at the review-work input boundary.
fn invalid(message: impl Into<String>) -> AppError {
    ss_ai_runtime::fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}
