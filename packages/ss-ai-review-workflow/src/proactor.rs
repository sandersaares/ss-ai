//! Native materialization for proactor schedules and delegated review handoffs.
#![expect(
    clippy::exhaustive_structs,
    reason = "All public structs describe fixed native command or file schemas"
)]
#![expect(
    clippy::exhaustive_enums,
    reason = "Selection and loop enums have fixed persisted vocabularies"
)]
#![expect(
    clippy::module_name_repetitions,
    reason = "Proactor-prefixed names distinguish persisted workflow contracts"
)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf, absolute};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{Clock, FileTransaction, caused_by, fail, read_bytes};
use url::Url;

/// Identifies the current deterministic repository-schedule contract.
pub const REPOSITORY_SCHEDULE_SCHEMA_VERSION: u32 = 1;
/// Identifies the current deterministic proactor-handoff contract.
pub const PROACTOR_HANDOFF_SCHEMA_VERSION: u32 = 1;
/// Identifies the current deterministic proactor-prompt contract.
pub const PROACTOR_USER_PROMPT_SCHEMA_VERSION: u32 = 1;
/// Identifies the current deterministic proactor-response contract.
pub const PROACTOR_USER_RESPONSE_SCHEMA_VERSION: u32 = 1;
/// Identifies the current durable proactor-decision state contract.
pub const PROACTOR_DECISION_STATE_SCHEMA_VERSION: u32 = 2;
/// Matches the selection journal contract owned by `ss-ai-review`.
const SELECTION_JOURNAL_SCHEMA_VERSION: u32 = 4;
/// Bounds decision identifiers while leaving enough room for caller-owned context.
const MAX_DECISION_ID_BYTES: usize = 128;

/// Orders repositories for one proactor or autoreapproval invocation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RepositorySchedulePlan {
    /// Version of the deterministic schedule record.
    pub schema_version: u32,
    /// Requests provider workflows without remote writes.
    pub dry_run: bool,
    /// Canonical policy path shared by each repository run.
    #[serde(deserialize_with = "required_optional")]
    pub policy_path: Option<String>,
    /// Entries in the caller's priority order.
    pub repositories: Vec<ScheduledRepository>,
}

/// Resolves one repository's invocation-local Azure tenant.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduledRepository {
    /// Supported HTTPS repository browser URL.
    pub repository_url: String,
    /// Azure tenant, or `None` when the provider does not require one.
    #[serde(deserialize_with = "required_optional")]
    pub tenant: Option<String>,
}

/// Supplies trusted CLI inputs for repository-schedule materialization.
#[derive(Clone, Debug)]
pub struct PrepareRepositoryScheduleOptions<'a> {
    /// Destination for the atomic schedule record.
    pub output_path: &'a Path,
    /// Supported repository URLs in the caller's priority order.
    pub repositories: &'a [String],
    /// Default tenant applied only to Azure DevOps entries.
    pub tenant: Option<&'a str>,
    /// Per-repository tenant overrides paired with listed URLs.
    pub repository_tenants: &'a [(String, String)],
    /// Whether generated repository runs must avoid remote writes.
    pub dry_run: bool,
    /// Optional policy file included by canonical absolute path.
    pub policy_path: Option<&'a Path>,
}

/// Reports the immutable repository-schedule publication.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryScheduleResult {
    /// Version of this command receipt.
    pub schema_version: u32,
    /// Canonical schedule destination.
    pub output_path: String,
    /// SHA-256 digest of the exact persisted schedule bytes.
    pub sha256: String,
    /// Provider write policy copied from the schedule.
    pub dry_run: bool,
    /// Canonical optional policy path copied from the schedule.
    pub policy_path: Option<String>,
    /// Number of ordered repository entries.
    pub repository_count: usize,
    /// Complete ordered schedule entries.
    pub repositories: Vec<ScheduledRepository>,
}

/// Selects the direction used to traverse the ordered repository list.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SelectionMode {
    /// Starts at the first scheduled repository.
    Fifo,
    /// Starts at the last scheduled repository.
    Lifo,
}

/// Controls whether a completed review authorizes another cycle.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LoopMode {
    /// Continues with eligible repositories after completion.
    Repeat,
    /// Stops after the active review completes.
    OneShot,
}

/// Transfers the confirmed selection identity to a delegated review.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProactorReviewHandoff {
    /// Version of the deterministic handoff record.
    pub schema_version: u32,
    /// Identifier of the primary invocation's active cycle.
    pub cycle_id: String,
    /// Canonical journal that holds the confirmed reservation.
    pub journal_path: String,
    /// Canonical temporary checkout prepared for the selected target.
    pub checkout_path: String,
    /// Canonical delegated review-state directory.
    pub review_state_path: String,
    /// Repository URL derived from the confirmed journal.
    pub repository_url: String,
    /// Pull-request URL derived from the confirmed journal.
    pub target_web_url: String,
    /// Tenant derived from the confirmed journal.
    #[serde(deserialize_with = "required_optional")]
    pub tenant: Option<String>,
    /// Primary user-facing session derived from the confirmed journal.
    pub session_id: String,
    /// Canonical caller-approved claim-message file.
    pub claim_message_path: String,
    /// Ordered repository traversal direction.
    pub selection_mode: SelectionMode,
    /// Cycle continuation policy.
    pub loop_mode: LoopMode,
    /// Canonical path to the instruction that authorizes repetition.
    #[serde(deserialize_with = "required_optional")]
    pub loop_instruction_path: Option<String>,
}

