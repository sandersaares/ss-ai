//! Saved query identity, replay, and continuation transactions.
#![allow(
    clippy::indexing_slicing,
    reason = "Request and page shapes are validated before indexing their fields"
)]

use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf, absolute};

use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_runtime::{Clock, FileTransaction, caused_by, fail};

use crate::diagnostics::parse_json;
use crate::query::PAGE_SCHEMA_VERSION;
use crate::{
    document_hash, increment_diagnostic, normalize_options, powershell_json, query, read_capture,
    snapshot_id,
};

/// Selects how a saved request is read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SavedRequestAction {
    /// Read the first page or replay the last page.
    Replay,
    /// Advance from the last page.
    Next,
    /// Rebind the request to current captures and read the first page.
    Restart,
}

/// Keeps changed capture bindings distinguishable inside this crate.
#[ohno::error]
pub(crate) struct CaptureChanged;

/// Creates a saved query after validating selectors and their capture.
pub fn prepare(
    path: &Path,
    compare_path: Option<&Path>,
    request_path: &Path,
    diagnostics_path: &Path,
    options: &Value,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let diagnostics = full_path(diagnostics_path)?;
    if diagnostics == full_path(path)?
        || compare_path
            .map(full_path)
            .transpose()?
            .is_some_and(|path| path == diagnostics)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Diagnostics path must differ from capture paths",
        ));
    }
    prepare_inner(request_path, diagnostics_path, clock, |diagnostics_path| {
        new_request(path, compare_path, diagnostics_path, options, clock)
    })
}

/// Records a failure discovered while constructing the request's input.
pub fn prepare_failure(
    request_path: &Path,
    diagnostics_path: &Path,
    error: AppError,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    prepare_inner(request_path, diagnostics_path, clock, |_| Err(error))
}

/// Serializes setup attempts before creating or rejecting a request.
fn prepare_inner(
    request_path: &Path,
    diagnostics_path: &Path,
    clock: &dyn Clock,
    build: impl FnOnce(&Path) -> Result<Value, AppError>,
) -> Result<Value, AppError> {
    let request_path = full_path(request_path)?;
    let diagnostics_path = full_path(diagnostics_path)?;
    if request_path == diagnostics_path {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Request and diagnostics paths must differ",
        ));
    }
    increment_diagnostic(&diagnostics_path, "setupCalls", NonZeroU32::MIN, clock)?;
    let transaction = FileTransaction::open(&request_path, clock)?;
    if transaction.read_bytes()?.is_some() {
        increment_diagnostic(
            &diagnostics_path,
            "repeatedSetupCalls",
            NonZeroU32::MIN,
            clock,
        )?;
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Query request already exists",
        ));
    }
    let result = build(&diagnostics_path);
    let request = match result {
        Ok(request) => request,
        Err(error) => {
            increment_diagnostic(
                &diagnostics_path,
                "malformedQueryFailures",
                NonZeroU32::MIN,
                clock,
            )?;
            return Err(error);
        }
    };
    transaction.write_bytes(&serde_json::to_vec(&request)?)?;
    Ok(json!({
        "requestPath": path_string(&request_path)?,
        "requestId": request["requestId"],
        "snapshotId": request["snapshotId"]
    }))
}

/// Replays the last page, advances once, or restarts against current captures.
pub fn read_saved(
    request_path: &Path,
    action: SavedRequestAction,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let request_path = full_path(request_path)?;
    let transaction = FileTransaction::open_existing_parent(&request_path, clock)?;
    let bytes = transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Saved query request is missing",
        )
    })?;
    let mut request = parse_json(&bytes)?;
    if request.get("schemaVersion") != Some(&json!(1)) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported saved query request schema version",
        ));
    }
    // Reject an incompatible cached projection before a restart can replace the
    // request or another action can replay or advance it.
    if !request["lastPage"].is_null()
        && request["lastPage"]
            .get("schemaVersion")
            .and_then(Value::as_i64)
            != Some(PAGE_SCHEMA_VERSION)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unsupported saved query page schema version",
        ));
    }
    let path = PathBuf::from(required_string(&request, "path")?);
    let compare_path = optional_string(&request, "comparePath")?.map(PathBuf::from);
    let diagnostics_path = PathBuf::from(required_string(&request, "diagnosticsPath")?);
    let options = request["options"].clone();
    if action == SavedRequestAction::Restart {
        increment_diagnostic(&diagnostics_path, "cursorRestarts", NonZeroU32::MIN, clock)?;
        request = new_request(
            &path,
            compare_path.as_deref(),
            &diagnostics_path,
            &options,
            clock,
        )?;
    }
    let document = read_capture(&path, clock)?;
    let previous = compare_path
        .as_deref()
        .map(|path| read_capture(path, clock))
        .transpose()?;
    let snapshot = snapshot_id(&document)?;
    let baseline = previous.as_ref().map(snapshot_id).transpose()?;
    validate_capture_identity(&request, &snapshot, baseline.as_deref())?;
    let last_page = &request["lastPage"];
    let cursor = if last_page.is_null() {
        if action == SavedRequestAction::Next {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Read the first page before requesting Next",
            ));
        }
        None
    } else {
        if action != SavedRequestAction::Next {
            return powershell_json(last_page);
        }
        if last_page["complete"] == true {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "The saved query is complete",
            ));
        }
        last_page["nextCursor"].as_str().map(str::to_owned)
    };
    let json = query(&document, &options, previous.as_ref(), cursor.as_deref())?;
    let page: Value = serde_json::from_str(&json).map_err(|error| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Invalid query page: {error}"),
        )
    })?;
    request["lastPage"] = page;
    request["lastPageCursor"] = json!(cursor.as_deref().unwrap_or(""));
    transaction.write_bytes(&serde_json::to_vec(&request)?)?;
    Ok(json)
}

