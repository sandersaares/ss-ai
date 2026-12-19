//! CLI translation for local review workflow operations.

use std::any::type_name;
use std::ffi::OsString;
use std::fmt::{self, Debug, Formatter};
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf, absolute};
use std::thread;
use std::time::Duration;

use clap::error::ErrorKind as ClapErrorKind;
use clap::{Args, Parser, Subcommand, ValueEnum};
use jiff::Timestamp;
use ohno::AppError;
use serde_json::json;
use ss_ai_review_workflow::focus_area_generation::active_preparation_identity;
use ss_ai_review_workflow::focus_area_map::MapOperation as NativeMapOperation;
use ss_ai_review_workflow::focus_area_source::decode_text;
use ss_ai_review_workflow::{
    anchors, approved, audit, classification_shards, completion, dispatch_ledger, file_inventory,
    findings, focus_area_expansion, focus_area_generation, focus_area_leaf, focus_area_map,
    focus_area_skeleton, focus_area_verify, focus_cache, instruction_sources, learning,
    learning_summary, markdown, markdown_preparation, overview_validation, proactor, report_html,
    report_tools, review_filter, review_work, source_checkout, worker_input, workflow_input,
    workflow_plan,
};
use ss_ai_runtime::{
    Clock, DEFAULT_OUTPUT_BUDGET_BYTES, LockMode, Process, caused_by, emit_bounded_json, fail,
    read_bytes,
};

use crate::validation::require_directory_arg;

/// Caps an atomic advance-review claim at the single-response launch ceiling
/// documented by `skills/ss-review/SKILL.md`.
const MAX_LAUNCH_BATCH: usize = 8;

/// Exposes local workflow operations without provider access.
#[derive(Debug, Parser)]
#[command(name = "ss-ai workflow", about = "Manage local review workflow data")]
struct WorkflowCli {
    #[command(subcommand)]
    command: WorkflowCommand,
}

/// Keeps clap's generated command construction within a bounded stack frame.
#[derive(Debug, Subcommand)]
enum WorkflowCommand {
    /// Validate one strict, semantic P2 workflow input contract.
    ValidateWorkflowInput {
        #[arg(long, value_enum)]
        kind: WorkflowInputKind,
        #[arg(long)]
        path: PathBuf,
    },
    #[command(flatten)]
    Dispatch(Box<DispatchCommand>),
    #[command(flatten)]
    FocusCache(Box<FocusCacheCommand>),
    #[command(flatten)]
    FocusPreparationTransactions(Box<FocusPreparationTransactionsCommand>),
    #[command(flatten)]
    FocusPreparationArtifacts(Box<FocusPreparationArtifactsCommand>),
    #[command(flatten)]
    ReviewSource(Box<ReviewSourceCommand>),
    #[command(flatten)]
    ReviewPreparation(Box<ReviewPreparationCommand>),
    #[command(flatten)]
    ReviewExecution(Box<ReviewExecutionCommand>),
    #[command(flatten)]
    ReviewWriteups(Box<ReviewWriteupsCommand>),
    #[command(flatten)]
    FocusAreaLeaf(Box<FocusAreaLeafCommand>),
    #[command(flatten)]
    WorkerPreparation(Box<WorkerPreparationCommand>),
    #[command(flatten)]
    WorkerUtilities(Box<WorkerUtilitiesCommand>),
    #[command(flatten)]
    Audit(Box<AuditCommand>),
    #[command(flatten)]
    Finding(Box<FindingCommand>),
    #[command(flatten)]
    Report(Box<ReportCommand>),
    #[command(flatten)]
    Proactor(Box<ProactorCommand>),
}

/// Materializes deterministic proactor and autoreapproval envelopes.
#[derive(Debug, Subcommand)]
enum ProactorCommand {
    /// Materialize an ordered multi-repository schedule.
    PrepareRepositorySchedule {
        #[arg(long)]
        output_path: PathBuf,
        #[arg(long = "repository", required = true)]
        repositories: Vec<String>,
        #[arg(long)]
        tenant: Option<String>,
        #[arg(long = "repository-tenant", num_args = 2)]
        repository_tenants: Vec<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        policy_path: Option<PathBuf>,
    },
    /// Derive a delegated review handoff from a confirmed selection journal.
    PrepareProactorHandoff {
        #[arg(long)]
        journal_path: PathBuf,
        #[arg(long)]
        checkout_path: PathBuf,
        #[arg(long)]
        review_state_path: PathBuf,
        #[arg(long)]
        cycle_id: String,
        #[arg(long)]
        claim_message_path: PathBuf,
        #[arg(long, value_enum)]
        selection_mode: SelectionMode,
        #[arg(long, value_enum)]
        loop_mode: LoopMode,
        #[arg(long)]
        loop_instruction_path: Option<PathBuf>,
        #[arg(long)]
        output_path: PathBuf,
    },
    /// Materialize and register one pending user decision.
    PrepareProactorPrompt {
        #[arg(long)]
        handoff_path: PathBuf,
        #[arg(long)]
        decision_id: String,
        #[arg(long)]
        stage: String,
        #[arg(long)]
        presentation_path: PathBuf,
        #[arg(long)]
        question: String,
        #[arg(long = "choice")]
        choices: Vec<String>,
        #[arg(long)]
        allow_freeform: bool,
        #[arg(long)]
        output_path: Option<PathBuf>,
    },
    /// Validate and materialize an external human response.
    RecordProactorResponse {
        #[arg(long)]
        prompt_path: PathBuf,
        #[arg(
            long,
            required_unless_present = "answer_file",
            conflicts_with = "answer_file"
        )]
        answer: Option<String>,
        #[arg(long, required_unless_present = "answer", conflicts_with = "answer")]
        answer_file: Option<PathBuf>,
        #[arg(long)]
        output_path: Option<PathBuf>,
    },
}

/// Selects the repository traversal direction persisted in a handoff.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum SelectionMode {
    Fifo,
    Lifo,
}

impl From<SelectionMode> for proactor::SelectionMode {
    fn from(value: SelectionMode) -> Self {
        match value {
            SelectionMode::Fifo => Self::Fifo,
            SelectionMode::Lifo => Self::Lifo,
        }
    }
}

/// Selects whether a completed proactor cycle may repeat.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum LoopMode {
    Repeat,
    #[value(name = "one-shot", alias = "oneShot")]
    OneShot,
}

impl From<LoopMode> for proactor::LoopMode {
    fn from(value: LoopMode) -> Self {
        match value {
            LoopMode::Repeat => Self::Repeat,
            LoopMode::OneShot => Self::OneShot,
        }
    }
}

/// Selects the native dispatch-ledger orchestration commands.
#[derive(Debug, Subcommand)]
enum DispatchCommand {
    /// Claim and prepare bounded Phase 5 classification assignments.
    PrepareNextClassificationShards {
        #[arg(long)]
        manifest_path: PathBuf,
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        output_directory: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        count: Option<NonZeroUsize>,
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
        #[arg(long)]
        expected_commit: Option<String>,
        #[arg(long)]
        expected_generation: Option<u64>,
    },
    /// Bind one claimed dispatch batch to immutable runtime identities.
    BindDispatch {
        #[arg(long, value_enum)]
        pool: DispatchPoolKind,
        #[arg(long)]
        manifest_path: PathBuf,
        #[arg(long)]
        batch_id: String,
        #[arg(long)]
        receipt_sha256: String,
        #[arg(
            long,
            required_unless_present_all = ["attempt_key", "agent_id"],
            conflicts_with_all = ["attempt_key", "agent_id", "runtime_name"]
        )]
        bindings_path: Option<PathBuf>,
        #[arg(long, required_unless_present = "bindings_path", requires = "agent_id")]
        attempt_key: Option<String>,
        #[arg(
            long,
            required_unless_present = "bindings_path",
            requires = "attempt_key"
        )]
        agent_id: Option<String>,
        #[arg(long, requires_all = ["attempt_key", "agent_id"])]
        runtime_name: Option<String>,
        #[arg(long)]
        runtime_agents_path: Option<PathBuf>,
    },
    /// Resolve one dispatch to a terminal or quarantined state.
    ResolveDispatch {
        #[arg(long, value_enum)]
        pool: DispatchPoolKind,
        #[arg(long)]
        manifest_path: PathBuf,
        #[arg(long)]
        attempt_key: String,
        #[arg(long, value_enum)]
        outcome: DispatchResolveOutcome,
        #[arg(long)]
        agent_id: Option<String>,
    },
    /// Reconcile one bounded dispatch-ledger page.
    ReconcileDispatch {
        #[arg(long, value_enum)]
        pool: DispatchPoolKind,
        #[arg(long)]
        manifest_path: PathBuf,
        #[arg(long)]
        runtime_agents_path: Option<PathBuf>,
        #[arg(long)]
        after: Option<String>,
        #[arg(long)]
        apply: bool,
    },
    /// Validate one dispatch ledger and summarize bounded diagnostics.
    ValidateDispatchLedger {
        #[arg(long, value_enum)]
        pool: DispatchPoolKind,
        #[arg(long)]
        manifest_path: PathBuf,
    },
    /// Advance Phase 2B through deterministic reconciliation and planning.
    AdvanceReview {
        #[arg(long, value_enum)]
        pool: DispatchPoolKind,
        #[arg(long)]
        manifest_path: PathBuf,
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        output_directory: Option<PathBuf>,
        #[arg(long)]
        context_path: Option<PathBuf>,
        #[arg(long)]
        runtime_agents_path: Option<PathBuf>,
        #[arg(long)]
        apply_reconcile: bool,
        #[arg(long)]
        expected_commit: Option<String>,
        #[arg(long)]
        expected_generation: Option<u64>,
        #[arg(long)]
        max_count: Option<NonZeroUsize>,
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
    },
}

/// Selects a reusable native dispatch pool.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum DispatchPoolKind {
    Reviewers,
    FilterGroups,
    Writeups,
    ClassificationShards,
}

impl DispatchPoolKind {
    /// Maps the CLI spelling to the persisted pool contract.
    const fn native(self) -> dispatch_ledger::DispatchPool {
        match self {
            Self::Reviewers => dispatch_ledger::DispatchPool::Reviewers,
            Self::FilterGroups => dispatch_ledger::DispatchPool::FilterGroups,
            Self::Writeups => dispatch_ledger::DispatchPool::Writeups,
            Self::ClassificationShards => dispatch_ledger::DispatchPool::ClassificationShards,
        }
    }
}

/// Selects an externally confirmed dispatch resolution.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum DispatchResolveOutcome {
    Completed,
    Failed,
    Uncertain,
    Abandoned,
}

impl DispatchResolveOutcome {
    /// Maps the user-facing terminal outcome to the persisted state.
    const fn native(self) -> dispatch_ledger::DispatchState {
        match self {
            Self::Completed => dispatch_ledger::DispatchState::Completed,
            Self::Failed => dispatch_ledger::DispatchState::Failed,
            Self::Uncertain => dispatch_ledger::DispatchState::Uncertain,
            Self::Abandoned => dispatch_ledger::DispatchState::Abandoned,
        }
    }
}

/// Routes report rendering and explicit prerequisite setup.
#[derive(Debug, Subcommand)]
enum ReportCommand {
    /// Render a standalone report from canonical Markdown.
    RenderReviewHtml {
        /// Canonical Markdown input document.
        #[arg(long)]
        path: PathBuf,
        /// Output path for the standalone HTML report.
        #[arg(long)]
        output_path: PathBuf,
        /// Existing installed ss-review skill directory.
        #[arg(long)]
        skill_root: PathBuf,
        /// Directory holding installed report tool dependencies.
        #[arg(long)]
        tools_directory: PathBuf,
        /// UTF-8 file containing the report title.
        #[arg(long)]
        title_path: PathBuf,
    },
    /// Check report prerequisites and exercise the renderer when present.
    TestReviewReportTools {
        /// Existing installed ss-review skill directory.
        #[arg(long)]
        skill_root: PathBuf,
        /// Tools directory to probe, created when it does not exist.
        #[arg(long)]
        tools_directory: PathBuf,
    },
    /// Install report prerequisites after the caller obtains consent.
    InstallReviewReportTools {
        /// Existing installed ss-review skill directory.
        #[arg(long)]
        skill_root: PathBuf,
        /// Directory receiving installed report tools.
        #[arg(long)]
        tools_directory: PathBuf,
        /// Install browser operating-system dependencies.
        #[arg(long)]
        install_browser_dependencies: bool,
    },
}

/// Selects focus-area cache and generation transactions.
#[derive(Debug, Subcommand)]
enum FocusCacheCommand {
    /// Restore a complete focus-area set or report a cache miss.
    RestoreFocusAreaCache {
        #[command(flatten)]
        options: CacheArguments,
        /// Enables refresh behavior.
        #[arg(long)]
        refresh: bool,
    },
    /// Begin an isolated preparation bound to the active restore in the session.
    BeginFocusAreaGeneration {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        preparation_identity: String,
    },
    /// Publish the active, verified preparation and its receipt.
    PublishFocusAreaGeneration {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
    },
    /// Save the finalized, validated focus-area set using persisted restore options.
    SaveFocusAreaCache {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Optional clock override used to compute cache freshness; a value in another freshness period can change the cache key.
        #[arg(long)]
        now_utc: Option<Timestamp>,
    },
    /// Validate the complete focus-area artifact set for the active preparation.
    ValidateFocusAreaArtifacts {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
    },
}

/// Selects focus-area preparation transaction operations.
#[derive(Debug, Subcommand)]
enum FocusPreparationTransactionsCommand {
    /// Reopen the active unpublished generation for late referral recovery.
    ReopenFocusAreaExpansion {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Optional generation id value.
        #[arg(long)]
        generation_id: Option<String>,
    },
    /// Maintain the reference-expansion manifest.
    UpdateFocusAreaExpansion {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Operation value used by this command.
        #[arg(long, value_enum)]
        operation: ExpansionOperation,
        /// Optional path for input path.
        #[arg(
            long,
            required_if_eq_any = [
                ("operation", "register"),
                ("operation", "complete"),
                ("operation", "fail")
            ]
        )]
        input_path: Option<PathBuf>,
        /// Optional reference id value.
        #[arg(long)]
        reference_id: Option<String>,
    },
    /// Merge or regroup authored focus-area map contributions.
    UpdateFocusAreaMap {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Operation value used by this command.
        #[arg(long, value_enum)]
        operation: MapOperation,
        /// Optional path for input path.
        #[arg(
            long,
            required_if_eq_any = [
                ("operation", "append"),
                ("operation", "replace")
            ]
        )]
        input_path: Option<PathBuf>,
        /// Optional category id value.
        #[arg(long, required_if_eq("operation", "regroup"))]
        category_id: Option<String>,
        /// Optional new category id value.
        #[arg(long, required_if_eq("operation", "regroup"))]
        new_category_id: Option<String>,
        /// Optional title value.
        #[arg(long, conflicts_with = "title_path")]
        title: Option<String>,
        /// Optional path for title path.
        #[arg(long, conflicts_with = "title")]
        title_path: Option<PathBuf>,
        /// Chapter identities to remove.
        #[arg(long = "chapter-id", required_if_eq("operation", "remove"))]
        chapter_ids: Vec<String>,
        /// Existing chapter identities to remove before a replacement merge.
        #[arg(long = "remove-chapter-id")]
        remove_chapter_ids: Vec<String>,
    },
    /// Validate a partial or complete focus-area map.
    ValidateFocusAreaMap {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Path for map path.
        #[arg(long)]
        map_path: PathBuf,
        /// Enables complete behavior.
        #[arg(long)]
        complete: bool,
    },
}

/// Selects focus-area artifact and instruction snapshot operations.
#[derive(Debug, Subcommand)]
enum FocusPreparationArtifactsCommand {
    /// Generate the deterministic source-chapter skeleton.
    GenerateFocusAreaSkeleton {
        /// Canonical private generation directory.
        #[arg(long)]
        preparation_state: PathBuf,
    },
    /// Publish focus-area documents from a complete map.
    AssembleFocusAreas {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Path for map path.
        #[arg(long)]
        map_path: PathBuf,
    },
    /// Inspect a preparation map or compare its staged rendered artifacts.
    InspectFocusAreaMap {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Path for map path.
        #[arg(long)]
        map_path: PathBuf,
        /// Mode value used by this command.
        #[arg(long, value_enum, default_value_t = InspectMode::Summary)]
        mode: InspectMode,
        /// Optional category id value.
        #[arg(long)]
        category_id: Option<String>,
        /// Optional chapter id value.
        #[arg(long)]
        chapter_id: Option<String>,
        /// Optional after value.
        #[arg(long)]
        after: Option<String>,
        /// Limit value used by this command.
        #[arg(long, default_value = "10")]
        limit: NonZeroUsize,
        /// Enables include text behavior.
        #[arg(long)]
        include_text: bool,
    },
    /// Record or inspect semantic scope verification for a preparation map.
    UpdateFocusAreaVerification {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Path for map path.
        #[arg(long)]
        map_path: PathBuf,
        /// Operation value used by this command.
        #[arg(long, value_enum)]
        operation: VerificationOperation,
        /// Optional generation id value.
        #[arg(long)]
        generation_id: Option<String>,
        /// Optional path for input path.
        #[arg(
            long,
            required_if_eq("operation", "record"),
            help = "Verification input JSON; valid only for --operation record"
        )]
        input_path: Option<PathBuf>,
        /// Optional after value.
        #[arg(long)]
        after: Option<String>,
        /// Limit value used by this command.
        #[arg(long, default_value = "10")]
        limit: NonZeroUsize,
    },
    /// Snapshot built-in and user-configured instruction sources.
    SnapshotInstructions {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Path for skill root.
        #[arg(long)]
        skill_root: PathBuf,
        /// Optional path for repository root.
        #[arg(long)]
        repository_root: Option<PathBuf>,
        /// Path for repository instruction.
        #[arg(long)]
        repository_instruction: Vec<PathBuf>,
        /// Exclude built-in and repository guidance, retaining only configured user instructions.
        #[arg(long)]
        user_instructions_only: bool,
    },
}

/// Selects authoritative source checkout lifecycle operations.
#[derive(Debug, Subcommand)]
enum ReviewSourceCommand {
    /// Prepare or refresh the review's authoritative source root.
    #[command(name = "prepare-source")]
    Prepare {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// External root for coordinator-managed pinned worktrees.
        #[arg(long)]
        worktree_root: Option<PathBuf>,
        /// Kind of authoritative source checkout.
        #[arg(long, value_enum)]
        kind: SourceKind,
        /// Repository used to create a pinned Git worktree.
        #[arg(long)]
        origin_repository_root: Option<PathBuf>,
        /// Existing directory to snapshot as the reviewed source.
        #[arg(long)]
        source_root: Option<PathBuf>,
        /// Commit pinned for reviewed source.
        #[arg(long)]
        commit: Option<String>,
        /// Old commit whose blobs must be prefetched for partial clones.
        #[arg(long)]
        base_commit: Option<String>,
        /// Current head retained with an immutable diff capture.
        #[arg(long)]
        head_commit: Option<String>,
        /// Path to the immutable diff capture.
        #[arg(long)]
        diff_capture_path: Option<PathBuf>,
        /// Reuse a compatible source record when possible.
        #[arg(long)]
        reuse_existing: bool,
        /// Replace the existing source with a new generation.
        #[arg(long)]
        refresh: bool,
    },
    /// Verify the review's authoritative source root and optional identity.
    #[command(name = "verify-source")]
    Verify {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Commit the source must contain.
        #[arg(long)]
        expected_commit: Option<String>,
        /// Generation the source record must represent.
        #[arg(long)]
        expected_generation: Option<u64>,
    },
    /// Retire the review source and remove only its managed worktree.
    #[command(name = "cleanup-source")]
    Cleanup {
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
    },
    /// Remove provably abandoned external managed worktrees.
    #[command(name = "prune-worktrees")]
    PruneWorktrees {
        /// External managed worktree root; defaults to the platform data root.
        #[arg(long)]
        worktree_root: Option<PathBuf>,
    },
}

/// Selects semantic-filter and review-work preparation operations.
#[derive(Debug, Subcommand)]
enum ReviewPreparationCommand {
    /// Build a typed inventory from the verified source.
    BuildFileInventory {
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long, value_enum)]
        mode: InventoryBuildMode,
        #[arg(long)]
        base_commit: Option<String>,
        #[arg(long)]
        head_commit: Option<String>,
        #[arg(long = "include-path")]
        include_paths: Vec<PathBuf>,
        #[arg(long)]
        output_path: Option<PathBuf>,
        #[arg(long)]
        expected_commit: Option<String>,
        #[arg(long)]
        expected_generation: Option<u64>,
        #[arg(long)]
        replace: bool,
    },
    /// Group one validated inventory deterministically.
    GroupFileInventory {
        #[arg(long)]
        inventory_path: PathBuf,
        #[arg(long)]
        output_path: Option<PathBuf>,
        #[arg(long, default_value_t = file_inventory::MAX_GROUP_FILES)]
        max_files: usize,
        #[arg(long, default_value_t = file_inventory::MAX_GROUP_BYTES)]
        max_bytes: u64,
        #[arg(long)]
        replace: bool,
    },
    /// Snapshot inputs and initialize the semantic-filter matrix.
    CreateReviewFilter {
        /// Path for scope path.
        #[arg(long)]
        scope_path: PathBuf,
        /// Path for overview path.
        #[arg(long)]
        overview_path: PathBuf,
        /// Path for inventory path.
        #[arg(long)]
        inventory_path: PathBuf,
        /// Path for file groups path.
        #[arg(long)]
        file_groups_path: PathBuf,
        /// Path for focus area directory.
        #[arg(long)]
        focus_area_directory: Option<PathBuf>,
        /// Path for repository root.
        #[arg(long)]
        repository_root: PathBuf,
        /// Path for output directory.
        #[arg(long)]
        output_directory: PathBuf,
        /// Enables include pre existing behavior.
        #[arg(long)]
        include_pre_existing: bool,
        /// Enables repository instructions behavior.
        #[arg(long)]
        repository_instructions: bool,
        /// Path for session state.
        #[arg(long)]
        session_state: PathBuf,
        /// Optional initial pull-request capture.
        #[arg(long)]
        context_path: Option<PathBuf>,
    },
    /// Persist one assignment-bound semantic-filter decision.
    RecordFilterDecision {
        /// Path for manifest path.
        #[arg(long)]
        manifest_path: PathBuf,
        /// Path for decision path.
        #[arg(long)]
        decision_path: PathBuf,
        /// Optional path for assignment path.
        #[arg(long)]
        assignment_path: Option<PathBuf>,
        /// Enables replace behavior.
        #[arg(long)]
        replace: bool,
        /// Optional group id value.
        #[arg(long)]
        group_id: Option<String>,
    },
    /// Validate every semantic-filter pair and optionally seal the handoff.
    ValidateReviewFilter {
        /// Path for manifest path.
        #[arg(long)]
        manifest_path: PathBuf,
        /// Enables seal behavior.
        #[arg(long)]
        seal: bool,
    },
    /// Inspect durable progress without mutating review workflow state.
    ReviewStatus {
        #[arg(long, value_enum)]
        phase: ReviewStatusPhase,
        #[arg(long)]
        manifest_path: PathBuf,
    },
    /// Validate and publish review inventory or file groups.
    SetReviewInput {
        /// Kind value used by this command.
        #[arg(long)]
        kind: ReviewInputKind,
        /// Path for input path.
        #[arg(long)]
        input_path: PathBuf,
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Enables replace behavior.
        #[arg(long)]
        replace: bool,
    },
    /// Prepare immutable review work and its private journals.
    CreateReviewWork {
        /// Path for filter manifest path.
        #[arg(long)]
        filter_manifest_path: PathBuf,
        /// Path for output directory.
        #[arg(long)]
        output_directory: PathBuf,
        /// Path for artifact directory.
        #[arg(long)]
        artifact_directory: PathBuf,
        /// Max groups per reviewer value used by this command.
        #[arg(long, default_value_t = review_work::DEFAULT_MAX_GROUPS_PER_REVIEWER)]
        max_groups_per_reviewer: NonZeroUsize,
    },
    /// Create or explicitly resume a file-group journal.
    InitializeReviewQueue {
        /// Path for inventory path.
        #[arg(long)]
        inventory_path: PathBuf,
        /// Path for file groups path.
        #[arg(long)]
        file_groups_path: PathBuf,
        /// Path for queue path.
        #[arg(long)]
        queue_path: PathBuf,
        /// Enables resume behavior.
        #[arg(long)]
        resume: bool,
    },
}

