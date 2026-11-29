//! Self-contained browser rendering for immutable completed audit reports.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use ohno::AppError;
use serde::Serialize;
use serde_json::{Value, from_str, json, to_string};
use ss_ai_runtime::{Clock, caused_by, fail};

use crate::model::{AuditSummary, ClarificationGroupOverlay};
use crate::scan::digest;
use crate::state::{LoadedState, output_path, output_path_text, reject_input_alias, write_bytes};

/// Replaced once with JSON that cannot terminate its containing script element.
const DATA_MARKER: &str = "__SS_AI_TEST_AUDIT_DATA__";
/// Keeps the complete presentation implementation reviewable as one web asset.
const TEMPLATE: &str = include_str!("viewer.html");
/// Extracts one complete embedded data record without a checkout dependency.
const DATA_START: &str = r#"<script id="audit-data" type="application/json">"#;
const DATA_END: &str = "</script>";
/// Bounds static re-render input to a practical self-contained report size.
const MAX_VIEWER_BYTES: u64 = 64 * 1024 * 1024;
/// Keeps legacy grouping metadata far below the complete-viewer ceiling.
const MAX_GROUPING_OVERLAY_BYTES: u64 = 1024 * 1024;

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
            viewer_file(&file.path, &file.language, &file.sha256, bytes)
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    let data = to_string(&ViewerData {
        schema_version: 1,
        summary,
        details,
        files,
    })?;
    render_data(&data)
}

/// Re-renders an existing compatible viewer using the same embedded audit data.
pub fn rerender_viewer(
    input_path: &Path,
    output_file: &Path,
    grouping_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let input = fs::canonicalize(input_path).map_err(|error| {
        caused_by(
            "invalidInput",
            format!("Cannot resolve existing viewer '{}'", input_path.display()),
            error,
        )
    })?;
    let metadata = fs::metadata(&input)?;
    if !metadata.is_file() || metadata.len() > MAX_VIEWER_BYTES {
        return Err(fail(
            "invalidInput",
            "Viewer input must be a regular file within the bounded 64 MiB report size",
        ));
    }
    let html = fs::read_to_string(&input)?;
    let mut data = embedded_data(&html)?;
    let summary = data.get("summary").ok_or_else(|| {
        fail(
            "invalidState",
            "Existing viewer data is missing its summary record",
        )
    })?;
    if data.get("schemaVersion") != Some(&Value::from(1))
        || summary.get("schemaVersion") != Some(&Value::from(4))
        || data
            .get("details")
            .and_then(|details| details.get("schemaVersion"))
            != Some(&Value::from(4))
        || !data.get("files").is_some_and(Value::is_array)
    {
        return Err(fail(
            "invalidState",
            "Existing viewer data is not from the compatible schema-4 report contract",
        ));
    }
    let audit_id = summary
        .get("auditId")
        .and_then(Value::as_str)
        .ok_or_else(|| fail("invalidState", "Existing viewer summary is missing auditId"))?
        .to_owned();
    let snapshot_sha256 = summary
        .get("snapshotSha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                "invalidState",
                "Existing viewer summary is missing snapshotSha256",
            )
        })?
        .to_owned();
    let details = data
        .get("details")
        .ok_or_else(|| fail("invalidState", "Existing viewer data is missing details"))?;
    let overlay = match grouping_path {
        Some(path) => Some(load_clarification_group_overlay(
            path,
            &audit_id,
            &snapshot_sha256,
            details,
        )?),
        None => data
            .get("clarificationGroupOverlay")
            .map(|value| {
                serde_json::from_value(value.clone()).map_err(|error| {
                    let error: AppError = caused_by(
                        "invalidState",
                        "Existing viewer clarification group overlay is invalid",
                        error,
                    )
                    .into();
                    error
                })
            })
            .transpose()?
            .map(|overlay| {
                validate_clarification_group_overlay(overlay, &audit_id, &snapshot_sha256, details)
            })
            .transpose()?,
    };
    if let Some(overlay) = overlay
        && let Some(object) = data.as_object_mut()
    {
        object.insert(
            "clarificationGroupOverlay".to_owned(),
            serde_json::to_value(overlay)?,
        );
    }
    let output = output_path(output_file)?;
    reject_input_alias(&output, &[&input])?;
    let refreshed = render_data(&to_string(&data)?)?;
    write_bytes(&output, refreshed.as_bytes(), clock)?;
    Ok(json!({
        "schemaVersion": 1,
        "inputViewerPath": output_path_text(&input)?,
        "viewerPath": output_path_text(&output)?,
        "auditId": audit_id,
        "snapshotSha256": snapshot_sha256
    })
    .to_string())
}