/// Supplies the journal-independent inputs for handoff materialization.
#[derive(Clone, Debug)]
pub struct PrepareProactorHandoffOptions<'a> {
    /// Confirmed selection journal.
    pub journal_path: &'a Path,
    /// Existing checkout directory for the selected target.
    pub checkout_path: &'a Path,
    /// Existing directory owned by the delegated review.
    pub review_state_path: &'a Path,
    /// Nonempty active-cycle identifier.
    pub cycle_id: &'a str,
    /// Nonempty caller-approved claim announcement.
    pub claim_message_path: &'a Path,
    /// Repository traversal direction for this cycle.
    pub selection_mode: SelectionMode,
    /// Cycle continuation policy.
    pub loop_mode: LoopMode,
    /// Optional instruction file authorizing repeated cycles.
    pub loop_instruction_path: Option<&'a Path>,
    /// Destination for the atomic handoff.
    pub output_path: &'a Path,
}

/// Reports the immutable proactor-handoff publication.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProactorHandoffResult {
    /// Version of this command receipt.
    pub schema_version: u32,
    /// Canonical handoff destination.
    pub handoff_path: String,
    /// SHA-256 digest of the exact persisted handoff bytes.
    pub handoff_sha256: String,
    /// Active cycle identifier.
    pub cycle_id: String,
    /// Primary session derived from the journal.
    pub session_id: String,
    /// Repository derived from the journal.
    pub repository_url: String,
    /// Selected pull request derived from the journal.
    pub target_web_url: String,
    /// Tenant derived from the journal.
    pub tenant: Option<String>,
    /// Delegated review-state directory.
    pub review_state_path: String,
    /// Repository traversal direction.
    pub selection_mode: SelectionMode,
    /// Cycle continuation policy.
    pub loop_mode: LoopMode,
}

/// Presents one immutable user decision to the primary proactor session.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProactorUserPrompt {
    /// Version of the deterministic prompt record.
    pub schema_version: u32,
    /// Review cycle that owns this decision.
    pub cycle_id: String,
    /// Safe identifier unique within the cycle.
    pub decision_id: String,
    /// Canonical handoff authorizing this prompt.
    pub handoff_path: String,
    /// SHA-256 digest of the exact handoff bytes.
    pub handoff_sha256: String,
    /// Review stage requesting the decision.
    pub stage: String,
    /// Canonical immutable Markdown presentation.
    pub presentation_path: String,
    /// SHA-256 digest of the exact presentation bytes.
    pub presentation_sha256: String,
    /// Exact question displayed to the user.
    pub question: String,
    /// Ordered permitted answers.
    pub choices: Vec<String>,
    /// Allows an answer outside `choices`.
    pub allow_freeform: bool,
}

/// Supplies one presentation and question for prompt materialization.
#[derive(Clone, Debug)]
pub struct PrepareProactorPromptOptions<'a> {
    /// Handoff authorizing the delegated review.
    pub handoff_path: &'a Path,
    /// Safe identifier allocated by the delegated review.
    pub decision_id: &'a str,
    /// Nonempty review stage requesting user input.
    pub stage: &'a str,
    /// Existing Markdown presentation at the decision's canonical path.
    pub presentation_path: &'a Path,
    /// Nonempty question displayed to the user.
    pub question: &'a str,
    /// Ordered unique permitted answers.
    pub choices: &'a [String],
    /// Allows an answer outside `choices`.
    pub allow_freeform: bool,
    /// Optional destination, which must match the canonical decision path.
    pub output_path: Option<&'a Path>,
}

/// Reports the immutable proactor-prompt publication.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProactorPromptResult {
    /// Version of this command receipt.
    pub schema_version: u32,
    /// Canonical prompt destination.
    pub prompt_path: String,
    /// SHA-256 digest of the exact persisted prompt bytes.
    pub prompt_sha256: String,
    /// Decision identifier.
    pub decision_id: String,
    /// Review-cycle identifier.
    pub cycle_id: String,
    /// Canonical handoff authorizing the decision.
    pub handoff_path: String,
    /// SHA-256 digest of the handoff bytes.
    pub handoff_sha256: String,
    /// Canonical immutable presentation.
    pub presentation_path: String,
    /// SHA-256 digest of the presentation bytes.
    pub presentation_sha256: String,
    /// Canonical durable decision-state path.
    pub state_path: String,
}

/// Binds one external human answer to an immutable pending prompt.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProactorUserResponse {
    /// Version of the deterministic response record.
    pub schema_version: u32,
    /// Review cycle named by the prompt.
    pub cycle_id: String,
    /// Decision identifier named by the prompt.
    pub decision_id: String,
    /// Canonical immutable prompt path.
    pub prompt_path: String,
    /// SHA-256 digest of the exact prompt bytes.
    pub prompt_sha256: String,
    /// SHA-256 digest of the displayed presentation bytes.
    pub presentation_sha256: String,
    /// Answer accepted at the external human-input boundary.
    pub answer: String,
}

/// Supplies one external human answer for response materialization.
#[derive(Clone, Debug)]
pub struct RecordProactorResponseOptions<'a> {
    /// Immutable prompt whose decision is being answered.
    pub prompt_path: &'a Path,
    /// External answer supplied by the primary user.
    pub answer: &'a str,
    /// Optional destination, which must match the canonical decision path.
    pub output_path: Option<&'a Path>,
}

