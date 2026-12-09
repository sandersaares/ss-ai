//! Connects named command inputs to complete provider and journal operations.
//!
//! Parsing stays outside the state machine so invalid invocations cannot begin
//! a reservation transaction. Runtime dependencies arrive from the executable.
//! Explicit help overrides keep internal role documentation out of CLI help;
//! the top-level `about` and existing subcommand summaries supply user-facing text.

use std::env::{VarError, current_dir, var};
use std::ffi::OsString;
use std::fs;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};

use clap::error::ErrorKind as ClapErrorKind;
use clap::{Args, Parser, Subcommand};
use ohno::AppError;
use serde::de::DeserializeOwned;
use serde_json::{Value, to_value};

use crate::api::Api;
use crate::assessment::{Disposition, Judgment};
use crate::discovery::{self, DiscoveryInput, ReadOnlyWorkAction, WorkAction};
use crate::error::fail;
use crate::instructions;
use crate::journal::FileJournal;
use crate::publication;
use crate::selection::{self, CheckOutcome, Journal, SelectionMode, State, valid_session};
use crate::target::{Platform, Target, escape};
use crate::transport::Transport;
use crate::{Clock, Http, Process};
use ss_ai_assessment::{
    BatchJudgmentRequest, BatchReadRequest, ContextRequest, FinalSynthesis, GroupedConclusions,
    InstructionBatchVerdict, Note, SourceSide,
};

/// Named-input command hierarchy used by the installed skills.
///
/// Clap owns syntax and help; operation-specific validation follows parsing
/// before authentication or journal access.
#[derive(Parser)]
#[command(
    name = "ss-ai",
    version,
    about = "Shared native operations for ss-ai skills",
    long_about = None,
    after_help = "Local commands: ss-ai git --help; ss-ai cargo --help; ss-ai context --help; ss-ai workflow --help"
)]
struct Cli {
    /// Selects the functional area without exposing provider request details.
    #[command(subcommand)]
    command: Operation,
}

/// Separates reservation workflow commands from participation-only commands.
#[derive(Subcommand)]
#[command(about = None, long_about = None)]
enum Operation {
    /// Collect metadata and recency evidence without approving pull requests.
    Autoreapprove {
        #[command(subcommand)]
        command: Autoreapprove,
    },
    /// Select and confirm a cooperative review reservation.
    Review {
        /// Chooses the reservation phase while retaining the same input contract.
        #[command(subcommand)]
        command: Review,
    },
    /// Register the authenticated account without approving a pull request.
    Reviewer {
        /// Chooses a reviewer operation independently of reservation state.
        #[command(subcommand)]
        command: Reviewer,
    },
}

