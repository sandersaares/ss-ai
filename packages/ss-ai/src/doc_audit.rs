//! Local command boundary for deterministic documentation audits.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::error::ErrorKind as ClapErrorKind;
use clap::{Parser, Subcommand};
use ohno::AppError;
use ss_ai_doc_audit::{
    FileInput, initialize_files, initialize_git, record_feedback_file, render_state,
    validate_findings_file,
};
use ss_ai_runtime::{Clock, Process, caused_by, fail};

use crate::command::namespace_arguments;

/// Parses the local `doc-audit` namespace without provider initialization.
#[derive(Parser)]
#[command(
    name = "ss-ai doc-audit",
    about = "Measure documentation changes, validate semantic findings, and render an audit report"
)]
struct DocAuditCli {
    #[command(subcommand)]
    command: DocAuditCommand,
}

/// Defines the deterministic native stages of one documentation audit.
#[derive(Subcommand)]
#[expect(
    clippy::large_enum_variant,
    reason = "Clap owns these once-per-command argument records and the explicit variant fields keep the namespace contract readable"
)]
enum DocAuditCommand {
    /// Create an immutable documentation comparison and trigger snapshot.
    Initialize {
        /// Selects the state directory containing `audit-state.json`.
        #[arg(long = "state-directory")]
        state_directory: PathBuf,
        /// Selects a local Git repository.
        #[arg(long = "repository-path", alias = "repo")]
        repository_path: Option<PathBuf>,
        /// Selects the old Git ref or complete commit.
        #[arg(long, aliases = ["base-commit", "base-ref"])]
        base: Option<String>,
        /// Selects the audited Git ref or complete commit.
        #[arg(long, aliases = ["head-commit", "head-ref"])]
        head: Option<String>,
        /// Selects merge-base or exact endpoint attribution.
        #[arg(long, value_parser = ["merge-base", "exact"])]
        comparison: Option<String>,
        /// Selects one audited explicit file; repeat for paired file batches.
        #[arg(long = "file", action = clap::ArgAction::Append)]
        files: Vec<PathBuf>,
        /// Selects old-side files in the same positional order as `--file`.
        #[arg(long = "baseline-file", action = clap::ArgAction::Append)]
        baseline_files: Vec<PathBuf>,
        /// Assigns logical source paths in the same positional order as `--file`.
        #[arg(long = "label", action = clap::ArgAction::Append)]
        labels: Vec<String>,
        /// Selects one explicit supporting snapshot without auditing it as a reading unit.
        #[arg(long = "supporting-file", action = clap::ArgAction::Append)]
        supporting_files: Vec<PathBuf>,
        /// Assigns logical source paths in the same positional order as `--supporting-file`.
        #[arg(long = "supporting-label", action = clap::ArgAction::Append)]
        supporting_labels: Vec<String>,
        /// Supplies preferred terms, aliases, and accepted domain vocabulary.
        #[arg(long = "glossary-path", alias = "glossary")]
        glossary_path: Option<PathBuf>,
        /// Supplies explicit mechanical check outcomes.
        #[arg(long = "mechanical-checks-path", alias = "mechanical-checks")]
        mechanical_checks_path: Option<PathBuf>,
        /// Forces semantic review even when deterministic triggers do not fire.
        #[arg(long)]
        force_semantic: bool,
    },
    /// Validate and persist one completed semantic producer result.
    ValidateFindings {
        /// Selects the state directory containing `audit-state.json`.
        #[arg(long = "state-directory")]
        state_directory: PathBuf,
        /// Supplies the semantic finding producer payload.
        #[arg(long = "findings-path", alias = "findings")]
        findings_path: PathBuf,
        /// Explicitly distinguishes completed zero-finding review from never-run review.
        #[arg(long)]
        semantic_review_completed: bool,
    },
    /// Apply explicit human finding dispositions.
    RecordFeedback {
        /// Selects the state directory containing `audit-state.json`.
        #[arg(long = "state-directory")]
        state_directory: PathBuf,
        /// Supplies one feedback record or feedback array.
        #[arg(long = "feedback-path", alias = "feedback")]
        feedback_path: PathBuf,
    },
    /// Render the self-contained Markdown report.
    RenderReport {
        /// Selects the state directory containing `audit-state.json`.
        #[arg(long = "state-directory")]
        state_directory: PathBuf,
        /// Atomically publishes Markdown at the selected output path.
        #[arg(long)]
        output_path: Option<PathBuf>,
    },
}