/// Reports the immutable proactor-response publication and state transition.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProactorResponseResult {
    /// Version of this command receipt.
    pub schema_version: u32,
    /// Canonical response destination.
    pub response_path: String,
    /// SHA-256 digest of the exact persisted response bytes.
    pub response_sha256: String,
    /// Consumed decision identifier.
    pub decision_id: String,
    /// Review-cycle identifier.
    pub cycle_id: String,
    /// Canonical immutable prompt path.
    pub prompt_path: String,
    /// SHA-256 digest of the prompt bytes.
    pub prompt_sha256: String,
    /// SHA-256 digest of the displayed presentation.
    pub presentation_sha256: String,
    /// Canonical durable decision-state path.
    pub state_path: String,
}

/// Serializes pending and consumed decisions for one cycle.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProactorDecisionState {
    /// Version of the durable state record.
    pub schema_version: u32,
    /// Review cycle that owns every state transition.
    pub cycle_id: String,
    /// Handoff digest inherited by prompts in this cycle.
    pub handoff_sha256: String,
    /// Decision currently awaiting one response.
    pub pending: Option<PendingProactorDecision>,
    /// Most recent accepted response, used to authorize exact replay.
    #[serde(deserialize_with = "required_optional")]
    pub last_consumed: Option<ConsumedProactorDecision>,
    /// Every prompt identifier consumed by this cycle, preventing old-prompt replay.
    pub consumed_prompt_ids: Vec<String>,
}

/// Binds one pending prompt to its immutable presentation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingProactorDecision {
    /// Safe identifier for this pending decision.
    pub decision_id: String,
    /// Canonical prompt path.
    pub prompt_path: String,
    /// SHA-256 digest of the prompt bytes.
    pub prompt_sha256: String,
    /// Canonical presentation path.
    pub presentation_path: String,
    /// SHA-256 digest of the presentation bytes.
    pub presentation_sha256: String,
}

/// Records the exact accepted response used for idempotent replay.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsumedProactorDecision {
    /// Cycle that owned the consumed decision.
    pub cycle_id: String,
    /// Safe identifier for the consumed decision.
    pub decision_id: String,
    /// Canonical prompt path.
    pub prompt_path: String,
    /// SHA-256 digest of the prompt bytes.
    pub prompt_sha256: String,
    /// SHA-256 digest of the displayed presentation.
    pub presentation_sha256: String,
    /// Canonical response path.
    pub response_path: String,
    /// SHA-256 digest of the persisted response bytes.
    pub response_sha256: String,
}

/// Read-only subset of the selection journal needed to derive handoff identity.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelectionJournal {
    /// Current reservation-contract version.
    schema_version: u32,
    /// Primary session that owns the reservation.
    session_id: String,
    /// Exact repository browser URL.
    repository_url: String,
    /// Lifecycle state of the reservation.
    status: String,
    /// Optional Azure tenant.
    tenant: Option<String>,
    /// Selected pull request, serialized as `target` by `ss-ai-review`.
    #[serde(rename = "target")]
    selected: Option<SelectedTarget>,
    /// Confirmed claim evidence, whose provider-specific contents are opaque here.
    claim: Option<SelectionClaim>,
    /// The journal's own immutable publication path.
    state_path: String,
}

/// Read-only pull-request coordinates used by a confirmed journal.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelectedTarget {
    /// Browser URL of the selected pull request.
    web_url: String,
}

/// Marks that a confirmed selection contains claim evidence.
///
/// The journal owns validation of provider-specific claim fields; the
/// proactor contract only requires their presence.
#[derive(Deserialize)]
struct SelectionClaim {}

