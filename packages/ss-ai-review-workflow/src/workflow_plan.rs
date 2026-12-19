//! Typed authoring and validation for finding workflow plans.

use std::any::type_name;
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use ss_ai_review_context::decode_workflow_text;
use ss_ai_runtime::{Clock, FileTransaction, caused_by, fail, read_bytes};

use crate::classification_shards::{self, ShardBinding};

/// Selects the schema and list in a workflow plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(
    clippy::exhaustive_enums,
    reason = "The variants are the supported plan schema names"
)]
pub enum PlanKind {
    /// Candidate groups for adjudication.
    MergeCandidates,
    /// Accepted groups to merge.
    MergePlan,
    /// Finding replacements.
    Updates,
    /// Finding removals.
    Removals,
    /// Audit decisions.
    Decisions,
}

/// Maps schema names to their single required array.
impl PlanKind {
    fn field(self) -> &'static str {
        match self {
            Self::MergeCandidates => "clusters",
            Self::MergePlan => "outcomes",
            Self::Updates => "updates",
            Self::Removals => "removals",
            Self::Decisions => "decisions",
        }
    }

    fn schema_version(self) -> u64 {
        match self {
            Self::MergePlan => 2,
            Self::MergeCandidates | Self::Updates | Self::Removals | Self::Decisions => 1,
        }
    }
}

/// A candidate group whose members may overlap other candidate groups.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The schema requires these exact fields"
)]
pub struct Cluster {
    /// Identifiers considered together.
    pub finding_ids: Vec<String>,
}

impl fmt::Debug for Cluster {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("finding_count", &self.finding_ids.len())
            .finish()
    }
}

/// Records one adjudication outcome for candidate merge clusters.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "decision", rename_all = "kebab-case")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The variants are the supported merge adjudication decisions"
)]
pub enum MergeOutcome {
    /// Replaces sources from the claimed clusters with one authored finding.
    Merge(Merge),
    /// Keeps findings in the claimed clusters separate.
    KeepSeparate(KeepSeparate),
}

/// Supplies the candidates and authored content for a merge outcome.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The schema requires these exact fields"
)]
pub struct Merge {
    /// Candidate clusters covered by this merge.
    #[serde(deserialize_with = "cluster_indices")]
    pub cluster_indices: Vec<usize>,
    /// Identifiers replaced by the merged finding.
    pub source_finding_ids: Vec<String>,
    /// Path to authored finding content.
    pub finding_path: String,
}

/// Records why candidate findings remain separate.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The schema requires these exact fields"
)]
pub struct KeepSeparate {
    /// Candidate clusters adjudicated as separate findings.
    #[serde(deserialize_with = "cluster_indices")]
    pub cluster_indices: Vec<usize>,
    /// Candidate finding IDs bound to this adjudication.
    pub finding_ids: Vec<String>,
    /// Explanation for the adjudication.
    pub reason: String,
}

impl fmt::Debug for MergeOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Merge(item) => f
                .debug_struct(type_name::<Self>())
                .field("decision", &"merge")
                .field("cluster_count", &item.cluster_indices.len())
                .field("source_finding_count", &item.source_finding_ids.len())
                .finish(),
            Self::KeepSeparate(item) => f
                .debug_struct(type_name::<Self>())
                .field("decision", &"keep-separate")
                .field("cluster_count", &item.cluster_indices.len())
                .field("finding_count", &item.finding_ids.len())
                .finish(),
        }
    }
}

impl fmt::Debug for Merge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("cluster_count", &self.cluster_indices.len())
            .field("source_finding_count", &self.source_finding_ids.len())
            .field("finding_path", &self.finding_path)
            .finish()
    }
}

impl fmt::Debug for KeepSeparate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("cluster_count", &self.cluster_indices.len())
            .field("finding_count", &self.finding_ids.len())
            .field("reason", &self.reason)
            .finish()
    }
}

/// One replacement finding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The schema requires these exact fields"
)]
pub struct Update {
    /// Identifier to replace.
    pub finding_id: String,
    /// Path to authored finding content.
    pub finding_path: String,
}

/// One finding to remove.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The schema requires these exact fields"
)]
pub struct Removal {
    /// Identifier to remove.
    pub finding_id: String,
    /// Explanation retained in the artifact.
    pub reason: String,
}

/// One audit decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "The schema requires these exact fields"
)]
pub struct Decision {
    /// Identifier being decided.
    pub finding_id: String,
    /// Decision in the workflow vocabulary.
    pub decision: DecisionValue,
    /// Optional explanation.
    #[serde(
        default,
        deserialize_with = "present_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub reason: Option<String>,
    /// Optional user feedback.
    #[serde(
        default,
        deserialize_with = "present_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub feedback: Option<String>,
}

/// Agent-authored classification decisions before native journal stamping.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShardDecisionsInput {
    /// Decisions produced for the assigned classification shard.
    pub(crate) decisions: Vec<ShardDecisionInput>,
}

/// One policy classification decision supplied by an agent.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShardDecisionInput {
    /// Finding selected by the immutable shard assignment.
    pub(crate) finding_id: String,
    /// Policy verdict for the selected finding.
    pub(crate) decision: DecisionValue,
    /// Free-form rationale for the policy verdict.
    pub(crate) reason: String,
}

/// Audit decision vocabulary.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[expect(
    clippy::exhaustive_enums,
    reason = "The schema defines this closed vocabulary"
)]
pub enum DecisionValue {
    /// Approved by the user.
    Approved,
    /// Rejected by the user.
    Rejected,
    /// Dropped from consideration.
    Dropped,
    /// Approved under the automatic policy.
    AutoApproved,
    /// Requires user audit.
    NeedsAudit,
}

/// A typed workflow item.
#[derive(Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::exhaustive_enums,
    reason = "The variants are the supported plan item schemas"
)]
pub enum PlanItem {
    /// Candidate cluster.
    Cluster(Cluster),
    /// Merge candidate adjudication.
    MergeOutcome(MergeOutcome),
    /// Replacement.
    Update(Update),
    /// Removal.
    Removal(Removal),
    /// Audit decision.
    Decision(Decision),
}

