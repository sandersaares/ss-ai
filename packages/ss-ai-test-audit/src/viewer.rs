//! Self-contained browser rendering for immutable completed audit reports.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use ohno::AppError;
use serde::Serialize;
use serde_json::{Value, from_str, from_value, json, to_string, to_value};
use ss_ai_runtime::{Clock, caused_by, fail};

use crate::model::{
    AuditSummary, ClarificationGroupOverlay, REPORT_SCHEMA_VERSION, RUBRIC_VERSION,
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
    validate_viewer_payload(&data, summary, details)?;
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
                from_value(value.clone()).map_err(|error| {
                    let error: AppError = caused_by(
                        ss_ai_runtime::ErrorKind::InvalidState,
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
        object.insert("clarificationGroupOverlay".to_owned(), to_value(overlay)?);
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

/// Validates every report record that the browser reads from the embedded payload.
fn validate_viewer_payload(data: &Value, summary: &Value, details: &Value) -> Result<(), AppError> {
    let status = summary
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer summary is missing status",
            )
        })?;
    let next_action = summary
        .get("nextAction")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer summary is missing nextAction",
            )
        })?;
    if !matches!(status, "complete" | "reviewRequired")
        || !matches!(
            next_action,
            "complete" | "reviewCounterexamples" | "reinitialize"
        )
        || (status == "complete") != (next_action == "complete")
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer summary has an invalid completion state",
        ));
    }
    require_object_field(summary, "finalResponseAllowed", Value::is_boolean)?;
    if summary.get("finalResponseAllowed").and_then(Value::as_bool) != Some(status == "complete") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer summary final-response permission contradicts its status",
        ));
    }
    for field in [
        "auditId",
        "toolVersion",
        "rubricVersion",
        "repositoryRevision",
        "repositoryRoot",
    ] {
        require_object_field(summary, field, Value::is_string)?;
    }
    for field in [
        "snapshotSha256",
        "contentSha256",
        "indexSha256",
        "contractProfileSha256",
        "judgmentJournalSha256",
    ] {
        require_object_field(summary, field, is_sha256)?;
    }
    if summary.get("toolVersion").and_then(Value::as_str) != Some(env!("CARGO_PKG_VERSION")) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer tool version does not match the running utility",
        ));
    }
    if summary.get("rubricVersion").and_then(Value::as_str) != Some(RUBRIC_VERSION) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer rubric version does not match the running utility",
        ));
    }
    require_object_field(summary, "scopePaths", Value::is_array)?;
    require_object_field(summary, "testCount", Value::is_u64)?;
    require_object_field(summary, "assertionCount", Value::is_u64)?;
    require_object_field(summary, "classificationCounts", Value::is_object)?;
    require_object_field(summary, "testPerspectiveCounts", Value::is_object)?;
    for field in [
        "clarificationRequestCount",
        "clarificationGroupCount",
        "undecidableReviewCount",
    ] {
        require_object_field(summary, field, Value::is_u64)?;
    }
    for field in [
        "auditId",
        "toolVersion",
        "rubricVersion",
        "repositoryRevision",
        "repositoryRoot",
    ] {
        require_object_field(details, field, Value::is_string)?;
    }
    for field in [
        "snapshotSha256",
        "contentSha256",
        "indexSha256",
        "contractProfileSha256",
        "judgmentJournalSha256",
    ] {
        require_object_field(details, field, is_sha256)?;
    }
    require_object_field(details, "scopePaths", Value::is_array)?;
    require_object_field(details, "assertionTrace", Value::is_array)?;
    require_object_field(details, "testInventory", Value::is_array)?;
    require_object_field(details, "diagnostics", Value::is_array)?;
    require_object_field(details, "corrections", Value::is_array)?;
    require_object_field(details, "consistencyDiagnostics", Value::is_array)?;
    require_object_field(details, "semanticReview", |value| {
        value.is_null() || value.is_object()
    })?;
    for field in [
        "auditId",
        "snapshotSha256",
        "contentSha256",
        "indexSha256",
        "toolVersion",
        "rubricVersion",
        "contractProfileSha256",
        "judgmentJournalSha256",
        "repositoryRevision",
        "repositoryRoot",
        "scopePaths",
    ] {
        if summary.get(field) != details.get(field) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Existing viewer summary and details disagree on {field}"),
            ));
        }
    }
    let trace = details
        .get("assertionTrace")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer assertionTrace is not an array",
            )
        })?;
    if u64::try_from(trace.len()).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer trace is too large",
            error,
        )
    })? != summary
        .get("assertionCount")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer assertionCount is invalid",
            )
        })?
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer assertionTrace length does not match assertionCount",
        ));
    }
    for row in trace {
        validate_viewer_trace_row(row)?;
    }
    let tests = details
        .get("testInventory")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer testInventory is invalid",
            )
        })?;
    if u64::try_from(tests.len()).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer test inventory is too large",
            error,
        )
    })? != summary
        .get("testCount")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer testCount is invalid",
            )
        })?
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer testInventory length does not match testCount",
        ));
    }
    for test in tests {
        validate_viewer_test_row(test)?;
    }
    let files = data.get("files").and_then(Value::as_array).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer files record is invalid",
        )
    })?;
    for file in files {
        validate_viewer_source_row(file)?;
    }
    Ok(())
}

