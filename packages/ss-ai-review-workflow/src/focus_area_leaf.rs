//! Typed, file-backed assignments for Phase 1 focus-area leaves.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use jiff::Timestamp;
use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, NativeProcess, ResourceLock, caused_by, fail, read_bytes,
};
use uuid::Uuid;

use crate::focus_area_expansion;
use crate::focus_area_generation::{self, OperationLock};
use crate::focus_area_map;
use crate::focus_area_map::PathScope;
use crate::focus_area_skeleton::{FocusAreaSkeleton, KnownReferenceAlternative};
use crate::focus_area_source::{SourceSnapshot, Span, decode_text};
use crate::focus_area_verify;
use crate::instruction_sources;
use crate::source_checkout::{ReviewSourceRecord, lock_optional_source_record};
use crate::worker_input::{
    ContinuationStage, FocusAreasContinuation, LeafOutcomeKind, MAX_OUTPUT_LIMIT, MIN_OUTPUT_LIMIT,
    ValidatedOutcome,
};

const SCHEMA_VERSION: u32 = 2;
/// Batch persistence version after profile-owned model selection.
const BATCH_MANIFEST_SCHEMA_VERSION: u32 = 3;
/// Version of the bounded nested-dispatch hand-back envelope.
const HANDBACK_SCHEMA_VERSION: u32 = 1;
/// Stable hand-back kind recognized by the workflow coordinator.
pub const HANDBACK_KIND: &str = "NESTED_TASK_DISPATCH_REQUIRED";
const DISPATCH_SCHEMA_VERSION: u32 = 4;
/// Version for generation-bound durable dispatch round records.
const VERIFICATION_ATTEMPTS_SCHEMA_VERSION: u32 = 5;
const MAX_VERIFICATION_SHARDS: usize = 16;
const VERIFICATION_STATUS_PAGE_LIMIT: usize = 50;
/// Upper bound for concurrently owned Phase 1 leaf work.
pub const MAX_PREP_LEAF_CONCURRENCY: u32 = 16;
const MAX_LEAF_ATTEMPTS: u32 = 3;
const MAX_LEAF_ID_BYTES: usize = 128;
const MAX_LEAF_PATH_BYTES: usize = 16 * 1024;
/// Directory name defined by the active-generation persistence layout.
const ACTIVE_GENERATIONS_DIRECTORY: &str = "fa";

/// Binds one registered reference to its immutable expansion inputs.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public assignment has a fixed schema"
)]
pub struct ReferenceExpansionAssignment {
    /// Version of the leaf assignment contract.
    pub schema_version: u32,
    /// Canonical installed review skill root.
    pub skill_root: String,
    /// Canonical `ss-ai` executable used for leaf commands.
    pub executable: String,
    /// Canonical error-recovery guide.
    pub error_recovery_path: String,
    /// Generation identifier resolved from the preparation directory.
    pub generation_id: String,
    /// Canonical private preparation directory.
    pub preparation_state: String,
    /// Verified source root available to the leaf, when source authority exists.
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub source_root: Option<String>,
    /// Verified pinned commit, when the source authority binds a pinned source.
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub pinned_commit: Option<String>,
    /// Verified source revision ordinal, when source authority exists.
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub source_generation: Option<u64>,
    /// Registered reference that the leaf expands.
    pub reference_id: String,
    /// Generation-local source identity snapshot.
    pub source_snapshot_path: String,
    /// Immutable expansion manifest used for reference lookups.
    pub expansion_manifest_path: String,
    /// Focus-area preparation guide consumed by the leaf.
    pub workflow_data_path: String,
    /// Focus-area data guide consumed by the leaf.
    pub focus_areas_guide_path: String,
    /// Recipe for applying reference expansions.
    pub expansion_recipe_path: String,
    /// Leaf-owned result draft path.
    pub result_output_path: String,
}

/// Binds one unavailable nested dispatch to a bounded continuation artifact.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The requested persisted schema type is named FocusAreaLeafHandbackRequest"
)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The hand-back envelope has a fixed bounded schema"
)]
pub struct FocusAreaLeafHandbackRequest {
    /// Version of the hand-back envelope.
    pub schema_version: u32,
    /// Continuation discriminator consumed by the coordinator.
    pub kind: String,
    /// Stable batch identifier.
    pub batch_id: String,
    /// Canonical immutable batch manifest path.
    pub batch_manifest_path: String,
    /// SHA-256 digest of the exact manifest bytes.
    pub batch_manifest_sha256: String,
    /// Active preparation identity.
    pub preparation_identity: String,
    /// Active generation identifier.
    pub generation_id: String,
    /// Canonical generation-local preparation directory.
    pub preparation_state: String,
    /// Batch stage requiring continuation.
    pub stage: FocusAreaLeafBatchStage,
    /// Coordinator gate to resume after nested dispatch.
    pub continuation_gate: String,
    /// Native custom-agent profile that owns model selection.
    pub agent_type: String,
    /// Required reasoning effort.
    pub reasoning_effort: String,
    /// Required model context tier when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tier: Option<String>,
    /// Count of dispatchable batch items at materialization.
    pub ready_item_count: usize,
    /// Technical reason native nested dispatch was unavailable.
    pub blocker: String,
}

/// Binds frozen source ranges and provenance to one categorization worker.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public assignment has a fixed schema"
)]
pub struct ChapterCategorizationAssignment {
    /// Version of the leaf assignment contract.
    pub schema_version: u32,
    /// Canonical installed review skill root.
    pub skill_root: String,
    /// Canonical `ss-ai` executable used for leaf commands.
    pub executable: String,
    /// Canonical error-recovery guide.
    pub error_recovery_path: String,
    /// Generation identifier resolved from the preparation directory.
    pub generation_id: String,
    /// Canonical private preparation directory.
    pub preparation_state: String,
    /// Stable worker identifier used only for coordination.
    pub worker_id: String,
    /// Destination for the worker's partial focus-area map.
    pub output_part_path: String,
    /// Generation-local source identity snapshot.
    pub source_snapshot_path: String,
    /// Immutable expansion manifest used to validate reference identities.
    pub expansion_manifest_path: String,
    /// Installed focus-area format guide.
    pub format_guide_path: String,
    /// Focus-area map schema used to validate the output.
    pub map_schema_path: String,
    /// Recipe for validating a focus-area map.
    pub validate_map_recipe_path: String,
    /// Frozen source chapters assigned to this worker.
    pub chapters: Vec<CategorizationChapterSpec>,
}

/// Inputs for materializing a bounded nested-dispatch hand-back request.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The CLI supplies every independent hand-back authority input"
)]
pub struct PrepareFocusAreaLeafHandbackOptions<'a> {
    /// Active generation-local preparation directory.
    pub preparation_state: &'a Path,
    /// Immutable leaf batch manifest.
    pub batch_manifest_path: &'a Path,
    /// Installed review skill root.
    pub skill_root: &'a Path,
    /// `ss-ai` executable bound to leaf validation.
    pub executable: &'a Path,
    /// Optional coordinator continuation gate override.
    pub continuation_gate: Option<&'a str>,
    /// Exact technical blocker requiring parent-session dispatch.
    pub blocker: &'a str,
    /// Immutable destination for the hand-back request.
    pub output_path: &'a Path,
}

/// Describes one frozen source range assigned for categorization.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public chapter has a fixed schema"
)]
pub struct CategorizationChapterSpec {
    /// Stable chapter identifier, unique within the assignment.
    pub chapter_id: String,
    /// Absolute raw-source path or path relative to `instruction-set-raw`.
    pub source_path: String,
    /// First included source line.
    pub start_line: NonZeroU64,
    /// Last included source line.
    pub end_line: NonZeroU64,
    /// Exact raw-source content span.
    pub content_span: Span,
    /// Canonical source provenance when native preparation can derive it.
    pub canonical_sources: Option<Vec<Span>>,
    /// Whether the worker must map edited direct source lines explicitly.
    pub requires_explicit_source_mapping: bool,
    /// True YAML frontmatter inherited by this source file.
    pub frontmatter_span: Option<Span>,
    /// Non-substantive file-level preamble inherited by this chapter.
    pub structural_preamble_span: Option<Span>,
    /// `applyTo` globs extracted from true YAML frontmatter.
    pub extracted_apply_to_globs: Vec<String>,
    /// Conservative file-level necessary path filter.
    pub necessary_path_scope_candidate: Option<PathScope>,
    /// Finalized reference alternatives covering the content.
    pub known_reference_alternatives: Vec<KnownReferenceAlternative>,
    /// Whether the chapter exists only in expanded output.
    pub expanded_only: bool,
}

/// Selects the fast path or ordinary shard behavior for scope verification.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The leaf mode set is a fixed protocol"
)]
pub enum VerificationShardMode {
    /// Confirm an intentionally empty map and then finalize it.
    EmptyMapConfirm,
    /// Verify one category and finalize the complete map in one leaf.
    SingleCategoryVerifyAndFinalize,
    /// Verify only the categories assigned to this shard.
    CategoryShard,
}

/// Binds one immutable category partition to a verification leaf.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public assignment has a fixed schema"
)]
pub struct ScopeVerificationShardAssignment {
    /// Version of the leaf assignment contract.
    pub schema_version: u32,
    /// Canonical installed review skill root.
    pub skill_root: String,
    /// Canonical `ss-ai` executable used for leaf commands.
    pub executable: String,
    /// Canonical error-recovery guide.
    pub error_recovery_path: String,
    /// Installed focus-area format guide.
    pub format_guide_path: String,
    /// Focus-area data guide consumed by the leaf.
    pub focus_areas_guide_path: String,
    /// Recipe for inspecting the focus-area map.
    pub inspect_map_recipe_path: String,
    /// Recipe for persisting verification results.
    pub update_verification_recipe_path: String,
    /// Generation identifier resolved from the preparation directory.
    pub generation_id: String,
    /// Canonical private preparation directory.
    pub preparation_state: String,
    /// Exact focus-area map inspected by the leaf.
    pub map_path: String,
    /// SHA-256 digest of the exact map bytes.
    pub map_sha256: String,
    /// Selected verification behavior.
    pub mode: VerificationShardMode,
    /// Stable shard identifier.
    pub shard_id: String,
    /// Durable attempt identifier for dispatch reconciliation.
    pub attempt_name: String,
    /// Complete category subset owned by this shard.
    pub category_ids: Vec<String>,
    /// Exact changed chapters this shard must adjudicate.
    pub target_chapters: Vec<VerificationChapterTarget>,
    /// Leaf-owned verification draft path.
    pub draft_input_path: String,
}

/// Binds one changed chapter to its exact semantic digest.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The verification assignment has a fixed digest-bound schema"
)]
pub struct VerificationChapterTarget {
    /// Stable chapter identity.
    pub chapter_id: String,
    /// Category identity retained for rendered comparison.
    pub category_id: String,
    /// Exact semantic digest the worker observed.
    pub expected_digest: String,
}

/// Binds the whole-map final verification to one leaf.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public assignment has a fixed schema"
)]
pub struct ScopeVerificationFinalizerAssignment {
    /// Version of the leaf assignment contract.
    pub schema_version: u32,
    /// Canonical installed review skill root.
    pub skill_root: String,
    /// Canonical `ss-ai` executable used for leaf commands.
    pub executable: String,
    /// Canonical error-recovery guide.
    pub error_recovery_path: String,
    /// Installed focus-area format guide.
    pub format_guide_path: String,
    /// Focus-area data guide consumed by the leaf.
    pub focus_areas_guide_path: String,
    /// Recipe for inspecting the focus-area map.
    pub inspect_map_recipe_path: String,
    /// Recipe for persisting verification results.
    pub update_verification_recipe_path: String,
    /// Generation identifier resolved from the preparation directory.
    pub generation_id: String,
    /// Canonical private preparation directory.
    pub preparation_state: String,
    /// Exact focus-area map inspected by the leaf.
    pub map_path: String,
    /// SHA-256 digest of the exact map bytes.
    pub map_sha256: String,
    /// Durable identifier for this finalizer attempt.
    pub attempt_name: String,
    /// Leaf-owned finalizer draft path.
    pub draft_input_path: String,
}

/// Selects a durable subset of categories for repair re-verification.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public selection has a fixed schema"
)]
pub struct CategorySelection {
    /// Version of the selection contract.
    pub schema_version: u32,
    /// SHA-256 digest of the map to which the selection applies.
    pub map_sha256: String,
    /// Unique categories selected for re-verification.
    pub category_ids: Vec<String>,
}

/// Selects the Phase 1 operation represented by one immutable leaf batch.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The batch protocol supports a fixed set of preparation stages"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The requested persisted schema type is named FocusAreaLeafBatchStage"
)]
pub enum FocusAreaLeafBatchStage {
    /// Expand immutable registered-reference inputs.
    ReferenceExpansion,
    /// Categorize disjoint frozen source chapters.
    ChapterCategorization,
    /// Verify one durable partition of focus-area map categories.
    ScopeVerificationShard,
    /// Verify the exact whole-map final state.
    ScopeVerificationFinalizer,
}

/// Binds one leaf assignment and its expected durable output to a batch.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public batch item has a fixed schema"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The requested persisted schema type is named FocusAreaLeafBatchItem"
)]
pub struct FocusAreaLeafBatchItem {
    /// Stable item identity unique within this batch.
    pub item_id: String,
    /// Durable stage attempt identity used for reconciliation.
    pub attempt_name: String,
    /// Canonical absolute immutable assignment path.
    pub assignment_path: String,
    /// SHA-256 digest of the exact assignment bytes.
    pub assignment_sha256: String,
    /// Canonical absolute path at which the leaf publishes output.
    pub expected_output_path: String,
}

/// Immutable authority and workload metadata for a leaf dispatch batch.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public batch manifest has a fixed schema"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The requested persisted schema type is named FocusAreaLeafBatchManifest"
)]
pub struct FocusAreaLeafBatchManifest {
    /// Batch schema version.
    pub schema_version: u32,
    /// Stable opaque batch identifier.
    pub batch_id: String,
    /// Preparation identity that owns the active generation.
    pub preparation_identity: String,
    /// Active generation bound by every item.
    pub generation_id: String,
    /// Canonical absolute preparation directory.
    pub preparation_state: String,
    /// Canonical generation-local instruction source snapshot.
    pub source_snapshot_path: String,
    /// Stage shared by every item.
    pub stage: FocusAreaLeafBatchStage,
    /// Exact map digest for verification batches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_sha256: Option<String>,
    /// Active verification round for shard batches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_id: Option<String>,
    /// Maximum number of live dispatch records.
    pub max_concurrency: u32,
    /// Native task agent type.
    pub agent_type: String,
    /// Reasoning effort selected for every leaf.
    pub reasoning_effort: String,
    /// Optional model context tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tier: Option<String>,
    /// Immutable assignments in canonical dispatch order.
    pub items: Vec<FocusAreaLeafBatchItem>,
}

/// Durable ownership state for one batch item.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The dispatch journal has a fixed schema"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The requested ownership state type is FocusAreaLeafDispatchState"
)]
pub enum FocusAreaLeafDispatchState {
    /// No ownership attempt has started.
    Pending,
    /// The orchestrator claimed the item before agent acknowledgement.
    Dispatching,
    /// The assigned agent acknowledged ownership.
    Active,
    /// Agent ownership may exist, and the slot remains occupied.
    Uncertain,
    /// A durable stage outcome completed.
    Completed,
    /// The latest attempt failed and may be retried within the cap.
    Failed,
}

/// Durable dispatch ownership for one batch item.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The dispatch journal item has a fixed schema"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The requested ownership item type is FocusAreaLeafDispatchItem"
)]
pub struct FocusAreaLeafDispatchItem {
    /// Stable batch item identity.
    pub item_id: String,
    /// Durable assignment attempt identity.
    pub attempt_name: String,
    /// Digest binding this ownership record to its assignment.
    pub assignment_sha256: String,
    /// Current ownership state.
    pub state: FocusAreaLeafDispatchState,
    /// Agent identity after acknowledgement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Opaque binding for the current ownership attempt.
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub dispatch_attempt_token: Option<String>,
    /// Total ownership attempts consumed by the item.
    pub attempt_count: u32,
    /// Instant at which the current attempt was claimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_at_utc: Option<String>,
    /// Instant at which the current agent acknowledged ownership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_at_utc: Option<String>,
    /// Instant at which the current attempt resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_utc: Option<String>,
    /// Completed and current ownership windows for every attempt.
    pub attempts: Vec<FocusAreaLeafDispatchAttemptWindow>,
}

/// Preserves the timestamps belonging to one ownership attempt.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The attempt window is a fixed persisted dispatch contract"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The public persisted window name identifies its dispatch scope"
)]
pub struct FocusAreaLeafDispatchAttemptWindow {
    /// Opaque token binding this window to one intent.
    pub dispatch_attempt_token: String,
    /// Instant at which the attempt was claimed.
    pub claimed_at_utc: String,
    /// Instant at which the agent acknowledged ownership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_at_utc: Option<String>,
    /// Instant at which the attempt reached a terminal outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_utc: Option<String>,
}

/// Atomically replaced ownership journal for a leaf batch.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The dispatch journal has a fixed schema"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The requested persisted schema type is FocusAreaLeafBatchDispatch"
)]
pub struct FocusAreaLeafBatchDispatch {
    /// Dispatch schema version.
    pub schema_version: u32,
    /// Bound batch identity.
    pub batch_id: String,
    /// Largest live ownership count observed across transitions.
    pub max_observed_concurrency: u32,
    /// Per-item durable ownership.
    pub items: Vec<FocusAreaLeafDispatchItem>,
    /// Durable reconciliation evidence for a completed batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciled: Option<FocusAreaLeafBatchReconciliation>,
}

/// Binds a completed batch outcome to the exact map used for reconciliation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The public reconciliation record has a fixed schema"
)]
#[expect(
    clippy::module_name_repetitions,
    reason = "The requested persisted schema type identifies its focus-area leaf batch scope"
)]
pub struct FocusAreaLeafBatchReconciliation {
    /// Exact map digest for verification stages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_sha256: Option<String>,
    /// Instant at which the batch outcome was durably reconciled.
    pub reconciled_at_utc: String,
    /// Durable leaf outcome.
    pub outcome: LeafOutcomeKind,
    /// Number of assignments completed without repair.
    pub completed_count: u32,
    /// Number of assignments that require owner repair.
    pub needs_repair_count: u32,
}

/// Arguments for creating a reference-expansion leaf assignment.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI constructs this request directly"
)]
pub struct PrepareReferenceExpansionOptions<'a> {
    /// Canonical private preparation directory.
    pub preparation_state: &'a Path,
    /// Registered reference identity.
    pub reference_id: &'a str,
    /// Installed review skill root.
    pub skill_root: &'a Path,
    /// `ss-ai` executable bound to the assignment.
    pub executable: &'a Path,
    /// Leaf-owned result draft path.
    pub output_path: &'a Path,
}

/// Arguments for creating balanced categorization assignments from the active skeleton.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI constructs this fixed shard request"
)]
pub struct PrepareCategorizationShardsOptions<'a> {
    /// Canonical private generation directory.
    pub preparation_state: &'a Path,
    /// Installed review skill root.
    pub skill_root: &'a Path,
    /// `ss-ai` executable bound to every assignment.
    pub executable: &'a Path,
    /// Exclusive numeric assignment cursor from a previous response.
    pub after: Option<usize>,
    /// Maximum number of assignment descriptors in the response.
    pub limit: NonZeroUsize,
    /// Serialized response byte budget.
    pub max_bytes: usize,
}

/// Immutable list of categorization assignments bound to one active skeleton.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CategorizationShardManifest {
    /// Manifest format version.
    schema_version: u32,
    /// Active generation identity.
    generation_id: String,
    /// Digest of the exact active skeleton.
    skeleton_sha256: String,
    /// Stable bounded descriptors for every generated assignment.
    assignments: Vec<CategorizationShardDescriptor>,
}

/// Constant-size dispatch metadata for one categorization assignment.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CategorizationShardDescriptor {
    /// Stable worker identifier.
    worker_id: String,
    /// Canonical immutable assignment path.
    assignment_path: String,
    /// Digest of the exact assignment bytes.
    assignment_sha256: String,
    /// Chapter count owned by this assignment.
    chapter_count: usize,
    /// Constant-size O(1) runtime dispatch prompt.
    dispatch_prompt: String,
}

/// Arguments for preparing a paged scope-verification dispatch.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI constructs this request directly"
)]
pub struct PrepareVerificationShardsOptions<'a> {
    /// Canonical private preparation directory.
    pub preparation_state: &'a Path,
    /// Exact focus-area map to verify.
    pub map_path: &'a Path,
    /// Installed review skill root.
    pub skill_root: &'a Path,
    /// `ss-ai` executable bound to the assignment.
    pub executable: &'a Path,
    /// Optional immutable targeted-repair selection.
    pub selection_path: Option<&'a Path>,
    /// Opaque cursor returned as `nextAfter` by the previous page.
    pub after: Option<&'a str>,
    /// Maximum number of descriptors in the response.
    pub limit: NonZeroUsize,
    /// Serialized response byte budget.
    pub max_bytes: usize,
}

/// Arguments for preparing the whole-map verification finalizer.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI constructs this request directly"
)]
pub struct PrepareVerificationFinalizerOptions<'a> {
    /// Canonical private preparation directory.
    pub preparation_state: &'a Path,
    /// Exact focus-area map to finalize.
    pub map_path: &'a Path,
    /// Installed review skill root.
    pub skill_root: &'a Path,
    /// `ss-ai` executable bound to the assignment.
    pub executable: &'a Path,
}

/// Inputs for immutable batch preparation.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The internal CLI constructs the fixed batch request"
)]
pub struct PrepareFocusAreaLeafBatchOptions<'a> {
    /// Canonical private preparation directory.
    pub preparation_state: &'a Path,
    /// Stage shared by every item.
    pub stage: FocusAreaLeafBatchStage,
    /// Installed review skill root.
    pub skill_root: &'a Path,
    /// `ss-ai` executable bound to individual assignments.
    pub executable: &'a Path,
    /// JSON file containing absolute assignment paths for materialization stages.
    pub assignment_paths_file: Option<&'a Path>,
    /// Exact focus-area map for verification stages.
    pub map_path: Option<&'a Path>,
    /// Optional targeted verification selection.
    pub selection_path: Option<&'a Path>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VerificationAttempts {
    schema_version: u32,
    generation_id: String,
    map_path: String,
    map_sha256: String,
    selection_mode: String,
    selection_sha256: String,
    active_round_id: String,
    rounds: Vec<VerificationRoundRecord>,
    attempts: Vec<VerificationAttempt>,
}

/// Preserves one immutable selection bound to a verification round.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VerificationRoundRecord {
    /// Durable identity of the verification round.
    round_id: String,
    /// Exact map digest verified in this round.
    map_sha256: String,
    /// Full-map or targeted selection behavior.
    selection_mode: String,
    /// Digest of the ordered category selection.
    selection_sha256: String,
}

