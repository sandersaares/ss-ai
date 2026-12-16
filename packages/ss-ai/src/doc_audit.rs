//! Local command boundary for deterministic documentation audits.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::error::ErrorKind as ClapErrorKind;
use clap::{ArgAction, Parser, Subcommand};
use ohno::AppError;
use ss_ai_doc_audit::{
    FileInput, initialize_files, initialize_git, initialize_pr, record_feedback_file, render_state,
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
        /// Resolves a supported GitHub or Azure DevOps pull request.
        #[arg(long = "pr-url")]
        pr_url: Option<String>,
        /// Supplies captured provider JSON for pull-request resolution.
        #[arg(long = "provider-record-path")]
        provider_record_path: Option<PathBuf>,
        /// Selects a local Git repository.
        #[arg(long = "repository-path", alias = "repo")]
        repository_path: Option<PathBuf>,
        /// Selects the old Git ref or complete commit.
        #[arg(long, aliases = ["base-commit", "base-ref"])]
        base: Option<String>,
        /// Selects the audited Git ref or complete commit.
        #[arg(long, aliases = ["head-commit", "head-ref"])]
        head: Option<String>,
        /// Selects attribution baseline: merge-base uses the common ancestor; exact uses the supplied base. Defaults to exact for two full OIDs and merge-base otherwise; PR callers should specify merge-base.
        #[arg(long, value_parser = ["merge-base", "exact"])]
        comparison: Option<String>,
        /// Selects one audited explicit file; repeat for paired file batches.
        #[arg(long = "file", action = ArgAction::Append)]
        files: Vec<PathBuf>,
        /// Assigns logical source paths in the same positional order as `--file`.
        #[arg(long = "label", action = ArgAction::Append)]
        labels: Vec<String>,
        /// Selects one explicit supporting snapshot without auditing it as a reading unit.
        #[arg(long = "supporting-file", action = ArgAction::Append)]
        supporting_files: Vec<PathBuf>,
        /// Assigns logical source paths in the same positional order as `--supporting-file`.
        #[arg(long = "supporting-label", action = ArgAction::Append)]
        supporting_labels: Vec<String>,
    },
    /// Validate and save findings from a completed semantic review.
    ValidateFindings {
        /// Selects the state directory containing `audit-state.json`.
        #[arg(long = "state-directory")]
        state_directory: PathBuf,
        /// Supplies a JSON file containing semantic review findings.
        #[arg(long = "findings-path", alias = "findings")]
        findings_path: PathBuf,
        /// Marks semantic review complete; required unless the JSON wrapper sets semanticReviewCompleted to true.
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
        /// Atomically publishes Markdown; the JSON receipt still contains the full report.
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
            pr_url,
            provider_record_path,
            repository_path,
            base,
            head,
            comparison,
            files,
            labels,
            supporting_files,
            supporting_labels,
        } => {
            let pr_input = pr_url.is_some();
            let git_input =
                !pr_input && (repository_path.is_some() || base.is_some() || head.is_some());
            let file_input = !files.is_empty();
            if [pr_input, git_input, file_input]
                .into_iter()
                .filter(|selected| *selected)
                .count()
                != 1
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Choose exactly one input mode: --pr-url, local Git, or explicit --file",
                ));
            }
            if pr_input {
                if comparison.is_some()
                    || base.is_some()
                    || head.is_some()
                    || !labels.is_empty()
                    || !supporting_files.is_empty()
                    || !supporting_labels.is_empty()
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "PR mode does not accept local Git, file, label, or supporting-file options",
                    ));
                }
                let repository_path = repository_path.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "PR mode requires --repository-path",
                    )
                })?;
                return initialize_pr(
                    &repository_path,
                    pr_url.as_deref().expect("PR mode was selected"),
                    provider_record_path.as_deref(),
                    &state_directory,
                    process,
                    clock,
                );
            }
            if provider_record_path.is_some() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "--provider-record-path requires --pr-url",
                ));
            }
            if file_input && (comparison.is_some() || base.is_some() || head.is_some()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Explicit-file mode does not accept --base, --head, or --comparison",
                ));
            }
            if git_input {
                if !labels.is_empty() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Git mode does not accept --label",
                    ));
                }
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
                    &state_directory,
                    process,
                    clock,
                )
            } else {
                if labels.len() > files.len() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Label count cannot exceed file count",
                    ));
                }
                if supporting_labels.len() > supporting_files.len() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Supporting label count cannot exceed supporting file count",
                    ));
                }
                let mut labels = labels.into_iter();
                let inputs = files
                    .into_iter()
                    .map(|path| FileInput::new(path, labels.next()))
                    .collect::<Vec<_>>();
                initialize_files(
                    &inputs,
                    &supporting_files,
                    &supporting_labels,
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