/// Validated plan contents, including an explicitly empty list.
#[derive(Clone, Eq, PartialEq)]
pub struct Plan {
    kind: PlanKind,
    items: Vec<PlanItem>,
}

impl fmt::Debug for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("kind", &self.kind)
            .field("item_count", &self.items.len())
            .finish()
    }
}

impl Plan {
    /// Returns the schema selected by the caller.
    #[must_use]
    #[inline]
    pub fn kind(&self) -> PlanKind {
        self.kind
    }

    /// Returns the validated items in authoring order.
    #[must_use]
    #[inline]
    pub fn items(&self) -> &[PlanItem] {
        &self.items
    }
}

/// Identifies an item that conflicts with an existing plan entry.
#[ohno::error]
struct ConflictingPlanItem;

/// Largest candidate index accepted by the portable wire schema.
const MAX_CLUSTER_INDEX: u32 = u32::MAX;

/// Bounds one adjudicator's connected-cluster component.
///
/// The cap keeps grouped adjudication small enough for one worker to compare
/// every candidate interaction while still allowing #1040-style overlaps to be
/// reconciled in one dispatch.
pub(crate) const MAX_COMPONENT_CLUSTERS: usize = 6;

/// Bounds the distinct findings admitted to one adjudicator component.
///
/// The cap keeps full finding bodies within a deliberate worker context budget
/// and requires candidate generation to partition larger individual clusters.
pub(crate) const MAX_COMPONENT_FINDINGS: usize = 12;

/// Converts one JSON integer representation into a validated cluster index.
struct ClusterIndex(usize);

impl<'de> Deserialize<'de> for ClusterIndex {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ClusterIndexVisitor;

        impl Visitor<'_> for ClusterIndexVisitor {
            type Value = ClusterIndex;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a nonnegative integral cluster index")
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                if v > u64::from(MAX_CLUSTER_INDEX) {
                    return Err(E::custom("Cluster index exceeds the portable maximum"));
                }
                usize::try_from(v)
                    .map(ClusterIndex)
                    .map_err(|_error| E::custom("Cluster index does not fit in usize"))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                let v = u64::try_from(v)
                    .map_err(|_error| E::custom("Cluster index cannot be negative"))?;
                self.visit_u64(v)
            }

            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
                if !v.is_finite() || v < 0.0 || v > f64::from(MAX_CLUSTER_INDEX) || v.fract() != 0.0
                {
                    return Err(E::custom("Cluster index must be an integral JSON number"));
                }
                if v == 0.0 {
                    return Ok(ClusterIndex(0));
                }
                format!("{v:.0}")
                    .parse::<u32>()
                    .ok()
                    .and_then(|value| usize::try_from(value).ok())
                    .map(ClusterIndex)
                    .ok_or_else(|| E::custom("Cluster index does not fit in usize"))
            }
        }

        deserializer.deserialize_any(ClusterIndexVisitor)
    }
}

/// Refuses explicit null for optional strings, which the schema does not allow.
fn present_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

/// Accepts JSON integers even when their spelling contains a fraction or exponent.
fn cluster_indices<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<usize>, D::Error> {
    Vec::<ClusterIndex>::deserialize(deserializer)?
        .into_iter()
        .map(|index| Ok(index.0))
        .collect()
}

/// Preserves object entries until duplicate names have been rejected.
struct StrictValue(Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StrictVisitor;
        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = StrictValue;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON value")
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(StrictValue(Value::Bool(v)))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StrictValue(Value::from(v)))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StrictValue(Value::from(v)))
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Number::from_f64(v)
                    .map(|value| StrictValue(Value::Number(value)))
                    .ok_or_else(|| E::custom("Non-finite number"))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StrictValue(Value::String(v.to_owned())))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(StrictValue(Value::String(v)))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictValue(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(StrictValue(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(StrictValue(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut values = Map::new();
                while let Some((key, StrictValue(value))) =
                    map.next_entry::<String, StrictValue>()?
                {
                    if values.keys().any(|existing| {
                        existing == &key
                            || (existing.is_ascii()
                                && key.is_ascii()
                                && existing.eq_ignore_ascii_case(&key))
                    }) {
                        return Err(A::Error::custom("Duplicate or ambiguous JSON property"));
                    }
                    values.insert(key, value);
                }
                Ok(StrictValue(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(StrictVisitor)
    }
}

/// Parses JSON without discarding conflicting object keys.
pub(crate) fn parse_json(bytes: &[u8]) -> Result<Value, AppError> {
    let text = decode_workflow_text(bytes)?;
    if contains_private_number_property(&text) {
        return Err(fail(ss_ai_runtime::ErrorKind::InvalidInput, "Invalid JSON"));
    }
    let StrictValue(value) = serde_json::from_str(&text).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid JSON",
            error,
        )
    })?;
    Ok(value)
}

/// Rejects literal objects that imitate `serde_json`'s internal number marker.
fn contains_private_number_property(text: &str) -> bool {
    const MARKER: &str = "$serde_json::private::Number";
    let bytes = text.as_bytes();
    let mut offset = 0_usize;
    while offset < bytes.len() {
        if bytes.get(offset) != Some(&b'"') {
            offset = offset.saturating_add(1);
            continue;
        }
        let start = offset;
        offset = offset.saturating_add(1);
        while let Some(byte) = bytes.get(offset) {
            if *byte == b'\\' {
                offset = offset.saturating_add(2);
            } else if *byte == b'"' {
                break;
            } else {
                offset = offset.saturating_add(1);
            }
        }
        let Some(byte) = bytes.get(offset) else {
            return false;
        };
        if *byte != b'"' {
            return false;
        }
        let token_end = offset.saturating_add(1);
        let Some(token) = bytes
            .get(start..token_end)
            .and_then(|token| std::str::from_utf8(token).ok())
        else {
            return false;
        };
        let mut next = token_end;
        while bytes.get(next).is_some_and(u8::is_ascii_whitespace) {
            next = next.saturating_add(1);
        }
        if bytes.get(next) == Some(&b':')
            && serde_json::from_str::<String>(token).is_ok_and(|key| key == MARKER)
        {
            return true;
        }
        offset = token_end;
    }
    false
}

/// Enforces the same schema for every input and output boundary.
pub(crate) fn parse_item(kind: PlanKind, mut value: Value) -> Result<PlanItem, AppError> {
    let invalid = |error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid workflow item",
            error,
        )
    };
    let item = match kind {
        PlanKind::MergeCandidates => {
            PlanItem::Cluster(serde_json::from_value(value).map_err(invalid)?)
        }
        PlanKind::MergePlan => {
            normalize_cluster_index_numbers(&mut value)?;
            PlanItem::MergeOutcome(serde_json::from_value(value).map_err(invalid)?)
        }
        PlanKind::Updates => PlanItem::Update(serde_json::from_value(value).map_err(invalid)?),
        PlanKind::Removals => PlanItem::Removal(serde_json::from_value(value).map_err(invalid)?),
        PlanKind::Decisions => PlanItem::Decision(serde_json::from_value(value).map_err(invalid)?),
    };
    validate_item(&item)?;
    Ok(item)
}

