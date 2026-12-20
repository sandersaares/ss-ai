//! Self-contained browser rendering for immutable completed audit reports.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use ohno::AppError;
use serde::Serialize;
use serde_json::{Value, from_str, json, to_string, to_value};
use ss_ai_runtime::{Clock, caused_by, fail};

use crate::model::{
    AuditSummary, ClarificationGroupOverlay, ClarificationGroupOverlayInput, REPORT_SCHEMA_VERSION,
    valid_clarification_group_id,
};
use crate::scan::digest;
use crate::state::{
    LoadedState, output_path, output_path_text, reject_input_alias, source_text, write_bytes,
};

/// Replaced once with JSON that cannot terminate its containing script element.
const DATA_MARKER: &str = "__SS_AI_TEST_AUDIT_DATA__";
/// Keeps the complete presentation implementation reviewable as one web asset.
const TEMPLATE: &str = include_str!("viewer.html");
/// Extracts one complete embedded data record without a checkout dependency.
const DATA_START: &str = r#"<script id="audit-data" type="application/json">"#;
const DATA_END: &str = "</script>";
/// Bounds static re-render input to a practical self-contained report size.
const MAX_VIEWER_BYTES: u64 = 64 * 1024 * 1024;
/// Keeps optional grouping metadata far below the complete-viewer ceiling.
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
    let retained_paths = loaded
        .inventory
        .tests
        .iter()
        .map(|test| test.path.as_str())
        .chain(
            loaded
                .inventory
                .assertions
                .iter()
                .map(|assertion| assertion.path.as_str()),
        )
        .collect::<BTreeSet<_>>();
    let files = loaded
        .inventory
        .files
        .iter()
        .filter(|file| {
            include_viewer_file(&file.path, &loaded.inventory.scope_paths, &retained_paths)
        })
        .map(|file| {
            let source = source_text(&loaded.inventory, &file.path)?;
            viewer_file(
                &file.path,
                &file.language,
                &file.sha256,
                source.into_bytes(),
            )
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
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot resolve existing viewer '{}'", input_path.display()),
            error,
        )
    })?;
    let metadata = fs::metadata(&input)?;
    if !metadata.is_file() || metadata.len() > MAX_VIEWER_BYTES {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Viewer input must be a regular file within the bounded 64 MiB report size",
        ));
    }
    let output = output_path(output_file)?;
    let mut inputs = vec![input.as_path()];
    if let Some(grouping_path) = grouping_path {
        inputs.push(grouping_path);
    }
    reject_input_alias(&output, &inputs)?;
    let html = fs::read_to_string(&input)?;
    let mut data = embedded_data(&html)?;
    let summary = data.get("summary").ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer data is missing its summary record",
        )
    })?;
    if data.get("schemaVersion") != Some(&Value::from(1))
        || summary.get("schemaVersion") != Some(&Value::from(REPORT_SCHEMA_VERSION))
        || data
            .get("details")
            .and_then(|details| details.get("schemaVersion"))
            != Some(&Value::from(REPORT_SCHEMA_VERSION))
        || !data.get("files").is_some_and(Value::is_array)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!(
                "Existing viewer data is not from the compatible schema-{REPORT_SCHEMA_VERSION} report contract"
            ),
        ));
    }
    let audit_id = summary
        .get("auditId")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer summary is missing auditId",
            )
        })?
        .to_owned();
    let snapshot_sha256 = summary
        .get("snapshotSha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer summary is missing snapshotSha256",
            )
        })?
        .to_owned();
    let details = data.get("details").ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer data is missing details",
        )
    })?;
    if let Some(path) = grouping_path {
        let overlay = read_clarification_group_overlay(path, &audit_id, &snapshot_sha256, details)?;
        if let Some(object) = data.as_object_mut() {
            object.insert("clarificationGroupOverlay".to_owned(), to_value(overlay)?);
        }
    }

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

