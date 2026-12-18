//! Durable, pool-scoped ownership of native worker dispatches.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{Clock, FileTransaction, ResourceLock, classification, fail, read_bytes};

use crate::{audit, classification_shards, review_filter};
use crate::{review_work, worker_input};

const SCHEMA_VERSION: u32 = 2;
const RECEIPT_SCHEMA_VERSION: u32 = 1;
const PAGE_LIMIT: usize = 100;
/// Bounds failure samples so coordinator responses do not scale with failures.
const FAILURE_SAMPLE_LIMIT: usize = 8;
/// Bounds scalar sample fields independently of failure-message and artifact payload sizes.
const FAILURE_SAMPLE_IDENTIFIER_LIMIT: usize = 128;

/// Selects one worker pool without coupling the ledger to a phase.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The persisted ledger supports this closed pool set"
)]
pub enum DispatchPool {
    /// Phase 2B reviewer detection attempts.
    Reviewers,
    /// Phase 2A semantic-filter attempts.
    FilterGroups,
    /// Phase 2C finding-writeup attempts.
    Writeups,
    /// Phase 5 policy-classification attempts.
    ClassificationShards,
}

impl DispatchPool {
    /// Returns the durable camelCase spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reviewers => "reviewers",
            Self::FilterGroups => "filter-groups",
            Self::Writeups => "writeups",
            Self::ClassificationShards => "classificationShards",
        }
    }

    /// Returns the canonical concurrency cap for the pool.
    #[must_use]
    pub const fn default_max_concurrency(self) -> u32 {
        match self {
            Self::Reviewers | Self::FilterGroups | Self::ClassificationShards => 16,
            Self::Writeups => 24,
        }
    }
}

/// Records one immutable runtime attempt in a dispatch ledger.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted attempt has a closed versioned schema"
)]
pub struct DispatchAttempt {
    /// Stable runtime task name allocated with the immutable assignment.
    pub attempt_key: String,
    /// Stable queue item represented by this attempt.
    pub work_item_key: String,
    /// Claim batch that authorized this attempt.
    pub claim_batch_id: String,
    /// Optional pass identity for pass-scoped pools.
    pub pass_id: Option<String>,
    /// Canonical immutable assignment used by the runtime task.
    pub assignment_path: String,
    /// Current durable dispatch state.
    pub state: DispatchState,
    /// Runtime identity after a successful bind.
    pub agent_id: Option<String>,
    /// Confidence in runtime-name-to-attempt correlation.
    pub binding_verification: Option<BindingVerification>,
    /// UTC instant at which capacity became reserved.
    pub claimed_at_utc: String,
    /// UTC instant at which runtime ownership became known.
    pub bound_at_utc: Option<String>,
    /// UTC instant at which the attempt stopped occupying capacity.
    pub terminal_at_utc: Option<String>,
    /// Bounded explanation for a terminal or ambiguous transition.
    pub terminal_reason: Option<String>,
    /// Durable outcome and ingestion progress while termination is being committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub termination: Option<DispatchTermination>,
    /// Bounded explanation for rejected terminal output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingestion_diagnostic: Option<String>,
}

/// Records recoverable progress for a confirmed classification termination.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "Termination recovery is a closed persisted protocol"
)]
pub struct DispatchTermination {
    /// Confirmed terminal outcome to apply after staged-output ingestion.
    pub outcome: DispatchState,
    /// Decisions newly published by this attempt before the terminal acknowledgement.
    #[serde(default)]
    pub recorded: Vec<String>,
}

/// Identifies the current authoritative state of one dispatch.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The persisted state machine is a closed protocol"
)]
pub enum DispatchState {
    /// Queue ownership exists, but no runtime identity is bound.
    #[serde(rename = "claimed")]
    Claimed,
    /// One runtime identity owns the attempt.
    #[serde(rename = "bound")]
    Bound,
    /// Runtime ownership may exist and capacity remains reserved.
    #[serde(rename = "uncertain")]
    Uncertain,
    /// Durable output completed a previously bound attempt.
    #[serde(rename = "completed")]
    Completed,
    /// Durable output resolved an unbound or uncertain attempt.
    #[serde(rename = "recovered_completed")]
    RecoveredCompleted,
    /// The runtime attempt failed after confirmed termination.
    #[serde(rename = "failed")]
    Failed,
    /// The launch was explicitly confirmed as never dispatched.
    #[serde(rename = "abandoned")]
    Abandoned,
}

impl DispatchState {
    /// Reports whether the state reserves one native capacity slot.
    #[must_use]
    pub const fn occupies_slot(self) -> bool {
        matches!(self, Self::Claimed | Self::Bound | Self::Uncertain)
    }

    /// Reports whether no future transition remains for this attempt.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::RecoveredCompleted | Self::Failed | Self::Abandoned
        )
    }
}

/// Describes whether a bound runtime name matched its attempt identity.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The persisted verification result is a closed protocol"
)]
pub enum BindingVerification {
    /// Runtime metadata correlated the agent name with the attempt key.
    VerifiedRuntimeName,
    /// The runtime bridge did not expose a name for independent correlation.
    UnverifiedRuntimeCorrelation,
}

/// Binds one batch to its immutable replay receipt.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted batch has a closed versioned schema"
)]
pub struct DispatchBatch {
    /// Monotonic coordinator-visible batch identity.
    pub claim_batch_id: String,
    /// Immutable pass that authorized this batch, when pass scoped.
    pub pass_id: Option<String>,
    /// SHA-256 of the authority bytes bound to this batch.
    pub authority_sha256: String,
    /// UTC instant at which the batch reserved capacity.
    pub claimed_at_utc: String,
    /// Attempts authorized by this batch.
    pub attempt_keys: Vec<String>,
    /// Immutable replay receipt path.
    pub receipt_path: String,
    /// SHA-256 digest of the canonical receipt payload.
    pub receipt_sha256: String,
}

/// Atomically replaced state for one worker pool.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The persisted ledger has a closed versioned schema"
)]
pub struct DispatchLedger {
    /// Closed ledger schema version.
    pub schema_version: u32,
    /// Pool represented by this ledger.
    pub pool_kind: DispatchPool,
    /// Canonical authority file path.
    pub authority_path: String,
    /// SHA-256 of the exact authority bytes.
    pub authority_sha256: String,
    /// Active pass when the pool has pass-scoped authority.
    pub pass_id: Option<String>,
    /// Maximum number of occupied reservation slots.
    pub max_concurrency: u32,
    /// Next monotonic batch ordinal.
    pub next_batch_seq: u32,
    /// Largest occupied reservation count observed durably.
    pub peak_occupied_slots: u32,
    /// Immutable replayable claim batches.
    pub batches: Vec<DispatchBatch>,
    /// Attempt ownership transitions in receipt order.
    pub attempts: Vec<DispatchAttempt>,
}

/// Supplies queue-authoritative identity during crash reconciliation.
#[derive(Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "Callers construct the complete durable claim identity"
)]
pub struct DurableClaim {
    /// Attempt runtime name.
    pub attempt_key: String,
    /// Stable work-item identity.
    pub work_item_key: String,
    /// Immutable assignment published with the claim.
    pub assignment_path: String,
    /// UTC instant recorded by the authoritative queue.
    pub claimed_at_utc: String,
}

/// Identifies the closed coordinator queue kinds consumed by dispatch.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
enum CoordinatorQueueKind {
    #[serde(rename = "focusAreas")]
    FocusAreas,
    #[serde(rename = "filterGroups")]
    FilterGroups,
}

/// Projects queue-authoritative claims from a separately validated queue.
///
/// The queue-owning modules validate item and claim schemas. This projection
/// intentionally accepts their unrelated fields while strongly typing every
/// field dispatch consumes.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoordinatorQueueProjection {
    /// Closed coordinator-queue schema version.
    schema_version: u64,
    /// Closed queue discriminator used to select claim identity.
    kind: CoordinatorQueueKind,
    /// Claimed and unclaimed queue records in coordinator order.
    claimed: Vec<CoordinatorQueueClaimProjection>,
}

/// Projects one claim's pool-specific durable identity.
///
/// Pool-specific identity fields are optional because the same strict queue
/// representation carries reviewer and filter-group claims.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoordinatorQueueClaimProjection {
    /// Reviewer identity for a Phase 2B queue.
    #[serde(default)]
    reviewer_id: Option<String>,
    /// Filter-group identity for a Phase 2A queue.
    #[serde(default)]
    group_id: Option<String>,
    /// Runtime attempt name, or null until the item is dispatched.
    #[serde(default)]
    attempt_name: Option<String>,
    /// Immutable assignment path, or null until the item is dispatched.
    #[serde(default)]
    assignment_path: Option<String>,
    /// UTC instant at which the coordinator claimed the item.
    claimed_at_utc: String,
}

/// Projects immutable source bindings from an owning manifest module.
///
/// The owning manifest validator checks the remaining fields. Keeping this
/// projection open preserves that contract while strongly typing this fence.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestSourceBindingProjection {
    /// Canonical source root.
    repository_root: String,
    /// Monotonic source-generation identity.
    source_generation: u64,
}

/// Projects the review queue path from a full review-work manifest.
///
/// The review-work module owns validation of the remaining manifest fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewManifestQueueProjection {
    /// Canonical coordinator queue for reviewer dispatch.
    focus_area_queue_path: String,
}

/// Projects the filter queue path from a full semantic-filter manifest.
///
/// The filter module owns validation of the remaining manifest fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilterManifestQueueProjection {
    /// Canonical coordinator queue for filter-group dispatch.
    queue_path: String,
}

/// Projects the common fields from one prepared dispatch response.
///
/// Task descriptors remain opaque because workers receive and retain their
/// phase-specific producer contract without ledger interpretation.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreparedDispatchProjection {
    /// Monotonic immutable batch identity.
    claim_batch_id: String,
    /// Digest of the replayable claim receipt.
    receipt_sha256: String,
    /// Reservation cap applied to the prepared batch.
    max_concurrency: u32,
    /// Occupied reservations after preparation.
    occupied_slots: u32,
    /// Remaining reservation capacity after preparation.
    available_slots: u32,
    /// Phase-specific task descriptors passed through to the coordinator.
    items: Vec<PreparedDispatchTask>,
}

/// Preserves one opaque task descriptor while typing its dispatch identity.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PreparedDispatchTask {
    /// Runtime attempt name that must match the reserved ledger attempt.
    attempt_name: String,
    /// Phase-specific producer fields passed through unchanged.
    #[serde(flatten)]
    fields: serde_json::Map<String, Value>,
}

impl PreparedDispatchProjection {
    /// Converts typed task identities back to the producer-owned wire values.
    fn into_task_values(self) -> Result<(Self, Vec<Value>), AppError> {
        let tasks = self
            .items
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()?;
        Ok((self, tasks))
    }
}

/// Projects reviewer status fields consumed by dispatch planning.
///
/// Other status fields remain owned by the review-work response contract.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewerDispatchStatus {
    /// Whether no reviewer work or failure remains.
    all_complete: bool,
    /// Exact status counts.
    #[serde(default)]
    counts: DispatchStatusCounts,
    /// Reviewers still waiting for a claim.
    #[serde(default)]
    queued_reviewer_ids: Option<Vec<String>>,
    /// Reviewers with durable completed detection.
    #[serde(default)]
    completed_reviewer_ids: Vec<String>,
    /// Bounded failed-reviewer records.
    #[serde(default)]
    failed_reviewers: Vec<ReviewerFailureProjection>,
    /// Claimed reviewers lacking durable completion.
    #[serde(default)]
    incomplete_reviewers: Vec<IncompleteReviewerProjection>,
}

/// Types the numeric counters emitted with reviewer status.
#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DispatchStatusCounts {
    /// Total items represented by the status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
    /// Items excluded from review work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    excluded: Option<u64>,
    /// Items requiring reviewer detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review: Option<u64>,
    /// Reviewers waiting for a claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queued: Option<u64>,
    /// Items with durable completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed: Option<u64>,
    /// Claimed reviewers without terminal completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    incomplete: Option<u64>,
    /// Items with terminal failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failed: Option<u64>,
    /// Writeups waiting to materialize.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<u64>,
    /// Pending writeups embedded in reviewer status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_writeups: Option<u64>,
    /// Total writeups represented by writeup status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_writeups: Option<u64>,
    /// Materialized writeups represented by writeup status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    materialized: Option<u64>,
}

/// Projects one failed reviewer record used for dispatch recovery.
#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ReviewerFailureProjection {
    /// Reviewer that encountered the terminal failure.
    reviewer_id: Option<String>,
    /// Attempt name correlated by detection status.
    attempt_name: Option<String>,
    /// Alternate attempt identity used by newer status producers.
    attempt_key: Option<String>,
    /// Durable failure state.
    status: Option<String>,
    /// Artifact containing the failure evidence.
    artifact_path: Option<String>,
}

/// Projects one incomplete reviewer record used for dispatch recovery.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct IncompleteReviewerProjection {
    /// Reviewer identity correlated with dispatch history.
    reviewer_id: String,
    /// Durable reviewer journal path.
    journal_path: Option<String>,
    /// Additional producer-owned diagnostics retained in the bounded sample.
    #[serde(flatten)]
    detail: serde_json::Map<String, Value>,
}

/// Projects Phase 2A completion evidence.
///
/// The producer validates unrelated status fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilterDispatchStatus {
    /// Groups whose durable decisions completed.
    #[serde(default)]
    completed_group_ids: Vec<String>,
    /// Whether no filter-group work remains.
    #[serde(default)]
    all_complete: bool,
    /// Status counters used by external pool planning.
    #[serde(default)]
    counts: DispatchStatusCounts,
    /// Optional manifest path retained for diagnostics.
    manifest_path: Option<String>,
}

/// Projects Phase 2C completion evidence.
///
/// The producer validates unrelated status fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteupDispatchStatus {
    /// Reviewers whose detection state is still incomplete.
    #[serde(default)]
    incomplete_detection_reviewer_ids: Vec<String>,
    /// Writeups still requiring materialization.
    #[serde(default)]
    remaining_pending_writeups: Vec<PendingWriteupProjection>,
    /// Whether no writeup work remains.
    #[serde(default)]
    all_complete: bool,
    /// Status counters used by external pool planning.
    #[serde(default)]
    counts: DispatchStatusCounts,
    /// Optional manifest path retained for diagnostics.
    manifest_path: Option<String>,
}

/// Projects one pending Phase 2C writeup identity.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingWriteupProjection {
    /// Reviewer owning the pending writeup.
    reviewer_id: String,
    /// Stable pending-writeup identity.
    writeup_id: String,
}

/// Normalizes external-pool status after its producer schema is selected.
struct ExternalStatusProjection {
    /// Whether the selected external pool is complete.
    all_complete: bool,
    /// Optional manifest path retained in action guidance.
    manifest_path: Option<String>,
    /// Producer counters retained in action summaries.
    counts: DispatchStatusCounts,
    /// Pending writeups used only by the Phase 2C planner.
    pending_writeups: Vec<PendingWriteupProjection>,
}