/// Read-only stages retain incomplete assessment work rather than reporting success.
#[derive(Subcommand)]
#[command(about = None, long_about = None)]
enum Autoreapprove {
    /// Publish a durable needs-review notice, or reconcile its original comment intent.
    Notify {
        #[command(flatten)]
        input: WorkInput,
        #[arg(
            long,
            required_unless_present = "attribution_path",
            conflicts_with = "attribution_path"
        )]
        attribution: Option<String>,
        #[arg(
            long,
            required_unless_present = "attribution",
            conflicts_with = "attribution"
        )]
        attribution_path: Option<PathBuf>,
    },
    /// Revalidate and publish a fully assessed renewal, or reconcile its previous effect.
    Publish {
        #[command(flatten)]
        input: WorkInput,
        #[arg(
            long,
            required_unless_present = "attribution_path",
            conflicts_with = "attribution_path"
        )]
        attribution: Option<String>,
        #[arg(
            long,
            required_unless_present = "attribution",
            conflicts_with = "attribution"
        )]
        attribution_path: Option<PathBuf>,
    },
    /// Snapshot user-scoped instruction files from `COPILOT_CUSTOM_INSTRUCTIONS_DIRS` onto disk.
    SnapshotInstructions {
        #[arg(long)]
        output_dir: PathBuf,
    },
    /// Partition direct and expanded instruction files into bounded subtask batches.
    PartitionInstructions {
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long)]
        batch_bytes: Option<NonZeroUsize>,
    },
    /// Fetch exact source objects and initialize a bounded assessment assignment.
    Prepare {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        instructions_batches: PathBuf,
    },
    /// Reserve one assessment worker or instruction-guideline subtask before dispatch.
    StartWorker {
        #[command(flatten)]
        input: WorkInput,
        /// Reserve an instruction-guideline subtask slot instead of a primary worker slot.
        #[arg(long)]
        instruction_subtask: bool,
        /// Bound instruction batch ID for `--instruction-subtask` reservations.
        #[arg(long)]
        batch_id: Option<String>,
    },
    /// Page bound instruction batches and their recording status without overflowing response limits.
    InstructionBatches {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long, default_value = "0")]
        after: usize,
        #[arg(long, default_value = "100")]
        limit: NonZeroUsize,
        /// Return only batches that have not yet recorded a verdict.
        #[arg(long)]
        pending_only: bool,
    },
    /// Verify and deliver a bounded page of one instruction batch from its manifest and snapshot files.
    ReadInstructionBatch {
        #[arg(long)]
        batches_path: PathBuf,
        #[arg(long)]
        batch_id: String,
        #[arg(long)]
        expected_digest: String,
        #[arg(long, default_value = "0")]
        offset: usize,
        #[arg(long, default_value = "12288")]
        limit: NonZeroUsize,
    },
    /// Read immutable patch and registered context text for selected changes without mutating reads.
    ReadChangeEvidence {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long = "change-id")]
        changes: Vec<String>,
        #[arg(long, default_value = "0")]
        offset: usize,
        #[arg(long, default_value = "12288")]
        limit: NonZeroUsize,
    },
    /// Read a bounded line range from a captured source side without mutating context state.
    ReadSourceRange {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        change_id: String,
        #[arg(long)]
        side: SourceSide,
        #[arg(long)]
        start_line: NonZeroUsize,
        #[arg(long)]
        line_count: NonZeroUsize,
        #[arg(long, default_value = "0")]
        offset: usize,
        #[arg(long, default_value = "12288")]
        limit: NonZeroUsize,
    },
    /// Record one bounded instruction-guideline subtask verdict atomically.
    RecordInstructionBatch {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        verdict_path: PathBuf,
    },
    /// Validate complete instruction-batch coverage and join into the final verdict.
    JoinInstructions(WorkInput),
    /// Page through complete changed-path metadata.
    Assessment {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long, default_value = "0")]
        after: usize,
        #[arg(long, default_value = "10")]
        limit: NonZeroUsize,
        /// Omit optional side metadata; required patches retain complete bindings.
        #[arg(long)]
        compact: bool,
    },
    /// Page immutable evidence units without their text.
    Units {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        reference: Option<String>,
        #[arg(long, default_value = "0")]
        after: usize,
        #[arg(long, default_value = "10")]
        limit: NonZeroUsize,
        /// Omit ranges from unit metadata; the evidence page retains bindings.
        #[arg(long)]
        compact: bool,
    },
    /// Plan bounded, independently readable windows of a single evidence document.
    UnitReadPlan {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        reference: String,
        #[arg(long, default_value = "0")]
        after: usize,
        #[arg(long, default_value = "100")]
        limit: NonZeroUsize,
    },
    /// Deliver one planned window of evidence units.
    ReadUnits {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        reference: String,
        #[arg(long)]
        after: usize,
        #[arg(long)]
        count: NonZeroUsize,
        #[arg(long)]
        read_token: String,
    },
    /// Page recorded concern and interaction references.
    Checks {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long, default_value = "0")]
        after: usize,
        #[arg(long, default_value = "10")]
        limit: NonZeroUsize,
    },
    /// Record unit observations or the discussion aggregate, never approval authority.
    Note {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        unit_id: String,
        #[arg(long)]
        observations: String,
        #[arg(long)]
        interfaces: String,
        #[arg(long)]
        concern: Vec<String>,
        #[arg(long)]
        interaction: Vec<String>,
        #[arg(long, required = true)]
        evidence: Vec<String>,
        #[arg(long)]
        previous_digest: Option<String>,
    },
    /// Give an evidence-backed disposition to a recorded concern or interaction.
    Resolve {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        check_id: String,
        #[arg(long)]
        disposition: Disposition,
        #[arg(
            long,
            required_unless_present = "rationale_path",
            conflicts_with = "rationale_path"
        )]
        rationale: Option<String>,
        #[arg(
            long,
            required_unless_present = "rationale",
            conflicts_with = "rationale"
        )]
        rationale_path: Option<PathBuf>,
        #[arg(long, required = true)]
        evidence: Vec<String>,
        #[arg(long)]
        previous_digest: Option<String>,
    },
    /// Accept a planned handoff only after newly completed immutable work.
    Checkpoint(WorkInput),
    /// Read contiguous bounded policy, discussion, or changed-source text.
    Read {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        reference: String,
        #[arg(long, default_value = "0")]
        offset: usize,
        #[arg(long, default_value = "4096")]
        limit: NonZeroUsize,
    },
    /// Deliver multiple independently addressable evidence pages atomically.
    ReadBatch {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        batch_path: PathBuf,
    },
    /// Deliver the next native-sized batch of required evidence.
    ReadNext {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        read_token: String,
        #[arg(long)]
        change_id: Vec<String>,
    },
    /// Record concise grouped conclusions with native evidence bookkeeping.
    Conclude {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        conclusions_path: PathBuf,
    },
    /// Record the final synthesis and complete atomically after native validation.
    Synthesize {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        synthesis_path: PathBuf,
    },
    /// Record multiple changed-path judgments in one conditional transaction.
    JudgeBatch {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        batch_path: PathBuf,
    },
    /// Register required captured-source context and return its first bounded page.
    SourceContext {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        change_id: String,
        #[arg(long)]
        side: SourceSide,
        #[arg(long)]
        start_line: NonZeroUsize,
        #[arg(long)]
        line_count: NonZeroUsize,
        #[arg(long, default_value = "4096")]
        limit: NonZeroUsize,
    },
    /// Register multiple captured-source ranges before delivering their text.
    SourceContextBatch {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        batch_path: PathBuf,
    },
    /// Record one change judgment, or the cumulative judgment.
    Judge {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        change_id: String,
        #[arg(long)]
        disposition: Disposition,
        #[arg(
            long,
            required_unless_present = "rationale_path",
            conflicts_with = "rationale_path"
        )]
        rationale: Option<String>,
        #[arg(
            long,
            required_unless_present = "rationale",
            conflicts_with = "rationale"
        )]
        rationale_path: Option<PathBuf>,
        #[arg(long, required = true)]
        evidence: Vec<String>,
        #[arg(long)]
        concern: Vec<String>,
        #[arg(long)]
        interaction: Vec<String>,
        #[arg(long)]
        previous_digest: Option<String>,
    },
    /// Require exact coverage and freeze the assessment.
    Complete(WorkInput),
    /// Complete a supported significant refusal without claiming full coverage.
    CompletePartial {
        #[command(flatten)]
        input: WorkInput,
        #[arg(long)]
        change_id: String,
        #[arg(
            long,
            required_unless_present = "rationale_path",
            conflicts_with = "rationale_path"
        )]
        rationale: Option<String>,
        #[arg(
            long,
            required_unless_present = "rationale",
            conflicts_with = "rationale"
        )]
        rationale_path: Option<PathBuf>,
    },
    /// Enumerate open PRs and persist the shared commit-recency result.
    Discover {
        #[arg(long)]
        repository_url: String,
        #[arg(long)]
        state_path: PathBuf,
        #[arg(long)]
        policy_path: PathBuf,
        #[arg(long)]
        tenant: Option<String>,
        #[arg(long)]
        dry_run: bool,
        // A small first page avoids turning a large repository into unbounded context.
        #[arg(long, default_value = "10")]
        limit: NonZeroUsize,
    },
    /// Inspect a recent candidate using complete immutable approval evidence.
    Inspect {
        #[arg(long)]
        state_path: PathBuf,
        #[arg(long)]
        pull_request_id: NonZeroU32,
    },
    /// Reacquire stale evidence before any remote effect, within the retained retry budget.
    Refresh {
        #[arg(long)]
        state_path: PathBuf,
        #[arg(long)]
        pull_request_id: NonZeroU32,
    },
    /// Read a bounded page of discovery results without provider access.
    Results {
        #[arg(long)]
        state_path: PathBuf,
        #[arg(long)]
        after: Option<NonZeroU32>,
        #[arg(long, default_value = "10")]
        limit: NonZeroUsize,
    },
}

