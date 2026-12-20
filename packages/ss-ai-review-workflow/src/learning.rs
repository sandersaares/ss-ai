//! Authority-bound learning proposal and approval contracts.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use schemars::transform::Transform;
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{Clock, FileTransaction, caused_by, fail, read_bytes};

use crate::focus_area_generation::{self, OperationLock};
use crate::instruction_sources::{self, InstructionSourceRoot, InstructionSourceSnapshot};
use crate::workflow_plan::parse_json;

/// Identifies the authority that owns one learning target.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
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
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = LearningProposalsSchema)]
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
    #[schemars(extend("const" = 1))]
    pub schema_version: u32,
    /// Absolute session-state directory that owns the proposal.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub session_state: String,
    /// Exact source snapshot record used to derive the proposal.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub source_snapshot_path: String,
    /// Frozen identity from the source snapshot record.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub snapshot_identity: String,
    /// Reviewed repository path when review-repository learning is possible.
    #[serde(deserialize_with = "required_nullable")]
    #[schemars(pattern(r"\S"))]
    pub reviewed_repository_path: Option<String>,
    /// Skill repository path when skill-owned learning is possible.
    #[serde(default)]
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub skill_repository_path: Option<String>,
    /// Proposals presented to the approval authority.
    pub proposals: Vec<LearningProposal>,
}

/// Describes one minimal learning edit for coordinator presentation.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = LearningProposalSchema)]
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
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub proposal_id: String,
    /// Authorized repository when known before user approval.
    #[serde(deserialize_with = "required_nullable")]
    #[schemars(pattern(r"\S"))]
    pub target_repository: Option<String>,
    /// Absolute destination path for the proposed edit.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub target_file_path: String,
    /// Authority source that authorizes this target.
    pub source_kind: LearningSourceKind,
    /// Evidence connecting the review outcome to the proposed edit.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub causal_rationale: String,
    /// Minimal edit presented to the approval authority.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub minimal_edit: String,
}

/// Binds user-approved edits to the exact coordinator-presented proposal bytes.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public document has a fixed schema"
)]
pub struct ApprovedLearningPlan {
    /// Version of the approval plan contract.
    #[schemars(extend("const" = 1))]
    pub schema_version: u32,
    /// Absolute path of the presented proposal document.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub proposals_path: String,
    /// SHA-256 digest of the exact proposal document bytes.
    #[schemars(pattern("^[A-F0-9]{64}$"))]
    pub proposals_sha256: String,
    /// Explicitly approved learning changes.
    pub approved: Vec<ApprovedLearningChange>,
}

/// Binds one approved edit to its original proposal and any user adjustment.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = ApprovedLearningChangeSchema)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public record has a fixed schema"
)]
pub struct ApprovedLearningChange {
    /// Proposal selected from the frozen presentation.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub proposal_id: String,
    /// SHA-256 digest of the proposal plus its resolved authorization paths.
    #[schemars(pattern("^[A-F0-9]{64}$"))]
    pub proposal_sha256: String,
    /// Authorized repository selected for this edit.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub target_repository: String,
    /// Absolute destination selected for this edit.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub target_file_path: String,
    /// Exact edit authorized for application.
    #[schemars(length(min = 1), pattern(r"\S"))]
    pub approved_edit: String,
    /// Whether the user changed any substantive presented value.
    pub user_adjusted: bool,
    /// Required explanation for a user-adjusted value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_adjustment_summary: Option<String>,
}

/// Supplies user-authorized overrides for one proposal selected in a plan.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The persisted type name is part of the requested learning-plan contract"
)]
#[expect(
    clippy::exhaustive_structs,
    reason = "Every adjustment field is part of the approval boundary"
)]
pub struct LearningPlanAdjustment {
    /// Proposal selected by the user.
    pub proposal_id: String,
    /// Optional replacement repository target.
    pub target_repository: Option<String>,
    /// Optional replacement file target.
    pub target_file_path: Option<String>,
    /// Optional replacement edit text.
    pub approved_edit: Option<String>,
    /// Required explanation when a resolved value differs.
    pub user_adjustment_summary: Option<String>,
}

