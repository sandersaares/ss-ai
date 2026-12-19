use std::collections::HashSet;
use std::fs;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::ado_approval::Evidence as AdoEvidence;
use crate::api::Api;
use crate::approval::{Decision, Evidence};
use crate::assessment::{Assessment, Judgment};
use crate::assessment_budget::{AssessmentBudget, BudgetStatus, PhaseTimingKind};
use crate::clock::{is_recent, timestamp};
use crate::discussion;
use crate::error::{classification, fail};
use crate::focus_areas;
use crate::github_approval::Evidence as GitHubEvidence;
use crate::identity::Identity;
use crate::journal::{FileJournal, read_bytes};
use crate::json::{boolean, field, identifier, required_optional, text};
use crate::objects;
use crate::publication::{self, Outcome, Receipt, Scope};
use crate::review_notice::{self, Notice};
use crate::target::{Platform, Target};
use crate::{Clock, Process};
use ss_ai_assessment::{
    AssessmentEvidence, AssessmentState, BatchJudgmentRequest, BatchReadRequest, ContextRequest,
    Disposition, FinalSynthesis, FocusAreaBatchVerdictInput, GroupedConclusions, Note, SourceSide,
};
use ss_ai_runtime::FileTransaction;

/// Focus areas, examination budgets, and target projections require a fresh run schema.
const RUN_SCHEMA: u32 = 25;

/// Durable metadata-only stage; recent candidates still require approval assessment.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DiscoveryRecord {
    schema_version: u32,
    run_id: String,
    repository_url: String,
    repository_id: String,
    platform: Platform,
    account_id: String,
    utility_version: String,
    #[serde(deserialize_with = "required_optional")]
    tenant: Option<String>,
    policy: Policy,
    dry_run: bool,
    assessment_budget_enabled: bool,
    enumeration_complete: bool,
    state: RunState,
    inventory: Vec<Entry>,
    #[serde(deserialize_with = "required_optional")]
    error: Option<Diagnostic>,
    /// Recovery must not clear a fatal diagnostic originating from another PR.
    #[serde(deserialize_with = "required_optional")]
    error_pull_request_id: Option<NonZeroU32>,
}

/// Keeps the trusted policy bytes and digest together across interrupted runs.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Policy {
    source_path: String,
    sha256: String,
    content: String,
}

/// Each nondraft PR has a recency record, even if it never becomes a candidate.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    pull_request_id: NonZeroU32,
    url: String,
    title: String,
    draft: bool,
    recency: Recency,
    #[serde(deserialize_with = "required_optional")]
    inspection: Option<Inspection>,
    #[serde(deserialize_with = "required_optional")]
    assessment: Option<PersistedAssessment>,
    #[serde(deserialize_with = "required_optional")]
    assessment_budget: Option<AssessmentBudget>,
    /// Write-once focus-area batch attempts and queue-order acceptance state.
    #[serde(deserialize_with = "required_optional")]
    focus_area_batches: Option<focus_areas::FocusAreaBatchDispatch>,
    #[serde(deserialize_with = "required_optional")]
    execution_error: Option<Diagnostic>,
    #[serde(deserialize_with = "required_optional")]
    publication: Option<Receipt>,
    #[serde(deserialize_with = "required_optional")]
    review_notice: Option<Notice>,
    recovery: Recovery,
}

/// Binds mutable assessment progress in the run journal to an immutable sibling evidence file.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedAssessment {
    evidence_digest: String,
    state: AssessmentState,
}

/// Stale recaptures retain distinct identities for subsequent notice attempts.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Recovery {
    attempt_ids: Vec<String>,
    #[serde(deserialize_with = "required_optional")]
    stale: Option<Diagnostic>,
    #[serde(deserialize_with = "required_optional")]
    error: Option<Diagnostic>,
}

/// Permit repeated movement to settle without allowing a continuously changing PR to loop.
const STALE_RECOVERY_LIMIT: usize = 2;

/// Inspection is either a complete immutable observation or an explicit failure.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Inspection {
    captured_at: String,
    #[serde(deserialize_with = "required_optional")]
    snapshot_digest: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    evidence: Option<Evidence>,
    #[serde(deserialize_with = "required_optional")]
    decision: Option<Decision>,
    #[serde(deserialize_with = "required_optional")]
    error: Option<Diagnostic>,
}

/// Required nullable fields distinguish unfinished work from proven exclusion.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Recency {
    state: RecencyState,
    #[serde(deserialize_with = "required_optional")]
    checked_at: Option<String>,
    #[serde(deserialize_with = "required_optional")]
    latest_nonfuture_commit: Option<String>,
    evidence_complete: bool,
    #[serde(deserialize_with = "required_optional")]
    error: Option<Diagnostic>,
}

/// Stable failure categories remain machine-readable without parsing a backtrace.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Diagnostic {
    kind: ss_ai_runtime::ErrorKind,
    message: String,
}

/// Processing is intentionally not completion: approval history has not been read.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum RunState {
    Enumerating,
    Processing,
    Complete,
    Partial,
    Failed,
}

/// Recency never turns malformed timestamp evidence into an old-PR exclusion.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum RecencyState {
    Pending,
    Recent,
    NoRecentCommit,
    Failed,
}

impl DiscoveryRecord {
    /// Each refreshed PR selects its own intent without changing other PRs' recovery.
    fn operation_run_id(&self, number: NonZeroU32) -> Result<&str, AppError> {
        self.inventory
            .iter()
            .find(|entry| entry.pull_request_id == number)
            .map(|entry| entry.operation_run_id(&self.run_id))
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Unknown PR"))
    }

    fn publication_scope(&self, number: NonZeroU32) -> Scope {
        Scope {
            repository_id: self.repository_id.clone(),
            account_id: self.account_id.clone(),
            pull_request_id: number.get(),
        }
    }

