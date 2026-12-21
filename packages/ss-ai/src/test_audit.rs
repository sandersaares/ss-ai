//! Local test-audit inventory, classification, and reporting commands.

use std::ffi::OsString;
use std::path::{PathBuf, absolute};

use clap::error::ErrorKind as ClapErrorKind;
use clap::{Parser, Subcommand, ValueEnum};
use ohno::AppError;
use ss_ai_runtime::{DEFAULT_OUTPUT_BUDGET_BYTES, Process, caused_by, emit_bounded_json, fail};
use ss_ai_test_audit::{
    AuditAssignmentAuthority, DEFAULT_BATCH_SIZE, PrepareAssignmentOptions, advance, compare,
    initialize_from_diff_comparison, initialize_from_refs, initialize_with_profile,
    inspect_assertion, inspect_evidence, next_batch, prepare_assignment, record_batch,
    reinitialize, report, rerender_viewer, review_candidates, search_many, submit,
};

use crate::Clock;
use crate::command::namespace_arguments;
use crate::validation::require_directory_arg;

/// Validates test-audit arguments without reading workflow state.
pub(crate) fn parse_command_args<I, T>(arguments: I) -> Result<(), String>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    crate::command::parsed_command(TestAuditCli::try_parse_from(namespace_arguments(
        arguments,
        "test-audit",
    )))
}

/// Parses the local test-audit namespace without provider initialization.
#[derive(Parser)]
#[command(
    name = "ss-ai test-audit",
    about = "List tests and assertions, record what they check, and write an audit report"
)]
struct TestAuditCli {
    #[command(subcommand)]
    command: TestAuditCommand,
}