/// Selects review journal execution operations.
#[derive(Debug, Subcommand)]
enum ReviewExecutionCommand {
    /// Verify durable artifacts for terminal or explicitly stopped workflow state.
    VerifyComplete {
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long, value_enum)]
        mode: ReviewCompletionMode,
        #[arg(long, value_enum, default_value = "completed")]
        expected_state: ExpectedCompletionState,
        #[arg(long, value_enum)]
        destination: Option<CompletionDestination>,
        #[arg(long)]
        combined_report_path: Option<PathBuf>,
        #[arg(long)]
        pause_reason: Option<String>,
    },
    /// Initialize both reviewer artifacts and claim the next group in one call.
    StartReview {
        /// Path for output directory.
        #[arg(long)]
        output_directory: PathBuf,
        /// Reviewer id value.
        #[arg(long)]
        reviewer_id: String,
        /// Focus area value.
        #[arg(long)]
        focus_area: String,
        /// Path for inventory path.
        #[arg(long)]
        inventory_path: PathBuf,
        /// Path for file groups path.
        #[arg(long)]
        file_groups_path: PathBuf,
        /// Path for queue path.
        #[arg(long)]
        queue_path: PathBuf,
        /// Enables resume behavior.
        #[arg(long)]
        resume: bool,
        #[arg(long)]
        progress_path: Option<PathBuf>,
    },
    /// Dispatch the next focus area or claim a file group.
    NextReviewItem {
        /// Path for queue path.
        #[arg(long)]
        queue_path: PathBuf,
    },
    /// Complete a claimed file group.
    CompleteReviewGroup {
        /// Path for queue path.
        #[arg(long)]
        queue_path: PathBuf,
        /// Group id value.
        #[arg(long)]
        group_id: String,
    },
    /// Record one file assessment.
    SetReviewAssessment {
        /// Path for queue path.
        #[arg(long)]
        queue_path: PathBuf,
        /// Path for inventory path.
        #[arg(long)]
        inventory_path: PathBuf,
        /// Path for file groups path.
        #[arg(long)]
        file_groups_path: PathBuf,
        /// Path for assessment path.
        #[arg(long)]
        assessment_path: PathBuf,
    },
    /// Commit a complete assessment batch and receipt.
    CompleteReviewBatch {
        /// Path for queue path.
        #[arg(long)]
        queue_path: PathBuf,
        /// Path for inventory path.
        #[arg(long)]
        inventory_path: PathBuf,
        /// Path for file groups path.
        #[arg(long)]
        file_groups_path: PathBuf,
        /// Path for artifact path.
        #[arg(long)]
        artifact_path: PathBuf,
        /// Path for batch path.
        #[arg(long)]
        batch_path: PathBuf,
        /// Enables claim next behavior.
        #[arg(long)]
        claim_next: bool,
        /// Enables complete when exhausted behavior.
        #[arg(long, requires = "claim_next")]
        complete_when_exhausted: bool,
        /// Optional validated attempt-local input diagnostics path.
        #[arg(long)]
        diagnostics_path: Option<PathBuf>,
    },
    /// Sign off a reviewer shard whose detection queue is exhausted.
    CompleteReviewDetection {
        /// Path for queue path.
        #[arg(long)]
        queue_path: PathBuf,
        /// Path for inventory path.
        #[arg(long)]
        inventory_path: PathBuf,
        /// Path for file groups path.
        #[arg(long)]
        file_groups_path: PathBuf,
        /// Path for artifact path.
        #[arg(long)]
        artifact_path: PathBuf,
        /// Optional attempt-local input diagnostics path.
        #[arg(long)]
        diagnostics_path: Option<PathBuf>,
    },
}

/// Selects the terminal workflow contract.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum ReviewCompletionMode {
    Ordinary,
    SelfReview,
}

impl ReviewCompletionMode {
    /// Maps the CLI spelling to the durable verification contract.
    const fn native(self) -> completion::ReviewCompletionMode {
        match self {
            Self::Ordinary => completion::ReviewCompletionMode::Ordinary,
            Self::SelfReview => completion::ReviewCompletionMode::SelfReview,
        }
    }
}

/// Selects terminal, paused, or escalated workflow state.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum ExpectedCompletionState {
    Completed,
    Paused,
    Escalated,
}

impl ExpectedCompletionState {
    /// Maps the CLI spelling to the durable state contract.
    const fn native(self) -> completion::ExpectedCompletionState {
        match self {
            Self::Completed => completion::ExpectedCompletionState::Completed,
            Self::Paused => completion::ExpectedCompletionState::Paused,
            Self::Escalated => completion::ExpectedCompletionState::Escalated,
        }
    }
}

/// Selects the ordinary-review terminal publication destination.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum CompletionDestination {
    PullRequest,
    Tracker,
    Markdown,
    NothingToPublish,
}

impl CompletionDestination {
    /// Maps the CLI spelling to the canonical terminal destination.
    const fn native(self) -> completion::CompletionDestination {
        match self {
            Self::PullRequest => completion::CompletionDestination::PullRequest,
            Self::Tracker => completion::CompletionDestination::Tracker,
            Self::Markdown => completion::CompletionDestination::Markdown,
            Self::NothingToPublish => completion::CompletionDestination::NothingToPublish,
        }
    }
}

/// Selects review writeup and coverage operations.
#[derive(Debug, Subcommand)]
enum ReviewWriteupsCommand {
    /// List compact durable writeup metadata.
    ListPendingWriteups {
        /// Optional path for queue path.
        #[arg(
            long,
            required_unless_present = "manifest_path",
            conflicts_with_all = ["manifest_path", "reviewer_id", "cursor"]
        )]
        queue_path: Option<PathBuf>,
        /// Optional path for manifest path.
        #[arg(
            long,
            required_unless_present = "queue_path",
            conflicts_with_all = ["queue_path", "after"]
        )]
        manifest_path: Option<PathBuf>,
        /// One or more reviewer id values.
        #[arg(long, requires = "manifest_path")]
        reviewer_id: Vec<String>,
        /// After value used by this command.
        #[arg(long, default_value_t = 0, conflicts_with = "manifest_path")]
        after: usize,
        /// Optional cursor value.
        #[arg(
            long,
            requires = "manifest_path",
            conflicts_with_all = ["queue_path", "after"]
        )]
        cursor: Option<String>,
        /// Limit value used by this command.
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    /// Read one durable pending assessment.
    GetPendingWriteup {
        /// Path for queue path.
        #[arg(long)]
        queue_path: PathBuf,
        /// Writeup id value.
        #[arg(long)]
        writeup_id: String,
        #[arg(long)]
        staging_path: Option<PathBuf>,
    },
    /// Add or clarify a durable repair writeup.
    EnqueueWriteup {
        /// Path for queue path.
        #[arg(long)]
        queue_path: PathBuf,
        /// Path for artifact path.
        #[arg(long)]
        artifact_path: PathBuf,
        /// Group id value.
        #[arg(long)]
        group_id: String,
        /// Path for assessment path.
        #[arg(long)]
        assessment_path: PathBuf,
        /// Optional writeup id value.
        #[arg(long)]
        writeup_id: Option<String>,
    },
    /// Block a failed reviewer until explicit resume.
    FailReviewWorker {
        /// Path for queue path.
        #[arg(long)]
        queue_path: PathBuf,
        /// Optional reason value.
        #[arg(
            long,
            required_unless_present = "reason_path",
            conflicts_with = "reason_path"
        )]
        reason: Option<String>,
        /// Optional path for reason path.
        #[arg(long, required_unless_present = "reason", conflicts_with = "reason")]
        reason_path: Option<PathBuf>,
        /// Optional immutable runtime attempt that produced the failure.
        #[arg(long, requires_all = ["claims_path", "reviewer_id"])]
        attempt_key: Option<String>,
        /// Coordinator claims queue that authoritatively owns this reviewer.
        #[arg(long, requires = "attempt_key")]
        claims_path: Option<PathBuf>,
        /// Reviewer identity claimed by the coordinator queue.
        #[arg(long, requires = "attempt_key")]
        reviewer_id: Option<String>,
    },
    /// Validate findings and coverage against the immutable manifest.
    ValidateReviewWork {
        /// Path for manifest path.
        #[arg(long)]
        manifest_path: PathBuf,
        /// Path for artifact directory.
        #[arg(long)]
        artifact_directory: PathBuf,
        /// Phase value used by this command.
        #[arg(long, value_enum, default_value = "writeups")]
        phase: ReviewValidationPhase,
    },
    /// List unique focus areas consumed by dispatched reviewer shards.
    ListUsedFocusAreas {
        #[arg(long)]
        manifest_path: PathBuf,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = NonZeroUsize::new(25).expect("The page limit is nonzero"))]
        limit: NonZeroUsize,
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
        #[arg(long)]
        expected_manifest_sha256: Option<String>,
    },
}

/// Isolates focus-area leaf parsing from other worker preparation commands.
///
/// The separate flattened group keeps Clap's generated command builders below
/// the bounded stack used for Linux workflow integration tests.
#[derive(Subcommand)]
enum FocusAreaLeafCommand {
    /// Prepare one immutable Phase 1 leaf assignment.
    PrepareFocusAreaLeaf {
        #[arg(long, value_enum)]
        stage: FocusAreaLeafPreparationStage,
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        reference_id: String,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        output_path: PathBuf,
    },
    /// Validate one immutable Phase 1 leaf assignment.
    ValidateFocusAreaLeaf {
        #[arg(long, value_enum)]
        stage: FocusAreaLeafValidationStage,
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        assignment_path: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
    },
    /// Prepare one immutable batch of Phase 1 leaf assignments.
    PrepareFocusAreaLeafBatch {
        #[arg(long, value_enum)]
        stage: FocusAreaLeafBatchStage,
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        assignment_paths_file: Option<PathBuf>,
        #[arg(long)]
        map_path: Option<PathBuf>,
        #[arg(long)]
        selection_path: Option<PathBuf>,
    },
    /// Materialize a bounded nested-dispatch hand-back request.
    PrepareFocusAreaLeafHandback {
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        batch_manifest_path: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        continuation_gate: Option<String>,
        #[arg(long)]
        blocker: String,
        #[arg(long)]
        output_path: Option<PathBuf>,
    },
    /// Validate a Phase 1 leaf batch and page ready dispatch descriptors.
    ValidateFocusAreaLeafBatch {
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long, required_unless_present = "handback_path")]
        batch_manifest_path: Option<PathBuf>,
        #[arg(long)]
        handback_path: Option<PathBuf>,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        expected_manifest_sha256: Option<String>,
        #[arg(long)]
        after: Option<String>,
        #[arg(long, default_value_t = NonZeroUsize::new(16).expect("The page limit is nonzero"))]
        limit: NonZeroUsize,
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
    },
    /// Record one durable Phase 1 batch ownership transition.
    RecordFocusAreaLeafDispatch {
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        batch_manifest_path: PathBuf,
        #[arg(long)]
        item_id: String,
        #[arg(long, value_enum)]
        operation: FocusAreaLeafDispatchOperation,
        #[arg(long)]
        dispatch_attempt_token: Option<String>,
        #[arg(long)]
        agent_id: Option<String>,
        #[arg(long, value_enum)]
        outcome: Option<FocusAreaLeafDispatchOutcome>,
    },
    /// Reconcile one drained Phase 1 batch and optionally emit continuation.
    ReconcileFocusAreaLeafBatch {
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        batch_manifest_path: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        continuation_output_path: Option<PathBuf>,
    },
}

/// Selects worker assignment preparation operations.
#[derive(Subcommand)]
enum WorkerPreparationCommand {
    /// Prepare immutable categorization assignments from the active skeleton.
    PrepareCategorizationShards {
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        after: Option<usize>,
        #[arg(long, default_value_t = NonZeroUsize::new(16).expect("The page limit is nonzero"))]
        limit: NonZeroUsize,
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
    },
    /// Prepare a paged set of scope-verification assignments.
    PrepareVerificationShards {
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        map_path: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        selection_path: Option<PathBuf>,
        #[arg(long)]
        after: Option<String>,
        #[arg(long, default_value_t = NonZeroUsize::new(16).expect("The page limit is nonzero"))]
        limit: NonZeroUsize,
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
    },
    /// Prepare the whole-map verification finalizer assignment.
    PrepareVerificationFinalizer {
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        map_path: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
    },
    /// Validate a typed Phase 9 proposal presentation.
    ValidateLearningProposals {
        #[arg(long)]
        path: PathBuf,
    },
    /// Validate a typed authority-bound Phase 9 approval plan.
    ValidateLearningPlan {
        #[arg(long)]
        path: PathBuf,
    },
    /// Build an exact user-approved Phase 9 learning plan.
    BuildLearningPlan {
        #[arg(long)]
        proposals_path: PathBuf,
        #[arg(long)]
        output_path: PathBuf,
        #[arg(long = "proposal-id")]
        proposal_ids: Vec<String>,
        #[arg(long)]
        adjustments_path: Option<PathBuf>,
        #[arg(long)]
        replace: bool,
    },
    /// Build the Phase 9 evidence projection.
    LearningSummary {
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        manifest_path: Option<PathBuf>,
        #[arg(long)]
        audit_decisions_path: Option<PathBuf>,
        #[arg(long)]
        audit_feedback_path: Option<PathBuf>,
        #[arg(long)]
        findings_path: Option<PathBuf>,
        #[arg(long)]
        output_path: Option<PathBuf>,
    },
    /// Claim and prepare bounded review assignments in one transaction.
    PrepareNextReviewers {
        /// Validated review-work manifest.
        #[arg(long)]
        manifest_path: PathBuf,
        /// Existing review session-state directory.
        #[arg(long)]
        session_state: PathBuf,
        /// Existing parent directory for bounded reviewer attempts.
        #[arg(long)]
        output_directory: PathBuf,
        /// Existing installed ss-review skill directory.
        #[arg(long)]
        skill_root: PathBuf,
        /// Count value used by this command.
        #[arg(long)]
        count: Option<NonZeroUsize>,
        /// Optional path for context path.
        #[arg(long)]
        context_path: Option<PathBuf>,
        /// Max bytes value used by this command.
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
        #[arg(long)]
        expected_commit: Option<String>,
        #[arg(long)]
        expected_generation: Option<u64>,
    },
    /// Prepare bounded Phase 2C finding-writeup assignments.
    PrepareNextWriteups {
        #[arg(long)]
        manifest_path: PathBuf,
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        output_directory: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        count: NonZeroUsize,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        context_path: Option<PathBuf>,
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
        #[arg(long)]
        expected_commit: Option<String>,
        #[arg(long)]
        expected_generation: Option<u64>,
    },
    /// Claim and prepare bounded semantic-filter assignments in one transaction.
    PrepareNextFilterGroups {
        /// Path for filter manifest path.
        #[arg(long, help = "Validated semantic-filter manifest")]
        filter_manifest_path: PathBuf,
        /// Path for session state.
        #[arg(long, help = "Existing review session-state directory")]
        session_state: PathBuf,
        /// Path for output directory.
        #[arg(long, help = "Existing parent directory for bounded filter attempts")]
        output_directory: PathBuf,
        /// Path for skill root.
        #[arg(long, help = "Existing installed ss-review skill directory")]
        skill_root: PathBuf,
        /// Count value used by this command.
        #[arg(long)]
        count: NonZeroUsize,
        /// Optional path for context path.
        #[arg(long)]
        context_path: Option<PathBuf>,
        /// Max bytes value used by this command.
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
        #[arg(long)]
        expected_commit: Option<String>,
        #[arg(long)]
        expected_generation: Option<u64>,
    },
    /// Prepare explicit Phase 2C finding-writeup assignments.
    PrepareWriteupAssignments {
        #[arg(long)]
        manifest_path: PathBuf,
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        output_directory: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long, required = true)]
        item: Vec<String>,
        #[arg(long)]
        context_path: Option<PathBuf>,
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
        #[arg(long)]
        expected_commit: Option<String>,
        #[arg(long)]
        expected_generation: Option<u64>,
    },
    /// Prepare Phase 3 cluster adjudication assignments.
    PrepareAdjudicatorAssignments {
        #[arg(long)]
        candidates_path: PathBuf,
        #[arg(long, required_unless_present = "manifest_path")]
        reviewer_directory: Option<PathBuf>,
        #[arg(long)]
        session_state: PathBuf,
        #[arg(long)]
        scope_path: Option<PathBuf>,
        #[arg(long)]
        output_directory: PathBuf,
        #[arg(long)]
        skill_root: PathBuf,
        #[arg(long)]
        manifest_path: Option<PathBuf>,
        #[arg(long)]
        context_path: Option<PathBuf>,
        #[arg(long)]
        cluster_index: Vec<usize>,
        #[arg(long)]
        repository_instructions: bool,
        #[arg(long)]
        include_pre_existing: bool,
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
        #[arg(long)]
        expected_commit: Option<String>,
        #[arg(long)]
        expected_generation: Option<u64>,
    },
    #[command(flatten)]
    WorkerAssignment(Box<WorkerAssignmentCommand>),
}

/// Isolates the argument-heavy assignment parser from other worker commands.
///
/// The nested parser keeps Clap's generated command construction below the
/// bounded stack used for Linux workflow integration tests.
#[derive(Subcommand)]
enum WorkerAssignmentCommand {
    /// Prepare a bounded worker assignment from installed skill assets.
    #[command(
        after_help = "--phase review requires --manifest-path and --reviewer-id; writeup also requires --writeup-id. --phase filter requires --filter-manifest-path and --group-id. --phase adjudicate requires --candidates-path and --cluster-index. --skill-root must be an existing installed skill directory. Review resume and filter assignment flags are mutually exclusive."
    )]
    WorkerAssignment {
        /// Worker phase: references, focusAreas, overview, filter, review, writeup, or adjudicate.
        #[arg(long, value_enum, ignore_case = true)]
        phase: WorkerPhase,
        /// Existing session-state directory.
        #[arg(long)]
        session_state: PathBuf,
        /// Scope document; required unless a manifest supplies its exact scope.
        #[arg(long)]
        scope_path: Option<PathBuf>,
        /// Fresh per-attempt output directory where assignment.json is written.
        #[arg(long)]
        output_directory: PathBuf,
        /// Existing installed ss-review skill directory, not the ss-ai executable.
        #[arg(long)]
        skill_root: PathBuf,
        /// Review-work manifest; required for review assignments.
        #[arg(
            long,
            required_if_eq_any = [("phase", "review"), ("phase", "autoApprove"), ("phase", "writeup")],
            conflicts_with_all = ["filter_manifest_path", "group_id"]
        )]
        manifest_path: Option<PathBuf>,
        /// Active-pass manifest binding the selected auto-approval shard.
        #[arg(
            long,
            required_if_eq("phase", "autoApprove"),
            conflicts_with_all = [
                "filter_manifest_path",
                "group_id",
                "reviewer_id",
                "writeup_id",
                "resume"
            ]
        )]
        shard_manifest_path: Option<PathBuf>,
        /// Identifier selecting one shard from the active-pass manifest.
        #[arg(
            long,
            required_if_eq("phase", "autoApprove"),
            requires = "shard_manifest_path",
            conflicts_with_all = [
                "filter_manifest_path",
                "group_id",
                "reviewer_id",
                "writeup_id",
                "resume"
            ]
        )]
        shard_id: Option<String>,
        /// Reviewer identifier; required for review assignments and bound to --manifest-path.
        #[arg(
            long,
            requires = "manifest_path",
            required_if_eq_any = [("phase", "review"), ("phase", "writeup")],
            conflicts_with_all = ["filter_manifest_path", "group_id"]
        )]
        reviewer_id: Option<String>,
        /// Pending finding-writeup identifier; required with --phase writeup.
        #[arg(long, required_if_eq("phase", "writeup"), requires = "manifest_path")]
        writeup_id: Option<String>,
        /// Semantic-filter manifest; required for filter assignments.
        #[arg(
            long,
            required_if_eq("phase", "filter"),
            conflicts_with_all = ["manifest_path", "reviewer_id", "resume"]
        )]
        filter_manifest_path: Option<PathBuf>,
        /// Filter group identifier; required for filter assignments.
        #[arg(
            long,
            requires = "filter_manifest_path",
            required_if_eq("phase", "filter"),
            conflicts_with_all = ["manifest_path", "reviewer_id", "resume"]
        )]
        group_id: Option<String>,
        /// Merge-candidate plan; required for adjudication.
        #[arg(long, required_if_eq("phase", "adjudicate"))]
        candidates_path: Option<PathBuf>,
        /// Zero-based candidate cluster; required for adjudication.
        #[arg(long, required_if_eq("phase", "adjudicate"))]
        cluster_index: Option<usize>,
        /// Directory containing reviewer artifacts for adjudication.
        #[arg(long)]
        reviewer_directory: Option<PathBuf>,
        /// Optional PR capture supplying links and review context.
        #[arg(long)]
        context_path: Option<PathBuf>,
        /// Focus-area continuation state; valid only for the focusAreas phase.
        #[arg(long)]
        continuation_path: Option<PathBuf>,
        /// Resume an existing review assignment; requires its manifest.
        #[arg(
            long,
            requires = "manifest_path",
            conflicts_with_all = ["filter_manifest_path", "group_id"]
        )]
        resume: bool,
        /// Include repository instructions in the generated assignment.
        #[arg(long)]
        repository_instructions: bool,
        /// Authorize pre-existing findings for the generated assignment.
        #[arg(long)]
        include_pre_existing: bool,
        /// Commit the source must contain before assignment creation.
        #[arg(long)]
        expected_commit: Option<String>,
        /// Generation the source record must represent before assignment creation.
        #[arg(long)]
        expected_generation: Option<u64>,
    },
}

