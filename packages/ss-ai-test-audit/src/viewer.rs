//! Self-contained browser rendering for immutable completed audit reports.

use std::fs;
use std::path::Path;

use ohno::AppError;
use serde::Serialize;
use serde_json::{Value, to_string};
use ss_ai_runtime::{caused_by, fail};

use crate::model::AuditSummary;
use crate::state::LoadedState;

/// Replaced once with JSON that cannot terminate its containing script element.
const DATA_MARKER: &str = "__SS_AI_TEST_AUDIT_DATA__";
/// Keeps the complete presentation implementation reviewable as one web asset.
const TEMPLATE: &str = include_str!("viewer.html");

/// Supplies immutable source bytes and report records to the browser renderer.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ViewerData<'a> {
    schema_version: u32,
    summary: &'a AuditSummary,
    details: &'a Value,
    files: Vec<ViewerFile>,
}

/// Retains one complete source file selected by the audited scope.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ViewerFile {
    path: String,
    language: String,
    sha256: String,
    source: String,
}

/// Renders the complete report without dependencies on a server or checkout.
pub(crate) fn render(
    loaded: &LoadedState,
    summary: &AuditSummary,
    details: &Value,
) -> Result<String, AppError> {
    let files = loaded
        .inventory
        .files
        .iter()
        .filter(|file| {
            loaded
                .inventory
                .scope_paths
                .iter()
                .any(|scope| path_is_in_scope(&file.path, scope))
        })
        .map(|file| {
            let absolute = Path::new(&loaded.inventory.repository_root).join(&file.path);
            let bytes = fs::read(&absolute).map_err(|error| {
                caused_by(
                    "staleState",
                    format!(
                        "Cannot read audited source for the HTML report: {}",
                        file.path
                    ),
                    error,
                )
            })?;
            let source = String::from_utf8(bytes).map_err(|error| {
                caused_by(
                    "invalidState",
                    format!(
                        "Audited source is not valid UTF-8 for the HTML report: {}",
                        file.path
                    ),
                    error,
                )
            })?;
            Ok(ViewerFile {
                path: file.path.clone(),
                language: file.language.clone(),
                sha256: file.sha256.clone(),
                source,
            })
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    let data = to_string(&ViewerData {
        schema_version: 1,
        summary,
        details,
        files,
    })?;
    if !TEMPLATE.contains(DATA_MARKER) {
        return Err(fail(
            "invalidState",
            "HTML report template has no data marker",
        ));
    }
    Ok(TEMPLATE.replacen(DATA_MARKER, &safe_script_data(&data), 1))
}

/// Treats a normalized file path as scoped only at a component boundary.
fn path_is_in_scope(path: &str, scope: &str) -> bool {
    scope == "."
        || path == scope
        || path
            .strip_prefix(scope)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

/// Prevents untrusted data from terminating the containing JSON script element.
fn safe_script_data(data: &str) -> String {
    data.replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}