/// Atomically materializes an ordered repository schedule.
pub fn prepare_repository_schedule(
    options: &PrepareRepositoryScheduleOptions<'_>,
    clock: &dyn Clock,
) -> Result<RepositoryScheduleResult, AppError> {
    if options.repositories.is_empty() {
        return Err(invalid("At least one repository is required"));
    }
    let output_path = output_path(options.output_path)?;
    let policy_path = options
        .policy_path
        .map(|path| canonical_file(path, "Repository schedule policy"))
        .transpose()?;
    let policy_path = policy_path.as_deref().map(path_text).transpose()?;
    let overrides = repository_tenant_overrides(options.repository_tenants)?;
    let mut has_azure = false;
    let mut repositories = Vec::with_capacity(options.repositories.len());
    let mut repository_keys = HashSet::new();
    let normalized_inputs = options
        .repositories
        .iter()
        .map(|repository| {
            let repository = repository.trim();
            let (normalized, azure) = repository_url(repository)?;
            Ok((repository, normalized, azure))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    let listed = normalized_inputs
        .iter()
        .map(|(_, normalized, _)| normalized.clone())
        .collect::<HashSet<_>>();

    for (repository, normalized, azure) in normalized_inputs {
        has_azure |= azure;
        let override_tenant = overrides.get(&normalized);
        if override_tenant.is_some() && !azure {
            return Err(invalid(
                "A GitHub repository cannot receive an Azure tenant",
            ));
        }
        let tenant = if azure {
            override_tenant
                .map(String::as_str)
                .or(options.tenant)
                .map(nonempty)
                .transpose()?
                .map(str::to_owned)
        } else {
            None
        };
        let key = (normalized.clone(), tenant.as_deref().map(str::to_lowercase));
        if !repository_keys.insert(key) {
            return Err(invalid(
                "Repository schedule contains a duplicate repository and tenant",
            ));
        }
        repositories.push(ScheduledRepository {
            repository_url: repository.to_owned(),
            tenant,
        });
    }
    if !has_azure && options.tenant.is_some() {
        return Err(invalid(
            "A default tenant requires an Azure DevOps repository",
        ));
    }
    for normalized_override in overrides.keys() {
        if !listed.contains(normalized_override) {
            return Err(invalid(
                "repository-tenant URL was not supplied as a repository",
            ));
        }
    }
    let document = RepositorySchedulePlan {
        schema_version: REPOSITORY_SCHEDULE_SCHEMA_VERSION,
        dry_run: options.dry_run,
        policy_path: policy_path.clone(),
        repositories,
    };
    let bytes = encode(&document)?;
    write_exact(&output_path, &bytes, clock)?;
    Ok(RepositoryScheduleResult {
        schema_version: REPOSITORY_SCHEDULE_SCHEMA_VERSION,
        output_path: path_text(&output_path)?,
        sha256: bytes_hash(&bytes),
        dry_run: document.dry_run,
        policy_path,
        repository_count: document.repositories.len(),
        repositories: document.repositories,
    })
}

/// Atomically derives a handoff from one confirmed selection journal.
pub fn prepare_proactor_handoff(
    options: &PrepareProactorHandoffOptions<'_>,
    clock: &dyn Clock,
) -> Result<ProactorHandoffResult, AppError> {
    let journal_path = canonical_file(options.journal_path, "Proactor journal")?;
    let checkout_path = canonical_directory(options.checkout_path, "Proactor checkout")?;
    let review_state_path =
        canonical_directory(options.review_state_path, "Proactor review state")?;
    if options.cycle_id.trim().is_empty() {
        return Err(invalid("cycleId must be nonempty"));
    }
    let claim_message_path = canonical_file(options.claim_message_path, "Proactor claim message")?;
    let claim_message = read_bytes(&claim_message_path, clock)?
        .ok_or_else(|| invalid("Claim message is missing"))?;
    if claim_message.is_empty() {
        return Err(invalid("Claim message must be nonempty"));
    }
    let loop_instruction_path = options
        .loop_instruction_path
        .map(|path| canonical_file(path, "Proactor loop instruction"))
        .transpose()?;
    let journal = read_selection_journal(&journal_path, clock)?;
    validate_confirmed_journal(&journal, &journal_path)?;
    let selected = journal
        .selected
        .as_ref()
        .ok_or_else(|| invalid_state("Confirmed journal has no selected target"))?;
    repository_url(&journal.repository_url)?;
    target_url(&selected.web_url)?;
    if let Some(tenant) = &journal.tenant {
        nonempty(tenant)?;
    }
    let output_path = output_path(options.output_path)?;
    let handoff = ProactorReviewHandoff {
        schema_version: PROACTOR_HANDOFF_SCHEMA_VERSION,
        cycle_id: options.cycle_id.trim().to_owned(),
        journal_path: path_text(&journal_path)?,
        checkout_path: path_text(&checkout_path)?,
        review_state_path: path_text(&review_state_path)?,
        repository_url: journal.repository_url,
        target_web_url: selected.web_url.clone(),
        tenant: journal.tenant,
        session_id: journal.session_id,
        claim_message_path: path_text(&claim_message_path)?,
        selection_mode: options.selection_mode,
        loop_mode: options.loop_mode,
        loop_instruction_path: loop_instruction_path
            .as_deref()
            .map(path_text)
            .transpose()?,
    };
    let bytes = encode(&handoff)?;
    write_exact(&output_path, &bytes, clock)?;
    Ok(ProactorHandoffResult {
        schema_version: PROACTOR_HANDOFF_SCHEMA_VERSION,
        handoff_path: path_text(&output_path)?,
        handoff_sha256: bytes_hash(&bytes),
        cycle_id: handoff.cycle_id,
        session_id: handoff.session_id,
        repository_url: handoff.repository_url,
        target_web_url: handoff.target_web_url,
        tenant: handoff.tenant,
        review_state_path: handoff.review_state_path,
        selection_mode: handoff.selection_mode,
        loop_mode: handoff.loop_mode,
    })
}

/// Atomically publishes one user prompt and registers it as the pending decision.
pub fn prepare_proactor_prompt(
    options: &PrepareProactorPromptOptions<'_>,
    clock: &dyn Clock,
) -> Result<ProactorPromptResult, AppError> {
    valid_decision_id(options.decision_id)?;
    if options.stage.trim().is_empty() || options.question.trim().is_empty() {
        return Err(invalid("stage and question must be nonempty"));
    }
    let choices = options
        .choices
        .iter()
        .map(|choice| nonempty(choice).map(str::to_owned))
        .collect::<Result<Vec<_>, AppError>>()?;
    let unique = choices.iter().collect::<HashSet<_>>();
    if unique.len() != choices.len() {
        return Err(invalid("Prompt choices must be unique"));
    }
    if choices.is_empty() && !options.allow_freeform {
        return Err(invalid(
            "Prompt choices are required when free-form answers are disabled",
        ));
    }
    let handoff_path = canonical_file(options.handoff_path, "Proactor handoff")?;
    let handoff_bytes =
        read_bytes(&handoff_path, clock)?.ok_or_else(|| invalid("Proactor handoff is missing"))?;
    let handoff = decode::<ProactorReviewHandoff>(&handoff_bytes, "proactor handoff")?;
    require_version(
        handoff.schema_version,
        PROACTOR_HANDOFF_SCHEMA_VERSION,
        "proactor handoff",
    )?;
    validate_handoff_journal(&handoff, &handoff_path, clock)?;
    let review_state_path = canonical_directory(
        Path::new(&handoff.review_state_path),
        "Proactor review state",
    )?;
    let presentation_path = canonical_file(options.presentation_path, "Proactor presentation")?;
    let expected_presentation =
        expected_decision_file(&review_state_path, options.decision_id, "presentation.md")?;
    if presentation_path != expected_presentation {
        return Err(invalid(
            "Presentation path does not match the decision identifier",
        ));
    }
    let presentation_bytes = read_bytes(&presentation_path, clock)?
        .ok_or_else(|| invalid("Proactor presentation is missing"))?;
    if presentation_bytes.is_empty()
        || std::str::from_utf8(&presentation_bytes)
            .map_err(|error| caused_invalid("Proactor presentation is not UTF-8", error))?
            .trim()
            .is_empty()
    {
        return Err(invalid("Proactor presentation must be nonempty"));
    }
    let expected_output =
        expected_decision_file(&review_state_path, options.decision_id, "prompt.json")?;
    let output_path = match options.output_path {
        Some(path) => canonical_output_in(&review_state_path, path)?,
        None => expected_output,
    };
    if output_path
        != expected_decision_file(&review_state_path, options.decision_id, "prompt.json")?
    {
        return Err(invalid(
            "Prompt output path does not match the decision identifier",
        ));
    }
    let state_path = review_state_path
        .join("proactor-decisions")
        .join("state.json");
    let handoff_sha256 = bytes_hash(&handoff_bytes);
    let presentation_sha256 = bytes_hash(&presentation_bytes);
    let prompt = ProactorUserPrompt {
        schema_version: PROACTOR_USER_PROMPT_SCHEMA_VERSION,
        cycle_id: handoff.cycle_id.clone(),
        decision_id: options.decision_id.to_owned(),
        handoff_path: path_text(&handoff_path)?,
        handoff_sha256: handoff_sha256.clone(),
        stage: options.stage.trim().to_owned(),
        presentation_path: path_text(&presentation_path)?,
        presentation_sha256: presentation_sha256.clone(),
        question: options.question.to_owned(),
        choices,
        allow_freeform: options.allow_freeform,
    };
    let prompt_bytes = encode(&prompt)?;
    let prompt_sha256 = bytes_hash(&prompt_bytes);
    let state_transaction = FileTransaction::open(&state_path, clock)?;
    let mut state = match state_transaction.read_bytes()? {
        Some(bytes) => read_decision_state(&bytes, &handoff.cycle_id, &handoff_sha256)?,
        None => ProactorDecisionState {
            schema_version: PROACTOR_DECISION_STATE_SCHEMA_VERSION,
            cycle_id: prompt.cycle_id.clone(),
            handoff_sha256: handoff_sha256.clone(),
            pending: None,
            last_consumed: None,
            consumed_prompt_ids: Vec::new(),
        },
    };
    let pending = PendingProactorDecision {
        decision_id: prompt.decision_id.clone(),
        prompt_path: path_text(&output_path)?,
        prompt_sha256: prompt_sha256.clone(),
        presentation_path: path_text(&presentation_path)?,
        presentation_sha256: presentation_sha256.clone(),
    };
    if state.consumed_prompt_ids.contains(&prompt.decision_id) {
        return Err(invalid("Proactor decisionId has already been consumed"));
    }
    match &state.pending {
        Some(existing) if existing == &pending => {}
        Some(_) => return Err(invalid("A different proactor decision is already pending")),
        None => state.pending = Some(pending.clone()),
    }
    write_exact(&output_path, &prompt_bytes, clock)?;
    state_transaction.write_bytes(&encode(&state)?)?;
    Ok(ProactorPromptResult {
        schema_version: PROACTOR_USER_PROMPT_SCHEMA_VERSION,
        prompt_path: pending.prompt_path,
        prompt_sha256,
        decision_id: prompt.decision_id,
        cycle_id: prompt.cycle_id,
        handoff_path: prompt.handoff_path,
        handoff_sha256,
        presentation_path: prompt.presentation_path,
        presentation_sha256,
        state_path: path_text(&state_path)?,
    })
}

/// Atomically records a validated human answer and consumes the pending decision.
pub fn record_proactor_response(
    options: &RecordProactorResponseOptions<'_>,
    clock: &dyn Clock,
) -> Result<ProactorResponseResult, AppError> {
    let prompt_path = canonical_file(options.prompt_path, "Proactor prompt")?;
    let prompt_bytes =
        read_bytes(&prompt_path, clock)?.ok_or_else(|| invalid("Proactor prompt is missing"))?;
    let prompt = decode::<ProactorUserPrompt>(&prompt_bytes, "proactor user prompt")?;
    require_version(
        prompt.schema_version,
        PROACTOR_USER_PROMPT_SCHEMA_VERSION,
        "proactor user prompt",
    )?;
    valid_decision_id(&prompt.decision_id)?;
    let handoff_path = canonical_file(Path::new(&prompt.handoff_path), "Proactor handoff")?;
    let handoff_bytes =
        read_bytes(&handoff_path, clock)?.ok_or_else(|| invalid("Proactor handoff is missing"))?;
    if prompt.handoff_sha256 != bytes_hash(&handoff_bytes) {
        return Err(invalid("Prompt handoff digest is stale"));
    }
    let handoff = decode::<ProactorReviewHandoff>(&handoff_bytes, "proactor handoff")?;
    require_version(
        handoff.schema_version,
        PROACTOR_HANDOFF_SCHEMA_VERSION,
        "proactor handoff",
    )?;
    if handoff.cycle_id != prompt.cycle_id {
        return Err(invalid("Prompt cycle does not match its handoff"));
    }
    let review_state_path = canonical_directory(
        Path::new(&handoff.review_state_path),
        "Proactor review state",
    )?;
    if prompt_path
        != expected_decision_file(&review_state_path, &prompt.decision_id, "prompt.json")?
    {
        return Err(invalid(
            "Prompt path does not match the decision identifier",
        ));
    }
    let presentation_path = canonical_file(
        Path::new(&prompt.presentation_path),
        "Proactor presentation",
    )?;
    let presentation_bytes = read_bytes(&presentation_path, clock)?
        .ok_or_else(|| invalid("Proactor presentation is missing"))?;
    let presentation_sha256 = bytes_hash(&presentation_bytes);
    if presentation_sha256 != prompt.presentation_sha256 {
        return Err(invalid(
            "Proactor presentation changed after prompt creation",
        ));
    }
    let answer = options.answer;
    let trimmed_answer = answer.trim();
    if trimmed_answer.is_empty() {
        return Err(invalid("Proactor response answer must be nonempty"));
    }
    if trimmed_answer.eq_ignore_ascii_case("[Skipped by user]") {
        return Err(invalid(
            "Proactor response cannot use the skipped-question sentinel",
        ));
    }
    if !prompt.allow_freeform
        && !prompt
            .choices
            .iter()
            .any(|choice| choice.trim() == trimmed_answer)
    {
        return Err(invalid("Answer must match one of the prompt choices"));
    }
    let persisted_answer = if prompt.allow_freeform {
        answer
    } else {
        trimmed_answer
    };
    let output_path = match options.output_path {
        Some(path) => canonical_output_in(&review_state_path, path)?,
        None => expected_decision_file(&review_state_path, &prompt.decision_id, "response.json")?,
    };
    if output_path
        != expected_decision_file(&review_state_path, &prompt.decision_id, "response.json")?
    {
        return Err(invalid(
            "Response output path does not match the decision identifier",
        ));
    }
    let prompt_sha256 = bytes_hash(&prompt_bytes);
    let response = ProactorUserResponse {
        schema_version: PROACTOR_USER_RESPONSE_SCHEMA_VERSION,
        cycle_id: prompt.cycle_id.clone(),
        decision_id: prompt.decision_id.clone(),
        prompt_path: path_text(&prompt_path)?,
        prompt_sha256: prompt_sha256.clone(),
        presentation_sha256: presentation_sha256.clone(),
        answer: persisted_answer.to_owned(),
    };
    let response_bytes = encode(&response)?;
    let response_sha256 = bytes_hash(&response_bytes);
    let state_path = review_state_path
        .join("proactor-decisions")
        .join("state.json");
    let state_transaction = FileTransaction::open_existing_parent(&state_path, clock)?;
    let state_bytes = state_transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Proactor decision state is missing"))?;
    let mut state = read_decision_state(&state_bytes, &prompt.cycle_id, &prompt.handoff_sha256)?;
    let pending = PendingProactorDecision {
        decision_id: response.decision_id.clone(),
        prompt_path: path_text(&prompt_path)?,
        prompt_sha256: prompt_sha256.clone(),
        presentation_path: path_text(&presentation_path)?,
        presentation_sha256: presentation_sha256.clone(),
    };
    let consumed = ConsumedProactorDecision {
        cycle_id: response.cycle_id.clone(),
        decision_id: response.decision_id.clone(),
        prompt_path: pending.prompt_path.clone(),
        prompt_sha256: prompt_sha256.clone(),
        presentation_sha256: presentation_sha256.clone(),
        response_path: path_text(&output_path)?,
        response_sha256: response_sha256.clone(),
    };
    match &state.pending {
        Some(existing) if existing == &pending => {
            write_exact(&output_path, &response_bytes, clock)?;
            state.pending = None;
            state.consumed_prompt_ids.push(consumed.decision_id.clone());
            state.last_consumed = Some(consumed);
            state_transaction.write_bytes(&encode(&state)?)?;
        }
        Some(_) => return Err(invalid("Response does not match the pending decision")),
        None if state.last_consumed.as_ref() == Some(&consumed) => {
            let persisted = read_bytes(&output_path, clock)?
                .ok_or_else(|| invalid("Consumed response file is missing"))?;
            if persisted != response_bytes {
                return Err(invalid("Consumed response file does not match replay"));
            }
        }
        None => return Err(invalid("No matching pending or consumed decision")),
    }
    Ok(ProactorResponseResult {
        schema_version: PROACTOR_USER_RESPONSE_SCHEMA_VERSION,
        response_path: path_text(&output_path)?,
        response_sha256,
        decision_id: response.decision_id,
        cycle_id: response.cycle_id,
        prompt_path: response.prompt_path,
        prompt_sha256,
        presentation_sha256,
        state_path: path_text(&state_path)?,
    })
}

/// Parses tenant overrides while rejecting ambiguous duplicate associations.
fn repository_tenant_overrides(
    values: &[(String, String)],
) -> Result<HashMap<String, String>, AppError> {
    let mut overrides = HashMap::new();
    for (repository, tenant) in values {
        let (normalized, _) = repository_url(repository.trim())?;
        let tenant = nonempty(tenant)?.to_owned();
        if overrides.insert(normalized, tenant).is_some() {
            return Err(invalid(
                "A repository may receive only one explicit tenant override",
            ));
        }
    }
    Ok(overrides)
}

/// Deserializes one confirmed selection journal without retaining unrelated fields.
fn read_selection_journal(path: &Path, clock: &dyn Clock) -> Result<SelectionJournal, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("Proactor journal is missing"))?;
    decode(&bytes, "selection journal")
}