/// Projects Phase 5 status fields consumed by dispatch planning.
///
/// The classification manifest owner validates unrelated response fields.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClassificationDispatchStatus {
    /// Whether the pass has no remaining work.
    is_complete: bool,
    /// Eligible findings not yet classified.
    #[serde(default)]
    remaining_count: u64,
    /// Manifest path retained for recovery guidance.
    manifest_path: Option<String>,
    /// Producer-owned classification status fields retained in completion summaries.
    #[serde(flatten)]
    detail: serde_json::Map<String, Value>,
}

/// Retains one durable-claims transaction across ledger recovery and reconciliation.
#[allow(
    missing_debug_implementations,
    reason = "The retained transaction owns an intentionally opaque filesystem lock"
)]
pub struct RetainedClaims<'a> {
    _transaction: Option<FileTransaction<'a>>,
    claims: Vec<DurableClaim>,
}

impl RetainedClaims<'_> {
    /// Returns the exact queue-authoritative claims read while holding the transaction.
    #[must_use]
    pub fn claims(&self) -> &[DurableClaim] {
        &self.claims
    }
}

/// Defines one newly authorized claim batch item.
#[derive(Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "Callers construct the complete durable claim identity"
)]
pub struct ClaimItem {
    /// Attempt runtime name.
    pub attempt_key: String,
    /// Stable work-item identity.
    pub work_item_key: String,
    /// Immutable assignment path.
    pub assignment_path: String,
}

/// Carries a replayable claim receipt and refreshed capacity.
#[derive(Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "Preparation callers consume all returned batch metadata"
)]
pub struct ClaimedBatch {
    /// Allocated monotonic batch identity.
    pub claim_batch_id: String,
    /// Immutable replay receipt path.
    pub receipt_path: PathBuf,
    /// Canonical receipt digest.
    pub receipt_sha256: String,
    /// Reserved slots after the claim.
    pub occupied_slots: u32,
    /// Remaining reservation capacity after the claim.
    pub available_slots: u32,
    /// Ledger concurrency cap.
    pub max_concurrency: u32,
}

/// One immutable attempt-to-agent binding request.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The binding input has a closed command schema"
)]
pub struct DispatchBinding {
    /// Attempt allocated by the claim receipt.
    pub attempt_key: String,
    /// Runtime identity returned by task dispatch.
    pub agent_id: String,
    /// Optional runtime name independently observed by the coordinator.
    pub runtime_name: Option<String>,
}

/// Bounded reconciliation summary for coordinator inspection.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_structs,
    reason = "The reconciliation response has a fixed bounded contract"
)]
pub struct ReconcileSummary {
    /// Whether durable mutations were requested and committed.
    pub applied: bool,
    /// Number of attempts made terminal from durable completion.
    pub completed_count: usize,
    /// Number of attempts bound from runtime-name correlation.
    pub bound_count: usize,
    /// Number of ambiguous attempts quarantined as uncertain.
    pub uncertain_count: usize,
    /// Bounded attempt diagnostics for this page.
    pub diagnostics: Vec<Value>,
    /// Opaque cursor for the next bounded diagnostics page.
    pub next_after: Option<String>,
}

/// Bounded aggregate from reconciling every diagnostic page.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_structs,
    reason = "The all-pages façade returns a fixed bounded aggregate contract"
)]
pub struct ReconcileTotals {
    /// Number of pages reconciled.
    pub pages: u64,
    /// Attempts completed from durable status.
    pub completed_count: u64,
    /// Attempts bound by runtime-name correlation.
    pub bound_count: u64,
    /// Attempts quarantined as uncertain.
    pub uncertain_count: u64,
}

/// Bounded next action returned by the thin Phase 2B façade.
#[derive(Clone, Debug, Serialize)]
#[serde(
    tag = "nextAction",
    rename_all = "PascalCase",
    rename_all_fields = "camelCase"
)]
#[expect(
    clippy::exhaustive_enums,
    reason = "The façade deliberately exposes a closed action union"
)]
pub enum NextAction {
    /// Launch one newly authorized reviewer batch.
    RunTasks {
        /// Pool selected for this action.
        pool: DispatchPool,
        /// Replayable claim-batch identity.
        claim_batch_id: String,
        /// Canonical replay receipt digest.
        receipt_sha256: String,
        /// Maximum reservation slots.
        max_concurrency: u32,
        /// Occupied reservation slots after authorization.
        occupied_slots: u32,
        /// Remaining reservation slots after authorization.
        available_slots: u32,
        /// Bounded reviewer task descriptors.
        tasks: Vec<Value>,
    },
    /// Wait for already-bound work without claiming more tasks.
    WaitForTasks {
        /// Pool selected for this action.
        pool: DispatchPool,
        /// Maximum reservation slots.
        max_concurrency: u32,
        /// Occupied reservation slots.
        occupied_slots: u32,
        /// Bound attempts expected to remain active.
        active_count: usize,
        /// Ambiguous attempts reserving capacity.
        uncertain_count: usize,
        /// Work items still queued or incomplete.
        pending_count: usize,
    },
    /// Reconcile ambiguous or unbound dispatch ownership.
    NeedReconciliation {
        /// Pool selected for this action.
        pool: DispatchPool,
        /// Machine-readable reason for the recovery gate.
        reason: String,
        /// Batch still containing unbound work.
        unbound_batch_id: Option<String>,
        /// Bounded ledger diagnostic summary.
        summary: Value,
    },
    /// Ask the agent to decide how failed or exhausted work should continue.
    NeedAgentJudgment {
        /// Pool selected for this action.
        pool: DispatchPool,
        /// Machine-readable reason for the judgment gate.
        reason: String,
        /// Relevant durable artifact path.
        artifact_path: Option<String>,
        /// Bounded failure summary.
        summary: Value,
    },
    /// Report that Phase 2B reviewer detection is durably complete.
    PhaseComplete {
        /// Pool selected for this action.
        pool: DispatchPool,
        /// Bounded completion summary.
        summary: Value,
    },
}

impl NextAction {
    /// Returns the pool that owns this deterministic transition.
    #[must_use]
    pub const fn pool(&self) -> DispatchPool {
        match self {
            Self::RunTasks { pool, .. }
            | Self::WaitForTasks { pool, .. }
            | Self::NeedReconciliation { pool, .. }
            | Self::NeedAgentJudgment { pool, .. }
            | Self::PhaseComplete { pool, .. } => *pool,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdvanceJournal {
    schema_version: u32,
    transitions: Vec<AdvanceTransition>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdvanceTransition {
    transition_key: String,
    recorded_at_utc: String,
    reason: String,
    next_action_sha256: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    schema_version: u32,
    pool_kind: DispatchPool,
    authority_sha256: String,
    pass_id: Option<String>,
    claim_batch_id: String,
    items: Vec<ReceiptItem>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReceiptItem {
    attempt_key: String,
    work_item_key: String,
    assignment_path: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RuntimeSnapshot {
    Agents { agents: Vec<RuntimeAgent> },
    List(Vec<RuntimeAgent>),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeAgent {
    #[serde(alias = "id")]
    agent_id: String,
    #[serde(default)]
    name: Option<String>,
}

/// Returns the pool ledger path beside its immutable authority root.
#[must_use]
pub fn ledger_path_for_pool(pool: DispatchPool, authority_path: &Path) -> PathBuf {
    let directory = authority_path.parent().unwrap_or_else(|| Path::new("."));
    let directory = match pool {
        DispatchPool::Reviewers => directory.to_path_buf(),
        DispatchPool::FilterGroups => {
            state_directory(directory, "review-filter").join("filter-groups")
        }
        DispatchPool::Writeups => state_directory(directory, "review-work").join("writeups"),
        DispatchPool::ClassificationShards => directory
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| name.starts_with("pass-"))
            .and_then(|_| directory.parent())
            .unwrap_or(directory)
            .to_path_buf(),
    };
    directory.join("dispatch-ledger.json")
}

/// Returns the reviewer ledger path for authority-only callers.
#[must_use]
pub fn ledger_path_for_authority(authority_path: &Path) -> PathBuf {
    ledger_path_for_pool(DispatchPool::Reviewers, authority_path)
}

fn state_directory(directory: &Path, manifest_directory: &str) -> PathBuf {
    if directory.file_name().and_then(|name| name.to_str()) == Some(manifest_directory) {
        directory.parent().unwrap_or(directory).to_path_buf()
    } else {
        directory.to_path_buf()
    }
}

fn receipt_path_for_pool(
    pool: DispatchPool,
    authority_path: &Path,
    claim_batch_id: &str,
) -> PathBuf {
    ledger_path_for_pool(pool, authority_path)
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("dispatch-receipts")
        .join(format!("{claim_batch_id}.json"))
}

/// Initializes an empty pool ledger or rebinds one cumulative Phase 5 authority.
///
/// # Errors
///
/// Returns an error for incompatible state or atomic publication failures.
pub fn initialize(
    pool: DispatchPool,
    authority_path: &Path,
    pass_id: Option<&str>,
    max_concurrency: Option<u32>,
    clock: &dyn Clock,
) -> Result<DispatchLedger, AppError> {
    initialize_inner(pool, authority_path, pass_id, max_concurrency, false, clock)
}

/// Initializes the first classification pass before active-pass publication.
///
/// # Errors
///
/// Returns an error for incompatible state or atomic publication failures.
pub(crate) fn initialize_classification_before_activation(
    authority_path: &Path,
    pass_id: &str,
    max_concurrency: Option<u32>,
    clock: &dyn Clock,
) -> Result<DispatchLedger, AppError> {
    initialize_inner(
        DispatchPool::ClassificationShards,
        authority_path,
        Some(pass_id),
        max_concurrency,
        true,
        clock,
    )
}

fn initialize_inner(
    pool: DispatchPool,
    authority_path: &Path,
    pass_id: Option<&str>,
    max_concurrency: Option<u32>,
    allow_unpublished_classification_pass: bool,
    clock: &dyn Clock,
) -> Result<DispatchLedger, AppError> {
    if max_concurrency == Some(0) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Dispatch concurrency must be greater than zero",
        ));
    }
    let authority_path = absolute(authority_path)?;
    let authority_sha256 = authority_digest(&authority_path, clock)?;
    if pool == DispatchPool::ClassificationShards {
        if allow_unpublished_classification_pass {
            if pass_id.is_none_or(str::is_empty) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Unpublished classification ledger initialization requires a pass ID",
                ));
            }
        } else {
            let active_pass_id = classification_pass_id(&authority_path, clock)?;
            if pass_id != Some(active_pass_id.as_str()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::StaleState,
                    "Classification ledger initialization does not select the active pass",
                ));
            }
            validate_active_manifest_digest(&authority_path, &authority_sha256, clock)?;
        }
    }
    let ledger_path = ledger_path_for_pool(pool, &authority_path);
    if let Some(parent) = ledger_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let transaction = FileTransaction::open(&ledger_path, clock)?;
    if let Some(bytes) = transaction.read_bytes()? {
        let mut ledger = decode(&bytes)?;
        if pool == DispatchPool::ClassificationShards {
            validate_pool_only(&ledger, pool)?;
            if allow_unpublished_classification_pass
                && (!ledger.batches.is_empty() || !ledger.attempts.is_empty())
            {
                // Rebinding is only interruption recovery for the first pass.
                // A later pass already has immutable history that an absent
                // active-pass record cannot authorize moving to a new authority.
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Cannot initialize an unpublished classification pass over ledger history",
                ));
            }
            activate_classification_ledger(
                &mut ledger,
                &authority_path,
                &authority_sha256,
                pass_id,
            )?;
            publish(&transaction, &ledger)?;
        } else {
            validate_authority(&ledger, pool, &authority_path, &authority_sha256)?;
        }
        return Ok(ledger);
    }
    let ledger = DispatchLedger {
        schema_version: SCHEMA_VERSION,
        pool_kind: pool,
        authority_path: path_text(&authority_path)?,
        authority_sha256,
        pass_id: pass_id.map(str::to_owned),
        max_concurrency: max_concurrency.unwrap_or_else(|| pool.default_max_concurrency()),
        next_batch_seq: 1,
        peak_occupied_slots: 0,
        batches: Vec::new(),
        attempts: Vec::new(),
    };
    publish(&transaction, &ledger)?;
    Ok(ledger)
}

/// Binds the cumulative Phase 5 ledger to the newly active pass.
///
/// Retired attempts remain in the ledger and continue reserving capacity.
///
/// # Errors
///
/// Returns an error for incompatible state or atomic publication failures.
pub fn activate_classification_pass(
    authority_path: &Path,
    pass_id: &str,
    max_concurrency: Option<u32>,
    clock: &dyn Clock,
) -> Result<DispatchLedger, AppError> {
    initialize(
        DispatchPool::ClassificationShards,
        authority_path,
        Some(pass_id),
        max_concurrency,
        clock,
    )
}

/// Reopens the authority-bound ledger and recovers durable queue claims.
///
/// Recovery is idempotent. Classification ledgers require pass
/// initialization; externally queued pools accept a missing ledger only when
/// no durable claims exist.
///
/// # Errors
///
/// Returns an error for incompatible state, phantom reservations, or I/O.
pub fn open_reconciled(
    pool: DispatchPool,
    authority_path: &Path,
    durable_claims: &[DurableClaim],
    clock: &dyn Clock,
) -> Result<DispatchLedger, AppError> {
    open_reconciled_with_recovery(pool, authority_path, durable_claims, true, clock)
}

