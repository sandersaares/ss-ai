//! Typed authoring and validation for finding workflow plans.

use std::any::type_name;
use std::collections::HashSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use ss_ai_review_context::decode_workflow_text;
use ss_ai_runtime::{Clock, FileTransaction, caused_by, fail, read_bytes};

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
    pub cluster_indices: Vec<usize>,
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

/// Refuses explicit null for optional strings, which the schema does not allow.
fn present_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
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
    let StrictValue(value) = serde_json::from_str(&text)
        .map_err(|error| caused_by("invalidInput", "Invalid JSON", error))?;
    Ok(value)
}

/// Enforces the same schema for every input and output boundary.
pub(crate) fn parse_item(kind: PlanKind, value: Value) -> Result<PlanItem, AppError> {
    let invalid = |error| caused_by("invalidInput", "Invalid workflow item", error);
    let item = match kind {
        PlanKind::MergeCandidates => {
            PlanItem::Cluster(serde_json::from_value(value).map_err(invalid)?)
        }
        PlanKind::MergePlan => {
            PlanItem::MergeOutcome(serde_json::from_value(value).map_err(invalid)?)
        }
        PlanKind::Updates => PlanItem::Update(serde_json::from_value(value).map_err(invalid)?),
        PlanKind::Removals => PlanItem::Removal(serde_json::from_value(value).map_err(invalid)?),
        PlanKind::Decisions => PlanItem::Decision(serde_json::from_value(value).map_err(invalid)?),
    };
    validate_item(&item)?;
    Ok(item)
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
            valid_cluster_indices(&item.cluster_indices) && text(&item.reason)
        }
        PlanItem::Update(item) => text(&item.finding_id) && text(&item.finding_path),
        PlanItem::Removal(item) => text(&item.finding_id) && text(&item.reason),
        PlanItem::Decision(item) => text(&item.finding_id),
    };
    if valid {
        Ok(())
    } else {
        Err(fail("invalidInput", "Invalid workflow item values"))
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
    .map_err(|error| caused_by("invalidInput", "Cannot serialize workflow item", error).into())
}

/// Reads and validates a named workflow plan.
///
/// # Errors
///
/// Returns an error for missing, malformed, or incompatible input.
pub fn read(kind: PlanKind, path: &Path, clock: &dyn Clock) -> Result<Plan, AppError> {
    let bytes =
        read_bytes(path, clock)?.ok_or_else(|| fail("invalidInput", "Workflow plan is missing"))?;
    parse_plan(kind, &bytes)
}

/// Parses the required versioned envelope before accepting its typed entries.
fn parse_plan(kind: PlanKind, bytes: &[u8]) -> Result<Plan, AppError> {
    let mut value = parse_json(bytes)?;
    let value = value
        .as_object_mut()
        .ok_or_else(|| fail("invalidInput", "Workflow plan must be an object"))?;
    if value.len() != 2
        || value.get("schemaVersion") != Some(&Value::from(kind.schema_version()))
        || !value.get(kind.field()).is_some_and(Value::is_array)
    {
        return Err(fail("invalidInput", "Invalid workflow plan envelope"));
    }
    let Some(Value::Array(items)) = value.remove(kind.field()) else {
        return Err(fail("invalidInput", "Missing workflow list"));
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
        return Err(fail("invalidInput", "Workflow plan already exists"));
    }
    write_plan(
        &transaction,
        &Plan {
            kind,
            items: Vec::new(),
        },
    )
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
    let bytes = read_bytes(draft_path, clock)?
        .ok_or_else(|| fail("invalidInput", "Workflow item is missing"))?;
    let value = parse_json(&bytes)?;
    let mut item = parse_item(kind, value)?;
    let base = draft_path
        .parent()
        .ok_or_else(|| fail("invalidInput", "Draft path requires a parent"))?;
    match &mut item {
        PlanItem::MergeOutcome(MergeOutcome::Merge(merge)) => {
            merge.finding_path = absolute_path(base, &merge.finding_path)?;
        }
        PlanItem::Update(update) => {
            update.finding_path = absolute_path(base, &update.finding_path)?;
        }
        _ => {}
    }
    let transaction = FileTransaction::open(path, clock)?;
    let bytes = transaction
        .read_bytes()?
        .ok_or_else(|| fail("invalidInput", "Workflow plan is missing"))?;
    let mut plan = parse_plan(kind, &bytes)?;
    if replace_index.is_some_and(|index| index >= plan.items.len()) {
        return Err(fail(
            "invalidInput",
            "Replacement index is outside the plan",
        ));
    }
    for (index, existing) in plan.items.iter().enumerate() {
        if Some(index) == replace_index {
            continue;
        }
        if replace_index.is_none() && existing == &item {
            return Ok(());
        }
        check_item_conflict(existing, &item)?;
    }
    if let Some(index) = replace_index {
        let slot = plan
            .items
            .get_mut(index)
            .ok_or_else(|| fail("invalidInput", "Replacement index is outside the plan"))?;
        *slot = item;
    } else {
        plan.items.push(item);
    }
    write_plan(&transaction, &plan)
}