/// Checks only the reservation freshness required by proactor handoff creation.
fn validate_confirmed_journal(journal: &SelectionJournal, path: &Path) -> Result<(), AppError> {
    if journal.schema_version != SELECTION_JOURNAL_SCHEMA_VERSION {
        return Err(invalid(
            "Selection journal has an incompatible schema version",
        ));
    }
    if journal.status != "confirmed" || journal.selected.is_none() || journal.claim.is_none() {
        return Err(invalid_state("Selection journal is not confirmed"));
    }
    let state_path = canonical_file(Path::new(&journal.state_path), "Selection journal state")?;
    if state_path != path {
        return Err(invalid(
            "Selection journal statePath does not name its own file",
        ));
    }
    Ok(())
}

/// Rechecks that a handoff still names its exact confirmed reservation.
fn validate_handoff_journal(
    handoff: &ProactorReviewHandoff,
    handoff_path: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let journal_path = canonical_file(Path::new(&handoff.journal_path), "Proactor journal")?;
    if journal_path == canonical_file(handoff_path, "Proactor handoff")? {
        return Err(invalid(
            "Proactor handoff and journal must be different files",
        ));
    }
    let journal = read_selection_journal(&journal_path, clock)?;
    validate_confirmed_journal(&journal, &journal_path)?;
    let selected = journal
        .selected
        .as_ref()
        .ok_or_else(|| invalid_state("Confirmed journal has no selected target"))?;
    let session_matches = journal.session_id == handoff.session_id;
    let repository_matches = journal.repository_url == handoff.repository_url;
    let target_matches = selected.web_url == handoff.target_web_url;
    let tenant_matches = journal.tenant.as_deref() == handoff.tenant.as_deref();
    if !session_matches || !repository_matches || !target_matches || !tenant_matches {
        return Err(invalid_state(
            "Proactor handoff no longer matches its active selection journal",
        ));
    }
    Ok(())
}

