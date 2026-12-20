//! In-memory Draft 2020-12 schemas owned by the native test-audit workflow.

use std::collections::BTreeMap;

use schemars::schema_for;
use serde_json::Value;

use crate::assignment::AuditAssignment;
use crate::model::{
    AuditState, AuditSummary, Batch, ClarificationGroupOverlay, ClassificationBatch,
    ClassificationJournal, CompactSubmission, ContractProfile, Inventory, ModuleSummary, TraceRow,
};

/// Generates every top-level test-audit contract without writing generated files.
#[must_use]
pub fn generated_contract_schemas() -> BTreeMap<&'static str, Value> {
    [
        ("contracts-index", schema_for!(ContractProfile).to_value()),
        ("test-inventory", schema_for!(Inventory).to_value()),
        ("module-trace", schema_for!(TraceRow<'static>).to_value()),
        ("audit-summary", schema_for!(AuditSummary).to_value()),
        ("test-audit-session", schema_for!(AuditState).to_value()),
        ("trace-batch-output", schema_for!(Batch).to_value()),
        (
            "compactSubmission",
            schema_for!(CompactSubmission).to_value(),
        ),
        (
            "classificationBatch",
            schema_for!(ClassificationBatch).to_value(),
        ),
        (
            "classificationJournal",
            schema_for!(ClassificationJournal).to_value(),
        ),
        (
            "clarificationGroupOverlay",
            schema_for!(ClarificationGroupOverlay).to_value(),
        ),
        ("auditAssignment", schema_for!(AuditAssignment).to_value()),
        ("moduleSummary", schema_for!(ModuleSummary).to_value()),
    ]
    .into_iter()
    .collect()
}
