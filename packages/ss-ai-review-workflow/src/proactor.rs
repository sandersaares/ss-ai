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
use uuid::Uuid;

/// Identifies the current deterministic repository-schedule contract.
pub const REPOSITORY_SCHEDULE_SCHEMA_VERSION: u32 = 1;
/// Identifies the current deterministic proactor-handoff contract.
pub const PROACTOR_HANDOFF_SCHEMA_VERSION: u32 = 1;
/// Identifies the one-time pending-question contract.
pub const PENDING_PROACTOR_QUESTION_SCHEMA_VERSION: u32 = 1;
/// Matches the selection journal contract owned by `ss-ai-review`.
const SELECTION_JOURNAL_SCHEMA_VERSION: u32 = 4;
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

/// Correlates one displayed question with the active review cycle.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingProactorQuestion {
    /// Version of the pending-question record.
    pub schema_version: u32,
    /// One-time request identity returned to the external input runtime.
    pub request_id: String,
    /// Cycle that displayed the question.
    pub cycle_id: String,
    /// SHA-256 digest of the displayed presentation.
    pub presentation_sha256: String,
}

/// Supplies the immutable presentation used to prepare one pending question.
#[derive(Clone, Debug)]
pub struct PreparePendingQuestionOptions<'a> {
    /// Handoff authorizing the delegated review.
    pub handoff_path: &'a Path,
    /// Immutable Markdown presentation displayed to the user.
    pub presentation_path: &'a Path,
}

/// Reports the persisted pending question.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingQuestionResult {
    /// Canonical pending-question path.
    pub pending_question_path: String,
    /// Fresh request identity accepted by the external input runtime.
    pub request_id: String,
    /// Review-cycle identity.
    pub cycle_id: String,
    /// SHA-256 digest of the displayed presentation.
    pub presentation_sha256: String,
}

/// Supplies one external human answer for one-time pending-question consumption.
#[derive(Clone, Debug)]
pub struct ConsumePendingQuestionOptions<'a> {
    /// Path to the active pending-question record.
    pub pending_question_path: &'a Path,
    /// Request identity received from the external input runtime.
    pub request_id: &'a str,
    /// Cycle identity received with the request.
    pub cycle_id: &'a str,
    /// Presentation digest received with the request.
    pub presentation_sha256: &'a str,
    /// External answer supplied by the primary user.
    pub answer: &'a str,
}

/// Identifies the exact interrupted question that may be retired.
#[derive(Clone, Debug)]
pub struct RetirePendingQuestionOptions<'a> {
    /// Path to the pending-question record.
    pub pending_question_path: &'a Path,
    /// Request identity issued when this question was displayed.
    pub request_id: &'a str,
    /// Cycle that displayed the question.
    pub cycle_id: &'a str,
    /// Digest of the exact presentation displayed to the user.
    pub presentation_sha256: &'a str,
}

/// Reports the verbatim answer after consuming its pending question.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsumedQuestionResult {
    /// Consumed request identity.
    pub request_id: String,
    /// Cycle identity.
    pub cycle_id: String,
    /// Presentation identity displayed to the user.
    pub presentation_sha256: String,
    /// Answer returned verbatim to the delegate.
    pub answer: String,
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

/// Atomically registers one fresh pending question for an active review cycle.
pub fn prepare_pending_question(
    options: &PreparePendingQuestionOptions<'_>,
    clock: &dyn Clock,
) -> Result<PendingQuestionResult, AppError> {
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
    let review_state_path =
        canonical_directory(Path::new(&handoff.review_state_path), "Proactor review state")?;
    let presentation_path = canonical_file(options.presentation_path, "Proactor presentation")?;
    if presentation_path.parent() != Some(review_state_path.as_path()) {
        return Err(invalid("Proactor presentation must be inside review state"));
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
    let pending_question_path = review_state_path.join("pending-question.json");
    let presentation_sha256 = bytes_hash(&presentation_bytes);
    let pending = PendingProactorQuestion {
        schema_version: PENDING_PROACTOR_QUESTION_SCHEMA_VERSION,
        request_id: Uuid::new_v4().to_string(),
        cycle_id: handoff.cycle_id,
        presentation_sha256: presentation_sha256.clone(),
    };
    let transaction = FileTransaction::open(&pending_question_path, clock)?;
    if transaction.read_bytes()?.is_some() {
        return Err(invalid(
            "A pending question already exists; retire it before presenting another question",
        ));
    }
    transaction.write_bytes(&encode(&pending)?)?;
    Ok(PendingQuestionResult {
        pending_question_path: path_text(&pending_question_path)?,
        request_id: pending.request_id,
        cycle_id: pending.cycle_id,
        presentation_sha256,
    })
}

/// Validates and atomically consumes one matching pending question.
pub fn consume_pending_question(
    options: &ConsumePendingQuestionOptions<'_>,
    clock: &dyn Clock,
) -> Result<ConsumedQuestionResult, AppError> {
    let pending_path = canonical_file(
        options.pending_question_path,
        "Proactor pending question",
    )?;
    let transaction = FileTransaction::open_existing_parent(&pending_path, clock)?;
    let pending_bytes = transaction
        .read_bytes()?
        .ok_or_else(|| invalid("No proactor pending question exists"))?;
    let pending = decode::<PendingProactorQuestion>(&pending_bytes, "proactor pending question")?;
    require_version(
        pending.schema_version,
        PENDING_PROACTOR_QUESTION_SCHEMA_VERSION,
        "proactor pending question",
    )?;
    if pending.request_id != options.request_id
        || pending.cycle_id != options.cycle_id
        || pending.presentation_sha256 != options.presentation_sha256
    {
        if pending.request_id == options.request_id && pending.cycle_id == options.cycle_id {
            fs::remove_file(&pending_path)?;
        }
        return Err(invalid(
            "Answer correlation mismatches the pending question; a matching question is retired without clobbering newer requests",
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
    fs::remove_file(&pending_path)?;
    Ok(ConsumedQuestionResult {
        request_id: pending.request_id,
        cycle_id: pending.cycle_id,
        presentation_sha256: pending.presentation_sha256,
        answer: answer.to_owned(),
    })
}

/// Retires an interrupted question so a new request identity must be issued.
pub fn retire_pending_question(
    options: &RetirePendingQuestionOptions<'_>,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let path = canonical_file(
        options.pending_question_path,
        "Proactor pending question",
    )?;
    let transaction = FileTransaction::open_existing_parent(&path, clock)?;
    let Some(bytes) = transaction.read_bytes()? else {
        return Ok(());
    };
    let pending = decode::<PendingProactorQuestion>(&bytes, "proactor pending question")?;
    require_version(
        pending.schema_version,
        PENDING_PROACTOR_QUESTION_SCHEMA_VERSION,
        "proactor pending question",
    )?;
    if pending.request_id != options.request_id
        || pending.cycle_id != options.cycle_id
        || pending.presentation_sha256 != options.presentation_sha256
    {
        return Err(invalid_state(
            "Pending question changed; a newer question is not retired",
        ));
    }
    fs::remove_file(path)?;
    Ok(())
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