/// Parses one item after checking exact number spellings for merge outcomes.
fn parse_item_bytes(kind: PlanKind, bytes: &[u8]) -> Result<PlanItem, AppError> {
    if kind == PlanKind::MergePlan {
        validate_exact_plan_integers(bytes)?;
    }
    parse_item(kind, parse_json(bytes)?)
}

/// Parses either one plan item or one validated multi-outcome delegation.
fn parse_append_items(
    kind: PlanKind,
    bytes: &[u8],
    _draft_path: &Path,
    _clock: &dyn Clock,
) -> Result<Vec<PlanItem>, AppError> {
    if kind == PlanKind::MergePlan {
        validate_exact_plan_integers(bytes)?;
        let value = parse_json(bytes)?;
        return Ok(vec![parse_item(kind, value)?]);
    }
    Ok(vec![parse_item_bytes(kind, bytes)?])
}

/// Materializes `serde_json`'s internal exact-number nodes as ordinary JSON numbers.
fn normalize_cluster_index_numbers(value: &mut Value) -> Result<(), AppError> {
    const MARKER: &str = "$serde_json::private::Number";
    let Some(indices) = value
        .as_object_mut()
        .and_then(|outcome| outcome.get_mut("clusterIndices"))
        .and_then(Value::as_array_mut)
    else {
        return Ok(());
    };
    for index in indices {
        let Value::Object(object) = index else {
            continue;
        };
        if object.len() != 1 {
            continue;
        }
        let Some(Value::String(text)) = object.remove(MARKER) else {
            continue;
        };
        *index = if let Ok(value) = text.parse::<u64>() {
            Value::from(value)
        } else if let Ok(value) = text.parse::<i64>() {
            Value::from(value)
        } else {
            let value = text
                .parse::<f64>()
                .ok()
                .and_then(Number::from_f64)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid cluster index number",
                    )
                })?;
            Value::Number(value)
        };
    }
    Ok(())
}

/// Rejects values that match the JSON types but violate schema constraints.
fn validate_item(item: &PlanItem) -> Result<(), AppError> {
    let text = |value: &str| !value.trim().is_empty();
    let ids = |values: &[String]| {
        values.len() >= 2
            && values.iter().all(|id| text(id))
            && values.iter().collect::<HashSet<_>>().len() == values.len()
    };
    let valid = match item {
        PlanItem::Cluster(item) => ids(&item.finding_ids),
        PlanItem::MergeOutcome(MergeOutcome::Merge(item)) => {
            valid_cluster_indices(&item.cluster_indices)
                && ids(&item.source_finding_ids)
                && text(&item.finding_path)
        }
        PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(item)) => {
            valid_cluster_indices(&item.cluster_indices)
                && item.cluster_indices.len() == 1
                && ids(&item.finding_ids)
                && text(&item.reason)
        }
        PlanItem::Update(item) => text(&item.finding_id) && text(&item.finding_path),
        PlanItem::Removal(item) => text(&item.finding_id) && text(&item.reason),
        PlanItem::Decision(item) => text(&item.finding_id),
    };
    if valid {
        Ok(())
    } else {
        Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid workflow item values",
        ))
    }
}

fn valid_cluster_indices(indices: &[usize]) -> bool {
    !indices.is_empty() && indices.iter().collect::<HashSet<_>>().len() == indices.len()
}

/// Serializes a typed item without adding a separate discriminator to the schema.
fn item_value(item: &PlanItem) -> Result<Value, AppError> {
    match item {
        PlanItem::Cluster(item) => serde_json::to_value(item),
        PlanItem::MergeOutcome(item) => serde_json::to_value(item),
        PlanItem::Update(item) => serde_json::to_value(item),
        PlanItem::Removal(item) => serde_json::to_value(item),
        PlanItem::Decision(item) => serde_json::to_value(item),
    }
    .map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot serialize workflow item",
            error,
        )
        .into()
    })
}

/// Reads and validates a named workflow plan.
///
/// # Errors
///
/// Returns an error for missing, malformed, or incompatible input.
pub fn read(kind: PlanKind, path: &Path, clock: &dyn Clock) -> Result<Plan, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Workflow plan is missing",
        )
    })?;
    parse_plan(kind, &bytes)
}

/// Parses the required versioned envelope before accepting its typed entries.
pub(crate) fn parse_plan(kind: PlanKind, bytes: &[u8]) -> Result<Plan, AppError> {
    if kind == PlanKind::MergePlan {
        validate_exact_plan_integers(bytes)?;
    }
    let mut value = parse_json(bytes)?;
    let value = value.as_object_mut().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Workflow plan must be an object",
        )
    })?;
    if value.len() != 2
        || value.get("schemaVersion") != Some(&Value::from(kind.schema_version()))
        || !value.get(kind.field()).is_some_and(Value::is_array)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid workflow plan envelope",
        ));
    }
    let Some(Value::Array(items)) = value.remove(kind.field()) else {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Missing workflow list",
        ));
    };
    let items = items
        .into_iter()
        .map(|value| parse_item(kind, value))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Plan { kind, items })
}