/// Validated identities that every paged verification dispatch must retain.
struct VerificationDispatchBinding<'a> {
    map_path: &'a Path,
    map_sha256: &'a str,
    generation_id: &'a str,
    selection_mode: &'a str,
    selection_sha256: &'a str,
    bootstrap: &'a VerificationBootstrap,
}

/// Canonical bootstrap files shared by every focus-area leaf.
struct LeafBootstrap {
    skill_root: PathBuf,
    executable: PathBuf,
    error_recovery_path: PathBuf,
}

/// Canonical scope-verification files bound to a leaf assignment.
struct VerificationBootstrap {
    common: LeafBootstrap,
    format_guide_path: PathBuf,
    focus_areas_guide_path: PathBuf,
    inspect_map_recipe_path: PathBuf,
    update_verification_recipe_path: PathBuf,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VerificationAttempt {
    round_id: String,
    shard_id: String,
    attempt_name: String,
    assignment_path: String,
    draft_input_path: String,
    agent_id: Option<String>,
}

type MapEnvelope = focus_area_map::Map;

/// Writes and returns an immutable reference-expansion assignment.
///
/// # Errors
///
/// Returns an error for stale generation inputs, an unknown reference, invalid
/// paths, or a failed atomic publication.
pub fn prepare_reference_expansion(
    options: &PrepareReferenceExpansionOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(options.preparation_state, "Preparation state")?;
    let (generation_id, _operation) = validated_generation(&state, clock)?;
    let session = generation_session_root(&state)?;
    let source_authority = lock_optional_source_record(&session, clock)?;
    let source_record = source_authority.verify_record(&NativeProcess::new(session.as_path()))?;
    validate_bounded_id("referenceId", options.reference_id)?;
    let snapshot_path = state.join(instruction_sources::SNAPSHOT_RECORD_FILE);
    let expansion_path = state.join("focus-area-expansion-status.json");
    let expansion = focus_area_expansion::read_locked(&state, clock, false)?;
    expansion.reference_contexts(options.reference_id)?;
    let bootstrap = leaf_bootstrap(options.skill_root, options.executable)?;
    let workflow_data_path = canonical_file(&bootstrap.skill_root.join("workflow-data.md"))?;
    let focus_areas_guide_path =
        canonical_file(&bootstrap.skill_root.join("data-guides/focus-areas.md"))?;
    let expansion_recipe_path = canonical_file(
        &bootstrap
            .skill_root
            .join("pwsh-calls/update-focus-area-expansion.md"),
    )?;
    let output_path = resolve_nonexisting_path(options.output_path)?;
    if output_path == state || !output_path.starts_with(&state) {
        return Err(invalid(
            "Reference expansion result path is not inside preparation state",
        ));
    }
    ensure_leaf_directory(&state)?;
    let assignment_path =
        allocate_reference_expansion_assignment_path(&state, options.reference_id)?;
    let assignment = ReferenceExpansionAssignment {
        schema_version: SCHEMA_VERSION,
        skill_root: path_text(&bootstrap.skill_root)?,
        executable: path_text(&bootstrap.executable)?,
        error_recovery_path: path_text(&bootstrap.error_recovery_path)?,
        generation_id,
        preparation_state: path_text(&state)?,
        source_root: source_record
            .as_ref()
            .map(|record| record.source_root.clone()),
        pinned_commit: source_record
            .as_ref()
            .and_then(|record| record.pinned_commit.clone()),
        source_generation: source_record.as_ref().map(|record| record.generation),
        reference_id: options.reference_id.to_owned(),
        source_snapshot_path: path_text(&snapshot_path)?,
        expansion_manifest_path: canonical_text(&expansion_path)?,
        workflow_data_path: path_text(&workflow_data_path)?,
        focus_areas_guide_path: path_text(&focus_areas_guide_path)?,
        expansion_recipe_path: path_text(&expansion_recipe_path)?,
        result_output_path: path_text(&output_path)?,
    };
    validate_assignment_value_size(&assignment)?;
    write_json(&assignment_path, &assignment, clock)?;
    let path = canonical_text(&assignment_path)?;
    Ok(json!({
        "assignmentPath": path,
        "dispatchPrompt": compact_leaf_dispatch_prompt(&path)
    }))
}

/// Validates one reference-expansion assignment against its current authority.
///
/// # Errors
///
/// Returns an error for schema drift, stale generation or source bindings,
/// unknown references, invalid bootstrap paths, or output-path escape.
pub fn validate_reference_expansion(
    preparation_state: &Path,
    assignment_path: &Path,
    skill_root: &Path,
    executable: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(preparation_state, "Preparation state")?;
    let (expected_generation, _operation) = validated_generation(&state, clock)?;
    let session = generation_session_root(&state)?;
    let source_authority = lock_optional_source_record(&session, clock)?;
    let source_record = source_authority.verify_record(&NativeProcess::new(session.as_path()))?;
    let assignment_path = canonical_file(assignment_path)?;
    let bytes = fs::read(&assignment_path)
        .map_err(|error| io_error("Cannot read leaf assignment", error))?;
    validate_assignment_size(&bytes)?;
    let assignment: ReferenceExpansionAssignment =
        serde_json::from_slice(&bytes).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid reference expansion assignment",
                error,
            )
        })?;
    if assignment.schema_version != SCHEMA_VERSION {
        return Err(invalid("Invalid reference expansion schema version"));
    }
    if assignment.generation_id != expected_generation {
        return Err(invalid("Reference expansion generationId does not match"));
    }
    if canonical_existing_or_error(&assignment.preparation_state)? != state {
        return Err(invalid(
            "Reference expansion preparationState does not match",
        ));
    }
    validate_reference_source_binding(&assignment, source_record.as_ref())?;
    let snapshot_path = state.join(instruction_sources::SNAPSHOT_RECORD_FILE);
    if canonical_existing_or_error(&assignment.source_snapshot_path)?
        != canonical_existing_or_error(&snapshot_path)?
    {
        return Err(invalid(
            "Reference expansion sourceSnapshotPath does not match",
        ));
    }
    let expansion_path = state.join("focus-area-expansion-status.json");
    if canonical_existing_or_error(&assignment.expansion_manifest_path)?
        != canonical_existing_or_error(&expansion_path)?
    {
        return Err(invalid(
            "Reference expansion expansionManifestPath does not match",
        ));
    }
    let bootstrap = leaf_bootstrap(skill_root, executable)?;
    validate_common_bootstrap(
        &assignment.skill_root,
        &assignment.executable,
        &assignment.error_recovery_path,
        &bootstrap,
    )?;
    if canonical_existing_or_error(&assignment.workflow_data_path)?
        != canonical_file(&bootstrap.skill_root.join("workflow-data.md"))?
    {
        return Err(invalid(
            "Reference expansion workflowDataPath does not match",
        ));
    }
    if canonical_existing_or_error(&assignment.focus_areas_guide_path)?
        != canonical_file(&bootstrap.skill_root.join("data-guides/focus-areas.md"))?
    {
        return Err(invalid(
            "Reference expansion focusAreasGuidePath does not match",
        ));
    }
    if canonical_existing_or_error(&assignment.expansion_recipe_path)?
        != canonical_file(
            &bootstrap
                .skill_root
                .join("pwsh-calls/update-focus-area-expansion.md"),
        )?
    {
        return Err(invalid(
            "Reference expansion expansionRecipePath does not match",
        ));
    }
    validate_bounded_id("referenceId", &assignment.reference_id)?;
    focus_area_expansion::read_locked(&state, clock, false)?
        .reference_contexts(&assignment.reference_id)?;
    let output = resolve_nonexisting_path(Path::new(&assignment.result_output_path))?;
    if output == state || !output.starts_with(&state) {
        return Err(invalid(
            "Reference expansion resultOutputPath escapes preparation state",
        ));
    }
    Ok(json!({
        "valid": true,
        "assignmentPath": path_text(&assignment_path)?
    }))
}

/// Validates an immutable chapter-categorization leaf assignment.
///
/// # Errors
///
/// Returns an error for schema drift, stale generation bindings, invalid source
/// ranges, unknown references, or output-path escape.
pub fn validate_chapter_categorization(
    preparation_state: &Path,
    assignment_path: &Path,
    skill_root: &Path,
    executable: &Path,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(preparation_state, "Preparation state")?;
    let (expected_generation, _operation) = validated_generation(&state, clock)?;
    let assignment_path = canonical_file(assignment_path)?;
    let bytes = fs::read(&assignment_path)
        .map_err(|error| io_error("Cannot read leaf assignment", error))?;
    validate_assignment_size(&bytes)?;
    let assignment: ChapterCategorizationAssignment =
        serde_json::from_slice(&bytes).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid chapter categorization assignment",
                error,
            )
        })?;
    if assignment.schema_version != SCHEMA_VERSION {
        return Err(invalid("Invalid chapter categorization schema version"));
    }
    if assignment.generation_id != expected_generation {
        return Err(invalid(
            "Chapter categorization generationId does not match",
        ));
    }
    if canonical_existing_or_error(&assignment.preparation_state)? != state {
        return Err(invalid(
            "Chapter categorization preparationState does not match",
        ));
    }
    let snapshot_path = state.join(instruction_sources::SNAPSHOT_RECORD_FILE);
    if canonical_existing_or_error(&assignment.source_snapshot_path)?
        != canonical_existing_or_error(&snapshot_path)?
    {
        return Err(invalid(
            "Chapter categorization sourceSnapshotPath does not match",
        ));
    }
    let expansion_path = state.join("focus-area-expansion-status.json");
    if canonical_existing_or_error(&assignment.expansion_manifest_path)?
        != canonical_existing_or_error(&expansion_path)?
    {
        return Err(invalid(
            "Chapter categorization expansionManifestPath does not match",
        ));
    }
    let bootstrap = leaf_bootstrap(skill_root, executable)?;
    let format_guide_path = canonical_file(&bootstrap.skill_root.join("focus-area-format.md"))?;
    let map_schema_path = canonical_file(
        &bootstrap
            .skill_root
            .join("schemas/focus-area-map.schema.json"),
    )?;
    let validate_map_recipe_path = canonical_file(
        &bootstrap
            .skill_root
            .join("pwsh-calls/validate-focus-area-map.md"),
    )?;
    validate_common_bootstrap(
        &assignment.skill_root,
        &assignment.executable,
        &assignment.error_recovery_path,
        &bootstrap,
    )?;
    if canonical_existing_or_error(&assignment.format_guide_path)? != format_guide_path {
        return Err(invalid(
            "Chapter categorization formatGuidePath does not match",
        ));
    }
    if canonical_existing_or_error(&assignment.map_schema_path)? != map_schema_path {
        return Err(invalid(
            "Chapter categorization mapSchemaPath does not match",
        ));
    }
    if canonical_existing_or_error(&assignment.validate_map_recipe_path)?
        != validate_map_recipe_path
    {
        return Err(invalid(
            "Chapter categorization validateMapRecipePath does not match",
        ));
    }
    let output_root = resolve_nonexisting_path(&state.join("focus-area-parts"))?;
    let output_path = resolve_nonexisting_path(Path::new(&assignment.output_part_path))?;
    if output_path == output_root || !output_path.starts_with(&output_root) {
        return Err(invalid(
            "Chapter categorization outputPartPath escapes focus-area-parts",
        ));
    }
    if assignment.worker_id.trim().is_empty() {
        return Err(invalid("Chapter categorization workerId must not be empty"));
    }
    validate_bounded_id("workerId", &assignment.worker_id)?;
    let expansion = focus_area_expansion::read_locked(&state, clock, false)?;
    let sources = SourceSnapshot::read(&state, clock)?;
    let raw_root = canonical_directory(&state.join("instruction-set-raw"), "Raw source root")?;
    let mut chapter_ids = HashSet::new();
    for chapter in &assignment.chapters {
        if chapter.chapter_id.trim().is_empty() || !chapter_ids.insert(chapter.chapter_id.as_str())
        {
            return Err(invalid(
                "Chapter categorization chapterIds must be nonempty and unique",
            ));
        }
        validate_bounded_id("chapterId", &chapter.chapter_id)?;
        if chapter.start_line > chapter.end_line {
            return Err(invalid(
                "Chapter categorization startLine must not exceed endLine",
            ));
        }
        if chapter.content_span.root != "instruction-set-raw"
            || chapter.content_span.path != chapter.source_path
            || chapter.content_span.start_line != chapter.start_line.get()
            || chapter.content_span.end_line != chapter.end_line.get()
        {
            return Err(invalid(
                "Chapter categorization contentSpan does not match its frozen range",
            ));
        }
        if chapter.requires_explicit_source_mapping == chapter.canonical_sources.is_some()
            && !chapter.expanded_only
        {
            return Err(invalid(
                "Chapter categorization provenance mode is inconsistent",
            ));
        }
        let source_path = Path::new(&chapter.source_path);
        let source_path = if source_path.is_absolute() {
            canonical_file(source_path)?
        } else {
            canonical_file(&raw_root.join(source_path))?
        };
        if !source_path.starts_with(&raw_root) {
            return Err(invalid("Chapter source path escapes instruction-set-raw"));
        }
        let text = decode_text(
            &fs::read(&source_path).map_err(|error| io_error("Cannot read raw source", error))?,
        )?;
        let line_count = u64::try_from(text.lines().count())
            .map_err(|_conversion| invalid("Raw source has too many lines"))?;
        if chapter.end_line.get() > line_count {
            return Err(invalid("Chapter line range exceeds frozen source bounds"));
        }
        for source in chapter
            .canonical_sources
            .iter()
            .flatten()
            .chain(chapter.frontmatter_span.iter())
            .chain(chapter.structural_preamble_span.iter())
        {
            sources.span(source)?;
        }
        for alternative in &chapter.known_reference_alternatives {
            if alternative.scope.trim().is_empty() {
                return Err(invalid(
                    "Chapter categorization reference scope must not be blank",
                ));
            }
            for origin in &alternative.origins {
                if origin.trim().is_empty()
                    || origin.len() > MAX_LEAF_PATH_BYTES
                    || !expansion.contains_reference_uri(origin)
                {
                    return Err(invalid(
                        "Chapter categorization reference origin must be a bounded URI",
                    ));
                }
            }
            for declaration in &alternative.declarations {
                sources.span(declaration)?;
            }
        }
    }
    let path = path_text(&assignment_path)?;
    Ok(json!({
        "valid": true,
        "assignmentPath": path,
        "chapterCount": assignment.chapters.len(),
        "dispatchPrompt": compact_leaf_dispatch_prompt(&path)
    }))
}

/// Partitions the active deterministic skeleton into bounded categorization assignments.
///
/// Chapters from one source file stay together so frontmatter and structural
/// preamble context has one worker owner.
pub fn prepare_categorization_shards(
    options: &PrepareCategorizationShardsOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    validate_output_limit(options.max_bytes)?;
    let state = canonical_directory(options.preparation_state, "Preparation state")?;
    let (generation_id, operation) = validated_generation(&state, clock)?;
    let operation = operation
        .ok_or_else(|| invalid("Categorization preparation requires a generation lock"))?;
    let (skeleton_path, skeleton_digest) =
        focus_area_generation::active_skeleton_locked(&operation, &state, clock)?;
    let skeleton: FocusAreaSkeleton = serde_json::from_slice(
        &fs::read(&skeleton_path)
            .map_err(|error| io_error("Cannot read active focus-area skeleton", error))?,
    )
    .map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid focus-area skeleton",
            error,
        )
    })?;
    if skeleton.schema_version != 1
        || skeleton.generation_id != generation_id
        || canonical_existing_or_error(&skeleton.preparation_state)? != state
    {
        return Err(invalid(
            "Active focus-area skeleton binding is inconsistent",
        ));
    }
    let manifest_directory = state.join("categorization-shards");
    fs::create_dir_all(&manifest_directory)
        .map_err(|error| io_error("Cannot create categorization shard directory", error))?;
    let digest_prefix = skeleton_digest
        .get(..8)
        .ok_or_else(|| invalid("Skeleton digest is too short"))?;
    let manifest_path = manifest_directory.join(format!("cs-{digest_prefix}.json"));
    if manifest_path.exists() {
        let manifest: CategorizationShardManifest = serde_json::from_slice(
            &fs::read(&manifest_path)
                .map_err(|error| io_error("Cannot read categorization shard manifest", error))?,
        )
        .map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid categorization shard manifest",
                error,
            )
        })?;
        if manifest.schema_version != 1
            || manifest.generation_id != generation_id
            || manifest.skeleton_sha256 != skeleton_digest
        {
            return Err(invalid(
                "Categorization shard manifest does not match the active skeleton",
            ));
        }
        return page_categorization_manifest(
            &generation_id,
            &skeleton_path,
            &skeleton_digest,
            manifest,
            options,
        );
    }
    let bootstrap = leaf_bootstrap(options.skill_root, options.executable)?;
    let format_guide_path = canonical_file(&bootstrap.skill_root.join("focus-area-format.md"))?;
    let map_schema_path = canonical_file(
        &bootstrap
            .skill_root
            .join("schemas/focus-area-map.schema.json"),
    )?;
    let validate_map_recipe_path = canonical_file(
        &bootstrap
            .skill_root
            .join("pwsh-calls/validate-focus-area-map.md"),
    )?;
    let snapshot_path = state.join(instruction_sources::SNAPSHOT_RECORD_FILE);
    let expansion_path = state.join("focus-area-expansion-status.json");

    let mut files: BTreeMap<String, Vec<CategorizationChapterSpec>> = BTreeMap::new();
    for chapter in skeleton.chapters {
        let start_line = NonZeroU64::new(chapter.content_span.start_line)
            .ok_or_else(|| invalid("Skeleton content start line must be positive"))?;
        let end_line = NonZeroU64::new(chapter.content_span.end_line)
            .ok_or_else(|| invalid("Skeleton content end line must be positive"))?;
        files
            .entry(chapter.content_span.path.clone())
            .or_default()
            .push(CategorizationChapterSpec {
                chapter_id: chapter.chapter_id,
                source_path: chapter.content_span.path.clone(),
                start_line,
                end_line,
                content_span: chapter.content_span,
                canonical_sources: chapter.canonical_sources,
                requires_explicit_source_mapping: chapter.requires_explicit_source_mapping,
                frontmatter_span: chapter.frontmatter_span,
                structural_preamble_span: chapter.structural_preamble_span,
                extracted_apply_to_globs: chapter.extracted_apply_to_globs,
                necessary_path_scope_candidate: chapter.necessary_path_scope_candidate,
                known_reference_alternatives: chapter.known_reference_alternatives,
                expanded_only: chapter.expanded_only,
            });
    }
    let shard_count = files.len().clamp(1, MAX_VERIFICATION_SHARDS);
    let mut shards: Vec<Vec<CategorizationChapterSpec>> =
        std::iter::repeat_with(Vec::new).take(shard_count).collect();
    let mut weights = vec![0_usize; shard_count];
    let mut file_groups: Vec<_> = files.into_values().collect();
    file_groups.sort_by_key(|group| Reverse(group.len()));
    for group in file_groups {
        let index = weights
            .iter()
            .enumerate()
            .min_by_key(|(index, weight)| (**weight, *index))
            .map(|(index, _)| index)
            .ok_or_else(|| invalid("Categorization shard count is zero"))?;
        let weight = weights
            .get_mut(index)
            .ok_or_else(|| invalid("Categorization shard index is invalid"))?;
        *weight = weight.saturating_add(group.len());
        shards
            .get_mut(index)
            .ok_or_else(|| invalid("Categorization shard index is invalid"))?
            .extend(group);
    }
    shards.retain(|shard| !shard.is_empty());
    ensure_leaf_directory(&state)?;
    fs::create_dir_all(state.join("focus-area-parts"))
        .map_err(|error| io_error("Cannot create focus-area parts directory", error))?;
    let mut descriptors = Vec::new();
    for (index, chapters) in shards.into_iter().enumerate() {
        let number = index.saturating_add(1);
        let worker_id = format!("focus-area-categorization-{number:03}");
        let assignment_path = allocate_categorization_assignment_path(&state, number)?;
        let output_part_path = allocate_categorization_output_path(&state, number)?;
        let assignment = ChapterCategorizationAssignment {
            schema_version: SCHEMA_VERSION,
            skill_root: path_text(&bootstrap.skill_root)?,
            executable: path_text(&bootstrap.executable)?,
            error_recovery_path: path_text(&bootstrap.error_recovery_path)?,
            generation_id: generation_id.clone(),
            preparation_state: path_text(&state)?,
            worker_id: worker_id.clone(),
            output_part_path: path_text(&output_part_path)?,
            source_snapshot_path: path_text(&snapshot_path)?,
            expansion_manifest_path: path_text(&canonical_existing_or_error(&expansion_path)?)?,
            format_guide_path: path_text(&format_guide_path)?,
            map_schema_path: path_text(&map_schema_path)?,
            validate_map_recipe_path: path_text(&validate_map_recipe_path)?,
            chapters,
        };
        validate_assignment_value_size(&assignment)?;
        let assignment_sha256 = bytes_hash(&serde_json::to_vec(&assignment)?);
        write_json(&assignment_path, &assignment, clock)?;
        let assignment_path = path_text(&assignment_path)?;
        descriptors.push(CategorizationShardDescriptor {
            worker_id,
            assignment_path: assignment_path.clone(),
            assignment_sha256,
            chapter_count: assignment.chapters.len(),
            dispatch_prompt: compact_leaf_dispatch_prompt(&assignment_path),
        });
    }
    let manifest = CategorizationShardManifest {
        schema_version: 1,
        generation_id: generation_id.clone(),
        skeleton_sha256: skeleton_digest.clone(),
        assignments: descriptors,
    };
    write_json(&manifest_path, &manifest, clock)?;
    page_categorization_manifest(
        &generation_id,
        &skeleton_path,
        &skeleton_digest,
        manifest,
        options,
    )
}

/// Applies bounded paging to one immutable categorization manifest.
fn page_categorization_manifest(
    generation_id: &str,
    skeleton_path: &Path,
    skeleton_sha256: &str,
    manifest: CategorizationShardManifest,
    options: &PrepareCategorizationShardsOptions<'_>,
) -> Result<Value, AppError> {
    let descriptors = manifest.assignments;
    let start = options.after.unwrap_or(0);
    if start > descriptors.len() {
        return Err(invalid(
            "Categorization shard cursor is outside the assignment set",
        ));
    }
    let end = start
        .saturating_add(options.limit.get())
        .min(descriptors.len());
    let mut page = descriptors
        .get(start..end)
        .ok_or_else(|| invalid("Categorization shard page is outside the manifest"))?
        .to_vec();
    while serde_json::to_vec(&page)?.len() > options.max_bytes && !page.is_empty() {
        page.pop();
    }
    if start < descriptors.len() && page.is_empty() {
        return Err(invalid("A categorization assignment cannot fit max-bytes"));
    }
    let next = start
        .checked_add(page.len())
        .ok_or_else(|| invalid("Categorization shard cursor is exhausted"))?;
    Ok(serde_json::json!({
        "generationId": generation_id,
        "skeletonPath": skeleton_path,
        "skeletonSha256": skeleton_sha256,
        "totalShards": descriptors.len(),
        "assignments": page,
        "nextAfter": (next < descriptors.len()).then_some(next),
        "complete": next >= descriptors.len()
    }))
}