/// Selects the PR entry whose active snapshot from the run journal is used.
#[derive(Debug, Args)]
#[command(about = None, long_about = None)]
struct WorkInput {
    #[arg(long)]
    state_path: PathBuf,
    #[arg(long)]
    pull_request_id: NonZeroU32,
}

/// Names the externally driven phases of cooperative review selection.
#[derive(Debug, Subcommand)]
#[command(about = None, long_about = None)]
enum Review {
    /// Claim the newest eligible pull request and return for preparation.
    Select(Selection),
    /// Check the reservation after preparation, replacing an invalid candidate.
    Confirm(StatePathArgs),
    /// Verify active ownership immediately before remote publication.
    Check(CheckArgs),
    /// Release an active reservation after its pull request closed.
    Abandon(StatePathArgs),
    /// Mark a fully completed review without casting a service verdict.
    Complete(CompleteArgs),
}

/// Groups participation operations that must not cast review verdicts.
#[derive(Debug, Subcommand)]
#[command(about = None, long_about = None)]
enum Reviewer {
    /// Add only an account not already reviewing the pull request.
    Register(Registration),
}

/// Carries the ownership and announcement inputs persisted once at selection time.
#[derive(Debug, Args)]
#[command(about = None, long_about = None)]
struct Selection {
    /// Fixes enumeration scope and the exact repository string used for ownership.
    #[arg(long, help = None, long_help = None)]
    repository_url: String,
    /// Identifies the primary session whose claim the journal may manage.
    #[arg(long, help = None, long_help = None)]
    session_id: String,
    /// Locates the absolute journal path that protects the entire transaction.
    #[arg(long, help = None, long_help = None)]
    state_path: PathBuf,
    /// Supplies caller-approved prose; the workflow appends its ownership marker.
    #[arg(
        long,
        help = None,
        long_help = None,
        required_unless_present = "claim_message_path",
        conflicts_with = "claim_message_path"
    )]
    claim_message: Option<String>,
    #[arg(
        long,
        help = None,
        long_help = None,
        required_unless_present = "claim_message",
        conflicts_with = "claim_message"
    )]
    claim_message_path: Option<PathBuf>,
    /// Selects the Azure tenant for OAuth without persisting credentials.
    #[arg(long, help = None, long_help = None)]
    tenant: Option<String>,
    /// Selects available PRs or PRs already assigned without a submitted review.
    #[arg(
        long = "selection-mode",
        value_enum,
        default_value = "available",
        help = None,
        long_help = None
    )]
    mode: SelectionMode,
}

