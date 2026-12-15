//! Authority-bound learning proposal and approval contracts.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{Clock, FileTransaction, caused_by, fail, read_bytes};

use crate::instruction_sources::{self, InstructionSourceRoot, InstructionSourceSnapshot};

/// Identifies the authority that owns one learning target.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The source-kind set is a fixed protocol"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The name is specified by the learning contract"
)]
pub enum LearningSourceKind {
    /// The repository whose review produced the learning.
    ReviewedRepo,
    /// User-owned instruction roots.
    UserInstructions,
    /// Repository instructions from the persisted repository root.
    AuthorizedRepoInstructions,
    /// A source-controlled skill repository.
    Skill,
}

/// Carries coordinator-presented learning proposals with frozen snapshot identity.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public document has a fixed schema"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The name identifies the learning document"
)]
pub struct LearningProposals {
    /// Version of the proposal contract.
    pub schema_version: u32,
    /// Absolute session-state directory that owns the proposal.
    pub session_state: String,
    /// Exact source snapshot record used to derive the proposal.
    pub source_snapshot_path: String,
    /// Frozen identity from the source snapshot record.
    pub snapshot_identity: String,
    /// Reviewed repository path when review-repository learning is possible.
    pub reviewed_repository_path: Option<String>,
    /// Skill repository path when skill-owned learning is possible.
    #[serde(default)]
    pub skill_repository_path: Option<String>,
    /// Proposals presented to the approval authority.
    pub proposals: Vec<LearningProposal>,
}

/// Describes one minimal learning edit for coordinator presentation.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public record has a fixed schema"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The name is specified by the learning contract"
)]
pub struct LearningProposal {
    /// Stable proposal identity, unique within one proposal document.
    pub proposal_id: String,
    /// Authorized repository when known before user approval.
    pub target_repository: Option<String>,
    /// Absolute destination path for the proposed edit.
    pub target_file_path: String,
    /// Authority source that authorizes this target.
    pub source_kind: LearningSourceKind,
    /// Evidence connecting the review outcome to the proposed edit.
    pub causal_rationale: String,
    /// Minimal edit presented to the approval authority.
    pub minimal_edit: String,
}

/// Binds user-approved edits to the exact coordinator-presented proposal bytes.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public document has a fixed schema"
)]
pub struct ApprovedLearningPlan {
    /// Version of the approval plan contract.
    pub schema_version: u32,
    /// Absolute path of the presented proposal document.
    pub proposals_path: String,
    /// SHA-256 digest of the exact proposal document bytes.
    pub proposals_sha256: String,
    /// Explicitly approved learning changes.
    pub approved: Vec<ApprovedLearningChange>,
}

/// Binds one approved edit to its original proposal and any user adjustment.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public record has a fixed schema"
)]
pub struct ApprovedLearningChange {
    /// Proposal selected from the frozen presentation.
    pub proposal_id: String,
    /// SHA-256 digest of the canonical original proposal object.
    pub proposal_sha256: String,
    /// Authorized repository selected for this edit.
    pub target_repository: String,
    /// Absolute destination selected for this edit.
    pub target_file_path: String,
    /// Exact edit authorized for application.
    pub approved_edit: String,
    /// Whether the user changed any substantive presented value.
    pub user_adjusted: bool,
    /// Required explanation for a user-adjusted value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_adjustment_summary: Option<String>,
}

/// Validated proposal presentation with deterministic approval digests.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "This result exposes the validated presentation"
)]
pub struct ValidatedLearningProposals {
    /// Parsed proposal presentation.
    pub proposals: LearningProposals,
    /// SHA-256 digest of the exact proposal document bytes.
    pub proposals_sha256: String,
    /// Canonical proposal digests in presentation order.
    pub proposal_sha256: Vec<(String, String)>,
}

/// Validates a learning proposal document and computes approval digests.
///
/// # Errors
///
/// Returns an error for schema drift, stale snapshot identity, duplicate IDs,
/// empty required content, invalid paths, or malformed JSON.
pub fn validate_learning_proposals(
    path: &Path,
    clock: &dyn Clock,
) -> Result<ValidatedLearningProposals, AppError> {
    let path = canonical_file(path, "Learning proposals")?;
    let bytes =
        read_bytes(&path, clock)?.ok_or_else(|| invalid("Learning proposals are missing"))?;
    validate_learning_proposal_bytes(&bytes, clock)
}