/// Builds the request only after validating selection against the actual captures.
fn new_request(
    path: &Path,
    compare_path: Option<&Path>,
    diagnostics_path: &Path,
    options: &Value,
    clock: &dyn Clock,
) -> Result<Value, AppError> {
    let options = normalize_options(options)?;
    validate_options(&options)?;
    let path = full_path(path)?;
    let compare_path = compare_path.map(full_path).transpose()?;
    let document = read_capture(&path, clock)?;
    let previous = compare_path
        .as_deref()
        .map(|path| read_capture(path, clock))
        .transpose()?;
    query(&document, &options, previous.as_ref(), None)?;
    let mut request = json!({
        "schemaVersion": 1,
        "path": path_string(&path)?,
        "comparePath": compare_path.as_deref().map(path_string).transpose()?,
        "snapshotId": snapshot_id(&document)?,
        "baselineId": previous.as_ref().map(snapshot_id).transpose()?,
        "options": options,
        "requestId": "",
        "diagnosticsPath": path_string(diagnostics_path)?,
        "lastPage": null,
        "lastPageCursor": null
    });
    request["requestId"] = json!(request_id(&request)?);
    Ok(request)
}

/// Binds the exact selector and capture identities to the request.
fn request_id(request: &Value) -> Result<String, AppError> {
    document_hash(&json!({
        "path": request["path"],
        "comparePath": request["comparePath"],
        "snapshotId": request["snapshotId"],
        "baselineId": request["baselineId"],
        "options": request["options"]
    }))
}

/// Confirms a saved request still binds the current capture evidence.
fn validate_capture_identity(
    request: &Value,
    snapshot: &str,
    baseline: Option<&str>,
) -> Result<(), AppError> {
    if request["snapshotId"].as_str() != Some(snapshot)
        || optional_string(request, "baselineId")? != baseline
    {
        return Err(caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Saved query capture changed; restart or create a new request",
            CaptureChanged::new(),
        )
        .into());
    }
    Ok(())
}

/// Validates option types independently of selector normalization.
fn validate_options(options: &Value) -> Result<(), AppError> {
    exact_keys(
        options,
        &[
            "query",
            "field",
            "files",
            "scope",
            "kind",
            "resolution",
            "threadId",
            "commentId",
            "authorship",
            "indexOnly",
            "text",
            "pageSize",
        ],
    )?;
    for name in [
        "query",
        "field",
        "scope",
        "kind",
        "resolution",
        "threadId",
        "commentId",
        "authorship",
        "text",
    ] {
        required_string(options, name)?;
    }
    let files = options["files"].as_array().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid query file selectors",
        )
    })?;
    if files
        .iter()
        .any(|file| file.as_str().is_none_or(|s| s.trim().is_empty()))
        || options["indexOnly"].as_bool().is_none()
        || !options["pageSize"]
            .as_u64()
            .is_some_and(|size| (1..=50).contains(&size))
        || !["metadata", "threads", "comments", "search", "changes"]
            .contains(&required_string(options, "query")?)
        || !["all", "files", "global"].contains(&required_string(options, "scope")?)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid query options",
        ));
    }
    Ok(())
}

/// Rejects missing and unknown fields at structured record boundaries.
fn exact_keys(value: &Value, keys: &[&str]) -> Result<(), AppError> {
    let object = value
        .as_object()
        .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::InvalidInput, "Expected an object"))?;
    if object.len() != keys.len() || keys.iter().any(|key| !object.contains_key(*key)) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Unexpected or missing record fields",
        ));
    }
    Ok(())
}

/// Retrieves a mandatory string without coercion.
fn required_string<'a>(value: &'a Value, name: &str) -> Result<&'a str, AppError> {
    value.get(name).and_then(Value::as_str).ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Invalid string field {name}"),
        )
    })
}

/// Retrieves a nullable string without accepting missing or differently typed fields.
fn optional_string<'a>(value: &'a Value, name: &str) -> Result<Option<&'a str>, AppError> {
    match value.get(name) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        _ => Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Invalid nullable string field {name}"),
        )),
    }
}

/// Resolves relative paths and dot segments without requiring the destination to exist.
pub(crate) fn full_path(path: &Path) -> Result<PathBuf, AppError> {
    let mut result = PathBuf::new();
    for component in absolute(path)?.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    Ok(result)
}

/// Ensures persistent paths can be represented losslessly in JSON.
pub(crate) fn path_string(path: &Path) -> Result<&str, AppError> {
    path.to_str().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Path is not valid Unicode",
        )
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::validate_capture_identity;

    #[test]
    fn changed_capture_keeps_the_typed_validation_cause() {
        let request = json!({"snapshotId":"A".repeat(64),"baselineId":null});
        let error = validate_capture_identity(&request, &"B".repeat(64), None).unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }
}