/// Reads, bounds, and validates one explicit grouping overlay for a legacy viewer.
fn load_clarification_group_overlay(
    path: &Path,
    audit_id: &str,
    snapshot_sha256: &str,
    details: &Value,
) -> Result<ClarificationGroupOverlay, AppError> {
    let metadata = fs::metadata(path).map_err(|error| {
        caused_by(
            "invalidInput",
            format!("Cannot inspect clarification grouping '{}'", path.display()),
            error,
        )
    })?;
    if !metadata.is_file() || metadata.len() > MAX_GROUPING_OVERLAY_BYTES {
        return Err(fail(
            "invalidInput",
            "Clarification grouping must be a regular file within the bounded 1 MiB input size",
        ));
    }
    let overlay = from_str(&fs::read_to_string(path)?).map_err(|error| {
        caused_by(
            "invalidInput",
            format!("Cannot parse clarification grouping '{}'", path.display()),
            error,
        )
    })?;
    validate_clarification_group_overlay(overlay, audit_id, snapshot_sha256, details)
}

/// Binds overlay members to this exact completed audit and its original requests.
fn validate_clarification_group_overlay(
    overlay: ClarificationGroupOverlay,
    audit_id: &str,
    snapshot_sha256: &str,
    details: &Value,
) -> Result<ClarificationGroupOverlay, AppError> {
    if overlay.schema_version != 1
        || overlay.audit_id != audit_id
        || overlay.snapshot_sha256 != snapshot_sha256
    {
        return Err(fail(
            "invalidInput",
            "Clarification grouping does not match the selected audit and snapshot",
        ));
    }
    if overlay.groups.is_empty() {
        return Err(fail(
            "invalidInput",
            "Clarification grouping must contain at least one group",
        ));
    }
    let trace = details
        .get("assertionTrace")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                "invalidState",
                "Existing viewer details lack assertionTrace",
            )
        })?;
    let rows = trace
        .iter()
        .filter_map(|row| {
            let id = row
                .get("assertion")
                .and_then(|assertion| assertion.get("id"))
                .and_then(Value::as_str)?;
            let classification = row.get("classification")?;
            let review_reason = classification.get("reviewReason").and_then(Value::as_str);
            let has_audited_group = classification
                .get("clarificationGroup")
                .is_some_and(|value| !value.is_null());
            Some((id, (review_reason, has_audited_group)))
        })
        .collect::<BTreeMap<_, _>>();
    let mut group_ids = BTreeSet::new();
    let mut members = BTreeSet::new();
    for group in &overlay.groups {
        if group.id.trim().is_empty()
            || group.question.trim().is_empty()
            || group.rationale.trim().is_empty()
        {
            return Err(fail(
                "invalidInput",
                "Clarification group identity, question, and rationale must be nonblank",
            ));
        }
        if group.id.len() > 64
            || !group
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(fail(
                "invalidInput",
                format!(
                    "Clarification group '{}' has an invalid stable identity",
                    group.id
                ),
            ));
        }
        if !group_ids.insert(group.id.as_str()) {
            return Err(fail(
                "invalidInput",
                format!("Clarification group '{}' is repeated", group.id),
            ));
        }
        if group.assertion_ids.len() < 2 {
            return Err(fail(
                "invalidInput",
                format!(
                    "Clarification group '{}' must contain at least two assertion IDs",
                    group.id
                ),
            ));
        }
        for assertion_id in &group.assertion_ids {
            if !members.insert(assertion_id.as_str()) {
                return Err(fail(
                    "invalidInput",
                    format!(
                        "Assertion '{assertion_id}' appears in more than one clarification group"
                    ),
                ));
            }
            let (review_reason, has_audited_group) = rows
                .get(assertion_id.as_str())
                .copied()
                .ok_or_else(|| fail(
                    "invalidInput",
                    format!(
                        "Clarification group '{}' references unknown assertion or a row without reviewReason: {}",
                        group.id, assertion_id
                    ),
                ))?;
            let review_reason = review_reason.ok_or_else(|| {
                fail(
                    "invalidInput",
                    format!(
                        "Clarification group '{}' references assertion '{}' without reviewReason",
                        group.id, assertion_id
                    ),
                )
            })?;
            if has_audited_group {
                return Err(fail(
                    "invalidInput",
                    format!(
                        "Clarification group '{}' overlaps assertion '{}' that already carries audited grouping; omit the overlay for that member",
                        group.id, assertion_id
                    ),
                ));
            }
            if !review_reason.starts_with("Documentation clarification:") {
                return Err(fail(
                    "invalidInput",
                    format!(
                        "Clarification group '{}' can include only Documentation clarification rows; assertion '{}' is not one",
                        group.id, assertion_id
                    ),
                ));
            }
        }
    }
    Ok(overlay)
}