/// Prepares all immutable scope-verification shards and returns one bounded page.
///
/// # Errors
///
/// Returns an error for stale inputs, invalid selections, paging errors, a shard
/// that cannot fit the response budget, or failed atomic publication.
pub fn prepare_verification_shards(
    options: &PrepareVerificationShardsOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    validate_output_limit(options.max_bytes)?;
    let state = canonical_directory(options.preparation_state, "Preparation state")?;
    let (generation_id, operation) = validated_generation(&state, clock)?;
    let operation =
        operation.ok_or_else(|| invalid("Verification preparation requires a generation lock"))?;
    let map_path = canonical_file(options.map_path)?;
    if map_path != canonical_file(&state.join("focus-area-map.json"))? {
        return Err(invalid(
            "Verification map must be the preparation focus-area-map.json",
        ));
    }
    let bootstrap = verification_bootstrap(options.skill_root, options.executable)?;
    let map_bytes =
        fs::read(&map_path).map_err(|error| io_error("Cannot read focus-area map", error))?;
    let map_sha256 = bytes_hash(&map_bytes).to_ascii_lowercase();
    let map: MapEnvelope = serde_json::from_slice(&map_bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid focus-area map",
            error,
        )
    })?;
    if map.schema_version != 2 {
        return Err(invalid("Invalid focus-area map schema version"));
    }
    let categories = map_categories(&map)?;
    let mut selected = if let Some(path) = options.selection_path {
        read_selection(path, &map_sha256, &categories, clock)?
    } else {
        categories.keys().cloned().collect()
    };
    selected.sort();
    for category_id in &selected {
        validate_bounded_id("categoryId", category_id)?;
    }
    let selection_mode = if options.selection_path.is_some() {
        "targeted"
    } else {
        "fullMap"
    };
    let selected_set: BTreeSet<_> = selected.iter().cloned().collect();
    let current_targets = focus_area_verify::chapter_digest_targets(
        &state,
        &map_path,
        &generation_id,
        &selected_set,
        clock,
    )?;
    let changed_targets = focus_area_verify::unverified_chapter_targets(
        &state,
        &map_path,
        &generation_id,
        &selected_set,
        clock,
    )?;
    let selection_sha256 = bytes_hash(
        serde_json::to_vec(&json!({
            "selectionMode": selection_mode,
            "categoryIds": selected,
            "chapterDigests": current_targets.iter()
                .map(|target| (&target.chapter_id, &target.expected_digest))
                .collect::<Vec<_>>()
        }))?
        .as_slice(),
    );
    let dispatch_binding = VerificationDispatchBinding {
        map_path: &map_path,
        map_sha256: &map_sha256,
        generation_id: &generation_id,
        selection_mode,
        selection_sha256: &selection_sha256,
        bootstrap: &bootstrap,
    };
    ensure_leaf_directory(&state)?;
    let attempts_path = state.join("scope-verification-attempts.json");
    if options.after.is_some() {
        return page_existing_shards(
            &attempts_path,
            options.after,
            options.limit,
            options.max_bytes,
            &dispatch_binding,
            clock,
        );
    }
    let partitions = partition_categories(&selected, &categories);
    let modes: Vec<_> = if selected.is_empty() && options.selection_path.is_none() {
        vec![(VerificationShardMode::EmptyMapConfirm, Vec::new())]
    } else if selected.len() == 1 && options.selection_path.is_none() {
        vec![(
            VerificationShardMode::SingleCategoryVerifyAndFinalize,
            selected,
        )]
    } else {
        partitions
            .into_iter()
            .map(|ids| (VerificationShardMode::CategoryShard, ids))
            .collect()
    };
    let previous_log = if attempts_path.exists() {
        Some(read_verification_attempt_log(
            &attempts_path,
            &generation_id,
            clock,
        )?)
    } else {
        None
    };
    let map_path_text = path_text(&map_path)?;
    if previous_log.as_ref().is_some_and(|log| {
        log.map_path == map_path_text
            && log.map_sha256 == map_sha256
            && log.selection_mode == selection_mode
            && log.selection_sha256 == selection_sha256
    }) {
        return page_existing_shards(
            &attempts_path,
            options.after,
            options.limit,
            options.max_bytes,
            &dispatch_binding,
            clock,
        );
    }
    let targets_by_category: BTreeMap<_, _> =
        changed_targets
            .into_iter()
            .fold(BTreeMap::new(), |mut grouped, target| {
                grouped
                    .entry(target.category_id.clone())
                    .or_insert_with(Vec::new)
                    .push(VerificationChapterTarget {
                        chapter_id: target.chapter_id,
                        category_id: target.category_id,
                        expected_digest: target.expected_digest,
                    });
                grouped
            });
    ensure_active_verification_round_reconciled(
        &state,
        &generation_id,
        previous_log
            .as_ref()
            .map(|log| log.active_round_id.as_str()),
        &map_sha256,
        &operation,
        options.skill_root,
        options.executable,
        clock,
    )?;
    let round_number = next_round_number(previous_log.as_ref())?;
    let active_round_id = format!("scope-verification-round-{round_number:03}");
    let mut next_shard_number = previous_log
        .as_ref()
        .map_or_else(|| Ok(1), next_shard_number)?;
    let (mut rounds, mut attempts) = previous_log.map_or_else(
        || (Vec::new(), Vec::new()),
        |log| (log.rounds, log.attempts),
    );
    rounds.push(VerificationRoundRecord {
        round_id: active_round_id.clone(),
        map_sha256: map_sha256.clone(),
        selection_mode: selection_mode.to_owned(),
        selection_sha256: selection_sha256.clone(),
    });
    for (mode, ids) in &modes {
        let (shard_number, shard_id, assignment_path, draft_input_path) =
            allocate_verification_shard_paths(&state, next_shard_number)?;
        next_shard_number = shard_number
            .checked_add(1)
            .ok_or_else(|| invalid("Verification shard identity space is exhausted"))?;
        let attempt_name = format!("{shard_id}-attempt-{round_number:03}");
        let assignment = ScopeVerificationShardAssignment {
            schema_version: SCHEMA_VERSION,
            skill_root: path_text(&bootstrap.common.skill_root)?,
            executable: path_text(&bootstrap.common.executable)?,
            error_recovery_path: path_text(&bootstrap.common.error_recovery_path)?,
            format_guide_path: path_text(&bootstrap.format_guide_path)?,
            focus_areas_guide_path: path_text(&bootstrap.focus_areas_guide_path)?,
            inspect_map_recipe_path: path_text(&bootstrap.inspect_map_recipe_path)?,
            update_verification_recipe_path: path_text(&bootstrap.update_verification_recipe_path)?,
            generation_id: generation_id.clone(),
            preparation_state: path_text(&state)?,
            map_path: path_text(&map_path)?,
            map_sha256: map_sha256.clone(),
            mode: *mode,
            shard_id: shard_id.clone(),
            attempt_name: attempt_name.clone(),
            category_ids: ids.clone(),
            target_chapters: ids
                .iter()
                .filter_map(|id| targets_by_category.get(id))
                .flatten()
                .cloned()
                .collect(),
            draft_input_path: path_text(&draft_input_path)?,
        };
        validate_assignment_value_size(&assignment)?;
        write_json(&assignment_path, &assignment, clock)?;
        attempts.push(VerificationAttempt {
            round_id: active_round_id.clone(),
            shard_id,
            attempt_name,
            assignment_path: path_text(&assignment_path)?,
            draft_input_path: path_text(&draft_input_path)?,
            agent_id: None,
        });
    }
    let attempt_log = VerificationAttempts {
        schema_version: VERIFICATION_ATTEMPTS_SCHEMA_VERSION,
        generation_id: generation_id.clone(),
        map_path: path_text(&map_path)?,
        map_sha256: map_sha256.clone(),
        selection_mode: selection_mode.to_owned(),
        selection_sha256: selection_sha256.clone(),
        active_round_id,
        rounds,
        attempts,
    };
    write_json(&attempts_path, &attempt_log, clock)?;
    page_existing_shards(
        &attempts_path,
        options.after,
        options.limit,
        options.max_bytes,
        &dispatch_binding,
        clock,
    )
}

/// Prepares the whole-map finalizer after all shard records are resolved.
///
/// # Errors
///
/// Returns an error if any current chapter remains unverified, defective, or
/// stale for the exact map, or if assignment publication fails.
pub fn prepare_verification_finalizer(
    options: &PrepareVerificationFinalizerOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(options.preparation_state, "Preparation state")?;
    let (generation_id, operation) = validated_generation(&state, clock)?;
    let map_path = canonical_file(options.map_path)?;
    if map_path != canonical_file(&state.join("focus-area-map.json"))? {
        return Err(invalid(
            "Finalizer map must be the preparation focus-area-map.json",
        ));
    }
    let bootstrap = verification_bootstrap(options.skill_root, options.executable)?;
    let map_sha256 = bytes_hash(
        &fs::read(&map_path).map_err(|error| io_error("Cannot read focus-area map", error))?,
    )
    .to_ascii_lowercase();
    let operation = operation.ok_or_else(|| invalid("Finalizer requires an operation lock"))?;
    let status = if operation.session() == state {
        focus_area_verify::finalizer_status_locked(
            &state,
            &map_path,
            &generation_id,
            &operation,
            clock,
        )?
    } else {
        focus_area_verify::finalizer_status(&state, &map_path, &generation_id, clock)?
    };
    if !status
        .get("mapSha256")
        .and_then(Value::as_str)
        .is_some_and(|digest| digest.eq_ignore_ascii_case(&map_sha256))
        || status.get("remainingCount").and_then(Value::as_u64) != Some(0)
        || status.get("defectCount").and_then(Value::as_u64) != Some(0)
        || status.get("staleCount").and_then(Value::as_u64) != Some(0)
    {
        return Err(invalid(
            "Scope verification has remaining, defect, or stale chapters",
        ));
    }
    ensure_leaf_directory(&state)?;
    let (attempt_name, assignment_path, draft_input_path) =
        allocate_verification_finalizer_paths(&state)?;
    let assignment = ScopeVerificationFinalizerAssignment {
        schema_version: SCHEMA_VERSION,
        skill_root: path_text(&bootstrap.common.skill_root)?,
        executable: path_text(&bootstrap.common.executable)?,
        error_recovery_path: path_text(&bootstrap.common.error_recovery_path)?,
        format_guide_path: path_text(&bootstrap.format_guide_path)?,
        focus_areas_guide_path: path_text(&bootstrap.focus_areas_guide_path)?,
        inspect_map_recipe_path: path_text(&bootstrap.inspect_map_recipe_path)?,
        update_verification_recipe_path: path_text(&bootstrap.update_verification_recipe_path)?,
        generation_id,
        preparation_state: path_text(&state)?,
        map_path: path_text(&map_path)?,
        map_sha256,
        attempt_name: attempt_name.clone(),
        draft_input_path: path_text(&draft_input_path)?,
    };
    validate_assignment_value_size(&assignment)?;
    write_json(&assignment_path, &assignment, clock)?;
    let assignment_path = path_text(&assignment_path)?;
    Ok(json!({
        "attemptName": attempt_name,
        "assignmentPath": assignment_path,
        "draftInputPath": path_text(&draft_input_path)?,
        "dispatchPrompt": compact_leaf_dispatch_prompt(&assignment_path)
    }))
}

/// Prepares one immutable, authority-bound batch of Phase 1 leaf assignments.
///
/// Verification stages create or select their existing attempt assignments
/// before the batch operation lock is retained, preventing nested acquisition.
pub fn prepare_focus_area_leaf_batch(
    options: &PrepareFocusAreaLeafBatchOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(options.preparation_state, "Preparation state")?;
    let assignment_paths = match options.stage {
        FocusAreaLeafBatchStage::ReferenceExpansion
        | FocusAreaLeafBatchStage::ChapterCategorization => {
            let path = options
                .assignment_paths_file
                .ok_or_else(|| invalid("Assignment paths file is required for this stage"))?;
            let bytes = read_bytes(path, clock)?
                .ok_or_else(|| invalid("Assignment paths file is missing"))?;
            let paths: Vec<String> = serde_json::from_slice(&bytes).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid assignment paths file",
                    error,
                )
            })?;
            paths.into_iter().map(PathBuf::from).collect::<Vec<_>>()
        }
        FocusAreaLeafBatchStage::ScopeVerificationShard => {
            let map_path = options
                .map_path
                .ok_or_else(|| invalid("Map path is required for verification shards"))?;
            let mut after = None::<String>;
            let mut paths = Vec::new();
            loop {
                let page = prepare_verification_shards(
                    &PrepareVerificationShardsOptions {
                        preparation_state: &state,
                        map_path,
                        skill_root: options.skill_root,
                        executable: options.executable,
                        selection_path: options.selection_path,
                        after: after.as_deref(),
                        limit: NonZeroUsize::new(MAX_VERIFICATION_SHARDS)
                            .expect("The fixed verification shard bound is nonzero"),
                        max_bytes: MAX_OUTPUT_LIMIT,
                    },
                    clock,
                )?;
                paths.extend(batch_assignment_paths_from_page(&page)?);
                if page.get("complete").and_then(Value::as_bool) == Some(true) {
                    break;
                }
                let next = page
                    .get("nextAfter")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("Verification shard page lacks nextAfter"))?;
                if after.as_deref() == Some(next) || paths.len() > MAX_VERIFICATION_SHARDS {
                    return Err(invalid(
                        "Verification shard paging did not make bounded progress",
                    ));
                }
                after = Some(next.to_owned());
            }
            paths
        }
        FocusAreaLeafBatchStage::ScopeVerificationFinalizer => {
            let map_path = options
                .map_path
                .ok_or_else(|| invalid("Map path is required for the verification finalizer"))?;
            let result = prepare_verification_finalizer(
                &PrepareVerificationFinalizerOptions {
                    preparation_state: &state,
                    map_path,
                    skill_root: options.skill_root,
                    executable: options.executable,
                },
                clock,
            )?;
            vec![PathBuf::from(
                result
                    .get("assignmentPath")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("Finalizer assignment path is missing"))?,
            )]
        }
    };
    if assignment_paths.is_empty() {
        return Err(invalid("A leaf batch must contain at least one item"));
    }
    if assignment_paths.iter().any(|path| !path.is_absolute()) {
        return Err(invalid(
            "Assignment paths file must contain only absolute paths",
        ));
    }

    for assignment_path in &assignment_paths {
        match options.stage {
            FocusAreaLeafBatchStage::ReferenceExpansion => {
                _ = validate_reference_expansion(
                    &state,
                    assignment_path,
                    options.skill_root,
                    options.executable,
                    clock,
                )?;
            }
            FocusAreaLeafBatchStage::ChapterCategorization => {
                _ = validate_chapter_categorization(
                    &state,
                    assignment_path,
                    options.skill_root,
                    options.executable,
                    clock,
                )?;
            }
            FocusAreaLeafBatchStage::ScopeVerificationShard
            | FocusAreaLeafBatchStage::ScopeVerificationFinalizer => {}
        }
    }

    let (generation_id, operation) = validated_generation(&state, clock)?;
    let operation =
        operation.ok_or_else(|| invalid("Batch preparation requires a generation lock"))?;
    // The generation lock is acquired first, and update-focus-area-map never
    // acquires it. Retaining the map sibling lock through batch publication
    // prevents update_focus_area_map from interleaving a map replacement with
    // manifest publication, so no pending verification batch can bind a stale
    // mapSha256.
    let _map_transaction = if matches!(
        options.stage,
        FocusAreaLeafBatchStage::ScopeVerificationShard
            | FocusAreaLeafBatchStage::ScopeVerificationFinalizer
    ) {
        Some(FileTransaction::open_existing_parent(
            &state.join("focus-area-map.json"),
            clock,
        )?)
    } else {
        None
    };
    let preparation_identity =
        focus_area_generation::active_preparation_identity_locked(&operation, clock)?;
    let session = generation_session_root(&state)?;
    let source_snapshot_path =
        canonical_file(&state.join(instruction_sources::SNAPSHOT_RECORD_FILE))?;
    let bootstrap = leaf_bootstrap(options.skill_root, options.executable)?;
    let mut items = Vec::with_capacity(assignment_paths.len());
    let mut chapter_ids = HashSet::new();
    let mut map_sha256 = None;
    let mut round_id = None;
    for assignment_path in assignment_paths {
        let assignment_path = canonical_file(&assignment_path)?;
        let bytes = fs::read(&assignment_path)
            .map_err(|error| io_error("Cannot read leaf batch assignment", error))?;
        let metadata = batch_item_metadata(options.stage, &bytes, &operation, &state, clock)?;
        if options.stage == FocusAreaLeafBatchStage::ChapterCategorization {
            let assignment: ChapterCategorizationAssignment = serde_json::from_slice(&bytes)
                .map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid chapter categorization assignment",
                        error,
                    )
                })?;
            for chapter in assignment.chapters {
                if !chapter_ids.insert(chapter.chapter_id) {
                    return Err(invalid(
                        "Chapter categorization batches require disjoint chapterIds",
                    ));
                }
            }
        }
        if options.stage == FocusAreaLeafBatchStage::ScopeVerificationShard {
            let assignment: ScopeVerificationShardAssignment = serde_json::from_slice(&bytes)
                .map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid scope verification shard assignment",
                        error,
                    )
                })?;
            bind_optional_value(&mut map_sha256, assignment.map_sha256, "mapSha256")?;
            let attempts = read_verification_attempt_log(
                &state.join("scope-verification-attempts.json"),
                &generation_id,
                clock,
            )?;
            bind_optional_value(&mut round_id, attempts.active_round_id, "activeRoundId")?;
            let attempt = attempts
                .attempts
                .iter()
                .find(|attempt| {
                    attempt.round_id == round_id.as_deref().unwrap_or_default()
                        && attempt.assignment_path
                            == path_text(&assignment_path).unwrap_or_default()
                })
                .ok_or_else(|| invalid("Verification shard is not in the active round"))?;
            if attempt.attempt_name != assignment.attempt_name {
                return Err(invalid(
                    "Verification shard attemptName does not match the active round",
                ));
            }
        }
        if options.stage == FocusAreaLeafBatchStage::ScopeVerificationFinalizer {
            let assignment: ScopeVerificationFinalizerAssignment = serde_json::from_slice(&bytes)
                .map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid scope verification finalizer assignment",
                    error,
                )
            })?;
            bind_optional_value(&mut map_sha256, assignment.map_sha256, "mapSha256")?;
        }
        items.push(FocusAreaLeafBatchItem {
            item_id: metadata.0,
            attempt_name: metadata.1,
            assignment_path: path_text(&assignment_path)?,
            assignment_sha256: bytes_hash(&bytes),
            expected_output_path: metadata.2,
        });
    }
    validate_batch_item_identities(&items)?;
    if options.stage == FocusAreaLeafBatchStage::ScopeVerificationFinalizer && items.len() != 1 {
        return Err(invalid(
            "Scope verification finalizer batches require exactly one item",
        ));
    }
    if matches!(
        options.stage,
        FocusAreaLeafBatchStage::ScopeVerificationShard
            | FocusAreaLeafBatchStage::ScopeVerificationFinalizer
    ) && map_sha256.as_deref() != Some(current_map_sha256(&state, clock)?.as_str())
    {
        return Err(invalid(
            "Focus-area map changed while preparing a verification batch",
        ));
    }
    let directory = state.join("leaf-batches");
    fs::create_dir_all(&directory)
        .map_err(|error| io_error("Cannot create leaf batch directory", error))?;
    if let Some(existing) = existing_batch_for_items(
        &state,
        &directory,
        options.stage,
        &generation_id,
        &preparation_identity,
        &items,
        clock,
    )? {
        return Ok(existing);
    }
    let batch_id = format!("leaf-batch-{}", Uuid::new_v4());
    let manifest_path = directory.join(format!("{batch_id}.manifest.json"));
    let dispatch_path = batch_dispatch_path_from_manifest(&manifest_path)?;
    if manifest_path
        .try_exists()
        .map_err(|error| io_error("Cannot inspect leaf batch manifest", error))?
        || dispatch_path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect leaf batch dispatch", error))?
    {
        return Err(invalid("Leaf batch identity collision"));
    }
    let manifest = FocusAreaLeafBatchManifest {
        schema_version: BATCH_MANIFEST_SCHEMA_VERSION,
        batch_id: batch_id.clone(),
        preparation_identity,
        generation_id,
        preparation_state: path_text(&state)?,
        source_snapshot_path: path_text(&source_snapshot_path)?,
        stage: options.stage,
        map_sha256,
        round_id,
        max_concurrency: u32::try_from(items.len())
            .map_err(|_conversion| invalid("Batch item count exceeds the dispatch bound"))?
            .min(MAX_PREP_LEAF_CONCURRENCY),
        // These values match the installed ss-review-prep agent and its Phase 1
        // spawn contract; the manifest binds them rather than relying on prompts.
        agent_type: "ss-review-prep".to_owned(),
        reasoning_effort: "medium".to_owned(),
        context_tier: None,
        items,
    };
    let dispatch = initial_batch_dispatch(&manifest)?;
    let manifest_bytes = serde_json::to_vec(&manifest)?;
    // The journal exists before the manifest exposes the batch as active, so an
    // interrupted prepare cannot publish an activation marker without ownership
    // state.
    FileTransaction::open_existing_parent(&dispatch_path, clock)?
        .write_bytes(&serde_json::to_vec(&dispatch)?)?;
    FileTransaction::open_existing_parent(&manifest_path, clock)?.write_bytes(&manifest_bytes)?;
    drop(bootstrap);
    drop(session);
    Ok(json!({
        "batchId": batch_id,
        "batchManifestPath": path_text(&manifest_path)?,
        "batchManifestSha256": bytes_hash(&manifest_bytes),
        "stage": manifest.stage,
        "itemCount": manifest.items.len(),
        "maxConcurrency": manifest.max_concurrency
    }))
}