fn open_reconciled_with_recovery(
    pool: DispatchPool,
    authority_path: &Path,
    durable_claims: &[DurableClaim],
    persist_recovery: bool,
    clock: &dyn Clock,
) -> Result<DispatchLedger, AppError> {
    let authority_path = absolute(authority_path)?;
    let authority_sha256 = authority_digest(&authority_path, clock)?;
    let ledger_path = ledger_path_for_pool(pool, &authority_path);
    if let Some(parent) = ledger_path.parent() {
        if !parent.exists() && !persist_recovery {
            if pool == DispatchPool::ClassificationShards || !durable_claims.is_empty() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Dispatch ledger is missing before initialization or durable claim recovery",
                ));
            }
            let classification_pass = (pool == DispatchPool::ClassificationShards)
                .then(|| classification_pass_id(&authority_path, clock))
                .transpose()?;
            return empty_ledger(
                pool,
                &authority_path,
                &authority_sha256,
                classification_pass.as_deref(),
                None,
            );
        }
        fs::create_dir_all(parent)?;
    }
    let transaction = FileTransaction::open_existing_parent(&ledger_path, clock)?;
    let Some(bytes) = transaction.read_bytes()? else {
        if pool == DispatchPool::ClassificationShards || !durable_claims.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch ledger is missing before initialization or durable claim recovery",
            ));
        }
        let classification_pass = (pool == DispatchPool::ClassificationShards)
            .then(|| classification_pass_id(&authority_path, clock))
            .transpose()?;
        let ledger = empty_ledger(
            pool,
            &authority_path,
            &authority_sha256,
            classification_pass.as_deref(),
            None,
        )?;
        if !persist_recovery {
            drop(transaction);
            return Ok(ledger);
        }
        drop(transaction);
        return initialize(
            pool,
            &authority_path,
            classification_pass.as_deref(),
            None,
            clock,
        );
    };
    let mut ledger = decode(&bytes)?;
    if pool == DispatchPool::ClassificationShards {
        validate_classification_current_pass(&authority_path, &authority_sha256, &ledger, clock)?;
        let active_pass_id = classification_pass_id(&authority_path, clock)?;
        if ledger.authority_path != path_text(&authority_path)?
            || ledger.authority_sha256 != authority_sha256
            || ledger.pass_id.as_deref() != Some(active_pass_id.as_str())
        {
            activate_classification_ledger(
                &mut ledger,
                &authority_path,
                &authority_sha256,
                Some(&active_pass_id),
            )?;
            if persist_recovery {
                publish(&transaction, &ledger)?;
            }
        }
    } else {
        validate_authority(&ledger, pool, &authority_path, &authority_sha256)?;
    }
    let recovered = reconcile_durable_claims(&mut ledger, durable_claims, persist_recovery, clock)?;
    if recovered && persist_recovery {
        publish(&transaction, &ledger)?;
    }
    Ok(ledger)
}

/// Claims capacity and appends one immutable batch after queue publication.
///
/// The caller must already retain the authoritative queue transaction. This
/// function acquires the ledger transaction next, preserving the pool lock
/// order without waiting on external runtime state.
///
/// # Errors
///
/// Returns an error for capacity, barrier, duplicate, or receipt failures.
pub fn preview_claim_batch(
    pool: DispatchPool,
    authority_path: &Path,
    items: &[ClaimItem],
    durable_claims: &[DurableClaim],
    explicit_count: Option<usize>,
    clock: &dyn Clock,
) -> Result<ClaimedBatch, AppError> {
    let ledger = open_reconciled(pool, authority_path, durable_claims, clock)?;
    enforce_claim_preconditions(&ledger, items, explicit_count)?;
    preview_claim_batch_in_ledger(&ledger, pool, authority_path, items)
}

/// Claims capacity and appends one immutable batch after queue publication.
///
/// The caller must already retain the authoritative queue transaction. This
/// function acquires the ledger transaction next, preserving the pool lock
/// order without waiting on external runtime state.
///
/// # Errors
///
/// Returns an error for capacity, barrier, duplicate, or receipt failures.
pub fn commit_claim_batch(
    pool: DispatchPool,
    authority_path: &Path,
    items: &[ClaimItem],
    durable_claims: &[DurableClaim],
    explicit_count: Option<usize>,
    clock: &dyn Clock,
) -> Result<ClaimedBatch, AppError> {
    commit_claim_batch_validated(
        pool,
        authority_path,
        items,
        durable_claims,
        explicit_count,
        clock,
        |_| Ok(()),
    )
}

/// Claims one batch after validating its preview under the ledger transaction.
///
/// The validation runs before claim receipt or ledger publication so a rejected
/// preview cannot leave durable reservations for an unpublishable response.
///
/// # Errors
///
/// Returns validation, capacity, barrier, duplicate, or receipt failures.
pub(crate) fn commit_claim_batch_validated(
    pool: DispatchPool,
    authority_path: &Path,
    items: &[ClaimItem],
    durable_claims: &[DurableClaim],
    explicit_count: Option<usize>,
    clock: &dyn Clock,
    validate: impl FnOnce(&ClaimedBatch) -> Result<(), AppError>,
) -> Result<ClaimedBatch, AppError> {
    let mut ledger = open_reconciled(pool, authority_path, durable_claims, clock)?;
    enforce_claim_preconditions(&ledger, items, explicit_count)?;
    let ledger_path = ledger_path_for_pool(pool, authority_path);
    let transaction = FileTransaction::open_existing_parent(&ledger_path, clock)?;
    let current = decode(&transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger is missing",
        )
    })?)?;
    if current != ledger {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleState,
            "Dispatch ledger changed during claim preparation",
        ));
    }

    let preview = preview_claim_batch_in_ledger(&ledger, pool, authority_path, items)?;
    validate(&preview)?;
    if items.is_empty() {
        return Ok(preview);
    }
    let claim_batch_id = preview.claim_batch_id.clone();
    ledger.next_batch_seq = ledger.next_batch_seq.saturating_add(1);
    let now = clock.now().to_string();
    let receipt = Receipt {
        schema_version: RECEIPT_SCHEMA_VERSION,
        pool_kind: pool,
        authority_sha256: ledger.authority_sha256.clone(),
        pass_id: ledger.pass_id.clone(),
        claim_batch_id: claim_batch_id.clone(),
        items: items
            .iter()
            .map(|item| ReceiptItem {
                attempt_key: item.attempt_key.clone(),
                work_item_key: item.work_item_key.clone(),
                assignment_path: item.assignment_path.clone(),
            })
            .collect(),
    };
    let receipt_bytes = serde_json::to_vec(&receipt)?;
    let receipt_sha256 = preview.receipt_sha256;
    let receipt_path = preview.receipt_path;
    if let Some(parent) = receipt_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut receipt_transaction = FileTransaction::open(&receipt_path, clock)?;
    if receipt_transaction.read_bytes()?.is_some() {
        if ledger
            .batches
            .iter()
            .any(|batch| batch.claim_batch_id == claim_batch_id)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Claim receipt identity already exists",
            ));
        }
        // The receipt precedes the ledger commit. A crash can therefore leave an
        // unreferenced receipt with the next batch identity. No response can
        // have authorized it, so replacing that orphan recovers the batch ID.
        drop(receipt_transaction);
        fs::remove_file(&receipt_path)?;
        receipt_transaction = FileTransaction::open(&receipt_path, clock)?;
    }
    receipt_transaction.write_bytes(&receipt_bytes)?;
    let attempt_keys: Vec<_> = items.iter().map(|item| item.attempt_key.clone()).collect();
    ledger.batches.push(DispatchBatch {
        claim_batch_id: claim_batch_id.clone(),
        pass_id: ledger.pass_id.clone(),
        authority_sha256: ledger.authority_sha256.clone(),
        claimed_at_utc: now.clone(),
        attempt_keys,
        receipt_path: path_text(&receipt_path)?,
        receipt_sha256: receipt_sha256.clone(),
    });
    for item in items {
        ledger.attempts.push(DispatchAttempt {
            attempt_key: item.attempt_key.clone(),
            work_item_key: item.work_item_key.clone(),
            claim_batch_id: claim_batch_id.clone(),
            pass_id: ledger.pass_id.clone(),
            assignment_path: item.assignment_path.clone(),
            state: DispatchState::Claimed,
            agent_id: None,
            binding_verification: None,
            claimed_at_utc: now.clone(),
            bound_at_utc: None,
            terminal_at_utc: None,
            terminal_reason: None,
            termination: None,
            ingestion_diagnostic: None,
        });
    }
    let occupied = occupied_slots(&ledger);
    ledger.peak_occupied_slots = ledger.peak_occupied_slots.max(occupied);
    publish(&transaction, &ledger)?;
    Ok(ClaimedBatch {
        claim_batch_id,
        receipt_path,
        receipt_sha256,
        occupied_slots: occupied,
        available_slots: ledger.max_concurrency.saturating_sub(occupied),
        max_concurrency: ledger.max_concurrency,
    })
}

fn preview_claim_batch_in_ledger(
    ledger: &DispatchLedger,
    pool: DispatchPool,
    authority_path: &Path,
    items: &[ClaimItem],
) -> Result<ClaimedBatch, AppError> {
    let mut new_attempt_keys = HashSet::new();
    let mut new_work_items = HashSet::new();
    let historical_attempts = ledger
        .attempts
        .iter()
        .map(|attempt| attempt.attempt_key.as_str())
        .collect::<HashSet<_>>();
    let active_work_items = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state.occupies_slot())
        .map(|attempt| attempt.work_item_key.as_str())
        .collect::<HashSet<_>>();
    for item in items {
        if !new_attempt_keys.insert(item.attempt_key.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Claim batch contains duplicate attempt identities",
            ));
        }
        if historical_attempts.contains(item.attempt_key.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Attempt identity was already used by durable ledger history",
            ));
        }
        if !new_work_items.insert(item.work_item_key.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Claim batch contains duplicate work-item identities",
            ));
        }
        if active_work_items.contains(item.work_item_key.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Work item already has an active dispatch attempt",
            ));
        }
    }
    let occupied = occupied_slots(ledger);
    if items.is_empty() {
        return Ok(ClaimedBatch {
            claim_batch_id: String::new(),
            receipt_path: PathBuf::new(),
            receipt_sha256: String::new(),
            occupied_slots: occupied,
            available_slots: ledger.max_concurrency.saturating_sub(occupied),
            max_concurrency: ledger.max_concurrency,
        });
    }
    let claim_batch_id = format!("batch-{:04}", ledger.next_batch_seq);
    let receipt_path = receipt_path_for_pool(pool, authority_path, &claim_batch_id);
    let receipt = Receipt {
        schema_version: RECEIPT_SCHEMA_VERSION,
        pool_kind: pool,
        authority_sha256: ledger.authority_sha256.clone(),
        pass_id: ledger.pass_id.clone(),
        claim_batch_id: claim_batch_id.clone(),
        items: items
            .iter()
            .map(|item| ReceiptItem {
                attempt_key: item.attempt_key.clone(),
                work_item_key: item.work_item_key.clone(),
                assignment_path: item.assignment_path.clone(),
            })
            .collect(),
    };
    let receipt_sha256 = bytes_hash(&serde_json::to_vec(&receipt)?);
    let occupied = occupied.saturating_add(u32::try_from(items.len()).map_err(|_error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Claim batch is too large",
        )
    })?);
    Ok(ClaimedBatch {
        claim_batch_id,
        receipt_path,
        receipt_sha256,
        occupied_slots: occupied,
        available_slots: ledger.max_concurrency.saturating_sub(occupied),
        max_concurrency: ledger.max_concurrency,
    })
}

/// Validates capacity and the unbound-batch barrier before authoring claims.
///
/// # Errors
///
/// Returns an error when a prior claimed batch is unresolved or capacity is
/// insufficient.
pub fn validate_claim_authorization(
    pool: DispatchPool,
    authority_path: &Path,
    durable_claims: &[DurableClaim],
    explicit_count: Option<usize>,
    clock: &dyn Clock,
) -> Result<(usize, DispatchLedger), AppError> {
    let ledger = open_reconciled(pool, authority_path, durable_claims, clock)?;
    let count = explicit_count.unwrap_or_else(|| {
        ledger
            .max_concurrency
            .saturating_sub(occupied_slots(&ledger)) as usize
    });
    enforce_claim_preconditions(&ledger, &vec![(); count], explicit_count)?;
    Ok((count, ledger))
}

/// Validates one replacement without allowing a second active work-item owner.
///
/// # Errors
///
/// Returns an error when capacity is exhausted or an active attempt already
/// owns the requested reviewer.
pub fn validate_reviewer_replacement(
    authority_path: &Path,
    durable_claims: &[DurableClaim],
    reviewer_id: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let ledger = open_reconciled(
        DispatchPool::Reviewers,
        authority_path,
        durable_claims,
        clock,
    )?;
    if !durable_claims
        .iter()
        .any(|claim| claim.work_item_key == reviewer_id)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Reviewer replacement requires an existing durable claim",
        ));
    }
    if ledger
        .attempts
        .iter()
        .any(|attempt| attempt.work_item_key == reviewer_id && attempt.state.occupies_slot())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Reviewer already has an active dispatch attempt",
        ));
    }
    enforce_claim_preconditions(&ledger, &[()], Some(1))
}

/// Validates one replacement for an externally queued Phase 2 pool.
///
/// # Errors
///
/// Returns an error when capacity is exhausted, the item is unknown, or an
/// active attempt still owns the work item.
pub fn validate_external_replacement(
    pool: DispatchPool,
    authority_path: &Path,
    durable_claims: &[DurableClaim],
    work_item_key: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    if matches!(
        pool,
        DispatchPool::Reviewers | DispatchPool::ClassificationShards
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "External replacement requires filter-groups or writeups",
        ));
    }
    let ledger = open_reconciled(pool, authority_path, durable_claims, clock)?;
    if !durable_claims
        .iter()
        .any(|claim| claim.work_item_key == work_item_key)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch replacement requires an existing durable claim",
        ));
    }
    if let Some(claimed) = ledger
        .attempts
        .iter()
        .find(|attempt| attempt.state == DispatchState::Claimed)
        && claimed.work_item_key != work_item_key
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Another unbound dispatch batch remains",
        ));
    }
    if ledger
        .attempts
        .iter()
        .any(|attempt| attempt.work_item_key == work_item_key && attempt.state.occupies_slot())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch replacement requires a terminal existing attempt",
        ));
    }
    if occupied_slots(&ledger) == ledger.max_concurrency {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Dispatch reservation capacity is exhausted",
        ));
    }
    Ok(())
}

/// Retires dispatch attempts superseded by newly published durable queue claims.
///
/// The authoritative queue lock must remain held by the caller through this
/// ledger transaction and the subsequent replacement reservation.
///
/// # Errors
///
/// Returns an error for incompatible state or atomic publication failures.
pub fn retire_replaced_attempts(
    pool: DispatchPool,
    authority_path: &Path,
    durable_claims: &[DurableClaim],
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let authority_path = absolute(authority_path)?;
    let authority_sha256 = authority_digest(&authority_path, clock)?;
    let transaction =
        FileTransaction::open_existing_parent(&ledger_path_for_pool(pool, &authority_path), clock)?;
    let ledger = decode(&transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger is missing",
        )
    })?)?;
    validate_authority(&ledger, pool, &authority_path, &authority_sha256)?;
    let current: HashMap<_, _> = durable_claims
        .iter()
        .map(|claim| (claim.work_item_key.as_str(), claim.attempt_key.as_str()))
        .collect();
    for attempt in &ledger.attempts {
        if attempt.state.occupies_slot()
            && current
                .get(attempt.work_item_key.as_str())
                .is_some_and(|attempt_key| *attempt_key != attempt.attempt_key)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Active dispatch attempt '{}' was superseded without terminal evidence",
                    attempt.attempt_key
                ),
            ));
        }
    }
    Ok(())
}