/// Validates an approved plan against the exact proposal bytes and source roots.
///
/// # Errors
///
/// Returns an error for tampered or stale proposal digests, unknown or duplicate
/// approvals, unrecorded edits, unauthorized repositories, or path escape.
pub fn validate_learning_plan(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let path = canonical_file(path, "Approved learning plan")?;
    let bytes =
        read_bytes(&path, clock)?.ok_or_else(|| invalid("Approved learning plan is missing"))?;
    validate_learning_plan_bytes(&bytes, &path, clock)
}

/// Atomically publishes a learning proposal document.
///
/// # Errors
///
/// Returns an error if the in-memory contract is invalid or publication fails.
pub fn write_learning_proposals(
    path: &Path,
    proposals: &LearningProposals,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let bytes = serde_json::to_vec(proposals)?;
    validate_learning_proposal_bytes(&bytes, clock)?;
    FileTransaction::open_existing_parent(path, clock)?.write_bytes(&bytes)
}

/// Atomically publishes a user-approved learning plan after validation.
///
/// # Errors
///
/// Returns an error if approval binding or target validation fails, or if atomic
/// publication cannot complete.
pub fn write_approved_learning_plan(
    path: &Path,
    plan: &ApprovedLearningPlan,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let bytes = serde_json::to_vec(plan)?;
    validate_learning_plan_bytes(&bytes, path, clock)?;
    FileTransaction::open_existing_parent(path, clock)?.write_bytes(&bytes)
}

fn validate_learning_plan_bytes(
    bytes: &[u8],
    path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let plan: ApprovedLearningPlan = serde_json::from_slice(bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid approved learning plan",
            error,
        )
    })?;
    if plan.schema_version != 1 {
        return Err(invalid("Invalid approved learning plan schema version"));
    }
    let proposals_path = canonical_file(Path::new(&plan.proposals_path), "Learning proposals")?;
    let proposal_bytes = read_bytes(&proposals_path, clock)?
        .ok_or_else(|| invalid("Learning proposals are missing"))?;
    let actual_proposals_sha256 = bytes_hash(&proposal_bytes);
    if !plan
        .proposals_sha256
        .eq_ignore_ascii_case(&actual_proposals_sha256)
    {
        return Err(invalid(
            "Approved plan proposalsSha256 does not match proposal bytes",
        ));
    }
    let validated = validate_learning_proposal_bytes(&proposal_bytes, clock)?;
    let digests: std::collections::HashMap<_, _> = validated.proposal_sha256.into_iter().collect();
    let proposals: std::collections::HashMap<_, _> = validated
        .proposals
        .proposals
        .iter()
        .map(|proposal| (proposal.proposal_id.as_str(), proposal))
        .collect();
    let snapshot = instruction_sources::read_snapshot_record_at(
        Path::new(&validated.proposals.source_snapshot_path),
        clock,
    )?;
    if snapshot.snapshot_identity != validated.proposals.snapshot_identity {
        return Err(invalid("Learning source snapshot identity changed"));
    }
    let mut approved_ids = HashSet::new();
    for approved in &plan.approved {
        if !approved_ids.insert(approved.proposal_id.as_str()) {
            return Err(invalid(
                "Approved learning plan contains duplicate proposalIds",
            ));
        }
        let proposal = proposals
            .get(approved.proposal_id.as_str())
            .ok_or_else(|| invalid("Approved learning plan references an unknown proposal"))?;
        let digest = digests
            .get(approved.proposal_id.as_str())
            .ok_or_else(|| invalid("Approved learning proposal digest is missing"))?;
        if !approved.proposal_sha256.eq_ignore_ascii_case(digest) {
            return Err(invalid("Approved learning proposalSha256 does not match"));
        }
        validate_adjustment(proposal, approved)?;
        validate_target(&validated.proposals, proposal, approved, &snapshot)?;
    }
    Ok(json!({
        "valid": true,
        "planPath": path_text(path)?,
        "proposalsPath": path_text(&proposals_path)?,
        "proposalsSha256": actual_proposals_sha256,
        "approvedCount": plan.approved.len()
    }))
}