    fn validate(&self) -> Result<(), AppError> {
        if self.schema_version != RUN_SCHEMA
            || Uuid::parse_str(&self.run_id).is_err()
            || self.repository_id.trim().is_empty()
            || self.account_id.trim().is_empty()
            || self.utility_version.trim().is_empty()
            || !self.assessment_budget_enabled
            || self.policy.content.trim().is_empty()
            || !Path::new(&self.policy.source_path).is_absolute()
            || digest(self.policy.content.as_bytes()) != self.policy.sha256
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Invalid discovery identity, schema, or captured policy",
            ));
        }
        let target = Target::repository(&self.repository_url)?;
        if target.platform != self.platform {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Discovery platform disagrees with repository",
            ));
        }
        let mut previous = None;
        for entry in &self.inventory {
            entry.recovery.validate(&self.run_id)?;
            if entry.assessment_budget.as_ref().is_some_and(|budget| {
                !budget.valid(
                    entry
                        .assessment
                        .as_ref()
                        .is_some_and(|assessment| assessment.state.digest.is_some()),
                )
            }) || entry.assessment.is_some() && entry.assessment_budget.is_none()
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Invalid assessment budget record",
                ));
            }
            match (&entry.assessment, &entry.focus_area_batches) {
                (Some(assessment), Some(batches)) => {
                    let binding = assessment.state.focus_area_binding();
                    if binding.is_none_or(|binding| {
                        batches
                            .validate(assessment.state.snapshot_digest(), binding)
                            .is_err()
                    }) {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Invalid focus-area batch dispatch",
                        ));
                    }
                }
                (None, None) => {}
                (Some(_), None) | (None, Some(_)) => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Assessment and focus-area batch dispatch must be bound together",
                    ));
                }
            }
            // Numeric pagination requires a strictly ordered, duplicate-free inventory.
            if previous.is_some_and(|id| id >= entry.pull_request_id)
                || entry.url != target.candidate(entry.pull_request_id).web_url
                || entry.title.trim().is_empty()
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Unordered, duplicate, or invalid discovery PR metadata",
                ));
            }
            entry.recency.validate()?;
            if let Some(inspection) = &entry.inspection {
                if entry.draft || entry.recency.state != RecencyState::Recent {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Inspection requires an eligible discovery entry",
                    ));
                }
                if let Some(assessment) = &entry.assessment {
                    let (snapshot, evidence) = entry.assessment_inputs()?;
                    let discussion = discussion::render(evidence, &self.account_id)?;
                    if !is_sha256_hex(&assessment.evidence_digest)
                        || assessment.state.snapshot_digest() != snapshot
                        || assessment.state.policy_digest() != self.policy.sha256
                        || assessment.state.discussion_digest() != digest(discussion.as_bytes())
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Assessment binding disagrees with its snapshot, policy, or discussion",
                        ));
                    }
                    if assessment.state.status(false) == "failed" && entry.execution_error.is_none()
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Uncertain evaluation requires an explicit execution failure",
                        ));
                    }
                    let (old, new) = entry.source_endpoints()?;
                    if assessment.state.old_commit() != old || assessment.state.new_commit() != new
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Assessment has another source comparison",
                        ));
                    }
                }
                if let Some(error) = &entry.execution_error {
                    entry.assessment_inputs()?;
                    error.validate()?;
                }
                if let Some(receipt) = &entry.publication {
                    receipt.validate(self.platform)?;
                    if self.dry_run
                        || receipt.run_id != entry.operation_run_id(&self.run_id)
                        || receipt.scope != self.publication_scope(entry.pull_request_id)
                        || entry.execution_error.is_some()
                        || entry.assessment.as_ref().is_none_or(|assessment| {
                            assessment.state.status(false) != "readyToReapprove"
                        })
                        || entry
                            .assessment
                            .as_ref()
                            .and_then(|assessment| assessment.state.digest.as_ref())
                            != Some(&receipt.assessment_digest)
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Publication receipt has another assessment scope",
                        ));
                    }
                }
                if let Some(notice) = &entry.review_notice {
                    timestamp(&notice.created_at)?;
                    if self.dry_run
                        || notice.comment_id.trim().is_empty()
                        || notice.rationale.trim().is_empty()
                        || entry
                            .assessment
                            .as_ref()
                            .is_none_or(|assessment| !assessment.state.needs_review())
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Invalid published needs-review notice",
                        ));
                    }
                }
                inspection.validate(
                    self.platform,
                    &self.account_id,
                    &self.repository_id,
                    entry.pull_request_id.get(),
                    entry.recovery.attempt_ids.last().map(String::as_str),
                )?;
            } else if entry.assessment.is_some()
                || entry.execution_error.is_some()
                || entry.publication.is_some()
                || entry.review_notice.is_some()
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Assessment and publication require inspection evidence",
                ));
            }
            previous = Some(entry.pull_request_id);
        }
        let pending = self
            .inventory
            .iter()
            .any(|entry| entry.recency.state == RecencyState::Pending);
        let failed = self.inventory.iter().any(Entry::failed);
        let candidates = self
            .inventory
            .iter()
            .any(|entry| entry.candidate(self.dry_run));
        let valid = match self.state {
            RunState::Enumerating => {
                !self.enumeration_complete && self.inventory.is_empty() && self.error.is_none()
            }
            RunState::Processing => {
                self.enumeration_complete
                    && self.error.is_none()
                    && (pending || (!failed && candidates))
            }
            RunState::Complete => {
                self.enumeration_complete
                    && !pending
                    && !failed
                    && !candidates
                    && self.error.is_none()
            }
            RunState::Partial => {
                self.enumeration_complete && !pending && failed && self.error.is_none()
            }
            RunState::Failed => {
                self.error.is_some() && (self.enumeration_complete || self.inventory.is_empty())
            }
        };
        if !valid {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Discovery lifecycle disagrees with its inventory",
            ));
        }
        if let Some(error) = &self.error {
            error.validate()?;
        }
        if let Some(number) = self.error_pull_request_id
            && (self.error.is_none()
                || !self
                    .inventory
                    .iter()
                    .any(|entry| entry.pull_request_id == number))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Run failure has an invalid PR origin",
            ));
        }
        Ok(())
    }

    fn save(&self, journal: &FileJournal<'_>) -> Result<(), AppError> {
        self.validate()?;
        journal.write_bytes(&serde_json::to_vec(self)?)
    }

    /// Loads and digest-verifies the immutable sibling evidence file, then validates mutable state.
    fn load_assessment(
        &self,
        entry: &Entry,
        state_path: &Path,
        clock: &dyn Clock,
        discussion: &str,
    ) -> Result<Assessment, AppError> {
        let persisted = entry.assessment.as_ref().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Prepare the source inventory first",
            )
        })?;
        let (snapshot, _) = entry.assessment_inputs()?;
        let path = evidence_path(state_path, snapshot)?;
        let bytes = read_bytes(&path, clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Prepared assessment evidence file is missing",
            )
        })?;
        if digest(&bytes) != persisted.evidence_digest {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Prepared assessment evidence digest mismatch",
            ));
        }
        let evidence: AssessmentEvidence = serde_json::from_slice(&bytes).map_err(|error| {
            crate::error::caused_by(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Malformed prepared assessment evidence".to_owned(),
                error,
            )
        })?;
        let assessment = Assessment::from_parts(persisted.state.clone(), evidence)?;
        let self_requests_path = state_path
            .parent()
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "State path lacks a parent directory",
                )
            })?
            .join("self-requests")
            .join(format!("{snapshot}.json"));
        let self_requests = read_bytes(&self_requests_path, clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Prepared self-authored request file is missing",
            )
        })?;
        if digest(&self_requests) != assessment.self_requests_digest() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Prepared self-authored request digest mismatch",
            ));
        }
        assessment.validate_mutable(
            snapshot,
            &self.policy.sha256,
            &self.policy.content,
            discussion,
        )?;
        Ok(assessment)
    }

    /// Remove an excluded PR without returning another candidate as its result.
    fn remove_draft(
        &mut self,
        number: NonZeroU32,
        state_path: &Path,
        clock: &dyn Clock,
        journal: &FileJournal<'_>,
    ) -> Result<Value, AppError> {
        let index = self
            .inventory
            .iter()
            .position(|entry| entry.pull_request_id == number)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Draft PR is missing from inventory",
                )
            })?;
        self.inventory.remove(index);
        finish_state(self);
        self.save(journal)?;
        let mut summary = self.summary(0, NonZeroUsize::MIN, state_path, clock)?;
        *summary.get_mut("items").ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Summary lacks items",
            )
        })? = json!([]);
        *summary.get_mut("nextAfter").ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Summary lacks pagination",
            )
        })? = Value::Null;
        Ok(summary)
    }

    fn load(journal: &FileJournal<'_>) -> Result<Option<Self>, AppError> {
        let Some(bytes) = journal.read_bytes()? else {
            return Ok(None);
        };
        let (run, modified) = Self::parse_bytes(&bytes)?;
        if modified {
            run.save(journal)?;
        }
        Ok(Some(run))
    }

    /// Reads an atomically published run record without acquiring the exclusive writer lock.
    fn load_read_only(path: &Path, clock: &dyn Clock) -> Result<Option<Self>, AppError> {
        let Some(bytes) = read_bytes(path, clock)? else {
            return Ok(None);
        };
        let (run, _) = Self::parse_bytes(&bytes)?;
        Ok(Some(run))
    }

    /// Validates a serialized discovery record and removes stale draft entries in memory.
    ///
    /// Returns `(run, modified)` where `modified` indicates whether draft cleanup changed
    /// the record. Callers own persistence: writer-backed `load` saves when `modified` is
    /// true, whereas `load_read_only` intentionally returns the cleaned record without
    /// mutating disk state.
    fn parse_bytes(bytes: &[u8]) -> Result<(Self, bool), AppError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SchemaHeader {
            schema_version: Option<Value>,
        }

        let mut run: Self = match serde_json::from_slice(bytes) {
            Ok(run) => run,
            Err(error) => {
                // Earlier contracts cannot establish that judgments considered all requested context.
                if let Ok(header) = serde_json::from_slice::<SchemaHeader>(bytes)
                    && header.schema_version != Some(json!(RUN_SCHEMA))
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Unsupported discovery schema; start a fresh assessment",
                    ));
                }
                return Err(crate::error::caused_by(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Malformed discovery record".to_owned(),
                    error,
                )
                .into());
            }
        };
        if run.schema_version != RUN_SCHEMA {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Unsupported discovery schema; start a fresh assessment",
            ));
        }
        run.validate().map_err(|error| {
            crate::error::caused_by(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Invalid discovery record".to_owned(),
                error.into_std_error(),
            )
        })?;
        // Older runs can contain drafts from discovery or an inspection; neither
        // can have a publication attempt, so they can be removed safely.
        let previous_len = run.inventory.len();
        run.inventory.retain(|entry| {
            !entry.draft
                && !matches!(entry.decision(), Some(Decision::Ineligible { reason }) if reason == "draft")
        });
        let modified = run.inventory.len() != previous_len;
        if modified && run.state != RunState::Failed {
            finish_state(&mut run);
        }
        Ok((run, modified))
    }

    /// Bounded summaries never expand older PRs into per-PR agent work.
    fn summary(
        &self,
        after: u32,
        limit: NonZeroUsize,
        state_path: &Path,
        clock: &dyn Clock,
    ) -> Result<Value, AppError> {
        let included = self
            .inventory
            .iter()
            .filter(|entry| {
                matches!(
                    entry.recency.state,
                    RecencyState::Recent | RecencyState::Failed
                ) && entry.pull_request_id.get() > after
            })
            .collect::<Vec<_>>();
        let page = included
            .iter()
            .take(limit.get())
            .map(|entry| {
                let decision = entry.decision();
                let progress = entry
                    .assessment
                    .as_ref()
                    .map(|_| {
                        let (_, evidence) = entry.assessment_inputs()?;
                        let discussion = discussion::render(evidence, &self.account_id)?;
                        let assessment =
                            self.load_assessment(entry, state_path, clock, &discussion)?;
                        Ok::<_, AppError>(
                            assessment.progress_with_evidence(&self.policy.content, &discussion)?,
                        )
                    })
                    .transpose()?;
                Ok::<_, AppError>(json!({
                    "pullRequestId": entry.pull_request_id, "url": entry.url,
                    "title": entry.title,
                    "status": entry.status(self.dry_run),
                    "reason": decision.and_then(Decision::reason),
                    "assessmentReason": entry.assessment.as_ref().and_then(|assessment| assessment.state.rationale()),
                    "approvalEventId": decision.and_then(Decision::approval_event_id),
                    "capturedAt": entry.inspection.as_ref().map(|inspection| &inspection.captured_at),
                    "snapshotDigest": entry.inspection.as_ref().and_then(|inspection| inspection.snapshot_digest.as_ref()),
                    "assessmentDigest": entry.assessment.as_ref().and_then(|assessment| assessment.state.digest.as_ref()),
                    "assessmentProgress": progress,
                    "assessmentBudget": entry.assessment_budget.as_ref().map(AssessmentBudget::diagnostics),
                    "publication": entry.publication,
                    "reviewNotice": entry.review_notice.as_ref().or(match decision {
                        Some(Decision::NeedsReview { notice }) => Some(notice),
                        _ => None,
                    }),
                    "staleRecovery": {
                        "attempts": entry.recovery.attempt_ids.len(),
                        "limit": STALE_RECOVERY_LIMIT,
                        "exhausted": entry.recovery.error.is_some()
                    },
                    "error": entry.recovery.error.as_ref().or(entry.recovery.stale.as_ref()).or(entry.execution_error.as_ref()).or_else(|| entry.inspection.as_ref()?.error.as_ref()).or(entry.recency.error.as_ref())
                }))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let next = if included.len() > limit.get() {
            included
                .get(limit.get().saturating_sub(1))
                .map(|entry| entry.pull_request_id)
        } else {
            None
        };
        Ok(json!({
            "schemaVersion": self.schema_version, "runId": self.run_id,
            "repositoryUrl": self.repository_url, "state": self.state,
            "enumerationComplete": self.enumeration_complete, "dryRun": self.dry_run,
            "policyDigest": self.policy.sha256,
            "counts": {
                "open": self.inventory.len(),
                "noRecentCommit": self.inventory.iter().filter(|entry| entry.recency.state == RecencyState::NoRecentCommit).count(),
                "assessmentRequired": self.inventory.iter().filter(|entry| entry.candidate(self.dry_run) && matches!(entry.status(self.dry_run), "assessmentRequired" | "awaitingFocusAreaChecks")).count(),
                "needsReview": self.inventory.iter().filter(|entry| entry.status(self.dry_run) == "needsReview").count(),
                "wouldReapprove": self.inventory.iter().filter(|entry| entry.status(self.dry_run) == "wouldReapprove").count(),
                "readyToReapprove": self.inventory.iter().filter(|entry| entry.status(self.dry_run) == "readyToReapprove").count(),
                "reapproved": self.inventory.iter().filter(|entry| entry.status(self.dry_run) == "reapproved").count(),
                "failed": self.inventory.iter().filter(|entry| entry.failed() && !entry.stale()).count(),
                "staleDuringExecution": self.inventory.iter().filter(|entry| entry.stale()).count(),
                "pending": self.inventory.iter().filter(|entry| entry.recency.state == RecencyState::Pending).count(),
                "alreadyValid": self.inventory.iter().filter(|entry| entry.status(self.dry_run) == "alreadyValid").count(),
                "noPriorApproval": self.inventory.iter().filter(|entry| matches!(entry.decision(), Some(Decision::NoPriorApproval))).count(),
                "ineligible": self.inventory.iter().filter(|entry| entry.status(self.dry_run) == "ineligible").count(),
                "indeterminate": self.inventory.iter().filter(|entry| entry.status(self.dry_run) == "indeterminate").count()
            },
            "items": page, "nextAfter": next, "error": self.error
        }))
    }
}

impl Entry {
    /// The latest recapture identifies its notice attempt independently of the run.
    fn operation_run_id<'a>(&'a self, run_id: &'a str) -> &'a str {
        self.recovery
            .attempt_ids
            .last()
            .map_or(run_id, String::as_str)
    }

    fn candidate(&self, dry_run: bool) -> bool {
        self.publication.is_none()
            && !self.failed()
            && !self.draft
            && self.recency.state == RecencyState::Recent
            && (self.inspection.is_none()
                || matches!(self.decision(), Some(Decision::AssessmentRequired { .. }))
                    && self.assessment.as_ref().is_none_or(|assessment| {
                        matches!(
                            assessment.state.status(dry_run),
                            "assessmentRequired" | "awaitingFocusAreaChecks" | "readyToReapprove"
                        ) || !dry_run
                            && assessment.state.status(false) == "needsReview"
                            && self.review_notice.is_none()
                    }))
    }

    fn status(&self, dry_run: bool) -> &'static str {
        match self.recency.state {
            RecencyState::Pending => return "pending",
            RecencyState::NoRecentCommit => return "noRecentCommit",
            _ => {}
        }
        if self.recovery.error.is_some() {
            return "failed";
        }
        if let Some(receipt) = &self.publication {
            return receipt.outcome.as_str();
        }
        if self
            .assessment_budget
            .as_ref()
            .is_some_and(AssessmentBudget::exhausted)
        {
            return "failed";
        }
        if self.stale() {
            "staleDuringExecution"
        } else if self.failed() {
            "failed"
        } else if self.draft {
            "ineligible"
        } else if let Some(assessment) = &self.assessment {
            assessment.state.status(dry_run)
        } else if let Some(decision) = self.decision() {
            decision.status()
        } else {
            "assessmentRequired"
        }
    }

    fn assessment_inputs(&self) -> Result<(&str, &Evidence), AppError> {
        if !matches!(self.decision(), Some(Decision::AssessmentRequired { .. })) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "PR has no source-bound renewal eligibility",
            ));
        }
        let inspection = self
            .inspection
            .as_ref()
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Missing inspection"))?;
        Ok((
            inspection.snapshot_digest.as_deref().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Missing snapshot digest",
                )
            })?,
            inspection.evidence.as_ref().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Missing snapshot evidence",
                )
            })?,
        ))
    }

    fn source_endpoints(&self) -> Result<(&str, &str), AppError> {
        let (_, evidence) = self.assessment_inputs()?;
        let Some(Decision::AssessmentRequired { anchor, .. }) = self.decision() else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Missing provider-selected approval baseline",
            ));
        };
        let source = match evidence {
            Evidence::GitHub(GitHubEvidence::History { pull_request, .. }) => {
                text(field(field(pull_request, "head")?, "sha")?)?
            }
            Evidence::AzureDevOps(AdoEvidence::History { source_commit, .. }) => source_commit,
            _ => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "This provider mode does not require renewal",
                ));
            }
        };
        Ok((&anchor.source_commit, source))
    }

    /// Returns the exact provider target ref used for monotonic baseline projection.
    fn target_ref(&self) -> Result<Option<String>, AppError> {
        let (_, evidence) = self.assessment_inputs()?;
        Ok(match evidence {
            Evidence::GitHub(GitHubEvidence::History { pull_request, .. }) => pull_request
                .pointer("/base/ref")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(|value| format!("refs/heads/{value}")),
            Evidence::AzureDevOps(AdoEvidence::History { pull_request, .. }) => pull_request
                .pointer("/targetRefName")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            _ => None,
        })
    }

    fn decision(&self) -> Option<&Decision> {
        self.inspection.as_ref()?.decision.as_ref()
    }

    fn failed(&self) -> bool {
        self.publication.as_ref().is_some_and(|receipt| {
            matches!(
                receipt.outcome,
                Outcome::Failed | Outcome::StaleDuringExecution
            )
        }) || self.recovery.error.is_some()
            || self
                .assessment_budget
                .as_ref()
                .is_some_and(AssessmentBudget::exhausted)
            || self.recovery.stale.is_some()
            || self.execution_error.is_some()
            || self.recency.state == RecencyState::Failed
            || self
                .inspection
                .as_ref()
                .is_some_and(|inspection| inspection.error.is_some())
    }

    fn stale(&self) -> bool {
        if self.recovery.error.is_some()
            || self
                .assessment_budget
                .as_ref()
                .is_some_and(AssessmentBudget::exhausted)
        {
            return false;
        }
        if self.recovery.stale.is_some() {
            return true;
        }
        if self
            .publication
            .as_ref()
            .is_some_and(|receipt| receipt.outcome == Outcome::StaleDuringExecution)
        {
            return true;
        }
        self.execution_error
            .as_ref()
            .or_else(|| self.inspection.as_ref()?.error.as_ref())
            .is_some_and(|error| error.kind == ss_ai_runtime::ErrorKind::StaleEvidence)
    }
}

impl Recovery {
    /// Reject malformed retry state before it can select another publication intent.
    fn validate(&self, run_id: &str) -> Result<(), AppError> {
        let mut ids = HashSet::new();
        if self.attempt_ids.len() > STALE_RECOVERY_LIMIT
            || self
                .attempt_ids
                .iter()
                .any(|id| id == run_id || Uuid::parse_str(id).is_err() || !ids.insert(id))
            || self
                .stale
                .as_ref()
                .is_some_and(|error| error.kind != ss_ai_runtime::ErrorKind::StaleEvidence)
            || self.error.as_ref().is_some_and(|error| {
                error.kind != ss_ai_runtime::ErrorKind::RetryExhausted
                    || self.attempt_ids.len() != STALE_RECOVERY_LIMIT
            })
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Invalid stale-evidence recovery state",
            ));
        }
        for error in self.stale.iter().chain(self.error.iter()) {
            error.validate()?;
        }
        Ok(())
    }
}

impl Inspection {
    fn validate(
        &self,
        platform: Platform,
        account: &str,
        repository: &str,
        number: u32,
        attempt_id: Option<&str>,
    ) -> Result<(), AppError> {
        let observed = timestamp(&self.captured_at)?;
        match (
            &self.evidence,
            &self.decision,
            &self.snapshot_digest,
            &self.error,
        ) {
            (Some(evidence), Some(decision), Some(hash), None) => {
                let current = snapshot_digest(evidence, &self.captured_at, attempt_id)?;
                if evidence.decide(platform, account, repository, number, observed)? != *decision
                    || *hash != current
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Stored inspection disagrees with its snapshot",
                    ));
                }
            }
            (None, None, None, Some(error)) => error.validate()?,
            _ => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Incomplete inspection record",
                ));
            }
        }
        Ok(())
    }
}

impl Recency {
    fn pending() -> Self {
        Self {
            state: RecencyState::Pending,
            checked_at: None,
            latest_nonfuture_commit: None,
            evidence_complete: false,
            error: None,
        }
    }

    fn validate(&self) -> Result<(), AppError> {
        let checked = self.checked_at.as_deref().map(timestamp).transpose()?;
        let latest = self
            .latest_nonfuture_commit
            .as_deref()
            .map(timestamp)
            .transpose()?;
        let valid = match self.state {
            RecencyState::Pending => {
                checked.is_none()
                    && latest.is_none()
                    && !self.evidence_complete
                    && self.error.is_none()
            }
            RecencyState::Failed => {
                checked.is_some()
                    && latest.is_none()
                    && !self.evidence_complete
                    && self.error.is_some()
            }
            RecencyState::Recent | RecencyState::NoRecentCommit => checked.is_some_and(|checked| {
                self.evidence_complete
                    && self.error.is_none()
                    && latest.is_none_or(|latest| latest <= checked)
                    && is_recent(latest, checked) == (self.state == RecencyState::Recent)
            }),
        };
        if !valid {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Recency state disagrees with its evidence",
            ));
        }
        if let Some(error) = &self.error {
            error.validate()?;
        }
        Ok(())
    }
}