/// Validates one direct Phase 5 replacement against cumulative pass occupancy.
///
/// # Errors
///
/// Returns an error for a stale pass, active work item, unbound batch, or full pool.
pub fn validate_classification_replacement(
    authority_path: &Path,
    pass_id: &str,
    shard_id: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let ledger = open_reconciled(
        DispatchPool::ClassificationShards,
        authority_path,
        &[],
        clock,
    )?;
    if ledger.pass_id.as_deref() != Some(pass_id) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleState,
            "Classification shard belongs to a retired pass",
        ));
    }
    let work_item_key = format!("{pass_id}:{shard_id}");
    if ledger
        .attempts
        .iter()
        .any(|attempt| attempt.work_item_key == work_item_key && attempt.state.occupies_slot())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification shard already has an active dispatch attempt",
        ));
    }
    enforce_claim_preconditions(&ledger, &[()], Some(1))
}

fn enforce_claim_preconditions<T>(
    ledger: &DispatchLedger,
    selected: &[T],
    explicit_count: Option<usize>,
) -> Result<(), AppError> {
    if let Some(attempt) = ledger
        .attempts
        .iter()
        .find(|attempt| attempt.state == DispatchState::Claimed)
    {
        let batch = ledger
            .batches
            .iter()
            .find(|batch| batch.claim_batch_id == attempt.claim_batch_id);
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!(
                "Cannot claim a new batch while unbound batch '{}' remains; replay or reconcile receipt '{}'",
                attempt.claim_batch_id,
                batch.map_or("<recovery receipt>", |batch| batch.receipt_path.as_str())
            ),
        ));
    }
    let occupied = occupied_slots(ledger);
    let available = ledger.max_concurrency.saturating_sub(occupied);
    if explicit_count.is_some_and(|count| count > available as usize) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Requested dispatch count exceeds reservation capacity: maxConcurrency={}, occupiedSlots={}, availableSlots={}",
                ledger.max_concurrency, occupied, available
            ),
        ));
    }
    if selected.len() > available as usize {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!(
                "Dispatch selection exceeds reservation capacity: maxConcurrency={}, occupiedSlots={}, availableSlots={}",
                ledger.max_concurrency, occupied, available
            ),
        ));
    }
    Ok(())
}

/// Binds a complete batch atomically to runtime agent identities.
///
/// # Errors
///
/// Returns an error if any batch identity, attempt, or runtime correlation is
/// invalid; no partial bindings are persisted.
pub fn bind(
    pool: DispatchPool,
    authority_path: &Path,
    claim_batch_id: &str,
    receipt_sha256: &str,
    bindings: &[DispatchBinding],
    runtime_agents_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let mut attempt_keys = HashSet::new();
    let mut agent_ids = HashSet::new();
    for binding in bindings {
        if !attempt_keys.insert(binding.attempt_key.as_str())
            || !agent_ids.insert(binding.agent_id.as_str())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Dispatch bindings contain duplicate attempt or agent identities",
            ));
        }
    }
    let runtime = runtime_agents_path
        .map(|path| load_runtime_agents(path, clock))
        .transpose()?;
    let authority_path = absolute(authority_path)?;
    let authority_sha256 = authority_digest(&authority_path, clock)?;
    let ledger_path = ledger_path_for_pool(pool, &authority_path);
    let transaction = FileTransaction::open_existing_parent(&ledger_path, clock)?;
    let mut ledger = decode(&transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger is missing",
        )
    })?)?;
    validate_authority(&ledger, pool, &authority_path, &authority_sha256)?;
    let batch = ledger
        .batches
        .iter()
        .find(|batch| batch.claim_batch_id == claim_batch_id)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unknown claim batch",
            )
        })?;
    if batch.receipt_sha256 != receipt_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Claim receipt digest does not match the batch",
        ));
    }
    let exact_replay = !bindings.is_empty()
        && bindings.iter().all(|binding| {
            ledger.attempts.iter().any(|attempt| {
                attempt.attempt_key == binding.attempt_key
                    && attempt.state == DispatchState::Bound
                    && attempt.agent_id.as_deref() == Some(binding.agent_id.as_str())
            })
        });
    if pool == DispatchPool::ClassificationShards
        && batch.pass_id.as_deref() != ledger.pass_id.as_deref()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleState,
            "Cannot bind a dispatch batch from a retired classification pass",
        ));
    }
    let open_batch = ledger
        .attempts
        .iter()
        .find(|attempt| attempt.state == DispatchState::Claimed)
        .map(|attempt| attempt.claim_batch_id.as_str());
    if !exact_replay && open_batch != Some(claim_batch_id) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Claim batch is stale or no longer the authorized open batch",
        ));
    }
    let batch_attempts: HashSet<_> = batch.attempt_keys.iter().map(String::as_str).collect();
    let now = clock.now().to_string();
    for binding in bindings {
        if !batch_attempts.contains(binding.attempt_key.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Binding attempt is not part of the authorized claim batch",
            ));
        }
        let duplicate = ledger.attempts.iter().find(|attempt| {
            attempt.agent_id.as_deref() == Some(binding.agent_id.as_str())
                && attempt.attempt_key != binding.attempt_key
        });
        if duplicate.is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Runtime agent is already bound to a different attempt",
            ));
        }
        let attempt = ledger
            .attempts
            .iter()
            .find(|attempt| attempt.attempt_key == binding.attempt_key)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Unknown attempt key",
                )
            })?;
        if attempt.claim_batch_id != claim_batch_id {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Attempt belongs to a different claim batch",
            ));
        }
        match attempt.state {
            DispatchState::Claimed => {}
            DispatchState::Bound
                if attempt.agent_id.as_deref() == Some(binding.agent_id.as_str()) => {}
            DispatchState::Bound => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Attempt already has an immutable runtime binding",
                ));
            }
            _ => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Attempt is not claimable for binding",
                ));
            }
        }
    }
    for binding in bindings {
        if ledger.attempts.iter().any(|attempt| {
            attempt.attempt_key == binding.attempt_key
                && attempt.state == DispatchState::Bound
                && attempt.agent_id.as_deref() == Some(binding.agent_id.as_str())
        }) {
            continue;
        }
        let runtime_name = binding.runtime_name.as_deref().or_else(|| {
            let agents = runtime.as_ref()?;
            agents.get(&binding.agent_id)?.as_deref()
        });
        if runtime_name.is_some_and(|name| name != binding.attempt_key) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Runtime agent name '{}' does not match attempt '{}'",
                    runtime_name.unwrap_or_default(),
                    binding.attempt_key
                ),
            ));
        }
        let verification = if runtime_name.is_some() {
            BindingVerification::VerifiedRuntimeName
        } else {
            BindingVerification::UnverifiedRuntimeCorrelation
        };
        let attempt = ledger
            .attempts
            .iter_mut()
            .find(|attempt| attempt.attempt_key == binding.attempt_key)
            .expect("binding validation proved the attempt exists");
        if attempt.state == DispatchState::Claimed {
            attempt.state = DispatchState::Bound;
            attempt.agent_id = Some(binding.agent_id.clone());
            attempt.binding_verification = Some(verification);
            attempt.bound_at_utc = Some(now.clone());
        } else if attempt.binding_verification != Some(verification) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Idempotent binding replay changed runtime-name verification",
            ));
        }
    }
    publish(&transaction, &ledger)?;
    Ok(json!({
        "pool": pool,
        "claimBatchId": claim_batch_id,
        "receiptSha256": receipt_sha256,
        "boundCount": bindings.len(),
        "occupiedSlots": occupied_slots(&ledger),
        "availableSlots": ledger.max_concurrency.saturating_sub(occupied_slots(&ledger)),
        "maxConcurrency": ledger.max_concurrency
    }))
}

/// Resolves one attempt to an explicit terminal or uncertain state.
///
/// # Errors
///
/// Returns an error for unknown, stale, or invalid terminal transitions.
pub fn resolve(
    pool: DispatchPool,
    authority_path: &Path,
    attempt_key: &str,
    outcome: DispatchState,
    agent_id: Option<&str>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if !matches!(
        outcome,
        DispatchState::Completed
            | DispatchState::Failed
            | DispatchState::Uncertain
            | DispatchState::Abandoned
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Resolve outcome is not supported",
        ));
    }
    if pool == DispatchPool::ClassificationShards
        && matches!(outcome, DispatchState::Completed | DispatchState::Failed)
    {
        begin_classification_termination(authority_path, attempt_key, outcome, agent_id, clock)?;
    }
    let ingestion = if pool == DispatchPool::ClassificationShards
        && matches!(outcome, DispatchState::Completed | DispatchState::Failed)
    {
        match ingest_terminated_classification_attempt(
            authority_path,
            attempt_key,
            outcome,
            agent_id,
            clock,
        ) {
            Ok(ingestion) => ingestion,
            Err(error)
                if outcome == DispatchState::Failed
                    && matches!(
                        classification(&error),
                        ss_ai_runtime::ErrorKind::InvalidInput
                            | ss_ai_runtime::ErrorKind::InvalidResponse
                    ) =>
            {
                record_rejected_ingestion(authority_path, attempt_key, &error, clock)?;
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let authority_path = absolute(authority_path)?;
    let authority_sha256 = authority_digest(&authority_path, clock)?;
    let ledger_path = ledger_path_for_pool(pool, &authority_path);
    let transaction = FileTransaction::open_existing_parent(&ledger_path, clock)?;
    let mut ledger = decode(&transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger is missing",
        )
    })?)?;
    validate_authority(&ledger, pool, &authority_path, &authority_sha256)?;
    let attempt = ledger
        .attempts
        .iter_mut()
        .find(|attempt| attempt.attempt_key == attempt_key)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unknown attempt key",
            )
        })?;
    if agent_id.is_some_and(|id| attempt.agent_id.as_deref() != Some(id)) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Resolve agent identity does not match the immutable binding",
        ));
    }
    if attempt.state.is_terminal() {
        if attempt.state == outcome
            || (attempt.state == DispatchState::RecoveredCompleted
                && outcome == DispatchState::Completed)
        {
            let mut result =
                json!({"attemptKey": attempt_key, "state": attempt.state, "idempotent": true});
            if let Some(termination) = &attempt.termination
                && let Some(object) = result.as_object_mut()
            {
                object.insert(
                    "ingestion".to_owned(),
                    json!({"recorded": termination.recorded}),
                );
            }
            return Ok(result);
        }
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Terminal attempt cannot transition to another state",
        ));
    }
    if outcome == DispatchState::Abandoned && attempt.state != DispatchState::Claimed {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Only an unbound claimed attempt can be abandoned",
        ));
    }
    if outcome == DispatchState::Abandoned && attempt.termination.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Claimed attempt has a durable termination intent",
        ));
    }
    let now = clock.now().to_string();
    let persisted_outcome = if outcome == DispatchState::Completed
        && matches!(
            attempt.state,
            DispatchState::Claimed | DispatchState::Uncertain
        ) {
        DispatchState::RecoveredCompleted
    } else {
        outcome
    };
    if persisted_outcome.occupies_slot() {
        attempt.state = persisted_outcome;
        attempt.terminal_at_utc = None;
        attempt.terminal_reason =
            Some("Ambiguous launch; runtime ownership remains reserved".to_owned());
    } else {
        attempt.state = persisted_outcome;
        attempt.terminal_at_utc = Some(now);
        attempt.terminal_reason = Some(format!(
            "Explicit {} resolution",
            outcome_name(persisted_outcome)
        ));
    }
    publish(&transaction, &ledger)?;
    let mut result = json!({
        "attemptKey": attempt_key,
        "state": persisted_outcome,
        "occupiedSlots": occupied_slots(&ledger),
        "availableSlots": ledger.max_concurrency.saturating_sub(occupied_slots(&ledger))
    });
    if let Some(ingestion) = ingestion
        && let Some(object) = result.as_object_mut()
    {
        object.insert("ingestion".to_owned(), ingestion);
    }
    Ok(result)
}

fn begin_classification_termination(
    authority_path: &Path,
    attempt_key: &str,
    outcome: DispatchState,
    agent_id: Option<&str>,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let authority_path = absolute(authority_path)?;
    let authority_sha256 = authority_digest(&authority_path, clock)?;
    let ledger_path = ledger_path_for_pool(DispatchPool::ClassificationShards, &authority_path);
    let transaction = FileTransaction::open_existing_parent(&ledger_path, clock)?;
    let mut ledger = decode(&transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger is missing",
        )
    })?)?;
    validate_authority(
        &ledger,
        DispatchPool::ClassificationShards,
        &authority_path,
        &authority_sha256,
    )?;
    let attempt = ledger
        .attempts
        .iter_mut()
        .find(|attempt| attempt.attempt_key == attempt_key)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unknown classification attempt key",
            )
        })?;
    if attempt.state.is_terminal() {
        return Ok(());
    }
    if agent_id.is_some_and(|id| attempt.agent_id.as_deref() != Some(id)) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Resolve agent identity does not match the immutable binding",
        ));
    }
    if attempt
        .termination
        .as_ref()
        .is_some_and(|termination| termination.outcome != outcome)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification termination intent changed outcome",
        ));
    }
    if attempt.termination.is_none() {
        attempt.termination = Some(DispatchTermination {
            outcome,
            recorded: Vec::new(),
        });
        publish(&transaction, &ledger)?;
    }
    Ok(())
}

fn record_rejected_ingestion(
    authority_path: &Path,
    attempt_key: &str,
    error: &AppError,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let authority_path = absolute(authority_path)?;
    let ledger_path = ledger_path_for_pool(DispatchPool::ClassificationShards, &authority_path);
    let transaction = FileTransaction::open_existing_parent(&ledger_path, clock)?;
    let mut ledger = decode(&transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger is missing",
        )
    })?)?;
    let attempt = ledger
        .attempts
        .iter_mut()
        .find(|attempt| attempt.attempt_key == attempt_key)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification attempt disappeared during ingestion",
            )
        })?;
    let diagnostic = error.to_string();
    attempt.ingestion_diagnostic = Some(
        diagnostic
            .chars()
            .take(FAILURE_SAMPLE_IDENTIFIER_LIMIT * 4)
            .collect(),
    );
    publish(&transaction, &ledger)
}