/// Adds the authority-dependent path requirement to proposal schemas.
#[derive(Clone, Copy, Debug)]
struct LearningProposalsSchema;

impl Transform for LearningProposalsSchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_schema_field(schema, "reviewedRepositoryPath");
        schema.insert(
            "allOf".into(),
            serde_json::json!([{
                "if": {
                    "properties": {
                        "proposals": {
                            "contains": {
                                "properties": { "sourceKind": { "const": "skill" } },
                                "required": ["sourceKind"]
                            }
                        }
                    }
                },
                "then": { "required": ["skillRepositoryPath"] }
            }]),
        );
    }
}

/// Marks a proposal target as required while retaining its null variant.
#[derive(Clone, Copy, Debug)]
struct LearningProposalSchema;

impl Transform for LearningProposalSchema {
    fn transform(&mut self, schema: &mut Schema) {
        require_schema_field(schema, "targetRepository");
    }
}

/// Encodes the nullable explanation contract for user-adjusted approvals.
#[derive(Clone, Copy, Debug)]
struct ApprovedLearningChangeSchema;

impl Transform for ApprovedLearningChangeSchema {
    fn transform(&mut self, schema: &mut Schema) {
        schema.insert(
            "allOf".into(),
            serde_json::json!([
                {
                    "if": {
                        "properties": { "userAdjusted": { "const": true } },
                        "required": ["userAdjusted"]
                    },
                    "then": {
                        "properties": {
                            "userAdjustmentSummary": {
                                "type": "string",
                                "minLength": 1,
                                "pattern": "\\S"
                            }
                        },
                        "required": ["userAdjustmentSummary"]
                    }
                },
                {
                    "if": {
                        "properties": { "userAdjusted": { "const": false } },
                        "required": ["userAdjusted"]
                    },
                    "then": {
                        "properties": {
                            "userAdjustmentSummary": { "type": "null" }
                        }
                    }
                }
            ]),
        );
    }
}

/// Deserializes a nullable field that the persisted contract requires to be present.
fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// Marks a nullable property as required without removing its null variant.
fn require_schema_field(schema: &mut Schema, field: &'static str) {
    let required = schema
        .ensure_object()
        .entry("required".to_owned())
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .expect("Schemars emits an array for required properties");
    required.push(serde_json::json!(field));
}

/// Supplies validated proposal bytes and user selections for plan creation.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The native builder consumes the complete approval-selection boundary"
)]
pub struct BuildLearningPlanOptions<'a> {
    /// Immutable validated proposal presentation.
    pub proposals_path: &'a Path,
    /// Destination for the approved plan.
    pub output_path: &'a Path,
    /// Proposal IDs approved verbatim by the user.
    pub proposal_ids: &'a [String],
    /// Optional JSON array of substantive user adjustments.
    pub adjustments_path: Option<&'a Path>,
    /// Whether an existing approved plan may be replaced.
    pub replace: bool,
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
    /// Snapshot source path bound to each proposal when presentation retained it.
    pub proposal_source_path: Vec<(String, Option<String>)>,
}

/// Retains the operation lock and exact snapshot used for proposal validation.
struct LockedLearningProposals {
    /// Proposal values and digests validated while the snapshot remained stable.
    validated: ValidatedLearningProposals,
    /// Exact snapshot record used by subsequent approval-target validation.
    snapshot: InstructionSourceSnapshot,
    /// Session guard preventing replacement or mutation during dependent work.
    _operation: OperationLock,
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
    let locked = validate_learning_proposal_bytes(&bytes, clock)?;
    Ok(locked.validated)
}