impl Diagnostic {
    fn from_error(error: &AppError) -> Self {
        Self {
            kind: classification(error),
            message: error.to_string(),
        }
    }

    fn validate(&self) -> Result<(), AppError> {
        if !matches!(
            self.kind,
            ss_ai_runtime::ErrorKind::InvalidInput
                | ss_ai_runtime::ErrorKind::InvalidState
                | ss_ai_runtime::ErrorKind::Authentication
                | ss_ai_runtime::ErrorKind::PermissionDenied
                | ss_ai_runtime::ErrorKind::ValidationRefusal
                | ss_ai_runtime::ErrorKind::Service
                | ss_ai_runtime::ErrorKind::AmbiguousWrite
                | ss_ai_runtime::ErrorKind::StaleEvidence
                | ss_ai_runtime::ErrorKind::RetryExhausted
                | ss_ai_runtime::ErrorKind::PublicationTimeout
                | ss_ai_runtime::ErrorKind::ScopeChanged
                | ss_ai_runtime::ErrorKind::RateLimited
                | ss_ai_runtime::ErrorKind::Contention
                | ss_ai_runtime::ErrorKind::Io
        ) || self.message.trim().is_empty()
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Invalid discovery diagnostic",
            ));
        }
        Ok(())
    }
}

/// Input ownership remains separate from the persisted record's provider evidence.
pub(crate) struct DiscoveryInput<'a> {
    pub(crate) repository: &'a Target,
    pub(crate) state_path: &'a Path,
    pub(crate) policy_path: &'a Path,
    pub(crate) tenant: Option<&'a str>,
    pub(crate) dry_run: bool,
    pub(crate) limit: NonZeroUsize,
}

/// Initializes or resumes only pending reads; it has no remote write operation.
pub(crate) fn discover(
    api: &mut Api<'_>,
    clock: &dyn Clock,
    input: &DiscoveryInput<'_>,
) -> Result<Value, AppError> {
    if !input.policy_path.is_absolute() || !input.state_path.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Policy and state paths must be absolute",
        ));
    }
    let policy = read_bytes(input.policy_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Significance policy is missing",
        )
    })?;
    let policy = String::from_utf8(policy).map_err(|error| {
        crate::error::caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Significance policy must be UTF-8".to_owned(),
            error,
        )
    })?;
    if policy.trim().is_empty() || input.policy_path.to_str().is_none() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Supply a nonempty policy at a UTF-8 path",
        ));
    }
    let identity = api.identity()?;
    let account = identity.id.as_deref().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::Authentication,
            "No stable account ID",
        )
    })?;
    let repository = api
        .transport
        .request(&input.repository.repository_api(), "GET", None)?;
    let repository_id = identifier(field(&repository, "id")?)?;
    let journal = FileJournal::open(input.state_path, clock)?;
    let mut run = if let Some(run) = DiscoveryRecord::load(&journal)? {
        if run.repository_url != input.repository.web_url
            || run.repository_id != repository_id
            || run.platform != identity.platform
            || run.account_id != account
            || run.dry_run != input.dry_run
            || run.tenant.as_deref() != input.tenant
            || run.policy.sha256 != digest(policy.as_bytes())
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Discovery repository, identity, policy, tenant, or mode changed",
            ));
        }
        if run.state == RunState::Failed {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Failed discovery requires a fresh run",
            ));
        }
        run
    } else {
        DiscoveryRecord {
            schema_version: RUN_SCHEMA,
            run_id: Uuid::new_v4().to_string(),
            repository_url: input.repository.web_url.clone(),
            repository_id,
            platform: identity.platform,
            account_id: account.to_owned(),
            utility_version: env!("CARGO_PKG_VERSION").to_owned(),
            tenant: input.tenant.map(str::to_owned),
            policy: Policy {
                source_path: input
                    .policy_path
                    .to_str()
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Policy path must be UTF-8",
                        )
                    })?
                    .to_owned(),
                sha256: digest(policy.as_bytes()),
                content: policy,
            },
            dry_run: input.dry_run,
            assessment_budget_enabled: true,
            enumeration_complete: false,
            state: RunState::Enumerating,
            inventory: Vec::new(),
            error: None,
            error_pull_request_id: None,
        }
    };
    run.save(&journal)?;
    if !run.enumeration_complete {
        match metadata(api, input.repository, &identity) {
            Ok(inventory) => {
                run.inventory = inventory;
                run.enumeration_complete = true;
                run.state = if run.inventory.is_empty() {
                    RunState::Complete
                } else {
                    RunState::Processing
                };
                run.save(&journal)?;
            }
            Err(error) => {
                run.state = RunState::Failed;
                run.error = Some(Diagnostic::from_error(&error));
                run.save(&journal)?;
                return Err(error);
            }
        }
    }
    for index in 0..run.inventory.len() {
        let entry = run.inventory.get_mut(index).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Inventory changed during scan",
            )
        })?;
        if entry.recency.state != RecencyState::Pending {
            continue;
        }
        let now = clock.now();
        let target = input.repository.candidate(entry.pull_request_id);
        match api.commit_recency(&target, now) {
            Ok((latest, recent)) => {
                entry.recency = Recency {
                    state: if recent {
                        RecencyState::Recent
                    } else {
                        RecencyState::NoRecentCommit
                    },
                    checked_at: Some(utc(now)),
                    latest_nonfuture_commit: latest.map(utc),
                    evidence_complete: true,
                    error: None,
                };
            }
            Err(error) => {
                let diagnostic = Diagnostic::from_error(&error);
                let scope_failure = matches!(
                    diagnostic.kind,
                    ss_ai_runtime::ErrorKind::Authentication
                        | ss_ai_runtime::ErrorKind::PermissionDenied
                        | ss_ai_runtime::ErrorKind::ValidationRefusal
                );
                entry.recency = Recency {
                    state: RecencyState::Failed,
                    checked_at: Some(utc(now)),
                    latest_nonfuture_commit: None,
                    evidence_complete: false,
                    error: Some(diagnostic),
                };
                if scope_failure {
                    run.state = RunState::Failed;
                    run.error = Some(Diagnostic::from_error(&error));
                    run.save(&journal)?;
                    return Err(error);
                }
            }
        }
        // Save each completed read so interruption never turns missing work into exclusion.
        finish_state(&mut run);
        run.save(&journal)?;
    }
    run.summary(0, input.limit, input.state_path, clock)
}

/// Reads the persisted repository target and optional Azure tenant from a run journal.
pub(crate) fn run_scope(
    path: &Path,
    clock: &dyn Clock,
) -> Result<(Target, Option<String>), AppError> {
    if !path.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Operation requires an absolute state path",
        ));
    }
    let journal = FileJournal::open_existing_parent(path, clock)?;
    let run = DiscoveryRecord::load(&journal)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Discovery record is missing",
        )
    })?;
    let repository = Target::repository(&run.repository_url)?;
    Ok((repository, run.tenant))
}

/// Captures candidates, or refreshes clean stale assessment attempts.
pub(crate) fn inspect(
    api: &mut Api<'_>,
    clock: &dyn Clock,
    repository: &Target,
    path: &Path,
    tenant: Option<&str>,
    number: NonZeroU32,
    recovery_directory: Option<&Path>,
) -> Result<Value, AppError> {
    if !path.is_absolute() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Inspection requires an absolute state path",
        ));
    }
    // Review notice recovery locks its record before the run.
    let scope = if recovery_directory.is_some() {
        let journal = FileJournal::open_existing_parent(path, clock)?;
        let run = DiscoveryRecord::load(&journal)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Discovery record is missing",
            )
        })?;
        Some(run.publication_scope(number))
    } else {
        None
    };
    let notices = recovery_directory
        .zip(scope.as_ref())
        .map(|(directory, scope)| {
            let notices = review_notice::Store::open(repository.platform, directory, scope, clock)?;
            notices.ensure_resolved()?;
            Ok::<_, AppError>(notices)
        })
        .transpose()?;
    let journal = FileJournal::open_existing_parent(path, clock)?;
    let mut run = DiscoveryRecord::load(&journal)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Discovery record is missing",
        )
    })?;
    if run.repository_url != repository.web_url
        || run.tenant.as_deref() != tenant
        || !run.enumeration_complete
        || run.state == RunState::Failed
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Inspection scope or discovery state changed",
        ));
    }
    let index = run
        .inventory
        .iter()
        .position(|entry| entry.pull_request_id == number)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "PR is not in the complete discovery inventory",
            )
        })?;
    let entry = run.inventory.get(index).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Missing inventory entry",
        )
    })?;
    if entry.draft || entry.recency.state != RecencyState::Recent {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Only recent nondraft PRs may collect approval evidence",
        ));
    }
    let policy = read_bytes(Path::new(&run.policy.source_path), clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Captured significance policy is missing",
        )
    })?;
    if digest(&policy) != run.policy.sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Significance policy changed; start a fresh run",
        ));
    }
    let entry = run
        .inventory
        .get(index)
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Inventory changed"))?;
    let identity = api.identity()?;
    let current_repository = api
        .transport
        .request(&repository.repository_api(), "GET", None)?;
    if identity.id.as_deref() != Some(&run.account_id)
        || identifier(field(&current_repository, "id")?)? != run.repository_id
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Inspection identity or repository changed",
        ));
    }
    if let Some(notices) = &notices {
        if scope.as_ref() != Some(&run.publication_scope(number)) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Refresh scope changed",
            ));
        }
        let operation_run_id = entry.operation_run_id(&run.run_id);
        if notices.has_attempt(operation_run_id)
            || entry
                .publication
                .as_ref()
                .is_some_and(|receipt| receipt.outcome != Outcome::StaleDuringExecution)
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "A completed publication cannot refresh its assessment; start a fresh run",
            ));
        }
        if !entry.stale() && entry.recovery.error.is_none() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Only stale evidence permits refresh",
            ));
        }
        let entry = run
            .inventory
            .get_mut(index)
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Inventory changed"))?;
        if entry.recovery.attempt_ids.len() == STALE_RECOVERY_LIMIT {
            entry.recovery.error = Some(Diagnostic {
                kind: ss_ai_runtime::ErrorKind::RetryExhausted,
                message: "Stale-evidence recovery exhausted; evidence kept changing after the permitted fresh attempts".to_owned(),
            });
            finish_state(&mut run);
            run.save(&journal)?;
            return Err(fail(
                ss_ai_runtime::ErrorKind::RetryExhausted,
                "Stale-evidence recovery exhausted; no remote effect was retried",
            ));
        }
        if let Some(budget) = entry.assessment_budget.as_mut() {
            let status = budget.pause(clock.now().as_millisecond());
            if status != BudgetStatus::Available {
                finish_state(&mut run);
                run.save(&journal)?;
                return Err(match status {
                    BudgetStatus::Exhausted => fail(
                        ss_ai_runtime::ErrorKind::BudgetExceeded,
                        "Assessment budget exhausted before stale recovery",
                    ),
                    BudgetStatus::ClockMovedBackwards => fail(
                        ss_ai_runtime::ErrorKind::BudgetExceeded,
                        "Clock moved backwards before stale recovery",
                    ),
                    BudgetStatus::Available => fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Available pause status entered stale-recovery failure handling",
                    ),
                });
            }
        }
        entry.recovery.attempt_ids.push(Uuid::new_v4().to_string());
        entry.recovery.stale = None;
        entry.inspection = None;
        entry.assessment = None;
        entry.focus_area_batches = None;
        entry.execution_error = None;
        entry.publication = None;
        entry.review_notice = None;
        // Persist the consumed budget before reacquisition, including interrupted captures.
        finish_state(&mut run);
        run.save(&journal)?;
    }
    let entry = run
        .inventory
        .get(index)
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Inventory changed"))?;
    if entry.inspection.is_none() {
        let observation = Evidence::capture(api, &repository.candidate(number));
        let captured_at = utc(clock.now());
        let observation = observation.and_then(|evidence| {
            if api.identity()?.id.as_deref() != Some(&run.account_id) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Authentication,
                    "Authenticated account changed during inspection",
                ));
            }
            let decision = evidence.decide(
                run.platform,
                &run.account_id,
                &run.repository_id,
                number.get(),
                timestamp(&captured_at)?,
            )?;
            let snapshot_digest = snapshot_digest(
                &evidence,
                &captured_at,
                entry.recovery.attempt_ids.last().map(String::as_str),
            )?;
            Ok((evidence, decision, snapshot_digest))
        });
        if matches!(&observation, Ok((_, Decision::Ineligible { reason }, _)) if reason == "draft")
        {
            // A PR can become a draft after enumeration; do not retain its captured evidence.
            return run.remove_draft(number, path, clock, &journal);
        }
        let mut scope_error = None;
        let inspection = match observation {
            Ok((evidence, decision, snapshot_digest)) => Inspection {
                captured_at,
                evidence: Some(evidence),
                decision: Some(decision),
                snapshot_digest: Some(snapshot_digest),
                error: None,
            },
            Err(error) => {
                let diagnostic = Diagnostic::from_error(&error);
                if matches!(
                    diagnostic.kind,
                    ss_ai_runtime::ErrorKind::Authentication
                        | ss_ai_runtime::ErrorKind::PermissionDenied
                        | ss_ai_runtime::ErrorKind::ValidationRefusal
                ) {
                    run.state = RunState::Failed;
                    run.error = Some(Diagnostic::from_error(&error));
                    scope_error = Some(error);
                }
                Inspection {
                    captured_at,
                    evidence: None,
                    decision: None,
                    snapshot_digest: None,
                    error: Some(diagnostic),
                }
            }
        };
        run.inventory
            .get_mut(index)
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Inventory changed"))?
            .inspection = Some(inspection);
        if run.state != RunState::Failed {
            finish_state(&mut run);
        }
        run.save(&journal)?;
        if let Some(error) = scope_error {
            return Err(error);
        }
    }
    run.summary(
        number.get().saturating_sub(1),
        NonZeroUsize::MIN,
        path,
        clock,
    )
}

/// Attempt identity separates recaptures even when evidence and timestamps match.
fn snapshot_digest(
    evidence: &Evidence,
    captured_at: &str,
    attempt_id: Option<&str>,
) -> Result<String, AppError> {
    let mut document = if let Some(attempt_id) = attempt_id {
        json!({ "capturedAt": captured_at, "evidence": evidence, "attemptId": attempt_id })
    } else {
        json!({ "capturedAt": captured_at, "evidence": evidence })
    };
    // Snapshot envelopes are dynamic JSON; their bytes use sorted object keys
    // independently of the insertion-order support needed by context captures.
    document.sort_all_objects();
    Ok(digest(&serde_json::to_vec(&document)?))
}