fn validate_learning_proposal_bytes(
    bytes: &[u8],
    clock: &dyn Clock,
) -> Result<ValidatedLearningProposals, AppError> {
    let proposals: LearningProposals = serde_json::from_slice(bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid learning proposals",
            error,
        )
    })?;
    if proposals.schema_version != 1 {
        return Err(invalid("Invalid learning proposals schema version"));
    }
    canonical_directory(
        Path::new(&proposals.session_state),
        "Learning session state",
    )?;
    let snapshot_path = canonical_file(
        Path::new(&proposals.source_snapshot_path),
        "Learning source snapshot",
    )?;
    let session_state = canonical_directory(
        Path::new(&proposals.session_state),
        "Learning session state",
    )?;
    if snapshot_path
        != canonical_file(
            &session_state.join(instruction_sources::SNAPSHOT_RECORD_FILE),
            "Learning source snapshot",
        )?
    {
        return Err(invalid(
            "Learning proposal snapshot path does not belong to sessionState",
        ));
    }
    let snapshot = instruction_sources::read_snapshot_record_at(&snapshot_path, clock)?;
    if snapshot.snapshot_identity != proposals.snapshot_identity {
        return Err(invalid(
            "Learning proposal snapshot identity does not match",
        ));
    }
    if let Some(path) = &proposals.reviewed_repository_path {
        canonical_directory(Path::new(path), "Reviewed repository")?;
    }
    if let Some(path) = &proposals.skill_repository_path {
        skill_repository_root(Path::new(path))?;
    }
    if proposals
        .proposals
        .iter()
        .any(|proposal| proposal.source_kind == LearningSourceKind::Skill)
        && proposals.skill_repository_path.is_none()
    {
        return Err(invalid(
            "Learning skillRepositoryPath is required for Skill proposals",
        ));
    }
    let mut ids = HashSet::new();
    let mut proposal_sha256 = Vec::with_capacity(proposals.proposals.len());
    for proposal in &proposals.proposals {
        if proposal.proposal_id.trim().is_empty() || !ids.insert(proposal.proposal_id.as_str()) {
            return Err(invalid("Learning proposalIds must be nonempty and unique"));
        }
        if proposal.target_file_path.trim().is_empty()
            || proposal.causal_rationale.trim().is_empty()
            || proposal.minimal_edit.trim().is_empty()
        {
            return Err(invalid(
                "Learning proposal contains an empty required field",
            ));
        }
        if !Path::new(&proposal.target_file_path).is_absolute() {
            return Err(invalid("Learning targetFilePath must be absolute"));
        }
        if let Some(repository) = &proposal.target_repository {
            canonical_directory(Path::new(repository), "Learning target repository")?;
        }
        proposal_sha256.push((
            proposal.proposal_id.clone(),
            bytes_hash(&serde_json::to_vec(proposal)?),
        ));
    }
    Ok(ValidatedLearningProposals {
        proposals,
        proposals_sha256: bytes_hash(bytes),
        proposal_sha256,
    })
}

fn validate_adjustment(
    proposal: &LearningProposal,
    approved: &ApprovedLearningChange,
) -> Result<(), AppError> {
    let repository_changed =
        proposal.target_repository.as_deref() != Some(&approved.target_repository);
    let changed = repository_changed
        || proposal.target_file_path != approved.target_file_path
        || proposal.minimal_edit != approved.approved_edit;
    let summary_valid = approved
        .user_adjustment_summary
        .as_deref()
        .is_some_and(|summary| !summary.trim().is_empty());
    if changed != approved.user_adjusted || approved.user_adjusted && !summary_valid {
        return Err(invalid(
            "Learning approval adjustment flag and summary do not match proposal drift",
        ));
    }
    if !approved.user_adjusted && approved.user_adjustment_summary.is_some() {
        return Err(invalid(
            "Unadjusted learning approval must not carry an adjustment summary",
        ));
    }
    if approved.approved_edit.trim().is_empty() {
        return Err(invalid("Approved learning edit must not be empty"));
    }
    Ok(())
}