/// Selects worker input and rendering operations.
#[derive(Subcommand)]
enum WorkerUtilitiesCommand {
    /// Read one bounded page of an assigned document.
    WorkerDocument {
        /// Path for assignment path.
        #[arg(long)]
        assignment_path: PathBuf,
        /// Optional document id value.
        #[arg(long, required_unless_present = "all")]
        document_id: Option<String>,
        /// Offset value used by this command.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Enables all behavior.
        #[arg(long)]
        all: bool,
        /// Max bytes value used by this command.
        #[arg(long, default_value_t = worker_input::OUTPUT_LIMIT)]
        max_bytes: usize,
    },
    /// Render shared finding prose from a file-based request.
    Render {
        /// Path for request path.
        #[arg(long)]
        request_path: PathBuf,
    },
    /// Render finding files from a file-based request.
    RenderMarkdownFiles {
        /// Path for request path.
        #[arg(long)]
        request_path: PathBuf,
    },
    /// Validate the prepared overview and its captured pull request link.
    ValidateOverview {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Optional path for context path.
        #[arg(long)]
        context_path: Option<PathBuf>,
    },
    /// Render a validated finding artifact or approved set for audit and delivery.
    #[command(
        after_help = "--context-path is valid only with --destination tracker. --overview-path requires --audit-document-path. --policy-decisions-path requires complete policy-only coverage of a consolidated findings.json, before --finding-id filtering, and rejects any human decision history."
    )]
    PrepareMarkdown {
        /// Consolidated findings.json or approved-findings.json input.
        #[arg(long)]
        path: PathBuf,
        /// Directory receiving selected finding Markdown files.
        #[arg(long)]
        output_directory: PathBuf,
        /// Optional path receiving all rendered findings together.
        #[arg(long)]
        combined_path: Option<PathBuf>,
        /// Optional path receiving an audit-oriented aggregate document.
        #[arg(long)]
        audit_document_path: Option<PathBuf>,
        /// Finding ID to select; repeat for multiple IDs.
        #[arg(long)]
        finding_id: Vec<String>,
        /// Rendering destination: pullRequest or tracker.
        #[arg(long, value_enum, ignore_case = true, default_value = "pullRequest")]
        destination: RenderDestination,
        /// PR capture supplying tracker links; valid only with --destination tracker.
        #[arg(long)]
        context_path: Option<PathBuf>,
        /// Policy-only audit-decisions.json for consolidated findings.json, with complete coverage and no human history.
        #[arg(long)]
        policy_decisions_path: Option<PathBuf>,
        /// Overview Markdown prepended to --audit-document-path.
        #[arg(long, requires = "audit_document_path")]
        overview_path: Option<PathBuf>,
    },
    /// Resolve an anchor against captured diff evidence.
    ResolveAnchor {
        /// Path for request path.
        #[arg(long)]
        request_path: PathBuf,
    },
}

/// Selects the phase-specific worker guidance and artifacts.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum WorkerPhase {
    References,
    #[value(name = "focusAreas")]
    FocusAreas,
    #[value(name = "focusAreasStage2")]
    FocusAreasStage2,
    Overview,
    Filter,
    Review,
    #[value(name = "autoApprove")]
    AutoApprove,
    Writeup,
    Adjudicate,
}

impl WorkerPhase {
    /// Returns the canonical persisted spelling consumed by the workflow layer.
    fn name(self) -> &'static str {
        match self {
            Self::References => "references",
            Self::FocusAreas => "focusAreas",
            Self::FocusAreasStage2 => "focusAreasStage2",
            Self::Overview => "overview",
            Self::Filter => "filter",
            Self::Review => "review",
            Self::AutoApprove => "autoApprove",
            Self::Writeup => "writeup",
            Self::Adjudicate => "adjudicate",
        }
    }
}

/// Selects canonical destination formatting for prepared finding Markdown.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum RenderDestination {
    #[value(name = "pullRequest")]
    PullRequest,
    Tracker,
}

impl RenderDestination {
    /// Returns the canonical JSON string accepted by the rendering workflow.
    fn name(self) -> &'static str {
        match self {
            Self::PullRequest => "pullRequest",
            Self::Tracker => "tracker",
        }
    }
}

impl Debug for WorkerPreparationCommand {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let variant = match self {
            Self::PrepareCategorizationShards { .. } => "PrepareCategorizationShards",
            Self::PrepareVerificationShards { .. } => "PrepareVerificationShards",
            Self::PrepareVerificationFinalizer { .. } => "PrepareVerificationFinalizer",
            Self::ValidateLearningProposals { .. } => "ValidateLearningProposals",
            Self::ValidateLearningPlan { .. } => "ValidateLearningPlan",
            Self::BuildLearningPlan { .. } => "BuildLearningPlan",
            Self::LearningSummary { .. } => "LearningSummary",
            Self::PrepareNextReviewers { .. } => "PrepareNextReviewers",
            Self::PrepareNextWriteups { .. } => "PrepareNextWriteups",
            Self::PrepareNextFilterGroups { .. } => "PrepareNextFilterGroups",
            Self::PrepareWriteupAssignments { .. } => "PrepareWriteupAssignments",
            Self::PrepareAdjudicatorAssignments { .. } => "PrepareAdjudicatorAssignments",
            Self::WorkerAssignment(_) => "WorkerAssignment",
        };
        let mut debug = f.debug_struct(type_name::<Self>());
        debug.field("variant", &variant);
        debug.finish_non_exhaustive()
    }
}

impl Debug for WorkerAssignmentCommand {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let Self::WorkerAssignment { phase, .. } = self;
        f.debug_struct(type_name::<Self>())
            .field("variant", &"WorkerAssignment")
            .field("phase", phase)
            .finish_non_exhaustive()
    }
}

impl Debug for FocusAreaLeafCommand {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let variant = match self {
            Self::PrepareFocusAreaLeaf { .. } => "PrepareFocusAreaLeaf",
            Self::ValidateFocusAreaLeaf { .. } => "ValidateFocusAreaLeaf",
            Self::PrepareFocusAreaLeafBatch { .. } => "PrepareFocusAreaLeafBatch",
            Self::PrepareFocusAreaLeafHandback { .. } => "PrepareFocusAreaLeafHandback",
            Self::ValidateFocusAreaLeafBatch { .. } => "ValidateFocusAreaLeafBatch",
            Self::RecordFocusAreaLeafDispatch { .. } => "RecordFocusAreaLeafDispatch",
            Self::ReconcileFocusAreaLeafBatch { .. } => "ReconcileFocusAreaLeafBatch",
        };
        let mut debug = f.debug_struct(type_name::<Self>());
        debug.field("variant", &variant);
        debug.finish_non_exhaustive()
    }
}

/// Selects the leaf preparer supported by `prepare-focus-area-leaf`.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum FocusAreaLeafPreparationStage {
    /// Expand one registered reference.
    ReferenceExpansion,
}

/// Selects the leaf validator supported by `validate-focus-area-leaf`.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum FocusAreaLeafValidationStage {
    /// Validate a source-bound reference-expansion assignment.
    ReferenceExpansion,
    /// Validate frozen chapter categorization inputs.
    ChapterCategorization,
}

/// Selects a Phase 1 batch stage.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum FocusAreaLeafBatchStage {
    /// Prepare registered reference expansion assignments.
    ReferenceExpansion,
    /// Prepare disjoint source chapter categorization assignments.
    ChapterCategorization,
    /// Prepare category-partition verification assignments.
    ScopeVerificationShard,
    /// Prepare the one-item whole-map finalizer assignment.
    ScopeVerificationFinalizer,
}

impl FocusAreaLeafBatchStage {
    /// Returns the native stage used by the workflow implementation.
    fn native(self) -> focus_area_leaf::FocusAreaLeafBatchStage {
        match self {
            Self::ReferenceExpansion => {
                focus_area_leaf::FocusAreaLeafBatchStage::ReferenceExpansion
            }
            Self::ChapterCategorization => {
                focus_area_leaf::FocusAreaLeafBatchStage::ChapterCategorization
            }
            Self::ScopeVerificationShard => {
                focus_area_leaf::FocusAreaLeafBatchStage::ScopeVerificationShard
            }
            Self::ScopeVerificationFinalizer => {
                focus_area_leaf::FocusAreaLeafBatchStage::ScopeVerificationFinalizer
            }
        }
    }
}

/// Selects a durable batch ownership transition.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum FocusAreaLeafDispatchOperation {
    /// Claim one pending or retryable failed item.
    Intent,
    /// Bind a launched item to its agent identity.
    Acknowledge,
    /// Preserve ownership capacity after an ambiguous launch.
    Uncertain,
    /// Resolve active or uncertain ownership.
    Resolve,
}

impl FocusAreaLeafDispatchOperation {
    /// Returns the stable command protocol spelling.
    fn name(self) -> &'static str {
        match self {
            Self::Intent => "intent",
            Self::Acknowledge => "acknowledge",
            Self::Uncertain => "uncertain",
            Self::Resolve => "resolve",
        }
    }
}

/// Selects the terminal result of a resolved ownership attempt.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum FocusAreaLeafDispatchOutcome {
    /// The leaf completed its ownership attempt.
    Completed,
    /// The leaf attempt failed.
    Failed,
}

impl FocusAreaLeafDispatchOutcome {
    /// Returns the stable command protocol spelling.
    fn name(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

impl Debug for WorkerUtilitiesCommand {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let variant = match self {
            Self::WorkerDocument { .. } => "WorkerDocument",
            Self::Render { .. } => "Render",
            Self::RenderMarkdownFiles { .. } => "RenderMarkdownFiles",
            Self::ValidateOverview { .. } => "ValidateOverview",
            Self::PrepareMarkdown { .. } => "PrepareMarkdown",
            Self::ResolveAnchor { .. } => "ResolveAnchor",
        };
        let mut debug = f.debug_struct(type_name::<Self>());
        debug.field("variant", &variant);
        debug.finish_non_exhaustive()
    }
}

/// Selects audit and approved-set operations.
#[derive(Subcommand)]
enum AuditCommand {
    /// Append an audit decision or decision batch.
    #[command(
        after_help = "--audit-feedback-path requires exactly one individual decision from --item-path or a single-item --plan-path, with no inline feedback. It cannot be combined with --policy-classification.\n\n--shard-manifest-path requires --shard-id, --policy-classification, and --plan-path, and conflicts with --item-path and --audit-feedback-path."
    )]
    AuditAddDecisions {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Optional path for plan path.
        #[arg(
            long,
            required_unless_present = "item_path",
            conflicts_with = "item_path"
        )]
        plan_path: Option<PathBuf>,
        /// Optional path for item path.
        #[arg(
            long,
            required_unless_present = "plan_path",
            conflicts_with = "plan_path"
        )]
        item_path: Option<PathBuf>,
        /// Human audit-feedback.json log; requires one decision with no inline feedback and conflicts with policy classification.
        #[arg(long, conflicts_with = "policy_classification")]
        audit_feedback_path: Option<PathBuf>,
        /// Record only auto-approved or needs-audit policy decisions, never human verdicts.
        #[arg(long)]
        policy_classification: bool,
        /// Recorded utc value.
        #[arg(long)]
        recorded_utc: String,
        /// Active-pass manifest that binds one staged shard decision plan.
        #[arg(
            long,
            requires = "shard_id",
            requires = "policy_classification",
            requires = "plan_path",
            conflicts_with = "item_path",
            conflicts_with = "audit_feedback_path"
        )]
        shard_manifest_path: Option<PathBuf>,
        /// Identifier selecting one shard from the supplied manifest.
        #[arg(long, requires = "shard_manifest_path")]
        shard_id: Option<String>,
        /// Accept a non-empty valid subset from a confirmed stopped worker.
        #[arg(long, requires = "shard_manifest_path")]
        allow_partial_subset: bool,
    },
    /// Prepare immutable bounded work items for policy classification.
    AuditPrepareClassificationShards {
        /// Session directory owning review-source authority.
        #[arg(long)]
        session_state: PathBuf,
        /// Consolidated finding artifact to partition.
        #[arg(long)]
        artifact_path: PathBuf,
        /// Decision journal used to exclude already-classified findings.
        #[arg(long)]
        decisions_path: PathBuf,
        /// Immutable Phase 2 review-work manifest.
        #[arg(long)]
        manifest_path: PathBuf,
        /// Active immutable review scope snapshot.
        #[arg(long)]
        scope_path: PathBuf,
        /// Optional checked pull-request capture included in the pass bindings.
        #[arg(long)]
        context_path: Option<PathBuf>,
        /// Directory that receives the active-pass record and pass directories.
        #[arg(long)]
        output_directory: PathBuf,
        /// Maximum finding count assigned to one shard.
        #[arg(long, default_value = "20")]
        max_items: NonZeroUsize,
        /// Target serialized byte limit for one shard payload.
        #[arg(long, default_value = "65536")]
        max_bytes: NonZeroUsize,
    },
    /// Poll the next finding requiring policy classification.
    AuditPollClassification {
        /// Path for artifact path.
        #[arg(long)]
        artifact_path: PathBuf,
        /// Path for decisions path.
        #[arg(long)]
        decisions_path: PathBuf,
    },
    /// Append verbatim human feedback.
    AuditAddFeedback {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Path for findings path.
        #[arg(long)]
        findings_path: PathBuf,
        /// Response id value.
        #[arg(long)]
        response_id: String,
        /// Finding id value.
        #[arg(long)]
        finding_id: String,
        /// Path for text path.
        #[arg(long)]
        text_path: PathBuf,
    },
    /// Read human feedback for a finding.
    AuditGetFeedback {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Finding id value.
        #[arg(long)]
        finding_id: String,
    },
    /// Check a merge decision against its pull request and source.
    AuditTestMergeApproval {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Pull request url value.
        #[arg(long)]
        pull_request_url: String,
        /// Source commit value.
        #[arg(long)]
        source_commit: String,
    },
    /// Record or carry forward a merge decision.
    AuditSetMergeApproval {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Path for context path.
        #[arg(long)]
        context_path: PathBuf,
        /// Enables approve behavior.
        #[arg(long, conflicts_with = "carry_forward")]
        approve: bool,
        /// Enables carry forward behavior.
        #[arg(long, conflicts_with = "approve", requires = "previous_context_path")]
        carry_forward: bool,
        /// Optional path for previous context path.
        #[arg(long, requires = "carry_forward")]
        previous_context_path: Option<PathBuf>,
    },
    /// Record a merge decision using already loaded capture values.
    AuditSetMergeApprovalValues {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Path for context path.
        #[arg(long)]
        context_path: PathBuf,
        /// Enables approve behavior.
        #[arg(long, conflicts_with = "carry_forward")]
        approve: bool,
        /// Enables carry forward behavior.
        #[arg(long, conflicts_with = "approve", requires = "previous_context_path")]
        carry_forward: bool,
        /// Optional path for previous context path.
        #[arg(long, requires = "carry_forward")]
        previous_context_path: Option<PathBuf>,
    },
    /// Build or validate an approved finding set.
    Approved {
        #[command(subcommand)]
        command: ApprovedCommand,
    },
}

/// Selects plan and finding artifact operations.
#[derive(Subcommand)]
enum FindingCommand {
    /// Create an empty workflow plan.
    PlanInitialize {
        /// Kind value used by this command.
        #[arg(long, value_enum)]
        kind: PlanKind,
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
    },
    /// Record a validated workflow plan item.
    PlanAppend {
        /// Kind value used by this command.
        #[arg(long, value_enum)]
        kind: PlanKind,
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Path for item path.
        #[arg(long)]
        item_path: PathBuf,
        /// Optional replace index value.
        #[arg(long)]
        replace_index: Option<usize>,
    },
    /// Validate and atomically publish a complete workflow plan.
    #[command(
        after_help = "--shard-manifest-path requires --shard-id. --allow-partial-subset is valid only with both shard arguments and permits a non-empty valid subset."
    )]
    PlanWrite {
        /// Workflow plan kind to validate and publish.
        #[arg(long, value_enum)]
        kind: PlanKind,
        /// Destination for the atomically published plan.
        #[arg(long)]
        path: PathBuf,
        /// Complete draft plan to validate before publication.
        #[arg(long)]
        draft_path: PathBuf,
        /// Active-pass manifest that binds the plan to one shard.
        #[arg(long, requires = "shard_id")]
        shard_manifest_path: Option<PathBuf>,
        /// Identifier selecting the shard covered by the draft.
        #[arg(long, requires = "shard_manifest_path")]
        shard_id: Option<String>,
        /// Accept a non-empty valid subset from a confirmed stopped worker.
        #[arg(long, requires = "shard_manifest_path")]
        allow_partial_subset: bool,
    },
    /// Create or resume a reviewer's finding artifact.
    InitializeFinding {
        /// Path for output directory.
        #[arg(long)]
        output_directory: PathBuf,
        /// Reviewer id value.
        #[arg(long)]
        reviewer_id: String,
        /// Focus area value.
        #[arg(long)]
        focus_area: String,
        /// Enables force behavior.
        #[arg(long)]
        force: bool,
        /// Enables resume behavior.
        #[arg(long, requires = "queue_path")]
        resume: bool,
        /// Optional path for queue path.
        #[arg(long)]
        queue_path: Option<PathBuf>,
    },
    /// Add authored finding content to an artifact.
    AddFinding {
        /// Path for artifact path.
        #[arg(long)]
        artifact_path: PathBuf,
        /// Path for finding path.
        #[arg(long)]
        finding_path: PathBuf,
        /// Optional path for context path.
        #[arg(long)]
        context_path: Option<PathBuf>,
        /// Finding origin: authored review origin recorded in the artifact.
        #[arg(long)]
        origin: String,
        /// One or more source id values.
        #[arg(long)]
        source_id: Vec<String>,
        /// Optional path for queue path.
        #[arg(long, requires = "writeup_id")]
        queue_path: Option<PathBuf>,
        /// Optional writeup id value.
        #[arg(long, requires = "queue_path")]
        writeup_id: Option<String>,
        /// Optional attempt-local input diagnostics path.
        #[arg(long, requires = "writeup_id")]
        diagnostics_path: Option<PathBuf>,
    },
    /// Validate candidate clusters against a finding index.
    ValidateCandidates {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Path for index path.
        #[arg(long)]
        index_path: PathBuf,
    },
    /// Read one or more candidate clusters or explicit persisted finding IDs.
    ReadClusterFindings {
        #[arg(long)]
        reviewer_directory: PathBuf,
        #[arg(long, requires = "cluster_indices", conflicts_with = "finding_id")]
        candidates_path: Option<PathBuf>,
        #[arg(
            long = "cluster-index",
            visible_alias = "cluster-indices",
            value_delimiter = ',',
            requires = "candidates_path",
            conflicts_with = "finding_id"
        )]
        cluster_indices: Vec<usize>,
        #[arg(
            long,
            required_unless_present = "candidates_path",
            conflicts_with_all = ["candidates_path", "cluster_indices"]
        )]
        finding_id: Vec<String>,
    },
    /// Validate artifacts against explicitly named reviewers.
    ValidateFindings {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// One or more reviewer id values.
        #[arg(long)]
        reviewer_id: Vec<String>,
        /// Enables fail on invalid behavior.
        #[arg(long)]
        fail_on_invalid: bool,
    },
    /// Build an index of all reviewer findings.
    FindingIndex {
        /// Path for reviewer directory.
        #[arg(long)]
        reviewer_directory: PathBuf,
        /// Path for output path.
        #[arg(long)]
        output_path: PathBuf,
        /// Optional path for manifest path.
        #[arg(long)]
        manifest_path: Option<PathBuf>,
    },
    /// Consolidate reviewer findings with complete merge adjudication.
    ConsolidateFindings {
        /// Path for reviewer directory.
        #[arg(long)]
        reviewer_directory: PathBuf,
        /// Path for output path.
        #[arg(long)]
        output_path: PathBuf,
        /// Path for candidates path.
        #[arg(long)]
        candidates_path: PathBuf,
        /// Path for plan path.
        #[arg(long)]
        plan_path: PathBuf,
        /// Optional path for manifest path.
        #[arg(long)]
        manifest_path: Option<PathBuf>,
        /// Optional PR capture validating final follow-up destinations.
        #[arg(long)]
        context_path: Option<PathBuf>,
    },
    /// Ingest independent adjudicator drafts and buffer component conflicts.
    IngestAdjudicatorDrafts {
        #[arg(long)]
        candidates_path: PathBuf,
        #[arg(long)]
        plan_path: PathBuf,
        #[arg(long)]
        pending_reconciliation_path: PathBuf,
        #[arg(long, required = true)]
        draft_path: Vec<PathBuf>,
        #[arg(long)]
        allow_reconciled: bool,
    },
    /// Apply a single update or a validated update plan.
    UpdateFinding {
        /// Path for artifact path.
        #[arg(long)]
        artifact_path: PathBuf,
        /// Optional finding id value.
        #[arg(
            long,
            required_unless_present = "plan_path",
            conflicts_with = "plan_path",
            requires = "finding_path"
        )]
        finding_id: Option<String>,
        /// Optional path for finding path.
        #[arg(long, requires = "finding_id", conflicts_with = "plan_path")]
        finding_path: Option<PathBuf>,
        /// Optional path for plan path.
        #[arg(long, conflicts_with_all = ["finding_id", "finding_path"])]
        plan_path: Option<PathBuf>,
    },
    /// Remove findings using a validated plan with authored reasons.
    RemoveFinding {
        /// Path for artifact path.
        #[arg(long)]
        artifact_path: PathBuf,
        /// Path for plan path.
        #[arg(long)]
        plan_path: PathBuf,
        /// Now utc value used by this command.
        #[arg(long)]
        now_utc: Timestamp,
    },
    /// Page compact removal history from a consolidated artifact.
    ListRemovedFindings {
        #[arg(long)]
        artifact_path: PathBuf,
        #[arg(long)]
        index_path: Option<PathBuf>,
        #[arg(long, default_value_t = 0)]
        after: usize,
        #[arg(long, default_value = "50")]
        limit: NonZeroUsize,
    },
}

/// Inputs shared by focus-area cache transactions.
#[derive(Debug, Args)]
struct CacheArguments {
    /// Path for session state.
    #[arg(long)]
    session_state: PathBuf,
    /// Path for input directory.
    #[arg(long)]
    input_directory: PathBuf,
    /// Path for skill root.
    #[arg(long)]
    skill_root: PathBuf,
    /// Path for recipe path.
    #[arg(long)]
    recipe_path: PathBuf,
    /// Path for cache directory.
    #[arg(long)]
    cache_directory: PathBuf,
    /// Generator profile value.
    #[arg(long)]
    generator_profile: String,
    /// Freshness days value used by this command.
    #[arg(long)]
    freshness_days: u32,
    /// Optional now utc value.
    #[arg(long)]
    now_utc: Option<Timestamp>,
}

/// Keeps an explicitly supplied time fixed while retaining the caller's wait policy.
struct CacheClock<'a> {
    base: &'a dyn Clock,
    now: Option<Timestamp>,
}

impl Clock for CacheClock<'_> {
    fn now(&self) -> Timestamp {
        self.now.unwrap_or_else(|| self.base.now())
    }

    fn wait(&self, duration: Duration) -> Result<(), AppError> {
        self.base.wait(duration)
    }
}

/// Resolves all filesystem inputs once before the focus-area cache restore transaction.
fn run_focus_cache_restore(
    args: CacheArguments,
    refresh: bool,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let session = absolute(args.session_state)?;
    let input = absolute(args.input_directory)?;
    let skill = absolute(args.skill_root)?;
    let recipe = absolute(args.recipe_path)?;
    let cache = absolute(args.cache_directory)?;
    let options = focus_cache::CacheOptions {
        session: &session,
        input_directory: &input,
        skill_root: &skill,
        recipe: &recipe,
        cache_directory: &cache,
        generator_profile: &args.generator_profile,
        freshness_days: args.freshness_days,
    };
    let clock = CacheClock {
        base: clock,
        now: args.now_utc,
    };
    let result = focus_cache::restore_active(&options, refresh, &clock)?;
    Ok(serde_json::to_string(&result)?)
}