/// Builds an approved learning plan from validated proposals and user choices.
///
/// # Errors
///
/// Returns an error for stale or invalid proposals, unknown or duplicate
/// selections, unauthorized targets, missing adjustment details, or output
/// conflicts.
pub fn build_approved_learning_plan(
    options: &BuildLearningPlanOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let proposals_path = canonical_file(options.proposals_path, "Learning proposals")?;
    let proposal_bytes = read_bytes(&proposals_path, clock)?
        .ok_or_else(|| invalid("Learning proposals are missing"))?;
    let locked @ LockedLearningProposals { .. } =
        validate_learning_proposal_bytes(&proposal_bytes, clock)?;
    let adjustments: Vec<LearningPlanAdjustment> = match options.adjustments_path {
        Some(path) => {
            let bytes = read_bytes(&canonical_file(path, "Learning adjustments")?, clock)?
                .ok_or_else(|| invalid("Learning adjustments are missing"))?;
            serde_json::from_slice(&bytes).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid learning adjustments",
                    error,
                )
            })?
        }
        None => Vec::new(),
    };
    let validated = &locked.validated;
    let proposal_by_id = validated
        .proposals
        .proposals
        .iter()
        .map(|proposal| (proposal.proposal_id.as_str(), proposal))
        .collect::<std::collections::HashMap<_, _>>();
    let digest_by_id = validated
        .proposal_sha256
        .iter()
        .map(|(id, digest)| (id.as_str(), digest.as_str()))
        .collect::<std::collections::HashMap<_, _>>();
    let source_by_id = validated
        .proposal_source_path
        .iter()
        .map(|(id, path)| (id.as_str(), path.as_deref()))
        .collect::<std::collections::HashMap<_, _>>();
    let mut selected = HashSet::new();
    let mut adjustments_by_id = std::collections::HashMap::new();
    for id in options.proposal_ids {
        if id.trim().is_empty() || !proposal_by_id.contains_key(id.as_str()) {
            return Err(invalid("Learning selection references an unknown proposal"));
        }
        if !selected.insert(id.as_str()) {
            return Err(invalid(
                "Learning selection contains a duplicate proposalId",
            ));
        }
    }
    for adjustment in &adjustments {
        if adjustment.proposal_id.trim().is_empty()
            || !proposal_by_id.contains_key(adjustment.proposal_id.as_str())
        {
            return Err(invalid(
                "Learning adjustment references an unknown proposal",
            ));
        }
        if !selected.insert(adjustment.proposal_id.as_str())
            || adjustments_by_id
                .insert(adjustment.proposal_id.as_str(), adjustment)
                .is_some()
        {
            return Err(invalid(
                "Learning selections contain a duplicate proposalId",
            ));
        }
    }
    if selected.is_empty() {
        return Err(invalid(
            "Learning plan requires at least one approved proposal",
        ));
    }
    let mut approved = Vec::new();
    for proposal in &validated.proposals.proposals {
        if !selected.contains(proposal.proposal_id.as_str()) {
            continue;
        }
        let adjustment = adjustments_by_id
            .get(proposal.proposal_id.as_str())
            .copied();
        let target_repository = adjustment
            .and_then(|entry| entry.target_repository.as_deref())
            .or(proposal.target_repository.as_deref())
            .ok_or_else(|| invalid("Approved learning proposal requires targetRepository"))?;
        let target_file_path = adjustment
            .and_then(|entry| entry.target_file_path.as_deref())
            .unwrap_or(&proposal.target_file_path);
        let approved_edit = adjustment
            .and_then(|entry| entry.approved_edit.as_deref())
            .unwrap_or(&proposal.minimal_edit);
        if target_file_path.trim().is_empty() || approved_edit.trim().is_empty() {
            return Err(invalid(
                "Approved learning target and edit must be nonempty",
            ));
        }
        let user_adjusted = proposal.target_repository.as_deref() != Some(target_repository)
            || proposal.target_file_path != target_file_path
            || proposal.minimal_edit != approved_edit;
        let user_adjustment_summary = adjustment
            .and_then(|entry| entry.user_adjustment_summary.as_deref())
            .map(str::trim);
        if user_adjusted && !user_adjustment_summary.is_some_and(|summary| !summary.is_empty()) {
            return Err(invalid(
                "Adjusted learning proposal requires a userAdjustmentSummary",
            ));
        }
        if !user_adjusted && user_adjustment_summary.is_some() {
            return Err(invalid(
                "Unadjusted learning proposal must not carry an adjustment summary",
            ));
        }
        let change = ApprovedLearningChange {
            proposal_id: proposal.proposal_id.clone(),
            proposal_sha256: digest_by_id
                .get(proposal.proposal_id.as_str())
                .ok_or_else(|| invalid("Learning proposal digest is missing"))?
                .to_string(),
            target_repository: target_repository.to_owned(),
            target_file_path: target_file_path.to_owned(),
            approved_edit: approved_edit.to_owned(),
            user_adjusted,
            user_adjustment_summary: user_adjusted
                .then(|| {
                    user_adjustment_summary
                        .map(str::to_owned)
                        .ok_or_else(|| invalid("Learning adjustment summary is missing"))
                })
                .transpose()?,
        };
        validate_adjustment(proposal, &change)?;
        validate_target(
            &validated.proposals,
            proposal,
            &change,
            &locked.snapshot,
            source_by_id
                .get(proposal.proposal_id.as_str())
                .copied()
                .flatten(),
        )?;
        approved.push(change);
    }
    let output_path = canonical_output_path(options.output_path)?;
    let transaction = FileTransaction::open_existing_parent(&output_path, clock)?;
    if transaction.read_bytes()?.is_some() && !options.replace {
        return Err(invalid(
            "Approved learning plan already exists; pass --replace to overwrite",
        ));
    }
    let plan = ApprovedLearningPlan {
        schema_version: 1,
        proposals_path: path_text(&proposals_path)?,
        proposals_sha256: validated.proposals_sha256.clone(),
        approved,
    };
    transaction.write_bytes(&serde_json::to_vec(&plan)?)?;
    Ok(json!({
        "status": "Recorded",
        "planPath": path_text(&output_path)?,
        "proposalsPath": plan.proposals_path,
        "proposalsSha256": plan.proposals_sha256,
        "approvedCount": plan.approved.len(),
        "approvedProposalIds": plan.approved.iter().map(|change| &change.proposal_id).collect::<Vec<_>>()
    }))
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