/// Commits one declared Phase 5 staging file only after explicit termination.
fn ingest_terminated_classification_attempt(
    authority_path: &Path,
    attempt_key: &str,
    outcome: DispatchState,
    agent_id: Option<&str>,
    clock: &dyn Clock,
) -> Result<Option<Value>, AppError> {
    let authority_path = absolute(authority_path)?;
    let ledger = open_reconciled(
        DispatchPool::ClassificationShards,
        &authority_path,
        &[],
        clock,
    )?;
    let attempt = ledger
        .attempts
        .iter()
        .find(|attempt| attempt.attempt_key == attempt_key)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unknown classification attempt key",
            )
        })?;
    if attempt.state.is_terminal() {
        return Ok(None);
    }
    if attempt
        .termination
        .as_ref()
        .is_none_or(|value| value.outcome != outcome)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification termination lacks durable intent",
        ));
    }
    if agent_id.is_some_and(|id| attempt.agent_id.as_deref() != Some(id)) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Resolve agent identity does not match the immutable binding",
        ));
    }
    let batch = ledger
        .batches
        .iter()
        .find(|batch| batch.claim_batch_id == attempt.claim_batch_id)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification attempt references an unknown batch",
            )
        })?;
    if batch.pass_id != attempt.pass_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification batch and attempt pass identities differ",
        ));
    }
    let assignment_bytes =
        read_bytes(Path::new(&attempt.assignment_path), clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification assignment is missing",
            )
        })?;
    let assignment = worker_input::classification_assignment_authority(&assignment_bytes)?;
    if assignment.schema_version != worker_input::ASSIGNMENT_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification assignment schema is incompatible",
        ));
    }
    if assignment.phase != "autoApprove" {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification attempt assignment has a different phase",
        ));
    }
    let shard_manifest_path = PathBuf::from(assignment.shard_manifest_path.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification assignment lacks a shard manifest",
        )
    })?);
    let shard_id = assignment.shard_id.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification assignment lacks a shard ID",
        )
    })?;
    let (manifest, manifest_bytes) =
        classification_shards::read_manifest_bytes(&shard_manifest_path, clock)?;
    if attempt.pass_id.as_deref() != Some(manifest.pass_id.as_str()) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification assignment belongs to a different pass",
        ));
    }
    let expected_work_item = format!("{}:{shard_id}", manifest.pass_id);
    if attempt.work_item_key != expected_work_item {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification assignment work item differs from its claimed identity",
        ));
    }
    if bytes_hash(&manifest_bytes) != batch.authority_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleState,
            "Classification manifest differs from its dispatch receipt",
        ));
    }
    let shard = classification_shards::select_shard(&manifest, &shard_id)?;
    let staged_path = Path::new(&shard.staging_decision_path);
    if read_bytes(staged_path, clock)?.is_none() {
        return Ok(None);
    }
    let result = audit::add_terminated_shard_decisions(
        Path::new(&manifest.decisions_path),
        staged_path,
        &shard_manifest_path,
        &shard_id,
        outcome == DispatchState::Failed,
        &clock.now().to_string(),
        &batch.authority_sha256,
        attempt_key,
        clock,
    )?;
    Ok(Some(result))
}

/// Reconciles a bounded ledger page with durable completion and runtime state.
///
/// Inspection is side-effect free unless `apply` is true. Mutation reopens the
/// ledger transaction and revalidates the authority before committing.
///
/// # Errors
///
/// Returns an error for malformed cursors, snapshots, or incompatible state.
#[expect(
    clippy::too_many_arguments,
    reason = "Reconciliation explicitly binds authority, completion evidence, runtime evidence, paging, and apply mode"
)]
pub fn reconcile<S: BuildHasher, T: BuildHasher>(
    pool: DispatchPool,
    authority_path: &Path,
    completed_work_items: &HashSet<String, S>,
    failed_work_items: &HashMap<String, String, T>,
    durable_claims: &[DurableClaim],
    runtime_agents_path: Option<&Path>,
    after: Option<&str>,
    apply: bool,
    clock: &dyn Clock,
) -> Result<ReconcileSummary, AppError> {
    let runtime = runtime_agents_path
        .map(|path| load_runtime_agents(path, clock))
        .transpose()?;
    let initial =
        open_reconciled_with_recovery(pool, authority_path, durable_claims, apply, clock)?;
    let start = cursor_start(after, &initial.attempts)?;
    let mut projected = initial.clone();
    let page = projected.attempts.iter_mut().skip(start).take(PAGE_LIMIT);
    let now = clock.now().to_string();
    let mut completed_count: usize = 0;
    let mut bound_count: usize = 0;
    let mut uncertain_count: usize = 0;
    let mut diagnostics = Vec::new();
    for attempt in page {
        let mut transitioned = false;
        let own_failure = failed_work_items
            .get(&attempt.work_item_key)
            .is_some_and(|attempt_key| attempt_key == &attempt.attempt_key);
        if !attempt.state.is_terminal()
            && (completed_work_items.contains(&attempt.work_item_key) || own_failure)
        {
            let completed = completed_work_items.contains(&attempt.work_item_key);
            attempt.state = if completed {
                if attempt.state == DispatchState::Bound {
                    DispatchState::Completed
                } else {
                    DispatchState::RecoveredCompleted
                }
            } else {
                DispatchState::Failed
            };
            attempt.terminal_at_utc = Some(now.clone());
            attempt.terminal_reason = Some(if completed {
                "Durable reviewer completion observed".to_owned()
            } else {
                "Durable reviewer failure observed".to_owned()
            });
            completed_count = completed_count.saturating_add(usize::from(completed));
            transitioned = true;
        } else if let Some(agents) = &runtime
            && attempt.state == DispatchState::Claimed
            && attempt.agent_id.is_none()
        {
            let matches: Vec<_> = agents
                .iter()
                .filter(|(_, name)| name.as_deref() == Some(attempt.attempt_key.as_str()))
                .map(|(id, _)| id)
                .collect();
            if matches.len() == 1 {
                let matched_agent = matches
                    .first()
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Runtime match disappeared during reconciliation",
                        )
                    })?
                    .as_str();
                let duplicate = initial.attempts.iter().any(|other| {
                    other.attempt_key != attempt.attempt_key
                        && other.agent_id.as_deref() == Some(matched_agent)
                });
                if !duplicate {
                    attempt.state = DispatchState::Bound;
                    attempt.agent_id = Some(matched_agent.to_owned());
                    attempt.binding_verification = Some(BindingVerification::VerifiedRuntimeName);
                    attempt.bound_at_utc = Some(now.clone());
                    attempt.terminal_at_utc = None;
                    attempt.terminal_reason = None;
                    bound_count = bound_count.saturating_add(1);
                    transitioned = true;
                }
            } else if !attempt.state.is_terminal()
                && !completed_work_items.contains(&attempt.work_item_key)
            {
                attempt.state = DispatchState::Uncertain;
                attempt.terminal_reason =
                    Some("Runtime snapshot did not prove a matching launch".to_owned());
                uncertain_count = uncertain_count.saturating_add(1);
                transitioned = true;
            }
        }
        diagnostics.push(json!({
            "attemptKey": attempt.attempt_key,
            "workItemKey": attempt.work_item_key,
            "state": attempt.state,
            "transitionProjected": transitioned
        }));
    }
    let page_end = start.saturating_add(PAGE_LIMIT).min(initial.attempts.len());
    let next_after = (page_end < initial.attempts.len())
        .then(|| page_end.checked_sub(1))
        .flatten()
        .and_then(|index| initial.attempts.get(index))
        .map(|attempt| encode_cursor(&attempt.attempt_key));
    if apply {
        projected.peak_occupied_slots = projected
            .peak_occupied_slots
            .max(occupied_slots(&projected));
        let authority_path = absolute(authority_path)?;
        let authority_sha256 = authority_digest(&authority_path, clock)?;
        let transaction = FileTransaction::open_existing_parent(
            &ledger_path_for_pool(pool, &authority_path),
            clock,
        )?;
        let current = decode(&transaction.read_bytes()?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch ledger is missing",
            )
        })?)?;
        validate_authority(&current, pool, &authority_path, &authority_sha256)?;
        if current != initial {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleState,
                "Dispatch ledger changed during reconciliation",
            ));
        }
        publish(&transaction, &projected)?;
    }
    Ok(ReconcileSummary {
        applied: apply,
        completed_count,
        bound_count,
        uncertain_count,
        diagnostics,
        next_after,
    })
}

/// Reconciles every ledger page and returns only bounded aggregate counts.
///
/// # Errors
///
/// Returns an error for malformed input or a cursor that does not advance.
#[expect(
    clippy::too_many_arguments,
    reason = "The all-pages façade carries the same explicit reconciliation authority as one page"
)]
pub fn reconcile_all<S: BuildHasher, T: BuildHasher>(
    pool: DispatchPool,
    authority_path: &Path,
    completed_work_items: &HashSet<String, S>,
    failed_work_items: &HashMap<String, String, T>,
    durable_claims: &[DurableClaim],
    runtime_agents_path: Option<&Path>,
    apply: bool,
    clock: &dyn Clock,
) -> Result<ReconcileTotals, AppError> {
    let mut after = None;
    let mut totals = ReconcileTotals {
        pages: 0,
        completed_count: 0,
        bound_count: 0,
        uncertain_count: 0,
    };
    loop {
        let page = reconcile(
            pool,
            authority_path,
            completed_work_items,
            failed_work_items,
            durable_claims,
            runtime_agents_path,
            after.as_deref(),
            apply,
            clock,
        )?;
        totals.pages = totals.pages.saturating_add(1);
        totals.completed_count = totals
            .completed_count
            .saturating_add(u64::try_from(page.completed_count).unwrap_or(u64::MAX));
        totals.bound_count = totals
            .bound_count
            .saturating_add(u64::try_from(page.bound_count).unwrap_or(u64::MAX));
        totals.uncertain_count = totals
            .uncertain_count
            .saturating_add(u64::try_from(page.uncertain_count).unwrap_or(u64::MAX));
        if page
            .next_after
            .as_ref()
            .zip(after.as_ref())
            .is_some_and(|(next, current)| next == current)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Reconciliation cursor did not advance",
            ));
        }
        after = page.next_after;
        if after.is_none() {
            return Ok(totals);
        }
    }
}

/// Returns bounded dispatch integrity diagnostics.
///
/// This operation is read-only; it validates schemas and identity but never
/// recovers missing claims or writes state.
///
/// # Errors
///
/// Returns an error for incompatible state or I/O.
pub fn validate(
    pool: DispatchPool,
    authority_path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let authority_path = absolute(authority_path)?;
    let authority_sha256 = authority_digest(&authority_path, clock)?;
    let ledger_path = ledger_path_for_pool(pool, &authority_path);
    let bytes = read_bytes(&ledger_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger is missing",
        )
    })?;
    let ledger = decode(&bytes)?;
    validate_authority(&ledger, pool, &authority_path, &authority_sha256)?;
    validate_ledger(&ledger)?;
    let unbound: Vec<_> = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Claimed)
        .take(PAGE_LIMIT)
        .map(|attempt| json!({"attemptKey":attempt.attempt_key,"claimBatchId":attempt.claim_batch_id}))
        .collect();
    let uncertain: Vec<_> = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Uncertain)
        .take(PAGE_LIMIT)
        .map(|attempt| json!({"attemptKey":attempt.attempt_key,"agentId":attempt.agent_id}))
        .collect();
    let unverified: Vec<_> = ledger
        .attempts
        .iter()
        .filter(|attempt| {
            attempt.binding_verification == Some(BindingVerification::UnverifiedRuntimeCorrelation)
                && attempt.state == DispatchState::Bound
        })
        .take(PAGE_LIMIT)
        .map(|attempt| json!({"attemptKey":attempt.attempt_key,"agentId":attempt.agent_id}))
        .collect();
    let unbound_count = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Claimed)
        .count();
    let uncertain_count = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Uncertain)
        .count();
    let unverified_count = ledger
        .attempts
        .iter()
        .filter(|attempt| {
            attempt.binding_verification == Some(BindingVerification::UnverifiedRuntimeCorrelation)
                && attempt.state == DispatchState::Bound
        })
        .count();
    let occupied = occupied_slots(&ledger);
    Ok(json!({
        "isClean": unbound_count == 0
            && uncertain_count == 0
            && unverified_count == 0
            && (pool != DispatchPool::ClassificationShards
                || occupied == 0),
        "unboundCount": unbound_count,
        "uncertainCount": uncertain_count,
        "unverifiedBindingCount": unverified_count,
        "peakOccupiedSlots": ledger.peak_occupied_slots,
        "occupiedSlots": occupied,
        "availableSlots": ledger.max_concurrency.saturating_sub(occupied),
        "maxConcurrency": ledger.max_concurrency,
        "diagnostics": {
            "unbound": unbound,
            "uncertain": uncertain,
            "unverifiedBindings": unverified
        }
    }))
}

/// Reads durable reviewer claims from the coordinator queue.
///
/// # Errors
///
/// Returns an error when the queue claims do not contain complete identities.
pub fn reviewer_claims_from_queue(queue: &Value) -> Result<Vec<DurableClaim>, AppError> {
    let queue: CoordinatorQueueProjection = serde_json::from_value(queue.clone())?;
    claims_from_coordinator_queue(queue, CoordinatorQueueKind::FocusAreas)
}

/// Reads durable Phase 2A claims from a filter coordinator queue.
///
/// # Errors
///
/// Returns an error when the queue claims do not contain complete identities.
pub fn filter_claims_from_queue(queue: &Value) -> Result<Vec<DurableClaim>, AppError> {
    let queue: CoordinatorQueueProjection = serde_json::from_value(queue.clone())?;
    claims_from_coordinator_queue(queue, CoordinatorQueueKind::FilterGroups)
}

/// Reads reviewer claims from the authoritative queue bytes.
fn reviewer_claims_from_bytes(bytes: &[u8]) -> Result<Vec<DurableClaim>, AppError> {
    let queue: CoordinatorQueueProjection = serde_json::from_slice(bytes)?;
    claims_from_coordinator_queue(queue, CoordinatorQueueKind::FocusAreas)
}

/// Reads filter-group claims from the authoritative queue bytes.
fn filter_claims_from_bytes(bytes: &[u8]) -> Result<Vec<DurableClaim>, AppError> {
    let queue: CoordinatorQueueProjection = serde_json::from_slice(bytes)?;
    claims_from_coordinator_queue(queue, CoordinatorQueueKind::FilterGroups)
}

fn claims_from_coordinator_queue(
    queue: CoordinatorQueueProjection,
    expected_kind: CoordinatorQueueKind,
) -> Result<Vec<DurableClaim>, AppError> {
    if queue.schema_version != 2 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Coordinator queue schema version changed",
        ));
    }
    if queue.kind != expected_kind {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Coordinator queue kind changed",
        ));
    }
    let queue_name = match expected_kind {
        CoordinatorQueueKind::FocusAreas => "Review",
        CoordinatorQueueKind::FilterGroups => "Filter",
    };
    queue
        .claimed
        .into_iter()
        .filter(|claim| claim.attempt_name.is_some())
        .map(|claim| {
            let attempt_key = required_claim_string(claim.attempt_name, "attemptName", queue_name)?;
            let work_item_key = match expected_kind {
                CoordinatorQueueKind::FocusAreas => {
                    required_claim_string(claim.reviewer_id, "reviewerId", queue_name)?
                }
                CoordinatorQueueKind::FilterGroups => {
                    required_claim_string(claim.group_id, "groupId", queue_name)?
                }
            };
            Ok(DurableClaim {
                attempt_key,
                work_item_key,
                assignment_path: required_claim_string(
                    claim.assignment_path,
                    "assignmentPath",
                    queue_name,
                )?,
                claimed_at_utc: required_claim_string(
                    Some(claim.claimed_at_utc),
                    "claimedAtUtc",
                    queue_name,
                )?,
            })
        })
        .collect()
}