/// Selects a complete approved-set operation.
#[derive(Debug, Subcommand)]
enum ApprovedCommand {
    /// Build the current approved projection.
    Build {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Path for decisions path.
        #[arg(long)]
        decisions_path: PathBuf,
        /// Path for output path.
        #[arg(long)]
        output_path: PathBuf,
        /// Optional path for context path.
        #[arg(long)]
        context_path: Option<PathBuf>,
        /// Optional path for repository path.
        #[arg(long, requires = "context_path")]
        repository_path: Option<PathBuf>,
    },
    /// Validate a projection against its capture.
    Check {
        /// Path for path.
        #[arg(long)]
        path: PathBuf,
        /// Optional path for context path.
        #[arg(long)]
        context_path: Option<PathBuf>,
    },
    /// Validate already loaded projection and capture values.
    CheckRequest {
        /// Path for request path.
        #[arg(long)]
        request_path: PathBuf,
    },
}

impl Debug for AuditCommand {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct(type_name::<Self>());
        match self {
            Self::AuditAddDecisions {
                path,
                plan_path,
                item_path,
                audit_feedback_path,
                policy_classification,
                recorded_utc,
                shard_manifest_path,
                shard_id,
                allow_partial_subset,
            } => {
                debug
                    .field("operation", &"AuditAddDecisions")
                    .field("path", path)
                    .field("plan_path", plan_path)
                    .field("item_path", item_path)
                    .field("audit_feedback_path", audit_feedback_path)
                    .field("policy_classification", policy_classification)
                    .field("recorded_utc", recorded_utc)
                    .field("shard_manifest_path", shard_manifest_path)
                    .field("shard_id", shard_id)
                    .field("allow_partial_subset", allow_partial_subset);
            }
            Self::AuditPrepareClassificationShards {
                session_state,
                artifact_path,
                decisions_path,
                manifest_path,
                scope_path,
                context_path,
                output_directory,
                max_items,
                max_bytes,
            } => {
                debug
                    .field("operation", &"AuditPrepareClassificationShards")
                    .field("session_state", session_state)
                    .field("artifact_path", artifact_path)
                    .field("decisions_path", decisions_path)
                    .field("manifest_path", manifest_path)
                    .field("scope_path", scope_path)
                    .field("context_path", context_path)
                    .field("output_directory", output_directory)
                    .field("max_items", max_items)
                    .field("max_bytes", max_bytes);
            }
            Self::AuditPollClassification {
                artifact_path,
                decisions_path,
            } => {
                debug
                    .field("operation", &"AuditPollClassification")
                    .field("artifact_path", artifact_path)
                    .field("decisions_path", decisions_path);
            }
            Self::AuditAddFeedback {
                path,
                findings_path,
                response_id,
                finding_id,
                text_path,
            } => {
                debug
                    .field("operation", &"AuditAddFeedback")
                    .field("path", path)
                    .field("findings_path", findings_path)
                    .field("response_id", response_id)
                    .field("finding_id", finding_id)
                    .field("text_path", text_path);
            }
            Self::AuditGetFeedback { path, finding_id } => {
                debug
                    .field("operation", &"AuditGetFeedback")
                    .field("path", path)
                    .field("finding_id", finding_id);
            }
            Self::AuditTestMergeApproval {
                path,
                pull_request_url,
                source_commit,
            } => {
                debug
                    .field("operation", &"AuditTestMergeApproval")
                    .field("path", path)
                    .field("pull_request_url", pull_request_url)
                    .field("source_commit", source_commit);
            }
            Self::AuditSetMergeApproval {
                path,
                context_path,
                approve,
                carry_forward,
                previous_context_path,
            } => {
                debug
                    .field("operation", &"AuditSetMergeApproval")
                    .field("path", path)
                    .field("context_path", context_path)
                    .field("approve", approve)
                    .field("carry_forward", carry_forward)
                    .field("previous_context_path", previous_context_path);
            }
            Self::AuditSetMergeApprovalValues {
                path,
                context_path,
                approve,
                carry_forward,
                previous_context_path,
            } => {
                debug
                    .field("operation", &"AuditSetMergeApprovalValues")
                    .field("path", path)
                    .field("context_path", context_path)
                    .field("approve", approve)
                    .field("carry_forward", carry_forward)
                    .field("previous_context_path", previous_context_path);
            }
            Self::Approved { command } => {
                debug
                    .field("operation", &"Approved")
                    .field("command", command);
            }
        }
        debug.finish()
    }
}

impl Debug for FindingCommand {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct(type_name::<Self>());
        match self {
            Self::PlanInitialize { kind, path } => {
                debug
                    .field("operation", &"PlanInitialize")
                    .field("kind", kind)
                    .field("path", path);
            }
            Self::PlanAppend {
                kind,
                path,
                item_path,
                replace_index,
            } => {
                debug
                    .field("operation", &"PlanAppend")
                    .field("kind", kind)
                    .field("path", path)
                    .field("item_path", item_path)
                    .field("replace_index", replace_index);
            }
            Self::PlanWrite {
                kind,
                path,
                draft_path,
                shard_manifest_path,
                shard_id,
                allow_partial_subset,
            } => {
                debug
                    .field("operation", &"PlanWrite")
                    .field("kind", kind)
                    .field("path", path)
                    .field("draft_path", draft_path)
                    .field("shard_manifest_path", shard_manifest_path)
                    .field("shard_id", shard_id)
                    .field("allow_partial_subset", allow_partial_subset);
            }
            Self::InitializeFinding {
                output_directory,
                reviewer_id,
                focus_area,
                force,
                resume,
                queue_path,
            } => {
                debug
                    .field("operation", &"InitializeFinding")
                    .field("output_directory", output_directory)
                    .field("reviewer_id", reviewer_id)
                    .field("focus_area", focus_area)
                    .field("force", force)
                    .field("resume", resume)
                    .field("queue_path", queue_path);
            }
            Self::AddFinding {
                artifact_path,
                finding_path,
                context_path,
                origin,
                source_id,
                ..
            } => {
                debug
                    .field("operation", &"AddFinding")
                    .field("artifact_path", artifact_path)
                    .field("finding_path", finding_path)
                    .field("context_path", context_path)
                    .field("origin", origin)
                    .field("source_id_count", &source_id.len());
            }
            Self::ValidateCandidates { path, index_path } => {
                debug
                    .field("operation", &"ValidateCandidates")
                    .field("path", path)
                    .field("index_path", index_path);
            }
            Self::ReadClusterFindings {
                reviewer_directory,
                cluster_indices,
                finding_id,
                ..
            } => {
                debug
                    .field("operation", &"ReadClusterFindings")
                    .field("reviewer_directory", reviewer_directory)
                    .field("cluster_indices", cluster_indices)
                    .field("finding_id_count", &finding_id.len());
            }
            Self::ValidateFindings {
                path,
                reviewer_id,
                fail_on_invalid,
            } => {
                debug
                    .field("operation", &"ValidateFindings")
                    .field("path", path)
                    .field("reviewer_id_count", &reviewer_id.len())
                    .field("fail_on_invalid", fail_on_invalid);
            }
            Self::FindingIndex {
                reviewer_directory,
                output_path,
                manifest_path,
            } => {
                debug
                    .field("operation", &"FindingIndex")
                    .field("reviewer_directory", reviewer_directory)
                    .field("output_path", output_path)
                    .field("manifest_path", manifest_path);
            }
            Self::ConsolidateFindings {
                reviewer_directory,
                candidates_path,
                output_path,
                plan_path,
                manifest_path,
                context_path,
            } => {
                debug
                    .field("operation", &"ConsolidateFindings")
                    .field("reviewer_directory", reviewer_directory)
                    .field("output_path", output_path)
                    .field("candidates_path", candidates_path)
                    .field("plan_path", plan_path)
                    .field("manifest_path", manifest_path)
                    .field("context_path", context_path);
            }
            Self::IngestAdjudicatorDrafts {
                candidates_path,
                plan_path,
                pending_reconciliation_path,
                draft_path,
                allow_reconciled,
            } => {
                debug
                    .field("operation", &"IngestAdjudicatorDrafts")
                    .field("candidates_path", candidates_path)
                    .field("plan_path", plan_path)
                    .field("pending_reconciliation_path", pending_reconciliation_path)
                    .field("draft_count", &draft_path.len())
                    .field("allow_reconciled", allow_reconciled);
            }
            Self::UpdateFinding {
                artifact_path,
                finding_id,
                finding_path,
                plan_path,
            } => {
                debug
                    .field("operation", &"UpdateFinding")
                    .field("artifact_path", artifact_path)
                    .field("finding_id", finding_id)
                    .field("finding_path", finding_path)
                    .field("plan_path", plan_path);
            }
            Self::RemoveFinding {
                artifact_path,
                plan_path,
                now_utc,
            } => {
                debug
                    .field("operation", &"RemoveFinding")
                    .field("artifact_path", artifact_path)
                    .field("plan_path", plan_path)
                    .field("now_utc", now_utc);
            }
            Self::ListRemovedFindings {
                artifact_path,
                index_path,
                after,
                limit,
            } => {
                debug
                    .field("operation", &"ListRemovedFindings")
                    .field("artifact_path", artifact_path)
                    .field("index_path", index_path)
                    .field("after", after)
                    .field("limit", limit);
            }
        }
        debug.finish()
    }
}

/// Matches the plan kind names used by existing callers.
#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum ReviewValidationPhase {
    /// Check Phase 2B detection signoff.
    Detection,
    /// Check Phase 2B detection and Phase 2C writeup signoff.
    #[default]
    Writeups,
}

/// Selects the read-only review progress boundary.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum ReviewStatusPhase {
    /// Inspect semantic-filter completion.
    Filter,
    /// Inspect reviewer detection completion.
    Detection,
    /// Inspect writeup materialization.
    Writeups,
}

impl ReviewValidationPhase {
    /// Translates the CLI phase into the workflow validation contract.
    fn native(self) -> review_work::ValidationPhase {
        match self {
            Self::Detection => review_work::ValidationPhase::Detection,
            Self::Writeups => review_work::ValidationPhase::Writeups,
        }
    }
}

/// Matches the plan kind names used by existing callers.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum PlanKind {
    #[value(name = "mergeCandidates")]
    MergeCandidates,
    #[value(name = "mergePlan")]
    MergePlan,
    #[value(name = "updates")]
    Updates,
    #[value(name = "removals")]
    Removals,
    #[value(name = "decisions")]
    Decisions,
}

impl PlanKind {
    /// Translates command names to the workflow schema selection.
    fn native(self) -> workflow_plan::PlanKind {
        match self {
            Self::MergeCandidates => workflow_plan::PlanKind::MergeCandidates,
            Self::MergePlan => workflow_plan::PlanKind::MergePlan,
            Self::Updates => workflow_plan::PlanKind::Updates,
            Self::Removals => workflow_plan::PlanKind::Removals,
            Self::Decisions => workflow_plan::PlanKind::Decisions,
        }
    }

    /// Keeps the caller's kind spelling in the result.
    fn name(self) -> &'static str {
        match self {
            Self::MergeCandidates => "mergeCandidates",
            Self::MergePlan => "mergePlan",
            Self::Updates => "updates",
            Self::Removals => "removals",
            Self::Decisions => "decisions",
        }
    }
}

/// Selects the review preparation input schema.
#[derive(Clone, Copy, Debug, ValueEnum)]
#[value(rename_all = "camelCase")]
enum SourceKind {
    /// One exact immutable Git commit.
    PinnedCommit,
    /// A captured working tree with explicit HEAD identity.
    WorkingTreeSnapshot,
    /// A captured directory without Git identity checks.
    DirectorySnapshot,
}

impl SourceKind {
    /// Translates the CLI spelling to the durable workflow source mode.
    fn checkout_kind(self) -> source_checkout::SourceCheckoutKind {
        match self {
            Self::PinnedCommit => source_checkout::SourceCheckoutKind::PinnedCommit,
            Self::WorkingTreeSnapshot => source_checkout::SourceCheckoutKind::WorkingTreeSnapshot,
            Self::DirectorySnapshot => source_checkout::SourceCheckoutKind::DirectorySnapshot,
        }
    }
}

/// Selects the review preparation input schema.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum ReviewInputKind {
    /// Complete changed-file inventory.
    Inventory,
}

/// Selects a native file-inventory construction mode.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum InventoryBuildMode {
    Change,
    ExistingState,
}

impl InventoryBuildMode {
    /// Maps CLI spelling to the library contract.
    const fn native(self) -> file_inventory::InventoryBuildMode {
        match self {
            Self::Change => file_inventory::InventoryBuildMode::Change,
            Self::ExistingState => file_inventory::InventoryBuildMode::ExistingState,
        }
    }
}

/// Selects an expansion manifest transaction.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum ExpansionOperation {
    Initialize,
    Register,
    Complete,
    Fail,
    Finalize,
    Read,
}

/// Selects a focus-area map transaction.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum MapOperation {
    /// Record a verified map with no categories or chapters after complete empty expansion.
    Empty,
    /// Add categories and chapters from one contribution.
    Append,
    /// Replace map content from one contribution.
    Replace,
    /// Remove selected chapters.
    Remove,
    /// Move a category to another category while retaining its title.
    Regroup,
}

/// Selects a bounded focus-area map inspection.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum InspectMode {
    Summary,
    Chapters,
    Compare,
}

/// Selects an authoritative scope-verification transaction.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum VerificationOperation {
    Status,
    Record,
    Reset,
}

/// Selects a strict file-backed P2 workflow contract.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum WorkflowInputKind {
    #[value(name = "merge-cluster-outcome")]
    MergeClusterOutcome,
    #[value(name = "comment-authorship-batch")]
    CommentAuthorshipBatch,
    #[value(name = "revalidation-selection")]
    RevalidationSelection,
}

impl From<WorkflowInputKind> for workflow_input::WorkflowInputKind {
    fn from(value: WorkflowInputKind) -> Self {
        match value {
            WorkflowInputKind::MergeClusterOutcome => Self::MergeClusterOutcome,
            WorkflowInputKind::CommentAuthorshipBatch => Self::CommentAuthorshipBatch,
            WorkflowInputKind::RevalidationSelection => Self::RevalidationSelection,
        }
    }
}

/// Runs native proactor envelope materialization and returns bounded receipts.
fn run_proactor(command: ProactorCommand, clock: &dyn Clock) -> Result<String, AppError> {
    match command {
        ProactorCommand::PrepareRepositorySchedule {
            output_path,
            repositories,
            tenant,
            repository_tenants,
            dry_run,
            policy_path,
        } => {
            let mut values = repository_tenants.into_iter();
            let mut pairs = Vec::new();
            while let Some(url) = values.next() {
                let tenant = values.next().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "repository-tenant requires a URL and tenant pair",
                    )
                })?;
                pairs.push((url, tenant));
            }
            let output_path = absolute(output_path)?;
            let result = proactor::prepare_repository_schedule(
                &proactor::PrepareRepositoryScheduleOptions {
                    output_path: &output_path,
                    repositories: &repositories,
                    tenant: tenant.as_deref(),
                    repository_tenants: &pairs,
                    dry_run,
                    policy_path: policy_path.as_deref(),
                },
                clock,
            )?;
            emit_bounded_json(
                &serde_json::to_value(&result)?,
                output_path.parent().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Repository schedule output requires a parent",
                    )
                })?,
                "prepare-repository-schedule",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        ProactorCommand::PrepareProactorHandoff {
            journal_path,
            checkout_path,
            review_state_path,
            cycle_id,
            claim_message_path,
            selection_mode,
            loop_mode,
            loop_instruction_path,
            output_path,
        } => {
            let journal_path = absolute(journal_path)?;
            let checkout_path = absolute(checkout_path)?;
            let review_state_path = absolute(review_state_path)?;
            let claim_message_path = absolute(claim_message_path)?;
            let loop_instruction_path = loop_instruction_path
                .as_deref()
                .map(Path::to_path_buf)
                .map(absolute)
                .transpose()?;
            let output_path = absolute(output_path)?;
            let result = proactor::prepare_proactor_handoff(
                &proactor::PrepareProactorHandoffOptions {
                    journal_path: &journal_path,
                    checkout_path: &checkout_path,
                    review_state_path: &review_state_path,
                    cycle_id: &cycle_id,
                    claim_message_path: &claim_message_path,
                    selection_mode: selection_mode.into(),
                    loop_mode: loop_mode.into(),
                    loop_instruction_path: loop_instruction_path.as_deref(),
                    output_path: &output_path,
                },
                clock,
            )?;
            emit_bounded_json(
                &serde_json::to_value(&result)?,
                output_path.parent().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Proactor handoff output requires a parent",
                    )
                })?,
                "prepare-proactor-handoff",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        ProactorCommand::PrepareProactorPrompt {
            handoff_path,
            decision_id,
            stage,
            presentation_path,
            question,
            choices,
            allow_freeform,
            output_path,
        } => {
            let handoff_path = absolute(handoff_path)?;
            let presentation_path = absolute(presentation_path)?;
            let output_path = output_path.map(absolute).transpose()?;
            let result = proactor::prepare_proactor_prompt(
                &proactor::PrepareProactorPromptOptions {
                    handoff_path: &handoff_path,
                    decision_id: &decision_id,
                    stage: &stage,
                    presentation_path: &presentation_path,
                    question: &question,
                    choices: &choices,
                    allow_freeform,
                    output_path: output_path.as_deref(),
                },
                clock,
            )?;
            emit_bounded_json(
                &serde_json::to_value(&result)?,
                Path::new(&result.state_path).parent().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Proactor state path requires a parent",
                    )
                })?,
                "prepare-proactor-prompt",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        ProactorCommand::RecordProactorResponse {
            prompt_path,
            answer,
            answer_file,
            output_path,
        } => {
            let prompt_path = absolute(prompt_path)?;
            let output_path = output_path.map(absolute).transpose()?;
            let answer = match (answer, answer_file) {
                (Some(answer), None) => answer,
                (None, Some(path)) => {
                    let bytes = read_bytes(&absolute(path)?, clock)?.ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Proactor answer file is missing",
                        )
                    })?;
                    String::from_utf8(bytes).map_err(|error| {
                        caused_by(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Proactor answer file is not UTF-8",
                            error,
                        )
                    })?
                }
                _ => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Supply exactly one of --answer or --answer-file",
                    ));
                }
            };
            let result = proactor::record_proactor_response(
                &proactor::RecordProactorResponseOptions {
                    prompt_path: &prompt_path,
                    answer: &answer,
                    output_path: output_path.as_deref(),
                },
                clock,
            )?;
            emit_bounded_json(
                &serde_json::to_value(&result)?,
                Path::new(&result.state_path).parent().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Proactor state path requires a parent",
                    )
                })?,
                "record-proactor-response",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
    }
}

/// Keeps the tools lock across discovery and each complete native report operation.
fn run_report(
    command: ReportCommand,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        ReportCommand::RenderReviewHtml {
            path,
            output_path,
            skill_root,
            tools_directory,
            title_path,
        } => {
            let skill_root = absolute(skill_root)?;
            require_directory_arg("--skill-root", &skill_root)?;
            let tools_directory = absolute(tools_directory)?;
            // A file preserves Unicode and multiline prose without exposing it in process arguments.
            let title = read_bytes(&absolute(title_path)?, clock)?.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Report title file is missing",
                )
            })?;
            let title = String::from_utf8(title).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Report title is not UTF-8",
                    error,
                )
            })?;
            let guard = report_tools::tools_lock(&tools_directory, LockMode::Shared, clock)?;
            let tools = report_tools::discover(&skill_root, &tools_directory, process, &guard)?;
            let result = report_html::write_report(
                &path,
                &output_path,
                &skill_root,
                &title,
                &tools,
                &guard,
                process,
                clock,
            )?;
            Ok(serde_json::to_string(&json!({
                "sourcePath": result.source_path,
                "sourceHash": result.source_hash,
                "htmlPath": result.html_path,
                "htmlUri": result.html_uri,
                "htmlHash": result.html_hash,
                "diagramCount": result.diagram_count
            }))?)
        }
        ReportCommand::TestReviewReportTools {
            skill_root,
            tools_directory,
        } => {
            let skill_root = absolute(skill_root)?;
            require_directory_arg("--skill-root", &skill_root)?;
            let tools_directory = absolute(tools_directory)?;
            let tools = report_tools::readiness(
                &skill_root,
                &tools_directory,
                process,
                clock,
                |tools, guard| {
                    report_html::probe(&tools_directory, &skill_root, tools, guard, process, clock)
                },
            )?;
            Ok(serde_json::to_string(&tools)?)
        }
        ReportCommand::InstallReviewReportTools {
            skill_root,
            tools_directory,
            install_browser_dependencies,
        } => {
            let skill_root = absolute(skill_root)?;
            require_directory_arg("--skill-root", &skill_root)?;
            let tools_directory = absolute(tools_directory)?;
            let tools = report_tools::install(
                &skill_root,
                &tools_directory,
                process,
                clock,
                install_browser_dependencies,
                |tools, guard| {
                    report_html::probe(&tools_directory, &skill_root, tools, guard, process, clock)
                },
            )?;
            Ok(serde_json::to_string(&tools)?)
        }
    }
}

/// Loads an authored input before handing it to the native transaction.
fn focus_input(path: Option<PathBuf>, clock: &dyn Clock) -> Result<Vec<u8>, AppError> {
    let path = path.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Operation requires an input path",
        )
    })?;
    read_bytes(&absolute(path)?, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Focus-area input is missing",
        )
    })
}

/// Computes the next atomic advance-review claim size.
///
/// Atomic batch claims remain bounded so the coordinator can launch and bind
/// every returned task in one response, as required by `SKILL.md`.
fn advance_claim_count(
    available_slots: usize,
    max_count: Option<NonZeroUsize>,
) -> Option<NonZeroUsize> {
    let requested = max_count.map_or(MAX_LAUNCH_BATCH, NonZeroUsize::get);
    NonZeroUsize::new(available_slots.min(requested).min(MAX_LAUNCH_BATCH))
}