/// Reads bounded persisted results without credentials or provider requests.
pub(crate) fn results(
    path: &Path,
    clock: &dyn Clock,
    after: u32,
    limit: NonZeroUsize,
) -> Result<Value, AppError> {
    let journal = FileJournal::open_existing_parent(path, clock)?;
    let run = DiscoveryRecord::load(&journal)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Discovery record is missing",
        )
    })?;
    run.summary(after, limit, path, clock)
}

/// Classification follows the complete inventory, not whether the current page is empty.
fn finish_state(run: &mut DiscoveryRecord) {
    run.state = if run
        .inventory
        .iter()
        .any(|entry| entry.recency.state == RecencyState::Pending)
    {
        RunState::Processing
    } else if run.inventory.iter().any(Entry::failed) {
        RunState::Partial
    } else if run
        .inventory
        .iter()
        .any(|entry| entry.candidate(run.dry_run))
    {
        RunState::Processing
    } else {
        RunState::Complete
    };
}

/// Persist consumption before work so interruption cannot renew its limits.
fn assessment_budget_step(
    run: &mut DiscoveryRecord,
    index: usize,
    clock: &dyn Clock,
    journal: &FileJournal<'_>,
    phase: BudgetPhase,
) -> Result<i64, AppError> {
    assessment_budget_step_at(run, index, journal, phase, clock.now().as_millisecond())
}

/// Applies a durable budget transition at the journal-lock observation instant.
fn assessment_budget_step_at(
    run: &mut DiscoveryRecord,
    index: usize,
    journal: &FileJournal<'_>,
    phase: BudgetPhase,
    now: i64,
) -> Result<i64, AppError> {
    let entry = run.inventory.get_mut(index).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Missing assessment budget owner",
        )
    })?;
    if matches!(phase, BudgetPhase::StartExamination) && entry.assessment_budget.is_none() {
        entry.assessment_budget = Some(AssessmentBudget::new(now));
    }
    let budget = entry.assessment_budget.as_mut().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Missing assessment budget",
        )
    })?;
    let status = match phase {
        BudgetPhase::StartExamination => budget.resume(now),
        BudgetPhase::BeginWork => budget.begin_work(now),
        BudgetPhase::FinishWork => budget.finish_work(now),
        BudgetPhase::Publish => budget.before_publication(now),
    };
    if run.state != RunState::Failed {
        finish_state(run);
    }
    if !matches!(phase, BudgetPhase::FinishWork) || status != BudgetStatus::Available {
        run.save(journal)?;
    }
    match status {
        BudgetStatus::Available => Ok(now),
        BudgetStatus::Exhausted => Err(fail(
            ss_ai_runtime::ErrorKind::BudgetExceeded,
            "Assessment budget exhausted; retain incomplete work without approval or notice",
        )),
        BudgetStatus::ClockMovedBackwards => Err(fail(
            ss_ai_runtime::ErrorKind::BudgetExceeded,
            "Clock moved backwards during assessment; elapsed time cannot be established",
        )),
    }
}

/// Accepts completed batches only at the earliest unaccepted queue position.
fn accept_ready_focus_area_batches(
    assessment: &mut Assessment,
    dispatch: &mut focus_areas::FocusAreaBatchDispatch,
    policy: &str,
    discussion: &str,
) -> Result<bool, AppError> {
    let mut short_circuited = false;
    while let Some(index) = dispatch
        .batches
        .iter()
        .position(|batch| batch.accepted.is_none())
    {
        let batch = dispatch.batches.get_mut(index).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Missing focus-area batch",
            )
        })?;
        let Some(attempt) = batch.attempts.last() else {
            break;
        };
        if attempt.state != focus_areas::FocusAreaBatchAttemptState::Completed {
            break;
        }
        let verdict = attempt.verdict.clone().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Completed focus-area attempt omitted its verdict",
            )
        })?;
        let accepted_before = assessment.recorded_focus_area_count();
        let result = assessment
            .record_focus_area_batch(&verdict, policy, discussion)
            .map_err(AppError::from)?;
        let accepted_count = assessment
            .recorded_focus_area_count()
            .saturating_sub(accepted_before);
        batch.accepted = Some(focus_areas::FocusAreaBatchAccepted::Verdict);
        batch.accepted_focus_area_ids = batch
            .focus_areas
            .iter()
            .take(accepted_count)
            .map(|area| area.focus_area_id.clone())
            .collect();
        batch.short_circuited_focus_area_ids = batch
            .focus_areas
            .iter()
            .skip(accepted_count)
            .map(|area| area.focus_area_id.clone())
            .collect();
        short_circuited = result
            .get("shortCircuited")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if short_circuited {
            for later in dispatch.batches.iter_mut().skip(index.saturating_add(1)) {
                if later.accepted.is_none() {
                    later.accepted = Some(focus_areas::FocusAreaBatchAccepted::ShortCircuited);
                    later.short_circuited_focus_area_ids = later
                        .focus_areas
                        .iter()
                        .map(|area| area.focus_area_id.clone())
                        .collect();
                }
                if let Some(attempt) = later.attempts.last_mut()
                    && matches!(
                        attempt.state,
                        focus_areas::FocusAreaBatchAttemptState::Dispatching
                            | focus_areas::FocusAreaBatchAttemptState::Active
                            | focus_areas::FocusAreaBatchAttemptState::Uncertain
                            | focus_areas::FocusAreaBatchAttemptState::Completed
                            | focus_areas::FocusAreaBatchAttemptState::Pending
                    )
                {
                    attempt.state = focus_areas::FocusAreaBatchAttemptState::ShortCircuited;
                }
            }
            break;
        }
    }
    Ok(short_circuited)
}

/// Projects queue, concurrency, and timer state without another journal round trip.
fn focus_area_progress(
    assessment: &Assessment,
    dispatch: &focus_areas::FocusAreaBatchDispatch,
    budget: &AssessmentBudget,
    run_dry: bool,
) -> Value {
    let accepted_focus_areas = assessment.recorded_focus_area_count();
    let remaining_focus_areas = if assessment.digest.is_some() {
        0
    } else {
        assessment
            .focus_area_count()
            .saturating_sub(accepted_focus_areas)
    };
    let next_batch_id = dispatch
        .batches
        .iter()
        .find(|batch| batch.accepted.is_none())
        .map(|batch| batch.batch_id.as_str());
    json!({
        "checkedFocusAreas": accepted_focus_areas,
        "remainingFocusAreas": remaining_focus_areas,
        "nextBatchId": next_batch_id,
        "pendingBatches": dispatch.batches.iter().filter(|batch| batch.accepted.is_none()).count(),
        "acceptedBatches": dispatch.batches.iter().filter(|batch| batch.accepted == Some(focus_areas::FocusAreaBatchAccepted::Verdict)).count(),
        "shortCircuitedBatches": dispatch.batches.iter().filter(|batch| batch.accepted == Some(focus_areas::FocusAreaBatchAccepted::ShortCircuited)).count(),
        "activeBatches": dispatch.live_attempt_count(),
        "remainingBudgetMs": budget.remaining_budget_ms(),
        "status": if assessment.digest.is_some() { "complete" } else { assessment.status(run_dry) }
    })
}

/// Locates a persisted batch by its stable coordinator identifier.
fn focus_area_batch_mut<'a>(
    dispatch: &'a mut focus_areas::FocusAreaBatchDispatch,
    batch_id: &str,
) -> Result<&'a mut focus_areas::FocusAreaBatchRecord, AppError> {
    dispatch
        .batches
        .iter_mut()
        .find(|batch| batch.batch_id == batch_id)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Unknown focus-area batch: {batch_id}"),
            )
        })
}

/// Reconciliation of an attempted effect never uses the new-publication phase.
#[derive(Clone, Copy)]
enum BudgetPhase {
    StartExamination,
    BeginWork,
    FinishWork,
    Publish,
}

/// Maps complete command intent to the persisted cumulative phase counter.
fn phase_timing_kind(action: &WorkAction) -> PhaseTimingKind {
    match action {
        WorkAction::Prepare { .. } => PhaseTimingKind::Preparation,
        WorkAction::StartWorker { .. }
        | WorkAction::AdvanceFocusAreas { .. }
        | WorkAction::ReconcileFocusAreaBatch { .. } => PhaseTimingKind::Reservation,
        WorkAction::ReadOnly(_)
        | WorkAction::ReadFocusAreaBatch { .. }
        | WorkAction::ReadSelfAuthoredRequests { .. }
        | WorkAction::ReadUnits { .. }
        | WorkAction::Read { .. }
        | WorkAction::ReadBatch { .. }
        | WorkAction::ReadNext { .. }
        | WorkAction::SourceContext { .. }
        | WorkAction::SourceContextBatch { .. }
        | WorkAction::View { .. }
        | WorkAction::Units { .. }
        | WorkAction::UnitReadPlan { .. }
        | WorkAction::Checks { .. } => PhaseTimingKind::EvidenceRead,
        WorkAction::RecordFocusAreaBatch { .. }
        | WorkAction::Conclude { .. }
        | WorkAction::Synthesize { .. }
        | WorkAction::JudgeBatch { .. }
        | WorkAction::Judge { .. }
        | WorkAction::Complete
        | WorkAction::CompletePartial { .. } => PhaseTimingKind::VerdictStorage,
        WorkAction::Note { .. } | WorkAction::Resolve { .. } | WorkAction::Checkpoint => {
            PhaseTimingKind::DiscussionProjection
        }
    }
}

/// Records one operation while retaining journal-lock ownership for timing authority.
fn finish_assessment_phase(
    run: &mut DiscoveryRecord,
    index: usize,
    journal: &FileJournal<'_>,
    clock: &dyn Clock,
    operation_start_ms: i64,
    lock_enter_ms: i64,
    phase: PhaseTimingKind,
) -> Result<(), AppError> {
    let lock_exit_ms = clock.now().as_millisecond();
    let budget = run
        .inventory
        .get_mut(index)
        .and_then(|entry| entry.assessment_budget.as_mut())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Missing assessment budget",
            )
        })?;
    let status = budget.finish_phase(
        operation_start_ms,
        lock_exit_ms,
        lock_enter_ms,
        lock_exit_ms,
        phase,
    );
    if status != BudgetStatus::Available {
        finish_state(run);
        run.save(journal)?;
    }
    match status {
        BudgetStatus::Available => Ok(()),
        BudgetStatus::Exhausted => Err(fail(
            ss_ai_runtime::ErrorKind::BudgetExceeded,
            "Assessment budget exhausted; retain incomplete work without approval or notice",
        )),
        BudgetStatus::ClockMovedBackwards => Err(fail(
            ss_ai_runtime::ErrorKind::BudgetExceeded,
            "Clock moved backwards during assessment; elapsed time cannot be established",
        )),
    }
}

/// Lock-free read-only evidence and scheduling queries that never mutate assessment receipts.
pub(crate) enum ReadOnlyWorkAction {
    FocusAreas {
        after: usize,
        limit: NonZeroUsize,
        pending_only: bool,
    },
    ReadFocusArea {
        focus_area_id: String,
        offset: usize,
        limit: NonZeroUsize,
    },
    ReadChangeEvidence {
        changes: Vec<String>,
        offset: usize,
        limit: NonZeroUsize,
    },
    ReadSourceRange {
        change_id: String,
        side: SourceSide,
        start_line: NonZeroUsize,
        line_count: NonZeroUsize,
        offset: usize,
        limit: NonZeroUsize,
    },
}

/// Every mutation is a whole journal transaction; agents never assemble records.
pub(crate) enum WorkAction {
    Prepare {
        focus_areas_session: PathBuf,
    },
    AdvanceFocusAreas {
        skill_root: PathBuf,
        executable: PathBuf,
        max_concurrent: NonZeroUsize,
    },
    ReadFocusAreaBatch {
        snapshot_digest: String,
        batch_id: String,
        attempt_id: String,
        assignment_digest: String,
        offset: usize,
        limit: NonZeroUsize,
    },
    ReadSelfAuthoredRequests {
        attempt_id: Option<String>,
        snapshot_digest: Option<String>,
        batch_id: Option<String>,
        assignment_digest: Option<String>,
        offset: usize,
        limit: NonZeroUsize,
    },
    ReconcileFocusAreaBatch {
        snapshot_digest: String,
        batch_id: String,
        attempt_id: String,
        assignment_digest: String,
        outcome: focus_areas::FocusAreaBatchReconcileOutcome,
    },
    StartWorker {
        focus_area_subtask: bool,
        focus_area_id: Option<String>,
    },
    ReadOnly(ReadOnlyWorkAction),
    RecordFocusAreaBatch {
        batch_id: String,
        attempt_id: String,
        assignment_digest: String,
        verdict: FocusAreaBatchVerdictInput,
    },
    View {
        after: usize,
        limit: NonZeroUsize,
        compact: bool,
    },
    Units {
        reference: Option<String>,
        after: usize,
        limit: NonZeroUsize,
        compact: bool,
    },
    UnitReadPlan {
        reference: String,
        after: usize,
        limit: NonZeroUsize,
    },
    ReadUnits {
        reference: String,
        after: usize,
        count: NonZeroUsize,
        read_token: String,
    },
    Checks {
        after: usize,
        limit: NonZeroUsize,
    },
    Note {
        id: String,
        note: Note,
        previous_digest: Option<String>,
    },
    Resolve {
        id: String,
        judgment: Judgment,
        previous_digest: Option<String>,
    },
    Checkpoint,
    Read {
        reference: String,
        offset: usize,
        limit: NonZeroUsize,
    },
    ReadBatch {
        request: BatchReadRequest,
    },
    ReadNext {
        read_token: String,
        changes: Vec<String>,
    },
    Conclude {
        request: GroupedConclusions,
    },
    Synthesize {
        synthesis: FinalSynthesis,
    },
    JudgeBatch {
        request: BatchJudgmentRequest,
    },
    SourceContext {
        request: ContextRequest,
        limit: NonZeroUsize,
    },
    SourceContextBatch {
        requests: Vec<ContextRequest>,
    },
    Judge {
        id: String,
        judgment: Judgment,
        previous_digest: Option<String>,
    },
    Complete,
    CompletePartial {
        change_id: String,
        rationale: String,
    },
}

/// Publication binds the persisted run scope and active snapshot to one PR.
pub(crate) struct PublishInput<'a> {
    pub(crate) path: &'a Path,
    pub(crate) number: NonZeroU32,
    pub(crate) repository: &'a Target,
    pub(crate) attribution: &'a str,
    pub(crate) directory: &'a Path,
    pub(crate) tenant: Option<&'a str>,
}