/// Creates an explicit empty plan without replacing existing work.
///
/// # Errors
///
/// Returns an error if the destination exists or cannot be published.
pub fn initialize(kind: PlanKind, path: &Path, clock: &dyn Clock) -> Result<(), AppError> {
    let transaction = FileTransaction::open(path, clock)?;
    if transaction.read_bytes()?.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Workflow plan already exists",
        ));
    }
    write_plan(
        &transaction,
        &Plan {
            kind,
            items: Vec::new(),
        },
    )
}

/// Validates and atomically publishes a complete authored plan.
///
/// The destination remains untouched until every item and optional shard binding
/// validates. Exact retries are idempotent; different existing content is rejected.
///
/// # Errors
///
/// Returns an error for invalid drafts, shard mismatches, or file failures.
pub fn write_from_draft(
    kind: PlanKind,
    path: &Path,
    draft_path: &Path,
    shard_manifest_path: Option<&Path>,
    shard_id: Option<&str>,
    allow_partial_subset: bool,
    clock: &dyn Clock,
) -> Result<usize, AppError> {
    crate::audit::reject_same_file(path, draft_path)?;
    let binding = match (shard_manifest_path, shard_id) {
        (Some(manifest_path), Some(shard_id)) => Some(ShardBinding {
            manifest_path,
            shard_id,
            allow_partial_subset,
        }),
        (None, None) if !allow_partial_subset => None,
        _ => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Shard plan writing requires both manifest path and shard ID",
            ));
        }
    };
    if binding.is_some() && kind != PlanKind::Decisions {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Shard plan writing requires kind decisions",
        ));
    }

    let bytes = read_bytes(draft_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Workflow draft is missing",
        )
    })?;
    if let Some(binding) = &binding {
        let input: ShardDecisionsInput =
            serde_json::from_value(parse_json(&bytes)?).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Invalid shard decision input",
                    error,
                )
            })?;
        let plan = Plan {
            kind: PlanKind::Decisions,
            items: input
                .decisions
                .iter()
                .map(|decision| {
                    PlanItem::Decision(Decision {
                        finding_id: decision.finding_id.clone(),
                        decision: decision.decision,
                        reason: Some(decision.reason.clone()),
                        feedback: None,
                    })
                })
                .collect(),
        };
        classification_shards::validate_plan(&plan, path, binding, clock)?;
        let transaction = FileTransaction::open(path, clock)?;
        if let Some(existing) = transaction.read_bytes()? {
            let existing_input: ShardDecisionsInput =
                serde_json::from_value(parse_json(&existing)?).map_err(|error| {
                    caused_by(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        "Invalid existing shard decision input",
                        error,
                    )
                })?;
            let existing = Plan {
                kind: PlanKind::Decisions,
                items: existing_input
                    .decisions
                    .iter()
                    .map(|decision| {
                        PlanItem::Decision(Decision {
                            finding_id: decision.finding_id.clone(),
                            decision: decision.decision,
                            reason: Some(decision.reason.clone()),
                            feedback: None,
                        })
                    })
                    .collect(),
            };
            if existing == plan {
                return Ok(plan.items.len());
            }
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Shard decision input already exists with different content",
            ));
        }
        transaction.write_bytes(&bytes)?;
        return Ok(plan.items.len());
    }
    let mut plan = parse_plan(kind, &bytes)?;
    normalize_item_paths(&mut plan, draft_path)?;
    for (index, item) in plan.items.iter().enumerate() {
        for existing in plan.items.get(..index).unwrap_or_default() {
            check_item_conflict(existing, item)?;
        }
    }
    let item_count = plan.items.len();
    let transaction = FileTransaction::open(path, clock)?;
    if let Some(bytes) = transaction.read_bytes()? {
        let existing = parse_plan(kind, &bytes)?;
        if existing == plan {
            return Ok(item_count);
        }
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Workflow plan already exists with different content",
        ));
    }
    write_plan(&transaction, &plan)?;
    Ok(item_count)
}

/// Resolves authored finding references before validating a complete draft.
fn normalize_item_paths(plan: &mut Plan, draft_path: &Path) -> Result<(), AppError> {
    let base = draft_path.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Draft path requires a parent",
        )
    })?;
    for item in &mut plan.items {
        normalize_item_path(item, base)?;
    }
    Ok(())
}

/// Resolves one authored finding reference with append-compatible semantics.
fn normalize_item_path(item: &mut PlanItem, base: &Path) -> Result<(), AppError> {
    match item {
        PlanItem::MergeOutcome(MergeOutcome::Merge(merge)) => {
            merge.finding_path = absolute_path(base, &merge.finding_path)?;
        }
        PlanItem::Update(update) => {
            update.finding_path = absolute_path(base, &update.finding_path)?;
        }
        _ => {}
    }
    Ok(())
}