/// Runs a local workflow command using the supplied external boundaries.
pub fn run<I, T>(arguments: I, process: &dyn Process, clock: &dyn Clock) -> Result<String, AppError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    // Clap expands the complete flattened workflow graph while parsing one
    // command. The dedicated stack keeps debug and Windows parser frames bounded;
    // the selected command still executes on the caller's thread.
    const PARSER_STACK_BYTES: usize = 8 * 1024 * 1024;
    let arguments = arguments.into_iter().map(Into::into).collect::<Vec<_>>();
    let parsed = thread::Builder::new()
        .stack_size(PARSER_STACK_BYTES)
        .spawn(move || {
            WorkflowCli::try_parse_from(crate::command::namespace_arguments(arguments, "workflow"))
        })
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot start workflow command parser",
                error,
            )
        })?
        .join()
        .map_err(|_payload| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Workflow command parser failed",
            )
        })?;
    let cli = match parsed {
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
        WorkflowCommand::ValidateWorkflowInput { kind, path } => {
            let path = absolute(path)?;
            let result = workflow_input::validate_workflow_input(kind.into(), &path, clock)?;
            let spill_directory = path.parent().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Workflow input path requires a parent",
                )
            })?;
            emit_bounded_json(
                &result,
                spill_directory,
                "validate-workflow-input",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        WorkflowCommand::Proactor(command) => run_proactor(*command, clock),
        WorkflowCommand::Dispatch(command) => match *command {
            DispatchCommand::PrepareNextClassificationShards {
                manifest_path,
                session_state,
                output_directory,
                skill_root,
                count,
                max_bytes,
                expected_commit,
                expected_generation,
            } => {
                let output_directory = absolute(output_directory)?;
                let skill_root = absolute(skill_root)?;
                require_directory_arg("--skill-root", &skill_root)?;
                let manifest_path = absolute(manifest_path)?;
                let session_state = absolute(session_state)?;
                let executable = absolute(std::env::current_exe()?)?;
                let result = worker_input::prepare_next_classification_shards(
                    &worker_input::PrepareNextClassificationShardsOptions {
                        shard_manifest_path: &manifest_path,
                        session_state: &session_state,
                        output_directory: &output_directory,
                        skill_root: &skill_root,
                        executable: &executable,
                        count,
                        max_bytes,
                        expected_commit: expected_commit.as_deref(),
                        expected_generation,
                    },
                    clock,
                )?;
                emit_bounded_json(
                    &result,
                    &output_directory,
                    "prepare-next-classification-shards",
                    DEFAULT_OUTPUT_BUDGET_BYTES,
                )
            }
            DispatchCommand::BindDispatch {
                pool,
                manifest_path,
                batch_id,
                receipt_sha256,
                bindings_path,
                attempt_key,
                agent_id,
                runtime_name,
                runtime_agents_path,
            } => {
                let manifest_path = absolute(manifest_path)?;
                let bindings = if let Some(path) = bindings_path {
                    read_dispatch_bindings(&absolute(path)?, clock)?
                } else {
                    vec![dispatch_ledger::DispatchBinding {
                        attempt_key: attempt_key.ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidInput,
                                "Single binding requires --attempt-key",
                            )
                        })?,
                        agent_id: agent_id.ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidInput,
                                "Single binding requires --agent-id",
                            )
                        })?,
                        runtime_name,
                    }]
                };
                Ok(serde_json::to_string(&dispatch_ledger::bind(
                    pool.native(),
                    &manifest_path,
                    &batch_id,
                    &receipt_sha256,
                    &bindings,
                    runtime_agents_path
                        .as_deref()
                        .map(absolute)
                        .transpose()?
                        .as_deref(),
                    clock,
                )?)?)
            }
            DispatchCommand::ResolveDispatch {
                pool,
                manifest_path,
                attempt_key,
                outcome,
                agent_id,
            } => Ok(serde_json::to_string(&dispatch_ledger::resolve(
                pool.native(),
                &absolute(manifest_path)?,
                &attempt_key,
                outcome.native(),
                agent_id.as_deref(),
                clock,
            )?)?),
            DispatchCommand::ReconcileDispatch {
                pool,
                manifest_path,
                runtime_agents_path,
                after,
                apply,
            } => {
                let manifest_path = absolute(manifest_path)?;
                let native_pool = pool.native();
                let claims = dispatch_ledger::claims_for_pool(native_pool, &manifest_path, clock)?;
                let (completed, failed) =
                    dispatch_ledger::outcomes_for_pool(native_pool, &manifest_path, clock)?;
                Ok(serde_json::to_string(&dispatch_ledger::reconcile(
                    native_pool,
                    &manifest_path,
                    &completed,
                    &failed,
                    &claims,
                    runtime_agents_path
                        .as_deref()
                        .map(absolute)
                        .transpose()?
                        .as_deref(),
                    after.as_deref(),
                    apply,
                    clock,
                )?)?)
            }
            DispatchCommand::ValidateDispatchLedger {
                pool,
                manifest_path,
            } => Ok(serde_json::to_string(&dispatch_ledger::validate(
                pool.native(),
                &absolute(manifest_path)?,
                clock,
            )?)?),
            DispatchCommand::AdvanceReview {
                pool,
                manifest_path,
                session_state,
                skill_root,
                output_directory,
                context_path,
                runtime_agents_path,
                apply_reconcile,
                expected_commit,
                expected_generation,
                max_count,
                max_bytes,
            } => {
                let native_pool = pool.native();
                let advance_session_state = absolute(&session_state)?;
                let verified_source = source_checkout::verify_source(
                    &advance_session_state,
                    expected_commit.as_deref(),
                    expected_generation,
                    process,
                    clock,
                )?;
                if native_pool == dispatch_ledger::DispatchPool::ClassificationShards {
                    let manifest_path = absolute(manifest_path)?;
                    let session_state = advance_session_state;
                    let skill_root = absolute(skill_root)?;
                    require_directory_arg("--skill-root", &skill_root)?;
                    let mut ledger =
                        dispatch_ledger::open_reconciled(native_pool, &manifest_path, &[], clock)?;
                    let mut reconciliation_summary = None;
                    if apply_reconcile {
                        let runtime_agents_path =
                            runtime_agents_path.as_deref().map(absolute).transpose()?;
                        reconciliation_summary = Some(dispatch_ledger::reconcile_all(
                            native_pool,
                            &manifest_path,
                            &std::collections::HashSet::new(),
                            &std::collections::HashMap::new(),
                            &[],
                            runtime_agents_path.as_deref(),
                            true,
                            clock,
                        )?);
                        ledger = dispatch_ledger::open_reconciled(
                            native_pool,
                            &manifest_path,
                            &[],
                            clock,
                        )?;
                    }
                    let mut status = classification_shards::pass_status(&manifest_path, clock)?;
                    if let Some(object) = status.as_object_mut() {
                        object.insert(
                            "manifestPath".to_owned(),
                            json!(manifest_path.to_string_lossy()),
                        );
                    }
                    let mut action = dispatch_ledger::plan_classification(&ledger, &status, None)?;
                    let capacity = dispatch_ledger::capacity(&ledger);
                    let available = capacity
                        .get("availableSlots")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|value| usize::try_from(value).ok())
                        .unwrap_or_default();
                    let count = advance_claim_count(available, max_count);
                    let has_barrier = ledger.attempts.iter().any(|attempt| {
                        matches!(
                            attempt.state,
                            dispatch_ledger::DispatchState::Claimed
                                | dispatch_ledger::DispatchState::Uncertain
                        )
                    });
                    if count.is_some()
                        && !has_barrier
                        && !matches!(action, dispatch_ledger::NextAction::PhaseComplete { .. })
                    {
                        drop(verified_source);
                        let attempt_parent = output_directory
                            .as_deref()
                            .map(absolute)
                            .transpose()?
                            .unwrap_or_else(|| {
                                manifest_path
                                    .parent()
                                    .unwrap_or(&session_state)
                                    .join("attempts")
                            });
                        let prepared = worker_input::prepare_next_classification_shards(
                            &worker_input::PrepareNextClassificationShardsOptions {
                                shard_manifest_path: &manifest_path,
                                session_state: &session_state,
                                output_directory: &attempt_parent,
                                skill_root: &skill_root,
                                executable: &absolute(std::env::current_exe()?)?,
                                count,
                                max_bytes,
                                expected_commit: expected_commit.as_deref(),
                                expected_generation,
                            },
                            clock,
                        )?;
                        if prepared
                            .get("claimedCount")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or_default()
                            != 0
                        {
                            action = dispatch_ledger::plan_classification(
                                &ledger,
                                &status,
                                Some(&prepared),
                            )?;
                        } else {
                            action = dispatch_ledger::plan_classification(&ledger, &status, None)?;
                        }
                    }
                    dispatch_ledger::journal_advance(
                        &session_state,
                        "deterministic_phase_5_planning",
                        &action,
                        clock,
                    )?;
                    let mut result = serde_json::to_value(&action)?;
                    if let Some(reconciliation_summary) = reconciliation_summary
                        && let Some(object) = result.as_object_mut()
                    {
                        object.insert(
                            "reconciliation".to_owned(),
                            serde_json::to_value(reconciliation_summary)?,
                        );
                    }
                    return Ok(serde_json::to_string(&result)?);
                }
                if matches!(
                    native_pool,
                    dispatch_ledger::DispatchPool::FilterGroups
                        | dispatch_ledger::DispatchPool::Writeups
                ) {
                    let manifest_path = absolute(manifest_path)?;
                    let session_state = advance_session_state;
                    let skill_root = absolute(skill_root)?;
                    require_directory_arg("--skill-root", &skill_root)?;
                    let manifest_seal = dispatch_ledger::retain_manifest_authority(
                        native_pool,
                        &manifest_path,
                        &verified_source.record().source_root,
                        verified_source.record().generation,
                        clock,
                    )?;
                    let (completed, failed) =
                        dispatch_ledger::outcomes_for_pool(native_pool, &manifest_path, clock)?;
                    let status = match native_pool {
                        dispatch_ledger::DispatchPool::FilterGroups => {
                            review_filter::status(&manifest_path, clock)?
                        }
                        dispatch_ledger::DispatchPool::Writeups => {
                            review_work::writeup_status(&manifest_path, clock)?
                        }
                        dispatch_ledger::DispatchPool::Reviewers
                        | dispatch_ledger::DispatchPool::ClassificationShards => unreachable!(),
                    };
                    let retained_claims = dispatch_ledger::retain_claims_for_pool(
                        native_pool,
                        &manifest_path,
                        clock,
                    )?;
                    let claims = retained_claims.claims();
                    let mut ledger = dispatch_ledger::open_reconciled(
                        native_pool,
                        &manifest_path,
                        claims,
                        clock,
                    )?;
                    let mut reconciliation_summary = None;
                    if apply_reconcile {
                        let runtime_agents_path =
                            runtime_agents_path.as_deref().map(absolute).transpose()?;
                        reconciliation_summary = Some(dispatch_ledger::reconcile_all(
                            native_pool,
                            &manifest_path,
                            &completed,
                            &failed,
                            claims,
                            runtime_agents_path.as_deref(),
                            true,
                            clock,
                        )?);
                        ledger = dispatch_ledger::open_reconciled(
                            native_pool,
                            &manifest_path,
                            claims,
                            clock,
                        )?;
                    }
                    let mut action =
                        dispatch_ledger::plan_external_pool(native_pool, &ledger, &status, None)?;
                    let queued = match native_pool {
                        dispatch_ledger::DispatchPool::FilterGroups => status
                            .get("counts")
                            .and_then(|counts| counts.get("queued"))
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or_default(),
                        dispatch_ledger::DispatchPool::Writeups => status
                            .get("counts")
                            .and_then(|counts| counts.get("pending"))
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or_default(),
                        dispatch_ledger::DispatchPool::Reviewers
                        | dispatch_ledger::DispatchPool::ClassificationShards => 0,
                    };
                    let capacity = dispatch_ledger::capacity(&ledger);
                    let available = capacity
                        .get("availableSlots")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|value| usize::try_from(value).ok())
                        .unwrap_or_default();
                    let count = advance_claim_count(available, max_count);
                    if matches!(action, dispatch_ledger::NextAction::WaitForTasks { .. })
                        && queued != 0
                        && count.is_some()
                    {
                        drop(retained_claims);
                        drop(manifest_seal);
                        drop(verified_source);
                        let count = count.ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidState,
                                "Dispatch capacity is invalid",
                            )
                        })?;
                        let context_path = context_path.as_deref().map(absolute).transpose()?;
                        let executable = absolute(std::env::current_exe()?)?;
                        let prepared = match native_pool {
                            dispatch_ledger::DispatchPool::FilterGroups => {
                                let attempts = output_directory
                                    .as_deref()
                                    .map(absolute)
                                    .transpose()?
                                    .unwrap_or_else(|| session_state.join("filter-attempts"));
                                worker_input::prepare_next_filter_groups(
                                    &worker_input::PrepareNextFilterGroupsOptions {
                                        filter_manifest_path: &manifest_path,
                                        session_state: &session_state,
                                        output_directory: &attempts,
                                        skill_root: &skill_root,
                                        executable: &executable,
                                        count,
                                        context_path: context_path.as_deref(),
                                        max_bytes,
                                        expected_commit: expected_commit.as_deref(),
                                        expected_generation,
                                    },
                                    clock,
                                )?
                            }
                            dispatch_ledger::DispatchPool::Writeups => {
                                let attempts = output_directory
                                    .as_deref()
                                    .map(absolute)
                                    .transpose()?
                                    .unwrap_or_else(|| session_state.join("writeup-attempts"));
                                worker_input::prepare_next_writeups(
                                    &worker_input::PrepareNextWriteupsOptions {
                                        manifest_path: &manifest_path,
                                        session_state: &session_state,
                                        output_directory: &attempts,
                                        skill_root: &skill_root,
                                        executable: &executable,
                                        count,
                                        cursor: None,
                                        context_path: context_path.as_deref(),
                                        max_bytes,
                                        expected_commit: expected_commit.as_deref(),
                                        expected_generation,
                                    },
                                    clock,
                                )?
                            }
                            dispatch_ledger::DispatchPool::Reviewers
                            | dispatch_ledger::DispatchPool::ClassificationShards => {
                                unreachable!()
                            }
                        };
                        if prepared
                            .get("claimBatchId")
                            .and_then(serde_json::Value::as_str)
                            .is_some()
                        {
                            // The prepared response is published from the worker
                            // input operation's canonical source -> seal -> claims
                            // -> ledger lock chain. Planning from it avoids an
                            // unlocked post-preparation state inspection.
                            action = dispatch_ledger::plan_external_pool(
                                native_pool,
                                &ledger,
                                &status,
                                Some(&prepared),
                            )?;
                        }
                    }
                    dispatch_ledger::journal_advance(
                        &session_state,
                        "deterministic_phase_2_pool_planning",
                        &action,
                        clock,
                    )?;
                    let mut result = serde_json::to_value(&action)?;
                    if let Some(reconciliation_summary) = reconciliation_summary
                        && let Some(object) = result.as_object_mut()
                    {
                        object.insert(
                            "reconciliation".to_owned(),
                            serde_json::to_value(reconciliation_summary)?,
                        );
                    }
                    return Ok(serde_json::to_string(&result)?);
                }
                if native_pool != dispatch_ledger::DispatchPool::Reviewers {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Unsupported dispatch pool",
                    ));
                }
                let manifest_path = absolute(manifest_path)?;
                let session_state = advance_session_state;
                let skill_root = absolute(skill_root)?;
                require_directory_arg("--skill-root", &skill_root)?;
                let manifest_seal = dispatch_ledger::retain_manifest_authority(
                    dispatch_ledger::DispatchPool::Reviewers,
                    &manifest_path,
                    &verified_source.record().source_root,
                    verified_source.record().generation,
                    clock,
                )?;
                let (completed, failed) =
                    dispatch_ledger::reviewer_outcomes(&manifest_path, clock)?;
                let detection_status = review_work::detection_status(&manifest_path, clock)?;
                let retained_claims = dispatch_ledger::retain_claims_for_pool(
                    dispatch_ledger::DispatchPool::Reviewers,
                    &manifest_path,
                    clock,
                )?;
                let claims = retained_claims.claims();
                let mut ledger = dispatch_ledger::open_reconciled(
                    dispatch_ledger::DispatchPool::Reviewers,
                    &manifest_path,
                    claims,
                    clock,
                )?;
                let mut reconciliation_summary = None;
                if apply_reconcile {
                    let runtime_agents_path =
                        runtime_agents_path.as_deref().map(absolute).transpose()?;
                    reconciliation_summary = Some(dispatch_ledger::reconcile_all(
                        dispatch_ledger::DispatchPool::Reviewers,
                        &manifest_path,
                        &completed,
                        &failed,
                        claims,
                        runtime_agents_path.as_deref(),
                        true,
                        clock,
                    )?);
                    ledger = dispatch_ledger::open_reconciled(
                        dispatch_ledger::DispatchPool::Reviewers,
                        &manifest_path,
                        claims,
                        clock,
                    )?;
                }
                let mut action = dispatch_ledger::plan_reviewers(&ledger, &detection_status, None)?;
                let capacity = dispatch_ledger::capacity(&ledger);
                let queued = detection_status
                    .get("counts")
                    .and_then(|counts| counts.get("queued"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or_default();
                let available = capacity
                    .get("availableSlots")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|value| usize::try_from(value).ok())
                    .unwrap_or_default();
                let count = advance_claim_count(available, max_count);
                let can_claim = matches!(action, dispatch_ledger::NextAction::WaitForTasks { .. })
                    && queued != 0
                    && count.is_some();
                if can_claim {
                    drop(retained_claims);
                    drop(manifest_seal);
                    drop(verified_source);
                    let output_directory = output_directory
                        .map(absolute)
                        .transpose()?
                        .unwrap_or_else(|| session_state.join("reviewer-attempts"));
                    let prepared = worker_input::prepare_next_reviewers(
                        &worker_input::PrepareNextReviewersOptions {
                            manifest_path: &manifest_path,
                            session_state: &session_state,
                            output_directory: &output_directory,
                            skill_root: &skill_root,
                            executable: &absolute(std::env::current_exe()?)?,
                            count,
                            context_path: context_path
                                .as_deref()
                                .map(absolute)
                                .transpose()?
                                .as_deref(),
                            max_bytes,
                            expected_commit: expected_commit.as_deref(),
                            expected_generation,
                        },
                        clock,
                    )?;
                    if prepared
                        .get("claimedCount")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or_default()
                        != 0
                    {
                        action = dispatch_ledger::plan_reviewers(
                            &ledger,
                            &detection_status,
                            Some(&prepared),
                        )?;
                    }
                }
                dispatch_ledger::journal_advance(
                    &session_state,
                    "deterministic_phase_2b_planning",
                    &action,
                    clock,
                )?;
                let mut result = serde_json::to_value(&action)?;
                if let Some(reconciliation_summary) = reconciliation_summary {
                    result
                        .as_object_mut()
                        .ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidState,
                                "Advance action must be an object",
                            )
                        })?
                        .insert(
                            "reconciliation".to_owned(),
                            serde_json::to_value(reconciliation_summary)?,
                        );
                }
                Ok(serde_json::to_string(&result)?)
            }
        },
        WorkflowCommand::Report(command) => run_report_command(*command, process, clock),
        WorkflowCommand::FocusCache(command) => run_focus_cache(*command, clock),
        WorkflowCommand::FocusPreparationTransactions(command) => {
            run_focus_preparation_transactions(*command, clock)
        }

        WorkflowCommand::FocusPreparationArtifacts(command) => {
            run_focus_preparation_artifacts(*command, clock)
        }
        WorkflowCommand::ReviewSource(command) => run_review_source(*command, process, clock),
        WorkflowCommand::ReviewPreparation(command) => {
            run_review_preparation(*command, process, clock)
        }
        WorkflowCommand::ReviewExecution(command) => run_review_execution(*command, clock),
        WorkflowCommand::ReviewWriteups(command) => run_review_writeups(*command, clock),
        WorkflowCommand::FocusAreaLeaf(command) => run_focus_area_leaf(*command, clock),
        WorkflowCommand::WorkerPreparation(command) => run_worker_preparation(*command, clock),
        WorkflowCommand::WorkerUtilities(command) => run_worker_utilities(*command, clock),
        WorkflowCommand::Audit(command) => run_audit(*command, process, clock),
        WorkflowCommand::Finding(command) => run_finding(*command, clock),
    }
}

fn read_dispatch_bindings(
    path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<dispatch_ledger::DispatchBinding>, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Dispatch bindings file is missing",
        )
    })?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    let value = value.get("bindings").cloned().unwrap_or(value);
    Ok(serde_json::from_value(value)?)
}

/// Dispatches the `Report` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_report_command(
    command: ReportCommand,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    run_report(command, process, clock)
}

/// Dispatches the `FocusCache` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_focus_cache(command: FocusCacheCommand, clock: &dyn Clock) -> Result<String, AppError> {
    match command {
        FocusCacheCommand::RestoreFocusAreaCache { options, refresh } => {
            run_focus_cache_restore(options, refresh, clock)
        }
        FocusCacheCommand::BeginFocusAreaGeneration {
            session_state,
            preparation_identity,
        } => Ok(serde_json::to_string(&focus_area_generation::begin(
            &absolute(session_state)?,
            &preparation_identity,
            clock,
        )?)?),
        FocusCacheCommand::PublishFocusAreaGeneration { session_state } => {
            Ok(serde_json::to_string(
                &focus_area_generation::publish_active(&absolute(session_state)?, clock)?,
            )?)
        }
        FocusCacheCommand::SaveFocusAreaCache {
            session_state,
            now_utc,
        } => {
            let clock = CacheClock {
                base: clock,
                now: now_utc,
            };
            Ok(serde_json::to_string(&focus_cache::store_active(
                &absolute(session_state)?,
                &clock,
            )?)?)
        }
        FocusCacheCommand::ValidateFocusAreaArtifacts { session_state } => {
            Ok(serde_json::to_string(
                &focus_cache::validate_active_artifacts(&absolute(session_state)?, clock)?,
            )?)
        }
    }
}

