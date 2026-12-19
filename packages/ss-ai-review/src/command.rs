//! Connects named command inputs to complete provider and journal operations.
//!
//! Parsing stays outside the state machine so invalid invocations cannot begin
//! a reservation transaction. Runtime dependencies arrive from the executable.
//! Explicit help overrides keep internal role documentation out of CLI help;
//! the top-level `about` and existing subcommand summaries supply user-facing text.

use std::ffi::OsString;
use std::fs;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::thread;

use clap::error::ErrorKind as ClapErrorKind;
use clap::{Args, Parser, Subcommand};
use ohno::AppError;
use serde::de::DeserializeOwned;
use serde_json::{Value, to_value};

use crate::api::Api;
use crate::assessment::{Disposition, Judgment};
use crate::discovery::{self, DiscoveryInput, ReadOnlyWorkAction, WorkAction};
use crate::error::fail;
use crate::journal::FileJournal;
use crate::publication;
use crate::selection::{self, CheckOutcome, Journal, SelectionMode, State, valid_session};
use crate::target::{Platform, Target, escape};
use crate::transport::Transport;
use crate::{Clock, Http, Process};
use ss_ai_assessment::{
    BatchJudgmentRequest, BatchReadRequest, ContextRequest, FinalSynthesis,
    FocusAreaBatchVerdictInput, GroupedConclusions, Note, SourceSide,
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
    after_help = "Local commands: ss-ai git --help; ss-ai cargo --help; ss-ai context --help; ss-ai workflow --help; ss-ai test-audit --help; ss-ai read-spill --help"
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
    #[command(
        after_help = "Publication commands: ss-ai review publish-overview --help; ss-ai review publish-final-review --help; ss-ai review publish-tracker-items --help"
    )]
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
        /// Optional attribution value.
        #[arg(
            long,
            required_unless_present = "attribution_path",
            conflicts_with = "attribution_path"
        )]
        attribution: Option<String>,
        /// Optional path for attribution path.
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
        /// Optional attribution value.
        #[arg(
            long,
            required_unless_present = "attribution_path",
            conflicts_with = "attribution_path"
        )]
        attribution: Option<String>,
        /// Optional path for attribution path.
        #[arg(
            long,
            required_unless_present = "attribution",
            conflicts_with = "attribution"
        )]
        attribution_path: Option<PathBuf>,
    },
    /// Fetch exact source objects and initialize a bounded assessment assignment.
    Prepare {
        #[command(flatten)]
        input: WorkInput,
        /// Path for focus areas session.
        #[arg(long)]
        focus_areas_session: PathBuf,
    },
    /// Atomically reserve ready focus-area batch attempts and return O(1) assignments.
    AdvanceFocusAreas {
        #[command(flatten)]
        input: WorkInput,
        /// Absolute skill root used to address the worker guide.
        #[arg(long)]
        skill_root: PathBuf,
        /// Absolute ss-ai executable used by the worker.
        #[arg(long)]
        executable: PathBuf,
        /// Maximum concurrent batch attempts, capped by the native safety limit.
        #[arg(long, default_value = "16")]
        max_concurrent: NonZeroUsize,
    },
    /// Read and own one bounded attempt assignment.
    ReadFocusAreaBatch {
        #[command(flatten)]
        input: WorkInput,
        /// Digest copied from the immutable assignment snapshot.
        #[arg(long)]
        snapshot_digest: String,
        /// Stable queue batch identifier.
        #[arg(long)]
        batch_id: String,
        /// Current monotonic attempt identifier.
        #[arg(long)]
        attempt_id: String,
        /// Digest copied from the immutable assignment.
        #[arg(long)]
        assignment_digest: String,
        /// Character offset in the combined document.
        #[arg(long, default_value = "0")]
        offset: usize,
        /// Maximum requested page characters.
        #[arg(long, default_value = "12288")]
        limit: NonZeroUsize,
    },
    /// Read self-authored requests and record a journaled core or attempt receipt.
    ReadSelfAuthoredRequests {
        #[command(flatten)]
        input: WorkInput,
        /// Scope to a batch attempt; all assignment identity arguments are then required.
        #[arg(long)]
        attempt_id: Option<String>,
        /// Digest copied from the immutable assignment snapshot.
        #[arg(long)]
        snapshot_digest: Option<String>,
        /// Stable queue batch identifier copied from the assignment.
        #[arg(long)]
        batch_id: Option<String>,
        /// Digest copied from the immutable assignment.
        #[arg(long)]
        assignment_digest: Option<String>,
        /// Character offset in the complete request document.
        #[arg(long, default_value = "0")]
        offset: usize,
        /// Maximum requested page characters.
        #[arg(long, default_value = "12288")]
        limit: NonZeroUsize,
    },
    /// Retire an attempt after an explicit dispatch or worker outcome.
    ReconcileFocusAreaBatch {
        #[command(flatten)]
        input: WorkInput,
        /// Digest copied from the immutable assignment snapshot.
        #[arg(long)]
        snapshot_digest: String,
        /// Stable queue batch identifier.
        #[arg(long)]
        batch_id: String,
        /// Current monotonic attempt identifier.
        #[arg(long)]
        attempt_id: String,
        /// Digest copied from the immutable assignment.
        #[arg(long)]
        assignment_digest: String,
        /// Reconciliation result.
        #[arg(long, value_parser = ["failed", "uncertain", "abandoned"])]
        outcome: String,
    },
    /// Reserve one assessment worker or focus-area subtask before dispatch.
    StartWorker {
        #[command(flatten)]
        input: WorkInput,
        /// Reserve a sequential focus-area subtask instead of a primary worker slot.
        #[arg(long, requires = "focus_area_id")]
        focus_area_subtask: bool,
        /// Bound focus-area ID for `--focus-area-subtask` reservations.
        #[arg(long, requires = "focus_area_subtask")]
        focus_area_id: Option<String>,
    },
    /// Page bound focus areas and recording status.
    FocusAreas {
        #[command(flatten)]
        input: WorkInput,
        /// After value used by this command.
        #[arg(long, default_value = "0")]
        after: usize,
        /// Limit value used by this command.
        #[arg(long, default_value = "100")]
        limit: NonZeroUsize,
        /// Return only focus areas that have not yet recorded a verdict.
        #[arg(long)]
        pending_only: bool,
    },
    /// Verify and deliver a bounded page of one bound focus-area document.
    ReadFocusArea {
        #[command(flatten)]
        input: WorkInput,
        /// Focus area id value.
        #[arg(long)]
        focus_area_id: String,
        /// Offset value used by this command.
        #[arg(long, default_value = "0")]
        offset: usize,
        /// Limit value used by this command.
        #[arg(long, default_value = "12288")]
        limit: NonZeroUsize,
    },
    /// Read immutable patch and registered context text for selected changes without mutating reads.
    ReadChangeEvidence {
        #[command(flatten)]
        input: WorkInput,
        /// One or more changes values.
        #[arg(long = "change-id")]
        changes: Vec<String>,
        /// Offset value used by this command.
        #[arg(long, default_value = "0")]
        offset: usize,
        /// Limit value used by this command.
        #[arg(long, default_value = "12288")]
        limit: NonZeroUsize,
    },
    /// Read a bounded line range from a captured source side without mutating context state.
    ReadSourceRange {
        #[command(flatten)]
        input: WorkInput,
        /// Change id value.
        #[arg(long)]
        change_id: String,
        /// Side value used by this command.
        #[arg(long)]
        side: SourceSide,
        /// Start line value used by this command.
        #[arg(long)]
        start_line: NonZeroUsize,
        /// Line count value used by this command.
        #[arg(long)]
        line_count: NonZeroUsize,
        /// Offset value used by this command.
        #[arg(long, default_value = "0")]
        offset: usize,
        /// Limit value used by this command.
        #[arg(long, default_value = "12288")]
        limit: NonZeroUsize,
    },
    /// Record one focus-area verdict atomically.
    RecordFocusArea {
        #[command(flatten)]
        input: WorkInput,
        /// Optional path for verdict path.
        #[arg(
            long,
            required_unless_present = "verdict_json",
            conflicts_with = "verdict_json"
        )]
        verdict_path: Option<PathBuf>,
        /// Optional verdict json value.
        #[arg(
            long,
            required_unless_present = "verdict_path",
            conflicts_with = "verdict_path"
        )]
        verdict_json: Option<String>,
    },
    /// Record one complete batch verdict atomically with its attempt binding.
    RecordFocusAreaBatch {
        #[command(flatten)]
        input: WorkInput,
        /// Stable queue batch identifier.
        #[arg(long)]
        batch_id: String,
        /// Current monotonic attempt identifier.
        #[arg(long)]
        attempt_id: String,
        /// Digest copied from the immutable assignment.
        #[arg(long)]
        assignment_digest: String,
        /// Complete batch verdict document.
        #[arg(long)]
        verdict_path: PathBuf,
    },
    /// Page through complete changed-path metadata.
    Assessment {
        #[command(flatten)]
        input: WorkInput,
        /// After value used by this command.
        #[arg(long, default_value = "0")]
        after: usize,
        /// Limit value used by this command.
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
        /// Optional reference value.
        #[arg(long)]
        reference: Option<String>,
        /// After value used by this command.
        #[arg(long, default_value = "0")]
        after: usize,
        /// Limit value used by this command.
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
        /// Reference value.
        #[arg(long)]
        reference: String,
        /// After value used by this command.
        #[arg(long, default_value = "0")]
        after: usize,
        /// Limit value used by this command.
        #[arg(long, default_value = "100")]
        limit: NonZeroUsize,
    },
    /// Deliver one planned window of evidence units.
    ReadUnits {
        #[command(flatten)]
        input: WorkInput,
        /// Reference value.
        #[arg(long)]
        reference: String,
        /// After value used by this command.
        #[arg(long)]
        after: usize,
        /// Count value used by this command.
        #[arg(long)]
        count: NonZeroUsize,
        /// Read token value.
        #[arg(long)]
        read_token: String,
    },
    /// Page recorded concern and interaction references.
    Checks {
        #[command(flatten)]
        input: WorkInput,
        /// After value used by this command.
        #[arg(long, default_value = "0")]
        after: usize,
        /// Limit value used by this command.
        #[arg(long, default_value = "10")]
        limit: NonZeroUsize,
    },
    /// Record unit observations or the discussion aggregate, never approval authority.
    Note {
        #[command(flatten)]
        input: WorkInput,
        /// Unit id value.
        #[arg(long)]
        unit_id: String,
        /// Observations value.
        #[arg(long)]
        observations: String,
        /// Interfaces value.
        #[arg(long)]
        interfaces: String,
        /// One or more concern values.
        #[arg(long)]
        concern: Vec<String>,
        /// One or more interaction values.
        #[arg(long)]
        interaction: Vec<String>,
        /// One or more evidence values.
        #[arg(long, required = true)]
        evidence: Vec<String>,
        /// Optional previous digest value.
        #[arg(long)]
        previous_digest: Option<String>,
    },
    /// Give an evidence-backed disposition to a recorded concern or interaction.
    Resolve {
        #[command(flatten)]
        input: WorkInput,
        /// Check id value.
        #[arg(long)]
        check_id: String,
        /// Disposition value used by this command.
        #[arg(long)]
        disposition: Disposition,
        /// Optional rationale value.
        #[arg(
            long,
            required_unless_present = "rationale_path",
            conflicts_with = "rationale_path"
        )]
        rationale: Option<String>,
        /// Optional path for rationale path.
        #[arg(
            long,
            required_unless_present = "rationale",
            conflicts_with = "rationale"
        )]
        rationale_path: Option<PathBuf>,
        /// One or more evidence values.
        #[arg(long, required = true)]
        evidence: Vec<String>,
        /// Optional previous digest value.
        #[arg(long)]
        previous_digest: Option<String>,
    },
    /// Accept a planned handoff only after newly completed immutable work.
    Checkpoint(WorkInput),
    /// Read contiguous bounded policy, discussion, or changed-source text.
    Read {
        #[command(flatten)]
        input: WorkInput,
        /// Reference value.
        #[arg(long)]
        reference: String,
        /// Offset value used by this command.
        #[arg(long, default_value = "0")]
        offset: usize,
        /// Limit value used by this command.
        #[arg(long, default_value = "4096")]
        limit: NonZeroUsize,
    },
    /// Deliver multiple independently addressable evidence pages atomically.
    ReadBatch {
        #[command(flatten)]
        input: WorkInput,
        /// Path for batch path.
        #[arg(long)]
        batch_path: PathBuf,
    },
    /// Deliver the next native-sized batch of required evidence.
    ReadNext {
        #[command(flatten)]
        input: WorkInput,
        /// Read token value.
        #[arg(long)]
        read_token: String,
        /// One or more change id values.
        #[arg(long)]
        change_id: Vec<String>,
    },
    /// Record concise grouped conclusions with native evidence bookkeeping.
    Conclude {
        #[command(flatten)]
        input: WorkInput,
        /// Path for conclusions path.
        #[arg(long)]
        conclusions_path: PathBuf,
    },
    /// Record the final synthesis and complete atomically after native validation.
    Synthesize {
        #[command(flatten)]
        input: WorkInput,
        /// Path for synthesis path.
        #[arg(long)]
        synthesis_path: PathBuf,
    },
    /// Record multiple changed-path judgments in one conditional transaction.
    JudgeBatch {
        #[command(flatten)]
        input: WorkInput,
        /// Path for batch path.
        #[arg(long)]
        batch_path: PathBuf,
    },
    /// Register required captured-source context and return its first bounded page.
    SourceContext {
        #[command(flatten)]
        input: WorkInput,
        /// Change id value.
        #[arg(long)]
        change_id: String,
        /// Side value used by this command.
        #[arg(long)]
        side: SourceSide,
        /// Start line value used by this command.
        #[arg(long)]
        start_line: NonZeroUsize,
        /// Line count value used by this command.
        #[arg(long)]
        line_count: NonZeroUsize,
        /// Limit value used by this command.
        #[arg(long, default_value = "4096")]
        limit: NonZeroUsize,
    },
    /// Register multiple captured-source ranges before delivering their text.
    SourceContextBatch {
        #[command(flatten)]
        input: WorkInput,
        /// Path for batch path.
        #[arg(long)]
        batch_path: PathBuf,
    },
    /// Record one change judgment, or the cumulative judgment.
    Judge {
        #[command(flatten)]
        input: WorkInput,
        /// Change id value.
        #[arg(long)]
        change_id: String,
        /// Disposition value used by this command.
        #[arg(long)]
        disposition: Disposition,
        /// Optional rationale value.
        #[arg(
            long,
            required_unless_present = "rationale_path",
            conflicts_with = "rationale_path"
        )]
        rationale: Option<String>,
        /// Optional path for rationale path.
        #[arg(
            long,
            required_unless_present = "rationale",
            conflicts_with = "rationale"
        )]
        rationale_path: Option<PathBuf>,
        /// One or more evidence values.
        #[arg(long, required = true)]
        evidence: Vec<String>,
        /// One or more concern values.
        #[arg(long)]
        concern: Vec<String>,
        /// One or more interaction values.
        #[arg(long)]
        interaction: Vec<String>,
        /// Optional previous digest value.
        #[arg(long)]
        previous_digest: Option<String>,
    },
    /// Require exact coverage and freeze the assessment.
    Complete(WorkInput),
    /// Complete a supported significant refusal without claiming full coverage.
    CompletePartial {
        #[command(flatten)]
        input: WorkInput,
        /// Change id value.
        #[arg(long)]
        change_id: String,
        /// Optional rationale value.
        #[arg(
            long,
            required_unless_present = "rationale_path",
            conflicts_with = "rationale_path"
        )]
        rationale: Option<String>,
        /// Optional path for rationale path.
        #[arg(
            long,
            required_unless_present = "rationale",
            conflicts_with = "rationale"
        )]
        rationale_path: Option<PathBuf>,
    },
    /// Enumerate open PRs and persist the shared commit-recency result.
    Discover {
        /// Repository url value.
        #[arg(long)]
        repository_url: String,
        /// Path for state path.
        #[arg(long)]
        state_path: PathBuf,
        /// Path for policy path.
        #[arg(long)]
        policy_path: PathBuf,
        /// Optional tenant value.
        #[arg(long)]
        tenant: Option<String>,
        /// Enables dry run behavior.
        #[arg(long)]
        dry_run: bool,
        // A small first page avoids turning a large repository into unbounded context.
        /// Limit value used by this command.
        #[arg(long, default_value = "10")]
        limit: NonZeroUsize,
    },
    /// Inspect a recent candidate using complete immutable approval evidence.
    Inspect {
        /// Path for state path.
        #[arg(long)]
        state_path: PathBuf,
        /// Pull request id value used by this command.
        #[arg(long)]
        pull_request_id: NonZeroU32,
    },
    /// Reacquire stale evidence before any remote effect, within the retained retry budget.
    Refresh {
        /// Path for state path.
        #[arg(long)]
        state_path: PathBuf,
        /// Pull request id value used by this command.
        #[arg(long)]
        pull_request_id: NonZeroU32,
    },
    /// Read a bounded page of discovery results without provider access.
    Results {
        /// Path for state path.
        #[arg(long)]
        state_path: PathBuf,
        /// Optional after value.
        #[arg(long)]
        after: Option<NonZeroU32>,
        /// Limit value used by this command.
        #[arg(long, default_value = "10")]
        limit: NonZeroUsize,
    },
}

