//! Minimal read-only projections of persisted review workflow records.

use std::fs;
use std::path::Path;

use ohno::AppError;
use serde::Deserialize;
use ss_ai_runtime::{ErrorKind, fail};

use crate::selection::SELECTION_SCHEMA_VERSION;

/// Identifies the target currently bound to a persisted selection cycle.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SelectionCycleTargetRead {
    /// Browser URL of the selected pull request.
    pub web_url: String,
    /// Provider pull-request identifier.
    pub pull_request_id: u32,
}

/// Identifies the provider claim attached to a persisted selection cycle.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SelectionCycleClaimRead {
    /// Provider comment identifier, absent before claim creation completes.
    pub id: Option<String>,
}

/// Explains one persisted selection decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SelectionCycleDiagnosticRead {
    /// Candidate pull-request identifier.
    pub pull_request_id: u32,
    /// Stable selection decision reason.
    pub reason: String,
}

/// Exposes only the fields graders need from a confirmed selection cycle.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SelectionCycleRead {
    /// Schema version of the persisted selection journal.
    pub schema_version: u32,
    /// Current persisted cycle lifecycle status.
    pub status: String,
    /// Currently bound pull-request target.
    pub target: Option<SelectionCycleTargetRead>,
    /// Current claim evidence.
    pub claim: Option<SelectionCycleClaimRead>,
    /// Ordered decision evidence recorded by the cycle.
    pub diagnostics: Vec<SelectionCycleDiagnosticRead>,
    /// Session that owns the persisted cycle.
    pub session_id: String,
    /// Repository scope fixed for the cycle.
    pub repository_url: String,
    /// Canonical persisted state path.
    pub state_path: String,
}

/// Reads one selection journal without exposing its internal mutation API.
pub fn read_confirmed_cycle(path: &Path) -> Result<SelectionCycleRead, AppError> {
    let record: SelectionCycleRead = serde_json::from_slice(&fs::read(path)?)?;
    if record.schema_version != SELECTION_SCHEMA_VERSION {
        return Err(fail(
            ErrorKind::InvalidState,
            format!(
                "Unsupported selection cycle schema {}",
                record.schema_version
            ),
        ));
    }
    Ok(record)
}