/// Materializes a bounded request for coordinator-owned nested task dispatch.
///
/// # Errors
///
/// Returns an error for stale generation authority, an incompatible manifest,
/// a drained batch, invalid blocker text, or publication failure.
pub fn prepare_focus_area_leaf_handback(
    options: &PrepareFocusAreaLeafHandbackOptions<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    if options.blocker.trim().is_empty() {
        return Err(invalid("Nested-dispatch blocker must be nonempty"));
    }
    let state = canonical_directory(options.preparation_state, "Preparation state")?;
    let (generation_id, operation) = validated_generation(&state, clock)?;
    let operation =
        operation.ok_or_else(|| invalid("Hand-back preparation requires a generation lock"))?;
    validate_generation_snapshot_locked(&operation, &state, clock)?;
    let (manifest_path, manifest, manifest_bytes) =
        read_batch_manifest_bytes(&state, options.batch_manifest_path, clock)?;
    validate_batch_manifest(&state, &manifest, &manifest_path)?;
    let preparation_identity =
        focus_area_generation::active_preparation_identity_locked(&operation, clock)?;
    if generation_id != manifest.generation_id
        || preparation_identity != manifest.preparation_identity
    {
        return Err(invalid(
            "Leaf hand-back generation or preparation identity is stale",
        ));
    }
    if manifest.stage == FocusAreaLeafBatchStage::ScopeVerificationShard {
        validate_batch_verification_round(
            &manifest,
            &state.join("scope-verification-attempts.json"),
            clock,
        )?;
    }
    _ = leaf_bootstrap(options.skill_root, options.executable)?;
    let dispatch = read_batch_dispatch(
        &batch_dispatch_path_from_manifest(&manifest_path)?,
        &manifest,
        clock,
    )?;
    let ready_item_count = dispatch
        .items
        .iter()
        .filter(|item| {
            matches!(
                item.state,
                FocusAreaLeafDispatchState::Pending | FocusAreaLeafDispatchState::Failed
            ) && item.attempt_count < MAX_LEAF_ATTEMPTS
        })
        .count();
    if ready_item_count == 0 {
        return Err(invalid("Leaf batch has no dispatchable items to hand back"));
    }
    let gate = options.continuation_gate.unwrap_or(match manifest.stage {
        FocusAreaLeafBatchStage::ReferenceExpansion => "referenceExpansion",
        FocusAreaLeafBatchStage::ChapterCategorization => "chapterCategorization",
        FocusAreaLeafBatchStage::ScopeVerificationShard => "scopeVerificationShard",
        FocusAreaLeafBatchStage::ScopeVerificationFinalizer => "scopeVerificationFinalizer",
    });
    if gate.trim().is_empty() {
        return Err(invalid("Leaf hand-back continuation gate must be nonempty"));
    }
    let output_path = canonical_missing_file(options.output_path)?;
    let transaction = FileTransaction::open_existing_parent(&output_path, clock)?;
    if transaction.read_bytes()?.is_some() {
        return Err(invalid("Leaf hand-back destination already exists"));
    }
    let handback = FocusAreaLeafHandbackRequest {
        schema_version: HANDBACK_SCHEMA_VERSION,
        kind: HANDBACK_KIND.to_owned(),
        batch_id: manifest.batch_id.clone(),
        batch_manifest_path: path_text(&manifest_path)?,
        batch_manifest_sha256: bytes_hash(&manifest_bytes),
        preparation_identity: manifest.preparation_identity,
        generation_id: manifest.generation_id,
        preparation_state: path_text(&state)?,
        stage: manifest.stage,
        continuation_gate: gate.to_owned(),
        agent_type: manifest.agent_type,
        reasoning_effort: manifest.reasoning_effort,
        context_tier: manifest.context_tier,
        ready_item_count,
        blocker: options.blocker.to_owned(),
    };
    let bytes = serde_json::to_vec(&handback)?;
    transaction.write_bytes(&bytes)?;
    Ok(json!({
        "kind": handback.kind,
        "handbackPath": path_text(&output_path)?,
        "handbackSha256": bytes_hash(&bytes),
        "batchId": handback.batch_id,
        "batchManifestPath": handback.batch_manifest_path,
        "batchManifestSha256": handback.batch_manifest_sha256,
        "stage": handback.stage,
        "continuationGate": handback.continuation_gate,
        "readyItemCount": handback.ready_item_count
    }))
}

/// Validates a leaf batch through one immutable hand-back envelope.
///
/// # Errors
///
/// Returns an error for an incompatible hand-back schema, stale binding, path
/// mismatch, invalid blocker authority, or normal batch-validation failure.
#[expect(
    clippy::too_many_arguments,
    reason = "Hand-back paging retains the native CLI paging and authority arguments"
)]
pub fn validate_focus_area_leaf_batch_from_handback(
    preparation_state: &Path,
    handback_path: &Path,
    batch_manifest_path: Option<&Path>,
    skill_root: &Path,
    executable: &Path,
    expected_manifest_sha256: Option<&str>,
    after: Option<&str>,
    limit: NonZeroUsize,
    max_bytes: usize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let path = canonical_file(handback_path)?;
    let bytes = read_bytes(&path, clock)?.ok_or_else(|| invalid("Hand-back request is missing"))?;
    let handback: FocusAreaLeafHandbackRequest =
        serde_json::from_slice(&bytes).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid leaf hand-back request",
                error,
            )
        })?;
    if handback.schema_version != HANDBACK_SCHEMA_VERSION || handback.kind != HANDBACK_KIND {
        return Err(invalid("Invalid leaf hand-back schema or kind"));
    }
    if handback.blocker.trim().is_empty()
        || handback.continuation_gate.trim().is_empty()
        || handback.ready_item_count == 0
    {
        return Err(invalid(
            "Leaf hand-back request lacks required continuation metadata",
        ));
    }
    let state = canonical_directory(preparation_state, "Preparation state")?;
    if canonical_directory(
        Path::new(&handback.preparation_state),
        "Hand-back preparation state",
    )? != state
    {
        return Err(invalid("Leaf hand-back preparationState is stale"));
    }
    let manifest_path = Path::new(&handback.batch_manifest_path);
    if let Some(supplied) = batch_manifest_path
        && canonical_file(supplied)? != canonical_file(manifest_path)?
    {
        return Err(invalid(
            "Hand-back manifest path conflicts with --batch-manifest-path",
        ));
    }
    if let Some(expected) = expected_manifest_sha256
        && !expected.eq_ignore_ascii_case(&handback.batch_manifest_sha256)
    {
        return Err(invalid(
            "Hand-back manifest digest conflicts with --expected-manifest-sha256",
        ));
    }
    let result = validate_focus_area_leaf_batch_impl(
        &state,
        manifest_path,
        skill_root,
        executable,
        Some(&handback.batch_manifest_sha256),
        after,
        limit,
        max_bytes,
        None,
        clock,
    )?;
    if result.get("batchId").and_then(Value::as_str) != Some(handback.batch_id.as_str())
        || result
            .get("stage")
            .and_then(|stage| serde_json::from_value::<FocusAreaLeafBatchStage>(stage.clone()).ok())
            != Some(handback.stage)
    {
        return Err(invalid("Leaf hand-back batch identity is stale"));
    }
    let (_, manifest, _) = read_batch_manifest_bytes(&state, manifest_path, clock)?;
    if manifest.preparation_identity != handback.preparation_identity
        || manifest.generation_id != handback.generation_id
        || manifest.stage != handback.stage
    {
        return Err(invalid("Leaf hand-back generation identity is stale"));
    }
    Ok(result)
}

fn canonical_missing_file(path: &Path) -> Result<PathBuf, AppError> {
    let path = path
        .parent()
        .ok_or_else(|| invalid("Hand-back output requires a parent directory"))?
        .join(
            path.file_name()
                .ok_or_else(|| invalid("Hand-back output requires a file name"))?,
        );
    Ok(std::path::absolute(path)?)
}

/// Reuses an immutable batch or reserves each currently owned workload exactly once.
fn existing_batch_for_items(
    state: &Path,
    directory: &Path,
    stage: FocusAreaLeafBatchStage,
    generation_id: &str,
    preparation_identity: &str,
    items: &[FocusAreaLeafBatchItem],
    clock: &dyn Clock,
) -> Result<Option<Value>, AppError> {
    for entry in fs::read_dir(directory)
        .map_err(|error| io_error("Cannot enumerate leaf batch manifests", error))?
    {
        let path = entry
            .map_err(|error| io_error("Cannot inspect leaf batch manifest entry", error))?
            .path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| !name.ends_with(".manifest.json"))
        {
            continue;
        }
        let bytes = read_bytes(&path, clock)?
            .ok_or_else(|| invalid("Leaf batch manifest disappeared during preparation"))?;
        let manifest: FocusAreaLeafBatchManifest =
            serde_json::from_slice(&bytes).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid existing leaf batch manifest",
                    error,
                )
            })?;
        if manifest.generation_id != generation_id
            || manifest.preparation_identity != preparation_identity
            || canonical_existing_or_error(&manifest.preparation_state)? != state
        {
            continue;
        }
        validate_batch_manifest(state, &manifest, &path)?;
        let exact_match = manifest.stage == stage
            && manifest.items.len() == items.len()
            && manifest.items.iter().all(|existing| {
                items.iter().any(|item| {
                    existing.item_id == item.item_id
                        && existing.assignment_path == item.assignment_path
                        && existing.assignment_sha256 == item.assignment_sha256
                        && existing.expected_output_path == item.expected_output_path
                })
            });
        let dispatch_path = batch_dispatch_path_from_manifest(&path)?;
        let dispatch = read_batch_dispatch(&dispatch_path, &manifest, clock)?;
        if exact_match {
            return Ok(Some(json!({
                "batchId": manifest.batch_id,
                "batchManifestPath": path_text(&path)?,
                "batchManifestSha256": bytes_hash(&bytes),
                "stage": manifest.stage,
                "itemCount": manifest.items.len(),
                "maxConcurrency": manifest.max_concurrency
            })));
        }
        let mut owns_overlapping_item = false;
        for (dispatch_item, manifest_item) in dispatch.items.iter().zip(&manifest.items) {
            if dispatch_item.state == FocusAreaLeafDispatchState::Completed {
                continue;
            }
            let overlapping_workload = batch_assignments_overlap(
                manifest.stage,
                std::slice::from_ref(manifest_item),
                stage,
                items,
                clock,
            )?;
            if overlapping_workload
                || items.iter().any(|item| {
                    item.item_id == manifest_item.item_id
                        || item.attempt_name == manifest_item.attempt_name
                        || item.assignment_path == manifest_item.assignment_path
                        || item.expected_output_path == manifest_item.expected_output_path
                })
            {
                owns_overlapping_item = true;
                break;
            }
        }
        if owns_overlapping_item {
            return Err(invalid(
                "An existing leaf batch still owns overlapping assignments",
            ));
        }
    }
    Ok(None)
}

/// Requires the active round's batch to drain and reconcile before replacement.
#[expect(
    clippy::too_many_arguments,
    reason = "Replacement retains independent generation, round, map, authority, and time inputs"
)]
fn ensure_active_verification_round_reconciled(
    state: &Path,
    generation_id: &str,
    active_round_id: Option<&str>,
    current_map_sha256: &str,
    operation: &OperationLock,
    skill_root: &Path,
    executable: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let directory = state.join("leaf-batches");
    if !directory
        .try_exists()
        .map_err(|error| io_error("Cannot inspect leaf batch directory", error))?
    {
        return Ok(());
    }
    let preparation_identity =
        focus_area_generation::active_preparation_identity_locked(operation, clock)?;
    let manifests = fs::read_dir(&directory)
        .map_err(|error| io_error("Cannot enumerate leaf batches", error))?
        .map(|entry| {
            entry
                .map_err(|error| io_error("Cannot inspect leaf batch entry", error))
                .map(|entry| entry.path())
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    for path in &manifests {
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| !name.ends_with(".manifest.json"))
        {
            continue;
        }
        let bytes = read_bytes(path, clock)?
            .ok_or_else(|| invalid("Leaf batch manifest disappeared during verification"))?;
        let manifest: FocusAreaLeafBatchManifest =
            serde_json::from_slice(&bytes).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid existing leaf batch manifest",
                    error,
                )
            })?;
        if manifest.generation_id != generation_id
            || manifest.preparation_identity != preparation_identity
        {
            continue;
        }
        validate_batch_manifest(state, &manifest, path)?;
        if manifest.stage == FocusAreaLeafBatchStage::ScopeVerificationFinalizer {
            let dispatch =
                read_batch_dispatch(&batch_dispatch_path_from_manifest(path)?, &manifest, clock)?;
            if live_dispatch_count(&dispatch.items) != 0
                || dispatch
                    .items
                    .iter()
                    .any(|item| item.state != FocusAreaLeafDispatchState::Completed)
            {
                return Err(invalid(
                    "The active verification round must drain its finalizer before replacement",
                ));
            }
        }
    }
    let Some(active_round_id) = active_round_id else {
        return Ok(());
    };
    for path in manifests {
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| !name.ends_with(".manifest.json"))
        {
            continue;
        }
        let bytes = read_bytes(&path, clock)?
            .ok_or_else(|| invalid("Leaf batch manifest disappeared during verification"))?;
        let manifest: FocusAreaLeafBatchManifest =
            serde_json::from_slice(&bytes).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid existing leaf batch manifest",
                    error,
                )
            })?;
        if manifest.generation_id != generation_id
            || manifest.preparation_identity != preparation_identity
            || manifest.stage != FocusAreaLeafBatchStage::ScopeVerificationShard
        {
            continue;
        }
        validate_batch_manifest(state, &manifest, &path)?;
        if manifest.round_id.as_deref() != Some(active_round_id) {
            continue;
        }
        let dispatch =
            read_batch_dispatch(&batch_dispatch_path_from_manifest(&path)?, &manifest, clock)?;
        if live_dispatch_count(&dispatch.items) != 0 {
            if manifest.map_sha256.as_deref() == Some(current_map_sha256) {
                return Err(invalid(
                    "The active verification round may still own overlapping assignments and must drain and reconcile before replacement",
                ));
            }
            return Err(invalid(
                "The active verification round must drain and reconcile before map repair and replacement",
            ));
        }
        if manifest.map_sha256.as_deref() == Some(current_map_sha256) {
            let reconciliation = reconcile_focus_area_leaf_batch_impl(
                state,
                &path,
                skill_root,
                executable,
                None,
                ReconciliationPersistence::ReceiptOnly,
                Some(operation),
                clock,
            )?;
            if reconciliation.get("batchComplete").and_then(Value::as_bool) != Some(true)
                || reconciliation.get("drainComplete").and_then(Value::as_bool) != Some(true)
            {
                return Err(invalid(
                    "The active verification round must drain and reconcile before replacement, including overlapping or disjoint selections",
                ));
            }
        } else if dispatch
            .items
            .iter()
            .any(|item| item.state != FocusAreaLeafDispatchState::Completed)
            || dispatch.reconciled.as_ref().is_none_or(|reconciliation| {
                reconciliation.map_sha256.as_deref() != manifest.map_sha256.as_deref()
            })
        {
            return Err(invalid(
                "The active verification round must drain and reconcile before map repair and replacement",
            ));
        }
    }
    Ok(())
}

/// Rejects map mutation while verification batches still own work.
///
/// This helper intentionally does not acquire the generation lock. Callers
/// retain the map sibling lock so inspection and map publication remain ordered
/// with verification-batch publication.
///
/// # Errors
///
/// Returns an error for invalid batch state or outstanding verification work.
pub(crate) fn ensure_no_outstanding_verification_batches(
    state: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let state = canonical_existing_or_error(state)?;
    let directory = state.join("leaf-batches");
    if !directory
        .try_exists()
        .map_err(|error| io_error("Cannot inspect leaf batch directory", error))?
    {
        return Ok(());
    }

    let attempts_path = state.join("scope-verification-attempts.json");
    let active_round = if attempts_path
        .try_exists()
        .map_err(|error| io_error("Cannot inspect verification attempts record", error))?
    {
        let generation_id = generation_id(&state)?;
        let log = read_verification_attempt_log(&attempts_path, &generation_id, clock)?;
        Some((log.generation_id, log.active_round_id))
    } else {
        None
    };
    let current_map_sha256 = read_bytes(&state.join("focus-area-map.json"), clock)?
        .map(|bytes| bytes_hash(&bytes).to_ascii_lowercase());

    for entry in fs::read_dir(&directory)
        .map_err(|error| io_error("Cannot enumerate leaf batches", error))?
    {
        let path = entry
            .map_err(|error| io_error("Cannot inspect leaf batch entry", error))?
            .path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| !name.ends_with(".manifest.json"))
        {
            continue;
        }
        let bytes = read_bytes(&path, clock)?
            .ok_or_else(|| invalid("Leaf batch manifest disappeared during map repair"))?;
        let manifest: FocusAreaLeafBatchManifest =
            serde_json::from_slice(&bytes).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid existing leaf batch manifest",
                    error,
                )
            })?;
        let is_shard = manifest.stage == FocusAreaLeafBatchStage::ScopeVerificationShard;
        if is_shard && active_round.is_none() {
            return Err(invalid(
                "Verification attempts record is missing while a verification shard manifest exists",
            ));
        }
        let belongs_to_active_round = is_shard
            && active_round
                .as_ref()
                .is_some_and(|(generation_id, active_round_id)| {
                    manifest.generation_id == *generation_id
                        && manifest.round_id.as_deref() == Some(active_round_id)
                });
        let is_finalizer = manifest.stage == FocusAreaLeafBatchStage::ScopeVerificationFinalizer;
        let active_or_current_finalizer =
            is_finalizer && manifest.map_sha256.as_ref() == current_map_sha256.as_ref();
        if !belongs_to_active_round && !is_finalizer {
            continue;
        }

        validate_batch_manifest(&state, &manifest, &path)?;
        let dispatch =
            read_batch_dispatch(&batch_dispatch_path_from_manifest(&path)?, &manifest, clock)?;
        let has_incomplete_item = dispatch
            .items
            .iter()
            .any(|item| item.state != FocusAreaLeafDispatchState::Completed);
        if live_dispatch_count(&dispatch.items) != 0
            || has_incomplete_item
            || (belongs_to_active_round && dispatch.reconciled.is_none())
            || (active_or_current_finalizer && dispatch.reconciled.is_none())
        {
            return Err(invalid(
                "Focus-area map repair cannot proceed while an active verification batch is outstanding or unreconciled",
            ));
        }
    }
    Ok(())
}

/// Compares stage-local workload identities that may differ in assignment paths.
fn batch_workload_overlaps(
    stage: FocusAreaLeafBatchStage,
    existing: &[FocusAreaLeafBatchItem],
    candidate: &[FocusAreaLeafBatchItem],
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    let existing = batch_workload_keys(stage, existing, clock)?;
    let candidate = batch_workload_keys(stage, candidate, clock)?;
    Ok(existing.intersection(&candidate).next().is_some())
}

/// Compares ownership identities across compatible leaf stages.
fn batch_assignments_overlap(
    existing_stage: FocusAreaLeafBatchStage,
    existing: &[FocusAreaLeafBatchItem],
    candidate_stage: FocusAreaLeafBatchStage,
    candidate: &[FocusAreaLeafBatchItem],
    clock: &dyn Clock,
) -> Result<bool, AppError> {
    if existing_stage == candidate_stage {
        return batch_workload_overlaps(existing_stage, existing, candidate, clock);
    }
    let existing_verification = matches!(
        existing_stage,
        FocusAreaLeafBatchStage::ScopeVerificationShard
            | FocusAreaLeafBatchStage::ScopeVerificationFinalizer
    );
    let candidate_verification = matches!(
        candidate_stage,
        FocusAreaLeafBatchStage::ScopeVerificationShard
            | FocusAreaLeafBatchStage::ScopeVerificationFinalizer
    );
    Ok(existing_verification && candidate_verification)
}

/// Extracts stable workload ownership identities from immutable assignments.
fn batch_workload_keys(
    stage: FocusAreaLeafBatchStage,
    items: &[FocusAreaLeafBatchItem],
    clock: &dyn Clock,
) -> Result<HashSet<String>, AppError> {
    let mut keys = HashSet::new();
    for item in items {
        let bytes = read_bytes(Path::new(&item.assignment_path), clock)?
            .ok_or_else(|| invalid("Batch assignment is missing during overlap detection"))?;
        if bytes_hash(&bytes) != item.assignment_sha256 {
            return Err(invalid("Batch assignment changed during overlap detection"));
        }
        match stage {
            FocusAreaLeafBatchStage::ReferenceExpansion => {
                let assignment: ReferenceExpansionAssignment = serde_json::from_slice(&bytes)?;
                keys.insert(format!("reference:{}", assignment.reference_id));
            }
            FocusAreaLeafBatchStage::ChapterCategorization => {
                let assignment: ChapterCategorizationAssignment = serde_json::from_slice(&bytes)?;
                keys.extend(
                    assignment
                        .chapters
                        .into_iter()
                        .map(|chapter| format!("chapter:{}", chapter.chapter_id)),
                );
            }
            FocusAreaLeafBatchStage::ScopeVerificationShard => {
                let assignment: ScopeVerificationShardAssignment = serde_json::from_slice(&bytes)?;
                keys.extend(
                    assignment
                        .category_ids
                        .into_iter()
                        .map(|category_id| format!("category:{category_id}")),
                );
            }
            FocusAreaLeafBatchStage::ScopeVerificationFinalizer => {
                keys.insert("finalizer".to_owned());
            }
        }
    }
    Ok(keys)
}

/// Extracts every assignment from one fully materialized verification page.
fn batch_assignment_paths_from_page(page: &Value) -> Result<Vec<PathBuf>, AppError> {
    page.get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("Verification shard page is missing items"))?
        .iter()
        .map(|item| {
            item.get("assignmentPath")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .ok_or_else(|| invalid("Verification shard item is missing assignmentPath"))
        })
        .collect()
}