/// Selects the PR entry whose active snapshot from the run journal is used.
#[derive(Debug, Args)]
#[command(about = None, long_about = None)]
struct WorkInput {
    /// Path for state path.
    #[arg(long)]
    state_path: PathBuf,
    /// Pull request id value used by this command.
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
    #[arg(long)]
    repository_url: String,
    /// Identifies the primary session whose claim the journal may manage.
    #[arg(long)]
    session_id: String,
    /// Locates the absolute journal path that protects the entire transaction.
    #[arg(long)]
    state_path: PathBuf,
    /// Supplies caller-approved prose; the workflow appends its ownership marker.
    #[arg(
        long,
        required_unless_present = "claim_message_path",
        conflicts_with = "claim_message_path"
    )]
    claim_message: Option<String>,
    /// Optional path for claim message path.
    #[arg(
        long,
        required_unless_present = "claim_message",
        conflicts_with = "claim_message"
    )]
    claim_message_path: Option<PathBuf>,
    /// Selects the Azure tenant for OAuth without persisting credentials.
    #[arg(long)]
    tenant: Option<String>,
    /// Selects available PRs or PRs already assigned without a submitted review.
    #[arg(long = "selection-mode", value_enum, default_value = "available")]
    mode: SelectionMode,
}

/// Locates an existing selection journal; all other scope parameters are inferred from it.
#[derive(Debug, Args)]
#[command(about = None, long_about = None)]
struct StatePathArgs {
    /// Locates the absolute journal path persisted by `review select`.
    #[arg(long)]
    state_path: PathBuf,
}