/// Parses durable state and rejects incompatible or unrelated cycles.
fn read_decision_state(
    bytes: &[u8],
    cycle_id: &str,
    handoff_sha256: &str,
) -> Result<ProactorDecisionState, AppError> {
    let state = decode::<ProactorDecisionState>(bytes, "proactor decision state")?;
    if state.schema_version != PROACTOR_DECISION_STATE_SCHEMA_VERSION
        || state.cycle_id != cycle_id
        || state.handoff_sha256 != handoff_sha256
    {
        return Err(invalid_state(
            "Proactor decision state does not match the active cycle",
        ));
    }
    if let Some(pending) = &state.pending {
        valid_decision_id(&pending.decision_id)?;
    }
    if let Some(consumed) = &state.last_consumed {
        valid_decision_id(&consumed.decision_id)?;
    }
    let mut consumed_ids = HashSet::with_capacity(state.consumed_prompt_ids.len());
    for decision_id in &state.consumed_prompt_ids {
        valid_decision_id(decision_id)?;
        if !consumed_ids.insert(decision_id) {
            return Err(invalid_state(
                "Proactor decision state contains duplicate consumed prompt IDs",
            ));
        }
    }
    if state
        .last_consumed
        .as_ref()
        .is_some_and(|consumed| state.consumed_prompt_ids.last() != Some(&consumed.decision_id))
        || state.last_consumed.is_none() && !state.consumed_prompt_ids.is_empty()
    {
        return Err(invalid_state(
            "Proactor decision state does not order its latest consumed prompt",
        ));
    }
    if state
        .pending
        .as_ref()
        .is_some_and(|pending| state.consumed_prompt_ids.contains(&pending.decision_id))
    {
        return Err(invalid_state(
            "Proactor decision state reopens a consumed prompt",
        ));
    }
    Ok(state)
}