/// Requires one projected claim identity after a claim has an attempt name.
fn required_claim_string(
    value: Option<String>,
    field: &str,
    queue_name: &str,
) -> Result<String, AppError> {
    value
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("{queue_name} durable claim field '{field}' is missing"),
            )
        })
}

/// Reads reviewer claims through immutable manifest authority.
///
/// # Errors
///
/// Returns an error when the manifest or coordinator queue is malformed.
pub fn reviewer_claims_for_manifest(
    manifest_path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<DurableClaim>, AppError> {
    let manifest = review_work::read_manifest(manifest_path, clock)?;
    let manifest: ReviewManifestQueueProjection =
        serde_json::from_value(manifest.as_value().clone())?;
    let queue_path = PathBuf::from(manifest.focus_area_queue_path);
    let bytes = read_bytes(&queue_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Review coordinator queue is missing",
        )
    })?;
    reviewer_claims_from_bytes(&bytes)
}

/// Reads Phase 2A filter claims through immutable manifest authority.
///
/// # Errors
///
/// Returns an error for a missing or malformed manifest or queue.
pub fn filter_claims_for_manifest(
    manifest_path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<DurableClaim>, AppError> {
    let manifest = review_filter::read_manifest(manifest_path, clock)?;
    let manifest: FilterManifestQueueProjection = serde_json::from_value(manifest)?;
    let queue_path = Path::new(&manifest.queue_path);
    let bytes = read_bytes(queue_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Filter coordinator queue is missing",
        )
    })?;
    filter_claims_from_bytes(&bytes)
}

/// Reads Phase 2C writeup claims beside the review-work manifest.
///
/// # Errors
///
/// Returns an error for a missing or malformed claims record.
pub fn writeup_claims_for_manifest(
    manifest_path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<DurableClaim>, AppError> {
    let path = manifest_path.with_file_name("writeup-dispatch-claims.json");
    let bytes = read_bytes(&path, clock)?;
    writeup_claims_from_bytes(manifest_path, bytes.as_deref())
}

fn writeup_work_item_key(reviewer_id: &str, writeup_id: &str) -> String {
    format!("{reviewer_id}:{writeup_id}")
}

/// Reads durable claims while retaining the authoritative queue transaction.
///
/// # Errors
///
/// Returns an error when the claims record is absent when required or violates
/// its schema and manifest binding.
pub fn retain_claims_for_pool<'a>(
    pool: DispatchPool,
    manifest_path: &Path,
    clock: &'a dyn Clock,
) -> Result<RetainedClaims<'a>, AppError> {
    let (path, parse_manifest_queue) = match pool {
        DispatchPool::Reviewers => {
            let manifest = review_work::read_manifest(manifest_path, clock)?;
            let manifest: ReviewManifestQueueProjection =
                serde_json::from_value(manifest.as_value().clone())?;
            (PathBuf::from(manifest.focus_area_queue_path), true)
        }
        DispatchPool::FilterGroups => {
            let manifest = review_filter::read_manifest(manifest_path, clock)?;
            let manifest: FilterManifestQueueProjection = serde_json::from_value(manifest)?;
            (PathBuf::from(manifest.queue_path), true)
        }
        DispatchPool::Writeups => (
            manifest_path.with_file_name("writeup-dispatch-claims.json"),
            false,
        ),
        DispatchPool::ClassificationShards => {
            return Ok(RetainedClaims {
                _transaction: None,
                claims: Vec::new(),
            });
        }
    };
    let transaction = if parse_manifest_queue {
        FileTransaction::open_existing_parent(&path, clock)?
    } else {
        FileTransaction::open(&path, clock)?
    };
    let bytes = transaction.read_bytes()?;
    let claims = if parse_manifest_queue {
        let bytes = bytes.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Coordinator queue is missing",
            )
        })?;
        match pool {
            DispatchPool::Reviewers => reviewer_claims_from_bytes(&bytes)?,
            DispatchPool::FilterGroups => filter_claims_from_bytes(&bytes)?,
            DispatchPool::Writeups | DispatchPool::ClassificationShards => unreachable!(),
        }
    } else {
        writeup_claims_from_bytes(manifest_path, bytes.as_deref())?
    };
    Ok(RetainedClaims {
        _transaction: Some(transaction),
        claims,
    })
}

/// Validates manifest source identity and retains the filter seal fence.
///
/// The returned lock must remain held through claims and ledger recovery.
/// Writeup and reviewer manifests have no additional shared seal resource.
///
/// # Errors
///
/// Returns an error for a missing, malformed, or source-mismatched manifest.
pub fn retain_manifest_authority(
    pool: DispatchPool,
    manifest_path: &Path,
    expected_source_root: &str,
    expected_generation: u64,
    clock: &dyn Clock,
) -> Result<Option<ResourceLock>, AppError> {
    match pool {
        DispatchPool::FilterGroups => {
            let manifest = review_filter::read_manifest(manifest_path, clock)?;
            validate_manifest_binding(&manifest, expected_source_root, expected_generation)?;
            review_filter::open_shared_seal_lock(&manifest, clock).map(Some)
        }
        DispatchPool::Writeups | DispatchPool::Reviewers => {
            let manifest = review_work::read_manifest(manifest_path, clock)?;
            validate_manifest_binding(
                manifest.as_value(),
                expected_source_root,
                expected_generation,
            )?;
            Ok(None)
        }
        DispatchPool::ClassificationShards => Ok(None),
    }
}

fn validate_manifest_binding(
    manifest: &Value,
    expected_source_root: &str,
    expected_generation: u64,
) -> Result<(), AppError> {
    let manifest: ManifestSourceBindingProjection = serde_json::from_value(manifest.clone())?;
    if manifest.repository_root != expected_source_root
        || manifest.source_generation != expected_generation
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Worker manifest is not bound to the verified source",
        ));
    }
    Ok(())
}

fn writeup_claims_from_bytes(
    manifest_path: &Path,
    bytes: Option<&[u8]>,
) -> Result<Vec<DurableClaim>, AppError> {
    let Some(bytes) = bytes else {
        return Ok(Vec::new());
    };
    let value: worker_input::WriteupDispatchClaims = serde_json::from_slice(bytes)?;
    if value.schema_version != 1 || value.manifest_path != path_text(&absolute(manifest_path)?)? {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Writeup dispatch claims schema or manifest binding is incompatible",
        ));
    }
    let mut seen = HashSet::new();
    value
        .claims
        .into_iter()
        .map(|claim| {
            let work_item_key = writeup_work_item_key(&claim.reviewer_id, &claim.writeup_id);
            if !seen.insert(work_item_key.clone()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Writeup dispatch claims contain duplicate work-item identities",
                ));
            }
            Ok(DurableClaim {
                attempt_key: claim.attempt_name,
                work_item_key,
                assignment_path: claim.assignment_path,
                claimed_at_utc: claim.claimed_at_utc,
            })
        })
        .collect()
}

/// Loads the external durable claims for one externally queued pool.
///
/// # Errors
///
/// Returns an error when pool authority or claim records are invalid.
pub fn claims_for_pool(
    pool: DispatchPool,
    manifest_path: &Path,
    clock: &dyn Clock,
) -> Result<Vec<DurableClaim>, AppError> {
    match pool {
        DispatchPool::Reviewers => reviewer_claims_for_manifest(manifest_path, clock),
        DispatchPool::FilterGroups => filter_claims_for_manifest(manifest_path, clock),
        DispatchPool::Writeups => writeup_claims_for_manifest(manifest_path, clock),
        DispatchPool::ClassificationShards => Ok(Vec::new()),
    }
}

/// Returns completed reviewers and failures keyed by their originating attempts.
///
/// # Errors
///
/// Returns an error when the durable manifest status cannot be read.
pub fn reviewer_outcomes(
    manifest_path: &Path,
    clock: &dyn Clock,
) -> Result<(HashSet<String>, HashMap<String, String>), AppError> {
    let status = review_work::detection_status(manifest_path, clock)?;
    let status: ReviewerDispatchStatus = serde_json::from_value(status)?;
    let completed = status.completed_reviewer_ids.into_iter().collect();
    let failed = status
        .failed_reviewers
        .into_iter()
        .map(|item| {
            Ok((
                required_status_string(item.reviewer_id, "reviewerId")?,
                required_status_string(item.attempt_name, "attemptName")?,
            ))
        })
        .collect::<Result<_, AppError>>()?;
    Ok((completed, failed))
}

/// Returns durable outcomes for filter-group claims.
///
/// # Errors
///
/// Returns an error when the semantic-filter status is invalid.
pub fn filter_outcomes(
    manifest_path: &Path,
    clock: &dyn Clock,
) -> Result<(HashSet<String>, HashMap<String, String>), AppError> {
    let status = review_filter::status(manifest_path, clock)?;
    let status: FilterDispatchStatus = serde_json::from_value(status)?;
    let completed = status.completed_group_ids.into_iter().collect();
    Ok((completed, HashMap::new()))
}

/// Returns durable outcomes for materialized Phase 2C writeups.
///
/// # Errors
///
/// Returns an error when review state or dispatch claims are invalid.
pub fn writeup_outcomes(
    manifest_path: &Path,
    clock: &dyn Clock,
) -> Result<(HashSet<String>, HashMap<String, String>), AppError> {
    let status = review_work::writeup_status(manifest_path, clock)?;
    let status: WriteupDispatchStatus = serde_json::from_value(status)?;
    let claims = writeup_claims_for_manifest(manifest_path, clock)?;
    if !status.incomplete_detection_reviewer_ids.is_empty() {
        return Ok((HashSet::new(), HashMap::new()));
    }
    let pending: HashSet<_> = status
        .remaining_pending_writeups
        .into_iter()
        .map(|item| writeup_work_item_key(&item.reviewer_id, &item.writeup_id))
        .collect();
    let completed = claims
        .into_iter()
        .filter(|claim| !pending.contains(&claim.work_item_key))
        .map(|claim| claim.work_item_key)
        .collect();
    Ok((completed, HashMap::new()))
}

/// Loads completion evidence for one dispatch pool.
///
/// # Errors
///
/// Returns an error when the pool has invalid durable outcome evidence.
pub fn outcomes_for_pool(
    pool: DispatchPool,
    manifest_path: &Path,
    clock: &dyn Clock,
) -> Result<(HashSet<String>, HashMap<String, String>), AppError> {
    match pool {
        DispatchPool::Reviewers => reviewer_outcomes(manifest_path, clock),
        DispatchPool::FilterGroups => filter_outcomes(manifest_path, clock),
        DispatchPool::Writeups => writeup_outcomes(manifest_path, clock),
        DispatchPool::ClassificationShards => Ok((HashSet::new(), HashMap::new())),
    }
}

/// Returns the current pool reservation projection.
#[must_use]
pub fn capacity(ledger: &DispatchLedger) -> Value {
    let occupied = occupied_slots(ledger);
    json!({
        "maxConcurrency": ledger.max_concurrency,
        "occupiedSlots": occupied,
        "availableSlots": ledger.max_concurrency.saturating_sub(occupied),
        "peakOccupiedSlots": ledger.peak_occupied_slots
    })
}

/// Computes the pure Phase 2B next action before any new claim is authorized.
///
/// The caller may supply a prepared task result to turn `RunTasks` from a
/// prospective action into an explicit durable transition.
pub fn plan_reviewers(
    ledger: &DispatchLedger,
    detection_status: &Value,
    prepared: Option<&Value>,
) -> Result<NextAction, AppError> {
    let status: ReviewerDispatchStatus =
        serde_json::from_value(detection_status.clone()).map_err(|_error| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidResponse,
                "Review detection status lacks required typed fields",
            )
        })?;
    let unbound: Vec<_> = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Claimed)
        .collect();
    let uncertain_count = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Uncertain)
        .count();
    let occupied = occupied_slots(ledger);
    if status.all_complete && occupied == 0 {
        return Ok(NextAction::PhaseComplete {
            pool: DispatchPool::Reviewers,
            summary: serde_json::to_value(&status.counts)?,
        });
    }
    if let Some(prepared) = prepared {
        let prepared: PreparedDispatchProjection = serde_json::from_value(prepared.clone())?;
        let (prepared, tasks) = prepared.into_task_values()?;
        return Ok(NextAction::RunTasks {
            pool: DispatchPool::Reviewers,
            claim_batch_id: prepared.claim_batch_id,
            receipt_sha256: prepared.receipt_sha256,
            max_concurrency: prepared.max_concurrency,
            occupied_slots: prepared.occupied_slots,
            available_slots: prepared.available_slots,
            tasks,
        });
    }
    if !unbound.is_empty() || uncertain_count != 0 {
        return Ok(NextAction::NeedReconciliation {
            pool: DispatchPool::Reviewers,
            reason: if !unbound.is_empty() {
                "unbound_dispatch_batch"
            } else {
                "uncertain_dispatch"
            }
            .to_owned(),
            unbound_batch_id: unbound
                .first()
                .map(|attempt| attempt.claim_batch_id.clone()),
            summary: json!({
                "unboundCount": unbound.len(),
                "uncertainCount": uncertain_count,
                "peakOccupiedSlots": ledger.peak_occupied_slots
            }),
        });
    }
    let failures = &status.failed_reviewers;
    if !failures.is_empty() {
        let sample: Vec<_> = failures
            .iter()
            .take(FAILURE_SAMPLE_LIMIT)
            .map(failure_sample)
            .collect();
        return Ok(NextAction::NeedAgentJudgment {
            pool: DispatchPool::Reviewers,
            reason: "failed_reviewers_require_replacement_decision".to_owned(),
            artifact_path: failures
                .first()
                .and_then(|failure| failure.artifact_path.clone()),
            summary: json!({
                "failedReviewerCount": failures.len(),
                "failedReviewersSample": sample,
                "sampleTruncated": failures.len() > FAILURE_SAMPLE_LIMIT
            }),
        });
    }
    let pending_count = status.queued_reviewer_ids.as_ref().map_or_else(
        || {
            status
                .counts
                .queued
                .and_then(|count| usize::try_from(count).ok())
                .unwrap_or_default()
        },
        Vec::len,
    );
    if occupied != 0 {
        return Ok(NextAction::WaitForTasks {
            pool: DispatchPool::Reviewers,
            max_concurrency: ledger.max_concurrency,
            occupied_slots: occupied,
            active_count: ledger
                .attempts
                .iter()
                .filter(|attempt| attempt.state == DispatchState::Bound)
                .count(),
            uncertain_count,
            pending_count,
        });
    }
    if pending_count == 0 {
        let incomplete: Vec<_> = status
            .incomplete_reviewers
            .iter()
            .filter(|incomplete| {
                ledger
                    .attempts
                    .iter()
                    .any(|attempt| attempt.work_item_key == incomplete.reviewer_id)
            })
            .take(FAILURE_SAMPLE_LIMIT)
            .collect();
        if !incomplete.is_empty() {
            return Ok(NextAction::NeedAgentJudgment {
                pool: DispatchPool::Reviewers,
                reason: "incomplete_claimed_reviewer_has_no_live_reservation".to_owned(),
                artifact_path: incomplete
                    .first()
                    .and_then(|item| item.journal_path.clone()),
                summary: json!({
                    "incompleteReviewerCount": status.counts.incomplete
                        .unwrap_or(incomplete.len() as u64),
                    "incompleteReviewersSample": incomplete,
                    "sampleTruncated": status.counts.incomplete
                        .unwrap_or(incomplete.len() as u64)
                        > FAILURE_SAMPLE_LIMIT as u64
                }),
            });
        }
    }
    Ok(NextAction::WaitForTasks {
        pool: DispatchPool::Reviewers,
        max_concurrency: ledger.max_concurrency,
        occupied_slots: occupied,
        active_count: 0,
        uncertain_count: 0,
        pending_count,
    })
}

