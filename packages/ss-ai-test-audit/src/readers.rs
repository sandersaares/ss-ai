//! Minimal read-only projections of persisted test-audit records.

use std::fs;
use std::path::Path;

use ohno::AppError;
use serde::Deserialize;

/// Identifies one immutable test-audit checkpoint.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AuditCheckpointRead {
    /// Persisted checkpoint schema version.
    pub schema_version: u32,
    /// Stable audit identity.
    pub audit_id: String,
    /// Digest binding the immutable inventory snapshot.
    pub snapshot_sha256: String,
    /// Digest binding the normalized source content.
    pub content_sha256: String,
    /// Digest binding the evidence index.
    pub index_sha256: String,
}

/// Identifies one accepted semantic classification without exposing nested labels.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AuditClassificationRead {
    /// Stable assertion identity.
    pub assertion_id: String,
    /// Agent-observed outcome.
    pub actual_outcome: String,
}

/// Describes the persisted accepted-classification journal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AuditClassificationsRead {
    /// Persisted classification schema version.
    pub schema_version: u32,
    /// Stable audit identity.
    pub audit_id: String,
    /// Digest binding the accepted classification journal to the inventory.
    pub snapshot_sha256: String,
    /// Minimal accepted classification projections.
    pub classifications: Vec<AuditClassificationRead>,
}

/// Describes one committed report pointer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AuditReportLatestRead {
    /// Report publication schema version.
    pub schema_version: u32,
    /// Immutable generation number.
    pub generation: usize,
    /// Generation directory relative to the reports directory.
    pub directory: String,
    /// Digest of the complete generation manifest.
    pub manifest_sha256: String,
}

/// Describes one complete immutable report manifest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AuditReportManifestRead {
    /// Report publication schema version.
    pub schema_version: u32,
    /// Immutable generation number.
    pub generation: usize,
    /// Whether all expected report artifacts were validated.
    pub complete: bool,
}

/// Exposes the final report fields relevant to evaluation outcomes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AuditReportSummaryRead {
    /// Report summary schema version.
    pub schema_version: u32,
    /// Persisted completion status.
    pub status: String,
    /// Next workflow action.
    pub next_action: String,
    /// Whether the final assistant response is authorized.
    pub final_response_allowed: bool,
    /// Stable audit identity.
    pub audit_id: String,
    /// Number of classified assertions.
    pub assertion_count: usize,
    /// Number of inventoried tests.
    pub test_count: usize,
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, AppError> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// Reads the immutable audit checkpoint at `path`.
pub fn read_audit_checkpoint(path: &Path) -> Result<AuditCheckpointRead, AppError> {
    read_json(path)
}

/// Reads the accepted classification journal at `path`.
pub fn read_audit_classifications(path: &Path) -> Result<AuditClassificationsRead, AppError> {
    read_json(path)
}

/// Reads the committed report pointer at `path`.
pub fn read_report_latest(path: &Path) -> Result<AuditReportLatestRead, AppError> {
    read_json(path)
}

/// Reads the immutable report manifest at `path`.
pub fn read_report_manifest(path: &Path) -> Result<AuditReportManifestRead, AppError> {
    read_json(path)
}

/// Reads the canonical machine-readable summary at `path`.
pub fn read_report_summary(path: &Path) -> Result<AuditReportSummaryRead, AppError> {
    read_json(path)
}