/// Derives stable batch identity and durable output metadata from an assignment.
fn batch_item_metadata(
    stage: FocusAreaLeafBatchStage,
    bytes: &[u8],
    operation: &OperationLock,
    state: &Path,
    clock: &dyn Clock,
) -> Result<(String, String, String), AppError> {
    let expected_generation = generation_id(state)?;
    let expected_snapshot = canonical_file(&state.join(instruction_sources::SNAPSHOT_RECORD_FILE))?;
    let parse_error = |name: &str, error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Invalid {name} assignment"),
            error,
        )
    };
    match stage {
        FocusAreaLeafBatchStage::ReferenceExpansion => {
            let assignment: ReferenceExpansionAssignment = serde_json::from_slice(bytes)
                .map_err(|error| parse_error("reference expansion", error))?;
            if assignment.generation_id != expected_generation
                || canonical_existing_or_error(&assignment.source_snapshot_path)?
                    != expected_snapshot
            {
                return Err(invalid("Reference expansion generation binding is stale"));
            }
            Ok((
                assignment.reference_id.clone(),
                Path::new(&assignment.result_output_path)
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .unwrap_or("reference-expansion")
                    .to_owned(),
                canonical_child_text(state, &assignment.result_output_path)?,
            ))
        }
        FocusAreaLeafBatchStage::ChapterCategorization => {
            let assignment: ChapterCategorizationAssignment = serde_json::from_slice(bytes)
                .map_err(|error| parse_error("chapter categorization", error))?;
            if assignment.generation_id != expected_generation
                || canonical_existing_or_error(&assignment.source_snapshot_path)?
                    != expected_snapshot
            {
                return Err(invalid(
                    "Chapter categorization generation binding is stale",
                ));
            }
            Ok((
                assignment.worker_id.clone(),
                assignment.worker_id,
                canonical_child_text(state, &assignment.output_part_path)?,
            ))
        }
        FocusAreaLeafBatchStage::ScopeVerificationShard => {
            let assignment: ScopeVerificationShardAssignment = serde_json::from_slice(bytes)
                .map_err(|error| parse_error("scope verification shard", error))?;
            if assignment.generation_id != expected_generation {
                return Err(invalid(
                    "Scope verification shard generation binding is stale",
                ));
            }
            let selected: BTreeSet<_> = assignment.category_ids.iter().cloned().collect();
            let expected = focus_area_verify::chapter_digest_targets(
                state,
                Path::new(&assignment.map_path),
                &expected_generation,
                &selected,
                clock,
            )?;
            let actual = assignment
                .target_chapters
                .iter()
                .map(|target| {
                    (
                        target.chapter_id.as_str(),
                        target.category_id.as_str(),
                        target.expected_digest.as_str(),
                    )
                })
                .collect::<BTreeSet<_>>();
            let expected = expected
                .iter()
                .map(|target| {
                    (
                        target.chapter_id.as_str(),
                        target.category_id.as_str(),
                        target.expected_digest.as_str(),
                    )
                })
                .collect::<BTreeSet<_>>();
            if actual.len() != assignment.target_chapters.len() || !actual.is_subset(&expected) {
                return Err(invalid(
                    "Scope verification target chapters do not match the current chapter digests",
                ));
            }
            Ok((
                assignment.shard_id,
                assignment.attempt_name,
                canonical_child_text(state, &assignment.draft_input_path)?,
            ))
        }
        FocusAreaLeafBatchStage::ScopeVerificationFinalizer => {
            let assignment: ScopeVerificationFinalizerAssignment = serde_json::from_slice(bytes)
                .map_err(|error| parse_error("scope verification finalizer", error))?;
            if assignment.generation_id != expected_generation {
                return Err(invalid(
                    "Scope verification finalizer generation binding is stale",
                ));
            }
            let identity =
                focus_area_generation::active_preparation_identity_locked(operation, clock)?;
            if identity.trim().is_empty() {
                return Err(invalid("Preparation identity is empty"));
            }
            Ok((
                assignment.attempt_name.clone(),
                assignment.attempt_name,
                canonical_child_text(state, &assignment.draft_input_path)?,
            ))
        }
    }
}

/// Resolves an absolute output path without allowing it to escape the generation.
fn canonical_child_text(root: &Path, path: &str) -> Result<String, AppError> {
    let path = resolve_nonexisting_path(Path::new(path))?;
    if !path.starts_with(root) {
        return Err(invalid(
            "Batch expected output path escapes preparation state",
        ));
    }
    path_text(&path)
}

/// Requires a shared optional batch binding to agree across all items.
fn bind_optional_value(
    slot: &mut Option<String>,
    value: String,
    label: &str,
) -> Result<(), AppError> {
    if let Some(existing) = slot
        && existing != &value
    {
        return Err(invalid(format!(
            "All batch items must share the same {label}"
        )));
    }
    *slot = Some(value);
    Ok(())
}

/// Enforces the batch's pairwise identifier and path invariants.
fn validate_batch_item_identities(items: &[FocusAreaLeafBatchItem]) -> Result<(), AppError> {
    let mut item_ids = HashSet::new();
    let mut attempt_names = HashSet::new();
    let mut assignments = HashSet::new();
    let mut outputs = HashSet::new();
    for item in items {
        validate_bounded_id("batch itemId", &item.item_id)?;
        validate_bounded_id("batch attemptName", &item.attempt_name)?;
        if !item_ids.insert(item.item_id.as_str())
            || !attempt_names.insert(item.attempt_name.as_str())
            || !assignments.insert(item.assignment_path.as_str())
            || !outputs.insert(item.expected_output_path.as_str())
        {
            return Err(invalid(
                "Batch itemId, attemptName, assignmentPath, and expectedOutputPath must be pairwise distinct",
            ));
        }
        if item.assignment_sha256.len() != 64
            || !item
                .assignment_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid(
                "Batch assignmentSha256 must be 64 hexadecimal bytes",
            ));
        }
    }
    Ok(())
}

/// Creates the initial pending ownership journal from an immutable manifest.
fn initial_batch_dispatch(
    manifest: &FocusAreaLeafBatchManifest,
) -> Result<FocusAreaLeafBatchDispatch, AppError> {
    validate_batch_item_identities(&manifest.items)?;
    Ok(FocusAreaLeafBatchDispatch {
        schema_version: DISPATCH_SCHEMA_VERSION,
        batch_id: manifest.batch_id.clone(),
        max_observed_concurrency: 0,
        items: manifest
            .items
            .iter()
            .map(|item| FocusAreaLeafDispatchItem {
                item_id: item.item_id.clone(),
                attempt_name: item.attempt_name.clone(),
                assignment_sha256: item.assignment_sha256.clone(),
                state: FocusAreaLeafDispatchState::Pending,
                agent_id: None,
                dispatch_attempt_token: None,
                attempt_count: 0,
                claimed_at_utc: None,
                dispatched_at_utc: None,
                completed_at_utc: None,
                attempts: Vec::new(),
            })
            .collect(),
        reconciled: None,
    })
}

/// Validates a batch and returns one byte-budgeted page of dispatch-ready items.
#[expect(
    clippy::too_many_arguments,
    reason = "The native CLI contract supplies independent paging and authority arguments"
)]
pub fn validate_focus_area_leaf_batch(
    preparation_state: &Path,
    batch_manifest_path: &Path,
    skill_root: &Path,
    executable: &Path,
    after: Option<&str>,
    limit: NonZeroUsize,
    max_bytes: usize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    validate_focus_area_leaf_batch_with_manifest_sha256(
        preparation_state,
        batch_manifest_path,
        skill_root,
        executable,
        None,
        after,
        limit,
        max_bytes,
        clock,
    )
}

/// Validates a batch and optionally binds it to an expected manifest digest.
#[expect(
    clippy::too_many_arguments,
    reason = "The native CLI contract supplies independent paging and authority arguments"
)]
pub fn validate_focus_area_leaf_batch_with_manifest_sha256(
    preparation_state: &Path,
    batch_manifest_path: &Path,
    skill_root: &Path,
    executable: &Path,
    expected_manifest_sha256: Option<&str>,
    after: Option<&str>,
    limit: NonZeroUsize,
    max_bytes: usize,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    validate_focus_area_leaf_batch_impl(
        preparation_state,
        batch_manifest_path,
        skill_root,
        executable,
        expected_manifest_sha256,
        after,
        limit,
        max_bytes,
        None,
        clock,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "The internal path shares paging, authority, and retained-lock arguments"
)]
fn validate_focus_area_leaf_batch_impl(
    preparation_state: &Path,
    batch_manifest_path: &Path,
    skill_root: &Path,
    executable: &Path,
    expected_manifest_sha256: Option<&str>,
    after: Option<&str>,
    limit: NonZeroUsize,
    max_bytes: usize,
    retained_operation: Option<&OperationLock>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    validate_output_limit(max_bytes)?;
    let state = canonical_directory(preparation_state, "Preparation state")?;
    let (generation_id, owned_operation) = if retained_operation.is_some() {
        (generation_id(&state)?, None)
    } else {
        validated_generation(&state, clock)?
    };
    let operation = retained_operation
        .or(owned_operation.as_ref())
        .ok_or_else(|| invalid("Batch validation requires a generation lock"))?;
    validate_generation_snapshot_locked(operation, &state, clock)?;
    let (manifest_path, manifest, manifest_bytes) =
        read_batch_manifest_bytes(&state, batch_manifest_path, clock)?;
    let manifest_sha256 = bytes_hash(&manifest_bytes);
    if expected_manifest_sha256.is_some_and(|expected| {
        expected.len() != 64 || !expected.eq_ignore_ascii_case(&manifest_sha256)
    }) {
        return Err(invalid(
            "Batch manifest SHA-256 does not match the expected digest",
        ));
    }
    // The preparation call already validated every immutable assignment. A ready
    // page only needs to re-establish shared authority and verify the bytes for
    // the descriptors it actually returns.
    _ = leaf_bootstrap(skill_root, executable)?;
    if generation_id != manifest.generation_id
        || focus_area_generation::active_preparation_identity_locked(operation, clock)?
            != manifest.preparation_identity
    {
        return Err(invalid("Batch generation or preparation identity is stale"));
    }
    let attempts_path = state.join("scope-verification-attempts.json");
    if let Some(expected_map_sha256) = &manifest.map_sha256 {
        let actual = bytes_hash(
            &read_bytes(&state.join("focus-area-map.json"), clock)?
                .ok_or_else(|| invalid("Batch focus-area map is missing"))?,
        )
        .to_ascii_lowercase();
        if &actual != expected_map_sha256 {
            return Err(invalid("Batch mapSha256 is stale"));
        }
    }
    if manifest.stage == FocusAreaLeafBatchStage::ScopeVerificationShard {
        validate_batch_verification_round(&manifest, &attempts_path, clock)?;
    }
    if manifest.stage == FocusAreaLeafBatchStage::ScopeVerificationFinalizer
        && manifest.round_id.is_some()
    {
        return Err(invalid(
            "Finalizer batch must not bind a verification round",
        ));
    }
    let dispatch_path = batch_dispatch_path_from_manifest(&manifest_path)?;
    let dispatch = read_batch_dispatch(&dispatch_path, &manifest, clock)?;
    let after_index = parse_batch_after(after, &manifest.batch_id, &manifest.items)?;
    let ready: Vec<_> = manifest
        .items
        .iter()
        .zip(dispatch.items.iter())
        .enumerate()
        .filter(|(_, (_, dispatch))| {
            matches!(
                dispatch.state,
                FocusAreaLeafDispatchState::Pending | FocusAreaLeafDispatchState::Failed
            ) && dispatch.attempt_count < MAX_LEAF_ATTEMPTS
        })
        .map(|(index, (item, _))| {
            (
                index,
                json!({
                    "itemId": item.item_id,
                    "attemptName": item.attempt_name,
                    "assignmentPath": item.assignment_path,
                    "dispatchPrompt": compact_leaf_dispatch_prompt(&item.assignment_path)
                }),
            )
        })
        .collect();
    let page = pack_batch_dispatch_page(
        &manifest,
        &manifest_sha256,
        &ready,
        after_index,
        limit,
        max_bytes,
    )?;
    for item_id in page
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("itemId").and_then(Value::as_str))
    {
        let item = manifest
            .items
            .iter()
            .find(|item| item.item_id == item_id)
            .ok_or_else(|| invalid("Ready page item is absent from batch manifest"))?;
        let bytes = read_bytes(Path::new(&item.assignment_path), clock)?
            .ok_or_else(|| invalid("Batch assignment file is missing"))?;
        if bytes_hash(&bytes) != item.assignment_sha256 {
            return Err(invalid(
                "Batch assignment digest does not match the manifest",
            ));
        }
    }
    Ok(page)
}

/// Records one atomic ownership transition for a leaf batch item.
#[expect(
    clippy::too_many_arguments,
    reason = "The native CLI contract requires independent transition binding arguments"
)]
pub fn record_focus_area_leaf_dispatch(
    preparation_state: &Path,
    batch_manifest_path: &Path,
    item_id: &str,
    operation: &str,
    dispatch_attempt_token: Option<&str>,
    agent_id: Option<&str>,
    outcome: Option<&str>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(preparation_state, "Preparation state")?;
    let (manifest_path, manifest) = read_batch_manifest(&state, batch_manifest_path, clock)?;
    let (generation_id, operation_lock) = validated_generation(&state, clock)?;
    if generation_id != manifest.generation_id {
        return Err(invalid("Batch generation is no longer active"));
    }
    let operation_lock =
        operation_lock.ok_or_else(|| invalid("Dispatch recording requires a generation lock"))?;
    let identity =
        focus_area_generation::active_preparation_identity_locked(&operation_lock, clock)?;
    if identity != manifest.preparation_identity {
        return Err(invalid("Batch preparation identity is no longer active"));
    }
    let dispatch_path = batch_dispatch_path_from_manifest(&manifest_path)?;
    if operation == "intent" {
        let item = manifest
            .items
            .iter()
            .find(|item| item.item_id == item_id)
            .ok_or_else(|| invalid("Leaf batch itemId is unknown"))?;
        validate_dispatch_intent_binding(&state, &manifest, item, clock)?;
        ensure_global_dispatch_capacity(
            &state,
            &manifest,
            item,
            &manifest_path,
            &operation_lock,
            clock,
        )?;
    }
    let transaction = FileTransaction::open_existing_parent(&dispatch_path, clock)?;
    let mut dispatch = read_batch_dispatch_from_transaction(&transaction, &manifest)?;
    let live_before = live_dispatch_count(&dispatch.items);
    let item = dispatch
        .items
        .iter_mut()
        .find(|item| item.item_id == item_id)
        .ok_or_else(|| invalid("Leaf batch itemId is unknown"))?;
    let now = clock.now().to_string();
    let requested = match operation {
        "intent" => {
            if dispatch_attempt_token.is_some() {
                return Err(invalid("Dispatch intent must omit dispatchAttemptToken"));
            }
            if !matches!(
                item.state,
                FocusAreaLeafDispatchState::Pending | FocusAreaLeafDispatchState::Failed
            ) {
                return Err(invalid(
                    "Dispatch intent requires pending or resolved failed ownership",
                ));
            }
            if item.attempt_count >= MAX_LEAF_ATTEMPTS {
                return Err(invalid("Leaf item has exhausted its three attempts"));
            }
            if live_before >= manifest.max_concurrency {
                return Err(invalid("Leaf batch concurrency limit is exhausted"));
            }
            item.attempt_count = item
                .attempt_count
                .checked_add(1)
                .ok_or_else(|| invalid("Leaf attempt count overflow"))?;
            item.state = FocusAreaLeafDispatchState::Dispatching;
            item.claimed_at_utc = Some(now.clone());
            item.dispatched_at_utc = None;
            item.completed_at_utc = None;
            item.agent_id = None;
            let token = Uuid::new_v4().to_string();
            item.dispatch_attempt_token = Some(token.clone());
            item.attempts.push(FocusAreaLeafDispatchAttemptWindow {
                dispatch_attempt_token: token,
                claimed_at_utc: now,
                dispatched_at_utc: None,
                completed_at_utc: None,
            });
            "dispatching"
        }
        "acknowledge" => {
            validate_dispatch_attempt_token(item, dispatch_attempt_token)?;
            let agent_id = agent_id
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| invalid("Acknowledge requires agentId"))?;
            if item.state != FocusAreaLeafDispatchState::Dispatching {
                return Err(invalid("Acknowledge requires dispatching ownership"));
            }
            item.state = FocusAreaLeafDispatchState::Active;
            item.agent_id = Some(agent_id.to_owned());
            item.dispatched_at_utc = Some(now.clone());
            current_attempt_window(item, dispatch_attempt_token)?.dispatched_at_utc = Some(now);
            "active"
        }
        "uncertain" => {
            validate_dispatch_attempt_token(item, dispatch_attempt_token)?;
            if item.state != FocusAreaLeafDispatchState::Dispatching {
                return Err(invalid("Uncertain requires dispatching ownership"));
            }
            item.state = FocusAreaLeafDispatchState::Uncertain;
            "uncertain"
        }
        "resolve" => {
            validate_dispatch_attempt_token(item, dispatch_attempt_token)?;
            if !matches!(
                item.state,
                FocusAreaLeafDispatchState::Active | FocusAreaLeafDispatchState::Uncertain
            ) {
                return Err(invalid("Resolve requires active or uncertain ownership"));
            }
            match (&item.state, item.agent_id.as_deref(), agent_id) {
                (FocusAreaLeafDispatchState::Active, Some(recorded), Some(supplied))
                    if recorded == supplied => {}
                (FocusAreaLeafDispatchState::Active, _, _) => {
                    return Err(invalid(
                        "Resolve active ownership requires the recorded agentId",
                    ));
                }
                (FocusAreaLeafDispatchState::Uncertain, None, None) => {}
                (FocusAreaLeafDispatchState::Uncertain, None, Some(_)) => {
                    return Err(invalid("Resolve uncertain ownership must omit agentId"));
                }
                _ => return Err(invalid("Resolve ownership binding is invalid")),
            }
            let outcome = outcome.ok_or_else(|| invalid("Resolve requires outcome"))?;
            item.state = match outcome {
                "completed" => FocusAreaLeafDispatchState::Completed,
                "failed" => FocusAreaLeafDispatchState::Failed,
                _ => return Err(invalid("Resolve outcome must be completed or failed")),
            };
            item.completed_at_utc = Some(now.clone());
            current_attempt_window(item, dispatch_attempt_token)?.completed_at_utc = Some(now);
            outcome
        }
        _ => return Err(invalid("Unknown leaf dispatch operation")),
    };
    let attempt_count = item.attempt_count;
    let attempt_token = item.dispatch_attempt_token.clone();
    let current = live_dispatch_count(&dispatch.items);
    dispatch.max_observed_concurrency = dispatch.max_observed_concurrency.max(current);
    transaction.write_bytes(&serde_json::to_vec(&dispatch)?)?;
    Ok(json!({
        "batchId": manifest.batch_id,
        "itemId": item_id,
        "state": requested,
        "attemptCount": attempt_count,
        "attemptToken": attempt_token,
        "liveCount": current
    }))
}

/// Binds a transition to the exact intent that created its ownership attempt.
fn validate_dispatch_attempt_token(
    item: &FocusAreaLeafDispatchItem,
    supplied: Option<&str>,
) -> Result<(), AppError> {
    let supplied = supplied
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| invalid("Dispatch transition requires dispatchAttemptToken"))?;
    if item.dispatch_attempt_token.as_deref() != Some(supplied) {
        return Err(invalid(
            "Dispatch attempt token does not match current ownership",
        ));
    }
    Ok(())
}

/// Returns the window bound to the transition's opaque attempt token.
fn current_attempt_window<'a>(
    item: &'a mut FocusAreaLeafDispatchItem,
    token: Option<&str>,
) -> Result<&'a mut FocusAreaLeafDispatchAttemptWindow, AppError> {
    let token = token
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| invalid("Dispatch transition requires dispatchAttemptToken"))?;
    item.attempts
        .iter_mut()
        .find(|attempt| attempt.dispatch_attempt_token == token)
        .ok_or_else(|| invalid("Dispatch attempt window is missing"))
}

/// Revalidates immutable assignment and verification authority before intent.
fn validate_dispatch_intent_binding(
    state: &Path,
    manifest: &FocusAreaLeafBatchManifest,
    item: &FocusAreaLeafBatchItem,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let assignment_bytes = read_bytes(Path::new(&item.assignment_path), clock)?
        .ok_or_else(|| invalid("Batch assignment is missing before dispatch intent"))?;
    if bytes_hash(&assignment_bytes) != item.assignment_sha256 {
        return Err(invalid("Batch assignment changed before dispatch intent"));
    }
    if let Some(expected) = manifest.map_sha256.as_deref() {
        let actual = bytes_hash(
            &read_bytes(&state.join("focus-area-map.json"), clock)?
                .ok_or_else(|| invalid("Batch verification map is missing"))?,
        );
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(invalid(
                "Batch verification map changed before dispatch intent",
            ));
        }
    }
    if manifest.stage == FocusAreaLeafBatchStage::ScopeVerificationShard {
        validate_batch_verification_round(
            manifest,
            &state.join("scope-verification-attempts.json"),
            clock,
        )?;
    }
    Ok(())
}

/// Enforces one generation-wide ownership and live-capacity boundary.
fn ensure_global_dispatch_capacity(
    state: &Path,
    selected_manifest: &FocusAreaLeafBatchManifest,
    selected_item: &FocusAreaLeafBatchItem,
    selected_manifest_path: &Path,
    operation: &OperationLock,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let directory = canonical_directory(&state.join("leaf-batches"), "Leaf batch directory")?;
    let preparation_identity =
        focus_area_generation::active_preparation_identity_locked(operation, clock)?;
    let mut live = 0_u32;
    for entry in fs::read_dir(&directory)
        .map_err(|error| io_error("Cannot enumerate leaf batches", error))?
    {
        let path = entry
            .map_err(|error| io_error("Cannot inspect leaf batch entry", error))?
            .path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| !name.ends_with(".manifest.json"))
        {
            continue;
        }
        let bytes = read_bytes(&path, clock)?
            .ok_or_else(|| invalid("Leaf batch manifest disappeared during dispatch"))?;
        let manifest: FocusAreaLeafBatchManifest =
            serde_json::from_slice(&bytes).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid leaf batch manifest",
                    error,
                )
            })?;
        if manifest.generation_id != selected_manifest.generation_id
            || manifest.preparation_identity != preparation_identity
        {
            continue;
        }
        validate_batch_manifest(state, &manifest, &path)?;
        let dispatch =
            read_batch_dispatch(&batch_dispatch_path_from_manifest(&path)?, &manifest, clock)?;
        live = live.saturating_add(live_dispatch_count(&dispatch.items));
        if path != selected_manifest_path {
            for (manifest_item, dispatch_item) in manifest.items.iter().zip(&dispatch.items) {
                if dispatch_item.state == FocusAreaLeafDispatchState::Completed {
                    continue;
                }
                let selected_overlap = batch_assignments_overlap(
                    manifest.stage,
                    std::slice::from_ref(manifest_item),
                    selected_manifest.stage,
                    std::slice::from_ref(selected_item),
                    clock,
                )?;
                if selected_overlap {
                    return Err(invalid(
                        "Another live leaf batch owns the selected assignment",
                    ));
                }
            }
        }
    }
    if live >= MAX_PREP_LEAF_CONCURRENCY {
        return Err(invalid(
            "Generation-wide leaf dispatch capacity is exhausted",
        ));
    }
    Ok(())
}

/// Counts ownership states that occupy rolling-pool capacity.
fn live_dispatch_count(items: &[FocusAreaLeafDispatchItem]) -> u32 {
    u32::try_from(
        items
            .iter()
            .filter(|item| {
                matches!(
                    item.state,
                    FocusAreaLeafDispatchState::Dispatching
                        | FocusAreaLeafDispatchState::Active
                        | FocusAreaLeafDispatchState::Uncertain
                )
            })
            .count(),
    )
    .unwrap_or(u32::MAX)
}

/// Reads and validates the manifest from its canonical managed location.
fn read_batch_manifest(
    state: &Path,
    path: &Path,
    clock: &dyn Clock,
) -> Result<(PathBuf, FocusAreaLeafBatchManifest), AppError> {
    let (path, manifest, _) = read_batch_manifest_bytes(state, path, clock)?;
    Ok((path, manifest))
}

/// Reads immutable manifest bytes after canonical location validation.
pub(crate) fn read_batch_manifest_bytes(
    state: &Path,
    path: &Path,
    clock: &dyn Clock,
) -> Result<(PathBuf, FocusAreaLeafBatchManifest, Vec<u8>), AppError> {
    let path = canonical_file(path)?;
    let directory = canonical_directory(&state.join("leaf-batches"), "Leaf batch directory")?;
    if path.parent() != Some(directory.as_path()) {
        return Err(invalid("Batch manifest must be inside leaf-batches"));
    }
    let bytes = read_bytes(&path, clock)?.ok_or_else(|| invalid("Batch manifest is missing"))?;
    let manifest: FocusAreaLeafBatchManifest = serde_json::from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid leaf batch manifest",
            error,
        )
    })?;
    validate_batch_manifest(state, &manifest, &path)?;
    Ok((path, manifest, bytes))
}