/// Dispatches the `FocusPreparationTransactions` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_focus_preparation_transactions(
    command: FocusPreparationTransactionsCommand,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        FocusPreparationTransactionsCommand::ReopenFocusAreaExpansion {
            session_state,
            generation_id,
        } => Ok(serde_json::to_string(
            &focus_area_generation::reopen_expansion(
                &absolute(session_state)?,
                generation_id.as_deref(),
                clock,
            )?,
        )?),

        FocusPreparationTransactionsCommand::UpdateFocusAreaExpansion {
            session_state,
            operation,
            input_path,
            reference_id,
        } => {
            let operation = match operation {
                ExpansionOperation::Initialize => focus_area_expansion::Operation::Initialize,
                ExpansionOperation::Register => {
                    let input = focus_input(input_path, clock)?;
                    let input = serde_json::from_str::<focus_area_expansion::ReferenceInput>(
                        &decode_text(&input)?,
                    )
                    .map_err(|error| {
                        caused_by(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Invalid reference input",
                            error,
                        )
                    })?;
                    focus_area_expansion::Operation::Register(input)
                }
                ExpansionOperation::Complete | ExpansionOperation::Fail => {
                    let input = focus_input(input_path, clock)?;
                    let input = serde_json::from_str::<focus_area_expansion::ReferenceResult>(
                        &decode_text(&input)?,
                    )
                    .map_err(|error| {
                        caused_by(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Invalid reference result",
                            error,
                        )
                    })?;
                    if matches!(operation, ExpansionOperation::Complete) {
                        focus_area_expansion::Operation::Complete(input)
                    } else {
                        focus_area_expansion::Operation::Fail(input)
                    }
                }
                ExpansionOperation::Finalize => focus_area_expansion::Operation::Finalize,
                ExpansionOperation::Read => {
                    focus_area_expansion::Operation::Read(reference_id.clone())
                }
            };
            Ok(serde_json::to_string(
                &focus_area_expansion::update_with_reference(
                    &absolute(session_state)?,
                    operation,
                    reference_id.as_deref(),
                    clock,
                )?,
            )?)
        }

        FocusPreparationTransactionsCommand::UpdateFocusAreaMap {
            session_state,
            path,
            operation,
            input_path,
            category_id,
            new_category_id,
            title,
            title_path,
            chapter_ids,
            remove_chapter_ids,
        } => {
            let operation = match operation {
                MapOperation::Empty => {
                    if input_path.is_some()
                        || category_id.is_some()
                        || new_category_id.is_some()
                        || title.is_some()
                        || title_path.is_some()
                        || !chapter_ids.is_empty()
                        || !remove_chapter_ids.is_empty()
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Empty map operation cannot include contribution or regroup fields",
                        ));
                    }
                    NativeMapOperation::Empty
                }
                MapOperation::Append => {
                    if category_id.is_some()
                        || new_category_id.is_some()
                        || title.is_some()
                        || title_path.is_some()
                        || !chapter_ids.is_empty()
                        || !remove_chapter_ids.is_empty()
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Append only accepts an input path",
                        ));
                    }
                    NativeMapOperation::Append(focus_input(input_path, clock)?)
                }
                MapOperation::Replace => {
                    if category_id.is_some()
                        || new_category_id.is_some()
                        || title.is_some()
                        || title_path.is_some()
                        || !chapter_ids.is_empty()
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Replace only accepts an input path and chapter removals",
                        ));
                    }
                    NativeMapOperation::Replace {
                        bytes: focus_input(input_path, clock)?,
                        remove_chapter_ids,
                    }
                }
                MapOperation::Remove => {
                    if input_path.is_some()
                        || category_id.is_some()
                        || new_category_id.is_some()
                        || title.is_some()
                        || title_path.is_some()
                        || !remove_chapter_ids.is_empty()
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Remove cannot include contribution or regroup fields",
                        ));
                    }
                    NativeMapOperation::Remove { chapter_ids }
                }
                MapOperation::Regroup => {
                    if input_path.is_some()
                        || !chapter_ids.is_empty()
                        || !remove_chapter_ids.is_empty()
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Regroup only accepts category and title fields",
                        ));
                    }
                    NativeMapOperation::Regroup {
                        category_id: category_id.ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidInput,
                                "Regroup requires category ID",
                            )
                        })?,
                        new_category_id: new_category_id.ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidInput,
                                "Regroup requires new category ID",
                            )
                        })?,
                        title: choose_single_line_text(
                            title,
                            title_path,
                            "Regroup requires title",
                        )?,
                    }
                }
            };
            Ok(serde_json::to_string(&focus_area_map::update(
                &absolute(session_state)?,
                &absolute(path)?,
                operation,
                clock,
            )?)?)
        }

        FocusPreparationTransactionsCommand::ValidateFocusAreaMap {
            session_state,
            map_path,
            complete,
        } => Ok(serde_json::to_string(&focus_area_map::validate(
            &absolute(session_state)?,
            &absolute(map_path)?,
            clock,
            complete,
        )?)?),
    }
}

/// Dispatches the `FocusPreparationArtifacts` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_focus_preparation_artifacts(
    command: FocusPreparationArtifactsCommand,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        FocusPreparationArtifactsCommand::GenerateFocusAreaSkeleton { preparation_state } => {
            Ok(serde_json::to_string(&focus_area_skeleton::generate(
                &absolute(preparation_state)?,
                clock,
            )?)?)
        }

        FocusPreparationArtifactsCommand::AssembleFocusAreas {
            session_state,
            map_path,
        } => Ok(serde_json::to_string(&focus_area_map::assemble(
            &absolute(session_state)?,
            &absolute(map_path)?,
            clock,
        )?)?),

        FocusPreparationArtifactsCommand::InspectFocusAreaMap {
            session_state,
            map_path,
            mode,
            category_id,
            chapter_id,
            after,
            limit,
            include_text,
        } => {
            let session_state = absolute(session_state)?;
            let mode = match mode {
                InspectMode::Summary => focus_area_verify::InspectMode::Summary,
                InspectMode::Chapters => focus_area_verify::InspectMode::Chapters,
                InspectMode::Compare => focus_area_verify::InspectMode::Compare,
            };
            let value = focus_area_verify::inspect(
                &session_state,
                focus_area_verify::InspectOptions {
                    map_path: &absolute(map_path)?,
                    mode,
                    category_id: category_id.as_deref(),
                    chapter_id: chapter_id.as_deref(),
                    after: after.as_deref(),
                    limit,
                    include_text,
                },
                clock,
            )?;
            emit_focus_result(&value, &session_state, "inspect-focus-area-map")
        }

        FocusPreparationArtifactsCommand::UpdateFocusAreaVerification {
            session_state,
            map_path,
            operation,
            generation_id,
            input_path,
            after,
            limit,
        } => {
            let session_state = absolute(session_state)?;
            if !matches!(operation, VerificationOperation::Record) && input_path.is_some() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Only record verification accepts an input path",
                ));
            }
            let operation = match operation {
                VerificationOperation::Status => focus_area_verify::VerificationOperation::Status,
                VerificationOperation::Record => focus_area_verify::VerificationOperation::Record(
                    focus_input(input_path, clock)?,
                ),
                VerificationOperation::Reset => focus_area_verify::VerificationOperation::Reset,
            };
            let value = focus_area_verify::update_verification(
                &session_state,
                operation,
                focus_area_verify::VerificationOptions {
                    map_path: &absolute(map_path)?,
                    generation_id: generation_id.as_deref(),
                    after: after.as_deref(),
                    limit,
                },
                clock,
            )?;
            emit_focus_result(&value, &session_state, "update-focus-area-verification")
        }

        FocusPreparationArtifactsCommand::SnapshotInstructions {
            session_state,
            skill_root,
            repository_root,
            repository_instruction,
            user_instructions_only,
        } => {
            let directory_list = match std::env::var("COPILOT_CUSTOM_INSTRUCTIONS_DIRS") {
                Ok(value) => Some(value),
                Err(std::env::VarError::NotPresent) => None,
                Err(error) => {
                    return Err(caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Instruction directories must be valid Unicode",
                        error,
                    )
                    .into());
                }
            };
            let repository_root = repository_root.map(absolute).transpose()?;
            // Validate incomplete selections inside the snapshot transaction.
            let missing_root = PathBuf::new();
            let repository_sources =
                if repository_root.is_some() || !repository_instruction.is_empty() {
                    Some(instruction_sources::RepositoryInstructionSources {
                        root: repository_root.as_deref().unwrap_or(&missing_root),
                        paths: &repository_instruction,
                    })
                } else {
                    None
                };
            let session_state = absolute(session_state)?;
            let (snapshot, source_digest) =
                instruction_sources::snapshot_instruction_sources_with_digest(
                    &instruction_sources::InstructionSourceOptions {
                        session_state: &session_state,
                        skill_root: &absolute(skill_root)?,
                        user_instructions_only,
                        directory_list: directory_list.as_deref(),
                        base_directory: &std::env::current_dir()?,
                        repository_sources,
                    },
                    clock,
                )?;
            let mut result = serde_json::to_value(snapshot)?;
            result
                .as_object_mut()
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Snapshot result is not an object",
                    )
                })?
                .insert(
                    "snapshotPath".to_owned(),
                    json!(
                        session_state
                            .join(instruction_sources::SNAPSHOT_RECORD_FILE)
                            .to_str()
                            .ok_or_else(|| {
                                fail(
                                    ss_ai_runtime::ErrorKind::InvalidInput,
                                    "Snapshot path is not Unicode",
                                )
                            })?
                    ),
                );
            result
                .as_object_mut()
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Snapshot result is not an object",
                    )
                })?
                .insert("sourceDigest".to_owned(), json!(source_digest));
            Ok(serde_json::to_string(&result)?)
        }
    }
}

/// Dispatches coordinator-owned review-source lifecycle commands.
#[inline(never)]
fn run_review_source(
    command: ReviewSourceCommand,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        ReviewSourceCommand::Prepare {
            session_state,
            worktree_root,
            kind,
            origin_repository_root,
            source_root,
            commit,
            base_commit,
            head_commit,
            diff_capture_path,
            reuse_existing,
            refresh,
        } => {
            let worktree_root = worktree_root.map(absolute).transpose()?;
            let origin_repository_root = origin_repository_root.map(absolute).transpose()?;
            let source_root = source_root.map(absolute).transpose()?;
            let diff_capture_path = diff_capture_path.map(absolute).transpose()?;
            let record = source_checkout::prepare_source(
                &source_checkout::PrepareSourceOptions {
                    session_state: &absolute(session_state)?,
                    worktree_root_override: worktree_root.as_deref(),
                    kind: kind.checkout_kind(),
                    origin_repository_root: origin_repository_root.as_deref(),
                    source_root: source_root.as_deref(),
                    pinned_commit: commit.as_deref(),
                    base_commit: base_commit.as_deref(),
                    head_commit: head_commit.as_deref(),
                    diff_capture_path: diff_capture_path.as_deref(),
                    reuse_existing,
                    refresh,
                },
                process,
                clock,
            )?;
            Ok(serde_json::to_string(&record)?)
        }
        ReviewSourceCommand::Verify {
            session_state,
            expected_commit,
            expected_generation,
        } => {
            let record = source_checkout::verify_source(
                &absolute(session_state)?,
                expected_commit.as_deref(),
                expected_generation,
                process,
                clock,
            )?;
            Ok(serde_json::to_string(&record)?)
        }
        ReviewSourceCommand::Cleanup { session_state } => {
            let record =
                source_checkout::cleanup_source(&absolute(session_state)?, process, clock)?;
            Ok(serde_json::to_string(&record)?)
        }
        ReviewSourceCommand::PruneWorktrees { worktree_root } => {
            let worktree_root =
                source_checkout::resolve_worktree_root(worktree_root.as_deref(), None)?;
            let receipt =
                source_checkout::prune_abandoned_worktrees(&worktree_root, process, clock)?;
            Ok(serde_json::to_string(&receipt)?)
        }
    }
}

/// Dispatches the `ReviewPreparation` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_review_preparation(
    command: ReviewPreparationCommand,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        ReviewPreparationCommand::BuildFileInventory {
            session_state,
            mode,
            base_commit,
            head_commit,
            include_paths,
            output_path,
            expected_commit,
            expected_generation,
            replace,
        } => {
            let session_state = absolute(session_state)?;
            let output_path = output_path
                .map(absolute)
                .transpose()?
                .unwrap_or_else(|| session_state.join("file-inventory.json"));
            Ok(serde_json::to_string(
                &file_inventory::build_file_inventory(
                    &file_inventory::BuildFileInventoryOptions {
                        session_state: &session_state,
                        mode: mode.native(),
                        base_commit: base_commit.as_deref(),
                        head_commit: head_commit.as_deref(),
                        include_paths: &include_paths,
                        output_path: &output_path,
                        expected_commit: expected_commit.as_deref(),
                        expected_generation,
                        replace,
                    },
                    process,
                    clock,
                )?,
            )?)
        }
        ReviewPreparationCommand::GroupFileInventory {
            inventory_path,
            output_path,
            max_files,
            max_bytes,
            replace,
        } => {
            let inventory_path = absolute(inventory_path)?;
            let output_path = output_path.map(absolute).transpose()?.unwrap_or_else(|| {
                inventory_path
                    .parent()
                    .unwrap_or_else(|| Path::new(""))
                    .join("file-inventory-grouped.json")
            });
            Ok(serde_json::to_string(
                &file_inventory::group_file_inventory(
                    &file_inventory::GroupFileInventoryOptions {
                        inventory_path: &inventory_path,
                        output_path: &output_path,
                        max_files,
                        max_bytes,
                        replace,
                    },
                    clock,
                )?,
            )?)
        }
        ReviewPreparationCommand::CreateReviewFilter {
            scope_path,
            overview_path,
            inventory_path,
            file_groups_path,
            focus_area_directory,
            repository_root,
            output_directory,
            include_pre_existing,
            repository_instructions,
            session_state,
            context_path,
        } => {
            let session_state = absolute(session_state)?;
            require_directory_arg("--session-state", &session_state)?;
            focus_area_generation::validate_focus_area_root(&session_state)?;
            let resolved_managed =
                focus_area_generation::active_focus_area_directory(&session_state, clock);
            let focus_area_directory = if let Some(path) = focus_area_directory {
                let path = absolute(path)?;
                require_directory_arg("--focus-area-directory", &path)?;
                let canonical = fs::canonicalize(&path)?;
                let inside_managed_root = fs::canonicalize(session_state.join("fa"))
                    .is_ok_and(|root| canonical.starts_with(root));
                if inside_managed_root {
                    let managed = resolved_managed?;
                    if canonical != fs::canonicalize(&managed)? {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Focus-area directory does not name the active managed publication",
                        ));
                    }
                }
                path
            } else {
                resolved_managed?
            };
            require_directory_arg("--focus-area-directory", &focus_area_directory)?;
            let repository_root = absolute(repository_root)?;
            require_directory_arg("--repository-root", &repository_root)?;
            let managed_focus =
                focus_area_generation::active_focus_area_directory(&session_state, clock)
                    .is_ok_and(|managed| {
                        fs::canonicalize(managed)
                            .ok()
                            .zip(fs::canonicalize(&focus_area_directory).ok())
                            .is_some_and(|(expected, actual)| expected == actual)
                    });
            let identity = managed_focus
                .then(|| active_preparation_identity(&session_state, clock))
                .transpose()?;
            let binding = identity
                .as_deref()
                .map(|identity| review_filter::PreparationBinding {
                    session: &session_state,
                    identity,
                });
            Ok(serde_json::to_string(&review_filter::create(
                &review_filter::CreateOptions {
                    session_state: &session_state,
                    scope_path: &absolute(scope_path)?,
                    overview_path: &absolute(overview_path)?,
                    inventory_path: &absolute(inventory_path)?,
                    file_groups_path: &absolute(file_groups_path)?,
                    focus_area_directory: &focus_area_directory,
                    repository_root: &repository_root,
                    output_directory: &absolute(output_directory)?,
                    include_pre_existing,
                    repository_instructions,
                    preparation: binding.as_ref(),
                    context_path: context_path.map(absolute).transpose()?.as_deref(),
                },
                clock,
            )?)?)
        }
        ReviewPreparationCommand::RecordFilterDecision {
            manifest_path,
            decision_path,
            assignment_path,
            replace,
            group_id,
        } => {
            let assignment_path = assignment_path.map(absolute).transpose()?;
            Ok(serde_json::to_string(&review_filter::record_decision(
                &absolute(manifest_path)?,
                &absolute(decision_path)?,
                assignment_path.as_deref(),
                replace,
                group_id.as_deref(),
                clock,
            )?)?)
        }
        ReviewPreparationCommand::ValidateReviewFilter {
            manifest_path,
            seal,
        } => Ok(serde_json::to_string(&review_filter::validate(
            &absolute(manifest_path)?,
            seal,
            clock,
        )?)?),
        ReviewPreparationCommand::ReviewStatus {
            phase,
            manifest_path,
        } => {
            let manifest_path = absolute(manifest_path)?;
            let result = match phase {
                ReviewStatusPhase::Filter => review_filter::status(&manifest_path, clock)?,
                ReviewStatusPhase::Detection => {
                    review_work::detection_status(&manifest_path, clock)?
                }
                ReviewStatusPhase::Writeups => review_work::writeup_status(&manifest_path, clock)?,
            };
            let spill_directory = manifest_path.parent().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Manifest path requires a parent",
                )
            })?;
            emit_bounded_json(
                &result,
                spill_directory,
                "review-status",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        ReviewPreparationCommand::SetReviewInput {
            kind,
            input_path,
            path,
            replace,
        } => {
            let input_path = absolute(input_path)?;
            let path = absolute(path)?;
            let result = match kind {
                ReviewInputKind::Inventory => {
                    review_work::set_input_inventory(&input_path, &path, replace, clock)?
                }
            };
            Ok(serde_json::to_string(&result)?)
        }
        ReviewPreparationCommand::CreateReviewWork {
            filter_manifest_path,
            output_directory,
            artifact_directory,
            max_groups_per_reviewer,
        } => Ok(serde_json::to_string(&review_work::create_from_filter(
            &absolute(filter_manifest_path)?,
            &absolute(artifact_directory)?,
            &absolute(output_directory)?,
            max_groups_per_reviewer,
            clock,
        )?)?),
        ReviewPreparationCommand::InitializeReviewQueue {
            inventory_path,
            file_groups_path,
            queue_path,
            resume,
        } => Ok(serde_json::to_string(&review_work::initialize_queue(
            &absolute(inventory_path)?,
            &absolute(file_groups_path)?,
            &absolute(queue_path)?,
            resume,
            clock,
        )?)?),
    }
}

/// Dispatches the `ReviewExecution` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_review_execution(
    command: ReviewExecutionCommand,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        ReviewExecutionCommand::VerifyComplete {
            session_state,
            mode,
            expected_state,
            destination,
            combined_report_path,
            pause_reason,
        } => Ok(serde_json::to_string(&completion::verify_complete(
            &completion::VerifyCompleteOptions {
                session_state: &absolute(session_state)?,
                mode: mode.native(),
                expected_state: expected_state.native(),
                destination: destination.map(CompletionDestination::native),
                combined_report_path: combined_report_path.map(absolute).transpose()?.as_deref(),
                pause_reason: pause_reason.as_deref(),
            },
            clock,
        )?)?),
        ReviewExecutionCommand::StartReview {
            output_directory,
            reviewer_id,
            focus_area,
            inventory_path,
            file_groups_path,
            queue_path,
            resume,
            progress_path,
        } => {
            let queue_path = absolute(queue_path)?;
            emit_workflow_result(
                &review_work::start_review(
                    &absolute(output_directory)?,
                    &reviewer_id,
                    &focus_area,
                    &absolute(inventory_path)?,
                    &absolute(file_groups_path)?,
                    &queue_path,
                    resume,
                    progress_path
                        .as_deref()
                        .map(absolute)
                        .transpose()?
                        .as_deref(),
                    clock,
                )?,
                &queue_path,
                "start-review",
            )
        }
        ReviewExecutionCommand::NextReviewItem { queue_path } => {
            let queue_path = absolute(queue_path)?;
            emit_workflow_result(
                &review_work::next(&queue_path, clock)?,
                &queue_path,
                "next-review-item",
            )
        }
        ReviewExecutionCommand::CompleteReviewGroup {
            queue_path,
            group_id,
        } => Ok(serde_json::to_string(&review_work::complete_group(
            &absolute(queue_path)?,
            &group_id,
            clock,
        )?)?),
        ReviewExecutionCommand::SetReviewAssessment {
            queue_path,
            inventory_path,
            file_groups_path,
            assessment_path,
        } => Ok(serde_json::to_string(
            &review_work::set_assessment_from_file(
                &absolute(queue_path)?,
                &absolute(inventory_path)?,
                &absolute(file_groups_path)?,
                &absolute(assessment_path)?,
                clock,
            )?,
        )?),
        ReviewExecutionCommand::CompleteReviewBatch {
            queue_path,
            inventory_path,
            file_groups_path,
            artifact_path,
            batch_path,
            claim_next,
            complete_when_exhausted,
            diagnostics_path,
        } => {
            let queue_path = absolute(queue_path)?;
            let diagnostics_path = diagnostics_path.map(absolute).transpose()?;
            emit_workflow_result(
                &review_work::complete_batch_from_file_with_options_and_diagnostics(
                    &queue_path,
                    &absolute(inventory_path)?,
                    &absolute(file_groups_path)?,
                    &absolute(artifact_path)?,
                    &absolute(batch_path)?,
                    claim_next,
                    complete_when_exhausted,
                    diagnostics_path.as_deref(),
                    clock,
                )?,
                &queue_path,
                "complete-review-batch",
            )
        }
        ReviewExecutionCommand::CompleteReviewDetection {
            queue_path,
            inventory_path,
            file_groups_path,
            artifact_path,
            diagnostics_path,
        } => {
            let queue_path = absolute(queue_path)?;
            let inventory_path = absolute(inventory_path)?;
            let file_groups_path = absolute(file_groups_path)?;
            let artifact_path = absolute(artifact_path)?;
            let result = if let Some(diagnostics_path) = diagnostics_path {
                review_work::complete_detection_with_diagnostics(
                    &queue_path,
                    &inventory_path,
                    &file_groups_path,
                    &artifact_path,
                    &absolute(diagnostics_path)?,
                    clock,
                )
            } else {
                review_work::complete_detection(
                    &queue_path,
                    &inventory_path,
                    &file_groups_path,
                    &artifact_path,
                    clock,
                )
            }?;
            Ok(serde_json::to_string(&result)?)
        }
    }
}

/// Dispatches the `ReviewWriteups` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_review_writeups(
    command: ReviewWriteupsCommand,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        ReviewWriteupsCommand::ListPendingWriteups {
            queue_path,
            manifest_path,
            reviewer_id,
            after,
            cursor,
            limit,
        } => {
            if let Some(queue_path) = queue_path {
                let queue_path = absolute(queue_path)?;
                emit_workflow_result(
                    &review_work::list_pending_writeups(&queue_path, after, limit, clock)?,
                    &queue_path,
                    "list-pending-writeups",
                )
            } else {
                let manifest_path = absolute(manifest_path.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Manifest mode requires --manifest-path",
                    )
                })?)?;
                emit_workflow_result(
                    &review_work::list_pending_writeups_for_manifest(
                        &manifest_path,
                        (!reviewer_id.is_empty()).then_some(reviewer_id.as_slice()),
                        cursor.as_deref(),
                        limit,
                        clock,
                    )?,
                    &manifest_path,
                    "list-pending-writeups",
                )
            }
        }
        ReviewWriteupsCommand::GetPendingWriteup {
            queue_path,
            writeup_id,
            staging_path,
        } => {
            let queue_path = absolute(queue_path)?;
            emit_workflow_result(
                &review_work::get_pending_writeup(
                    &queue_path,
                    &writeup_id,
                    staging_path
                        .as_deref()
                        .map(absolute)
                        .transpose()?
                        .as_deref(),
                    clock,
                )?,
                &queue_path,
                "get-pending-writeup",
            )
        }
        ReviewWriteupsCommand::EnqueueWriteup {
            queue_path,
            artifact_path,
            group_id,
            assessment_path,
            writeup_id,
        } => Ok(serde_json::to_string(&review_work::enqueue_writeup(
            &absolute(queue_path)?,
            &absolute(artifact_path)?,
            &group_id,
            &absolute(assessment_path)?,
            writeup_id.as_deref(),
            clock,
        )?)?),
        ReviewWriteupsCommand::FailReviewWorker {
            queue_path,
            reason,
            reason_path,
            attempt_key,
            claims_path,
            reviewer_id,
        } => {
            let reason = choose_text(reason, reason_path, "Failure requires reason")?;
            let queue_path = absolute(queue_path)?;
            let result = if let Some(attempt_key) = attempt_key {
                review_work::set_failure_for_attempt(
                    &queue_path,
                    &absolute(claims_path.ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Failure attempt requires an authoritative claims path",
                        )
                    })?)?,
                    &reviewer_id.ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Failure attempt requires a reviewer identity",
                        )
                    })?,
                    &attempt_key,
                    &reason,
                    clock,
                )?
            } else {
                review_work::set_failure(&queue_path, &reason, clock)?
            };
            Ok(serde_json::to_string(&result)?)
        }

        ReviewWriteupsCommand::ValidateReviewWork {
            manifest_path,
            artifact_directory,
            phase,
        } => Ok(serde_json::to_string(&review_work::validate_phase(
            &absolute(manifest_path)?,
            &absolute(artifact_directory)?,
            phase.native(),
            clock,
        )?)?),
        ReviewWriteupsCommand::ListUsedFocusAreas {
            manifest_path,
            offset,
            limit,
            max_bytes,
            expected_manifest_sha256,
        } => {
            let manifest_path = absolute(manifest_path)?;
            let result = review_work::list_used_focus_areas(
                &manifest_path,
                offset,
                limit,
                max_bytes,
                expected_manifest_sha256.as_deref(),
                clock,
            )?;
            emit_workflow_result(&result, &manifest_path, "list-used-focus-areas")
        }
    }
}