/// Locates an existing selection journal; all other scope parameters are inferred from it.
#[derive(Debug, Args)]
#[command(about = None, long_about = None)]
struct StatePathArgs {
    /// Locates the absolute journal path persisted by `review select`.
    #[arg(long, help = None, long_help = None)]
    state_path: PathBuf,
}

/// Locates an existing selection journal for pre-publication verification.
#[derive(Debug, Args)]
#[command(about = None, long_about = None)]
struct CheckArgs {
    /// Locates the absolute journal path persisted by `review select`.
    #[arg(long, help = None, long_help = None)]
    state_path: PathBuf,
    /// Allows an active reservation to publish after the pull request closes.
    #[arg(long, help = None, long_help = None)]
    publish_to_closed_pull_request: bool,
}

/// Locates an existing selection journal and supplies the final reviewed revision.
#[derive(Debug, Args)]
#[command(about = None, long_about = None)]
struct CompleteArgs {
    /// Locates the absolute journal path persisted by `review select`.
    #[arg(long, help = None, long_help = None)]
    state_path: PathBuf,
    /// Supplies the final reviewed revision for a completion transition.
    #[arg(long, help = None, long_help = None)]
    reviewed_source_commit: String,
}

/// Accepts browser coordinates or explicit registration coordinates.
///
/// Explicit fields override URL components. Azure DevOps may resolve missing
/// project and repository coordinates from the collection and PR identifier.
#[derive(Debug, Args)]
#[command(about = None, long_about = None)]
struct Registration {
    /// Provides browser coordinates when the caller already has a PR link.
    #[arg(long, help = None, long_help = None)]
    url: Option<String>,
    /// Selects routing explicitly, including hosts that cannot be inferred.
    #[arg(long, value_parser = ["gitHub", "azureDevOps"], help = None, long_help = None)]
    platform: Option<String>,
    /// Supplies the GitHub owner or Azure organization when no URL is available.
    #[arg(long, help = None, long_help = None)]
    organization: Option<String>,
    /// Overrides the Azure project, which GitHub does not use.
    #[arg(long, help = None, long_help = None)]
    project: Option<String>,
    /// Overrides the repository instead of inferring it from the current checkout.
    #[arg(long, help = None, long_help = None)]
    repository: Option<String>,
    /// Overrides or supplies the positive identifier within the selected service.
    #[arg(long, help = None, long_help = None)]
    pull_request_id: Option<NonZeroU32>,
    /// Overrides the Azure collection root, including on-premises deployments.
    #[arg(long, help = None, long_help = None)]
    collection_url: Option<String>,
    /// Selects the Azure OAuth tenant for this invocation only.
    #[arg(long, help = None, long_help = None)]
    tenant: Option<String>,
}

impl Registration {
    /// Resolves CLI precedence into the target passed to the provider adapter.
    ///
    /// Retains incomplete Azure coordinates for service-side identifier lookup;
    /// GitHub requires the repository before a request can be routed.
    fn target(&self) -> Result<Target, AppError> {
        let platform = self.platform.as_deref().map(|value| {
            if value == "gitHub" {
                Platform::GitHub
            } else {
                Platform::AzureDevOps
            }
        });
        let mut target = if let Some(url) = &self.url {
            Target::pull_request(url, platform)?
        } else {
            let platform = platform.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Supply --url or --platform with explicit coordinates",
                )
            })?;
            let organization = self
                .organization
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Supply --organization",
                    )
                })?;
            let id = self.pull_request_id.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Supply --pull-request-id",
                )
            })?;
            Target {
                platform,
                collection_url: (platform == Platform::AzureDevOps)
                    .then(|| format!("https://dev.azure.com/{}", escape(organization))),
                organization: organization.to_owned(),
                project: None,
                repository: String::new(),
                pull_request_id: id.get(),
                web_url: String::new(),
            }
        };
        if let Some(repository) = &self.repository {
            target.repository.clone_from(repository);
        }
        if let Some(id) = self.pull_request_id {
            target.pull_request_id = id.get();
        }
        if target.platform == Platform::AzureDevOps {
            if let Some(project) = &self.project {
                target.project = Some(project.clone());
            }
            if let Some(collection) = &self.collection_url {
                target.collection_url = Some(collection.trim_end_matches('/').to_owned());
            }
        } else if target.repository.trim().is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "A GitHub target requires --repository",
            ));
        }
        target.refresh_url();
        Ok(target)
    }
}