/// Rejects batch manifests emitted by an incompatible utility version.
fn validate_batch_manifest(
    _state: &Path,
    manifest: &FocusAreaLeafBatchManifest,
    _path: &Path,
) -> Result<(), AppError> {
    if manifest.schema_version != BATCH_MANIFEST_SCHEMA_VERSION {
        return Err(invalid("Invalid leaf batch manifest header"));
    }
    Ok(())
}

/// Resolves the immutable manifest's sibling dispatch journal path.
fn batch_dispatch_path_from_manifest(path: &Path) -> Result<PathBuf, AppError> {
    let file = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Batch manifest has no filename"))?;
    let batch_id = file
        .strip_suffix(".manifest.json")
        .ok_or_else(|| invalid("Batch manifest filename is invalid"))?;
    path.parent()
        .map(|parent| parent.join(format!("{batch_id}.dispatch.json")))
        .ok_or_else(|| invalid("Batch manifest has no parent"))
}

/// Verifies a continuation's sibling journal has released every ownership slot.
pub(crate) fn validate_drained_batch_dispatch(
    manifest_path: &Path,
    manifest: &FocusAreaLeafBatchManifest,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let dispatch_path = batch_dispatch_path_from_manifest(manifest_path)?;
    let dispatch = read_batch_dispatch(&dispatch_path, manifest, clock)?;
    if dispatch
        .items
        .iter()
        .any(|item| !matches!(item.state, FocusAreaLeafDispatchState::Completed))
    {
        return Err(invalid(
            "Worker continuation batch dispatch ownership has not drained",
        ));
    }
    Ok(())
}

/// Reads a dispatch journal while binding it to the supplied manifest.
fn read_batch_dispatch(
    path: &Path,
    manifest: &FocusAreaLeafBatchManifest,
    clock: &dyn Clock,
) -> Result<FocusAreaLeafBatchDispatch, AppError> {
    let bytes =
        read_bytes(path, clock)?.ok_or_else(|| invalid("Batch dispatch journal is missing"))?;
    parse_batch_dispatch(&bytes, manifest)
}

/// Reads the dispatch journal through its retained transaction lock.
fn read_batch_dispatch_from_transaction(
    transaction: &FileTransaction<'_>,
    manifest: &FocusAreaLeafBatchManifest,
) -> Result<FocusAreaLeafBatchDispatch, AppError> {
    let bytes = transaction
        .read_bytes()?
        .ok_or_else(|| invalid("Batch dispatch journal is missing"))?;
    parse_batch_dispatch(&bytes, manifest)
}

/// Parses and validates a dispatch journal against immutable item bindings.
fn parse_batch_dispatch(
    bytes: &[u8],
    manifest: &FocusAreaLeafBatchManifest,
) -> Result<FocusAreaLeafBatchDispatch, AppError> {
    let dispatch: FocusAreaLeafBatchDispatch = serde_json::from_slice(bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid leaf batch dispatch journal",
            error,
        )
    })?;
    if dispatch.schema_version != DISPATCH_SCHEMA_VERSION || dispatch.batch_id != manifest.batch_id
    {
        return Err(invalid(
            "Batch dispatch journal does not match its manifest",
        ));
    }
    Ok(dispatch)
}

/// Confirms a shard batch remains bound to the active verification round.
fn validate_batch_verification_round(
    manifest: &FocusAreaLeafBatchManifest,
    path: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let attempts = read_verification_attempt_log(path, &manifest.generation_id, clock)?;
    if attempts.map_sha256 != manifest.map_sha256.clone().unwrap_or_default()
        || Some(&attempts.active_round_id) != manifest.round_id.as_ref()
    {
        return Err(invalid(
            "Batch no longer binds the active verification round",
        ));
    }
    Ok(())
}

/// Decodes a batch-local paging cursor after validating its identity.
fn parse_batch_after(
    after: Option<&str>,
    batch_id: &str,
    items: &[FocusAreaLeafBatchItem],
) -> Result<Option<usize>, AppError> {
    let Some(after) = after else {
        return Ok(None);
    };
    let (cursor_batch, item_id) = after
        .split_once(':')
        .ok_or_else(|| invalid("Invalid leaf batch cursor"))?;
    if cursor_batch != batch_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Leaf batch cursor belongs to a different batch",
        ));
    }
    items
        .iter()
        .position(|item| item.item_id == item_id)
        .map(Some)
        .ok_or_else(|| invalid("Invalid leaf batch cursor"))
}

/// Selects the largest ready-item page within limit and byte budgets.
fn pack_batch_dispatch_page(
    manifest: &FocusAreaLeafBatchManifest,
    manifest_sha256: &str,
    ready: &[(usize, Value)],
    after_index: Option<usize>,
    limit: NonZeroUsize,
    max_bytes: usize,
) -> Result<Value, AppError> {
    let start = after_index.map_or(0, |index| index.saturating_add(1));
    let ready = ready
        .iter()
        .filter(|(index, _)| *index >= start)
        .cloned()
        .collect::<Vec<_>>();
    let mut page = Vec::new();
    for (_, item) in ready.iter().take(limit.get()) {
        page.push(item.clone());
        let complete = page.len() == ready.len();
        let response = json!({
            "valid": true,
            "batchId": manifest.batch_id,
            "manifestSha256": manifest_sha256,
            "stage": manifest.stage,
            "maxConcurrency": manifest.max_concurrency,
            "agentType": manifest.agent_type,
            "reasoningEffort": manifest.reasoning_effort,
            "contextTier": manifest.context_tier,
            "offset": start,
            "nextAfter": (!complete).then(|| format!(
                "{}:{}",
                manifest.batch_id,
                item["itemId"].as_str().unwrap_or_default()
            )),
            "complete": complete,
            "items": page
        });
        if serde_json::to_vec(&response)?.len().saturating_add(1) > max_bytes {
            page.pop();
            if page.is_empty() {
                return Err(invalid("A single leaf batch descriptor exceeds max-bytes"));
            }
            break;
        }
    }
    let complete = page.len() == ready.len();
    let next_after = page.last().map(|item| {
        format!(
            "{}:{}",
            manifest.batch_id,
            item["itemId"].as_str().unwrap_or_default()
        )
    });
    Ok(json!({
        "valid": true,
        "batchId": manifest.batch_id,
        "manifestSha256": manifest_sha256,
        "stage": manifest.stage,
        "maxConcurrency": manifest.max_concurrency,
        "agentType": manifest.agent_type,
        "reasoningEffort": manifest.reasoning_effort,
        "contextTier": manifest.context_tier,
        "offset": start,
        "nextAfter": (!complete).then_some(next_after).flatten(),
        "complete": complete,
        "items": page
    }))
}

/// Renders the constant-size leaf prompt bound to one exact assignment.
fn compact_leaf_dispatch_prompt(assignment_path: &str) -> String {
    format!(
        "Act as ss-review-prep. Read assignment {assignment_path} with view, not worker-document. Execute only its bound stage, paths, and validator; return no prose in place of durable output."
    )
}

/// Reconciles durable stage evidence and optionally hands a drained batch back.
pub fn reconcile_focus_area_leaf_batch(
    preparation_state: &Path,
    batch_manifest_path: &Path,
    skill_root: &Path,
    executable: &Path,
    continuation_output_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    reconcile_focus_area_leaf_batch_impl(
        preparation_state,
        batch_manifest_path,
        skill_root,
        executable,
        continuation_output_path,
        ReconciliationPersistence::Full,
        None,
        clock,
    )
}

/// Selects the durable state that one reconciliation pass may publish.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReconciliationPersistence {
    /// Publishes neither retry transitions nor a reconciliation receipt.
    ReadOnly,
    /// Publishes only a complete batch reconciliation receipt.
    ReceiptOnly,
    /// Publishes retry transitions and complete batch reconciliation receipts.
    Full,
}

/// Reconciles a batch under the selected durable publication boundary.
#[expect(
    clippy::too_many_arguments,
    reason = "Reconciliation retains independent authority, publication, retry, and lock inputs"
)]
fn reconcile_focus_area_leaf_batch_impl(
    preparation_state: &Path,
    batch_manifest_path: &Path,
    skill_root: &Path,
    executable: &Path,
    continuation_output_path: Option<&Path>,
    persistence: ReconciliationPersistence,
    retained_operation: Option<&OperationLock>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(preparation_state, "Preparation state")?;
    let owned_operation = if retained_operation.is_some() {
        None
    } else {
        validated_generation(&state, clock)?.1
    };
    let operation = retained_operation
        .or(owned_operation.as_ref())
        .ok_or_else(|| invalid("Batch reconciliation requires a generation lock"))?;
    _ = validate_focus_area_leaf_batch_impl(
        &state,
        batch_manifest_path,
        skill_root,
        executable,
        None,
        None,
        NonZeroUsize::new(1).expect("A page limit of one is nonzero"),
        MAX_OUTPUT_LIMIT,
        Some(operation),
        clock,
    )?;
    let (manifest_path, manifest) = read_batch_manifest(&state, batch_manifest_path, clock)?;
    let mut validated_output = continuation_output_path
        .map(|path| fresh_continuation_output_path(path, &manifest_path))
        .transpose()?;
    let dispatch_transaction = FileTransaction::open_existing_parent(
        &batch_dispatch_path_from_manifest(&manifest_path)?,
        clock,
    )?;
    let mut dispatch = read_batch_dispatch_from_transaction(&dispatch_transaction, &manifest)?;
    if live_dispatch_count(&dispatch.items) != 0 {
        return Ok(json!({
            "batchId": manifest.batch_id,
            "stage": manifest.stage,
            "batchComplete": false,
            "drainComplete": false,
            "incompleteItemIds": manifest.items.iter().zip(dispatch.items.iter())
                .filter(|(_, item)| matches!(item.state,
                    FocusAreaLeafDispatchState::Pending
                    | FocusAreaLeafDispatchState::Dispatching
                    | FocusAreaLeafDispatchState::Active
                    | FocusAreaLeafDispatchState::Uncertain
                    | FocusAreaLeafDispatchState::Failed))
                .map(|(item, _)| item.item_id.as_str()).collect::<Vec<_>>(),
            "needsRepairItemIds": Vec::<String>::new(),
            "dispatchTelemetry": dispatch_telemetry(&dispatch, clock)?
        }));
    }

    let mut incomplete = Vec::new();
    let mut needs_repair = Vec::new();
    let map = if matches!(
        manifest.stage,
        FocusAreaLeafBatchStage::ScopeVerificationShard
            | FocusAreaLeafBatchStage::ScopeVerificationFinalizer
    ) {
        let bytes = read_bytes(&state.join("focus-area-map.json"), clock)?
            .ok_or_else(|| invalid("Focus-area map is missing during reconciliation"))?;
        Some((
            serde_json::from_slice::<MapEnvelope>(&bytes).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid focus-area map during reconciliation",
                    error,
                )
            })?,
            bytes_hash(&bytes).to_ascii_lowercase(),
        ))
    } else {
        None
    };
    let verification_snapshot = (manifest.stage == FocusAreaLeafBatchStage::ScopeVerificationShard)
        .then(|| read_verification_snapshot(&state, &manifest, clock))
        .transpose()?;
    for (manifest_item, dispatch_item) in manifest.items.iter().zip(dispatch.items.iter()) {
        if dispatch_item.state != FocusAreaLeafDispatchState::Completed {
            incomplete.push(manifest_item.item_id.clone());
            continue;
        }
        let assignment_path = Path::new(&manifest_item.assignment_path);
        let assignment_bytes = read_bytes(assignment_path, clock)?
            .ok_or_else(|| invalid("Batch assignment is missing during reconciliation"))?;
        if bytes_hash(&assignment_bytes) != manifest_item.assignment_sha256 {
            return Err(invalid("Batch assignment changed during reconciliation"));
        }
        let output_path = Path::new(&manifest_item.expected_output_path);
        let durable = match manifest.stage {
            FocusAreaLeafBatchStage::ReferenceExpansion => {
                validate_reference_result(&state, assignment_bytes.as_slice(), output_path, clock)?
            }
            FocusAreaLeafBatchStage::ChapterCategorization => validate_categorization_result(
                &state,
                assignment_bytes.as_slice(),
                output_path,
                Some(operation),
                clock,
            )?,
            FocusAreaLeafBatchStage::ScopeVerificationShard => {
                let assignment: ScopeVerificationShardAssignment =
                    serde_json::from_slice(&assignment_bytes)?;
                let (map, map_sha256) = map
                    .as_ref()
                    .ok_or_else(|| invalid("Verification map is unavailable"))?;
                if map_sha256 != &assignment.map_sha256 {
                    return Err(invalid(
                        "Verification map digest changed during reconciliation",
                    ));
                }
                let relevant_chapters = assignment
                    .target_chapters
                    .iter()
                    .map(|chapter| chapter.chapter_id.as_str())
                    .collect::<HashSet<_>>();
                let category_ids = assignment
                    .category_ids
                    .iter()
                    .cloned()
                    .collect::<BTreeSet<_>>();
                let expected_targets = focus_area_verify::chapter_digest_targets(
                    &state,
                    Path::new(&assignment.map_path),
                    &assignment.generation_id,
                    &category_ids,
                    clock,
                )?;
                if assignment.target_chapters.iter().any(|target| {
                    !expected_targets.iter().any(|expected| {
                        target.chapter_id == expected.chapter_id
                            && target.category_id == expected.category_id
                            && target
                                .expected_digest
                                .eq_ignore_ascii_case(&expected.expected_digest)
                    })
                }) {
                    return Err(invalid(
                        "Verification target expectedDigest is stale for the reconciled map",
                    ));
                }
                if assignment.target_chapters.iter().any(|target| {
                    !assignment.category_ids.contains(&target.category_id)
                        || !map.chapters.iter().any(|chapter| {
                            let id_matches = chapter.id == target.chapter_id;
                            let category_matches = chapter.category_id == target.category_id;
                            id_matches && category_matches
                        })
                }) {
                    return Err(invalid(
                        "Verification target chapters do not match the assigned categories",
                    ));
                }
                let snapshot = verification_snapshot
                    .as_ref()
                    .ok_or_else(|| invalid("Verification snapshot is unavailable"))?;
                if !snapshot
                    .map_sha256
                    .eq_ignore_ascii_case(&assignment.map_sha256)
                {
                    return Err(invalid(
                        "Scope verification observations bind a different map digest",
                    ));
                }
                let missing_observation = relevant_chapters
                    .iter()
                    .any(|id| snapshot.remaining.contains(*id) && !snapshot.defects.contains(*id));
                if map.chapters.is_empty() && !snapshot.empty_map_confirmed {
                    ReconciliationState::Incomplete
                } else if missing_observation {
                    // Missing chapter evidence must be retried before a
                    // map-wide omission can turn the shard into an
                    // owner-repair result.
                    ReconciliationState::Incomplete
                } else if relevant_chapters
                    .iter()
                    .any(|id| snapshot.defects.contains(*id))
                    || snapshot.has_omissions
                {
                    ReconciliationState::NeedsRepair
                } else {
                    ReconciliationState::Completed
                }
            }
            FocusAreaLeafBatchStage::ScopeVerificationFinalizer => {
                let assignment: ScopeVerificationFinalizerAssignment =
                    serde_json::from_slice(&assignment_bytes)?;
                let status = focus_area_verify::update_verification(
                    &state,
                    focus_area_verify::VerificationOperation::Status,
                    focus_area_verify::VerificationOptions {
                        map_path: Path::new(&assignment.map_path),
                        generation_id: Some(&assignment.generation_id),
                        after: None,
                        limit: NonZeroUsize::new(VERIFICATION_STATUS_PAGE_LIMIT)
                            .expect("The verification status page bound is nonzero"),
                    },
                    clock,
                )?;
                if !status
                    .get("mapSha256")
                    .and_then(Value::as_str)
                    .is_some_and(|digest| digest.eq_ignore_ascii_case(&assignment.map_sha256))
                {
                    return Err(invalid("Finalizer status binds a different map digest"));
                }
                let complete = status.get("complete").and_then(Value::as_bool) == Some(true);
                let verdict = status.get("verdict").and_then(Value::as_str);
                let has_current_defect = status
                    .get("defectCount")
                    .and_then(Value::as_u64)
                    .is_some_and(|count| count > 0)
                    || status
                        .get("omissions")
                        .and_then(Value::as_array)
                        .is_some_and(|items| !items.is_empty());
                if complete
                    && status.get("outputsMatch").and_then(Value::as_bool) == Some(true)
                    && verdict == Some("clean")
                {
                    ReconciliationState::Completed
                } else if verdict == Some("needsRepair") && has_current_defect {
                    ReconciliationState::NeedsRepair
                } else {
                    ReconciliationState::Incomplete
                }
            }
        };
        match durable {
            ReconciliationState::Completed => {}
            ReconciliationState::Incomplete => incomplete.push(manifest_item.item_id.clone()),
            ReconciliationState::NeedsRepair => needs_repair.push(manifest_item.item_id.clone()),
        }
    }
    if !incomplete.is_empty() {
        for item in &mut dispatch.items {
            if incomplete.contains(&item.item_id)
                && item.state == FocusAreaLeafDispatchState::Completed
            {
                item.state = FocusAreaLeafDispatchState::Failed;
            }
        }
        if persistence == ReconciliationPersistence::Full {
            dispatch.reconciled = None;
            dispatch_transaction.write_bytes(&serde_json::to_vec(&dispatch)?)?;
        }
    }
    let completed_count = u32::try_from(
        manifest
            .items
            .len()
            .saturating_sub(incomplete.len())
            .saturating_sub(needs_repair.len()),
    )
    .map_err(|_conversion| invalid("Completed batch item count is too large"))?;
    let needs_repair_count = u32::try_from(needs_repair.len())
        .map_err(|_conversion| invalid("Repair batch item count is too large"))?;
    let batch_complete = incomplete.is_empty()
        && dispatch
            .items
            .iter()
            .all(|item| item.state == FocusAreaLeafDispatchState::Completed);
    let drain_complete = live_dispatch_count(&dispatch.items) == 0;
    if batch_complete
        && drain_complete
        && matches!(
            persistence,
            ReconciliationPersistence::ReceiptOnly | ReconciliationPersistence::Full
        )
    {
        let outcome = if needs_repair.is_empty() {
            leaf_batch_outcome(manifest.stage)
        } else {
            LeafOutcomeKind::NeedsRepair
        };
        let reconciled = FocusAreaLeafBatchReconciliation {
            map_sha256: manifest.map_sha256.clone(),
            reconciled_at_utc: clock.now().to_string(),
            outcome,
            completed_count,
            needs_repair_count,
        };
        if let Some(existing) = &dispatch.reconciled {
            if existing.map_sha256 != reconciled.map_sha256
                || existing.outcome != reconciled.outcome
                || existing.completed_count != reconciled.completed_count
                || existing.needs_repair_count != reconciled.needs_repair_count
            {
                return Err(invalid(
                    "Batch dispatch was reconciled with different outcome evidence",
                ));
            }
        } else {
            dispatch.reconciled = Some(reconciled);
            dispatch_transaction.write_bytes(&serde_json::to_vec(&dispatch)?)?;
        }
    }
    let result = json!({
        "batchId": manifest.batch_id,
        "stage": manifest.stage,
        "batchComplete": batch_complete,
        "drainComplete": drain_complete,
        "incompleteItemIds": incomplete,
        "needsRepairItemIds": needs_repair,
        "dispatchTelemetry": dispatch_telemetry(&dispatch, clock)?
    });
    if let Some(output_path) = validated_output.as_mut()
        && batch_complete
    {
        let manifest_bytes = fs::read(&manifest_path)
            .map_err(|error| io_error("Cannot read batch manifest for continuation", error))?;
        let continuation = FocusAreasContinuation {
            schema_version: 2,
            preparation_identity: manifest.preparation_identity,
            generation_id: manifest.generation_id.clone(),
            preparation_state: path_text(&state)?,
            source_snapshot_path: path_text(&canonical_file(
                &state.join(instruction_sources::SNAPSHOT_RECORD_FILE),
            )?)?,
            continuation_stage: continuation_stage(manifest.stage),
            validated_outcome: ValidatedOutcome::LeafBatch {
                batch_manifest_path: path_text(&manifest_path)?,
                batch_manifest_sha256: bytes_hash(&manifest_bytes),
                generation_id: manifest.generation_id,
                stage: manifest.stage,
                outcome: if needs_repair.is_empty() {
                    leaf_batch_outcome(manifest.stage)
                } else {
                    LeafOutcomeKind::NeedsRepair
                },
                completed_count,
                needs_repair_count,
            },
        };
        let output_transaction = FileTransaction::open_existing_parent(output_path, clock)?;
        if output_transaction.read_bytes()?.is_some() {
            return Err(invalid("Continuation output path must be fresh"));
        }
        output_transaction.write_bytes(&serde_json::to_vec(&continuation)?)?;
    }
    Ok(result)
}

/// Reconciles a continuation batch using its immutable assignment bootstrap.
pub(crate) fn reconcile_batch_continuation(
    preparation_state: &Path,
    batch_manifest_path: &Path,
    operation: &OperationLock,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let state = canonical_directory(preparation_state, "Preparation state")?;
    let (_manifest_path, manifest) = read_batch_manifest(&state, batch_manifest_path, clock)?;
    let item = manifest
        .items
        .first()
        .ok_or_else(|| invalid("Worker continuation batch is empty"))?;
    let assignment_bytes = read_bytes(Path::new(&item.assignment_path), clock)?
        .ok_or_else(|| invalid("Worker continuation batch assignment is missing"))?;
    let assignment: Value = serde_json::from_slice(&assignment_bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid worker continuation batch assignment",
            error,
        )
    })?;
    let skill_root = assignment
        .get("skillRoot")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Worker continuation batch assignment lacks skillRoot"))?;
    let executable = assignment
        .get("executable")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Worker continuation batch assignment lacks executable"))?;
    reconcile_focus_area_leaf_batch_impl(
        &state,
        batch_manifest_path,
        Path::new(skill_root),
        Path::new(executable),
        None,
        ReconciliationPersistence::ReadOnly,
        Some(operation),
        clock,
    )
}

/// Classifies durable evidence after dispatch ownership has drained.
#[derive(Clone, Copy, Debug)]
enum ReconciliationState {
    /// Durable stage evidence satisfies the assignment.
    Completed,
    /// Durable evidence is absent or stale and permits a bounded retry.
    Incomplete,
    /// Current-digest evidence requires owner-side repair.
    NeedsRepair,
}

/// Digest-checked verification evidence reused by every shard in one batch.
struct VerificationReconciliationSnapshot {
    map_sha256: String,
    remaining: HashSet<String>,
    defects: HashSet<String>,
    has_omissions: bool,
    empty_map_confirmed: bool,
}