/// Dispatches focus-area leaf commands on an independent stack frame.
///
/// This boundary keeps the larger leaf payload and its dispatch match separate
/// from the remaining worker preparation commands on bounded-stack platforms.
#[inline(never)]
fn run_focus_area_leaf(
    command: FocusAreaLeafCommand,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        FocusAreaLeafCommand::PrepareFocusAreaLeaf {
            stage: FocusAreaLeafPreparationStage::ReferenceExpansion,
            session_state,
            reference_id,
            skill_root,
            output_path,
        } => Ok(serde_json::to_string(
            &focus_area_leaf::prepare_reference_expansion(
                &focus_area_leaf::PrepareReferenceExpansionOptions {
                    preparation_state: &absolute(session_state)?,
                    reference_id: &reference_id,
                    skill_root: &absolute(skill_root)?,
                    executable: &absolute(std::env::current_exe()?)?,
                    output_path: &absolute(output_path)?,
                },
                clock,
            )?,
        )?),
        FocusAreaLeafCommand::ValidateFocusAreaLeaf {
            stage: FocusAreaLeafValidationStage::ReferenceExpansion,
            session_state,
            assignment_path,
            skill_root,
        } => Ok(serde_json::to_string(
            &focus_area_leaf::validate_reference_expansion(
                &absolute(session_state)?,
                &absolute(assignment_path)?,
                &absolute(skill_root)?,
                &absolute(std::env::current_exe()?)?,
                clock,
            )?,
        )?),
        FocusAreaLeafCommand::ValidateFocusAreaLeaf {
            stage: FocusAreaLeafValidationStage::ChapterCategorization,
            session_state,
            assignment_path,
            skill_root,
        } => Ok(serde_json::to_string(
            &focus_area_leaf::validate_chapter_categorization(
                &absolute(session_state)?,
                &absolute(assignment_path)?,
                &absolute(skill_root)?,
                &absolute(std::env::current_exe()?)?,
                clock,
            )?,
        )?),
        FocusAreaLeafCommand::PrepareFocusAreaLeafBatch {
            stage,
            session_state,
            skill_root,
            assignment_paths_file,
            map_path,
            selection_path,
        } => {
            let session_state = absolute(session_state)?;
            let skill_root = absolute(skill_root)?;
            let assignment_paths_file = assignment_paths_file.map(absolute).transpose()?;
            let map_path = map_path.map(absolute).transpose()?;
            let selection_path = selection_path.map(absolute).transpose()?;
            Ok(serde_json::to_string(
                &focus_area_leaf::prepare_focus_area_leaf_batch(
                    &focus_area_leaf::PrepareFocusAreaLeafBatchOptions {
                        preparation_state: &session_state,
                        stage: stage.native(),
                        skill_root: &skill_root,
                        executable: &absolute(std::env::current_exe()?)?,
                        assignment_paths_file: assignment_paths_file.as_deref(),
                        map_path: map_path.as_deref(),
                        selection_path: selection_path.as_deref(),
                    },
                    clock,
                )?,
            )?)
        }
        FocusAreaLeafCommand::PrepareFocusAreaLeafHandback {
            session_state,
            batch_manifest_path,
            skill_root,
            continuation_gate,
            blocker,
            output_path,
        } => {
            let batch_manifest_path = absolute(batch_manifest_path)?;
            let output_path = output_path.map(absolute).transpose()?.unwrap_or_else(|| {
                let name = batch_manifest_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("leaf-batch.manifest.json");
                let batch_id = name.strip_suffix(".manifest.json").unwrap_or("leaf-batch");
                batch_manifest_path
                    .parent()
                    .unwrap_or_else(|| Path::new(""))
                    .join(format!("{batch_id}.handback.json"))
            });
            Ok(serde_json::to_string(
                &focus_area_leaf::prepare_focus_area_leaf_handback(
                    &focus_area_leaf::PrepareFocusAreaLeafHandbackOptions {
                        preparation_state: &absolute(session_state)?,
                        batch_manifest_path: &batch_manifest_path,
                        skill_root: &absolute(skill_root)?,
                        executable: &absolute(std::env::current_exe()?)?,
                        continuation_gate: continuation_gate.as_deref(),
                        blocker: &blocker,
                        output_path: &output_path,
                    },
                    clock,
                )?,
            )?)
        }
        FocusAreaLeafCommand::ValidateFocusAreaLeafBatch {
            session_state,
            batch_manifest_path,
            handback_path,
            skill_root,
            expected_manifest_sha256,
            after,
            limit,
            max_bytes,
        } => {
            let session_state = absolute(session_state)?;
            let skill_root = absolute(skill_root)?;
            let executable = absolute(std::env::current_exe()?)?;
            let batch_manifest_path = batch_manifest_path.map(absolute).transpose()?;
            if let Some(handback_path) = handback_path {
                Ok(serde_json::to_string(
                    &focus_area_leaf::validate_focus_area_leaf_batch_from_handback(
                        &session_state,
                        &absolute(handback_path)?,
                        batch_manifest_path.as_deref(),
                        &skill_root,
                        &executable,
                        expected_manifest_sha256.as_deref(),
                        after.as_deref(),
                        limit,
                        max_bytes,
                        clock,
                    )?,
                )?)
            } else {
                Ok(serde_json::to_string(
                    &focus_area_leaf::validate_focus_area_leaf_batch_with_manifest_sha256(
                        &session_state,
                        batch_manifest_path.as_deref().ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidInput,
                                "Batch manifest path is required",
                            )
                        })?,
                        &skill_root,
                        &executable,
                        expected_manifest_sha256.as_deref(),
                        after.as_deref(),
                        limit,
                        max_bytes,
                        clock,
                    )?,
                )?)
            }
        }
        FocusAreaLeafCommand::RecordFocusAreaLeafDispatch {
            session_state,
            batch_manifest_path,
            item_id,
            operation,
            dispatch_attempt_token,
            agent_id,
            outcome,
        } => Ok(serde_json::to_string(
            &focus_area_leaf::record_focus_area_leaf_dispatch(
                &absolute(session_state)?,
                &absolute(batch_manifest_path)?,
                &item_id,
                operation.name(),
                dispatch_attempt_token.as_deref(),
                agent_id.as_deref(),
                outcome.map(FocusAreaLeafDispatchOutcome::name),
                clock,
            )?,
        )?),
        FocusAreaLeafCommand::ReconcileFocusAreaLeafBatch {
            session_state,
            batch_manifest_path,
            skill_root,
            continuation_output_path,
        } => {
            let session_state = absolute(session_state)?;
            let batch_manifest_path = absolute(batch_manifest_path)?;
            let skill_root = absolute(skill_root)?;
            let continuation_output_path = continuation_output_path.map(absolute).transpose()?;
            Ok(serde_json::to_string(
                &focus_area_leaf::reconcile_focus_area_leaf_batch(
                    &session_state,
                    &batch_manifest_path,
                    &skill_root,
                    &absolute(std::env::current_exe()?)?,
                    continuation_output_path.as_deref(),
                    clock,
                )?,
            )?)
        }
    }
}

/// Dispatches the `WorkerPreparation` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_worker_preparation(
    command: WorkerPreparationCommand,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        WorkerPreparationCommand::PrepareCategorizationShards {
            session_state,
            skill_root,
            after,
            limit,
            max_bytes,
        } => {
            let session_state = absolute(session_state)?;
            let skill_root = absolute(skill_root)?;
            let result = focus_area_leaf::prepare_categorization_shards(
                &focus_area_leaf::PrepareCategorizationShardsOptions {
                    preparation_state: &session_state,
                    skill_root: &skill_root,
                    executable: &absolute(std::env::current_exe()?)?,
                    after,
                    limit,
                    max_bytes,
                },
                clock,
            )?;
            emit_focus_result(&result, &session_state, "prepare-categorization-shards")
        }

        WorkerPreparationCommand::PrepareVerificationShards {
            session_state,
            map_path,
            skill_root,
            selection_path,
            after,
            limit,
            max_bytes,
        } => {
            let session_state = absolute(session_state)?;
            let map_path = absolute(map_path)?;
            let skill_root = absolute(skill_root)?;
            let selection_path = selection_path.map(absolute).transpose()?;
            let result = focus_area_leaf::prepare_verification_shards(
                &focus_area_leaf::PrepareVerificationShardsOptions {
                    preparation_state: &session_state,
                    map_path: &map_path,
                    skill_root: &skill_root,
                    executable: &absolute(std::env::current_exe()?)?,
                    selection_path: selection_path.as_deref(),
                    after: after.as_deref(),
                    limit,
                    max_bytes,
                },
                clock,
            )?;
            emit_focus_result(&result, &session_state, "prepare-verification-shards")
        }

        WorkerPreparationCommand::PrepareVerificationFinalizer {
            session_state,
            map_path,
            skill_root,
        } => Ok(serde_json::to_string(
            &focus_area_leaf::prepare_verification_finalizer(
                &focus_area_leaf::PrepareVerificationFinalizerOptions {
                    preparation_state: &absolute(session_state)?,
                    map_path: &absolute(map_path)?,
                    skill_root: &absolute(skill_root)?,
                    executable: &absolute(std::env::current_exe()?)?,
                },
                clock,
            )?,
        )?),

        WorkerPreparationCommand::ValidateLearningProposals { path } => {
            let path = absolute(path)?;
            let validated = learning::validate_learning_proposals(&path, clock)?;
            let items: Vec<_> = validated
                .proposal_sha256
                .iter()
                .map(|(proposal_id, proposal_sha256)| {
                    json!({"proposalId": proposal_id, "proposalSha256": proposal_sha256})
                })
                .collect();
            let result = json!({
                "valid": true,
                "proposalsPath": path,
                "proposalsSha256": validated.proposals_sha256,
                "proposalDigests": items
            });
            let spill_directory = path.parent().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Learning proposals path requires a parent",
                )
            })?;
            emit_bounded_json(
                &result,
                spill_directory,
                "validate-learning-proposals",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        WorkerPreparationCommand::ValidateLearningPlan { path } => Ok(serde_json::to_string(
            &learning::validate_learning_plan(&absolute(path)?, clock)?,
        )?),
        WorkerPreparationCommand::BuildLearningPlan {
            proposals_path,
            output_path,
            proposal_ids,
            adjustments_path,
            replace,
        } => Ok(serde_json::to_string(
            &learning::build_approved_learning_plan(
                &learning::BuildLearningPlanOptions {
                    proposals_path: &absolute(proposals_path)?,
                    output_path: &absolute(output_path)?,
                    proposal_ids: &proposal_ids,
                    adjustments_path: adjustments_path.map(absolute).transpose()?.as_deref(),
                    replace,
                },
                clock,
            )?,
        )?),
        WorkerPreparationCommand::LearningSummary {
            session_state,
            manifest_path,
            audit_decisions_path,
            audit_feedback_path,
            findings_path,
            output_path,
        } => {
            let session_state = absolute(session_state)?;
            let summary = learning_summary::build_learning_summary(
                &learning_summary::LearningSummaryOptions {
                    session_state: &session_state,
                    manifest_path: manifest_path
                        .as_deref()
                        .map(absolute)
                        .transpose()?
                        .as_deref(),
                    audit_decisions_path: audit_decisions_path
                        .as_deref()
                        .map(absolute)
                        .transpose()?
                        .as_deref(),
                    audit_feedback_path: audit_feedback_path
                        .as_deref()
                        .map(absolute)
                        .transpose()?
                        .as_deref(),
                    findings_path: findings_path
                        .as_deref()
                        .map(absolute)
                        .transpose()?
                        .as_deref(),
                    output_path: output_path.as_deref().map(absolute).transpose()?.as_deref(),
                },
                clock,
            )?;
            if let Some(output_path) = output_path {
                let bounded = json!({
                    "schemaVersion": summary.schema_version,
                    "outputPath": absolute(output_path)?,
                    "hasLearningSignals": summary.has_learning_signals,
                    "signalCounts": summary.signal_counts,
                    "evidenceGaps": summary.evidence_gaps
                });
                Ok(serde_json::to_string(&bounded)?)
            } else {
                emit_bounded_json(
                    &serde_json::to_value(&summary)?,
                    &session_state,
                    "learning-summary",
                    DEFAULT_OUTPUT_BUDGET_BYTES,
                )
            }
        }
        WorkerPreparationCommand::PrepareNextReviewers {
            manifest_path,
            session_state,
            output_directory,
            skill_root,
            count,
            context_path,
            max_bytes,
            expected_commit,
            expected_generation,
        } => {
            if !skill_root.is_absolute() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Skill root must be an explicit absolute path",
                ));
            }
            let output_directory = absolute(output_directory)?;
            let context_path = context_path.map(absolute).transpose()?;
            let manifest_path = absolute(manifest_path)?;
            let session_state = absolute(session_state)?;
            let skill_root = absolute(skill_root)?;
            require_directory_arg("--skill-root", &skill_root)?;
            let executable = absolute(std::env::current_exe()?)?;
            let result = worker_input::prepare_next_reviewers(
                &worker_input::PrepareNextReviewersOptions {
                    manifest_path: &manifest_path,
                    session_state: &session_state,
                    output_directory: &output_directory,
                    skill_root: &skill_root,
                    executable: &executable,
                    count,
                    context_path: context_path.as_deref(),
                    max_bytes,
                    expected_commit: expected_commit.as_deref(),
                    expected_generation,
                },
                clock,
            )?;
            emit_bounded_json(
                &result,
                &output_directory,
                "prepare-next-reviewers",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        WorkerPreparationCommand::PrepareNextWriteups {
            manifest_path,
            session_state,
            output_directory,
            skill_root,
            count,
            cursor,
            context_path,
            max_bytes,
            expected_commit,
            expected_generation,
        } => {
            let output_directory = absolute(output_directory)?;
            let context_path = context_path.map(absolute).transpose()?;
            let result = worker_input::prepare_next_writeups(
                &worker_input::PrepareNextWriteupsOptions {
                    manifest_path: &absolute(manifest_path)?,
                    session_state: &absolute(session_state)?,
                    output_directory: &output_directory,
                    skill_root: &absolute(skill_root)?,
                    executable: &absolute(std::env::current_exe()?)?,
                    count,
                    cursor: cursor.as_deref(),
                    context_path: context_path.as_deref(),
                    max_bytes,
                    expected_commit: expected_commit.as_deref(),
                    expected_generation,
                },
                clock,
            )?;
            emit_bounded_json(
                &result,
                &output_directory,
                "prepare-next-writeups",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        WorkerPreparationCommand::PrepareNextFilterGroups {
            filter_manifest_path,
            session_state,
            output_directory,
            skill_root,
            count,
            context_path,
            max_bytes,
            expected_commit,
            expected_generation,
        } => {
            let output_directory = absolute(output_directory)?;
            let context_path = context_path.map(absolute).transpose()?;
            let filter_manifest_path = absolute(filter_manifest_path)?;
            let session_state = absolute(session_state)?;
            let skill_root = absolute(skill_root)?;
            require_directory_arg("--skill-root", &skill_root)?;
            let executable = absolute(std::env::current_exe()?)?;
            let result = worker_input::prepare_next_filter_groups(
                &worker_input::PrepareNextFilterGroupsOptions {
                    filter_manifest_path: &filter_manifest_path,
                    session_state: &session_state,
                    output_directory: &output_directory,
                    skill_root: &skill_root,
                    executable: &executable,
                    count,
                    context_path: context_path.as_deref(),
                    max_bytes,
                    expected_commit: expected_commit.as_deref(),
                    expected_generation,
                },
                clock,
            )?;
            emit_bounded_json(
                &result,
                &output_directory,
                "prepare-next-filter-groups",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }

        WorkerPreparationCommand::PrepareWriteupAssignments {
            manifest_path,
            session_state,
            output_directory,
            skill_root,
            item,
            context_path,
            max_bytes,
            expected_commit,
            expected_generation,
        } => {
            if !skill_root.is_absolute() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Skill root must be an explicit absolute path",
                ));
            }
            let items = item
                .iter()
                .map(|item| {
                    let (reviewer_id, writeup_id) = item.split_once(':').ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Writeup --item must use reviewerId:writeupId",
                        )
                    })?;
                    Ok((reviewer_id.to_owned(), writeup_id.to_owned()))
                })
                .collect::<Result<Vec<_>, AppError>>()?;
            let output_directory = absolute(output_directory)?;
            let skill_root = absolute(skill_root)?;
            require_directory_arg("--skill-root", &skill_root)?;
            let result = worker_input::prepare_writeup_assignments(
                &worker_input::PrepareWriteupAssignmentsOptions {
                    manifest_path: &absolute(manifest_path)?,
                    session_state: &absolute(session_state)?,
                    output_directory: &output_directory,
                    skill_root: &skill_root,
                    executable: &absolute(std::env::current_exe()?)?,
                    items: &items,
                    context_path: context_path
                        .as_deref()
                        .map(absolute)
                        .transpose()?
                        .as_deref(),
                    max_bytes,
                    expected_commit: expected_commit.as_deref(),
                    expected_generation,
                },
                clock,
            )?;
            emit_bounded_json(
                &result,
                &output_directory,
                "prepare-writeup-assignments",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }

        WorkerPreparationCommand::PrepareAdjudicatorAssignments {
            candidates_path,
            reviewer_directory,
            session_state,
            scope_path,
            output_directory,
            skill_root,
            manifest_path,
            context_path,
            cluster_index,
            repository_instructions,
            include_pre_existing,
            max_bytes,
            expected_commit,
            expected_generation,
        } => {
            if !skill_root.is_absolute() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Skill root must be an explicit absolute path",
                ));
            }
            let output_directory = absolute(output_directory)?;
            let skill_root = absolute(skill_root)?;
            require_directory_arg("--skill-root", &skill_root)?;
            let manifest_path = manifest_path.map(absolute).transpose()?;
            let session_state = absolute(session_state)?;
            let reviewer_directory = reviewer_directory
                .map(absolute)
                .transpose()?
                .unwrap_or_else(|| session_state.join("findings"));
            let result = worker_input::prepare_adjudicator_assignments(
                &worker_input::PrepareAdjudicatorAssignmentsOptions {
                    candidates_path: &absolute(candidates_path)?,
                    reviewer_directory: &reviewer_directory,
                    session_state: &session_state,
                    scope_path: scope_path.as_deref().map(absolute).transpose()?.as_deref(),
                    output_directory: &output_directory,
                    skill_root: &skill_root,
                    executable: &absolute(std::env::current_exe()?)?,
                    manifest_path: manifest_path.as_deref(),
                    context_path: context_path
                        .as_deref()
                        .map(absolute)
                        .transpose()?
                        .as_deref(),
                    cluster_indices: &cluster_index,
                    repository_instructions,
                    include_pre_existing,
                    max_bytes,
                    expected_commit: expected_commit.as_deref(),
                    expected_generation,
                },
                clock,
            )?;
            emit_bounded_json(
                &result,
                &output_directory,
                "prepare-adjudicator-assignments",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        WorkerPreparationCommand::WorkerAssignment(command) => {
            run_worker_assignment(*command, clock)
        }
    }
}

/// Dispatches the argument-heavy worker assignment parser separately.
///
/// Keeping this frame separate prevents the source expectation fields from
/// growing the surrounding worker preparation builder's stack usage.
#[inline(never)]
fn run_worker_assignment(
    command: WorkerAssignmentCommand,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let WorkerAssignmentCommand::WorkerAssignment {
        phase,
        session_state,
        scope_path,
        output_directory,
        skill_root,
        manifest_path,
        shard_manifest_path,
        shard_id,
        reviewer_id,
        writeup_id,
        filter_manifest_path,
        group_id,
        candidates_path,
        cluster_index,
        reviewer_directory,
        context_path,
        continuation_path,
        resume,
        repository_instructions,
        include_pre_existing,
        expected_commit,
        expected_generation,
    } = command;
    if !skill_root.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Skill root must be an explicit absolute path",
        ));
    }
    let skill_root = absolute(skill_root)?;
    require_directory_arg("--skill-root", &skill_root)?;
    let executable = absolute(std::env::current_exe()?)?;
    let manifest_path = manifest_path.map(absolute).transpose()?;
    let shard_manifest_path = shard_manifest_path.map(absolute).transpose()?;
    let filter_manifest_path = filter_manifest_path.map(absolute).transpose()?;
    let context_path = context_path.map(absolute).transpose()?;
    let scope_path = scope_path.map(absolute).transpose()?;
    let result = worker_input::create_assignment_with_expectations(
        &worker_input::AssignmentOptions {
            phase: phase.name(),
            session_state: &absolute(session_state)?,
            scope_path: scope_path.as_deref(),
            output_directory: &absolute(output_directory)?,
            skill_root: &skill_root,
            executable: &executable,
            manifest_path: manifest_path.as_deref(),
            shard_manifest_path: shard_manifest_path.as_deref(),
            shard_id: shard_id.as_deref(),
            reviewer_id: reviewer_id.as_deref(),
            writeup_id: writeup_id.as_deref(),
            filter_manifest_path: filter_manifest_path.as_deref(),
            group_id: group_id.as_deref(),
            candidates_path: candidates_path
                .as_deref()
                .map(absolute)
                .transpose()?
                .as_deref(),
            cluster_index,
            reviewer_directory: reviewer_directory
                .as_deref()
                .map(absolute)
                .transpose()?
                .as_deref(),
            context_path: context_path.as_deref(),
            continuation_path: continuation_path.as_deref(),
            resume,
            repository_instructions,
            include_pre_existing,
        },
        expected_commit.as_deref(),
        expected_generation,
        clock,
    )?;
    Ok(serde_json::to_string(&result)?)
}