/// Publishes once after validating the completed assessment and current evidence.
pub(crate) fn publish(
    api: &mut Api<'_>,
    clock: &dyn Clock,
    input: &PublishInput<'_>,
) -> Result<Value, AppError> {
    if input.attribution.trim().is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Publication requires attribution",
        ));
    }
    let journal = FileJournal::open_existing_parent(input.path, clock)?;
    let mut run = DiscoveryRecord::load(&journal)?
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Missing run"))?;
    let scope = run.publication_scope(input.number);
    let operation_run_id = run.operation_run_id(input.number)?.to_owned();
    if run.repository_url != input.repository.web_url
        || run.tenant.as_deref() != input.tenant
        || run.dry_run
        || run.state == RunState::Failed
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication scope changed or this run cannot publish",
        ));
    }
    // DiscoveryRecord::load already validated the receipt's scope, assessment, inspection, and inputs.
    if run
        .inventory
        .iter()
        .any(|entry| entry.pull_request_id == input.number && entry.publication.is_some())
    {
        return run.summary(
            input.number.get().saturating_sub(1),
            NonZeroUsize::MIN,
            input.path,
            clock,
        );
    }
    let policy = read_bytes(Path::new(&run.policy.source_path), clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Captured significance policy is missing",
        )
    })?;
    if digest(&policy) != run.policy.sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Policy changed; publication requires a new assessment",
        ));
    }
    let index = run
        .inventory
        .iter()
        .position(|entry| entry.pull_request_id == input.number)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unknown publication PR",
            )
        })?;
    assessment_budget_step(&mut run, index, clock, &journal, BudgetPhase::Publish)?;
    let assessment = {
        let entry = run.inventory.get(index).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unknown publication PR",
            )
        })?;
        let (_, evidence) = entry.assessment_inputs()?;
        let discussion = discussion::render(evidence, &run.account_id)?;
        run.load_assessment(entry, input.path, clock, &discussion)?
    };
    let entry = run
        .inventory
        .iter_mut()
        .find(|entry| entry.pull_request_id == input.number)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unknown publication PR",
            )
        })?;
    let effect_deadline = entry
        .assessment_budget
        .as_ref()
        .map(|budget| budget.effect_deadline(clock.now().as_millisecond()))
        .transpose()?;
    let (_snapshot, evidence) = entry.assessment_inputs()?;
    if assessment.status(false) != "readyToReapprove"
        || entry.execution_error.is_some()
        || entry.recovery.error.is_some()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Publication requires the exact completed insignificant assessment",
        ));
    }
    let Some(Decision::AssessmentRequired { anchor, .. }) = entry.decision() else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "No provider approval baseline",
        ));
    };
    let target = input.repository.candidate(input.number);
    let result = publication::publish(
        api,
        &target,
        clock,
        &scope,
        &publication::Input {
            run_id: &operation_run_id,
            assessment_digest: assessment.digest.as_deref().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Missing assessment digest",
                )
            })?,
            policy_digest: &run.policy.sha256,
            evidence,
            anchor,
            source_commit: &assessment.inventory.new_commit,
            target_projection: assessment.inventory.target_projection.as_ref(),
            attribution: input.attribution,
            explanation: assessment.explanation()?,
            effect_deadline,
        },
    );
    match result {
        Ok(receipt) => {
            if receipt
                .error
                .as_ref()
                .is_some_and(|error| error.kind == ss_ai_runtime::ErrorKind::Draft)
            {
                return run.remove_draft(input.number, input.path, clock, &journal);
            }
            let fatal = receipt
                .error
                .as_ref()
                .filter(|error| {
                    matches!(
                        error.kind,
                        ss_ai_runtime::ErrorKind::AmbiguousWrite
                            | ss_ai_runtime::ErrorKind::Authentication
                            | ss_ai_runtime::ErrorKind::PermissionDenied
                            | ss_ai_runtime::ErrorKind::ValidationRefusal
                            | ss_ai_runtime::ErrorKind::ScopeChanged
                    )
                })
                .map(|error| Diagnostic {
                    kind: error.kind,
                    message: error.message.clone(),
                });
            entry.publication = Some(receipt);
            run.error = fatal;
            run.error_pull_request_id = run.error.as_ref().map(|_| input.number);
            if run.error.is_some() {
                run.state = RunState::Failed;
            } else {
                finish_state(&mut run);
            }
        }
        Err(error) => {
            let kind = classification(&error);
            if kind == ss_ai_runtime::ErrorKind::Draft {
                return run.remove_draft(input.number, input.path, clock, &journal);
            }
            let diagnostic = Diagnostic::from_error(&error);
            if kind == ss_ai_runtime::ErrorKind::StaleEvidence {
                entry.execution_error = Some(diagnostic);
                finish_state(&mut run);
            } else {
                run.state = RunState::Failed;
                run.error = Some(diagnostic);
                run.error_pull_request_id = Some(input.number);
            }
            run.save(&journal)?;
            return Err(error);
        }
    }
    run.save(&journal)?;
    run.summary(
        input.number.get().saturating_sub(1),
        NonZeroUsize::MIN,
        input.path,
        clock,
    )
}

/// Publishes a completed nonqualifying judgment under the host-before-run lock order.
pub(crate) fn notify(
    api: &mut Api<'_>,
    clock: &dyn Clock,
    input: &PublishInput<'_>,
) -> Result<Value, AppError> {
    if input.attribution.trim().is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Needs-review publication requires attribution",
        ));
    }
    let (scope, run_id) = {
        let journal = FileJournal::open_existing_parent(input.path, clock)?;
        let run = DiscoveryRecord::load(&journal)?
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Missing run"))?;
        if run.dry_run {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Dry runs cannot publish needs-review comments",
            ));
        }
        (run.publication_scope(input.number), run.run_id)
    };
    let mut notices =
        review_notice::Store::open(input.repository.platform, input.directory, &scope, clock)?;
    let journal = FileJournal::open_existing_parent(input.path, clock)?;
    let mut run = DiscoveryRecord::load(&journal)?
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Missing run"))?;
    let operation_run_id = run.operation_run_id(input.number)?.to_owned();
    if run.run_id != run_id
        || run.dry_run
        || run.publication_scope(input.number) != scope
        || run.repository_url != input.repository.web_url
        || run.tenant.as_deref() != input.tenant
        || run.state == RunState::Failed
            && (run.error_pull_request_id != Some(input.number)
                || run.error.as_ref().is_none_or(|error| {
                    error.kind != ss_ai_runtime::ErrorKind::AmbiguousWrite
                        || !notices.has_attempt(&operation_run_id)
                }))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Needs-review publication scope changed",
        ));
    }
    if !notices.has_attempt(&operation_run_id) {
        let policy = read_bytes(Path::new(&run.policy.source_path), clock)?.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Captured significance policy is missing",
            )
        })?;
        if digest(&policy) != run.policy.sha256 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Policy changed; notice publication requires a new assessment",
            ));
        }
        let index = run
            .inventory
            .iter()
            .position(|entry| entry.pull_request_id == input.number)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Unknown needs-review PR",
                )
            })?;
        assessment_budget_step(&mut run, index, clock, &journal, BudgetPhase::Publish)?;
    }
    let assessment = {
        let entry = run
            .inventory
            .iter()
            .find(|entry| entry.pull_request_id == input.number)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Unknown needs-review PR",
                )
            })?;
        let (_, evidence) = entry.assessment_inputs()?;
        let discussion = discussion::render(evidence, &run.account_id)?;
        run.load_assessment(entry, input.path, clock, &discussion)?
    };
    let entry = run
        .inventory
        .iter_mut()
        .find(|entry| entry.pull_request_id == input.number)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unknown needs-review PR",
            )
        })?;
    let effect_deadline = entry
        .assessment_budget
        .as_ref()
        .map(|budget| budget.effect_deadline(clock.now().as_millisecond()))
        .transpose()?;
    let (_snapshot, evidence) = entry.assessment_inputs()?;
    let uncertain = assessment.status(false) == "failed";
    if !assessment.needs_review()
        || entry.recovery.stale.is_some()
        || entry.recovery.error.is_some()
        || entry.execution_error.is_some() && !uncertain
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Needs-review publication requires the completed nonqualifying assessment",
        ));
    }
    let Some(Decision::AssessmentRequired { anchor, .. }) = entry.decision() else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Missing provider-selected approval baseline",
        ));
    };
    let result = notices.publish(
        api,
        &input.repository.candidate(input.number),
        clock,
        &publication::Input {
            run_id: &operation_run_id,
            assessment_digest: assessment.digest.as_deref().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Missing assessment digest",
                )
            })?,
            policy_digest: &run.policy.sha256,
            evidence,
            anchor,
            source_commit: &assessment.inventory.new_commit,
            target_projection: assessment.inventory.target_projection.as_ref(),
            attribution: input.attribution,
            explanation: &assessment.refusal_explanation()?,
            effect_deadline,
        },
    );
    match result {
        Ok(notice) => {
            entry.review_notice = Some(notice);
            if !uncertain {
                entry.execution_error = None;
            }
            run.error = None;
            run.error_pull_request_id = None;
            finish_state(&mut run);
        }
        Err(error) => {
            if classification(&error) == ss_ai_runtime::ErrorKind::Draft {
                if notices.has_attempt(&operation_run_id) {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::AmbiguousWrite,
                        "Draft exclusion cannot discard a possible remote effect",
                    ));
                }
                return run.remove_draft(input.number, input.path, clock, &journal);
            }
            let error = if notices.has_unresolved(&operation_run_id)
                || run.state == RunState::Failed
            {
                crate::error::caused_by(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    format!("Needs-review comment may exist and approval reset may be incomplete; retain the original notify invocation for reconciliation: {error}"),
                    error.into_std_error(),
                ).into()
            } else {
                error
            };
            let diagnostic = Diagnostic::from_error(&error);
            if matches!(
                diagnostic.kind,
                ss_ai_runtime::ErrorKind::AmbiguousWrite
                    | ss_ai_runtime::ErrorKind::Authentication
                    | ss_ai_runtime::ErrorKind::PermissionDenied
                    | ss_ai_runtime::ErrorKind::ValidationRefusal
            ) {
                run.error = Some(diagnostic);
                run.error_pull_request_id = Some(input.number);
                run.state = RunState::Failed;
            } else {
                if diagnostic.kind == ss_ai_runtime::ErrorKind::StaleEvidence {
                    // Preserve uncertainty separately so stale notification evidence remains actionable.
                    entry.recovery.stale = Some(Diagnostic::from_error(&error));
                }
                // Notification errors cannot replace a completed assessment's uncertainty.
                if !uncertain {
                    entry.execution_error = Some(diagnostic);
                }
                finish_state(&mut run);
            }
            run.save(&journal)?;
            return Err(error);
        }
    }
    run.save(&journal)?;
    run.summary(
        input.number.get().saturating_sub(1),
        NonZeroUsize::MIN,
        input.path,
        clock,
    )
}

/// Validates run state, captured policy, PR membership, snapshot, and recovery status,
/// returning the matching inventory index and rendered discussion for both read-only
/// and mutating work paths.
fn preflight_work(
    run: &DiscoveryRecord,
    number: NonZeroU32,
    clock: &dyn Clock,
) -> Result<(usize, String), AppError> {
    if run.state == RunState::Failed {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Failed run requires a new invocation",
        ));
    }
    let policy = read_bytes(Path::new(&run.policy.source_path), clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Captured significance policy is missing",
        )
    })?;
    if digest(&policy) != run.policy.sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Significance policy changed; start a fresh run",
        ));
    }
    let index = inventory_index(&run.inventory, number).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unknown assessment PR",
        )
    })?;
    let entry = run.inventory.get(index).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Missing assessment PR",
        )
    })?;
    let (_snapshot, evidence) = entry.assessment_inputs()?;
    if entry.execution_error.is_some()
        && entry
            .assessment
            .as_ref()
            .is_none_or(|assessment| assessment.state.digest.is_none())
        || entry.recovery.stale.is_some()
        || entry.recovery.error.is_some()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Snapshot changed or assessment preparation failed",
        ));
    }
    let discussion = discussion::render(evidence, &run.account_id)?;
    Ok((index, discussion))
}

/// Charges the durable command budget in a short transaction, releases the writer lock,
/// and serves immutable evidence or focus-area pages after that short transaction.
fn work_read_only(
    path: &Path,
    number: NonZeroU32,
    action: ReadOnlyWorkAction,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let operation_start_ms = clock.now().as_millisecond();
    // Charge workCommands in a short bounded transaction and drop the writer lock before
    // loading immutable evidence blobs so parallel subtasks do not serialize on I/O.
    // Completed assessments skip budget consumption so inspecting their immutable state
    // after completion cannot exhaust the budget or invalidate a finished result.
    let account_timing = {
        let journal = FileJournal::open_existing_parent(path, clock)?;
        let mut run = DiscoveryRecord::load(&journal)?
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Missing run"))?;
        let (index, _) = preflight_work(&run, number, clock)?;
        let already_complete = run
            .inventory
            .get(index)
            .and_then(|entry| entry.assessment.as_ref())
            .is_some_and(|assessment| assessment.state.digest.is_some());
        if !already_complete {
            assessment_budget_step(&mut run, index, clock, &journal, BudgetPhase::BeginWork)?;
            run.save(&journal)?;
        }
        !already_complete
    };

    let run = DiscoveryRecord::load_read_only(path, clock)?
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Missing run"))?;
    let (index, discussion) = preflight_work(&run, number, clock)?;
    let entry = run.inventory.get(index).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Missing assessment PR",
        )
    })?;
    let assessment = run.load_assessment(entry, path, clock, &discussion)?;
    let result = match action {
        ReadOnlyWorkAction::ReadChangeEvidence {
            changes,
            offset,
            limit,
        } => assessment
            .read_change_evidence(&changes, offset, limit.get())
            .map_err(Into::into),
        ReadOnlyWorkAction::ReadSourceRange {
            change_id,
            side,
            start_line,
            line_count,
            offset,
            limit,
        } => assessment
            .read_source_range(&change_id, side, start_line, line_count, offset, limit)
            .map_err(Into::into),
        ReadOnlyWorkAction::FocusAreas {
            after,
            limit,
            pending_only,
        } => assessment
            .focus_areas_page(after, limit.get().min(100), pending_only)
            .map_err(Into::into),
        ReadOnlyWorkAction::ReadFocusArea {
            focus_area_id,
            offset,
            limit,
        } => {
            let focus_area = assessment
                .focus_area_binding()
                .and_then(|binding| {
                    binding
                        .focus_areas
                        .iter()
                        .find(|focus_area| focus_area.focus_area_id == focus_area_id)
                })
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!("Unknown focus area: {focus_area_id}"),
                    )
                })?;
            focus_areas::read_focus_area(focus_area, offset, limit.get())
        }
    }?;
    if account_timing {
        let journal = FileJournal::open_existing_parent(path, clock)?;
        let lock_enter_ms = clock.now().as_millisecond();
        let mut run = DiscoveryRecord::load(&journal)?
            .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Missing run"))?;
        // A concurrent draft inspection or publication may remove another entry
        // while this read is lock-free. Resolve again by stable PR identity;
        // a removed read owner has no timing record left to update.
        let Some(index) = inventory_index(&run.inventory, number) else {
            return Ok(result);
        };
        finish_assessment_phase(
            &mut run,
            index,
            &journal,
            clock,
            operation_start_ms,
            lock_enter_ms,
            PhaseTimingKind::EvidenceRead,
        )?;
        run.save(&journal)?;
    }
    Ok(result)
}