/// Adds or explicitly replaces one validated item under the retained file lock.
///
/// `draft_path` is the source of the item, used to resolve relative finding paths.
/// An exact append retry is idempotent.
///
/// # Errors
///
/// Returns an error for invalid items, conflicting IDs, or file failures.
pub fn append(
    kind: PlanKind,
    path: &Path,
    draft_path: &Path,
    replace_index: Option<usize>,
    clock: &dyn Clock,
) -> Result<(), AppError> {
    let bytes = read_bytes(draft_path, clock)?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Workflow item is missing",
        )
    })?;
    let mut items = parse_append_items(kind, &bytes, draft_path, clock)?;
    if replace_index.is_some() && items.len() != 1 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "A multi-outcome file cannot replace one workflow item",
        ));
    }
    let base = draft_path.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Draft path requires a parent",
        )
    })?;
    for item in &mut items {
        normalize_item_path(item, base)?;
    }
    let transaction = FileTransaction::open_existing_parent(path, clock)?;
    let bytes = transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Workflow plan is missing",
        )
    })?;
    let mut plan = parse_plan(kind, &bytes)?;
    if replace_index.is_some_and(|index| index >= plan.items.len()) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Replacement index is outside the plan",
        ));
    }
    if let Some(index) = replace_index {
        let item = items.pop().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Replacement requires one workflow item",
            )
        })?;
        for (existing_index, existing) in plan.items.iter().enumerate() {
            if existing_index != index {
                check_item_conflict(existing, &item)?;
            }
        }
        let slot = plan.items.get_mut(index).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Replacement index is outside the plan",
            )
        })?;
        *slot = item;
    } else {
        let mut additions = Vec::new();
        for item in items {
            let mut duplicate = false;
            for existing in plan.items.iter().chain(&additions) {
                if existing == &item {
                    duplicate = true;
                    break;
                }
                check_item_conflict(existing, &item)?;
            }
            if !duplicate {
                additions.push(item);
            }
        }
        plan.items.extend(additions);
    }
    write_plan(&transaction, &plan)
}

/// Appends already validated in-memory draft items without reopening drafts.
pub(crate) fn append_many_items(
    kind: PlanKind,
    path: &Path,
    draft_items: &[Vec<PlanItem>],
    clock: &dyn Clock,
) -> Result<usize, AppError> {
    if draft_items.is_empty() {
        return Ok(0);
    }
    for item in draft_items.iter().flatten() {
        validate_item(item)?;
    }
    let transaction = FileTransaction::open_existing_parent(path, clock)?;
    let bytes = transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Workflow plan is missing",
        )
    })?;
    let mut plan = parse_plan(kind, &bytes)?;
    let mut additions = Vec::new();
    let mut appended_drafts = 0_usize;
    for items in draft_items {
        let mut appended = false;
        for item in items {
            let mut duplicate = false;
            for existing in plan.items.iter().chain(&additions) {
                if existing == item {
                    duplicate = true;
                    break;
                }
                check_item_conflict(existing, item)?;
            }
            if !duplicate {
                additions.push(item.clone());
                appended = true;
            }
        }
        if appended {
            appended_drafts = appended_drafts.saturating_add(1);
        }
    }
    plan.items.extend(additions);
    write_plan(&transaction, &plan)?;
    Ok(appended_drafts)
}

/// Converts typed merge outcomes into canonical, validated plan items.
pub(crate) fn prepare_merge_outcomes(
    outcomes: &[MergeOutcome],
    draft_path: &Path,
) -> Result<Vec<PlanItem>, AppError> {
    let base = draft_path.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Draft path requires a parent",
        )
    })?;
    outcomes
        .iter()
        .cloned()
        .map(|outcome| {
            let mut item = PlanItem::MergeOutcome(outcome);
            normalize_item_path(&mut item, base)?;
            validate_item(&item)?;
            Ok(item)
        })
        .collect()
}

/// Validates exact integer tokens before `StrictValue` can round them to `f64`.
fn validate_exact_plan_integers(bytes: &[u8]) -> Result<(), AppError> {
    let text = decode_workflow_text(bytes)?;
    let bytes = text.as_bytes();
    let mut offset = 0_usize;
    while offset < bytes.len() {
        match bytes.get(offset) {
            Some(b'"') => {
                offset = offset.saturating_add(1);
                while let Some(byte) = bytes.get(offset) {
                    if *byte == b'\\' {
                        offset = offset.saturating_add(2);
                    } else if *byte == b'"' {
                        offset = offset.saturating_add(1);
                        break;
                    } else {
                        offset = offset.saturating_add(1);
                    }
                }
            }
            Some(b'-' | b'0'..=b'9') => {
                let start = offset;
                while bytes.get(offset).is_some_and(|byte| {
                    byte.is_ascii_digit() || matches!(*byte, b'.' | b'e' | b'E' | b'+' | b'-')
                }) {
                    offset = offset.saturating_add(1);
                }
                let token = bytes
                    .get(start..offset)
                    .and_then(|token| std::str::from_utf8(token).ok())
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Invalid workflow number token",
                        )
                    })?;
                validate_exact_plan_integer(token)?;
            }
            _ => {
                offset = offset.saturating_add(1);
            }
        }
    }
    Ok(())
}

/// Converts one JSON number spelling exactly into the portable plan integer range.
fn validate_exact_plan_integer(token: &str) -> Result<u32, AppError> {
    let invalid = || {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid merge plan integer",
        )
    };
    let (negative, token) = match token.strip_prefix('-') {
        Some(token) => (true, token),
        None => (false, token),
    };
    let (mantissa, exponent) = match token.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (token, None),
    };
    let (integer, fraction) = match mantissa.split_once('.') {
        Some((integer, fraction)) => (integer, fraction),
        None => (mantissa, ""),
    };
    if integer.is_empty()
        || !integer.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    if integer
        .bytes()
        .chain(fraction.bytes())
        .all(|byte| byte == b'0')
    {
        return Ok(0);
    }
    if negative {
        return Err(invalid());
    }
    let exponent = match exponent {
        Some(exponent) => exponent.parse::<i64>().map_err(|_error| invalid())?,
        None => 0,
    };
    let fraction_length = i64::try_from(fraction.len()).map_err(|_error| invalid())?;
    let shift = exponent.checked_sub(fraction_length).ok_or_else(invalid)?;
    let mut digits = String::with_capacity(
        integer
            .len()
            .checked_add(fraction.len())
            .ok_or_else(invalid)?,
    );
    digits.push_str(integer);
    digits.push_str(fraction);
    let digits = digits.trim_start_matches('0');

    if shift < 0 {
        let removed = usize::try_from(shift.checked_neg().ok_or_else(invalid)?)
            .map_err(|_error| invalid())?;
        if removed >= digits.len() {
            return Err(invalid());
        }
        let retained = digits.len().checked_sub(removed).ok_or_else(invalid)?;
        if !digits
            .as_bytes()
            .get(retained..)
            .ok_or_else(invalid)?
            .iter()
            .all(|byte| *byte == b'0')
        {
            return Err(invalid());
        }
        let value = digits.as_bytes().get(..retained).ok_or_else(invalid)?;
        let value = std::str::from_utf8(value).map_err(|_error| invalid())?;
        return value.parse::<u32>().map_err(|_error| invalid());
    }

    let trailing_zeros = usize::try_from(shift).map_err(|_error| invalid())?;
    if digits.is_empty()
        || digits
            .len()
            .checked_add(trailing_zeros)
            .is_none_or(|length| length > u32::MAX.to_string().len())
    {
        return Err(invalid());
    }
    let mut expanded = String::with_capacity(
        digits
            .len()
            .checked_add(trailing_zeros)
            .ok_or_else(invalid)?,
    );
    expanded.push_str(digits);
    expanded.extend(std::iter::repeat_n('0', trailing_zeros));
    expanded.parse::<u32>().map_err(|_error| invalid())
}