/// Injects one validated JSON payload into the current self-contained template.
fn render_data(data: &str) -> Result<String, AppError> {
    if !TEMPLATE.contains(DATA_MARKER) {
        return Err(fail(
            "invalidState",
            "HTML report template has no data marker",
        ));
    }
    Ok(TEMPLATE.replacen(DATA_MARKER, &safe_script_data(data), 1))
}

/// Extracts the exact inert JSON payload from a previously published viewer.
fn embedded_data(html: &str) -> Result<Value, AppError> {
    let (_, after_start) = html.split_once(DATA_START).ok_or_else(|| {
        fail(
            "invalidInput",
            "Viewer does not contain the expected audit-data script",
        )
    })?;
    let (payload, _) = after_start
        .split_once(DATA_END)
        .ok_or_else(|| fail("invalidInput", "Viewer audit-data script is not terminated"))?;
    from_str(payload).map_err(|error| {
        caused_by(
            "invalidInput",
            "Viewer audit-data script is not valid JSON",
            error,
        )
        .into()
    })
}

/// Binds the exact bytes read during rendering to the persisted file snapshot.
fn viewer_file(
    path: &str,
    language: &str,
    expected_sha256: &str,
    bytes: Vec<u8>,
) -> Result<ViewerFile, AppError> {
    if digest(&bytes) != expected_sha256 {
        return Err(fail(
            "staleState",
            format!("Audited source changed while rendering the HTML report: {path}"),
        ));
    }
    let source = String::from_utf8(bytes).map_err(|error| {
        caused_by(
            "invalidState",
            format!("Audited source is not valid UTF-8 for the HTML report: {path}"),
            error,
        )
    })?;
    Ok(ViewerFile {
        path: path.to_owned(),
        language: language.to_owned(),
        sha256: expected_sha256.to_owned(),
        source,
    })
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

#[cfg(test)]
mod tests {
    use super::{embedded_data, render_data, validate_clarification_group_overlay, viewer_file};
    use crate::model::{ClarificationGroupOverlay, ClarificationGroupOverlayRow};
    use serde_json::json;

    #[test]
    fn rejects_source_bytes_that_do_not_match_the_inventory_hash() {
        let error = viewer_file(
            "src/lib.rs",
            "rust",
            "0000000000000000000000000000000000000000000000000000000000000000",
            b"changed source".to_vec(),
        )
        .err()
        .unwrap();

        assert!(error.to_string().contains("changed while rendering"));
        assert!(error.to_string().contains("src/lib.rs"));
    }

    #[test]
    fn rerender_round_trips_only_the_embedded_report_payload() {
        let data = serde_json::json!({
            "schemaVersion": 1,
            "summary": {"schemaVersion": 4, "auditId": "audit"},
            "details": {"schemaVersion": 4},
            "files": []
        });
        let html = render_data(&data.to_string()).unwrap();
        assert_eq!(embedded_data(&html).unwrap(), data);
    }

    #[test]
    fn legacy_group_overlay_requires_exact_audit_members_and_requests() {
        let details = json!({
            "assertionTrace": [
                {
                    "assertion": {"id": "A000001"},
                    "classification": {
                        "reviewReason": "Documentation clarification: Should sockets fail?"
                    }
                },
                {
                    "assertion": {"id": "A000002"},
                    "classification": {
                        "reviewReason": "Documentation clarification: Should socket read errors propagate?"
                    }
                }
            ]
        });
        let overlay = ClarificationGroupOverlay {
            schema_version: 1,
            audit_id: "audit".to_owned(),
            snapshot_sha256: "snapshot".to_owned(),
            groups: vec![ClarificationGroupOverlayRow {
                id: "socket-read-policy".to_owned(),
                question: "Should socket reads fail?".to_owned(),
                rationale: "The same public failure policy governs both socket cases.".to_owned(),
                assertion_ids: vec!["A000001".to_owned(), "A000002".to_owned()],
            }],
        };
        validate_clarification_group_overlay(overlay, "audit", "snapshot", &details).unwrap();

        let error = validate_clarification_group_overlay(
            ClarificationGroupOverlay {
                schema_version: 1,
                audit_id: "other".to_owned(),
                snapshot_sha256: "snapshot".to_owned(),
                groups: vec![ClarificationGroupOverlayRow {
                    id: "wrong-audit".to_owned(),
                    question: "Wrong audit".to_owned(),
                    rationale: "Must not bind.".to_owned(),
                    assertion_ids: vec!["A000001".to_owned(), "A000002".to_owned()],
                }],
            },
            "audit",
            "snapshot",
            &details,
        )
        .unwrap_err();
        assert!(error.to_string().contains("does not match"));
    }
}