/// Runs local commands without constructing or using HTTP.
pub fn run<I, T>(arguments: I, process: &dyn Process, clock: &dyn Clock) -> Result<String, AppError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match DocAuditCli::try_parse_from(namespace_arguments(arguments, "doc-audit")) {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ClapErrorKind::DisplayHelp | ClapErrorKind::DisplayVersion
            ) =>
        {
            return Ok(error.to_string());
        }
        Err(error) => {
            return Err(caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid command arguments",
                error,
            )
            .into());
        }
    };
    match cli.command {
        DocAuditCommand::Initialize {
            state_directory,
            repository_path,
            base,
            head,
            comparison,
            files,
            baseline_files,
            labels,
            supporting_files,
            supporting_labels,
            glossary_path,
            mechanical_checks_path,
            force_semantic,
        } => {
            let git_input = repository_path.is_some() || base.is_some() || head.is_some();
            let file_input = !files.is_empty();
            if git_input == file_input {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Choose either Git --repository-path inputs or explicit --file inputs",
                ));
            }
            if git_input {
                if !supporting_files.is_empty() || !supporting_labels.is_empty() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Supporting file arguments require explicit-file mode",
                    ));
                }
                let repository_path = repository_path.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Git mode requires --repository-path",
                    )
                })?;
                let base = base.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Git mode requires --base",
                    )
                })?;
                let head = head.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Git mode requires --head",
                    )
                })?;
                initialize_git(
                    &repository_path,
                    &base,
                    &head,
                    comparison.as_deref().unwrap_or_else(|| {
                        if is_commit_oid(&base) && is_commit_oid(&head) {
                            "exact"
                        } else {
                            "merge-base"
                        }
                    }),
                    glossary_path.as_deref(),
                    mechanical_checks_path.as_deref(),
                    force_semantic,
                    &state_directory,
                    process,
                    clock,
                )
            } else {
                if baseline_files.len() > files.len() || labels.len() > files.len() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Baseline and label counts cannot exceed file count",
                    ));
                }
                if supporting_labels.len() > supporting_files.len() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Supporting label count cannot exceed supporting file count",
                    ));
                }
                let inputs = files
                    .iter()
                    .enumerate()
                    .map(|(index, path)| {
                        FileInput::new(
                            path.clone(),
                            baseline_files.get(index).cloned(),
                            labels.get(index).cloned(),
                        )
                    })
                    .collect::<Vec<_>>();
                initialize_files(
                    &inputs,
                    &supporting_files,
                    &supporting_labels,
                    glossary_path.as_deref(),
                    mechanical_checks_path.as_deref(),
                    force_semantic,
                    &state_directory,
                    clock,
                )
            }
        }

        DocAuditCommand::ValidateFindings {
            state_directory,
            findings_path,
            semantic_review_completed,
        } => validate_findings_file(
            &state_directory,
            &findings_path,
            semantic_review_completed,
            process,
            clock,
        ),
        DocAuditCommand::RecordFeedback {
            state_directory,
            feedback_path,
        } => record_feedback_file(&state_directory, &feedback_path, process, clock),
        DocAuditCommand::RenderReport {
            state_directory,
            output_path,
        } => render_state(&state_directory, output_path.as_deref(), clock),
    }
}

/// Selects exact comparison by default for immutable full commit object inputs.
fn is_commit_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