/// Distinguishes conflicting plan entries from other validation failures.
fn check_item_conflict(existing: &PlanItem, item: &PlanItem) -> Result<(), AppError> {
    let conflict = match (existing, item) {
        (PlanItem::Cluster(existing), PlanItem::Cluster(item)) => {
            existing
                .finding_ids
                .iter()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                == item
                    .finding_ids
                    .iter()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>()
        }
        (
            PlanItem::MergeOutcome(MergeOutcome::Merge(existing)),
            PlanItem::MergeOutcome(MergeOutcome::Merge(item)),
        ) => existing
            .source_finding_ids
            .iter()
            .any(|id| item.source_finding_ids.contains(id)),
        (
            PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(existing)),
            PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(item)),
        ) => existing
            .cluster_indices
            .iter()
            .any(|index| item.cluster_indices.contains(index)),
        (
            PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(existing)),
            PlanItem::MergeOutcome(MergeOutcome::Merge(item)),
        )
        | (
            PlanItem::MergeOutcome(MergeOutcome::Merge(item)),
            PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(existing)),
        ) => {
            existing
                .cluster_indices
                .iter()
                .any(|index| item.cluster_indices.contains(index))
                || existing
                    .finding_ids
                    .iter()
                    .filter(|id| item.source_finding_ids.contains(id))
                    // One shared finding leaves the keep-separate cluster
                    // independently adjudicable; two shared findings would
                    // contradict the merge's duplicate decision.
                    .count()
                    >= 2
        }
        (PlanItem::Update(a), PlanItem::Update(b)) => a.finding_id == b.finding_id,
        (PlanItem::Removal(a), PlanItem::Removal(b)) => a.finding_id == b.finding_id,
        (PlanItem::Decision(a), PlanItem::Decision(b)) => a.finding_id == b.finding_id,
        _ => false,
    };
    if conflict {
        return Err(ConflictingPlanItem::caused_by(
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Workflow item conflicts with an existing item",
            )
            .into_std_error(),
        )
        .into());
    }
    Ok(())
}

/// Makes references independent of subsequent plan relocation.
fn absolute_path(base: &Path, path: &str) -> Result<String, AppError> {
    let path = Path::new(path);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let absolute = std::path::absolute(absolute).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            "Cannot resolve finding path",
            error,
        )
    })?;
    let mut clean = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other.as_os_str()),
        }
    }
    clean.into_os_string().into_string().map_err(|_path| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Finding path is not Unicode",
        )
    })
}