/// Reads, bounds, and validates one explicit overlay for eligible viewer rows.
fn read_clarification_group_overlay(
    path: &Path,
    audit_id: &str,
    snapshot_sha256: &str,
    details: &Value,
) -> Result<ClarificationGroupOverlay, AppError> {
    let metadata = fs::metadata(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot inspect clarification grouping '{}'", path.display()),
            error,
        )
    })?;
    if !metadata.is_file() || metadata.len() > MAX_GROUPING_OVERLAY_BYTES {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Clarification grouping must be a regular file within the bounded 1 MiB input size",
        ));
    }
    let input: ClarificationGroupOverlayInput =
        from_str(&fs::read_to_string(path)?).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Cannot parse clarification grouping '{}'", path.display()),
                error,
            )
        })?;
    let overlay = ClarificationGroupOverlay {
        schema_version: 1,
        audit_id: audit_id.to_owned(),
        snapshot_sha256: snapshot_sha256.to_owned(),
        groups: input.groups,
    };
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
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Clarification grouping does not match the selected audit and snapshot",
        ));
    }
    if overlay.groups.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Clarification grouping must contain at least one group",
        ));
    }
    let trace = details
        .get("assertionTrace")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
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
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Clarification group identity, question, and rationale must be nonblank",
            ));
        }
        if !valid_clarification_group_id(&group.id) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Clarification group '{}' has an invalid stable identity",
                    group.id
                ),
            ));
        }
        if !group_ids.insert(group.id.as_str()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Clarification group '{}' is repeated", group.id),
            ));
        }
        if group.assertion_ids.len() < 2 {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Clarification group '{}' must contain at least two assertion IDs",
                    group.id
                ),
            ));
        }
        for assertion_id in &group.assertion_ids {
            if !members.insert(assertion_id.as_str()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Assertion '{assertion_id}' appears in more than one clarification group"
                    ),
                ));
            }
            let (review_reason, has_audited_group) = rows
                .get(assertion_id.as_str())
                .copied()
                .ok_or_else(|| fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Clarification group '{}' references unknown assertion or a row without reviewReason: {}",
                        group.id, assertion_id
                    ),
                ))?;
            let review_reason = review_reason.ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Clarification group '{}' references assertion '{}' without reviewReason",
                        group.id, assertion_id
                    ),
                )
            })?;
            if has_audited_group {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    format!(
                        "Clarification group '{}' overlaps assertion '{}' that already carries audited grouping; omit the overlay for that member",
                        group.id, assertion_id
                    ),
                ));
            }
            if !review_reason.starts_with("Documentation clarification:") {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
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
    let (prefix, suffix) = TEMPLATE.split_once(DATA_MARKER).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "HTML report template has no data marker",
        )
    })?;
    let mut output = String::with_capacity(TEMPLATE.len().saturating_add(data.len()));
    output.push_str(prefix);
    let mut unchanged_start = 0;
    for (offset, character) in data.char_indices() {
        let replacement = match character {
            '&' => "\\u0026",
            '<' => "\\u003c",
            '>' => "\\u003e",
            '\u{2028}' => "\\u2028",
            '\u{2029}' => "\\u2029",
            _ => continue,
        };
        output.push_str(
            data.get(unchanged_start..offset)
                .expect("char_indices offsets are valid UTF-8 boundaries"),
        );
        output.push_str(replacement);
        unchanged_start = offset.saturating_add(character.len_utf8());
    }
    output.push_str(
        data.get(unchanged_start..)
            .expect("the final char_indices offset is a valid UTF-8 boundary"),
    );
    output.push_str(suffix);
    Ok(output)
}