/// Validates one assertion and classification pair consumed by the browser.
fn validate_viewer_trace_row(row: &Value) -> Result<(), AppError> {
    let assertion = row
        .get("assertion")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer trace row is missing assertion",
            )
        })?;
    let classification = row
        .get("classification")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer trace row is missing classification",
            )
        })?;
    for field in ["id", "path", "expression"] {
        require_map_field(assertion, field, Value::is_string)?;
    }
    require_map_field(assertion, "line", Value::is_u64)?;
    require_map_field(assertion, "endLine", Value::is_u64)?;
    require_map_field(assertion, "fileSha256", is_sha256)?;
    require_map_field(classification, "assertionId", Value::is_string)?;
    require_map_field(classification, "actualOutcome", Value::is_string)?;
    let perspectives = require_map_field(classification, "testPerspectives", Value::is_array)?
        .as_array()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer testPerspectives record is invalid",
            )
        })?;
    for perspective in perspectives {
        let perspective = perspective.as_object().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer test perspective is not an object",
            )
        })?;
        for field in ["testId", "subjectScopeId", "perspective"] {
            require_map_field(perspective, field, |value| {
                value.as_str().is_some_and(|text| !text.is_empty())
            })?;
        }
        if !matches!(
            perspective.get("perspective").and_then(Value::as_str),
            Some("internal" | "external" | "unresolved")
        ) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer test perspective is unknown",
            ));
        }
    }
    let labels = require_map_field(classification, "labels", |value| {
        value.as_array().is_some_and(|labels| !labels.is_empty())
    })?
    .as_array()
    .ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer labels record is invalid",
        )
    })?;
    for label in labels {
        validate_viewer_label(label)?;
    }
    let has_implicit = labels.iter().any(|label| {
        label.as_object().is_some_and(|object| {
            object.get("classification").and_then(Value::as_str) == Some("Implicit")
                || object.get("evidenceStatus").and_then(Value::as_str) == Some("Ambiguous")
        })
    });
    match classification.get("reviewReason") {
        None | Some(Value::Null) => {
            if has_implicit {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Existing viewer Implicit trace row is missing a clarification reviewReason",
                ));
            }
        }
        Some(Value::String(reason)) => {
            if !crate::model::is_valid_review_reason(reason) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Existing viewer trace row has an invalid reviewReason prefix",
                ));
            }
            if has_implicit && !crate::model::is_clarification_request_reason(reason) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Existing viewer Implicit trace row requires a clarification or undecidable reviewReason",
                ));
            }
        }
        Some(_) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer trace row reviewReason must be a string or null",
            ));
        }
    }
    if assertion.get("id") != classification.get("assertionId") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer trace assertion and classification identities differ",
        ));
    }
    Ok(())
}

/// Validates one semantic label and every evidence range consumed by the browser.
fn validate_viewer_label(label: &Value) -> Result<(), AppError> {
    let label = label.as_object().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer label is not an object",
        )
    })?;
    for field in ["classification", "observedFact", "rationale"] {
        require_map_field(label, field, |value| {
            value.as_str().is_some_and(|text| !text.is_empty())
        })?;
    }
    let citations = require_map_field(label, "citations", Value::is_array)?
        .as_array()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer citations record is invalid",
            )
        })?;
    for citation in citations {
        validate_viewer_citation(citation)?;
    }
    Ok(())
}