/// Publishes only after every item has been checked.
fn write_plan(transaction: &FileTransaction<'_>, plan: &Plan) -> Result<(), AppError> {
    let items = plan
        .items
        .iter()
        .map(item_value)
        .collect::<Result<Vec<_>, _>>()?;
    let mut object = Map::new();
    object.insert(
        "schemaVersion".to_owned(),
        Value::from(plan.kind.schema_version()),
    );
    object.insert(plan.kind.field().to_owned(), Value::Array(items));
    let bytes = serde_json::to_vec(&Value::Object(object)).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot serialize workflow plan",
            error,
        )
    })?;
    transaction.write_bytes(&bytes)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fs;

    use serde_json::json;
    use ss_ai_runtime::{SystemClock, classification};

    use super::{
        KeepSeparate, Merge, MergeOutcome, PlanItem, PlanKind, append, check_item_conflict,
        parse_json, parse_plan,
    };

    #[test]
    fn append_does_not_create_a_missing_plan_directory() {
        let root = tempfile::tempdir().unwrap();
        let draft = root.path().join("draft.json");
        fs::write(
            &draft,
            serde_json::to_vec(&json!({
                "findingId": "finding-1",
                "decision": "approved"
            }))
            .unwrap(),
        )
        .unwrap();
        let missing = root.path().join("mistyped-session");
        let plan = missing.join("decisions.json");

        let error = append(
            PlanKind::Decisions,
            &plan,
            &draft,
            None,
            &SystemClock::default(),
        )
        .unwrap_err();

        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        assert!(error.to_string().contains("typos"));
        assert!(!missing.exists());
    }

    #[test]
    fn overlapping_merge_items_report_a_conflict_cause() {
        let existing = PlanItem::MergeOutcome(MergeOutcome::Merge(Merge {
            cluster_indices: vec![0],
            source_finding_ids: vec!["F-1".into(), "F-2".into()],
            finding_path: "first.md".into(),
        }));
        let overlapping = PlanItem::MergeOutcome(MergeOutcome::Merge(Merge {
            cluster_indices: vec![1],
            source_finding_ids: vec!["F-2".into(), "F-3".into()],
            finding_path: "second.md".into(),
        }));
        let distinct = PlanItem::MergeOutcome(MergeOutcome::Merge(Merge {
            cluster_indices: vec![0],
            source_finding_ids: vec!["F-4".into(), "F-5".into()],
            finding_path: "third.md".into(),
        }));
        let error = check_item_conflict(&existing, &overlapping).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        check_item_conflict(&existing, &distinct).unwrap();
    }

    #[test]
    fn keep_separate_outcomes_allow_shared_findings_across_distinct_clusters() {
        let existing = PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(KeepSeparate {
            cluster_indices: vec![0],
            finding_ids: vec!["F-1".into(), "F-2".into()],
            reason: "Independent".into(),
        }));
        let overlapping = PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(KeepSeparate {
            cluster_indices: vec![1],
            finding_ids: vec!["F-2".into(), "F-3".into()],
            reason: "Independent".into(),
        }));

        check_item_conflict(&existing, &overlapping).unwrap();
        let duplicate_cluster = PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(KeepSeparate {
            cluster_indices: vec![0],
            finding_ids: vec!["F-2".into(), "F-3".into()],
            reason: "Independent".into(),
        }));
        let error = check_item_conflict(&existing, &duplicate_cluster).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn merge_outcomes_validate_indices_and_decisions() {
        let valid = r#"{"decision":"merge","clusterIndices":[0],"sourceFindingIds":["a","b"],"findingPath":"merged.json"}"#;
        assert!(matches!(
            serde_json::from_str::<MergeOutcome>(valid).unwrap(),
            MergeOutcome::Merge(_)
        ));
        for invalid in [
            r#"{"decision":"merge","clusterIndices":[],"sourceFindingIds":["a","b"],"findingPath":"merged.json"}"#,
            r#"{"decision":"merge","clusterIndices":[0,0],"sourceFindingIds":["a","b"],"findingPath":"merged.json"}"#,
            r#"{"decision":"merge","clusterIndices":[0],"sourceFindingIds":["a"," "],"findingPath":"merged.json"}"#,
            r#"{"decision":"merge","clusterIndices":[0],"sourceFindingIds":["a","b"],"findingPath":" "}"#,
            r#"{"decision":"keep-separate","clusterIndices":[0],"findingIds":["a","b"],"reason":" "}"#,
            r#"{"decision":"keep-separate","clusterIndices":[0],"findingIds":["a","b"],"reason":"Distinct","extra":true}"#,
            r#"{"decision":"keep-separate","clusterIndices":[0],"findingIds":["a"],"reason":"Distinct"}"#,
            r#"{"decision":"keep-separate","clusterIndices":[0],"findingIds":["a","a"],"reason":"Distinct"}"#,
            r#"{"decision":"keep-separate","clusterIndices":[0,1],"findingIds":["a","b"],"reason":"Distinct"}"#,
        ] {
            let value = serde_json::from_str(invalid).unwrap();
            assert!(
                super::parse_item(PlanKind::MergePlan, value).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn merge_outcome_conflicts_follow_source_and_cluster_ownership() {
        let first = PlanItem::MergeOutcome(MergeOutcome::Merge(Merge {
            cluster_indices: vec![0],
            source_finding_ids: vec!["a".into(), "b".into()],
            finding_path: "first.json".into(),
        }));
        let split = PlanItem::MergeOutcome(MergeOutcome::Merge(Merge {
            cluster_indices: vec![0],
            source_finding_ids: vec!["c".into(), "d".into()],
            finding_path: "second.json".into(),
        }));
        let reconciled = PlanItem::MergeOutcome(MergeOutcome::Merge(Merge {
            cluster_indices: vec![0, 1],
            source_finding_ids: vec!["c".into(), "e".into()],
            finding_path: "third.json".into(),
        }));
        let separate = PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(KeepSeparate {
            cluster_indices: vec![0],
            finding_ids: vec!["a".into(), "b".into()],
            reason: "Distinct".into(),
        }));
        check_item_conflict(&first, &split).unwrap();
        check_item_conflict(&first, &reconciled).unwrap();
        check_item_conflict(&first, &separate).unwrap_err();
        check_item_conflict(&separate, &first).unwrap_err();
        check_item_conflict(&separate, &separate).unwrap_err();

        let compatible_separate =
            PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(KeepSeparate {
                cluster_indices: vec![1],
                finding_ids: vec!["a".into(), "f".into()],
                reason: "Partially independent".into(),
            }));
        check_item_conflict(&first, &compatible_separate).unwrap();
        let conflicting_separate =
            PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(KeepSeparate {
                cluster_indices: vec![1],
                finding_ids: vec!["a".into(), "b".into()],
                reason: "Conflicts with merge".into(),
            }));
        check_item_conflict(&first, &conflicting_separate).unwrap_err();
    }

    /// Builds the BOM-marked forms accepted by the shared PowerShell reader.
    fn encoded(text: &str) -> Vec<Vec<u8>> {
        let mut utf8 = vec![0xef, 0xbb, 0xbf];
        utf8.extend_from_slice(text.as_bytes());
        let mut utf16_le = vec![0xff, 0xfe];
        let mut utf16_be = vec![0xfe, 0xff];
        for word in text.encode_utf16() {
            utf16_le.extend_from_slice(&word.to_le_bytes());
            utf16_be.extend_from_slice(&word.to_be_bytes());
        }
        let mut utf32_le = vec![0xff, 0xfe, 0x00, 0x00];
        let mut utf32_be = vec![0x00, 0x00, 0xfe, 0xff];
        for character in text.chars() {
            utf32_le.extend_from_slice(&u32::from(character).to_le_bytes());
            utf32_be.extend_from_slice(&u32::from(character).to_be_bytes());
        }
        vec![utf8, utf16_le, utf16_be, utf32_le, utf32_be]
    }

    #[test]
    fn decision_plans_accept_unicode_boms_without_losing_duplicate_checks() {
        let valid =
            r#"{"schemaVersion":1,"decisions":[{"findingId":"F-😀","decision":"approved"}]}"#;
        let duplicate = r#"{"schemaVersion":1,"decisions":[{"findingId":"a","FindingId":"b","decision":"approved"}]}"#;
        for bytes in encoded(valid) {
            let plan = parse_plan(PlanKind::Decisions, &bytes).unwrap();
            assert!(
                matches!(plan.items(), [PlanItem::Decision(item)] if item.finding_id == "F-😀")
            );
        }
        for bytes in encoded(duplicate) {
            parse_plan(PlanKind::Decisions, &bytes).unwrap_err();
        }
    }

    /// Structured workflow records reject malformed text bytes instead of
    /// applying the replacement decoding used for imported prose.
    #[test]
    fn structured_json_rejects_malformed_unicode_without_replacement() {
        let encoded = encoded(r#"{"text":"Z"}"#);
        let replacements: [(&[u8], &[u8]); 5] = [
            (b"Z", &[0xff]),
            (&[b'Z', 0], &[0x00, 0xd8]),
            (&[0, b'Z'], &[0xd8, 0x00]),
            (&[b'Z', 0, 0, 0], &[0x00, 0xd8, 0, 0]),
            (&[0, 0, 0, b'Z'], &[0, 0, 0xd8, 0x00]),
        ];
        for (mut bytes, (needle, replacement)) in encoded.into_iter().zip(replacements) {
            let offset = bytes
                .windows(needle.len())
                .position(|part| part == needle)
                .unwrap();
            bytes
                .get_mut(offset..offset + needle.len())
                .unwrap()
                .copy_from_slice(replacement);
            let error = parse_json(&bytes).unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::InvalidInput
            );
        }
        for bytes in [
            b"{\"text\":\"\xff\"}".to_vec(),
            vec![0xff, 0xfe, 0x7b],
            vec![0xfe, 0xff, 0x7b],
            vec![0xff, 0xfe, 0, 0, 0x7b],
            vec![0, 0, 0xfe, 0xff, 0x7b],
        ] {
            let error = parse_json(&bytes).unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn plan_parsing_moves_valid_items_and_rejects_invalid_envelopes() {
        let plan = parse_plan(
            PlanKind::Updates,
            br#"{"schemaVersion":1,"updates":[{"findingId":"a","findingPath":"a.json"},{"findingId":"b","findingPath":"b.json"}]}"#,
        )
        .unwrap();
        assert!(matches!(
            plan.items(),
            [PlanItem::Update(first), PlanItem::Update(second)]
                if first.finding_id == "a" && second.finding_id == "b"
        ));

        for invalid in [
            "[]",
            r#"{"schemaVersion":2,"updates":[]}"#,
            r#"{"schemaVersion":1,"updates":null}"#,
            r#"{"schemaVersion":1,"removals":[]}"#,
            r#"{"schemaVersion":1,"updates":[],"extra":true}"#,
            r#"{"schemaVersion":1,"updates":[],"updates":[]}"#,
            r#"{"schemaVersion":1,"updates":[],"Updates":[]}"#,
            r#"{"schemaVersion":1,"updates":[{"findingId":"a","findingId":"b","findingPath":"a.json"}]}"#,
            r#"{"schemaVersion":1,"updates":[{"findingId":"a","FindingId":"b","findingPath":"a.json"}]}"#,
            r#"{"schemaVersion":1,"updates":[{"findingId":"a","findingPath":"a.json","extra":true}]}"#,
        ] {
            assert!(
                parse_plan(PlanKind::Updates, invalid.as_bytes()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn merge_plans_require_version_two_outcomes() {
        let valid =
            br#"{"schemaVersion":2,"outcomes":[{"decision":"keep-separate","clusterIndices":[0],"findingIds":["a","b"],"reason":"Distinct"}]}"#;
        _ = parse_plan(PlanKind::MergePlan, valid).unwrap();
        for invalid in [
            br#"{"schemaVersion":1,"outcomes":[]}"#.as_slice(),
            br#"{"schemaVersion":1,"groups":[]}"#.as_slice(),
            br#"{"schemaVersion":2,"groups":[]}"#.as_slice(),
        ] {
            _ = parse_plan(PlanKind::MergePlan, invalid).unwrap_err();
        }
    }

    #[test]
    fn merge_cluster_indices_accept_only_portable_integral_json_numbers() {
        for (text, expected) in [
            ("-0", 0),
            ("-0.0", 0),
            ("-0e0", 0),
            ("0e999999999999999999999", 0),
            ("0", 0),
            ("0.0", 0),
            ("0e0", 0),
            ("0.00000000001e11", 1),
            ("0.00100e4", 10),
            ("1e1", 10),
            ("0.04294967295e11", 4_294_967_295),
            ("4294967295", 4_294_967_295),
        ] {
            let item = format!(
                r#"{{"decision":"merge","clusterIndices":[{text}],"sourceFindingIds":["a","b"],"findingPath":"merged.json"}}"#
            );
            let outcome = super::parse_item_bytes(PlanKind::MergePlan, item.as_bytes())
                .unwrap_or_else(|error| panic!("{text}: {error}"));
            assert!(matches!(
                outcome,
                PlanItem::MergeOutcome(MergeOutcome::Merge(Merge {
                    cluster_indices,
                    ..
                })) if cluster_indices == [expected]
            ));
        }

        for text in [
            "4294967296",
            "0.5",
            "-1",
            "-1.0",
            "1e-1",
            "1.00000000000000000001",
            "-1e-999",
            "4294967295.00000001",
            "\"0\"",
            r#"{"$serde_json::private::Number":"0"}"#,
        ] {
            let item = format!(
                r#"{{"decision":"merge","clusterIndices":[{text}],"sourceFindingIds":["a","b"],"findingPath":"merged.json"}}"#
            );
            let result = super::parse_item_bytes(PlanKind::MergePlan, item.as_bytes());
            assert!(result.is_err(), "{text}");
        }

        let rounded = br#"{"schemaVersion":2,"outcomes":[{"decision":"merge","clusterIndices":[4294967295.00000001],"sourceFindingIds":["a","b"],"findingPath":"merged.json"}]}"#;
        _ = parse_plan(PlanKind::MergePlan, rounded).unwrap_err();
    }
}