/// Validates a supported repository URL and returns its duplicate identity.
fn repository_url(value: &str) -> Result<(String, bool), AppError> {
    let url = credential_free_https(value, "repositoryUrl")?;
    let segments = url
        .path_segments()
        .ok_or_else(|| invalid("Repository URL must carry a path"))?
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let host = url.host_str().unwrap_or_default();
    let github = host.eq_ignore_ascii_case("github.com") && segments.len() == 2;
    let azure = if host.eq_ignore_ascii_case("dev.azure.com") {
        segments.len() == 4
            && segments
                .get(2)
                .is_some_and(|part| part.eq_ignore_ascii_case("_git"))
    } else if host
        .to_ascii_lowercase()
        .strip_suffix(".visualstudio.com")
        .is_some()
    {
        segments.len() == 3
            && segments
                .get(1)
                .is_some_and(|part| part.eq_ignore_ascii_case("_git"))
    } else {
        false
    };
    if !github && !azure {
        return Err(invalid(
            "Repository URL must identify a supported GitHub or Azure DevOps repository",
        ));
    }
    Ok((
        format!(
            "{}://{}{}",
            url.scheme().to_lowercase(),
            host.to_lowercase(),
            url.path().trim_end_matches('/').to_lowercase()
        ),
        azure,
    ))
}

/// Validates a supported provider pull-request browser URL.
fn target_url(value: &str) -> Result<(), AppError> {
    let url = credential_free_https(value, "targetWebUrl")?;
    let segments = url
        .path_segments()
        .ok_or_else(|| invalid("Target URL must carry a path"))?
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let host = url.host_str().unwrap_or_default();
    let github = host.eq_ignore_ascii_case("github.com")
        && segments.len() == 4
        && segments
            .get(2)
            .is_some_and(|part| part.eq_ignore_ascii_case("pull"));
    let azure = (host.eq_ignore_ascii_case("dev.azure.com")
        || host
            .to_ascii_lowercase()
            .strip_suffix(".visualstudio.com")
            .is_some())
        && segments.windows(2).any(|parts| {
            parts
                .first()
                .is_some_and(|part| part.eq_ignore_ascii_case("pullrequest"))
                && parts.get(1).is_some_and(|part| part.parse::<u64>().is_ok())
        });
    if !github && !azure
        || github
            && segments
                .get(3)
                .is_none_or(|part| part.parse::<u64>().is_err())
    {
        return Err(invalid("Target URL must identify a supported pull request"));
    }
    Ok(())
}