/// Runs a complete utility command with caller-supplied external dependencies.
///
/// This connects the package binary and its tests, not a supported Rust SDK.
/// Arguments include the executable name. Successful output is JSON except for
/// help and version text. The caller owns writing output and choosing an exit
/// status; failures retain their recovery category for [`crate::classification`].
///
/// Supply dependencies for the entire invocation so authentication, provider
/// effects, journal contention, and preparation waits use the same boundaries.
pub fn run(
    arguments: &[OsString],
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    execute(arguments, process, http, clock, None)
}

/// Injects the host storage boundary for embedded callers and isolated integration coverage.
pub fn run_in(
    arguments: &[OsString],
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
    directory: &Path,
) -> Result<String, AppError> {
    execute(arguments, process, http, clock, Some(directory))
}

fn execute(
    arguments: &[OsString],
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
    directory: Option<&Path>,
) -> Result<String, AppError> {
    let cli = match Cli::try_parse_from(arguments) {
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
            return Err(crate::error::caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid command arguments".to_owned(),
                error,
            )
            .into());
        }
    };
    let value = match cli.command {
        Operation::Autoreapprove { command } => match command {
            action @ (Autoreapprove::Publish { .. } | Autoreapprove::Notify { .. }) => {
                let notify = matches!(&action, Autoreapprove::Notify { .. });
                let (Autoreapprove::Publish {
                    input,
                    attribution,
                    attribution_path,
                }
                | Autoreapprove::Notify {
                    input,
                    attribution,
                    attribution_path,
                }) = action
                else {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Not a publication operation",
                    ));
                };
                let attribution = choose_text(
                    attribution,
                    attribution_path,
                    "Publication requires attribution",
                )?;
                let (repository, tenant) = discovery::run_scope(&input.state_path, clock)?;
                let directory = directory
                    .map_or_else(publication::data_directory, |path| Ok(path.to_owned()))?;
                let mut api = Api {
                    transport: Transport::new(&repository, tenant.as_deref(), process, http, clock),
                };
                let publish = if notify {
                    discovery::notify
                } else {
                    discovery::publish
                };
                publish(
                    &mut api,
                    clock,
                    &discovery::PublishInput {
                        path: &input.state_path,
                        number: input.pull_request_id,
                        repository: &repository,
                        attribution: &attribution,
                        directory: &directory,
                        tenant: tenant.as_deref(),
                    },
                )?
            }
            Autoreapprove::SnapshotInstructions { output_dir } => {
                let env_value = match var(instructions::INSTRUCTIONS_ENV_VAR) {
                    Ok(value) => Some(value),
                    Err(VarError::NotPresent) => None,
                    Err(VarError::NotUnicode(_)) => {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "COPILOT_CUSTOM_INSTRUCTIONS_DIRS contains invalid UTF-8",
                        ));
                    }
                };
                let base_dir = current_dir()?;
                instructions::snapshot_instructions(
                    &output_dir,
                    env_value.as_deref(),
                    &base_dir,
                    clock,
                )?
            }
            Autoreapprove::PartitionInstructions {
                output_dir,
                batch_bytes,
            } => {
                let limit = batch_bytes.unwrap_or_else(|| {
                    NonZeroUsize::new(instructions::DEFAULT_BATCH_BYTES)
                        .unwrap_or(NonZeroUsize::MIN)
                });
                instructions::partition_instructions(&output_dir, limit, clock)?
            }
            Autoreapprove::ReadInstructionBatch {
                batches_path,
                batch_id,
                expected_digest,
                offset,
                limit,
            } => instructions::read_instruction_batch(
                &batches_path,
                &batch_id,
                &expected_digest,
                offset,
                limit.get(),
                clock,
            )?,
            action @ (Autoreapprove::Prepare { .. }
            | Autoreapprove::StartWorker { .. }
            | Autoreapprove::InstructionBatches { .. }
            | Autoreapprove::ReadChangeEvidence { .. }
            | Autoreapprove::ReadSourceRange { .. }
            | Autoreapprove::RecordInstructionBatch { .. }
            | Autoreapprove::JoinInstructions(_)
            | Autoreapprove::Assessment { .. }
            | Autoreapprove::Units { .. }
            | Autoreapprove::UnitReadPlan { .. }
            | Autoreapprove::ReadUnits { .. }
            | Autoreapprove::Checks { .. }
            | Autoreapprove::Note { .. }
            | Autoreapprove::Resolve { .. }
            | Autoreapprove::Checkpoint(_)
            | Autoreapprove::Read { .. }
            | Autoreapprove::ReadBatch { .. }
            | Autoreapprove::JudgeBatch { .. }
            | Autoreapprove::ReadNext { .. }
            | Autoreapprove::Conclude { .. }
            | Autoreapprove::Synthesize { .. }
            | Autoreapprove::SourceContext { .. }
            | Autoreapprove::SourceContextBatch { .. }
            | Autoreapprove::Judge { .. }
            | Autoreapprove::Complete(_)
            | Autoreapprove::CompletePartial { .. }) => work(action, process, clock)?,
            Autoreapprove::Discover {
                repository_url,
                state_path,
                policy_path,
                tenant,
                dry_run,
                limit,
            } => {
                let repository = Target::repository(&repository_url)?;
                let mut api = Api {
                    transport: Transport::new(&repository, tenant.as_deref(), process, http, clock),
                };
                discovery::discover(
                    &mut api,
                    clock,
                    &DiscoveryInput {
                        repository: &repository,
                        state_path: &state_path,
                        policy_path: &policy_path,
                        tenant: tenant.as_deref(),
                        dry_run,
                        limit,
                    },
                )?
            }
            action @ (Autoreapprove::Inspect { .. } | Autoreapprove::Refresh { .. }) => {
                let refresh = matches!(&action, Autoreapprove::Refresh { .. });
                let (Autoreapprove::Inspect {
                    state_path,
                    pull_request_id,
                }
                | Autoreapprove::Refresh {
                    state_path,
                    pull_request_id,
                }) = action
                else {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Not an inspection operation",
                    ));
                };
                let directory = if refresh {
                    Some(
                        directory
                            .map_or_else(publication::data_directory, |path| Ok(path.to_owned()))?,
                    )
                } else {
                    None
                };
                let (repository, tenant) = discovery::run_scope(&state_path, clock)?;
                let mut api = Api {
                    transport: Transport::new(&repository, tenant.as_deref(), process, http, clock),
                };
                discovery::inspect(
                    &mut api,
                    clock,
                    &repository,
                    &state_path,
                    tenant.as_deref(),
                    pull_request_id,
                    directory.as_deref(),
                )?
            }
            Autoreapprove::Results {
                state_path,
                after,
                limit,
            } => discovery::results(&state_path, clock, after.map_or(0, NonZeroU32::get), limit)?,
        },
        Operation::Review { command } => match command {
            Review::Select(arguments) => {
                let claim_message = choose_text(
                    arguments.claim_message,
                    arguments.claim_message_path,
                    "Review selection requires a claim announcement",
                )?;
                if !arguments.state_path.is_absolute()
                    || !valid_session(&arguments.session_id)
                    || claim_message.trim().is_empty()
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Supply an absolute state path, valid session identifier, and nonempty claim announcement",
                    ));
                }
                let repository = Target::repository(&arguments.repository_url)?;
                let mut journal = FileJournal::open(&arguments.state_path, clock)?;
                if journal.load()?.is_some() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "The journal already exists; confirm its selection or obtain human reconciliation",
                    ));
                }
                let mut api = Api {
                    transport: Transport::new(
                        &repository,
                        arguments.tenant.as_deref(),
                        process,
                        http,
                        clock,
                    ),
                };
                let identity = api.identity()?;
                let state_path = arguments.state_path.to_str().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Journal path must be representable in UTF-8 JSON",
                    )
                })?;
                let initial = State::new(
                    &repository,
                    &identity,
                    &arguments.session_id,
                    state_path,
                    arguments.mode,
                    claim_message,
                    arguments.tenant.as_deref(),
                );
                let state = selection::select(&mut api, &mut journal, clock, initial)?;
                to_value(state)?
            }

            Review::Confirm(arguments) => with_persisted_reservation(
                &arguments.state_path,
                process,
                http,
                clock,
                |api, journal, identity| {
                    Ok(to_value(selection::confirm(
                        api, journal, clock, identity,
                    )?)?)
                },
            )?,
            Review::Check(arguments) => with_persisted_reservation(
                &arguments.state_path,
                process,
                http,
                clock,
                |api, journal, identity| match selection::check(
                    api,
                    journal,
                    clock,
                    identity,
                    arguments.publish_to_closed_pull_request,
                )? {
                    CheckOutcome::Confirmed(state) | CheckOutcome::Abandoned(state) => {
                        Ok(to_value(state)?)
                    }
                    CheckOutcome::TargetClosed(state) => {
                        let mut value = to_value(state)?;
                        // Emit output-only status at the CLI boundary while keeping journal Confirmed.
                        value
                            .as_object_mut()
                            .ok_or_else(|| {
                                fail(
                                    ss_ai_runtime::ErrorKind::InvalidState,
                                    "Check result must be an object",
                                )
                            })?
                            .insert(
                                "status".to_owned(),
                                Value::String("targetClosed".to_owned()),
                            );
                        Ok(value)
                    }
                },
            )?,
            Review::Abandon(arguments) => with_persisted_reservation(
                &arguments.state_path,
                process,
                http,
                clock,
                |api, journal, identity| Ok(to_value(selection::abandon(api, journal, identity)?)?),
            )?,
            Review::Complete(arguments) => with_persisted_reservation(
                &arguments.state_path,
                process,
                http,
                clock,
                |api, journal, identity| {
                    Ok(to_value(selection::complete(
                        api,
                        journal,
                        clock,
                        identity,
                        &arguments.reviewed_source_commit,
                    )?)?)
                },
            )?,
        },
        Operation::Reviewer {
            command: Reviewer::Register(arguments),
        } => {
            let target = arguments.target()?;
            let mut api = Api {
                transport: Transport::new(
                    &target,
                    arguments.tenant.as_deref(),
                    process,
                    http,
                    clock,
                ),
            };
            let identity = api.identity()?;
            api.register(&target, &identity)?
        }
    };
    render_result(value)
}