/// Locates an existing selection journal for pre-publication verification.
#[derive(Debug, Args)]
#[command(about = None, long_about = None)]
struct CheckArgs {
    /// Locates the absolute journal path persisted by `review select`.
    #[arg(long)]
    state_path: PathBuf,
    /// Allows an active reservation to publish after the pull request closes.
    #[arg(long)]
    publish_to_closed_pull_request: bool,
}

/// Locates an existing selection journal and supplies the final reviewed revision.
#[derive(Debug, Args)]
#[command(about = None, long_about = None)]
struct CompleteArgs {
    /// Locates the absolute journal path persisted by `review select`.
    #[arg(long)]
    state_path: PathBuf,
    /// Supplies the final reviewed revision for a completion transition.
    #[arg(long)]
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
    #[arg(long)]
    url: Option<String>,
    /// Selects routing explicitly, including hosts that cannot be inferred.
    #[arg(long, value_parser = ["gitHub", "azureDevOps"])]
    platform: Option<String>,
    /// Supplies the GitHub owner or Azure organization when no URL is available.
    #[arg(long)]
    organization: Option<String>,
    /// Overrides the Azure project, which GitHub does not use.
    #[arg(long)]
    project: Option<String>,
    /// Overrides the repository instead of inferring it from the current checkout.
    #[arg(long)]
    repository: Option<String>,
    /// Overrides or supplies the positive identifier within the selected service.
    #[arg(long)]
    pull_request_id: Option<NonZeroU32>,
    /// Overrides the Azure collection root, including on-premises deployments.
    #[arg(long)]
    collection_url: Option<String>,
    /// Selects the Azure OAuth tenant for this invocation only.
    #[arg(long)]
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

/// Parses a help or version request without provider dependencies.
pub fn help(arguments: &[OsString]) -> Result<String, AppError> {
    match parse(arguments)? {
        ParsedCommand::Output(output) => Ok(output),
        ParsedCommand::Execute(_) => Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Help generation requires --help or --version",
        )),
    }
}