/// Validates one nested citation without trusting the browser to reject malformed evidence.
fn validate_viewer_citation(citation: &Value) -> Result<(), AppError> {
    let citation = citation.as_object().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer citation is not an object",
        )
    })?;
    for field in ["path", "sourceRole", "excerpt"] {
        require_map_field(citation, field, |value| {
            value.as_str().is_some_and(|text| !text.is_empty())
        })?;
    }
    require_map_field(citation, "owner", Value::is_string)?;
    let line = require_map_field(citation, "line", |value| {
        value.as_u64().is_some_and(|line| line > 0)
    })?
    .as_u64()
    .expect("the positive line validator established a u64");
    let end_line = require_map_field(citation, "endLine", |value| {
        value.as_u64().is_some_and(|line| line > 0)
    })?
    .as_u64()
    .expect("the positive end-line validator established a u64");
    if line > end_line {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer citation line range is reversed",
        ));
    }
    if let Some(authority_rule_id) = citation.get("authorityRuleId")
        && !authority_rule_id.is_null()
        && !authority_rule_id
            .as_str()
            .is_some_and(|rule| !rule.is_empty())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer citation authorityRuleId is invalid",
        ));
    }
    Ok(())
}

/// Validates one test-inventory record consumed by the browser.
fn validate_viewer_test_row(test: &Value) -> Result<(), AppError> {
    let test = test.as_object().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer test row is not an object",
        )
    })?;
    for field in ["id", "name", "path"] {
        require_map_field(test, field, Value::is_string)?;
    }
    require_map_field(test, "line", Value::is_u64)?;
    require_map_field(test, "endLine", Value::is_u64)?;
    require_map_field(test, "directAssertionIds", Value::is_array)?;
    require_map_field(test, "sharedAssertionIds", Value::is_array)?;
    Ok(())
}

/// Validates one embedded source record and binds its bytes to the stored hash.
fn validate_viewer_source_row(file: &Value) -> Result<(), AppError> {
    let file = file.as_object().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer source row is not an object",
        )
    })?;
    let path = require_map_field(file, "path", Value::is_string)?
        .as_str()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer source path is invalid",
            )
        })?;
    require_map_field(file, "language", Value::is_string)?;
    let sha256 = require_map_field(file, "sha256", is_sha256)?
        .as_str()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer source hash is invalid",
            )
        })?;
    let source = require_map_field(file, "source", Value::is_string)?
        .as_str()
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Existing viewer source text is invalid",
            )
        })?;
    if path.is_empty() || digest(source.as_bytes()) != sha256 {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Existing viewer source '{path}' does not match its embedded hash"),
        ));
    }
    Ok(())
}

/// Requires one typed field without trusting indexable JSON access.
fn require_object_field<'a>(
    value: &'a Value,
    field: &str,
    valid: impl FnOnce(&Value) -> bool,
) -> Result<&'a Value, AppError> {
    let object = value.as_object().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Existing viewer record is not an object",
        )
    })?;
    require_map_field(object, field, valid)
}

/// Requires one exact field shape in an already selected JSON object.
fn require_map_field<'a>(
    value: &'a serde_json::Map<String, Value>,
    field: &str,
    valid: impl FnOnce(&Value) -> bool,
) -> Result<&'a Value, AppError> {
    let field_value = value.get(field).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Existing viewer record is missing {field}"),
        )
    })?;
    if !valid(field_value) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Existing viewer field {field} has an invalid type or value"),
        ));
    }
    Ok(field_value)
}