/// Loads a validated persisted reservation journal and runs a transition under its retained lock.
fn with_persisted_reservation<F>(
    state_path: &Path,
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
    transition: F,
) -> Result<Value, AppError>
where
    F: FnOnce(
        &mut Api<'_>,
        &mut FileJournal<'_>,
        &crate::identity::Identity,
    ) -> Result<Value, AppError>,
{
    if !state_path.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Supply an absolute state path",
        ));
    }
    let mut journal = FileJournal::open(state_path, clock)?;
    let loaded = journal.load()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "No journal exists for this operation",
        )
    })?;
    let repository = Target::repository(&loaded.repository_url)?;
    let mut api = Api {
        transport: Transport::new(&repository, loaded.tenant.as_deref(), process, http, clock),
    };
    let identity = api.identity()?;
    transition(&mut api, &mut journal, &identity)
}

/// Review results retain sorted dynamic objects without changing context output.
fn render_result(mut value: Value) -> Result<String, AppError> {
    value.sort_all_objects();
    Ok(serde_json::to_string(&value)?)
}

fn choose_text(
    inline: Option<String>,
    path: Option<PathBuf>,
    missing: &'static str,
) -> Result<String, AppError> {
    match (inline, path) {
        (Some(value), None) => Ok(value),
        (None, Some(path)) => Ok(fs::read_to_string(path)?),
        _ => Err(fail(ss_ai_runtime::ErrorKind::InvalidInput, missing)),
    }
}