fn validate_target(
    proposals: &LearningProposals,
    proposal: &LearningProposal,
    approved: &ApprovedLearningChange,
    snapshot: &InstructionSourceSnapshot,
) -> Result<(), AppError> {
    let target_repository = canonical_directory(
        Path::new(&approved.target_repository),
        "Learning target repository",
    )?;
    let target_file = resolve_existing_ancestor(Path::new(&approved.target_file_path))?;
    if target_file == target_repository || !target_file.starts_with(&target_repository) {
        return Err(invalid("Learning target file escapes target repository"));
    }
    let authorized = match proposal.source_kind {
        LearningSourceKind::ReviewedRepo => proposals
            .reviewed_repository_path
            .as_deref()
            .map(|path| canonical_directory(Path::new(path), "Reviewed repository"))
            .transpose()?
            .is_some_and(|repository| repository == target_repository),
        LearningSourceKind::AuthorizedRepoInstructions => snapshot
            .repository_root
            .as_ref()
            .map(canonical_root)
            .transpose()?
            .is_some_and(|repository| repository == target_repository),
        LearningSourceKind::UserInstructions => snapshot
            .roots
            .iter()
            .map(root_authorizes_repository)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .any(|repository| repository == target_repository),
        LearningSourceKind::Skill => {
            let skill_repository = proposals
                .skill_repository_path
                .as_deref()
                .ok_or_else(|| invalid("Learning skillRepositoryPath is missing"))?;
            skill_repository_root(Path::new(skill_repository))? == target_repository
        }
    };
    if !authorized {
        return Err(invalid(
            "Learning target repository is not authorized by its source",
        ));
    }
    Ok(())
}

fn root_authorizes_repository(root: &InstructionSourceRoot) -> Result<PathBuf, AppError> {
    let root = canonical_root(root)?;
    Ok(git_root(&root).unwrap_or(root))
}

fn canonical_root(root: &InstructionSourceRoot) -> Result<PathBuf, AppError> {
    canonical_directory(Path::new(&root.path), "Instruction source root")
}

/// Resolves the Git root that owns an explicitly configured skill directory.
fn skill_repository_root(path: &Path) -> Result<PathBuf, AppError> {
    let directory = canonical_directory(path, "Skill repository")?;
    git_root(&directory).ok_or_else(|| invalid("Skill repository is not inside a Git repository"))
}

fn git_root(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        if ancestor.join(".git").exists() {
            return fs::canonicalize(ancestor).ok();
        }
    }
    None
}

fn canonical_file(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(invalid(format!("{label} path must be absolute")));
    }
    let path = fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot resolve {label}"),
            error,
        )
    })?;
    if !path.is_file() {
        return Err(invalid(format!("{label} path must name a file")));
    }
    Ok(path)
}

fn canonical_directory(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(invalid(format!("{label} path must be absolute")));
    }
    let path = fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot resolve {label}"),
            error,
        )
    })?;
    if !path.is_dir() {
        return Err(invalid(format!("{label} path must name a directory")));
    }
    Ok(path)
}

fn resolve_existing_ancestor(path: &Path) -> Result<PathBuf, AppError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(invalid(
            "Learning target file path must be normalized and absolute",
        ));
    }
    let mut existing = path.to_path_buf();
    let mut missing = Vec::new();
    loop {
        match fs::canonicalize(&existing) {
            Ok(existing) => {
                let mut resolved = existing;
                for component in missing.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(
                    existing
                        .file_name()
                        .ok_or_else(|| invalid("Learning target has no existing ancestor"))?
                        .to_owned(),
                );
                existing.pop();
            }
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot resolve learning target ancestor",
                    error,
                )
                .into());
            }
        }
    }
}

fn path_text(path: &Path) -> Result<String, AppError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("Bound path is not valid UTF-8"))
}

fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}