/// Reads every supported-size status page once for a shard batch.
fn read_verification_snapshot(
    state: &Path,
    manifest: &FocusAreaLeafBatchManifest,
    clock: &dyn Clock,
) -> Result<VerificationReconciliationSnapshot, AppError> {
    let expected_digest = manifest
        .map_sha256
        .as_deref()
        .ok_or_else(|| invalid("Shard batch is missing mapSha256"))?;
    let map_path = state.join("focus-area-map.json");
    let mut after = None::<String>;
    let mut previous_cursor = None::<String>;
    let mut remaining = HashSet::new();
    let mut defects = HashSet::new();
    let mut has_omissions = false;
    let mut empty_map_confirmed = false;
    loop {
        let status = focus_area_verify::update_verification(
            state,
            focus_area_verify::VerificationOperation::Status,
            focus_area_verify::VerificationOptions {
                map_path: &map_path,
                generation_id: Some(&manifest.generation_id),
                after: after.as_deref(),
                limit: NonZeroUsize::new(VERIFICATION_STATUS_PAGE_LIMIT)
                    .expect("The verification status page bound is nonzero"),
            },
            clock,
        )?;
        if !status
            .get("mapSha256")
            .and_then(Value::as_str)
            .is_some_and(|digest| digest.eq_ignore_ascii_case(expected_digest))
        {
            return Err(invalid(
                "Scope verification observations bind a different map digest",
            ));
        }
        remaining.extend(
            status
                .get("remainingChapterIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        defects.extend(
            status
                .get("defectChapterIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        has_omissions |= status
            .get("omissions")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty());
        empty_map_confirmed |=
            status.get("emptyMapConfirmed").and_then(Value::as_bool) == Some(true);
        let next = status
            .get("nextAfter")
            .and_then(Value::as_str)
            .map(str::to_owned);
        match next {
            None => break,
            Some(next) if previous_cursor.as_ref() == Some(&next) => {
                return Err(invalid("Scope verification pagination did not advance"));
            }
            Some(next) => {
                previous_cursor = Some(next.clone());
                after = Some(next);
            }
        }
    }
    Ok(VerificationReconciliationSnapshot {
        map_sha256: expected_digest.to_owned(),
        remaining,
        defects,
        has_omissions,
        empty_map_confirmed,
    })
}

/// Validates a leaf's durable typed reference result.
fn validate_reference_result(
    state: &Path,
    assignment_bytes: &[u8],
    output_path: &Path,
    clock: &dyn Clock,
) -> Result<ReconciliationState, AppError> {
    let Some(bytes) = read_bytes(output_path, clock)? else {
        return Ok(ReconciliationState::Incomplete);
    };
    let result: focus_area_expansion::ReferenceResult =
        serde_json::from_slice(&bytes).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Invalid referenceResult output",
                error,
            )
        })?;
    let assignment: ReferenceExpansionAssignment = serde_json::from_slice(assignment_bytes)?;
    if result.reference_id != assignment.reference_id {
        return Err(invalid(
            "referenceResult referenceId does not match its assignment",
        ));
    }
    if let Err(error) = focus_area_expansion::validate_result(state, &result, clock) {
        if ss_ai_runtime::classification(&error) != ss_ai_runtime::ErrorKind::InvalidInput {
            return Err(error);
        }
        return Ok(ReconciliationState::NeedsRepair);
    }
    Ok(ReconciliationState::Completed)
}

/// Validates one durable categorization part and its exact chapter ownership.
fn validate_categorization_result(
    state: &Path,
    assignment_bytes: &[u8],
    output_path: &Path,
    operation: Option<&OperationLock>,
    clock: &dyn Clock,
) -> Result<ReconciliationState, AppError> {
    let Some(bytes) = read_bytes(output_path, clock)? else {
        return Ok(ReconciliationState::Incomplete);
    };
    _ = if let Some(operation) = operation {
        focus_area_map::validate_locked(operation, state, output_path, clock, false)?
    } else {
        focus_area_map::validate(state, output_path, clock, false)?
    };
    let map: MapEnvelope = serde_json::from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid categorization output",
            error,
        )
    })?;
    let assignment: ChapterCategorizationAssignment = serde_json::from_slice(assignment_bytes)?;
    let expected: HashSet<_> = assignment
        .chapters
        .iter()
        .map(|chapter| chapter.chapter_id.as_str())
        .collect();
    let mut adjusted = HashSet::new();
    let mut adjusted_ranges: BTreeMap<Vec<String>, Vec<(u64, u64)>> = BTreeMap::new();
    for chapter in &map.chapters {
        let content = &chapter.content;
        if let Some(adjustment) = &chapter.boundary_adjustment {
            if adjustment.reason.trim().is_empty() || adjustment.content_span != *content {
                return Err(invalid("Invalid categorization boundary adjustment"));
            }
            let assigned: Vec<_> = adjustment
                .assigned_chapter_ids
                .iter()
                .map(|id| {
                    assignment
                        .chapters
                        .iter()
                        .find(|chapter| chapter.chapter_id == *id)
                        .ok_or_else(|| {
                            invalid("Boundary adjustment includes an unassigned chapter")
                        })
                })
                .collect::<Result<_, _>>()?;
            let mut assigned_ids = adjustment.assigned_chapter_ids.clone();
            assigned_ids.sort();
            assigned_ids.dedup();
            if assigned.is_empty()
                || assigned_ids.len() != adjustment.assigned_chapter_ids.len()
                || assigned
                    .iter()
                    .any(|chapter| chapter.content_span.path != content.path)
            {
                return Err(invalid(
                    "Boundary adjustment references incompatible assigned chapters",
                ));
            }
            adjusted_ranges
                .entry(assigned_ids.clone())
                .or_default()
                .push((content.start_line, content.end_line));
            for id in assigned_ids {
                adjusted.insert(id);
            }
        } else {
            let assigned = assignment
                .chapters
                .iter()
                .find(|assigned| assigned.chapter_id == chapter.id)
                .ok_or_else(|| invalid("Categorization output chapter is not assigned"))?;
            if *content != assigned.content_span {
                return Err(invalid(
                    "Categorization output chapter content range does not match its skeleton assignment",
                ));
            }
            adjusted.insert(chapter.id.clone());
        }
    }
    for (assigned_ids, output_ranges) in adjusted_ranges {
        let assigned = assigned_ids
            .iter()
            .map(|id| {
                assignment
                    .chapters
                    .iter()
                    .find(|chapter| chapter.chapter_id == *id)
                    .ok_or_else(|| invalid("Boundary adjustment includes an unassigned chapter"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut expected = assigned
            .iter()
            .map(|chapter| {
                (
                    chapter.content_span.start_line,
                    chapter.content_span.end_line,
                )
            })
            .collect::<Vec<_>>();
        let mut actual = output_ranges;
        if normalize_chapter_ranges(&mut expected, false)?
            != normalize_chapter_ranges(&mut actual, true)?
        {
            return Err(invalid(
                "Boundary-adjusted output chapters do not partition their assigned range",
            ));
        }
    }
    if adjusted.iter().map(String::as_str).collect::<HashSet<_>>() != expected {
        return Err(invalid(
            "Categorization output does not cover every assigned chapter",
        ));
    }
    Ok(ReconciliationState::Completed)
}

/// Normalizes sorted line ranges and optionally rejects overlapping outputs.
fn normalize_chapter_ranges(
    ranges: &mut [(u64, u64)],
    reject_overlap: bool,
) -> Result<Vec<(u64, u64)>, AppError> {
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for &(start, end) in ranges.iter() {
        if let Some((_, previous_end)) = merged.last_mut() {
            if start <= *previous_end {
                if reject_overlap {
                    return Err(invalid("Boundary-adjusted output chapter ranges overlap"));
                }
                *previous_end = (*previous_end).max(end);
            } else if start == previous_end.saturating_add(1) {
                *previous_end = end;
            } else {
                merged.push((start, end));
            }
        } else {
            merged.push((start, end));
        }
    }
    Ok(merged)
}

/// Computes bounded rolling-pool, latency, and vacancy telemetry.
fn dispatch_telemetry(
    dispatch: &FocusAreaLeafBatchDispatch,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let now = i128::from(clock.now().as_millisecond());
    let mut claim_to_start = Vec::new();
    let mut intervals = Vec::new();
    for item in &dispatch.items {
        for (index, attempt) in item.attempts.iter().enumerate() {
            let claimed = Timestamp::from_str(&attempt.claimed_at_utc)
                .map_err(|error| invalid(format!("Invalid claimedAtUtc: {error}")))?
                .as_millisecond();
            if let Some(dispatched) = &attempt.dispatched_at_utc {
                let dispatched = Timestamp::from_str(dispatched)
                    .map_err(|error| invalid(format!("Invalid dispatchedAtUtc: {error}")))?
                    .as_millisecond();
                claim_to_start.push(
                    i128::from(dispatched)
                        .saturating_sub(i128::from(claimed))
                        .max(0),
                );
            }
            let completed = attempt
                .completed_at_utc
                .as_deref()
                .map(Timestamp::from_str)
                .transpose()
                .map_err(|error| invalid(format!("Invalid completedAtUtc: {error}")))?
                .map(Timestamp::as_millisecond);
            let ended = completed
                .map_or_else(
                    || {
                        if index.saturating_add(1) == item.attempts.len() {
                            now
                        } else {
                            i128::from(claimed)
                        }
                    },
                    i128::from,
                )
                .max(i128::from(claimed));
            intervals.push((i128::from(claimed), ended, completed.is_some()));
        }
    }
    claim_to_start.sort_unstable();
    let mut events = Vec::with_capacity(intervals.len().saturating_mul(2));
    for (claimed, ended, _) in &intervals {
        if claimed >= ended {
            continue;
        }
        events.push((*claimed, 1_i32));
        events.push((*ended, -1_i32));
    }
    events.sort_unstable_by_key(|(time, delta)| (*time, *delta));
    let mut active = 0_i32;
    let mut vacant_since = Vec::new();
    let mut vacancy_gaps = Vec::new();
    let mut empty_pool_since = None;
    let mut empty_pool_gaps = Vec::new();
    for (time, delta) in events {
        active = active.saturating_add(delta);
        if delta > 0 {
            if !vacant_since.is_empty() {
                vacancy_gaps.push(time.saturating_sub(vacant_since.remove(0)).max(0));
            }
            if let Some(start) = empty_pool_since.take() {
                let gap = time.saturating_sub(start).max(0);
                if gap > 0 {
                    empty_pool_gaps.push(gap);
                }
            }
        } else {
            vacant_since.push(time);
            vacant_since.sort_unstable();
            if active == 0 && empty_pool_since.is_none() {
                empty_pool_since = Some(time);
            }
        }
    }
    vacancy_gaps.sort_unstable();
    empty_pool_gaps.sort_unstable();
    let median = match claim_to_start.len() {
        0 => None,
        odd if odd.rem_euclid(2) == 1 => claim_to_start.get(odd.div_euclid(2)).copied(),
        even => {
            let upper = even.div_euclid(2);
            claim_to_start
                .get(upper.saturating_sub(1))
                .zip(claim_to_start.get(upper))
                .map(|(left, right)| left.saturating_add(*right).div_euclid(2))
        }
    };
    let total_attempts = dispatch
        .items
        .iter()
        .map(|item| item.attempt_count)
        .sum::<u32>();
    let total_completed = intervals
        .iter()
        .filter(|(_, _, completed)| *completed)
        .count();
    Ok(json!({
        "totalItems": dispatch.items.len(),
        "totalAttempts": total_attempts,
        "totalClaimed": intervals.len(),
        "totalCompleted": total_completed,
        "completedCount": dispatch.items.iter().filter(|item| {
            item.state == FocusAreaLeafDispatchState::Completed
        }).count(),
        "medianClaimToDispatchMs": median,
        "maxClaimToDispatchMs": claim_to_start.last().copied(),
        "medianClaimToStartMs": median,
        "maxClaimToStartMs": claim_to_start.last().copied(),
        "medianVacancyToNextClaimMs": vacancy_telemetry(intervals.len(), &vacancy_gaps),
        "maxVacancyToNextClaimMs": if intervals.len() < 2 {
            None
        } else {
            Some(vacancy_gaps.last().copied().unwrap_or(0))
        },
        "emptyPoolGapCount": empty_pool_gaps.len(),
        "maxEmptyPoolGapMs": empty_pool_gaps.last().copied().unwrap_or(0),
        "maxObservedConcurrency": dispatch.max_observed_concurrency
    }))
}

/// Projects vacancy latency with the existing empty-history contract.
fn vacancy_telemetry(attempt_count: usize, gaps: &[i128]) -> Option<i128> {
    if attempt_count < 2 {
        return None;
    }
    if gaps.is_empty() {
        return Some(0);
    }
    median_duration(gaps)
}

/// Selects the median from a sorted duration sample.
fn median_duration(values: &[i128]) -> Option<i128> {
    let upper = values.len().div_euclid(2);
    if values.len().rem_euclid(2) == 1 {
        return values.get(upper).copied();
    }
    values
        .get(upper.saturating_sub(1))
        .zip(values.get(upper))
        .map(|(left, right)| left.saturating_add(*right).div_euclid(2))
}

/// Maps a batch stage to the owner's retained continuation stage.
fn continuation_stage(stage: FocusAreaLeafBatchStage) -> ContinuationStage {
    match stage {
        FocusAreaLeafBatchStage::ReferenceExpansion => ContinuationStage::ReferenceExpansion,
        FocusAreaLeafBatchStage::ChapterCategorization => ContinuationStage::ChapterCategorization,
        FocusAreaLeafBatchStage::ScopeVerificationShard => {
            ContinuationStage::ScopeVerificationShard
        }
        FocusAreaLeafBatchStage::ScopeVerificationFinalizer => {
            ContinuationStage::ScopeVerificationFinalizer
        }
    }
}

/// Selects the successful hand-back outcome for a completed batch stage.
fn leaf_batch_outcome(stage: FocusAreaLeafBatchStage) -> LeafOutcomeKind {
    match stage {
        FocusAreaLeafBatchStage::ScopeVerificationFinalizer => LeafOutcomeKind::VerifiedClean,
        FocusAreaLeafBatchStage::ReferenceExpansion
        | FocusAreaLeafBatchStage::ChapterCategorization
        | FocusAreaLeafBatchStage::ScopeVerificationShard => LeafOutcomeKind::Completed,
    }
}

/// Resolves one fresh continuation path without following an existing file.
fn fresh_continuation_output_path(path: &Path, manifest_path: &Path) -> Result<PathBuf, AppError> {
    let path = canonical_existing_or_error(
        path.parent()
            .ok_or_else(|| invalid("Continuation output path requires a parent"))?,
    )?
    .join(
        path.file_name()
            .ok_or_else(|| invalid("Continuation output path requires a filename"))?,
    );
    if path == manifest_path {
        return Err(invalid(
            "Continuation output path must not replace the batch manifest",
        ));
    }
    if path
        .try_exists()
        .map_err(|error| io_error("Cannot inspect continuation output", error))?
    {
        return Err(invalid("Continuation output path must be fresh"));
    }
    Ok(path)
}

fn page_existing_shards(
    attempts_path: &Path,
    after: Option<&str>,
    limit: NonZeroUsize,
    max_bytes: usize,
    binding: &VerificationDispatchBinding<'_>,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let log = read_verification_attempts(attempts_path, binding, clock)?;
    let offset = parse_verification_after(
        after,
        binding.generation_id,
        binding.map_sha256,
        binding.selection_sha256,
        &log.active_round_id,
    )?;
    let active_attempts: Vec<_> = log
        .attempts
        .iter()
        .filter(|attempt| attempt.round_id == log.active_round_id)
        .collect();
    if active_attempts.is_empty() {
        return Err(invalid(
            "Verification attempts active round has no assignments",
        ));
    }
    let descriptors: Vec<_> = active_attempts
        .into_iter()
        .map(|attempt| {
            let assignment: ScopeVerificationShardAssignment =
                serde_json::from_slice(&fs::read(&attempt.assignment_path).map_err(|error| {
                    io_error("Cannot read verification shard assignment", error)
                })?)
                .map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid verification shard assignment",
                        error,
                    )
                })?;
            if assignment.schema_version != SCHEMA_VERSION
                || assignment.generation_id != binding.generation_id
                || assignment.map_sha256 != log.map_sha256
                || assignment.shard_id != attempt.shard_id
                || assignment.attempt_name != attempt.attempt_name
            {
                return Err(invalid(
                    "Verification shard assignment does not match attempts",
                ));
            }
            validate_common_bootstrap(
                &assignment.skill_root,
                &assignment.executable,
                &assignment.error_recovery_path,
                &binding.bootstrap.common,
            )?;
            validate_verification_bootstrap(
                &assignment.format_guide_path,
                &assignment.focus_areas_guide_path,
                &assignment.inspect_map_recipe_path,
                &assignment.update_verification_recipe_path,
                binding.bootstrap,
            )?;
            let assignment_path = canonical_text(Path::new(&attempt.assignment_path))?;
            Ok(json!({
                "shardId": attempt.shard_id,
                "mode": assignment.mode,
                "attemptName": attempt.attempt_name,
                "categoryCount": assignment.category_ids.len(),
                "assignmentPath": assignment_path,
                "draftInputPath": attempt.draft_input_path,
                "dispatchPrompt": shard_dispatch_prompt(&assignment_path)
            }))
        })
        .collect::<Result<_, AppError>>()?;
    pack_page(
        &descriptors,
        offset,
        limit,
        max_bytes,
        &log.active_round_id,
        binding,
    )
}

fn read_verification_attempts(
    attempts_path: &Path,
    binding: &VerificationDispatchBinding<'_>,
    clock: &dyn Clock,
) -> Result<VerificationAttempts, AppError> {
    let log = read_verification_attempt_log(attempts_path, binding.generation_id, clock)?;
    if canonical_existing_or_error(&log.map_path)? != canonical_existing_or_error(binding.map_path)?
        || !log.map_sha256.eq_ignore_ascii_case(binding.map_sha256)
        || log.selection_mode != binding.selection_mode
        || log.selection_sha256 != binding.selection_sha256
    {
        return Err(invalid("Invalid verification attempts cursor"));
    }
    Ok(log)
}

fn read_verification_attempt_log(
    attempts_path: &Path,
    generation_id: &str,
    clock: &dyn Clock,
) -> Result<VerificationAttempts, AppError> {
    let bytes = read_bytes(attempts_path, clock)?
        .ok_or_else(|| invalid("Verification dispatch attempts are missing"))?;
    let log: VerificationAttempts = serde_json::from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid verification attempts record",
            error,
        )
    })?;
    let round_ids: HashSet<_> = log
        .rounds
        .iter()
        .map(|round| round.round_id.as_str())
        .collect();
    let active_round = log
        .rounds
        .iter()
        .find(|round| round.round_id == log.active_round_id);
    let mut previous_round = 0;
    for round in &log.rounds {
        let round_number = parse_verification_round_number(&round.round_id)?;
        if round_number <= previous_round
            || !valid_sha256_hex(&round.map_sha256)
            || !matches!(round.selection_mode.as_str(), "fullMap" | "targeted")
            || !valid_sha256_hex(&round.selection_sha256)
        {
            return Err(invalid("Invalid verification attempts record"));
        }
        previous_round = round_number;
    }
    if log.schema_version != VERIFICATION_ATTEMPTS_SCHEMA_VERSION
        || log.generation_id != generation_id
        || !valid_sha256_hex(&log.map_sha256)
        || !matches!(log.selection_mode.as_str(), "fullMap" | "targeted")
        || !valid_sha256_hex(&log.selection_sha256)
        || log.rounds.is_empty()
        || round_ids.len() != log.rounds.len()
        || log
            .rounds
            .last()
            .is_none_or(|round| round.round_id != log.active_round_id)
        || active_round.is_none_or(|round| {
            round.map_sha256 != log.map_sha256
                || round.selection_mode != log.selection_mode
                || round.selection_sha256 != log.selection_sha256
        })
        || log.attempts.iter().any(|attempt| {
            attempt.round_id.is_empty() || !round_ids.contains(attempt.round_id.as_str())
        })
    {
        return Err(invalid("Invalid verification attempts record"));
    }
    Ok(log)
}

fn next_round_number(log: Option<&VerificationAttempts>) -> Result<usize, AppError> {
    let Some(log) = log else {
        return Ok(1);
    };
    let current = parse_verification_round_number(&log.active_round_id)?;
    let next = current
        .checked_add(1)
        .ok_or_else(|| invalid("Verification round identity space is exhausted"))?;
    Ok(next)
}

/// Parses the canonical identity used to order retained verification rounds.
fn parse_verification_round_number(round_id: &str) -> Result<usize, AppError> {
    let round_number = round_id
        .strip_prefix("scope-verification-round-")
        .filter(|number| !number.is_empty())
        .and_then(|number| number.parse::<usize>().ok())
        .ok_or_else(|| invalid("Invalid verification round identity"))?;
    if round_number == 0 || format!("scope-verification-round-{round_number:03}") != round_id {
        return Err(invalid("Invalid verification round identity"));
    }
    Ok(round_number)
}

/// Recognizes hexadecimal SHA-256 strings retained in verification records.
fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn parse_verification_after(
    after: Option<&str>,
    generation_id: &str,
    map_sha256: &str,
    selection_sha256: &str,
    active_round_id: &str,
) -> Result<usize, AppError> {
    let Some(after) = after else {
        return Ok(0);
    };
    let mut fields = after.split(':');
    let (
        Some(cursor_generation),
        Some(cursor_map),
        Some(cursor_selection),
        Some(round_id),
        Some(index_text),
        None,
    ) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    )
    else {
        return Err(invalid("Invalid verification shard cursor"));
    };
    if cursor_generation != generation_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Verification shard cursor belongs to a different generation",
        ));
    }
    _ = parse_verification_round_number(round_id)?;
    if round_id != active_round_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Verification shard cursor belongs to a different round",
        ));
    }

    if cursor_map != map_sha256 || cursor_selection != selection_sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Verification shard cursor belongs to a different map or selection",
        ));
    }
    let index = index_text
        .parse::<usize>()
        .map_err(|_error| invalid("Invalid verification shard cursor"))?;
    if index == 0 || index.to_string() != index_text {
        return Err(invalid("Invalid verification shard cursor"));
    }
    Ok(index)
}

/// Reads the authoritative map digest while its sibling lock is retained.
fn current_map_sha256(state: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let bytes = read_bytes(&state.join("focus-area-map.json"), clock)?
        .ok_or_else(|| invalid("Focus-area map is missing"))?;
    Ok(bytes_hash(&bytes).to_ascii_lowercase())
}

fn next_shard_number(log: &VerificationAttempts) -> Result<usize, AppError> {
    log.attempts
        .iter()
        .try_fold(0_usize, |maximum, attempt| {
            let number = attempt
                .shard_id
                .strip_prefix("scope-verification-shard-")
                .and_then(|value| value.parse::<usize>().ok())
                .ok_or_else(|| invalid("Verification shard identity is invalid"))?;
            Ok::<usize, AppError>(maximum.max(number))
        })?
        .checked_add(1)
        .ok_or_else(|| invalid("Verification shard identity space is exhausted"))
}

