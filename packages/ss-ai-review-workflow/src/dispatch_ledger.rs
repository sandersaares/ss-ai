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
use ss_ai_runtime::{Clock, FileTransaction, fail, read_bytes};

use crate::review_work;

const SCHEMA_VERSION: u32 = 1;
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
            Self::FilterGroups => "filterGroups",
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

/// Returns the reviewer ledger path beside the review-work authority.
#[must_use]
pub fn ledger_path_for_authority(authority_path: &Path) -> PathBuf {
    authority_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("dispatch-ledger.json")
}

/// Initializes an empty pool ledger without replacing an existing authority.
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
    let authority_path = absolute(authority_path)?;
    let authority_sha256 = authority_digest(&authority_path, clock)?;
    let ledger_path = ledger_path_for_authority(&authority_path);
    let transaction = FileTransaction::open(&ledger_path, clock)?;
    if let Some(bytes) = transaction.read_bytes()? {
        let ledger = decode(&bytes)?;
        validate_authority(&ledger, pool, &authority_path, &authority_sha256)?;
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

/// Reopens the authority-bound ledger and recovers durable queue claims.
///
/// Recovery is idempotent. A missing ledger is accepted only when no durable
/// claims exist, preserving the strict initialization boundary.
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
    let ledger_path = ledger_path_for_authority(&authority_path);
    let transaction = FileTransaction::open_existing_parent(&ledger_path, clock)?;
    let Some(bytes) = transaction.read_bytes()? else {
        if !durable_claims.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch ledger is missing while durable claims are non-empty",
            ));
        }
        let ledger = empty_ledger(pool, &authority_path, &authority_sha256, None, None)?;
        if !persist_recovery {
            drop(transaction);
            return Ok(ledger);
        }
        drop(transaction);
        return initialize(pool, &authority_path, None, None, clock);
    };
    let mut ledger = decode(&bytes)?;
    validate_authority(&ledger, pool, &authority_path, &authority_sha256)?;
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
pub fn commit_claim_batch(
    pool: DispatchPool,
    authority_path: &Path,
    items: &[ClaimItem],
    durable_claims: &[DurableClaim],
    explicit_count: Option<usize>,
    clock: &dyn Clock,
) -> Result<ClaimedBatch, AppError> {
    let mut ledger = open_reconciled(pool, authority_path, durable_claims, clock)?;
    enforce_claim_preconditions(&ledger, items, explicit_count)?;
    if items.is_empty() {
        let occupied = occupied_slots(&ledger);
        return Ok(ClaimedBatch {
            claim_batch_id: String::new(),
            receipt_path: PathBuf::new(),
            receipt_sha256: String::new(),
            occupied_slots: occupied,
            available_slots: ledger.max_concurrency.saturating_sub(occupied),
            max_concurrency: ledger.max_concurrency,
        });
    }

    let ledger_path = ledger_path_for_authority(authority_path);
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

    let claim_batch_id = format!("batch-{:04}", ledger.next_batch_seq);
    ledger.next_batch_seq = ledger.next_batch_seq.saturating_add(1);
    let now = clock.now().to_string();
    let receipt_path = authority_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("dispatch-receipts")
        .join(format!("{claim_batch_id}.json"));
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
    let receipt_sha256 = bytes_hash(&receipt_bytes);
    if let Some(parent) = receipt_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let receipt_transaction = FileTransaction::open(&receipt_path, clock)?;
    if receipt_transaction.read_bytes()?.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Claim receipt identity already exists",
        ));
    }
    receipt_transaction.write_bytes(&receipt_bytes)?;
    let attempt_keys: Vec<_> = items.iter().map(|item| item.attempt_key.clone()).collect();
    ledger.batches.push(DispatchBatch {
        claim_batch_id: claim_batch_id.clone(),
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
        });
    }
    let occupied = occupied_slots(&ledger);
    ledger.peak_occupied_slots = ledger.peak_occupied_slots.max(occupied);
    validate_ledger(&ledger)?;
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
    let ledger_path = ledger_path_for_authority(&authority_path);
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
    validate_ledger(&ledger)?;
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
    let authority_path = absolute(authority_path)?;
    let authority_sha256 = authority_digest(&authority_path, clock)?;
    let ledger_path = ledger_path_for_authority(&authority_path);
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
            return Ok(
                json!({"attemptKey": attempt_key, "state": attempt.state, "idempotent": true}),
            );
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
    validate_ledger(&ledger)?;
    publish(&transaction, &ledger)?;
    Ok(json!({
        "attemptKey": attempt_key,
        "state": persisted_outcome,
        "occupiedSlots": occupied_slots(&ledger),
        "availableSlots": ledger.max_concurrency.saturating_sub(occupied_slots(&ledger))
    }))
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
        validate_ledger(&projected)?;
        let authority_path = absolute(authority_path)?;
        let authority_sha256 = authority_digest(&authority_path, clock)?;
        let transaction = FileTransaction::open_existing_parent(
            &ledger_path_for_authority(&authority_path),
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
    let ledger_path = ledger_path_for_authority(&authority_path);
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
    Ok(json!({
        "isClean": unbound_count == 0 && uncertain_count == 0 && unverified_count == 0,
        "unboundCount": unbound_count,
        "uncertainCount": uncertain_count,
        "unverifiedBindingCount": unverified_count,
        "peakOccupiedSlots": ledger.peak_occupied_slots,
        "occupiedSlots": occupied_slots(&ledger),
        "availableSlots": ledger.max_concurrency.saturating_sub(occupied_slots(&ledger)),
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
    let claims = queue
        .get("claimed")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Review queue lacks claims",
            )
        })?;
    claims
        .iter()
        .map(|claim| {
            Ok(DurableClaim {
                attempt_key: string_field(claim, "attemptName")?,
                work_item_key: string_field(claim, "reviewerId")?,
                assignment_path: string_field(claim, "assignmentPath")?,
                claimed_at_utc: string_field(claim, "claimedAtUtc")?,
            })
        })
        .collect()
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
    let queue_path = PathBuf::from(
        manifest
            .as_value()
            .get("focusAreaQueuePath")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Review manifest lacks the focus-area queue path",
                )
            })?,
    );
    let bytes = read_bytes(&queue_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Review coordinator queue is missing",
        )
    })?;
    reviewer_claims_from_queue(&serde_json::from_slice(&bytes)?)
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
    let completed = status
        .get("completedReviewerIds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let failed = status
        .get("failedReviewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            Ok((
                string_field(item, "reviewerId")?,
                string_field(item, "attemptName")?,
            ))
        })
        .collect::<Result<_, AppError>>()?;
    Ok((completed, failed))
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
    let status_complete = detection_status
        .get("allComplete")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidResponse,
                "Review detection status lacks allComplete",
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
    if status_complete && occupied == 0 {
        return Ok(NextAction::PhaseComplete {
            pool: DispatchPool::Reviewers,
            summary: detection_status
                .get("counts")
                .cloned()
                .unwrap_or_else(|| json!({})),
        });
    }
    if let Some(prepared) = prepared {
        let tasks = prepared
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidResponse,
                    "Prepared reviewer response lacks items",
                )
            })?;
        return Ok(NextAction::RunTasks {
            pool: DispatchPool::Reviewers,
            claim_batch_id: string_field(prepared, "claimBatchId")?,
            receipt_sha256: string_field(prepared, "receiptSha256")?,
            max_concurrency: integer_field(prepared, "maxConcurrency")?,
            occupied_slots: integer_field(prepared, "occupiedSlots")?,
            available_slots: integer_field(prepared, "availableSlots")?,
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
    let failures = detection_status
        .get("failedReviewers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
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
                .and_then(|failure| failure.get("artifactPath"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            summary: json!({
                "failedReviewerCount": failures.len(),
                "failedReviewersSample": sample,
                "sampleTruncated": failures.len() > FAILURE_SAMPLE_LIMIT
            }),
        });
    }
    let pending_count = detection_status
        .get("queuedReviewerIds")
        .and_then(Value::as_array)
        .map_or_else(
            || {
                detection_status
                    .get("counts")
                    .and_then(|counts| counts.get("queued"))
                    .and_then(Value::as_u64)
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
        let incomplete: Vec<_> = detection_status
            .get("incompleteReviewers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|incomplete| {
                let reviewer_id = incomplete.get("reviewerId").and_then(Value::as_str);
                reviewer_id.is_some_and(|reviewer_id| {
                    ledger
                        .attempts
                        .iter()
                        .any(|attempt| attempt.work_item_key == reviewer_id)
                })
            })
            .take(FAILURE_SAMPLE_LIMIT)
            .cloned()
            .collect();
        if !incomplete.is_empty() {
            return Ok(NextAction::NeedAgentJudgment {
                pool: DispatchPool::Reviewers,
                reason: "incomplete_claimed_reviewer_has_no_live_reservation".to_owned(),
                artifact_path: incomplete
                    .first()
                    .and_then(|item| item.get("journalPath"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                summary: json!({
                    "incompleteReviewerCount": detection_status
                        .get("counts")
                        .and_then(|counts| counts.get("incomplete"))
                        .and_then(Value::as_u64)
                        .unwrap_or(incomplete.len() as u64),
                    "incompleteReviewersSample": incomplete,
                    "sampleTruncated": detection_status
                        .get("counts")
                        .and_then(|counts| counts.get("incomplete"))
                        .and_then(Value::as_u64)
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

/// Projects a failure into fixed-size coordinator diagnostics.
fn failure_sample(failure: &Value) -> Value {
    json!({
        "reviewerId": bounded_failure_scalar(failure.get("reviewerId")),
        "attemptKey": bounded_failure_scalar(
            failure
                .get("attemptKey")
                .or_else(|| failure.get("attemptName"))
        ),
        "status": bounded_failure_scalar(failure.get("status"))
            .or_else(|| Some("failed".to_owned()))
    })
}

/// Copies at most a fixed amount of one scalar identifier.
fn bounded_failure_scalar(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(|value| {
        value
            .chars()
            .take(FAILURE_SAMPLE_IDENTIFIER_LIMIT)
            .collect()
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
            DispatchPool::Reviewers.as_str(),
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
    let mut changed = false;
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
            attempt.state = DispatchState::Failed;
            attempt.terminal_at_utc = Some(clock.now().to_string());
            attempt.terminal_reason =
                Some("Authoritative queue published a replacement attempt".to_owned());
            changed = true;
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
    for claims in missing.chunks(100) {
        let claim_batch_id = format!("batch-{:04}", ledger.next_batch_seq);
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
        let receipt_path = Path::new(&ledger.authority_path)
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("dispatch-receipts")
            .join(format!("{claim_batch_id}.json"));
        if persist_recovery {
            fs::create_dir_all(receipt_path.parent().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Recovery receipt requires a parent",
                )
            })?)?;
            let transaction = FileTransaction::open(&receipt_path, clock)?;
            if transaction.read_bytes()?.is_none() {
                transaction.write_bytes(&receipt_bytes)?;
            }
        }
        let attempt_keys = items.iter().map(|item| item.attempt_key.clone()).collect();
        ledger.batches.push(DispatchBatch {
            claim_batch_id: claim_batch_id.clone(),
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
            });
        }
    }
    ledger.peak_occupied_slots = ledger.peak_occupied_slots.max(occupied_slots(ledger));
    Ok(changed || !missing.is_empty())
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
    for attempt in &ledger.attempts {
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
            || batch.attempt_keys.is_empty()
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Dispatch ledger contains an invalid batch",
            ));
        }
    }
    Ok(())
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
    validate_ledger(ledger)
}

fn decode(bytes: &[u8]) -> Result<DispatchLedger, AppError> {
    let ledger: DispatchLedger = serde_json::from_slice(bytes)?;
    validate_ledger(&ledger)?;
    Ok(ledger)
}

fn publish(transaction: &FileTransaction<'_>, ledger: &DispatchLedger) -> Result<(), AppError> {
    validate_ledger(ledger)?;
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

fn string_field(value: &Value, name: &str) -> Result<String, AppError> {
    value
        .get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Durable claim field '{name}' is missing"),
            )
        })
}

fn integer_field(value: &Value, name: &str) -> Result<u32, AppError> {
    value
        .get(name)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidResponse,
                format!("Prepared reviewer response field '{name}' is invalid"),
            )
        })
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
    Ok(std::path::absolute(path)?)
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