/// Computes a bounded Phase 2A or Phase 2C next action.
///
/// The supplied status is read-only; a prepared response is accepted only when
/// it names the ledger's one newly unbound batch.
pub fn plan_external_pool(
    pool: DispatchPool,
    ledger: &DispatchLedger,
    status: &Value,
    prepared: Option<&Value>,
) -> Result<NextAction, AppError> {
    if matches!(
        pool,
        DispatchPool::Reviewers | DispatchPool::ClassificationShards
    ) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "External pool planner requires filter-groups or writeups",
        ));
    }
    if let Some(prepared) = prepared {
        let prepared: PreparedDispatchProjection = serde_json::from_value(prepared.clone())?;
        if prepared.items.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidResponse,
                "Prepared dispatch response is empty",
            ));
        }
        let (prepared, tasks) = prepared.into_task_values()?;
        return Ok(NextAction::RunTasks {
            pool,
            claim_batch_id: prepared.claim_batch_id,
            receipt_sha256: prepared.receipt_sha256,
            max_concurrency: prepared.max_concurrency,
            occupied_slots: prepared.occupied_slots,
            available_slots: prepared.available_slots,
            tasks,
        });
    }
    let unbound: Vec<_> = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Claimed)
        .collect();
    let uncertain_count = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Uncertain)
        .count();
    if !unbound.is_empty() || uncertain_count != 0 {
        return Ok(NextAction::NeedReconciliation {
            pool,
            reason: if unbound.is_empty() {
                "uncertain_dispatch"
            } else {
                "unbound_dispatch_batch"
            }
            .to_owned(),
            unbound_batch_id: unbound
                .first()
                .map(|attempt| attempt.claim_batch_id.clone()),
            summary: json!({
                "unboundCount": unbound.len(),
                "uncertainCount": uncertain_count,
                "peakOccupiedSlots": ledger.peak_occupied_slots
            }),
        });
    }
    let occupied = occupied_slots(ledger);
    let status_projection = match pool {
        DispatchPool::FilterGroups => {
            let status: FilterDispatchStatus = serde_json::from_value(status.clone())?;
            ExternalStatusProjection {
                all_complete: status.all_complete,
                manifest_path: status.manifest_path,
                counts: status.counts,
                pending_writeups: Vec::new(),
            }
        }
        DispatchPool::Writeups => {
            let status: WriteupDispatchStatus = serde_json::from_value(status.clone())?;
            ExternalStatusProjection {
                all_complete: status.all_complete,
                manifest_path: status.manifest_path,
                counts: status.counts,
                pending_writeups: status.remaining_pending_writeups,
            }
        }
        DispatchPool::Reviewers | DispatchPool::ClassificationShards => unreachable!(),
    };
    if status_projection.all_complete && occupied == 0 {
        return Ok(NextAction::PhaseComplete {
            pool,
            summary: serde_json::to_value(&status_projection.counts)?,
        });
    }
    let pending_count = match pool {
        DispatchPool::FilterGroups => status_projection
            .counts
            .queued
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or_default(),
        DispatchPool::Writeups => status_projection
            .counts
            .pending
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or_default(),
        DispatchPool::Reviewers | DispatchPool::ClassificationShards => 0,
    };
    if occupied != 0 || pending_count != 0 {
        if pool == DispatchPool::Writeups && occupied == 0 && pending_count != 0 {
            let has_unclaimed = status_projection.pending_writeups.iter().any(|item| {
                let key = writeup_work_item_key(&item.reviewer_id, &item.writeup_id);
                !ledger
                    .attempts
                    .iter()
                    .any(|attempt| attempt.work_item_key == key)
            });
            if !has_unclaimed {
                return Ok(NextAction::NeedAgentJudgment {
                    pool,
                    reason: "pending_writeups_have_no_live_reservation".to_owned(),
                    artifact_path: status_projection.manifest_path,
                    summary: serde_json::to_value(&status_projection.counts)?,
                });
            }
        }
        return Ok(NextAction::WaitForTasks {
            pool,
            max_concurrency: ledger.max_concurrency,
            occupied_slots: occupied,
            active_count: ledger
                .attempts
                .iter()
                .filter(|attempt| attempt.state == DispatchState::Bound)
                .count(),
            uncertain_count,
            pending_count,
        });
    }
    Ok(NextAction::NeedAgentJudgment {
        pool,
        reason: "phase_has_incomplete_unclaimed_work".to_owned(),
        artifact_path: status_projection.manifest_path,
        summary: serde_json::to_value(&status_projection.counts)?,
    })
}

/// Computes one bounded Phase 5 next action from cumulative pool state.
///
/// Staged files are deliberately absent from this planner: only confirmed
/// terminal resolution may ingest them and change classification progress.
pub fn plan_classification(
    ledger: &DispatchLedger,
    status: &Value,
    prepared: Option<&Value>,
) -> Result<NextAction, AppError> {
    let unbound: Vec<_> = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Claimed)
        .collect();
    let uncertain_count = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Uncertain)
        .count();
    let prepared = prepared
        .map(|prepared| serde_json::from_value::<PreparedDispatchProjection>(prepared.clone()))
        .transpose()?;
    let fresh_batch = prepared.as_ref().and_then(|prepared| {
        let batch_id = prepared.claim_batch_id.as_str();
        let receipt_sha256 = prepared.receipt_sha256.as_str();
        let batch = ledger
            .batches
            .iter()
            .find(|batch| batch.claim_batch_id == batch_id)?;
        let task_keys: HashSet<_> = prepared
            .items
            .iter()
            .map(|task| task.attempt_name.as_str())
            .collect();
        let unbound_keys: HashSet<_> = unbound
            .iter()
            .map(|attempt| attempt.attempt_key.as_str())
            .collect();
        (!prepared.items.is_empty()
            && task_keys.len() == prepared.items.len()
            && unbound.len() == prepared.items.len()
            && task_keys == unbound_keys
            && unbound
                .iter()
                .all(|attempt| attempt.claim_batch_id == batch_id)
            && batch.receipt_sha256 == receipt_sha256)
            .then_some(())
    });
    if (fresh_batch.is_none() && !unbound.is_empty()) || uncertain_count != 0 {
        return Ok(NextAction::NeedReconciliation {
            pool: DispatchPool::ClassificationShards,
            reason: if unbound.is_empty() {
                "uncertain_classification_dispatch"
            } else {
                "unbound_classification_batch"
            }
            .to_owned(),
            unbound_batch_id: unbound
                .first()
                .map(|attempt| attempt.claim_batch_id.clone()),
            summary: json!({
                "unboundCount": unbound.len(),
                "uncertainCount": uncertain_count,
                "peakOccupiedSlots": ledger.peak_occupied_slots
            }),
        });
    }
    if let Some(prepared) = prepared {
        let (prepared, tasks) = prepared.into_task_values()?;
        return Ok(NextAction::RunTasks {
            pool: DispatchPool::ClassificationShards,
            claim_batch_id: prepared.claim_batch_id,
            receipt_sha256: prepared.receipt_sha256,
            max_concurrency: prepared.max_concurrency,
            occupied_slots: prepared.occupied_slots,
            available_slots: prepared.available_slots,
            tasks,
        });
    }
    let status: ClassificationDispatchStatus =
        serde_json::from_value(status.clone()).map_err(|_error| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidResponse,
                "Classification status lacks required typed fields",
            )
        })?;
    let occupied = occupied_slots(ledger);
    if status.is_complete && occupied == 0 {
        return Ok(NextAction::PhaseComplete {
            pool: DispatchPool::ClassificationShards,
            summary: serde_json::to_value(&status)?,
        });
    }
    let bound_count = ledger
        .attempts
        .iter()
        .filter(|attempt| attempt.state == DispatchState::Bound)
        .count();
    let pending_count = usize::try_from(status.remaining_count).unwrap_or_default();
    if occupied != 0 {
        return Ok(NextAction::WaitForTasks {
            pool: DispatchPool::ClassificationShards,
            max_concurrency: ledger.max_concurrency,
            occupied_slots: occupied,
            active_count: bound_count,
            uncertain_count,
            pending_count,
        });
    }
    Ok(NextAction::NeedAgentJudgment {
        pool: DispatchPool::ClassificationShards,
        reason: "classification_pass_requires_retirement".to_owned(),
        artifact_path: status.manifest_path.clone(),
        summary: serde_json::to_value(status)?,
    })
}

/// Projects a failure into fixed-size coordinator diagnostics.
fn failure_sample(failure: &ReviewerFailureProjection) -> Value {
    json!({
        "reviewerId": failure.reviewer_id.as_deref().map(bounded_failure_scalar),
        "attemptKey": failure
            .attempt_key
            .as_deref()
            .or(failure.attempt_name.as_deref())
            .map(bounded_failure_scalar),
        "status": failure.status.as_deref().map(bounded_failure_scalar)
            .or_else(|| Some("failed".to_owned()))
    })
}

/// Copies at most a fixed amount of one scalar identifier.
fn bounded_failure_scalar(value: &str) -> String {
    value
        .chars()
        .take(FAILURE_SAMPLE_IDENTIFIER_LIMIT)
        .collect()
}

/// Requires one status field that identifies a durable work item.
fn required_status_string(value: Option<String>, field: &str) -> Result<String, AppError> {
    value
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Durable status field '{field}' is missing"),
            )
        })
}

/// Records an advance decision once for its immutable action digest.
///
/// # Errors
///
/// Returns an error for an incompatible journal or publication failure.
pub fn journal_advance(
    session_state: &Path,
    reason: &str,
    action: &NextAction,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let path = absolute(session_state)?.join("advance-journal.json");
    let transaction = FileTransaction::open(&path, clock)?;
    let mut journal = match transaction.read_bytes()? {
        Some(bytes) => serde_json::from_slice(&bytes)?,
        None => AdvanceJournal {
            schema_version: 1,
            transitions: Vec::new(),
        },
    };
    if journal.schema_version != 1 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Advance journal schema version is incompatible",
        ));
    }
    let action_sha256 = bytes_hash(&serde_json::to_vec(action)?);
    let transition_key = bytes_hash(
        format!(
            "advance-review|{}|{}",
            action.pool().as_str(),
            action_sha256
        )
        .as_bytes(),
    );
    if journal
        .transitions
        .last()
        .is_some_and(|transition| transition.transition_key == transition_key)
    {
        return Ok(());
    }
    journal.transitions.push(AdvanceTransition {
        transition_key,
        recorded_at_utc: clock.now().to_string(),
        reason: reason.to_owned(),
        next_action_sha256: action_sha256,
    });
    transaction.write_bytes(&serde_json::to_vec_pretty(&journal)?)
}
fn reconcile_durable_claims(
    ledger: &mut DispatchLedger,
    durable_claims: &[DurableClaim],
    persist_recovery: bool,
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    // The cumulative Phase 5 ledger is itself the durable queue authority.
    // Its retired pass attempts must not disappear when the active pass changes.
    if ledger.pool_kind == DispatchPool::ClassificationShards {
        if !durable_claims.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Classification shards do not use an external durable claim queue",
            ));
        }
        return Ok(false);
    }
    let durable_by_work: HashMap<_, _> = durable_claims
        .iter()
        .map(|claim| (claim.work_item_key.as_str(), claim))
        .collect();
    for attempt in &mut ledger.attempts {
        if !attempt.state.occupies_slot() {
            continue;
        }
        let Some(current) = durable_by_work.get(attempt.work_item_key.as_str()) else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Dispatch attempt '{}' has no backing durable claim",
                    attempt.attempt_key
                ),
            ));
        };
        if current.attempt_key != attempt.attempt_key {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Durable claim changed while dispatch attempt '{}' remains active",
                    attempt.attempt_key
                ),
            ));
        }
    }
    let existing: HashSet<_> = ledger
        .attempts
        .iter()
        .map(|attempt| attempt.attempt_key.clone())
        .collect();
    let missing: Vec<_> = durable_claims
        .iter()
        .filter(|claim| !existing.contains(&claim.attempt_key))
        .collect();
    let recovered_occupancy = u64::from(occupied_slots(ledger))
        .checked_add(u64::try_from(missing.len()).map_err(|_error| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Recovered claim count is not representable",
            )
        })?)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Recovered reservation capacity overflowed",
            )
        })?;
    if recovered_occupancy > u64::from(ledger.max_concurrency) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!(
                "Durable claim recovery exceeds reservation capacity: maxConcurrency={}, occupiedSlots={}",
                ledger.max_concurrency, recovered_occupancy
            ),
        ));
    }
    for claims in missing.chunks(100) {
        let claim_batch_id = format!("batch-{:04}", ledger.next_batch_seq);
        let receipt_path = receipt_path_for_pool(
            ledger.pool_kind,
            Path::new(&ledger.authority_path),
            &claim_batch_id,
        );
        let normalized_receipt_path = normalized_path(&receipt_path)?;
        for batch in &ledger.batches {
            if batch.claim_batch_id == claim_batch_id
                || normalized_path(Path::new(&batch.receipt_path))? == normalized_receipt_path
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Recovered claim batch identity collides with retained ledger history",
                ));
            }
        }
        ledger.next_batch_seq = ledger.next_batch_seq.saturating_add(1);
        let items: Vec<_> = claims
            .iter()
            .map(|claim| ClaimItem {
                attempt_key: claim.attempt_key.clone(),
                work_item_key: claim.work_item_key.clone(),
                assignment_path: claim.assignment_path.clone(),
            })
            .collect();
        let receipt = Receipt {
            schema_version: RECEIPT_SCHEMA_VERSION,
            pool_kind: ledger.pool_kind,
            authority_sha256: ledger.authority_sha256.clone(),
            pass_id: ledger.pass_id.clone(),
            claim_batch_id: claim_batch_id.clone(),
            items: items
                .iter()
                .map(|item| ReceiptItem {
                    attempt_key: item.attempt_key.clone(),
                    work_item_key: item.work_item_key.clone(),
                    assignment_path: item.assignment_path.clone(),
                })
                .collect(),
        };
        let receipt_bytes = serde_json::to_vec(&receipt)?;
        let receipt_sha256 = bytes_hash(&receipt_bytes);
        if persist_recovery {
            fs::create_dir_all(receipt_path.parent().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Recovery receipt requires a parent",
                )
            })?)?;
            let transaction = FileTransaction::open(&receipt_path, clock)?;
            if transaction.read_bytes()?.as_deref() != Some(receipt_bytes.as_slice()) {
                // The unreferenced receipt did not authorize a dispatch and must
                // match the digest persisted with its recovered batch.
                transaction.write_bytes(&receipt_bytes)?;
            }
        }
        let attempt_keys = items.iter().map(|item| item.attempt_key.clone()).collect();
        ledger.batches.push(DispatchBatch {
            claim_batch_id: claim_batch_id.clone(),
            pass_id: ledger.pass_id.clone(),
            authority_sha256: ledger.authority_sha256.clone(),
            claimed_at_utc: claims.first().map_or_else(
                || clock.now().to_string(),
                |claim| claim.claimed_at_utc.clone(),
            ),
            attempt_keys,
            receipt_path: path_text(&receipt_path)?,
            receipt_sha256,
        });
        for (item, claim) in items.iter().zip(claims) {
            ledger.attempts.push(DispatchAttempt {
                attempt_key: item.attempt_key.clone(),
                work_item_key: item.work_item_key.clone(),
                claim_batch_id: claim_batch_id.clone(),
                pass_id: ledger.pass_id.clone(),
                assignment_path: item.assignment_path.clone(),
                state: DispatchState::Claimed,
                agent_id: None,
                binding_verification: None,
                claimed_at_utc: claim.claimed_at_utc.clone(),
                bound_at_utc: None,
                terminal_at_utc: None,
                terminal_reason: Some("Recovered authoritative queue claim".to_owned()),
                termination: None,
                ingestion_diagnostic: None,
            });
        }
    }
    ledger.peak_occupied_slots = ledger.peak_occupied_slots.max(occupied_slots(ledger));
    Ok(!missing.is_empty())
}