/// Extracts the exact inert JSON payload from a previously published viewer.
fn embedded_data(html: &str) -> Result<Value, AppError> {
    let (_, after_start) = html.split_once(DATA_START).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Viewer does not contain the expected audit-data script",
        )
    })?;
    let (payload, _) = after_start.split_once(DATA_END).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Viewer audit-data script is not terminated",
        )
    })?;
    from_str(payload).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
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
            ss_ai_runtime::ErrorKind::StaleState,
            format!("Audited source changed while rendering the HTML report: {path}"),
        ));
    }
    let source = String::from_utf8(bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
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
    scope.is_empty()
        || scope == "."
        || path == scope
        || path
            .strip_prefix(scope)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

/// Includes scoped files and retained helper/test owners outside explicit scopes.
fn include_viewer_file(path: &str, scopes: &[String], retained: &BTreeSet<&str>) -> bool {
    retained.contains(path) || scopes.iter().any(|scope| path_is_in_scope(path, scope))
}

#[cfg(test)]
mod tests {
    use super::{
        embedded_data, include_viewer_file, path_is_in_scope, read_clarification_group_overlay,
        render_data, rerender_viewer, validate_clarification_group_overlay, viewer_file,
    };
    use crate::model::{ClarificationGroupOverlay, ClarificationGroupOverlayRow};
    use serde_json::json;
    use ss_ai_runtime::{SystemClock, classification};
    use std::collections::BTreeSet;
    use std::fs;

    #[test]
    fn rejects_source_bytes_that_do_not_match_the_inventory_hash() {
        let _error = viewer_file(
            "src/lib.rs",
            "rust",
            "0000000000000000000000000000000000000000000000000000000000000000",
            b"changed source".to_vec(),
        )
        .err()
        .unwrap();
    }

    #[test]
    fn normalized_root_scopes_select_all_repository_relative_paths() {
        assert!(path_is_in_scope("src/lib.rs", "."));
        assert!(path_is_in_scope("src/lib.rs", ""));
        assert!(path_is_in_scope("README.md", ""));
        assert!(!path_is_in_scope("src-other/lib.rs", "src"));
        assert!(path_is_in_scope("src/lib.rs", "src"));
        let retained = BTreeSet::from(["src/helpers.rs"]);
        assert!(include_viewer_file(
            "src/helpers.rs",
            &["tests".to_owned()],
            &retained
        ));
    }

    #[test]
    fn rerender_round_trips_only_the_embedded_report_payload() {
        let data = json!({
            "schemaVersion": 1,
            "summary": {"schemaVersion": 10, "auditId": "audit"},
            "details": {"schemaVersion": 10},
            "files": []
        });
        let html = render_data(&data.to_string()).unwrap();
        assert_eq!(embedded_data(&html).unwrap(), data);
    }

    #[test]
    fn rerender_rejects_incompatible_viewer_schema() {
        let directory = tempfile::tempdir().unwrap();
        let input = directory.path().join("input.html");
        let output = directory.path().join("output.html");
        let data = json!({
            "schemaVersion": 2,
            "summary": {"schemaVersion": 10},
            "details": {"schemaVersion": 10},
            "files": []
        });
        fs::write(&input, render_data(&data.to_string()).unwrap()).unwrap();

        let error = rerender_viewer(&input, &output, None, &SystemClock::default()).unwrap_err();

        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
        assert!(!output.exists());
    }

    #[test]
    fn viewer_rendering_escapes_script_terminators_and_line_separators() {
        let data = json!({"value": "<&>\u{2028}\u{2029}"});
        let html = render_data(&data.to_string()).unwrap();
        assert!(html.contains(r"\u003c\u0026\u003e\u2028\u2029"));
        assert_eq!(embedded_data(&html).unwrap(), data);
        assert!(html.contains("renderConsistencyDiagnostics"));
        assert!(html.contains("details.consistencyDiagnostics"));
    }

    #[test]
    fn group_overlay_requires_exact_audit_members_and_requests() {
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

        let _error = validate_clarification_group_overlay(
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
    }

    #[test]
    fn group_overlay_rejects_identity_that_does_not_start_with_alphanumeric() {
        let details = json!({
            "assertionTrace": [
                {
                    "assertion": {"id": "A000001"},
                    "classification": {
                        "reviewReason": "Documentation clarification: First?"
                    }
                },
                {
                    "assertion": {"id": "A000002"},
                    "classification": {
                        "reviewReason": "Documentation clarification: Second?"
                    }
                }
            ]
        });
        let overlay = ClarificationGroupOverlay {
            schema_version: 1,
            audit_id: "audit".to_owned(),
            snapshot_sha256: "snapshot".to_owned(),
            groups: vec![ClarificationGroupOverlayRow {
                id: "_shared-policy".to_owned(),
                question: "Which policy applies?".to_owned(),
                rationale: "One answer governs both requests.".to_owned(),
                assertion_ids: vec!["A000001".to_owned(), "A000002".to_owned()],
            }],
        };
        let _error = validate_clarification_group_overlay(overlay, "audit", "snapshot", &details)
            .unwrap_err();
    }

    #[test]
    fn group_overlay_reader_stamps_audit_identity_on_slim_input() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("grouping.json");
        fs::write(
            &path,
            json!({
                "groups": [{
                    "id": "shared-policy",
                    "question": "Which policy applies?",
                    "rationale": "One answer governs both requests.",
                    "assertionIds": ["A000001", "A000002"]
                }]
            })
            .to_string(),
        )
        .unwrap();
        let details = json!({
            "assertionTrace": [
                {
                    "assertion": {"id": "A000001"},
                    "classification": {
                        "reviewReason": "Documentation clarification: First?"
                    }
                },
                {
                    "assertion": {"id": "A000002"},
                    "classification": {
                        "reviewReason": "Documentation clarification: Second?"
                    }
                }
            ]
        });

        let overlay =
            read_clarification_group_overlay(&path, "audit", "snapshot", &details).unwrap();

        assert_eq!(overlay.schema_version, 1);
        assert_eq!(overlay.audit_id, "audit");
        assert_eq!(overlay.snapshot_sha256, "snapshot");
    }

    #[test]
    fn group_overlay_rejects_small_and_duplicate_assertion_sets() {
        let directory = tempfile::tempdir().unwrap();
        let details = json!({
            "assertionTrace": [
                {
                    "assertion": {"id": "A000001"},
                    "classification": {
                        "reviewReason": "Documentation clarification: First?"
                    }
                },
                {
                    "assertion": {"id": "A000002"},
                    "classification": {
                        "reviewReason": "Documentation clarification: Second?"
                    }
                }
            ]
        });
        for (index, assertion_ids) in [json!([]), json!(["A000001"]), json!(["A000001", "A000001"])]
            .into_iter()
            .enumerate()
        {
            let path = directory.path().join(format!("invalid-{index}.json"));
            fs::write(
                &path,
                json!({
                    "groups": [{
                        "id": format!("shared-policy-{index}"),
                        "question": "Which policy applies?",
                        "rationale": "One decision governs the assertions.",
                        "assertionIds": assertion_ids
                    }]
                })
                .to_string(),
            )
            .unwrap();
            drop(
                read_clarification_group_overlay(&path, "audit", "snapshot", &details).unwrap_err(),
            );
        }
    }
}