/// Resolves an inventory position without retaining it across an unlocked interval.
fn inventory_index(inventory: &[Entry], number: NonZeroU32) -> Option<usize> {
    inventory
        .iter()
        .position(|entry| entry.pull_request_id == number)
}

/// Reads and updates one immutable-snapshot assessment without provider writes.
#[expect(
    clippy::cognitive_complexity,
    reason = "This transaction coordinates one exhaustive closed action state machine under the journal lock"
)]
pub(crate) fn work(
    path: &Path,
    number: NonZeroU32,
    action: WorkAction,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if let WorkAction::ReadOnly(read_only) = action {
        return work_read_only(path, number, read_only, clock);
    }
    let journal = FileJournal::open_existing_parent(path, clock)?;
    let lock_enter_ms = clock.now().as_millisecond();
    let operation_phase = phase_timing_kind(&action);
    let mut run = DiscoveryRecord::load(&journal)?
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidState, "Missing run"))?;
    let (index, discussion) = preflight_work(&run, number, clock)?;
    let entry = run.inventory.get(index).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Missing assessment PR",
        )
    })?;
    let (snapshot, _) = entry.assessment_inputs()?;
    if let Some(persisted) = &entry.assessment
        && persisted.state.digest.is_some()
        && matches!(
            action,
            WorkAction::View { .. }
                | WorkAction::Units { .. }
                | WorkAction::UnitReadPlan { .. }
                | WorkAction::Checks { .. }
        )
    {
        // Inspecting a completed assessment must not consume the publication reserve.
        let assessment = run.load_assessment(entry, path, clock, &discussion)?;
        let metadata = match &action {
            WorkAction::View {
                after,
                limit,
                compact,
            } => Some(if *compact {
                assessment.compact_summary(
                    *after,
                    limit.get().min(100),
                    &run.policy.content,
                    &discussion,
                )
            } else {
                assessment.summary(
                    *after,
                    limit.get().min(100),
                    &run.policy.content,
                    &discussion,
                )
            }),
            WorkAction::Units {
                reference,
                after,
                limit,
                compact,
            } => Some(if *compact {
                assessment.compact_units_for(reference.as_deref(), *after, limit.get().min(100))
            } else {
                assessment.units_for(reference.as_deref(), *after, limit.get().min(100))
            }),
            WorkAction::UnitReadPlan {
                reference,
                after,
                limit,
            } => Some(assessment.unit_read_plan(
                reference,
                *after,
                limit.get().min(100),
                &run.policy.content,
                &discussion,
            )),
            WorkAction::Checks { after, limit } => {
                Some(assessment.checks(*after, limit.get().min(100)))
            }
            _ => None,
        };
        if let Some(metadata) = metadata {
            return metadata.map_err(Into::into);
        }
    }
    let snapshot = snapshot.to_owned();
    let snapshot = snapshot.as_str();
    let verified_focus_areas = if let WorkAction::Prepare {
        ref focus_areas_session,
    } = action
    {
        Some(focus_areas::verify(focus_areas_session, clock)?)
    } else {
        None
    };
    // Preparation starts after focus-area readiness succeeds so rejected readiness
    // verification remains outside the assessment's work allowance.
    let phase_start_ms = if verified_focus_areas.is_some() {
        clock.now().as_millisecond()
    } else {
        lock_enter_ms
    };
    let starting_examination = matches!(&action, WorkAction::Prepare { .. })
        && run
            .inventory
            .get(index)
            .is_some_and(|entry| entry.assessment.is_none());
    assessment_budget_step_at(
        &mut run,
        index,
        &journal,
        if starting_examination {
            BudgetPhase::StartExamination
        } else {
            BudgetPhase::BeginWork
        },
        phase_start_ms,
    )?;
    if let WorkAction::StartWorker {
        focus_area_subtask,
        focus_area_id,
    } = action
    {
        if focus_area_subtask || focus_area_id.is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Sequential focus-area reservations are unsupported; use advance-focus-areas",
            ));
        }
        let reserved = {
            let budget = run
                .inventory
                .get_mut(index)
                .and_then(|entry| entry.assessment_budget.as_mut())
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Worker reservation requires a bounded run",
                    )
                })?;
            budget.reserve_worker()
        };
        if reserved != BudgetStatus::Available {
            finish_state(&mut run);
            run.save(&journal)?;
            return Err(fail(
                ss_ai_runtime::ErrorKind::BudgetExceeded,
                "Assessment worker limit exhausted; retain incomplete work without approval or notice",
            ));
        }
        finish_assessment_phase(
            &mut run,
            index,
            &journal,
            clock,
            phase_start_ms,
            phase_start_ms,
            operation_phase,
        )?;
        run.save(&journal)?;
        return run.summary(
            number.get().saturating_sub(1),
            NonZeroUsize::MIN,
            path,
            clock,
        );
    }
    let (mut assessment, evidence_digest) = if let WorkAction::Prepare { .. } = action
        && run
            .inventory
            .get(index)
            .is_some_and(|entry| entry.assessment.is_none())
    {
        let (old, new, target_ref, anchor, provider_evidence) = {
            let entry = run.inventory.get(index).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Missing assessment PR",
                )
            })?;
            let (old, new) = entry.source_endpoints()?;
            let Some(Decision::AssessmentRequired { anchor, .. }) = entry.decision() else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Assessment preparation requires an invalidated approval anchor",
                ));
            };
            let (_, provider_evidence) = entry.assessment_inputs()?;
            (
                old.to_owned(),
                new.to_owned(),
                entry.target_ref()?,
                anchor.clone(),
                provider_evidence.clone(),
            )
        };
        match objects::prepare(
            process,
            &run.repository_url,
            &old,
            &new,
            target_ref.as_deref(),
            run.tenant.as_deref(),
            &provider_evidence.force_push_commits()?,
        ) {
            Ok((inventory, patches, post_anchor_commits)) => {
                let binding = focus_areas::prepare_binding(
                    verified_focus_areas.as_ref().ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Verified focus areas are missing",
                        )
                    })?,
                    &inventory,
                )?;
                let self_requests = discussion::extract_self_authored_requests(
                    &provider_evidence,
                    &run.account_id,
                    &anchor,
                    snapshot,
                    &inventory,
                    &post_anchor_commits,
                )?;
                let self_requests_bytes = serde_json::to_vec(&self_requests)?;
                let self_requests_path =
                    state_artifact_path(path, "self-requests", &format!("{snapshot}.json"))?;
                let self_requests_transaction = FileTransaction::open(&self_requests_path, clock)?;
                if let Some(existing) = self_requests_transaction.read_bytes()? {
                    if existing != self_requests_bytes {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Self-authored request revision collides with different content",
                        ));
                    }
                } else {
                    self_requests_transaction.write_bytes(&self_requests_bytes)?;
                }
                let mut prepared = Assessment::new_direct_with_self_requests(
                    inventory,
                    &patches,
                    snapshot,
                    &run.policy.sha256,
                    &discussion,
                    self_requests,
                )?;
                prepared.bind_focus_areas(binding)?;
                if let Some(budget) = run
                    .inventory
                    .get_mut(index)
                    .and_then(|entry| entry.assessment_budget.as_mut())
                {
                    let evidence_pages = usize::try_from(
                        prepared
                            .progress()
                            .get("preflightEstimate")
                            .and_then(|estimate| estimate.get("minimumTransportEvidencePages"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                    )
                    .unwrap_or(usize::MAX);
                    let batch_count = focus_areas::pack_focus_areas(
                        prepared
                            .focus_area_binding()
                            .map_or(&[], |binding| binding.focus_areas.as_slice()),
                    )?
                    .len();
                    budget.set_focus_area_workload(
                        prepared.focus_area_count(),
                        batch_count,
                        evidence_pages,
                    );
                }
                let evidence_bytes = prepared.serialize_evidence()?;
                let evidence_digest = digest(&evidence_bytes);
                let ev_path = evidence_path(path, snapshot)?;
                FileTransaction::open(&ev_path, clock)?.write_bytes(&evidence_bytes)?;
                (prepared, evidence_digest)
            }
            Err(error) => {
                let entry = run.inventory.get_mut(index).ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Missing assessment PR",
                    )
                })?;
                entry.execution_error = Some(Diagnostic::from_error(&error));
                assessment_budget_step(&mut run, index, clock, &journal, BudgetPhase::FinishWork)?;
                finish_state(&mut run);
                run.save(&journal)?;
                return run.summary(
                    number.get().saturating_sub(1),
                    NonZeroUsize::MIN,
                    path,
                    clock,
                );
            }
        }
    } else {
        let entry = run.inventory.get(index).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Missing assessment PR",
            )
        })?;
        let evidence_digest = entry
            .assessment
            .as_ref()
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Prepare the source inventory first",
                )
            })?
            .evidence_digest
            .clone();
        let loaded = run.load_assessment(entry, path, clock, &discussion)?;
        if let WorkAction::Prepare { .. } = action {
            let verified = verified_focus_areas.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Verified focus areas are missing",
                )
            })?;
            let existing = loaded.focus_area_binding().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Prepared assessment lacks a focus-area binding",
                )
            })?;
            if !focus_areas::binding_matches(existing, &verified, &loaded.inventory)? {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Repeated preparation focus-area binding does not match the existing assessment",
                ));
            }
        }
        (loaded, evidence_digest)
    };
    let prepared_focus_area_batches = if matches!(&action, WorkAction::Prepare { .. }) {
        let binding = assessment.focus_area_binding().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Prepared assessment lacks a focus-area binding",
            )
        })?;
        Some(focus_areas::FocusAreaBatchDispatch::prepare(
            snapshot, binding,
        )?)
    } else {
        None
    };
    let entry = run.inventory.get_mut(index).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Missing assessment PR",
        )
    })?;
    if let Some(prepared) = prepared_focus_area_batches {
        if entry
            .focus_area_batches
            .as_ref()
            .is_some_and(|existing| !existing.same_definition(&prepared))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Repeated preparation changed the focus-area batch partition",
            ));
        }
        if entry.focus_area_batches.is_none() {
            entry.focus_area_batches = Some(prepared);
        }
    }
    let assessment = &mut assessment;
    let read_batch = matches!(
        action,
        WorkAction::ReadBatch { .. } | WorkAction::ReadUnits { .. } | WorkAction::ReadNext { .. }
    );
    let evidence_read = read_batch
        || matches!(
            action,
            WorkAction::Read { .. }
                | WorkAction::ReadFocusAreaBatch { .. }
                | WorkAction::ReadSelfAuthoredRequests { .. }
                | WorkAction::SourceContext { .. }
        );
    let judgment_batch = matches!(
        action,
        WorkAction::JudgeBatch { .. }
            | WorkAction::Conclude { .. }
            | WorkAction::RecordFocusAreaBatch { .. }
    );
    let result = match action {
        // The parent schedules work; inventory, bindings and tokens belong to the worker.
        WorkAction::Prepare { .. } => {
            assessment.preparation_summary(&run.policy.content, &discussion)?
        }
        WorkAction::AdvanceFocusAreas {
            skill_root,
            executable,
            max_concurrent,
        } => {
            if !skill_root.is_absolute() || !executable.is_absolute() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Skill root and executable must be absolute paths",
                ));
            }
            if assessment.digest.is_none()
                && assessment
                    .progress()
                    .get("awaitingFocusAreaChecks")
                    .and_then(Value::as_bool)
                    != Some(true)
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Focus-area batch advancement requires completed core synthesis",
                ));
            }
            let dispatch = entry.focus_area_batches.as_mut().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Prepare focus-area batches before advancing them",
                )
            })?;
            accept_ready_focus_area_batches(
                assessment,
                dispatch,
                &run.policy.content,
                &discussion,
            )?;
            let budget = entry.assessment_budget.as_ref().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Focus-area advancement requires a bounded run",
                )
            })?;
            let progress = focus_area_progress(assessment, dispatch, budget, run.dry_run);
            if assessment.digest.is_some() {
                json!({
                    "action": "complete",
                    "snapshotDigest": snapshot,
                    "disposition": assessment.disposition(),
                    "assessmentDigest": assessment.digest,
                    "progress": progress,
                    "budget": budget.diagnostics()
                })
            } else {
                let concurrency = max_concurrent
                    .get()
                    .min(focus_areas::MAX_FOCUS_AREA_BATCH_WORKERS);
                let mut assignments = Vec::new();
                for batch in &dispatch.batches {
                    if let Some(attempt) = batch.attempts.last()
                        && attempt.state == focus_areas::FocusAreaBatchAttemptState::Dispatching
                    {
                        focus_areas::verify_attempt_assignment(
                            path,
                            number.get(),
                            snapshot,
                            batch,
                            attempt,
                        )?;
                        assignments.push(json!({
                            "runPath": path,
                            "pullRequestId": number.get(),
                            "snapshotDigest": snapshot,
                            "batchId": batch.batch_id,
                            "attemptId": attempt.attempt_id,
                            "assignmentDigest": attempt.assignment_digest,
                            "assignmentPath": attempt.assignment_path,
                            "selfRequestCount": attempt.self_request_count,
                            "selfRequestsDigest": attempt.self_requests_digest,
                            "focusAreaIds": batch.focus_areas.iter().map(|area| &area.focus_area_id).collect::<Vec<_>>(),
                            "dispatchPrompt": format!(
                                "Assess focus-area batch for run {} PR {}. Read {} and assignment {} with ss-ai {}. Bind read and reconciliation to snapshot {} and assignment {}.",
                                path.display(),
                                number.get(),
                                skill_root.join("focus-area-assessment.md").display(),
                                attempt.assignment_path,
                                executable.display(),
                                snapshot,
                                attempt.assignment_digest
                            )
                        }));
                    }
                }
                let mut live = dispatch.live_attempt_count();
                for batch in &mut dispatch.batches {
                    if live >= concurrency {
                        break;
                    }
                    if batch.accepted.is_some() {
                        continue;
                    }
                    if batch.attempts.last().is_some_and(|attempt| {
                        !matches!(
                            attempt.state,
                            focus_areas::FocusAreaBatchAttemptState::Failed
                                | focus_areas::FocusAreaBatchAttemptState::Abandoned
                        )
                    }) {
                        continue;
                    }
                    let reservation_status = {
                        let budget = entry.assessment_budget.as_mut().ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidState,
                                "Focus-area reservation requires a bounded run",
                            )
                        })?;
                        let mut status = BudgetStatus::Available;
                        for area in &batch.focus_areas {
                            status = budget.reserve_focus_area_worker(&area.focus_area_id);
                            if status != BudgetStatus::Available {
                                break;
                            }
                        }
                        status
                    };
                    if reservation_status != BudgetStatus::Available {
                        finish_state(&mut run);
                        run.save(&journal)?;
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::BudgetExceeded,
                            "Focus-area batch worker reservation limit exhausted",
                        ));
                    }
                    let revision = focus_areas::next_attempt_revision(path, snapshot, batch)?;
                    let attempt = focus_areas::publish_attempt_assignment(
                        path,
                        number.get(),
                        snapshot,
                        batch,
                        revision,
                        assessment.self_request_count(),
                        assessment.self_requests_digest(),
                    )?;
                    assignments.push(json!({
                        "runPath": path,
                        "pullRequestId": number.get(),
                        "snapshotDigest": snapshot,
                        "batchId": batch.batch_id,
                        "attemptId": attempt.attempt_id,
                        "assignmentDigest": attempt.assignment_digest,
                        "assignmentPath": attempt.assignment_path,
                        "selfRequestCount": attempt.self_request_count,
                        "selfRequestsDigest": attempt.self_requests_digest,
                        "focusAreaIds": batch.focus_areas.iter().map(|area| &area.focus_area_id).collect::<Vec<_>>(),
                        "dispatchPrompt": format!(
                            "Assess focus-area batch for run {} PR {}. Read {} and assignment {} with ss-ai {}. Bind read and reconciliation to snapshot {} and assignment {}.",
                            path.display(),
                            number.get(),
                            skill_root.join("focus-area-assessment.md").display(),
                            attempt.assignment_path,
                            executable.display(),
                            snapshot,
                            attempt.assignment_digest
                        )
                    }));
                    batch.attempts.push(attempt);
                    live = live.saturating_add(1);
                }
                let progress = focus_area_progress(
                    assessment,
                    dispatch,
                    entry.assessment_budget.as_ref().ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Missing assessment budget",
                        )
                    })?,
                    run.dry_run,
                );
                let active_attempts = dispatch
                    .batches
                    .iter()
                    .filter_map(|batch| {
                        let attempt = batch.attempts.last()?;
                        matches!(
                            attempt.state,
                            focus_areas::FocusAreaBatchAttemptState::Dispatching
                                | focus_areas::FocusAreaBatchAttemptState::Active
                                | focus_areas::FocusAreaBatchAttemptState::Uncertain
                        )
                        .then(|| {
                            json!({
                                "batchId": batch.batch_id,
                                "attemptId": attempt.attempt_id,
                                "snapshotDigest": snapshot,
                                "assignmentDigest": attempt.assignment_digest,
                                "assignmentPath": attempt.assignment_path,
                                "selfRequestCount": attempt.self_request_count,
                                "selfRequestsDigest": attempt.self_requests_digest
                            })
                        })
                    })
                    .collect::<Vec<_>>();
                json!({
                    "action": if assignments.is_empty() { "wait" } else { "dispatchBatches" },
                    "snapshotDigest": snapshot,
                    "batches": assignments,
                    "activeAttempts": active_attempts,
                    "progress": progress,
                    "budget": entry.assessment_budget.as_ref().map(AssessmentBudget::diagnostics)
                })
            }
        }
        WorkAction::ReadSelfAuthoredRequests {
            attempt_id,
            snapshot_digest,
            batch_id,
            assignment_digest,
            offset,
            limit,
        } => {
            if attempt_id.is_none() {
                if snapshot_digest.is_some() || batch_id.is_some() || assignment_digest.is_some() {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Core self-request reads cannot carry focus-area attempt identity",
                    ));
                }
                assessment.read(
                    "self-requests",
                    offset,
                    limit.get().min(ss_ai_assessment::RESPONSE_BYTES),
                    &run.policy.content,
                    &discussion,
                )?
            } else {
                let attempt_id = attempt_id.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Missing focus-area attempt identity",
                    )
                })?;
                let receipt_snapshot_digest = snapshot_digest.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Focus-area self-request reads require a snapshot digest",
                    )
                })?;
                if receipt_snapshot_digest != snapshot {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Self-request receipt is bound to a stale snapshot",
                    ));
                }
                let batch_id = batch_id.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Focus-area self-request reads require a batch identifier",
                    )
                })?;
                let assignment_digest = assignment_digest.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Focus-area self-request reads require an assignment digest",
                    )
                })?;
                let dispatch = entry.focus_area_batches.as_mut().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Missing focus-area batch dispatch",
                    )
                })?;
                let batch_index = dispatch
                    .batches
                    .iter()
                    .position(|batch| {
                        batch
                            .attempts
                            .last()
                            .is_some_and(|attempt| attempt.attempt_id == attempt_id)
                    })
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            format!("Unknown focus-area attempt: {attempt_id}"),
                        )
                    })?;
                let batch = dispatch.batches.get_mut(batch_index).ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Missing focus-area batch",
                    )
                })?;
                if batch.batch_id != batch_id {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Self-request receipt is bound to another batch",
                    ));
                }
                {
                    let attempt = batch.attempts.last().ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Focus-area attempt is missing",
                        )
                    })?;
                    focus_areas::verify_attempt_assignment(
                        path,
                        number.get(),
                        snapshot,
                        batch,
                        attempt,
                    )?;
                    if attempt.assignment_digest != assignment_digest {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Self-request receipt does not match the current assignment",
                        ));
                    }
                }
                let attempt = batch.attempts.last_mut().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Focus-area attempt is missing",
                    )
                })?;
                if attempt.self_request_count != assessment.self_request_count()
                    || attempt.self_requests_digest != assessment.self_requests_digest()
                    || !matches!(
                        attempt.state,
                        focus_areas::FocusAreaBatchAttemptState::Dispatching
                            | focus_areas::FocusAreaBatchAttemptState::Active
                            | focus_areas::FocusAreaBatchAttemptState::Uncertain
                    )
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Self-request receipt is stale or does not own an active attempt",
                    ));
                }
                let page = assessment.read_self_authored_requests_page(
                    offset,
                    limit.get().min(ss_ai_assessment::RESPONSE_BYTES),
                )?;
                let delivered = page
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::chars)
                    .map(Iterator::count)
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Self-request page lacks delivered text",
                        )
                    })?;
                focus_areas::record_self_request_delivery(
                    attempt,
                    &receipt_snapshot_digest,
                    &batch_id,
                    &attempt_id,
                    &assignment_digest,
                    offset,
                    offset.saturating_add(delivered),
                    assessment.self_authored_requests_json()?.chars().count(),
                )?;
                attempt.state = focus_areas::FocusAreaBatchAttemptState::Active;
                page
            }
        }
        WorkAction::ReadFocusAreaBatch {
            snapshot_digest,
            batch_id,
            attempt_id,
            assignment_digest,
            offset,
            limit,
        } => {
            if snapshot_digest != snapshot {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Focus-area read is bound to a stale snapshot",
                ));
            }
            let batch = focus_area_batch_mut(
                entry.focus_area_batches.as_mut().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Missing focus-area batch dispatch",
                    )
                })?,
                &batch_id,
            )?;
            let (response_attempt_id, response_assignment_digest) = {
                let attempt = batch.attempts.last().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Focus-area batch has no owned attempt",
                    )
                })?;
                if attempt.attempt_id != attempt_id
                    || attempt.assignment_digest != assignment_digest
                {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Focus-area read is stale or does not match its assignment",
                    ));
                }
                if !matches!(
                    attempt.state,
                    focus_areas::FocusAreaBatchAttemptState::Dispatching
                        | focus_areas::FocusAreaBatchAttemptState::Active
                        | focus_areas::FocusAreaBatchAttemptState::Uncertain
                ) {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Focus-area batch attempt is not active",
                    ));
                }
                focus_areas::verify_attempt_assignment(
                    path,
                    number.get(),
                    snapshot,
                    batch,
                    attempt,
                )?;
                (
                    attempt.attempt_id.clone(),
                    attempt.assignment_digest.clone(),
                )
            };
            if let Some(attempt) = batch.attempts.last_mut() {
                attempt.state = focus_areas::FocusAreaBatchAttemptState::Active;
            }
            focus_areas::read_focus_area_batch(
                batch,
                snapshot,
                &response_attempt_id,
                &response_assignment_digest,
                offset,
                limit.get(),
            )?
        }
        WorkAction::ReconcileFocusAreaBatch {
            snapshot_digest,
            batch_id,
            attempt_id,
            assignment_digest,
            outcome,
        } => {
            if snapshot_digest != snapshot {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Focus-area reconciliation is bound to a stale snapshot",
                ));
            }
            let batch = focus_area_batch_mut(
                entry.focus_area_batches.as_mut().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Missing focus-area batch dispatch",
                    )
                })?,
                &batch_id,
            )?;
            let attempt = batch.attempts.last().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Focus-area batch has no owned attempt",
                )
            })?;
            if attempt.attempt_id != attempt_id || attempt.assignment_digest != assignment_digest {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Focus-area reconciliation is stale or does not match its assignment",
                ));
            }
            focus_areas::verify_attempt_assignment(path, number.get(), snapshot, batch, attempt)?;
            let attempt = batch.attempts.last_mut().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Focus-area batch has no owned attempt",
                )
            })?;
            if !matches!(
                attempt.state,
                focus_areas::FocusAreaBatchAttemptState::Dispatching
                    | focus_areas::FocusAreaBatchAttemptState::Active
                    | focus_areas::FocusAreaBatchAttemptState::Uncertain
            ) {
                let unchanged = matches!(
                    (attempt.state, outcome),
                    (
                        focus_areas::FocusAreaBatchAttemptState::Failed,
                        focus_areas::FocusAreaBatchReconcileOutcome::Failed
                    ) | (
                        focus_areas::FocusAreaBatchAttemptState::Abandoned,
                        focus_areas::FocusAreaBatchReconcileOutcome::Abandoned
                    ) | (
                        focus_areas::FocusAreaBatchAttemptState::Uncertain,
                        focus_areas::FocusAreaBatchReconcileOutcome::Uncertain
                    )
                );
                if !unchanged {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Only a live focus-area batch attempt can be reconciled",
                    ));
                }
            }
            attempt.state = match outcome {
                focus_areas::FocusAreaBatchReconcileOutcome::Failed => {
                    focus_areas::FocusAreaBatchAttemptState::Failed
                }
                focus_areas::FocusAreaBatchReconcileOutcome::Uncertain => {
                    focus_areas::FocusAreaBatchAttemptState::Uncertain
                }
                focus_areas::FocusAreaBatchReconcileOutcome::Abandoned => {
                    focus_areas::FocusAreaBatchAttemptState::Abandoned
                }
            };
            json!({
                "batchId": batch.batch_id,
                "attemptId": attempt.attempt_id,
                "status": "reconciled",
                "attemptState": attempt.state
            })
        }
        WorkAction::RecordFocusAreaBatch {
            batch_id,
            attempt_id,
            assignment_digest,
            verdict,
        } => {
            let dispatch = entry.focus_area_batches.as_mut().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Missing focus-area batch dispatch",
                )
            })?;
            let batch_index = dispatch
                .batches
                .iter()
                .position(|batch| batch.batch_id == batch_id)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!("Unknown focus-area batch: {batch_id}"),
                    )
                })?;
            if dispatch
                .batches
                .get(batch_index)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Missing focus-area batch",
                    )
                })?
                .accepted
                == Some(focus_areas::FocusAreaBatchAccepted::ShortCircuited)
            {
                json!({
                    "status": "alreadyComplete",
                    "outcome": "shortCircuited",
                    "snapshotDigest": snapshot,
                    "assessmentDigest": assessment.digest
                })
            } else {
                let idempotent = {
                    let batch = dispatch.batches.get(batch_index).ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Missing focus-area batch",
                        )
                    })?;
                    let attempt = batch.attempts.last().ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Focus-area batch has no owned attempt",
                        )
                    })?;
                    if attempt.attempt_id != attempt_id
                        || attempt.assignment_digest != assignment_digest
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Focus-area submission does not match the current snapshot and assignment attempt",
                        ));
                    }
                    focus_areas::verify_attempt_assignment(
                        path,
                        number.get(),
                        snapshot,
                        batch,
                        attempt,
                    )?;
                    if attempt.state != focus_areas::FocusAreaBatchAttemptState::Completed {
                        false
                    } else {
                        let validated = assessment.validate_focus_area_batch(
                            &verdict,
                            &run.policy.content,
                            &discussion,
                        )?;
                        attempt.verdict.as_ref() == Some(&validated)
                    }
                };
                if idempotent {
                    json!({
                        "status": "alreadyComplete",
                        "outcome": "recorded",
                        "snapshotDigest": snapshot,
                        "assessmentDigest": assessment.digest
                    })
                } else {
                    if assessment.self_request_count() > 0
                        && verdict.verdicts.iter().any(|verdict| {
                            matches!(
                                verdict.disposition,
                                Disposition::Significant | Disposition::Uncertain
                            ) || !verdict.self_authored_exemptions.is_empty()
                        })
                    {
                        let batch = dispatch.batches.get(batch_index).ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidState,
                                "Focus-area batch is missing",
                            )
                        })?;
                        let attempt = batch.attempts.last().ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidState,
                                "Focus-area batch has no owned attempt",
                            )
                        })?;
                        if !focus_areas::complete_self_request_delivery(
                            snapshot,
                            batch,
                            attempt,
                            assessment.self_authored_requests_json()?.chars().count(),
                        ) {
                            return Err(fail(
                                ss_ai_runtime::ErrorKind::InvalidState,
                                "Focus-area refusal requires complete journaled self-request delivery",
                            ));
                        }
                    }
                    let validated = assessment.validate_focus_area_batch(
                        &verdict,
                        &run.policy.content,
                        &discussion,
                    )?;
                    let expected_ids = dispatch
                        .batches
                        .get(batch_index)
                        .ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidState,
                                "Missing focus-area batch",
                            )
                        })?
                        .focus_areas
                        .iter()
                        .map(|item| &item.focus_area_id);
                    let submitted_ids = validated.verdicts.iter().map(|item| &item.focus_area_id);
                    let full_batch = expected_ids.clone().count();
                    let first_significant = validated
                        .verdicts
                        .iter()
                        .position(|verdict| verdict.disposition == Disposition::Significant);
                    let significant_terminates_batch = first_significant
                        .is_some_and(|index| index == validated.verdicts.len().saturating_sub(1))
                        && validated
                            .verdicts
                            .iter()
                            .take(first_significant.unwrap_or(0))
                            .all(|verdict| {
                                matches!(
                                    verdict.disposition,
                                    Disposition::Insignificant | Disposition::Uncertain
                                )
                            });
                    if submitted_ids.clone().count() > full_batch
                        || submitted_ids.ne(expected_ids.take(validated.verdicts.len()))
                        || (validated.verdicts.len() < full_batch && !significant_terminates_batch)
                    {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Focus-area batch verdicts must cover the assignment or a significant prefix",
                        ));
                    }
                    let attempt = dispatch
                        .batches
                        .get_mut(batch_index)
                        .and_then(|batch| batch.attempts.last_mut())
                        .ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidState,
                                "Focus-area batch has no owned attempt",
                            )
                        })?;
                    if !matches!(
                        attempt.state,
                        focus_areas::FocusAreaBatchAttemptState::Dispatching
                            | focus_areas::FocusAreaBatchAttemptState::Active
                            | focus_areas::FocusAreaBatchAttemptState::Uncertain
                    ) {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::InvalidState,
                            "Focus-area batch attempt is not active",
                        ));
                    }
                    attempt.verdict = Some(validated);
                    attempt.state = focus_areas::FocusAreaBatchAttemptState::Completed;
                    accept_ready_focus_area_batches(
                        assessment,
                        dispatch,
                        &run.policy.content,
                        &discussion,
                    )?;
                    if assessment.digest.is_some()
                        && assessment.disposition() == Some(Disposition::Uncertain)
                    {
                        entry.execution_error = Some(Diagnostic {
                            kind: ss_ai_runtime::ErrorKind::Service,
                            message: "Source-change evaluation has unresolved substantive uncertainty; obtain a separate review".to_owned(),
                        });
                    }
                    let progress = focus_area_progress(
                        assessment,
                        dispatch,
                        entry.assessment_budget.as_ref().ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::InvalidState,
                                "Missing assessment budget",
                            )
                        })?,
                        run.dry_run,
                    );
                    json!({
                        "status": if assessment.digest.is_some() { "complete" } else { "recorded" },
                        "snapshotDigest": snapshot,
                        "assessmentDigest": assessment.digest,
                        "error": entry.execution_error,
                        "progress": progress
                    })
                }
            }
        }
        WorkAction::StartWorker { .. } | WorkAction::ReadOnly(_) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Action was not handled before dispatch",
            ));
        }
        WorkAction::View {
            after,
            limit,
            compact,
        } => {
            if compact {
                assessment.compact_summary(
                    after,
                    limit.get().min(100),
                    &run.policy.content,
                    &discussion,
                )?
            } else {
                assessment.summary(
                    after,
                    limit.get().min(100),
                    &run.policy.content,
                    &discussion,
                )?
            }
        }
        WorkAction::Units {
            reference,
            after,
            limit,
            compact,
        } => {
            if compact {
                assessment.compact_units_for(reference.as_deref(), after, limit.get().min(100))?
            } else {
                assessment.units_for(reference.as_deref(), after, limit.get().min(100))?
            }
        }
        WorkAction::UnitReadPlan {
            reference,
            after,
            limit,
        } => assessment.unit_read_plan(
            &reference,
            after,
            limit.get().min(100),
            &run.policy.content,
            &discussion,
        )?,
        WorkAction::ReadUnits {
            reference,
            after,
            count,
            read_token,
        } => assessment.read_units(
            &reference,
            after,
            count.get(),
            read_token,
            &run.policy.content,
            &discussion,
        )?,
        WorkAction::Checks { after, limit } => assessment.checks(after, limit.get().min(100))?,
        WorkAction::Note {
            id,
            note,
            previous_digest,
        } => {
            let digest = assessment.note(
                &id,
                note,
                previous_digest.as_deref(),
                &run.policy.content,
                &discussion,
            )?;
            json!({"snapshotDigest":snapshot, "recorded":id, "noteDigest":digest})
        }
        WorkAction::Resolve {
            id,
            judgment,
            previous_digest,
        } => {
            let digest = assessment.resolve(
                &id,
                judgment,
                previous_digest.as_deref(),
                &run.policy.content,
                &discussion,
            )?;
            json!({"snapshotDigest":snapshot, "recorded":id, "resolutionDigest":digest})
        }
        WorkAction::Checkpoint => {
            assessment.checkpoint()?;
            assessment.progress_with_evidence(&run.policy.content, &discussion)?
        }
        WorkAction::Read {
            reference,
            offset,
            limit,
        } => assessment.read(
            &reference,
            offset,
            limit.get(),
            &run.policy.content,
            &discussion,
        )?,
        WorkAction::ReadBatch { request } => {
            assessment.read_batch(request, &run.policy.content, &discussion)?
        }
        WorkAction::JudgeBatch { request } => {
            assessment.record_batch(request, &run.policy.content, &discussion)?
        }
        WorkAction::ReadNext {
            read_token,
            changes,
        } => assessment.read_next_for(&read_token, &changes, &run.policy.content, &discussion)?,
        WorkAction::Conclude { request } => {
            assessment.conclude(request, &run.policy.content, &discussion)?
        }
        WorkAction::Synthesize { synthesis } => {
            assessment.synthesize(synthesis, &run.policy.content, &discussion)?;
            if assessment.status(run.dry_run) == "failed" {
                entry.execution_error = Some(Diagnostic {
                    kind: ss_ai_runtime::ErrorKind::Service,
                    message: "Source-change evaluation has unresolved substantive uncertainty; obtain a separate review".to_owned(),
                });
            }
            let focus_area_progress = match (
                entry.focus_area_batches.as_ref(),
                entry.assessment_budget.as_ref(),
            ) {
                (Some(dispatch), Some(budget)) => Some(focus_area_progress(
                    assessment,
                    dispatch,
                    budget,
                    run.dry_run,
                )),
                _ => None,
            };
            json!({
                "snapshotDigest": snapshot,
                "assessmentDigest": assessment.digest,
                "status": assessment.status(run.dry_run),
                "disposition": assessment.disposition(),
                "progress": assessment.progress_with_evidence(&run.policy.content, &discussion)?,
                "focusAreaProgress": focus_area_progress,
                "error": entry.execution_error,
            })
        }
        WorkAction::SourceContext { request, limit } => {
            match assessment.source_context(request, limit.get(), &run.policy.content, &discussion)
            {
                Ok(result) => result,
                Err(error) => {
                    // A failed attempt to acquire needed context is unfinished evidence, never
                    // permission to ignore that request and publish a semantic refusal.
                    if assessment.digest.is_none() {
                        entry.execution_error = Some(Diagnostic::from_error(&error.into()));
                        finish_state(&mut run);
                        run.save(&journal)?;
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::EvidenceDelivery,
                            "Captured source context acquisition failed; retained assessment is incomplete",
                        ));
                    }
                    return Err(error.into());
                }
            }
        }
        WorkAction::SourceContextBatch { requests } => {
            match assessment.source_context_batch(requests, &run.policy.content, &discussion) {
                Ok(result) => result,
                Err(error) => {
                    let error: AppError = error.into();
                    if classification(&error) == ss_ai_runtime::ErrorKind::BatchTooLarge {
                        // Registration is atomic, so a smaller request can retry without losing work.
                        return Err(error);
                    }
                    if assessment.digest.is_none() {
                        entry.execution_error = Some(Diagnostic::from_error(&error));
                        finish_state(&mut run);
                        run.save(&journal)?;
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::EvidenceDelivery,
                            "Captured source context acquisition failed; retained assessment is incomplete",
                        ));
                    }
                    return Err(error);
                }
            }
        }
        WorkAction::Judge {
            id,
            judgment,
            previous_digest,
        } => {
            let digest = assessment.record(
                &id,
                judgment,
                previous_digest.as_deref(),
                &run.policy.content,
                &discussion,
            )?;
            json!({"snapshotDigest": snapshot, "recorded": id, "judgmentDigest": digest})
        }
        WorkAction::Complete => {
            assessment.finish(&run.policy.content, &discussion)?;
            if assessment.status(run.dry_run) == "failed" {
                entry.execution_error = Some(Diagnostic {
                    kind: ss_ai_runtime::ErrorKind::Service,
                    message: "Source-change evaluation is uncertain; inspect the recorded judgments and obtain the missing evidence".to_owned(),
                });
            }
            json!({"snapshotDigest": snapshot, "status": assessment.status(run.dry_run),
                "assessmentDigest": assessment.digest, "error": entry.execution_error})
        }
        WorkAction::CompletePartial {
            change_id,
            rationale,
        } => {
            assessment.finish_partial(&change_id, &rationale, &run.policy.content, &discussion)?;
            json!({"snapshotDigest": snapshot, "status": assessment.status(run.dry_run),
                "assessmentDigest": assessment.digest, "partial": true})
        }
    };
    entry.assessment = Some(PersistedAssessment {
        evidence_digest,
        state: assessment.to_state(),
    });
    if let Some(budget) = entry.assessment_budget.as_mut() {
        if evidence_read {
            budget.record_evidence(&result, read_batch)?;
        }
        if judgment_batch {
            budget.record_judgment_batch();
        }
    }
    finish_assessment_phase(
        &mut run,
        index,
        &journal,
        clock,
        phase_start_ms,
        phase_start_ms,
        operation_phase,
    )?;
    let entry = run.inventory.get_mut(index).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Missing assessment PR",
        )
    })?;
    if entry
        .assessment
        .as_ref()
        .is_some_and(|assessment| assessment.state.digest.is_some())
        && let Some(budget) = entry.assessment_budget.as_mut()
    {
        budget.complete();
    }
    finish_state(&mut run);
    run.save(&journal)?;
    Ok(result)
}