fn validate_learning_plan_bytes(
    bytes: &[u8],
    path: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let value = parse_json(bytes)?;
    let plan: ApprovedLearningPlan = serde_json::from_value(value).map_err(|error| {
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
    let LockedLearningProposals {
        validated,
        snapshot,
        _operation,
    } = validate_learning_proposal_bytes(&proposal_bytes, clock)?;
    let digests: std::collections::HashMap<_, _> = validated.proposal_sha256.into_iter().collect();
    let proposals: std::collections::HashMap<_, _> = validated
        .proposals
        .proposals
        .iter()
        .map(|proposal| (proposal.proposal_id.as_str(), proposal))
        .collect();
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
        let source_path = validated
            .proposal_source_path
            .iter()
            .find(|(id, _)| id == &approved.proposal_id)
            .and_then(|(_, path)| path.as_deref());
        validate_target(
            &validated.proposals,
            proposal,
            approved,
            &snapshot,
            source_path,
        )?;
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
) -> Result<LockedLearningProposals, AppError> {
    let mut document = parse_json(bytes)?;
    let proposal_source_path = document
        .get_mut("proposals")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("Learning proposals list is missing"))?
        .iter_mut()
        .map(|proposal| {
            let id = proposal
                .get("proposalId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let source_path = proposal
                .as_object_mut()
                .ok_or_else(|| invalid("Learning proposal must be an object"))?
                .remove("sourcePath")
                .map(|value| {
                    value
                        .as_str()
                        .filter(|path| !path.trim().is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| invalid("Learning proposal sourcePath must be nonempty"))
                })
                .transpose()?;
            Ok((id, source_path))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    let proposals: LearningProposals = serde_json::from_value(document).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid learning proposals",
            error,
        )
    })?;
    if proposals.schema_version != 1 {
        return Err(invalid("Invalid learning proposals schema version"));
    }
    let session_state = canonical_directory(
        Path::new(&proposals.session_state),
        "Learning session state",
    )?;
    let operation = OperationLock::exclusive(&session_state, clock)?;
    let snapshot_path = canonical_file(
        Path::new(&proposals.source_snapshot_path),
        "Learning source snapshot",
    )?;
    if snapshot_path
        != canonical_file(
            &operation
                .session()
                .join(instruction_sources::SNAPSHOT_RECORD_FILE),
            "Learning source snapshot",
        )?
    {
        return Err(invalid(
            "Learning proposal snapshot path does not belong to sessionState",
        ));
    }
    let (snapshot, _) = focus_area_generation::read_active_snapshot_record_locked(
        &operation,
        &snapshot_path,
        clock,
    )?
    .ok_or_else(|| invalid("Learning source snapshot is not active"))?;
    if snapshot.snapshot_identity != proposals.snapshot_identity {
        return Err(invalid(
            "Learning proposal snapshot identity does not match",
        ));
    }
    let reviewed_repository = proposals
        .reviewed_repository_path
        .as_deref()
        .map(|path| canonical_directory(Path::new(path), "Reviewed repository"))
        .transpose()?;
    let skill_repository = proposals
        .skill_repository_path
        .as_deref()
        .map(|path| skill_repository_root(Path::new(path)))
        .transpose()?;
    if proposals
        .proposals
        .iter()
        .any(|proposal| proposal.source_kind == LearningSourceKind::AuthorizedRepoInstructions)
    {
        let repository_root = snapshot
            .repository_root
            .as_ref()
            .ok_or_else(|| invalid("Learning repository root is missing from the snapshot"))?;
        instruction_sources::verify_repository_root_provenance(
            repository_root,
            Path::new(&snapshot.source_directory),
        )?;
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
        let mut canonical_proposal = serde_json::to_value(proposal)?;
        let target_repository = proposal
            .target_repository
            .as_deref()
            .map(|path| canonical_directory(Path::new(path), "Learning target repository"))
            .transpose()?;
        let target_file = resolve_existing_ancestor(Path::new(&proposal.target_file_path))?;
        let authorization_repository = match proposal.source_kind {
            LearningSourceKind::ReviewedRepo => reviewed_repository.clone(),
            LearningSourceKind::Skill => skill_repository.clone(),
            LearningSourceKind::AuthorizedRepoInstructions => snapshot
                .repository_root
                .as_ref()
                .map(canonical_root)
                .transpose()?,
            LearningSourceKind::UserInstructions => None,
        };
        if let Some(object) = canonical_proposal.as_object_mut() {
            object.insert(
                "resolvedTargetRepository".to_owned(),
                serde_json::to_value(target_repository)?,
            );
            object.insert(
                "resolvedTargetFilePath".to_owned(),
                serde_json::to_value(target_file)?,
            );
            object.insert(
                "resolvedAuthorizationRepository".to_owned(),
                serde_json::to_value(authorization_repository)?,
            );
        }
        if let Some(source_path) = proposal_source_path
            .iter()
            .find(|(id, _)| id == &proposal.proposal_id)
            .and_then(|(_, path)| path.as_deref())
        {
            if !Path::new(source_path).is_absolute() {
                return Err(invalid("Learning proposal sourcePath must be absolute"));
            }
            if let Some(object) = canonical_proposal.as_object_mut() {
                object.insert(
                    "sourcePath".to_owned(),
                    Value::String(source_path.to_owned()),
                );
            }
        }
        proposal_sha256.push((
            proposal.proposal_id.clone(),
            bytes_hash(&serde_json::to_vec(&canonical_proposal)?),
        ));
    }
    Ok(LockedLearningProposals {
        validated: ValidatedLearningProposals {
            proposals,
            proposals_sha256: bytes_hash(bytes),
            proposal_sha256,
            proposal_source_path,
        },
        snapshot,
        _operation: operation,
    })
}

fn canonical_output_path(path: &Path) -> Result<PathBuf, AppError> {
    let file_name = path
        .file_name()
        .ok_or_else(|| invalid("Learning plan output requires a file name"))?;
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Learning plan output requires a parent directory"))?;
    Ok(canonical_directory(parent, "Learning plan output directory")?.join(file_name))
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
    source_path: Option<&str>,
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
            .map(|root| {
                instruction_sources::verify_repository_root_provenance(
                    root,
                    Path::new(&snapshot.source_directory),
                )?;
                canonical_root(root)
            })
            .transpose()?
            .is_some_and(|repository| repository == target_repository),
        LearningSourceKind::UserInstructions => {
            instruction_repository(
                snapshot,
                source_path.map(Path::new),
                Path::new(&proposal.target_file_path),
            )? == target_repository
        }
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

/// Resolves a learning target through one persisted source root to its repository owner.
fn instruction_repository(
    snapshot: &InstructionSourceSnapshot,
    source_path: Option<&Path>,
    target_file: &Path,
) -> Result<PathBuf, AppError> {
    let source_directory = canonical_directory(
        Path::new(&snapshot.source_directory),
        "Instruction source snapshot",
    )?;
    let excluded = source_directory
        .parent()
        .ok_or_else(|| invalid("Instruction source snapshot has no session directory"))?;

    if let Some(source_path) = source_path {
        let copied_file = canonical_file(source_path, "Learning instruction source snapshot")?;
        if !copied_file.starts_with(&source_directory) {
            return Err(invalid(
                "Learning sourcePath escapes the persisted instruction snapshot",
            ));
        }
        for root in &snapshot.roots {
            if root.file_count == 0 {
                continue;
            }
            let copied_root = canonical_directory(
                &source_directory.join(&root.prefix),
                "Instruction source snapshot root",
            )?;
            let Ok(relative) = copied_file.strip_prefix(&copied_root) else {
                continue;
            };
            instruction_sources::verify_external_root_provenance(root, excluded)?;
            let original_root = canonical_root(root)?;
            let original = canonical_file(
                &Path::new(&root.path).join(relative),
                "Original instruction source",
            )?;
            verify_instruction_copy(&copied_file, &original)?;
            return Ok(git_root(
                original
                    .parent()
                    .ok_or_else(|| invalid("Original instruction source has no parent"))?,
            )
            .unwrap_or(original_root));
        }
        return Err(invalid(
            "Learning sourcePath does not belong to a persisted source root",
        ));
    }

    let target_file = canonical_file(target_file, "Learning instruction source")?;
    for root in &snapshot.roots {
        if root.file_count == 0 {
            continue;
        }
        let copied_root = canonical_directory(
            &source_directory.join(&root.prefix),
            "Instruction source snapshot root",
        )?;
        let original_root = canonical_root(root)?;
        if let Some(mapped_original) = find_mapped_instruction(
            &copied_root,
            &copied_root,
            Path::new(&root.path),
            &target_file,
        )? {
            instruction_sources::verify_external_root_provenance(root, excluded)?;
            return Ok(git_root(
                mapped_original
                    .parent()
                    .ok_or_else(|| invalid("Original instruction source has no parent"))?,
            )
            .unwrap_or(original_root));
        }
    }

    Err(invalid(
        "Learning instruction source is not present in the persisted snapshot",
    ))
}

/// Finds the copied instruction whose relative spelling maps to the target original file.
fn find_mapped_instruction(
    copied_directory: &Path,
    copied_root: &Path,
    original_root: &Path,
    target_file: &Path,
) -> Result<Option<PathBuf>, AppError> {
    let mut entries = fs::read_dir(copied_directory)
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot enumerate instruction source snapshot",
                error,
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot enumerate instruction source snapshot",
                error,
            )
        })?;
    entries.sort_by_key(fs::DirEntry::file_name);

    for entry in entries {
        let copied = entry.path();
        let metadata = entry.file_type().map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
                "Cannot inspect instruction source snapshot entry",
                error,
            )
        })?;
        if metadata.is_dir() {
            if let Some(mapped) =
                find_mapped_instruction(&copied, copied_root, original_root, target_file)?
            {
                return Ok(Some(mapped));
            }
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        let relative = copied
            .strip_prefix(copied_root)
            .map_err(|_error| invalid("Instruction snapshot file escapes its persisted root"))?;
        let original = original_root.join(relative);
        let canonical_original = canonical_file(&original, "Original instruction source")?;
        if canonical_original != target_file {
            continue;
        }
        verify_instruction_copy(&copied, &canonical_original)?;
        return Ok(Some(canonical_original));
    }
    Ok(None)
}

/// Verifies that the live original still has the bytes retained in the persisted snapshot.
fn verify_instruction_copy(copied: &Path, original: &Path) -> Result<(), AppError> {
    let copied = fs::read(copied).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot read instruction source snapshot file",
            error,
        )
    })?;
    let original = fs::read(original).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot read original instruction source",
            error,
        )
    })?;
    if copied != original {
        return Err(invalid(
            "Original instruction source differs from the persisted snapshot",
        ));
    }
    Ok(())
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