fn validate_ledger(ledger: &DispatchLedger) -> Result<(), AppError> {
    if ledger.schema_version != SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger schema version is incompatible",
        ));
    }
    if ledger.next_batch_seq == 0 || ledger.max_concurrency == 0 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger contains invalid sequence or concurrency values",
        ));
    }
    let mut attempt_keys = HashSet::new();
    let mut agents = HashSet::new();
    let mut active_work = HashSet::new();
    if occupied_slots(ledger) > ledger.max_concurrency {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger exceeds reservation capacity",
        ));
    }
    for attempt in &ledger.attempts {
        if attempt.pass_id.as_deref().is_some_and(str::is_empty) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch attempt contains an empty pass identity",
            ));
        }
        if attempt.attempt_key.trim().is_empty()
            || attempt.work_item_key.trim().is_empty()
            || !attempt_keys.insert(attempt.attempt_key.as_str())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch ledger contains invalid or duplicate attempt identities",
            ));
        }
        if attempt.state.occupies_slot() && !active_work.insert(attempt.work_item_key.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch ledger contains multiple active attempts for one work item",
            ));
        }
        if let Some(agent) = &attempt.agent_id
            && !agents.insert(agent.as_str())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch ledger binds one runtime agent to multiple attempts",
            ));
        }
        let terminal_fields = attempt.terminal_at_utc.is_some();
        if terminal_fields != attempt.state.is_terminal() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch attempt terminal timestamp conflicts with state",
            ));
        }
        if (attempt.state == DispatchState::Bound && attempt.agent_id.is_none())
            || (attempt.state == DispatchState::Claimed && attempt.agent_id.is_some())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch attempt runtime binding conflicts with state",
            ));
        }
        if let Some(termination) = &attempt.termination {
            if !matches!(
                termination.outcome,
                DispatchState::Completed | DispatchState::Failed
            ) || (attempt.state.is_terminal()
                && attempt.state != termination.outcome
                && !(attempt.state == DispatchState::RecoveredCompleted
                    && termination.outcome == DispatchState::Completed))
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Dispatch attempt termination intent conflicts with its outcome",
                ));
            }
            if termination.recorded.iter().any(|id| id.trim().is_empty()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Dispatch termination progress contains an empty finding identity",
                ));
            }
        }
        if attempt
            .ingestion_diagnostic
            .as_deref()
            .is_some_and(str::is_empty)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch ingestion diagnostic is empty",
            ));
        }
        if !ledger
            .batches
            .iter()
            .any(|batch| batch.claim_batch_id == attempt.claim_batch_id)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch attempt references an unknown claim batch",
            ));
        }
    }
    for batch in &ledger.batches {
        if !batch.claim_batch_id.starts_with("batch-")
            || !valid_sha256(&batch.receipt_sha256)
            || !valid_sha256(&batch.authority_sha256)
            || batch.attempt_keys.is_empty()
            || (batch.pass_id.is_some() && batch.pass_id.as_deref().is_some_and(str::is_empty))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch ledger contains an invalid batch",
            ));
        }
    }
    for attempt in &ledger.attempts {
        let batch = ledger
            .batches
            .iter()
            .find(|batch| batch.claim_batch_id == attempt.claim_batch_id)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Dispatch attempt references an unknown claim batch",
                )
            })?;
        if batch.pass_id != attempt.pass_id {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch attempt pass differs from its immutable batch",
            ));
        }
    }
    Ok(())
}

fn validate_pool_only(ledger: &DispatchLedger, pool: DispatchPool) -> Result<(), AppError> {
    if ledger.pool_kind != pool {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger belongs to a different pool",
        ));
    }
    Ok(())
}

fn activate_classification_ledger(
    ledger: &mut DispatchLedger,
    authority_path: &Path,
    authority_sha256: &str,
    pass_id: Option<&str>,
) -> Result<(), AppError> {
    let pass_id = pass_id.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Classification ledger authority requires a pass ID",
        )
    })?;
    validate_pool_only(ledger, DispatchPool::ClassificationShards)?;
    ledger.authority_path = path_text(authority_path)?;
    authority_sha256.clone_into(&mut ledger.authority_sha256);
    ledger.pass_id = Some(pass_id.to_owned());
    Ok(())
}

fn classification_pass_id(path: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let active_path = path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification manifest lacks a pass parent",
            )
        })?
        .join("active-pass.json");
    let bytes = read_bytes(&active_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification active-pass record is missing",
        )
    })?;
    let active: classification_shards::ClassificationActivePass = serde_json::from_slice(&bytes)?;
    if active.schema_version != 2 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification active pass schema is incompatible",
        ));
    }
    if active.manifest_path.trim().is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification active pass lacks a manifest path",
        ));
    }
    if normalized_path(Path::new(&active.manifest_path))? != normalized_path(path)? {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleState,
            "Classification manifest is not the active pass",
        ));
    }
    (!active.pass_id.is_empty())
        .then_some(active.pass_id)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification active pass lacks an identity",
            )
        })
}

fn validate_classification_current_pass(
    authority_path: &Path,
    authority_sha256: &str,
    ledger: &DispatchLedger,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    validate_pool_only(ledger, DispatchPool::ClassificationShards)?;
    _ = classification_pass_id(authority_path, clock)?;
    validate_active_manifest_digest(authority_path, authority_sha256, clock)
}

fn validate_active_manifest_digest(
    authority_path: &Path,
    authority_sha256: &str,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let active_path = authority_path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification manifest lacks a pass parent",
            )
        })?
        .join("active-pass.json");
    let active: classification_shards::ClassificationActivePass =
        serde_json::from_slice(&read_bytes(&active_path, clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification active-pass record is missing",
            )
        })?)?;
    if active.schema_version != 2 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Classification active pass schema is incompatible",
        ));
    }
    if active.manifest_sha256 != authority_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleState,
            "Classification active-pass manifest digest does not match",
        ));
    }
    Ok(())
}

fn normalized_path(path: &Path) -> Result<PathBuf, AppError> {
    audit::resolve_write_path(path)
}

fn validate_authority(
    ledger: &DispatchLedger,
    pool: DispatchPool,
    authority_path: &Path,
    authority_sha256: &str,
) -> Result<(), AppError> {
    if ledger.pool_kind != pool
        || ledger.authority_path != path_text(authority_path)?
        || ledger.authority_sha256 != authority_sha256
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger authority no longer matches",
        ));
    }
    Ok(())
}

/// Decodes the closed ledger contract for one immutable classification commit.
///
/// This boundary rejects malformed or incompatible state before a caller can
/// authorize publication or mutate any related journal.
pub(crate) fn decode_classification_decision_ledger(
    bytes: &[u8],
    authority_path: &Path,
    pass_id: &str,
    shard_id: &str,
    claimed_authority_sha256: Option<&str>,
    attempt_key: Option<&str>,
    clock: &dyn Clock,
) -> Result<DispatchLedger, AppError> {
    let authority_path = absolute(authority_path)?;
    let ledger: DispatchLedger = serde_json::from_slice(bytes).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Classification dispatch ledger is malformed: {error}"),
        )
    })?;
    check_schema(&ledger)?;
    let authority_sha256 = authority_digest(&authority_path, clock)?;
    validate_pool_only(&ledger, DispatchPool::ClassificationShards)?;
    if let (Some(claimed_authority_sha256), Some(attempt_key)) =
        (claimed_authority_sha256, attempt_key)
    {
        if authority_sha256 != claimed_authority_sha256 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::StaleState,
                "Classification manifest differs from its immutable claim authority",
            ));
        }
        let attempt = ledger
            .attempts
            .iter()
            .find(|attempt| attempt.attempt_key == attempt_key)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Classification ledger lacks the claimed attempt",
                )
            })?;
        if attempt.work_item_key != format!("{pass_id}:{shard_id}")
            || attempt.pass_id.as_deref() != Some(pass_id)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification attempt does not authorize the requested pass and shard",
            ));
        }
        let batch = ledger
            .batches
            .iter()
            .find(|batch| batch.claim_batch_id == attempt.claim_batch_id)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Classification attempt references an unknown batch",
                )
            })?;
        if batch.pass_id.as_deref() != Some(pass_id)
            || batch.authority_sha256 != claimed_authority_sha256
            || !batch.attempt_keys.iter().any(|key| key == attempt_key)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification batch does not authorize the immutable manifest and attempt",
            ));
        }
        return Ok(ledger);
    }
    if claimed_authority_sha256.is_some() || attempt_key.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Classification immutable claim authority is incomplete",
        ));
    }
    validate_authority(
        &ledger,
        DispatchPool::ClassificationShards,
        &authority_path,
        &authority_sha256,
    )?;
    validate_classification_current_pass(&authority_path, &authority_sha256, &ledger, clock)?;
    if ledger.pass_id.as_deref() != Some(pass_id) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Dispatch ledger does not authorize the classification pass",
        ));
    }
    Ok(ledger)
}

fn decode(bytes: &[u8]) -> Result<DispatchLedger, AppError> {
    let ledger: DispatchLedger = serde_json::from_slice(bytes)?;
    check_schema(&ledger)?;
    Ok(ledger)
}

/// Rejects ledger bytes written by an incompatible utility version.
fn check_schema(ledger: &DispatchLedger) -> Result<(), AppError> {
    if ledger.schema_version != SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported dispatch ledger schema version",
        ));
    }
    Ok(())
}

pub(crate) fn publish(
    transaction: &FileTransaction<'_>,
    ledger: &DispatchLedger,
) -> Result<(), AppError> {
    transaction.write_bytes(&serde_json::to_vec_pretty(ledger)?)
}

fn occupied_slots(ledger: &DispatchLedger) -> u32 {
    u32::try_from(
        ledger
            .attempts
            .iter()
            .filter(|attempt| attempt.state.occupies_slot())
            .count(),
    )
    .unwrap_or(u32::MAX)
}

fn load_runtime_agents(
    path: &Path,
    clock: &dyn Clock,
) -> Result<HashMap<String, Option<String>>, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Runtime agent snapshot is missing",
        )
    })?;
    let snapshot: RuntimeSnapshot = serde_json::from_slice(&bytes)?;
    let agents = match snapshot {
        RuntimeSnapshot::Agents { agents } | RuntimeSnapshot::List(agents) => agents,
    };
    let mut result = HashMap::new();
    for agent in agents {
        if agent.agent_id.trim().is_empty() || result.insert(agent.agent_id, agent.name).is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Runtime agent snapshot contains an invalid or duplicate agent",
            ));
        }
    }
    Ok(result)
}

fn cursor_start(after: Option<&str>, attempts: &[DispatchAttempt]) -> Result<usize, AppError> {
    let Some(after) = after else {
        return Ok(0);
    };
    let bytes = URL_SAFE_NO_PAD.decode(after.as_bytes()).map_err(|_error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Reconciliation cursor is invalid",
        )
    })?;
    let key = String::from_utf8(bytes).map_err(|_error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Reconciliation cursor is invalid",
        )
    })?;
    attempts
        .iter()
        .position(|attempt| attempt.attempt_key == key)
        .map(|index| index.saturating_add(1))
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Reconciliation cursor no longer exists",
            )
        })
}

fn empty_ledger(
    pool: DispatchPool,
    authority_path: &Path,
    authority_sha256: &str,
    pass_id: Option<&str>,
    max_concurrency: Option<u32>,
) -> Result<DispatchLedger, AppError> {
    Ok(DispatchLedger {
        schema_version: SCHEMA_VERSION,
        pool_kind: pool,
        authority_path: path_text(authority_path)?,
        authority_sha256: authority_sha256.to_owned(),
        pass_id: pass_id.map(str::to_owned),
        max_concurrency: max_concurrency.unwrap_or_else(|| pool.default_max_concurrency()),
        next_batch_seq: 1,
        peak_occupied_slots: 0,
        batches: Vec::new(),
        attempts: Vec::new(),
    })
}

fn encode_cursor(attempt_key: &str) -> String {
    URL_SAFE_NO_PAD.encode(attempt_key.as_bytes())
}

fn authority_digest(path: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Dispatch authority is missing",
        )
    })?;
    Ok(bytes_hash(&bytes))
}

fn absolute(path: &Path) -> Result<PathBuf, AppError> {
    Ok(fs::canonicalize(path)?)
}

fn path_text(path: &Path) -> Result<String, AppError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Path must be UTF-8"))
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn outcome_name(state: DispatchState) -> &'static str {
    match state {
        DispatchState::Completed => "completed",
        DispatchState::Failed => "failed",
        DispatchState::Uncertain => "uncertain",
        DispatchState::Abandoned => "abandoned",
        DispatchState::Claimed | DispatchState::Bound => "resolved",
        DispatchState::RecoveredCompleted => "recovered_completed",
    }
}
