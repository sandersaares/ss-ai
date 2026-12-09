//! Validated classification-journal trust boundary.

use ohno::AppError;
use ss_ai_runtime::fail;

use crate::model::{AuditState, Classification, ClassificationJournal, IndexEntry, Inventory};
use crate::state::{require_audit_version, validate_journal};

/// Retains only journals checked against the exact inventory and evidence index.
pub(crate) struct ValidatedJournal(pub(super) ClassificationJournal);

impl ValidatedJournal {
    /// Validates persisted rows before any command uses their accepted judgments.
    pub(crate) fn from_persisted(
        journal: ClassificationJournal,
        state: &AuditState,
        inventory: &Inventory,
        index: &[IndexEntry],
    ) -> Result<Self, AppError> {
        require_audit_version(journal.schema_version, "classification journal")?;
        if journal.audit_id != state.audit_id {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification journal belongs to a different audit",
            ));
        }
        if journal.snapshot_sha256 != state.snapshot_sha256 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification journal does not match the snapshot digest",
            ));
        }
        if journal.content_sha256 != state.content_sha256
            || journal.index_sha256 != state.index_sha256
            || journal.tool_version != state.tool_version
            || journal.rubric_version != state.rubric_version
            || journal.contract_profile_sha256 != state.contract_profile_sha256
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Classification journal does not match the audit provenance",
            ));
        }
        validate_journal(inventory, &journal, index)?;
        Ok(Self(journal))
    }

    /// Exposes accepted judgments without allowing unchecked editing.
    pub(crate) fn rows(&self) -> &[Classification] {
        &self.0.classifications
    }

    /// Consumes the validated wrapper when replay owns the accepted rows.
    pub(crate) fn into_rows(self) -> Vec<Classification> {
        self.0.classifications
    }
}