/// Defines the deterministic native stages of one resumable test audit.
#[derive(Subcommand)]
enum TestAuditCommand {
    /// Create an immutable repository and scope snapshot.
    Initialize {
        /// Path for repository path.
        #[arg(long)]
        repository_path: PathBuf,
        /// Path for scope paths.
        #[arg(long = "scope-path")]
        scope_paths: Vec<PathBuf>,
        /// Optional path for correction path.
        #[arg(long)]
        correction_path: Option<PathBuf>,
        /// Exact base commit for immutable direct-diff selection.
        #[arg(long, conflicts_with_all = ["base_ref", "head_ref"], requires = "head_commit")]
        base_commit: Option<String>,
        /// Exact immutable head commit.
        #[arg(long, conflicts_with_all = ["base_ref", "head_ref"], requires = "base_commit")]
        head_commit: Option<String>,
        /// Local base branch or other Git ref; requires --head-ref.
        #[arg(long, requires = "head_ref", conflicts_with_all = ["base_commit", "head_commit"])]
        base_ref: Option<String>,
        /// Local branch or other Git ref to audit, without checking it out.
        #[arg(long, conflicts_with_all = ["base_commit", "head_commit"])]
        head_ref: Option<String>,
        /// Ref input defaults to merge-base; full-OID input defaults to exact.
        #[arg(long, value_parser = ["exact", "merge-base"])]
        comparison: Option<String>,
        /// Path for contract profile path.
        #[arg(long)]
        contract_profile_path: PathBuf,
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
    },
    /// Materialize an immutable worker assignment for one exported batch.
    PrepareAssignment {
        /// Path for the active audit state directory.
        #[arg(long)]
        state_directory: PathBuf,
        /// Path for the immutable exported batch.
        #[arg(long)]
        batch_path: PathBuf,
        /// Optional path for the batch display; defaults to the batch path plus `.txt`.
        #[arg(long)]
        display_path: Option<PathBuf>,
        /// Path for the contract profile bound to the audit snapshot.
        #[arg(long)]
        contract_profile_path: PathBuf,
        /// Absolute installed `ss-test-audit` skill directory.
        #[arg(long)]
        skill_root: PathBuf,
        /// Worker authority granted by the assignment.
        #[arg(long, ignore_case = true)]
        authority: AuditAssignmentAuthorityArg,
        /// Semantic submission path required for classification authority.
        #[arg(long)]
        submission_output_path: Option<PathBuf>,
        /// Path for the assignment record.
        #[arg(long)]
        output_path: PathBuf,
    },
    /// Export one bounded page of possible assertion sites for review before classifying assertions.
    ReviewCandidates {
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
        /// Path for output path.
        #[arg(long)]
        output_path: PathBuf,
        /// Offset value used by this command.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Count value used by this command.
        #[arg(long, default_value_t = DEFAULT_BATCH_SIZE)]
        count: usize,
    },
    /// Reinitialize the same audit inputs and replay source-identical judgments.
    Reinitialize {
        /// Path for source state directory.
        #[arg(long)]
        source_state_directory: PathBuf,
        /// Path for correction path.
        #[arg(long)]
        correction_path: PathBuf,
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
    },
    /// Search the bounded line index for contract evidence.
    Search {
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
        /// One or more queries values.
        #[arg(long = "query", required = true)]
        queries: Vec<String>,
        /// Optional kind value.
        #[arg(long)]
        kind: Option<String>,
        /// Uses a reviewable page while allowing narrower targeted searches.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Show complete bounded owner source for one assertion.
    Context {
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
        /// Assertion id value.
        #[arg(long)]
        assertion_id: String,
    },
    /// Show the complete text bound to one evidence handle.
    Evidence {
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
        /// Evidence handle value.
        #[arg(long)]
        evidence_handle: String,
    },
    /// Export the next bounded assertion batch without consuming it.
    NextBatch {
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
        /// Path for output path.
        #[arg(long)]
        output_path: PathBuf,
        /// Maximum assertions in the next export; the byte limit can make it smaller.
        #[arg(long, default_value_t = DEFAULT_BATCH_SIZE)]
        count: usize,
    },
    /// Validate and durably record agent-authored classifications.
    RecordBatch {
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
        /// Agent-authored full classification batch to validate and record.
        #[arg(long)]
        batch_path: PathBuf,
    },
    /// Record one classification batch and export the next batch.
    Advance {
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
        /// Agent-authored full classification batch to record before advancing.
        #[arg(long)]
        batch_path: PathBuf,
        /// Path for output path.
        #[arg(long)]
        output_path: PathBuf,
        /// Maximum assertions in the next export; the byte limit can make it smaller.
        #[arg(long, default_value_t = DEFAULT_BATCH_SIZE)]
        count: usize,
    },
    /// Resolve compact evidence handles and submit one assertion batch.
    Submit {
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
        /// Unchanged machine-exported batch bound to the compact submission.
        #[arg(long)]
        batch_path: PathBuf,
        /// Agent-authored compact rows resolved against the machine batch.
        #[arg(long)]
        submission_path: PathBuf,
        /// Path for output path.
        #[arg(long)]
        output_path: PathBuf,
        /// Maximum assertions exported after recording; the byte limit can make it smaller.
        #[arg(long, default_value_t = DEFAULT_BATCH_SIZE)]
        count: usize,
    },
    /// Compare two completed audits without choosing either as ground truth.
    Compare {
        /// Path for left state directory.
        #[arg(long)]
        left_state_directory: PathBuf,
        /// Path for right state directory.
        #[arg(long)]
        right_state_directory: PathBuf,
    },
    /// Require complete coverage and write the final trace and reports.
    Report {
        /// Path for state directory.
        #[arg(long)]
        state_directory: PathBuf,
    },
    /// Re-render an existing compatible report with the current offline viewer.
    RenderViewer {
        /// Path for viewer path.
        #[arg(long)]
        viewer_path: PathBuf,
        /// Path for output path.
        #[arg(long)]
        output_path: PathBuf,
        /// Optional path for grouping path.
        #[arg(long)]
        grouping_path: Option<PathBuf>,
    },
}

/// Maps CLI authority spellings to the canonical native assignment authority.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum AuditAssignmentAuthorityArg {
    /// Permits evidence collection without semantic classification.
    #[value(alias = "evidenceOnly")]
    EvidenceOnly,
    /// Permits semantic classification and compact submission.
    #[value(alias = "semanticClassification")]
    SemanticClassification,
}

impl AuditAssignmentAuthorityArg {
    /// Converts the CLI representation to the persisted camel-case authority.
    fn native(self) -> AuditAssignmentAuthority {
        match self {
            Self::EvidenceOnly => AuditAssignmentAuthority::EvidenceOnly,
            Self::SemanticClassification => AuditAssignmentAuthority::SemanticClassification,
        }
    }
}