/// Recognizes a lowercase SHA-256 identity used by persisted report records.
fn is_sha256(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Reads, bounds, and validates one explicit overlay for eligible viewer rows.
fn load_clarification_group_overlay(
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
    let overlay = from_str(&fs::read_to_string(path)?).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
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
        embedded_data, include_viewer_file, path_is_in_scope, render_data,
        validate_clarification_group_overlay, validate_viewer_payload, viewer_file,
    };
    use crate::model::{
        ClarificationGroupOverlay, ClarificationGroupOverlayRow, REPORT_SCHEMA_VERSION,
        RUBRIC_VERSION,
    };
    use serde_json::json;
    use std::collections::BTreeSet;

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
        let data = serde_json::json!({
            "schemaVersion": 1,
            "summary": {"schemaVersion": 7, "auditId": "audit"},
            "details": {"schemaVersion": 7},
            "files": []
        });
        let html = render_data(&data.to_string()).unwrap();
        assert_eq!(embedded_data(&html).unwrap(), data);
    }

    #[test]
    fn viewer_rendering_escapes_script_terminators_and_line_separators() {
        let data = json!({"value": "<&>\u{2028}\u{2029}"});
        let html = render_data(&data.to_string()).unwrap();
        assert!(html.contains(r"\u003c\u0026\u003e\u2028\u2029"));
        assert_eq!(embedded_data(&html).unwrap(), data);
    }

    #[test]
    fn rerender_rejects_viewers_from_other_running_versions() {
        for field in ["toolVersion", "rubricVersion"] {
            let mut data = complete_viewer_payload();
            data.get_mut("summary")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(field.to_owned(), json!("incompatible"));
            data.get_mut("details")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(field.to_owned(), json!("incompatible"));
            let error = validate_viewer_payload(
                &data,
                data.get("summary").unwrap(),
                data.get("details").unwrap(),
            )
            .unwrap_err();
            assert!(error.to_string().contains("does not match the running"));
        }
    }

    #[test]
    fn rerender_validates_every_nested_viewer_citation() {
        let mut data = complete_viewer_payload();
        data.pointer_mut("/details/assertionTrace/0/classification/labels/0/citations/0")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("line");
        let error = validate_viewer_payload(
            &data,
            data.get("summary").unwrap(),
            data.get("details").unwrap(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("missing line"));
    }

    #[test]
    fn rerender_validates_review_reason_on_viewer_trace_rows() {
        // An Implicit row missing reviewReason or using Documentation alignment: must be rejected.
        let mut data = complete_viewer_payload();
        data.pointer_mut("/details/assertionTrace/0/classification/labels/0/classification")
            .unwrap()
            .clone_from(&json!("Implicit"));
        let error = validate_viewer_payload(
            &data,
            data.get("summary").unwrap(),
            data.get("details").unwrap(),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("missing a clarification reviewReason")
        );

        data.pointer_mut("/details/assertionTrace/0/classification")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(
                "reviewReason".to_owned(),
                json!("Documentation alignment: Wording note only."),
            );
        let error = validate_viewer_payload(
            &data,
            data.get("summary").unwrap(),
            data.get("details").unwrap(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("clarification or undecidable"));

        data.pointer_mut("/details/assertionTrace/0/classification")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(
                "reviewReason".to_owned(),
                json!("Documentation clarification: Should readiness be guaranteed?"),
            );
        validate_viewer_payload(
            &data,
            data.get("summary").unwrap(),
            data.get("details").unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn rerender_accepts_structural_reports_awaiting_semantic_review() {
        let mut data = complete_viewer_payload();
        let summary = data.get_mut("summary").unwrap();
        summary["status"] = json!("reviewRequired");
        summary["nextAction"] = json!("reviewCounterexamples");
        summary["finalResponseAllowed"] = json!(false);
        validate_viewer_payload(
            &data,
            data.get("summary").unwrap(),
            data.get("details").unwrap(),
        )
        .unwrap();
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
        let error = validate_clarification_group_overlay(overlay, "audit", "snapshot", &details)
            .unwrap_err();
        assert!(error.to_string().contains("invalid stable identity"));
    }

    #[test]
    fn rerender_rejects_incomplete_embedded_report_records() {
        let summary = json!({
            "schemaVersion": REPORT_SCHEMA_VERSION,
            "status": "complete",
            "nextAction": "complete",
            "finalResponseAllowed": true,
            "auditId": "audit",
            "snapshotSha256": "a".repeat(64),
            "contentSha256": "b".repeat(64),
            "indexSha256": "c".repeat(64),
            "toolVersion": "0.1.0",
            "rubricVersion": RUBRIC_VERSION,
            "contractProfileSha256": "d".repeat(64),
            "judgmentJournalSha256": "e".repeat(64),
            "repositoryRevision": "revision",
            "repositoryRoot": "repository",
            "scopePaths": [],
            "testCount": 0,
            "assertionCount": 0,
            "classificationCounts": {},
            "testPerspectiveCounts": {},
            "clarificationRequestCount": 0,
            "clarificationGroupCount": 0,
            "undecidableReviewCount": 0
        });
        let details = json!({"schemaVersion": REPORT_SCHEMA_VERSION});
        let data = json!({
            "schemaVersion": 1,
            "summary": summary,
            "details": details,
            "files": []
        });
        let error = validate_viewer_payload(
            &data,
            data.get("summary").unwrap(),
            data.get("details").unwrap(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("auditId"));
    }

    #[test]
    fn rerender_validates_required_clarification_summary_counts() {
        // Schema-8 summaries require nonnegative integer clarification counts.
        for field in [
            "clarificationRequestCount",
            "clarificationGroupCount",
            "undecidableReviewCount",
        ] {
            let mut missing = complete_viewer_payload();
            missing
                .get_mut("summary")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(field);
            let error = validate_viewer_payload(
                &missing,
                missing.get("summary").unwrap(),
                missing.get("details").unwrap(),
            )
            .unwrap_err();
            assert!(error.to_string().contains(field), "{field}: {error}");

            for invalid in [json!(-1), json!("0"), json!(1.5), json!(null)] {
                let mut malformed = complete_viewer_payload();
                malformed
                    .get_mut("summary")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(field.to_owned(), invalid.clone());
                let error = validate_viewer_payload(
                    &malformed,
                    malformed.get("summary").unwrap(),
                    malformed.get("details").unwrap(),
                )
                .unwrap_err();
                assert!(
                    error.to_string().contains(field),
                    "{field}={invalid}: {error}"
                );
            }
        }
    }

    /// Builds the smallest complete viewer record for native payload validation.
    fn complete_viewer_payload() -> serde_json::Value {
        let identity = json!({
            "schemaVersion": REPORT_SCHEMA_VERSION,
            "status": "complete",
            "nextAction": "complete",
            "finalResponseAllowed": true,
            "auditId": "audit",
            "snapshotSha256": "a".repeat(64),
            "contentSha256": "b".repeat(64),
            "indexSha256": "c".repeat(64),
            "toolVersion": env!("CARGO_PKG_VERSION"),
            "rubricVersion": RUBRIC_VERSION,
            "contractProfileSha256": "d".repeat(64),
            "judgmentJournalSha256": "e".repeat(64),
            "repositoryRevision": "revision",
            "repositoryRoot": "repository",
            "scopePaths": [],
            "testCount": 0,
            "assertionCount": 1,
            "classificationCounts": {},
            "testPerspectiveCounts": {},
            "clarificationRequestCount": 0,
            "clarificationGroupCount": 0,
            "undecidableReviewCount": 0
        });
        let details = json!({
            "schemaVersion": REPORT_SCHEMA_VERSION,
            "auditId": "audit",
            "snapshotSha256": "a".repeat(64),
            "contentSha256": "b".repeat(64),
            "indexSha256": "c".repeat(64),
            "toolVersion": env!("CARGO_PKG_VERSION"),
            "rubricVersion": RUBRIC_VERSION,
            "contractProfileSha256": "d".repeat(64),
            "judgmentJournalSha256": "e".repeat(64),
            "repositoryRevision": "revision",
            "repositoryRoot": "repository",
            "scopePaths": [],
            "assertionTrace": [{
                "assertion": {
                    "id": "A000001",
                    "path": "src/lib.rs",
                    "expression": "assert!(ready())",
                    "line": 1,
                    "endLine": 1,
                    "fileSha256": "e".repeat(64)
                },
                "classification": {
                    "assertionId": "A000001",
                    "actualOutcome": "ready",
                    "labels": [{
                        "classification": "Documented",
                        "observedFact": "The readiness result is checked.",
                        "rationale": "The documentation requires readiness.",
                        "citations": [{
                            "path": "docs/api.md",
                            "line": 1,
                            "endLine": 1,
                            "owner": "readiness",
                            "sourceRole": "markdownDocumentation",
                            "excerpt": "Readiness is reported."
                        }]
                    }],
                    "testPerspectives": []
                }
            }],
            "testInventory": [],
            "diagnostics": [],
            "corrections": [],
            "consistencyDiagnostics": [],
            "semanticReview": null
        });
        json!({
            "schemaVersion": 1,
            "summary": identity,
            "details": details,
            "files": []
        })
    }
}