/// Projects reviewed PR metadata without asking for reviews, discussions, or objects.
fn metadata(
    api: &mut Api<'_>,
    repository: &Target,
    identity: &Identity,
) -> Result<Vec<Entry>, AppError> {
    let mut entries = Vec::new();
    for (id, value) in api.reviewed_pull_requests(repository, identity)? {
        let github = repository.platform == Platform::GitHub;
        if boolean(field(&value, if github { "draft" } else { "isDraft" })?)? {
            continue;
        }
        let state = text(field(&value, if github { "state" } else { "status" })?)?;
        if state != if github { "open" } else { "active" } {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Open PR enumeration returned a non-open pull request",
            ));
        }
        let title = text(field(&value, "title")?)?;
        if title.trim().is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Open PR enumeration returned an empty title",
            ));
        }
        entries.push(Entry {
            pull_request_id: id,
            url: repository.candidate(id).web_url,
            title: title.to_owned(),
            draft: false,
            recency: Recency::pending(),
            inspection: None,
            assessment: None,
            assessment_budget: None,
            focus_area_batches: None,
            execution_error: None,
            publication: None,
            review_notice: None,
            recovery: Recovery::default(),
        });
    }
    entries.sort_by_key(|entry| entry.pull_request_id);
    Ok(entries)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Derives the content-bound sibling file path for one snapshot's immutable prepared evidence.