fn execute(
    arguments: &[OsString],
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
    directory: Option<&Path>,
) -> Result<String, AppError> {
    let cli = match parse(arguments)? {
        ParsedCommand::Execute(cli) => cli,
        ParsedCommand::Output(output) => return Ok(output),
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
            action @ (Autoreapprove::Prepare { .. }
            | Autoreapprove::AdvanceFocusAreas { .. }
            | Autoreapprove::ReadFocusAreaBatch { .. }
            | Autoreapprove::ReadSelfAuthoredRequests { .. }
            | Autoreapprove::ReconcileFocusAreaBatch { .. }
            | Autoreapprove::StartWorker { .. }
            | Autoreapprove::FocusAreas { .. }
            | Autoreapprove::ReadFocusArea { .. }
            | Autoreapprove::ReadChangeEvidence { .. }
            | Autoreapprove::ReadSourceRange { .. }
            | Autoreapprove::RecordFocusArea { .. }
            | Autoreapprove::RecordFocusAreaBatch { .. }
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
    let mut journal = FileJournal::open_existing_parent(state_path, clock)?;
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

/// Separates generated clap output from a parsed provider operation.
enum ParsedCommand {
    /// Operation that requires the caller's injected provider boundaries.
    Execute(Cli),
    /// Complete help or version text generated by clap.
    Output(String),
}

/// Parses the complete command graph without exhausting the caller's stack.
fn parse(arguments: &[OsString]) -> Result<ParsedCommand, AppError> {
    thread::scope(|scope| {
        // Full command help and diagnostics build the large flattened graph.
        // This bound preserves the existing command API without increasing the
        // process main stack for every executable invocation.
        let handle = thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn_scoped(scope, || match Cli::try_parse_from(arguments) {
                Ok(cli) => Ok(ParsedCommand::Execute(cli)),
                Err(error)
                    if matches!(
                        error.kind(),
                        ClapErrorKind::DisplayHelp | ClapErrorKind::DisplayVersion
                    ) =>
                {
                    Ok(ParsedCommand::Output(error.to_string()))
                }
                Err(error) => Err(crate::error::caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid command arguments".to_owned(),
                    error,
                )
                .into()),
            })?;
        handle.join().map_err(|_panic_payload| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Command parsing failed",
            )
        })?
    })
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
            focus_areas_session,
        } => (
            input,
            WorkAction::Prepare {
                focus_areas_session,
            },
        ),
        Autoreapprove::AdvanceFocusAreas {
            input,
            skill_root,
            executable,
            max_concurrent,
        } => (
            input,
            WorkAction::AdvanceFocusAreas {
                skill_root,
                executable,
                max_concurrent,
            },
        ),
        Autoreapprove::ReadFocusAreaBatch {
            input,
            snapshot_digest,
            batch_id,
            attempt_id,
            assignment_digest,
            offset,
            limit,
        } => (
            input,
            WorkAction::ReadFocusAreaBatch {
                snapshot_digest,
                batch_id,
                attempt_id,
                assignment_digest,
                offset,
                limit,
            },
        ),
        Autoreapprove::ReadSelfAuthoredRequests {
            input,
            attempt_id,
            snapshot_digest,
            batch_id,
            assignment_digest,
            offset,
            limit,
        } => (
            input,
            WorkAction::ReadSelfAuthoredRequests {
                attempt_id,
                snapshot_digest,
                batch_id,
                assignment_digest,
                offset,
                limit,
            },
        ),
        Autoreapprove::ReconcileFocusAreaBatch {
            input,
            snapshot_digest,
            batch_id,
            attempt_id,
            assignment_digest,
            outcome,
        } => {
            let outcome = match outcome.as_str() {
                "failed" => crate::focus_areas::FocusAreaBatchReconcileOutcome::Failed,
                "uncertain" => crate::focus_areas::FocusAreaBatchReconcileOutcome::Uncertain,
                "abandoned" => crate::focus_areas::FocusAreaBatchReconcileOutcome::Abandoned,
                _ => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid focus-area batch reconciliation outcome",
                    ));
                }
            };
            (
                input,
                WorkAction::ReconcileFocusAreaBatch {
                    snapshot_digest,
                    batch_id,
                    attempt_id,
                    assignment_digest,
                    outcome,
                },
            )
        }
        Autoreapprove::StartWorker {
            input,
            focus_area_subtask,
            focus_area_id,
        } => {
            if focus_area_subtask
                && focus_area_id
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty())
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Focus-area subtask reservation requires --focus-area-id",
                ));
            }
            if !focus_area_subtask && focus_area_id.is_some() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "--focus-area-id is only valid with --focus-area-subtask",
                ));
            }
            (
                input,
                WorkAction::StartWorker {
                    focus_area_subtask,
                    focus_area_id,
                },
            )
        }
        Autoreapprove::FocusAreas {
            input,
            after,
            limit,
            pending_only,
        } => (
            input,
            WorkAction::ReadOnly(ReadOnlyWorkAction::FocusAreas {
                after,
                limit,
                pending_only,
            }),
        ),
        Autoreapprove::ReadFocusArea {
            input,
            focus_area_id,
            offset,
            limit,
        } => (
            input,
            WorkAction::ReadOnly(ReadOnlyWorkAction::ReadFocusArea {
                focus_area_id,
                offset,
                limit,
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
        Autoreapprove::RecordFocusArea { .. } => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Unowned focus-area verdicts are unsupported; use record-focus-area-batch",
            ));
        }
        Autoreapprove::RecordFocusAreaBatch {
            input,
            batch_id,
            attempt_id,
            assignment_digest,
            verdict_path,
        } => (
            input,
            WorkAction::RecordFocusAreaBatch {
                batch_id,
                attempt_id,
                assignment_digest,
                verdict: parse_json_path::<FocusAreaBatchVerdictInput>(&verdict_path).map_err(
                    |error| {
                        crate::error::caused_by(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Malformed focus-area batch verdict".to_owned(),
                            error,
                        )
                    },
                )?,
            },
        ),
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
                        self_authored_exemptions: Vec::new(),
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
                        self_authored_exemptions: Vec::new(),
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