/// Dispatches the `WorkerUtilities` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_worker_utilities(
    command: WorkerUtilitiesCommand,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        WorkerUtilitiesCommand::WorkerDocument {
            assignment_path,
            document_id,
            offset,
            all,
            max_bytes,
        } => {
            let assignment_path = absolute(assignment_path)?;
            let result = if all {
                worker_input::read_documents(
                    &assignment_path,
                    document_id.as_deref(),
                    offset,
                    max_bytes,
                    clock,
                )?
            } else {
                let document_id = document_id.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Worker document requires --document-id",
                    )
                })?;
                worker_input::read_document_with_limit(
                    &assignment_path,
                    &document_id,
                    offset,
                    max_bytes,
                    clock,
                )?
            };
            Ok(serde_json::to_string(&result)?)
        }
        WorkerUtilitiesCommand::Render { request_path } => {
            let bytes = read_bytes(&absolute(request_path)?, clock)?.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Rendering request is missing",
                )
            })?;
            Ok(serde_json::to_string(&markdown::render_json(&bytes)?)?)
        }
        WorkerUtilitiesCommand::RenderMarkdownFiles { request_path } => {
            let bytes = read_bytes(&absolute(request_path)?, clock)?.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Rendering request is missing",
                )
            })?;
            Ok(serde_json::to_string(&markdown::render_files_json(
                &bytes, clock,
            )?)?)
        }
        WorkerUtilitiesCommand::ValidateOverview { path, context_path } => {
            Ok(serde_json::to_string(&overview_validation::validate(
                &path,
                context_path.as_deref(),
                &ss_ai_review::validate_overview_structure,
                clock,
            )?)?)
        }
        WorkerUtilitiesCommand::PrepareMarkdown {
            path,
            output_directory,
            combined_path,
            audit_document_path,
            finding_id,
            destination,
            context_path,
            policy_decisions_path,
            overview_path,
        } => Ok(serde_json::to_string(&markdown_preparation::prepare(
            &markdown_preparation::Options {
                path: &path,
                output_directory: &output_directory,
                combined_path: combined_path.as_deref(),
                audit_document_path: audit_document_path.as_deref(),
                finding_ids: &finding_id,
                destination: destination.name(),
                context_path: context_path.as_deref(),
                decisions_path: policy_decisions_path.as_deref(),
                overview_path: overview_path.as_deref(),
            },
            clock,
        )?)?),
        WorkerUtilitiesCommand::ResolveAnchor { request_path } => Ok(serde_json::to_string(
            &anchors::resolve_request_path(&absolute(request_path)?, clock)?,
        )?),
    }
}

/// Dispatches the `Audit` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_audit(
    command: AuditCommand,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    match command {
        AuditCommand::AuditAddDecisions {
            path,
            plan_path,
            item_path,
            audit_feedback_path,
            policy_classification,
            recorded_utc,
            shard_manifest_path,
            shard_id,
            allow_partial_subset,
        } => {
            let audit_feedback_path = audit_feedback_path.map(absolute).transpose()?;
            let path = absolute(path)?;
            let result = match (plan_path, item_path) {
                (Some(plan), None) => {
                    let plan = absolute(plan)?;
                    if let (Some(shard_manifest_path), Some(shard_id)) =
                        (shard_manifest_path, shard_id)
                    {
                        audit::add_shard_decisions(
                            &path,
                            &plan,
                            &absolute(shard_manifest_path)?,
                            &shard_id,
                            allow_partial_subset,
                            &recorded_utc,
                            clock,
                        )?
                    } else {
                        audit::add_decisions(
                            &path,
                            &plan,
                            audit_feedback_path.as_deref(),
                            policy_classification,
                            &recorded_utc,
                            clock,
                        )?
                    }
                }
                (None, Some(item)) => audit::add_decision(
                    &path,
                    &absolute(item)?,
                    audit_feedback_path.as_deref(),
                    policy_classification,
                    &recorded_utc,
                    clock,
                )?,
                _ => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Specify one decision input",
                    ));
                }
            };
            Ok(serde_json::to_string(&result)?)
        }
        AuditCommand::AuditPrepareClassificationShards {
            session_state,
            artifact_path,
            decisions_path,
            manifest_path,
            scope_path,
            context_path,
            output_directory,
            max_items,
            max_bytes,
        } => {
            let output_directory = absolute(output_directory)?;
            let context_path = context_path.map(absolute).transpose()?;
            let result = audit::prepare_classification_shards(
                &absolute(session_state)?,
                &absolute(artifact_path)?,
                &absolute(decisions_path)?,
                &absolute(manifest_path)?,
                &absolute(scope_path)?,
                context_path.as_deref(),
                &output_directory,
                max_items,
                max_bytes,
                clock,
            )?;
            emit_bounded_json(
                &result,
                &output_directory,
                "audit-prepare-classification-shards",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        AuditCommand::AuditPollClassification {
            artifact_path,
            decisions_path,
        } => {
            let decisions_path = absolute(decisions_path)?;
            let spill_directory = decisions_path.parent().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Decision path requires a parent directory",
                )
            })?;
            emit_bounded_json(
                &audit::poll_classification(&absolute(artifact_path)?, &decisions_path, clock)?,
                spill_directory,
                "audit-poll-classification",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        AuditCommand::AuditAddFeedback {
            path,
            findings_path,
            response_id,
            finding_id,
            text_path,
        } => {
            audit::add_feedback(
                &absolute(path)?,
                &absolute(findings_path)?,
                &response_id,
                &finding_id,
                &absolute(text_path)?,
                clock,
            )?;
            Ok(serde_json::to_string(&json!({
                "status": "Recorded", "findingId": finding_id, "responseId": response_id
            }))?)
        }
        AuditCommand::AuditGetFeedback { path, finding_id } => Ok(serde_json::to_string(
            &audit::get_feedback(&absolute(path)?, &finding_id, clock)?,
        )?),
        AuditCommand::AuditTestMergeApproval {
            path,
            pull_request_url,
            source_commit,
        } => Ok(serde_json::to_string(&audit::test_merge_approval(
            &absolute(path)?,
            &pull_request_url,
            &source_commit,
            clock,
        )?)?),
        AuditCommand::AuditSetMergeApproval {
            path,
            context_path,
            approve,
            carry_forward,
            previous_context_path,
        } => {
            let context_path = absolute(context_path)?;
            let previous_context_path = previous_context_path.map(absolute).transpose()?;
            let result = audit::set_merge_approval(
                &absolute(path)?,
                &context_path,
                approve,
                previous_context_path.as_deref(),
                carry_forward,
                clock,
            )?;
            Ok(serde_json::to_string(&result)?)
        }
        AuditCommand::AuditSetMergeApprovalValues {
            path,
            context_path,
            approve,
            carry_forward,
            previous_context_path,
        } => {
            let previous_context_path = previous_context_path.map(absolute).transpose()?;
            let result = audit::set_merge_approval_from_files(
                &absolute(path)?,
                &absolute(context_path)?,
                approve,
                previous_context_path.as_deref(),
                carry_forward,
                clock,
            )?;
            Ok(serde_json::to_string(&result)?)
        }
        AuditCommand::Approved { command } => match command {
            ApprovedCommand::Build {
                path,
                decisions_path,
                output_path,
                context_path,
                repository_path,
            } => {
                let context_path = context_path.map(absolute).transpose()?;
                let repository_path = repository_path.map(absolute).transpose()?;
                if let Some(repository_path) = &repository_path {
                    require_directory_arg("--repository-path", repository_path)?;
                }
                Ok(serde_json::to_string(&approved::build_approved(
                    &absolute(path)?,
                    &absolute(decisions_path)?,
                    &absolute(output_path)?,
                    context_path.as_deref(),
                    repository_path.as_deref(),
                    clock,
                    process,
                )?)?)
            }
            ApprovedCommand::Check { path, context_path } => {
                let context_path = context_path.map(absolute).transpose()?;
                approved::check_approved(&absolute(path)?, context_path.as_deref(), clock)?;
                Ok(serde_json::to_string(&json!({"status": "Valid"}))?)
            }
            ApprovedCommand::CheckRequest { request_path } => {
                approved::check_approved_request_path(&absolute(request_path)?, clock)?;
                Ok(serde_json::to_string(&json!({"status": "Valid"}))?)
            }
        },
    }
}

/// Dispatches the `Finding` command family on an independent stack frame.
///
/// Keeping this frame separate bounds debug-build locals after the CLI graph
/// has moved each command family's payload onto the heap.
#[inline(never)]
fn run_finding(command: FindingCommand, clock: &dyn Clock) -> Result<String, AppError> {
    match command {
        FindingCommand::PlanInitialize { kind, path } => {
            let path = absolute(path)?;
            workflow_plan::initialize(kind.native(), &path, clock)?;
            Ok(serde_json::to_string(&json!({
                "status": "Created", "path": path, "kind": kind.name()
            }))?)
        }
        FindingCommand::PlanAppend {
            kind,
            path,
            item_path,
            replace_index,
        } => {
            let path = absolute(path)?;
            let item_path = absolute(item_path)?;
            workflow_plan::append(kind.native(), &path, &item_path, replace_index, clock)?;
            Ok(serde_json::to_string(&json!({
                "status": "Recorded", "path": path, "kind": kind.name()
            }))?)
        }
        FindingCommand::PlanWrite {
            kind,
            path,
            draft_path,
            shard_manifest_path,
            shard_id,
            allow_partial_subset,
        } => {
            let path = absolute(path)?;
            let shard_manifest_path = shard_manifest_path.map(absolute).transpose()?;
            let item_count = workflow_plan::write_from_draft(
                kind.native(),
                &path,
                &absolute(draft_path)?,
                shard_manifest_path.as_deref(),
                shard_id.as_deref(),
                allow_partial_subset,
                clock,
            )?;
            Ok(serde_json::to_string(&json!({
                "status": "Written",
                "path": path,
                "kind": kind.name(),
                "itemCount": item_count
            }))?)
        }
        FindingCommand::InitializeFinding {
            output_directory,
            reviewer_id,
            focus_area,
            force,
            resume,
            queue_path,
        } => {
            let artifact_path = absolute(output_directory)?.join(format!("{reviewer_id}.json"));
            let (document, resumed_existing) = match queue_path {
                Some(queue_path) => {
                    let result = findings::initialize_with_queue_result(
                        &artifact_path,
                        &reviewer_id,
                        &focus_area,
                        force,
                        resume,
                        &absolute(queue_path)?,
                        clock,
                    )?;
                    (result.artifact, result.resumed_existing)
                }
                None if !resume => (
                    findings::initialize(&artifact_path, &reviewer_id, &focus_area, force, clock)?,
                    false,
                ),
                None => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Resume requires a file-group journal",
                    ));
                }
            };
            let count = document
                .get("findings")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Finding artifact lacks findings",
                    )
                })?
                .len();
            Ok(serde_json::to_string(&json!({
                "artifactPath": artifact_path, "reviewerId": reviewer_id,
                "findingCount": count, "resumedExisting": resumed_existing
            }))?)
        }
        FindingCommand::AddFinding {
            artifact_path,
            finding_path,
            context_path,
            origin,
            source_id,
            queue_path,
            writeup_id,
            diagnostics_path,
        } => {
            let artifact_path = absolute(artifact_path)?;
            let finding_path = absolute(finding_path)?;
            let context_path = context_path.map(absolute).transpose()?;
            let (finding_id, diagnostics_error) = match (queue_path, writeup_id) {
                (Some(queue_path), Some(writeup_id)) => {
                    let queue_path = absolute(queue_path)?;
                    if let Some(diagnostics_path) = diagnostics_path {
                        findings::add_writeup_with_diagnostics(
                            &artifact_path,
                            &queue_path,
                            &writeup_id,
                            &finding_path,
                            context_path.as_deref(),
                            &origin,
                            &source_id,
                            &absolute(diagnostics_path)?,
                            clock,
                        )?
                    } else {
                        (
                            findings::add_writeup(
                                &artifact_path,
                                &queue_path,
                                &writeup_id,
                                &finding_path,
                                context_path.as_deref(),
                                &origin,
                                &source_id,
                                clock,
                            )?,
                            None,
                        )
                    }
                }
                (None, None) => (
                    findings::add_with_context(
                        &artifact_path,
                        &finding_path,
                        context_path.as_deref(),
                        &origin,
                        &source_id,
                        clock,
                    )?,
                    None,
                ),
                _ => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "--queue-path and --writeup-id must be supplied together",
                    ));
                }
            };
            let mut result = json!({
                "artifactPath": artifact_path, "findingId": finding_id
            });
            if let Some(error) = diagnostics_error {
                result
                    .as_object_mut()
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Finding result is not an object",
                        )
                    })?
                    .insert("diagnosticsError".to_owned(), json!(error));
            }
            Ok(serde_json::to_string(&result)?)
        }
        FindingCommand::ValidateCandidates { path, index_path } => {
            let count =
                findings::validate_candidates(&absolute(path)?, &absolute(index_path)?, clock)?;
            Ok(serde_json::to_string(
                &json!({"status": "Valid", "clusterCount": count}),
            )?)
        }
        FindingCommand::ReadClusterFindings {
            reviewer_directory,
            candidates_path,
            cluster_indices,
            finding_id,
        } => {
            let reviewer_directory = absolute(reviewer_directory)?;
            let candidates_path = candidates_path.map(absolute).transpose()?;
            let result = findings::read_cluster(
                &reviewer_directory,
                candidates_path.as_deref(),
                &cluster_indices,
                &finding_id,
                clock,
            )?;
            let reviewer_root = fs::canonicalize(&reviewer_directory).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::Io,
                    "Cannot resolve reviewer directory for spill placement",
                    error,
                )
            })?;
            let candidate_root = candidates_path
                .as_deref()
                .and_then(Path::parent)
                .map(fs::canonicalize)
                .transpose()
                .map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::Io,
                        "Cannot resolve candidate directory for spill placement",
                        error,
                    )
                })?;
            let spill_directory = candidate_root
                .filter(|candidate| !candidate.starts_with(&reviewer_root))
                .or_else(|| {
                    reviewer_root
                        .parent()
                        .map(Path::to_path_buf)
                        .filter(|parent| !parent.starts_with(&reviewer_root))
                })
                .map_or_else(std::env::temp_dir, |path| {
                    // Strip Windows verbatim prefixes returned by fs::canonicalize so emitted
                    // spill paths match ordinary filesystem paths consumed by callers.
                    let text = path.to_string_lossy();
                    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
                        PathBuf::from(format!(r"\\{unc}"))
                    } else if let Some(stripped) = text.strip_prefix(r"\\?\") {
                        PathBuf::from(stripped)
                    } else {
                        path
                    }
                });
            emit_bounded_json(
                &result,
                &spill_directory,
                "read-cluster-findings",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
        FindingCommand::ValidateFindings {
            path, reviewer_id, ..
        } => {
            let result = findings::validate_artifacts(&absolute(path)?, &reviewer_id, clock)?;
            Ok(serde_json::to_string(&result)?)
        }
        FindingCommand::FindingIndex {
            reviewer_directory,
            output_path,
            manifest_path,
        } => {
            require_directory_arg("--reviewer-directory", &reviewer_directory)?;
            let manifest_path = manifest_path.map(absolute).transpose()?;
            let result = findings::build_index_result_with_manifest(
                &absolute(reviewer_directory)?,
                &absolute(output_path)?,
                manifest_path.as_deref(),
                clock,
            )?;
            Ok(serde_json::to_string(&json!({
                "outputPath": result.output_path, "artifactCount": result.artifact_count,
                "findingCount": result.finding_count
            }))?)
        }
        FindingCommand::ConsolidateFindings {
            reviewer_directory,
            output_path,
            candidates_path,
            plan_path,
            manifest_path,
            context_path,
        } => {
            require_directory_arg("--reviewer-directory", &reviewer_directory)?;
            let manifest_path = manifest_path.map(absolute).transpose()?;
            let context_path = context_path.map(absolute).transpose()?;
            let result = findings::consolidate_result_with_manifest_and_context(
                &absolute(reviewer_directory)?,
                &absolute(candidates_path)?,
                &absolute(plan_path)?,
                &absolute(output_path)?,
                manifest_path.as_deref(),
                context_path.as_deref(),
                clock,
            )?;
            Ok(serde_json::to_string(&json!({
                "outputPath": result.output_path, "findingCount": result.finding_count,
                "mergedCount": result.merged_count, "carriedOverCount": result.carried_over_count,
                "candidateClusterCount": result.candidate_cluster_count,
                "keptSeparateCount": result.kept_separate_count
            }))?)
        }
        FindingCommand::IngestAdjudicatorDrafts {
            candidates_path,
            plan_path,
            pending_reconciliation_path,
            draft_path,
            allow_reconciled,
        } => {
            let drafts = draft_path
                .iter()
                .map(absolute)
                .collect::<Result<Vec<_>, _>>()?;
            let result = findings::ingest_adjudicator_drafts(
                &absolute(candidates_path)?,
                &absolute(plan_path)?,
                &absolute(pending_reconciliation_path)?,
                &drafts,
                allow_reconciled,
                clock,
            )?;
            Ok(serde_json::to_string(&result)?)
        }
        FindingCommand::UpdateFinding {
            artifact_path,
            finding_id,
            finding_path,
            plan_path,
        } => {
            let artifact_path = absolute(artifact_path)?;
            let updates = match (finding_id, finding_path, plan_path) {
                (Some(id), Some(path), None) => vec![(id, absolute(path)?)],
                (None, None, Some(path)) => {
                    let path = absolute(path)?;
                    let plan = workflow_plan::read(workflow_plan::PlanKind::Updates, &path, clock)?;
                    let parent = path.parent().ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Update plan requires a parent directory",
                        )
                    })?;
                    plan.items()
                        .iter()
                        .map(|item| match item {
                            workflow_plan::PlanItem::Update(update) => Ok((
                                update.finding_id.clone(),
                                absolute(parent.join(&update.finding_path))?,
                            )),
                            _ => Err(fail(
                                ss_ai_runtime::ErrorKind::InvalidInput,
                                "Invalid update plan item",
                            )),
                        })
                        .collect::<Result<Vec<_>, AppError>>()?
                }
                _ => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Supply a plan or one finding and its content",
                    ));
                }
            };
            if updates.is_empty() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Update plan must not be empty",
                ));
            }
            findings::update(&artifact_path, &updates, clock)?;
            let ids: Vec<_> = updates.into_iter().map(|(id, _)| id).collect();
            Ok(serde_json::to_string(
                &json!({"artifactPath": artifact_path, "updated": ids}),
            )?)
        }
        FindingCommand::RemoveFinding {
            artifact_path,
            plan_path,
            now_utc,
        } => {
            let artifact_path = absolute(artifact_path)?;
            let plan = workflow_plan::read(
                workflow_plan::PlanKind::Removals,
                &absolute(plan_path)?,
                clock,
            )?;
            let removals = plan
                .items()
                .iter()
                .map(|item| match item {
                    workflow_plan::PlanItem::Removal(removal) => {
                        Ok((removal.finding_id.clone(), removal.reason.clone()))
                    }
                    _ => Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid removal plan item",
                    )),
                })
                .collect::<Result<Vec<_>, AppError>>()?;
            if removals.is_empty() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Removal plan must not be empty",
                ));
            }
            let clock = FixedTimestampClock {
                timestamp: now_utc,
                clock,
            };
            findings::remove(&artifact_path, &removals, &clock)?;
            let ids: Vec<_> = removals.into_iter().map(|(id, _)| id).collect();
            Ok(serde_json::to_string(
                &json!({"artifactPath": artifact_path, "removed": ids}),
            )?)
        }
        FindingCommand::ListRemovedFindings {
            artifact_path,
            index_path,
            after,
            limit,
        } => {
            let artifact_path = absolute(artifact_path)?;
            let index_path = index_path.map(absolute).transpose()?;
            let result =
                findings::list_removed(&artifact_path, index_path.as_deref(), after, limit, clock)?;
            let spill_directory = artifact_path.parent().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Artifact path requires a parent directory",
                )
            })?;
            emit_bounded_json(
                &result,
                spill_directory,
                "list-removed-findings",
                DEFAULT_OUTPUT_BUDGET_BYTES,
            )
        }
    }
}

fn choose_text(
    inline: Option<String>,
    path: Option<PathBuf>,
    missing: &'static str,
) -> Result<String, AppError> {
    match (inline, path) {
        (Some(value), None) => Ok(value),
        (None, Some(path)) => Ok(fs::read_to_string(absolute(path)?)?),
        _ => Err(fail(ss_ai_runtime::ErrorKind::InvalidInput, missing)),
    }
}

/// Reads a single-line field while preserving inline CLI argument bytes.
fn choose_single_line_text(
    inline: Option<String>,
    path: Option<PathBuf>,
    missing: &'static str,
) -> Result<String, AppError> {
    match (inline, path) {
        (Some(value), None) => Ok(value),
        (None, Some(path)) => {
            let value = fs::read_to_string(absolute(path)?)?;
            Ok(strip_single_line_ending(value))
        }
        _ => Err(fail(ss_ai_runtime::ErrorKind::InvalidInput, missing)),
    }
}

/// Removes the one line ending commonly added to a file-backed CLI field.
fn strip_single_line_ending(value: String) -> String {
    if let Some(value) = value
        .strip_suffix("\r\n")
        .or_else(|| value.strip_suffix('\n'))
    {
        value.to_owned()
    } else {
        value
    }
}

fn emit_workflow_result(
    value: &serde_json::Value,
    queue_path: &Path,
    prefix: &str,
) -> Result<String, AppError> {
    let spill_directory = queue_path.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Queue path requires a parent directory",
        )
    })?;
    emit_bounded_json(value, spill_directory, prefix, DEFAULT_OUTPUT_BUDGET_BYTES)
}

/// Emits bounded focus preparation diagnostics beside the private generation.
fn emit_focus_result(
    value: &serde_json::Value,
    session_state: &Path,
    prefix: &str,
) -> Result<String, AppError> {
    emit_bounded_json(value, session_state, prefix, DEFAULT_OUTPUT_BUDGET_BYTES)
}

/// Uses the caller's timestamp while retaining the ordinary retry wait policy.
struct FixedTimestampClock<'a> {
    timestamp: Timestamp,
    clock: &'a dyn Clock,
}

impl Clock for FixedTimestampClock<'_> {
    fn now(&self) -> Timestamp {
        self.timestamp
    }

    fn wait(&self, duration: Duration) -> Result<(), AppError> {
        self.clock.wait(duration)
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use std::num::NonZeroUsize;

    use super::{WorkflowCli, advance_claim_count};

    /// One advance-review claim must fit the single-response launch ceiling.
    #[test]
    fn advance_review_claim_batch_caps_at_eight_tasks() {
        assert_eq!(
            advance_claim_count(16, None).map(NonZeroUsize::get),
            Some(8)
        );
        assert_eq!(
            advance_claim_count(16, NonZeroUsize::new(3)).map(NonZeroUsize::get),
            Some(3)
        );
        assert_eq!(advance_claim_count(0, None), None);
    }

    /// Formatting collection-bearing commands must not panic.
    #[test]
    fn workflow_command_debug_smoke() {
        for arguments in [
            vec![
                "ss-ai workflow",
                "add-finding",
                "--artifact-path",
                "artifact.json",
                "--finding-path",
                "finding.json",
                "--origin",
                "reviewer",
                "--source-id",
                "first",
                "--source-id",
                "second",
            ],
            vec![
                "ss-ai workflow",
                "validate-findings",
                "--path",
                "reviewers",
                "--reviewer-id",
                "first",
                "--reviewer-id",
                "second",
            ],
            vec![
                "ss-ai workflow",
                "prepare-next-reviewers",
                "--manifest-path",
                "manifest.json",
                "--session-state",
                "session",
                "--output-directory",
                "attempts",
                "--skill-root",
                "skill",
                "--count",
                "2",
            ],
            vec![
                "ss-ai workflow",
                "prepare-next-filter-groups",
                "--filter-manifest-path",
                "manifest.json",
                "--session-state",
                "session",
                "--output-directory",
                "attempts",
                "--skill-root",
                "skill",
                "--count",
                "2",
            ],
            vec![
                "ss-ai workflow",
                "list-pending-writeups",
                "--manifest-path",
                "manifest.json",
                "--reviewer-id",
                "focus-001",
                "--cursor",
                "seal:focus-001",
            ],
        ] {
            let cli = WorkflowCli::try_parse_from(arguments).unwrap();
            _ = format!("{:?}", cli.command);
            _ = format!("{cli:?}");
        }
    }
}