/// Allocates immutable finalizer paths while generation validation holds its lock.
fn allocate_verification_finalizer_paths(
    state: &Path,
) -> Result<(String, PathBuf, PathBuf), AppError> {
    let mut number = 1_usize;
    loop {
        let attempt_name = format!("scope-verification-finalizer-attempt-{number:03}");
        let assignment_path = state
            .join("leaf-assignments")
            .join(format!("{attempt_name}.assignment.json"));
        let draft_input_path = state.join(format!("{attempt_name}.json"));
        if !assignment_path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect verification finalizer assignment", error))?
            && !draft_input_path.try_exists().map_err(|error| {
                io_error("Cannot inspect verification finalizer draft path", error)
            })?
        {
            return Ok((attempt_name, assignment_path, draft_input_path));
        }
        number = number
            .checked_add(1)
            .ok_or_else(|| invalid("Verification finalizer identity space is exhausted"))?;
    }
}

/// Allocates an immutable attempt path for one registered reference expansion.
fn allocate_reference_expansion_assignment_path(
    state: &Path,
    reference_id: &str,
) -> Result<PathBuf, AppError> {
    let digest = bytes_hash(reference_id.as_bytes());
    let mut number = 1_usize;
    loop {
        let assignment_path = state.join("leaf-assignments").join(format!(
            "reference-expansion-{digest}-attempt-{number:03}.assignment.json"
        ));
        if !assignment_path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect reference expansion assignment", error))?
        {
            return Ok(assignment_path);
        }
        number = number
            .checked_add(1)
            .ok_or_else(|| invalid("Reference expansion identity space is exhausted"))?;
    }
}

/// Allocates write-once paths for one categorization attempt.
fn allocate_categorization_assignment_path(
    state: &Path,
    shard_number: usize,
) -> Result<PathBuf, AppError> {
    let mut attempt = 1_usize;
    loop {
        let path = state.join("leaf-assignments").join(format!(
            "chapter-categorization-shard-{shard_number:03}-attempt-{attempt:03}.assignment.json"
        ));
        if !path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect categorization assignment path", error))?
        {
            return Ok(path);
        }
        attempt = attempt
            .checked_add(1)
            .ok_or_else(|| invalid("Categorization assignment identity space is exhausted"))?;
    }
}

/// Allocates a worker-owned write-once categorization result path.
fn allocate_categorization_output_path(
    state: &Path,
    shard_number: usize,
) -> Result<PathBuf, AppError> {
    let mut attempt = 1_usize;
    loop {
        let path = state.join("focus-area-parts").join(format!(
            "chapter-categorization-shard-{shard_number:03}-attempt-{attempt:03}.json"
        ));
        if !path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect categorization output path", error))?
        {
            return Ok(path);
        }
        attempt = attempt
            .checked_add(1)
            .ok_or_else(|| invalid("Categorization output identity space is exhausted"))?;
    }
}

/// Allocates shard paths that cannot replace committed or partially published files.
fn allocate_verification_shard_paths(
    state: &Path,
    mut number: usize,
) -> Result<(usize, String, PathBuf, PathBuf), AppError> {
    loop {
        let shard_id = format!("scope-verification-shard-{number}");
        let assignment_path = state
            .join("leaf-assignments")
            .join(format!("{shard_id}.assignment.json"));
        let draft_input_path = state.join(format!("{shard_id}.json"));
        let assignment_exists = assignment_path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect verification shard assignment", error))?;
        let draft_exists = draft_input_path
            .try_exists()
            .map_err(|error| io_error("Cannot inspect verification shard draft path", error))?;
        if !assignment_exists && !draft_exists {
            return Ok((number, shard_id, assignment_path, draft_input_path));
        }
        number = number
            .checked_add(1)
            .ok_or_else(|| invalid("Verification shard identity space is exhausted"))?;
    }
}

fn shard_dispatch_prompt(assignment_path: &str) -> String {
    compact_leaf_dispatch_prompt(assignment_path)
}

fn pack_page(
    descriptors: &[Value],
    offset: usize,
    limit: NonZeroUsize,
    max_bytes: usize,
    round_id: &str,
    binding: &VerificationDispatchBinding<'_>,
) -> Result<Value, AppError> {
    if offset >= descriptors.len() {
        return Err(invalid(
            "Verification shard descriptor cursor is out of bounds",
        ));
    }
    let mut page = Vec::new();
    let end = offset.saturating_add(limit.get()).min(descriptors.len());
    for item in descriptors
        .get(offset..end)
        .ok_or_else(|| invalid("Verification shard descriptor cursor is out of bounds"))?
    {
        page.push(item.clone());
        let next_offset = offset.saturating_add(page.len());
        let complete = next_offset == descriptors.len();
        let response = json!({
            "schemaVersion": 1,
            "offset": offset,
            "nextAfter": (!complete).then(|| format!(
                "{}:{}:{}:{round_id}:{next_offset}",
                binding.generation_id,
                binding.map_sha256,
                binding.selection_sha256
            )),
            "complete": complete,
            "items": page
        });
        if serde_json::to_vec(&response)?.len().saturating_add(1) > max_bytes {
            page.pop();
            if page.is_empty() {
                return Err(invalid(
                    "A single verification shard descriptor exceeds max-bytes",
                ));
            }
            break;
        }
    }
    let next_offset = offset.saturating_add(page.len());
    let complete = next_offset == descriptors.len();
    Ok(json!({
        "schemaVersion": 1,
        "offset": offset,
        "nextAfter": (!complete).then(|| format!(
            "{}:{}:{}:{round_id}:{next_offset}",
            binding.generation_id,
            binding.map_sha256,
            binding.selection_sha256
        )),
        "complete": complete,
        "items": page
    }))
}

fn map_categories(map: &MapEnvelope) -> Result<BTreeMap<String, usize>, AppError> {
    let mut categories: BTreeMap<String, usize> = BTreeMap::new();
    for category in &map.categories {
        if category.id.trim().is_empty()
            || category.title.trim().is_empty()
            || categories.insert(category.id.clone(), 0).is_some()
        {
            return Err(invalid(
                "Focus-area map contains an invalid or duplicate category",
            ));
        }
    }
    for chapter in &map.chapters {
        let count = categories
            .get_mut(&chapter.category_id)
            .ok_or_else(|| invalid("Focus-area map chapter references an unknown category"))?;
        *count = (*count).saturating_add(1);
    }
    if categories.is_empty() != map.chapters.is_empty() {
        return Err(invalid(
            "Focus-area map category and chapter presence is inconsistent",
        ));
    }
    Ok(categories)
}

fn read_selection(
    path: &Path,
    map_sha256: &str,
    categories: &BTreeMap<String, usize>,
    clock: &dyn Clock,
) -> Result<Vec<String>, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| invalid("Category selection is missing"))?;
    let selection: CategorySelection = serde_json::from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid category selection",
            error,
        )
    })?;
    if selection.schema_version != SCHEMA_VERSION {
        return Err(invalid("Invalid category selection schema version"));
    }
    if !selection.map_sha256.eq_ignore_ascii_case(map_sha256) {
        return Err(invalid("Category selection map digest does not match"));
    }
    if selection.category_ids.is_empty() {
        return Err(invalid("Category selection must not be empty"));
    }
    let mut unique = HashSet::new();
    for id in &selection.category_ids {
        if !unique.insert(id.as_str()) {
            return Err(invalid("Category selection contains duplicate categoryIds"));
        }
        if !categories.contains_key(id) {
            return Err(invalid("Category selection contains an unknown categoryId"));
        }
    }
    Ok(selection.category_ids)
}

fn partition_categories(selected: &[String], counts: &BTreeMap<String, usize>) -> Vec<Vec<String>> {
    if selected.len() <= MAX_VERIFICATION_SHARDS {
        return selected.iter().cloned().map(|id| vec![id]).collect();
    }
    let mut ordered: Vec<_> = selected.iter().collect();
    ordered.sort_by_key(|id| (Reverse(counts.get(*id).copied().unwrap_or(0)), *id));
    let mut bins: Vec<(usize, Vec<String>)> = std::iter::repeat_with(|| (0, Vec::new()))
        .take(MAX_VERIFICATION_SHARDS)
        .collect();
    for id in ordered {
        let (index, _) = bins
            .iter()
            .enumerate()
            .min_by_key(|(index, (weight, _))| (*weight, *index))
            .expect("The fixed shard count is nonzero");
        let bin = bins
            .get_mut(index)
            .expect("The selected bin index comes from enumerate");
        bin.0 = bin.0.saturating_add(counts.get(id).copied().unwrap_or(0));
        bin.1.push(id.clone());
    }
    bins.into_iter().map(|(_, ids)| ids).collect()
}

fn generation_id(state: &Path) -> Result<String, AppError> {
    state
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|id| {
            id.strip_prefix("g-").is_some_and(|suffix| {
                suffix.len() == 8
                    && suffix
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
        })
        .map(str::to_owned)
        .ok_or_else(|| invalid("Preparation state does not identify a generation"))
}

/// Resolves the coordinator session that owns a generation directory.
fn generation_session_root(state: &Path) -> Result<PathBuf, AppError> {
    state
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| invalid("Preparation state has no session directory"))
}

/// Compares a leaf's source fields with the verified session authority.
fn validate_reference_source_binding(
    assignment: &ReferenceExpansionAssignment,
    record: Option<&ReviewSourceRecord>,
) -> Result<(), AppError> {
    let expected_root = record.map(|record| record.source_root.as_str());
    if assignment.source_root.as_deref() != expected_root
        || assignment.pinned_commit.as_deref()
            != record.and_then(|record| record.pinned_commit.as_deref())
        || assignment.source_generation != record.map(|record| record.generation)
    {
        return Err(invalid(
            "Reference expansion source binding does not match review-source.json",
        ));
    }
    Ok(())
}

/// Deserializes a required field whose JSON value may explicitly be `null`.
fn deserialize_required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

fn validated_generation(
    state: &Path,
    clock: &dyn Clock,
) -> Result<(String, Option<OperationLock>), AppError> {
    let generation_id = generation_id(state)?;
    let generations = state
        .parent()
        .ok_or_else(|| invalid("Preparation state has no generation directory"))?;
    if generations.file_name().and_then(|name| name.to_str()) != Some(ACTIVE_GENERATIONS_DIRECTORY)
    {
        return Err(invalid(
            "Preparation state is not in the managed focus-area generation directory",
        ));
    }
    let session = generations
        .parent()
        .ok_or_else(|| invalid("Preparation state has no session directory"))?;
    let lock = OperationLock::exclusive(session, clock)?;
    let active = focus_area_generation::validate_active_generation_locked(&lock, state, clock)?;
    if active.generation_id != generation_id {
        return Err(invalid("Preparation generationId does not match"));
    }
    validate_generation_snapshot_locked(&lock, state, clock)?;
    let _generation_operation = ResourceLock::open_existing_parent(
        &state.join(focus_area_generation::OPERATION_LOCK),
        LockMode::Exclusive,
        clock,
    )?;
    focus_area_generation::ensure_generation_unsealed(state, clock)?;
    Ok((generation_id, Some(lock)))
}

fn validate_generation_snapshot_locked(
    lock: &OperationLock,
    state: &Path,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let snapshot = focus_area_generation::validate_generation_snapshot_locked(lock, state, clock)?;
    let session_source = focus_area_generation::active_source_directory_locked(lock, clock)?;
    if canonical_existing_or_error(&snapshot.source_directory)? != session_source {
        return Err(invalid(
            "Generation instruction source directory does not match",
        ));
    }
    canonical_directory(
        &state.join("instruction-set-source"),
        "Generation instruction sources",
    )?;
    Ok(())
}

fn ensure_leaf_directory(state: &Path) -> Result<(), AppError> {
    fs::create_dir_all(state.join("leaf-assignments"))
        .map_err(|error| io_error("Cannot create leaf assignment directory", error))
}

fn write_json<T: Serialize>(path: &Path, value: &T, clock: &dyn Clock) -> Result<(), AppError> {
    FileTransaction::open_existing_parent(path, clock)?.write_bytes(&serde_json::to_vec(value)?)
}

fn validate_output_limit(value: usize) -> Result<(), AppError> {
    if (MIN_OUTPUT_LIMIT..=MAX_OUTPUT_LIMIT).contains(&value) {
        Ok(())
    } else {
        Err(invalid(format!(
            "max-bytes must be in [{MIN_OUTPUT_LIMIT}, {MAX_OUTPUT_LIMIT}]"
        )))
    }
}

fn validate_bounded_id(label: &str, value: &str) -> Result<(), AppError> {
    if value.is_empty() || value.len() > MAX_LEAF_ID_BYTES {
        return Err(invalid(format!(
            "{label} must contain between 1 and {MAX_LEAF_ID_BYTES} bytes"
        )));
    }
    Ok(())
}

fn validate_assignment_value_size<T: Serialize>(assignment: &T) -> Result<(), AppError> {
    validate_assignment_size(&serde_json::to_vec(assignment)?)
}

fn validate_assignment_size(bytes: &[u8]) -> Result<(), AppError> {
    if bytes.len() > MAX_OUTPUT_LIMIT {
        return Err(invalid("Leaf assignment exceeds the bounded file contract"));
    }
    Ok(())
}

/// Resolves every guide and recipe that a leaf assignment may bind.
fn leaf_bootstrap(skill_root: &Path, executable: &Path) -> Result<LeafBootstrap, AppError> {
    let skill_root = canonical_directory(skill_root, "Skill root")?;
    let executable = canonical_file(executable)?;
    Ok(LeafBootstrap {
        error_recovery_path: canonical_file(&skill_root.join("error-recovery.md"))?,
        skill_root,
        executable,
    })
}

/// Resolves common and scope-verification-specific leaf bootstrap paths.
fn verification_bootstrap(
    skill_root: &Path,
    executable: &Path,
) -> Result<VerificationBootstrap, AppError> {
    let common = leaf_bootstrap(skill_root, executable)?;
    Ok(VerificationBootstrap {
        format_guide_path: canonical_file(&common.skill_root.join("focus-area-format.md"))?,
        focus_areas_guide_path: canonical_file(
            &common.skill_root.join("data-guides/focus-areas.md"),
        )?,
        inspect_map_recipe_path: canonical_file(
            &common
                .skill_root
                .join("pwsh-calls/inspect-focus-area-map.md"),
        )?,
        update_verification_recipe_path: canonical_file(
            &common
                .skill_root
                .join("pwsh-calls/update-focus-area-verification.md"),
        )?,
        common,
    })
}

/// Verifies common assignment bootstrap paths against caller-resolved inputs.
fn validate_common_bootstrap(
    skill_root: &str,
    executable: &str,
    error_recovery_path: &str,
    expected: &LeafBootstrap,
) -> Result<(), AppError> {
    if canonical_directory(Path::new(skill_root), "Assignment skill root")? != expected.skill_root
        || canonical_file(Path::new(executable))? != expected.executable
        || canonical_existing_or_error(error_recovery_path)? != expected.error_recovery_path
    {
        return Err(invalid("Leaf assignment bootstrap paths do not match"));
    }
    Ok(())
}

/// Verifies scope-verification bootstrap paths against caller-resolved inputs.
fn validate_verification_bootstrap(
    format_guide_path: &str,
    focus_areas_guide_path: &str,
    inspect_map_recipe_path: &str,
    update_verification_recipe_path: &str,
    expected: &VerificationBootstrap,
) -> Result<(), AppError> {
    if canonical_existing_or_error(format_guide_path)? != expected.format_guide_path
        || canonical_existing_or_error(focus_areas_guide_path)? != expected.focus_areas_guide_path
        || canonical_existing_or_error(inspect_map_recipe_path)? != expected.inspect_map_recipe_path
        || canonical_existing_or_error(update_verification_recipe_path)?
            != expected.update_verification_recipe_path
    {
        return Err(invalid(
            "Verification assignment bootstrap paths do not match",
        ));
    }
    Ok(())
}

fn canonical_directory(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(invalid(format!("{label} must be absolute")));
    }
    let path = fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot resolve {label}"),
            error,
        )
    })?;
    if !path.is_dir() {
        return Err(invalid(format!("{label} must be a directory")));
    }
    Ok(path)
}

fn canonical_file(path: &Path) -> Result<PathBuf, AppError> {
    let path = fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve required file",
            error,
        )
    })?;
    if !path.is_file() {
        return Err(invalid("Required path is not a file"));
    }
    Ok(path)
}

fn canonical_existing_or_error(path: impl AsRef<Path>) -> Result<PathBuf, AppError> {
    Ok(fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve bound path",
            error,
        )
    })?)
}

fn resolve_nonexisting_path(path: &Path) -> Result<PathBuf, AppError> {
    if !path.is_absolute() {
        return Err(invalid("Bound path must be absolute"));
    }
    match fs::canonicalize(path) {
        Ok(path) => return Ok(path),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Cannot resolve bound path",
                error,
            )
            .into());
        }
        Err(_) => {}
    }
    if path
        .components()
        .any(|component| component == std::path::Component::ParentDir)
    {
        return Err(invalid(
            "Bound path cannot contain unresolved parent components",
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
                        .ok_or_else(|| invalid("Path has no existing ancestor"))?
                        .to_owned(),
                );
                existing.pop();
            }
            Err(error) => {
                return Err(caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot resolve path ancestor",
                    error,
                )
                .into());
            }
        }
    }
}

fn path_text(path: &Path) -> Result<String, AppError> {
    let text = path
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("Bound path is not valid UTF-8"))?;
    if text.len() > MAX_LEAF_PATH_BYTES {
        return Err(invalid("Bound path exceeds the leaf path byte limit"));
    }
    Ok(text)
}

fn canonical_text(path: &Path) -> Result<String, AppError> {
    path_text(&fs::canonicalize(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot resolve assignment path",
            error,
        )
    })?)
}

fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}

fn io_error(message: &str, error: std::io::Error) -> AppError {
    caused_by(ss_ai_runtime::ErrorKind::Io, message, error).into()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::num::NonZeroU64;
    use std::path::Path;

    use serde_json::json;
    use ss_ai_runtime::SystemClock;
    use tempfile::tempdir;

    use super::{
        CategorizationChapterSpec, ChapterCategorizationAssignment, ReconciliationState,
        SCHEMA_VERSION, validate_categorization_result,
    };
    use crate::focus_area_source::Span;

    fn assignment(state: &Path, end_line: u64) -> ChapterCategorizationAssignment {
        let content_span = Span {
            root: "instruction-set-raw".to_owned(),
            path: "nested/guide.md".to_owned(),
            start_line: 1,
            end_line,
        };
        ChapterCategorizationAssignment {
            schema_version: SCHEMA_VERSION,
            skill_root: state.display().to_string(),
            executable: state.join("ss-ai").display().to_string(),
            error_recovery_path: state.join("recovery.md").display().to_string(),
            generation_id: "g-test".to_owned(),
            preparation_state: state.display().to_string(),
            worker_id: "worker".to_owned(),
            output_part_path: state.join("part.json").display().to_string(),
            source_snapshot_path: state.join("snapshot.json").display().to_string(),
            expansion_manifest_path: state.join("expansion.json").display().to_string(),
            format_guide_path: state.join("format.md").display().to_string(),
            map_schema_path: state.join("schema.json").display().to_string(),
            validate_map_recipe_path: state.join("validate.md").display().to_string(),
            chapters: vec![CategorizationChapterSpec {
                chapter_id: "guide-body".to_owned(),
                source_path: "nested/guide.md".to_owned(),
                start_line: NonZeroU64::new(1).unwrap(),
                end_line: NonZeroU64::new(end_line).unwrap(),
                content_span,
                canonical_sources: Some(Vec::new()),
                requires_explicit_source_mapping: false,
                frontmatter_span: None,
                structural_preamble_span: None,
                extracted_apply_to_globs: Vec::new(),
                necessary_path_scope_candidate: None,
                known_reference_alternatives: Vec::new(),
                expanded_only: false,
            }],
        }
    }

    fn prepare_reconciliation_source() -> tempfile::TempDir {
        let directory = tempdir().unwrap();
        for root in ["instruction-set-source", "instruction-set-raw"] {
            fs::create_dir_all(directory.path().join(root).join("nested")).unwrap();
            fs::write(
                directory.path().join(root).join("nested/guide.md"),
                "First.\nSecond.\nThird.\n",
            )
            .unwrap();
        }
        directory
    }

    #[test]
    fn omitted_sources_reconcile_direct_chapter() {
        let directory = prepare_reconciliation_source();
        let assignment = assignment(directory.path(), 3);
        let content = assignment.chapters.first().unwrap().content_span.clone();
        let output = directory.path().join("part.json");
        fs::write(
            &output,
            serde_json::to_vec(&json!({
                "schemaVersion":2,
                "categories":[{"id":"rules","title":"Rules"}],
                "chapters":[{
                    "id":"guide-body",
                    "categoryId":"rules",
                    "content":content,
                    "applicability":[{
                        "effectiveScope":"All",
                        "declarations":[],
                        "origins":[],
                        "uncertainties":[]
                    }]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let result = validate_categorization_result(
            directory.path(),
            &serde_json::to_vec(&assignment).unwrap(),
            &output,
            None,
            &SystemClock::default(),
        )
        .unwrap();
        assert!(matches!(result, ReconciliationState::Completed));
    }

    #[test]
    fn boundary_splits_partition_the_assigned_range() {
        let directory = prepare_reconciliation_source();
        let assignment = assignment(directory.path(), 3);
        let output = directory.path().join("part.json");
        let chapter = |id, start, end| {
            json!({
                "id":id,
                "categoryId":"rules",
                "content":{
                    "root":"instruction-set-raw",
                    "path":"nested/guide.md",
                    "startLine":start,
                    "endLine":end
                },
                "sources":[],
                "applicability":[{
                    "effectiveScope":"All",
                    "declarations":[],
                    "origins":[],
                    "uncertainties":[]
                }],
                "boundaryAdjustment":{
                    "reason":"The semantics divide here.",
                    "assignedChapterIds":["guide-body"],
                    "contentSpan":{
                        "root":"instruction-set-raw",
                        "path":"nested/guide.md",
                        "startLine":start,
                        "endLine":end
                    }
                }
            })
        };
        fs::write(
            &output,
            serde_json::to_vec(&json!({
                "schemaVersion":2,
                "categories":[{"id":"rules","title":"Rules"}],
                "chapters":[chapter("split-a", 1, 1), chapter("split-b", 2, 3)]
            }))
            .unwrap(),
        )
        .unwrap();
        let result = validate_categorization_result(
            directory.path(),
            &serde_json::to_vec(&assignment).unwrap(),
            &output,
            None,
            &SystemClock::default(),
        )
        .unwrap();
        assert!(matches!(result, ReconciliationState::Completed));
    }
}