/// Distinguishes conflicting plan entries from other validation failures.
fn check_item_conflict(existing: &PlanItem, item: &PlanItem) -> Result<(), AppError> {
    let conflict = match (existing, item) {
        (
            PlanItem::MergeOutcome(MergeOutcome::Merge(existing)),
            PlanItem::MergeOutcome(MergeOutcome::Merge(item)),
        ) => existing
            .source_finding_ids
            .iter()
            .any(|id| item.source_finding_ids.contains(id)),
        (
            PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(existing)),
            PlanItem::MergeOutcome(item),
        )
        | (
            PlanItem::MergeOutcome(item),
            PlanItem::MergeOutcome(MergeOutcome::KeepSeparate(existing)),
        ) => {
            let item_indices = match item {
                MergeOutcome::Merge(item) => &item.cluster_indices,
                MergeOutcome::KeepSeparate(item) => &item.cluster_indices,
            };
            existing
                .cluster_indices
                .iter()
                .any(|index| item_indices.contains(index))
        }
        (PlanItem::Update(a), PlanItem::Update(b)) => a.finding_id == b.finding_id,
        (PlanItem::Removal(a), PlanItem::Removal(b)) => a.finding_id == b.finding_id,
        (PlanItem::Decision(a), PlanItem::Decision(b)) => a.finding_id == b.finding_id,
        _ => false,
    };
    if conflict {
        return Err(ConflictingPlanItem::caused_by(
            fail(
                "invalidInput",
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
    let absolute = std::path::absolute(absolute)
        .map_err(|error| caused_by("io", "Cannot resolve finding path", error))?;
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
    clean
        .into_os_string()
        .into_string()
        .map_err(|_path| fail("invalidInput", "Finding path is not Unicode"))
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
    let bytes = serde_json::to_vec(&Value::Object(object))
        .map_err(|error| caused_by("invalidInput", "Cannot serialize workflow plan", error))?;
    transaction.write_bytes(&bytes)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use ss_ai_runtime::classification;

    use super::{
        ConflictingPlanItem, KeepSeparate, Merge, MergeOutcome, PlanItem, PlanKind,
        check_item_conflict, parse_json, parse_plan,
    };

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
        assert_eq!(classification(&error), "invalidInput");
        assert!(error.find_source::<ConflictingPlanItem>().is_some());
        check_item_conflict(&existing, &distinct).unwrap();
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
            r#"{"decision":"keep-separate","clusterIndices":[0],"reason":" "}"#,
            r#"{"decision":"keep-separate","clusterIndices":[0],"reason":"Distinct","extra":true}"#,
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
            reason: "Distinct".into(),
        }));
        check_item_conflict(&first, &split).unwrap();
        check_item_conflict(&first, &reconciled).unwrap();
        check_item_conflict(&first, &separate).unwrap_err();
        check_item_conflict(&separate, &first).unwrap_err();
        check_item_conflict(&separate, &separate).unwrap_err();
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
            assert_eq!(classification(&error), "invalidInput");
        }
        for bytes in [
            b"{\"text\":\"\xff\"}".to_vec(),
            vec![0xff, 0xfe, 0x7b],
            vec![0xfe, 0xff, 0x7b],
            vec![0xff, 0xfe, 0, 0, 0x7b],
            vec![0, 0, 0xfe, 0xff, 0x7b],
        ] {
            let error = parse_json(&bytes).unwrap_err();
            assert_eq!(classification(&error), "invalidInput");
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
            br#"{"schemaVersion":2,"outcomes":[{"decision":"keep-separate","clusterIndices":[0],"reason":"Distinct"}]}"#;
        _ = parse_plan(PlanKind::MergePlan, valid).unwrap();
        for invalid in [
            br#"{"schemaVersion":1,"outcomes":[]}"#.as_slice(),
            br#"{"schemaVersion":1,"groups":[]}"#.as_slice(),
            br#"{"schemaVersion":2,"groups":[]}"#.as_slice(),
        ] {
            _ = parse_plan(PlanKind::MergePlan, invalid).unwrap_err();
        }
    }
}