fn parse_json_path<T: DeserializeOwned>(path: &Path) -> Result<T, AppError> {
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

/// Maps named judgment inputs into the same typed boundary used by record validation.
fn work(
    command: Autoreapprove,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let (input, action) = match command {
        Autoreapprove::Prepare {
            input,
            instructions_batches,
        } => (
            input,
            WorkAction::Prepare {
                instructions_batches,
            },
        ),
        Autoreapprove::StartWorker {
            input,
            instruction_subtask,
            batch_id,
        } => {
            if instruction_subtask && batch_id.as_deref().is_none_or(|id| id.trim().is_empty()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Instruction subtask reservation requires --batch-id",
                ));
            }
            if !instruction_subtask && batch_id.is_some() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "--batch-id is only valid with --instruction-subtask",
                ));
            }
            (
                input,
                WorkAction::StartWorker {
                    instruction_subtask,
                    batch_id,
                },
            )
        }
        Autoreapprove::InstructionBatches {
            input,
            after,
            limit,
            pending_only,
        } => (
            input,
            WorkAction::ReadOnly(ReadOnlyWorkAction::InstructionBatches {
                after,
                limit,
                pending_only,
            }),
        ),
        Autoreapprove::ReadChangeEvidence {
            input,
            changes,
            offset,
            limit,
        } => (
            input,
            WorkAction::ReadOnly(ReadOnlyWorkAction::ReadChangeEvidence {
                changes,
                offset,
                limit,
            }),
        ),
        Autoreapprove::ReadSourceRange {
            input,
            change_id,
            side,
            start_line,
            line_count,
            offset,
            limit,
        } => (
            input,
            WorkAction::ReadOnly(ReadOnlyWorkAction::ReadSourceRange {
                change_id,
                side,
                start_line,
                line_count,
                offset,
                limit,
            }),
        ),
        Autoreapprove::RecordInstructionBatch {
            input,
            verdict_path,
        } => {
            let verdict: InstructionBatchVerdict =
                parse_json_path(&verdict_path).map_err(|error| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!("Invalid instruction batch verdict JSON: {error}"),
                    )
                })?;
            (input, WorkAction::RecordInstructionBatch { verdict })
        }
        Autoreapprove::JoinInstructions(input) => (input, WorkAction::JoinInstructions),
        Autoreapprove::Assessment {
            input,
            after,
            limit,
            compact,
        } => (
            input,
            WorkAction::View {
                after,
                limit,
                compact,
            },
        ),
        Autoreapprove::Units {
            input,
            reference,
            after,
            limit,
            compact,
        } => (
            input,
            WorkAction::Units {
                reference,
                after,
                limit,
                compact,
            },
        ),
        Autoreapprove::UnitReadPlan {
            input,
            reference,
            after,
            limit,
        } => (
            input,
            WorkAction::UnitReadPlan {
                reference,
                after,
                limit,
            },
        ),
        Autoreapprove::ReadUnits {
            input,
            reference,
            after,
            count,
            read_token,
        } => (
            input,
            WorkAction::ReadUnits {
                reference,
                after,
                count,
                read_token,
            },
        ),
        Autoreapprove::Checks {
            input,
            after,
            limit,
        } => (input, WorkAction::Checks { after, limit }),
        Autoreapprove::Checkpoint(input) => (input, WorkAction::Checkpoint),
        Autoreapprove::Note {
            input,
            unit_id,
            observations,
            interfaces,
            concern,
            interaction,
            evidence,
            previous_digest,
        } => (
            input,
            WorkAction::Note {
                id: unit_id,
                note: Note {
                    observations,
                    interfaces,
                    concerns: concern,
                    interactions: interaction,
                    evidence,
                },
                previous_digest,
            },
        ),
        Autoreapprove::Resolve {
            input,
            check_id,
            disposition,
            rationale,
            rationale_path,
            evidence,
            previous_digest,
        } => {
            let rationale = choose_text(rationale, rationale_path, "Resolve requires rationale")?;
            (
                input,
                WorkAction::Resolve {
                    id: check_id,
                    judgment: Judgment {
                        disposition,
                        rationale,
                        evidence,
                        concerns: Vec::new(),
                        interactions: Vec::new(),
                    },
                    previous_digest,
                },
            )
        }
        Autoreapprove::Read {
            input,
            reference,
            offset,
            limit,
        } => (
            input,
            WorkAction::Read {
                reference,
                offset,
                limit,
            },
        ),
        Autoreapprove::ReadBatch { input, batch_path } => (
            input,
            WorkAction::ReadBatch {
                request: parse_json_path::<BatchReadRequest>(&batch_path).map_err(|error| {
                    crate::error::caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Malformed evidence batch".to_owned(),
                        error,
                    )
                })?,
            },
        ),
        Autoreapprove::ReadNext {
            input,
            read_token,
            change_id,
        } => (
            input,
            WorkAction::ReadNext {
                read_token,
                changes: change_id,
            },
        ),
        Autoreapprove::Conclude {
            input,
            conclusions_path,
        } => (
            input,
            WorkAction::Conclude {
                request: parse_json_path::<GroupedConclusions>(&conclusions_path)?,
            },
        ),
        Autoreapprove::Synthesize {
            input,
            synthesis_path,
        } => (
            input,
            WorkAction::Synthesize {
                synthesis: parse_json_path::<FinalSynthesis>(&synthesis_path)?,
            },
        ),
        Autoreapprove::JudgeBatch { input, batch_path } => (
            input,
            WorkAction::JudgeBatch {
                request: parse_json_path::<BatchJudgmentRequest>(&batch_path).map_err(|error| {
                    crate::error::caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Malformed judgment batch".to_owned(),
                        error,
                    )
                })?,
            },
        ),
        Autoreapprove::SourceContext {
            input,
            change_id,
            side,
            start_line,
            line_count,
            limit,
        } => (
            input,
            WorkAction::SourceContext {
                request: ContextRequest {
                    change_id,
                    side,
                    start_line,
                    line_count,
                },
                limit,
            },
        ),
        Autoreapprove::SourceContextBatch { input, batch_path } => (
            input,
            WorkAction::SourceContextBatch {
                requests: parse_json_path::<Vec<ContextRequest>>(&batch_path).map_err(|error| {
                    crate::error::caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Malformed source context batch".to_owned(),
                        error,
                    )
                })?,
            },
        ),
        Autoreapprove::Judge {
            input,
            change_id,
            disposition,
            rationale,
            rationale_path,
            evidence,
            concern,
            interaction,
            previous_digest,
        } => {
            let rationale = choose_text(rationale, rationale_path, "Judge requires rationale")?;
            (
                input,
                WorkAction::Judge {
                    id: change_id,
                    previous_digest,
                    judgment: Judgment {
                        disposition,
                        rationale,
                        evidence,
                        concerns: concern,
                        interactions: interaction,
                    },
                },
            )
        }
        Autoreapprove::Complete(input) => (input, WorkAction::Complete),
        Autoreapprove::CompletePartial {
            input,
            change_id,
            rationale,
            rationale_path,
        } => {
            let rationale = choose_text(
                rationale,
                rationale_path,
                "Complete partial requires rationale",
            )?;
            (
                input,
                WorkAction::CompletePartial {
                    change_id,
                    rationale,
                },
            )
        }
        _ => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Not an assessment operation",
            ));
        }
    };
    discovery::work(
        &input.state_path,
        input.pull_request_id,
        action,
        process,
        clock,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn review_result_bytes_sort_nested_dynamic_objects() {
        let value = serde_json::from_str(r#"{"z":[{"z":2,"a":1}],"a":0}"#).unwrap();
        assert_eq!(
            super::render_result(value).unwrap(),
            r#"{"a":0,"z":[{"a":1,"z":2}]}"#
        );
    }
}