/// Parses a credential-free HTTPS browser URL.
fn credential_free_https(value: &str, field: &str) -> Result<Url, AppError> {
    let url =
        Url::parse(value).map_err(|error| caused_invalid(format!("Invalid {field} URL"), error))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(format!(
            "{field} must be an HTTPS browser URL without credentials, query, or fragment"
        )));
    }
    Ok(url)
}

/// Rejects decision identifiers that could escape the fixed state layout.
fn valid_decision_id(value: &str) -> Result<(), AppError> {
    if value.is_empty()
        || value.len() > MAX_DECISION_ID_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(invalid(
            "decisionId must contain ASCII letters, digits, underscores, or hyphens",
        ));
    }
    Ok(())
}

/// Builds the canonical decision file coordinate below an existing review state.
fn expected_decision_file(
    review_state_path: &Path,
    decision_id: &str,
    suffix: &str,
) -> Result<PathBuf, AppError> {
    let directory = canonical_directory(
        &review_state_path.join("proactor-decisions"),
        "Proactor decisions",
    )?;
    Ok(directory.join(format!("{decision_id}.{suffix}")))
}

/// Resolves an explicitly supplied decision output through its existing parent.
fn canonical_output_in(review_state_path: &Path, path: &Path) -> Result<PathBuf, AppError> {
    let absolute = absolute_path(path)?;
    let expected_parent = canonical_directory(
        &review_state_path.join("proactor-decisions"),
        "Proactor decisions",
    )?;
    let parent = absolute
        .parent()
        .ok_or_else(|| invalid("Decision output requires a parent directory"))?;
    if canonical_directory(parent, "Decision output parent")? != expected_parent {
        return Err(invalid("Decision output must be inside proactor-decisions"));
    }
    if absolute.is_dir() {
        return Err(invalid("Decision output must not name a directory"));
    }
    Ok(expected_parent.join(
        absolute
            .file_name()
            .ok_or_else(|| invalid("Decision output requires a file name"))?,
    ))
}

/// Resolves an absolute output destination without requiring the file to exist.
fn output_path(path: &Path) -> Result<PathBuf, AppError> {
    let path = absolute_path(path)?;
    if path.is_dir() {
        return Err(invalid("Output path must not name a directory"));
    }
    Ok(path)
}

/// Resolves one input file as a canonical regular file.
fn canonical_file(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    let path = absolute_path(path)?;
    let path = fs::canonicalize(path)
        .map_err(|error| caused_invalid(format!("Cannot resolve {label}"), error))?;
    if !path.is_file() {
        return Err(invalid(format!("{label} must name a regular file")));
    }
    Ok(path)
}

/// Resolves one input directory as a canonical directory.
fn canonical_directory(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    let path = absolute_path(path)?;
    let path = fs::canonicalize(path)
        .map_err(|error| caused_invalid(format!("Cannot resolve {label}"), error))?;
    if !path.is_dir() {
        return Err(invalid(format!("{label} must name a directory")));
    }
    Ok(path)
}

fn absolute_path(path: &Path) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(invalid("Path must be absolute"));
    }
    absolute(path).map_err(|error| caused_invalid("Cannot resolve absolute path", error))
}

/// Atomically publishes JSON only when absent or byte-identical.
fn write_exact(path: &Path, bytes: &[u8], clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(path, clock)?;
    match transaction.read_bytes()? {
        Some(existing) if existing != bytes => {
            return Err(invalid("Destination contains different persisted data"));
        }
        Some(_) => {}
        None => transaction.write_bytes(bytes)?,
    }
    Ok(())
}

/// Serializes deterministic records without replacing their compact field contract.
fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, AppError> {
    serde_json::to_vec_pretty(value)
        .map_err(|error| caused_invalid("Cannot serialize deterministic proactor data", error))
}

/// Deserializes a strongly typed persisted record without coercing its shape.
fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8], label: &str) -> Result<T, AppError> {
    serde_json::from_slice(bytes).map_err(|error| caused_invalid(format!("Invalid {label}"), error))
}

/// Converts a canonical path to its persisted Unicode identity.
fn path_text(path: &Path) -> Result<String, AppError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("Path is not valid Unicode"))
}

/// Returns a trimmed nonempty domain token.
fn nonempty(value: &str) -> Result<&str, AppError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(invalid("A required text input is empty"));
    }
    Ok(value)
}

/// Enforces one current schema without a compatibility reader.
fn require_version(actual: u32, expected: u32, label: &str) -> Result<(), AppError> {
    if actual != expected {
        return Err(invalid(format!(
            "{label} has an incompatible schema version"
        )));
    }
    Ok(())
}

/// Classifies malformed external input at the deterministic command boundary.
fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message)
}

/// Classifies incompatible or stale persisted state without modifying it.
fn invalid_state(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidState, message)
}

/// Attaches a concrete parsing or filesystem cause to invalid input.
fn caused_invalid(
    message: impl Into<String>,
    error: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> AppError {
    caused_by(ss_ai_runtime::ErrorKind::InvalidInput, message, error).into()
}

/// Requires an optional persisted property while accepting explicit JSON null.
fn required_optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}