fn evidence_path(state_path: &Path, snapshot_digest: &str) -> Result<PathBuf, AppError> {
    let name = state_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "State path must have a UTF-8 file name",
            )
        })?;
    let parent = state_path.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "State path must have a parent directory",
        )
    })?;
    Ok(parent.join(format!("{name}.evidence.{snapshot_digest}.json")))
}

fn state_artifact_path(
    state_path: &Path,
    directory: &str,
    file: &str,
) -> Result<PathBuf, AppError> {
    let parent = state_path.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "State path must have a parent directory",
        )
    })?;
    let directory = parent.join(directory);
    fs::create_dir_all(&directory)?;
    Ok(directory.join(file))
}

fn utc(value: Timestamp) -> String {
    format!("{value:.9}")
}

#[cfg(test)]
mod tests {
    use std::num::{NonZeroU32, NonZeroUsize};

    use serde_json::json;
    use ss_ai_runtime::{ErrorKind, SystemClock, classification};

    use super::{
        Diagnostic, Entry, Recency, RecencyState, Recovery, digest, inventory_index, results,
        snapshot_digest,
    };
    use crate::approval::Evidence;
    use crate::github_approval;

    #[test]
    fn results_do_not_create_a_missing_state_directory() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("mistyped-session");
        let state = missing.join("discovery.json");

        let error = results(&state, &SystemClock::default(), 0, NonZeroUsize::MIN).unwrap_err();

        assert_eq!(classification(&error), ErrorKind::InvalidInput);
        assert!(error.to_string().contains("typos"));
        assert!(!missing.exists());
    }

    #[test]
    fn snapshot_bytes_sort_nested_evidence_and_recovery_envelopes() {
        let evidence = Evidence::GitHub(github_approval::Evidence::State {
            pull_request: serde_json::from_str(r#"{"z":0,"a":{"z":2,"a":1}}"#).unwrap(),
        });
        let before = serde_json::to_string(&evidence).unwrap();
        for (attempt, expected) in [
            (
                None,
                concat!(
                    "{\"capturedAt\":\"captured\",\"evidence\":{\"observation\":{",
                    "\"pullRequest\":{\"a\":{\"a\":1,\"z\":2},\"z\":0},\"scope\":\"state\"},",
                    "\"platform\":\"gitHub\"}}"
                ),
            ),
            (
                Some("attempt"),
                concat!(
                    "{\"attemptId\":\"attempt\",\"capturedAt\":\"captured\",",
                    "\"evidence\":{\"observation\":{\"pullRequest\":{\"a\":{\"a\":1,\"z\":2},",
                    "\"z\":0},\"scope\":\"state\"},\"platform\":\"gitHub\"}}"
                ),
            ),
        ] {
            assert_eq!(
                snapshot_digest(&evidence, "captured", attempt).unwrap(),
                digest(expected.as_bytes())
            );
            assert_eq!(serde_json::to_string(&evidence).unwrap(), before);
        }
    }

    #[test]
    fn diagnostic_rejects_object_valued_error_kinds() {
        _ = serde_json::from_value::<Diagnostic>(json!({
            "kind":{"ambiguousWrite":null},
            "message":"write outcome unknown"
        }))
        .unwrap_err();
    }

    #[test]
    fn timing_owner_is_resolved_again_after_an_earlier_entry_is_removed() {
        let entry = |id| Entry {
            pull_request_id: NonZeroU32::new(id).unwrap(),
            url: format!("https://example.invalid/{id}"),
            title: format!("PR {id}"),
            draft: false,
            recency: Recency {
                state: RecencyState::Pending,
                checked_at: None,
                latest_nonfuture_commit: None,
                evidence_complete: false,
                error: None,
            },
            inspection: None,
            assessment: None,
            assessment_budget: None,
            focus_area_batches: None,
            execution_error: None,
            publication: None,
            review_notice: None,
            recovery: Recovery::default(),
        };
        let owner = NonZeroU32::new(2).unwrap();
        let mut inventory = vec![entry(1), entry(2)];

        assert_eq!(inventory_index(&inventory, owner), Some(1));
        inventory.remove(0);
        assert_eq!(inventory_index(&inventory, owner), Some(0));
        inventory.clear();
        assert_eq!(inventory_index(&inventory, owner), None);
    }
}