/// Runs local commands with an injected process and clock boundary.
pub fn run<I, T>(arguments: I, process: &dyn Process, clock: &dyn Clock) -> Result<String, AppError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match TestAuditCli::try_parse_from(namespace_arguments(arguments, "test-audit")) {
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
        TestAuditCommand::Initialize {
            repository_path,
            scope_paths,
            correction_path,
            base_commit,
            head_commit,
            base_ref,
            head_ref,
            comparison,
            contract_profile_path,
            state_directory,
        } => {
            require_directory_arg("--repository-path", &repository_path)?;
            match (base_commit, head_commit, head_ref) {
                (Some(base_commit), Some(head_commit), None) => initialize_from_diff_comparison(
                    &repository_path,
                    &scope_paths,
                    correction_path.as_deref(),
                    Some(&contract_profile_path),
                    &base_commit,
                    &head_commit,
                    comparison.as_deref().unwrap_or("exact"),
                    &state_directory,
                    process,
                    clock,
                ),
                (None, None, Some(head_ref)) => initialize_from_refs(
                    &repository_path,
                    &scope_paths,
                    correction_path.as_deref(),
                    Some(&contract_profile_path),
                    base_ref.as_deref(),
                    &head_ref,
                    comparison.as_deref().unwrap_or("merge-base"),
                    &state_directory,
                    process,
                    clock,
                ),
                (None, None, None) => {
                    if comparison.is_some() {
                        Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "--comparison requires --head-ref or exact commit inputs",
                        ))
                    } else {
                        initialize_with_profile(
                            &repository_path,
                            &scope_paths,
                            correction_path.as_deref(),
                            Some(&contract_profile_path),
                            &state_directory,
                            process,
                            clock,
                        )
                    }
                }
                _ => unreachable!("Clap enforces exact commit or ref selection modes"),
            }
        }
        TestAuditCommand::PrepareAssignment {
            state_directory,
            batch_path,
            display_path,
            contract_profile_path,
            skill_root,
            authority,
            submission_output_path,
            output_path,
        } => {
            require_directory_arg("--state-directory", &state_directory)?;
            if !skill_root.is_absolute() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "--skill-root must be an absolute path",
                ));
            }
            require_directory_arg("--skill-root", &skill_root)?;
            let state_directory = absolute(state_directory)?;
            let result = prepare_assignment(
                &PrepareAssignmentOptions {
                    state_directory: &state_directory,
                    batch_path: &batch_path,
                    display_path: display_path.as_deref(),
                    contract_profile_path: &contract_profile_path,
                    skill_root: &absolute(skill_root)?,
                    executable: &absolute(std::env::current_exe()?)?,
                    authority: authority.native(),
                    submission_output_path: submission_output_path.as_deref(),
                    output_path: &output_path,
                },
                clock,
            )?;
            emit_bounded_json(
                &serde_json::to_value(result)?,
                &state_directory,
                "prepare-assignment",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        TestAuditCommand::ReviewCandidates {
            state_directory,
            output_path,
            offset,
            count,
        } => review_candidates(&state_directory, &output_path, offset, count, clock),
        TestAuditCommand::Reinitialize {
            source_state_directory,
            correction_path,
            state_directory,
        } => reinitialize(
            &source_state_directory,
            &correction_path,
            &state_directory,
            process,
            clock,
        ),
        TestAuditCommand::Search {
            state_directory,
            queries,
            kind,
            limit,
        } => bounded_state_result(
            &state_directory,
            &search_many(&state_directory, &queries, kind.as_deref(), limit, clock)?,
            "test-audit-search",
        ),
        TestAuditCommand::Context {
            state_directory,
            assertion_id,
        } => bounded_state_result(
            &state_directory,
            &inspect_assertion(&state_directory, &assertion_id, clock)?,
            "test-audit-context",
        ),
        TestAuditCommand::Evidence {
            state_directory,
            evidence_handle,
        } => bounded_state_result(
            &state_directory,
            &inspect_evidence(&state_directory, &evidence_handle, clock)?,
            "test-audit-evidence",
        ),
        TestAuditCommand::NextBatch {
            state_directory,
            output_path,
            count,
        } => next_batch(&state_directory, &output_path, count, clock),
        TestAuditCommand::RecordBatch {
            state_directory,
            batch_path,
        } => record_batch(&state_directory, &batch_path, clock),
        TestAuditCommand::Advance {
            state_directory,
            batch_path,
            output_path,
            count,
        } => advance(&state_directory, &batch_path, &output_path, count, clock),
        TestAuditCommand::Submit {
            state_directory,
            batch_path,
            submission_path,
            output_path,
            count,
        } => submit(
            &state_directory,
            &batch_path,
            &submission_path,
            &output_path,
            count,
            clock,
        ),
        TestAuditCommand::Compare {
            left_state_directory,
            right_state_directory,
        } => compare(&left_state_directory, &right_state_directory, clock),
        TestAuditCommand::Report { state_directory } => report(&state_directory, clock),
        TestAuditCommand::RenderViewer {
            viewer_path,
            output_path,
            grouping_path,
        } => rerender_viewer(&viewer_path, &output_path, grouping_path.as_deref(), clock),
    }
}

fn bounded_state_result(
    state_directory: &std::path::Path,
    output: &str,
    prefix: &str,
) -> Result<String, AppError> {
    emit_bounded_json(
        &serde_json::from_str(output)?,
        &absolute(state_directory)?,
        prefix,
        DEFAULT_OUTPUT_BUDGET_BYTES,
    )
}
