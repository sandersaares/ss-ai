//! Strict version loading and transactional documentation-audit persistence.

use std::fs;
use std::path::{Component, Path, PathBuf};

use ohno::AppError;
use serde_json::{Value, from_slice, from_value, json, to_string_pretty, to_vec_pretty};
use sha2::{Digest, Sha256};
use ss_ai_runtime::{Clock, ErrorKind, FileTransaction, Process, caused_by, fail, read_bytes};

use crate::diff::git_supporting_source;
use crate::validate::require_completed_semantic_review;
use crate::{
    AuditState, FeedbackRecord, FileInput, SemanticReviewStatus, SupportingSource, Verdict,
    from_files, from_git, record_feedback, render as render_report, resolve_and_fetch_pr,
    validate_findings,
};

/// Names the only persisted state file inside an audit state directory.
const STATE_FILE: &str = "audit-state.json";
/// Initializes a transactional explicit-file audit.
pub fn initialize_files(
    files: &[FileInput],
    supporting_files: &[PathBuf],
    supporting_labels: &[String],
    state_directory: &Path,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let state_path = absolute_state_path(state_directory)?;
    let state_path_text = path_text(&state_path)?;
    let transaction = FileTransaction::open(&state_path, clock)?;
    reject_existing_state(transaction.read_bytes()?.as_deref(), "initialize")?;
    let (comparison, units) = from_files(files)?;
    let supporting_sources = read_supporting_files(supporting_files, supporting_labels, &units)?;
    let state = build_state(comparison, units, supporting_sources);
    publish(&transaction, &state)?;
    receipt(&json!({
        "statePath": state_path_text,
        "stateVersion": state.state_version,
        "readingUnitCount": state.reading_units.len(),
        "semanticReviewRequired": !state.reading_units.is_empty(),
    }))
}

/// Initializes a transactional Git audit after resolving each endpoint exactly once.
pub fn initialize_git(
    repository: &Path,
    base: &str,
    head: &str,
    comparison_kind: &str,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let state_path = absolute_state_path(state_directory)?;
    let state_path_text = path_text(&state_path)?;
    let transaction = FileTransaction::open(&state_path, clock)?;
    reject_existing_state(transaction.read_bytes()?.as_deref(), "initialize")?;
    let (comparison, units) = from_git(repository, base, head, comparison_kind, process)?;
    let state = build_state(comparison, units, Vec::new());
    publish(&transaction, &state)?;
    receipt(&json!({
        "statePath": state_path_text,
        "stateVersion": state.state_version,
        "readingUnitCount": state.reading_units.len(),
        "semanticReviewRequired": !state.reading_units.is_empty(),
        "comparison": state.comparison.kind,
        "mergeBase": state.comparison.merge_base,
    }))
}

/// Initializes a provider-verified pull-request merge-base audit.
pub fn initialize_pr(
    repository: &Path,
    pull_request_url: &str,
    provider_record_path: Option<&Path>,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let state_path = absolute_state_path(state_directory)?;
    let state_path_text = path_text(&state_path)?;
    let transaction = FileTransaction::open(&state_path, clock)?;
    reject_existing_state(transaction.read_bytes()?.as_deref(), "initialize")?;
    let resolved =
        resolve_and_fetch_pr(process, repository, pull_request_url, provider_record_path)?;
    let (mut comparison, units) = from_git(
        repository,
        &resolved.base_commit,
        &resolved.head_commit,
        "merge-base",
        process,
    )?;
    comparison.base_ref = Some(resolved.base_ref_name.clone());
    comparison.head_ref = Some(resolved.head_ref_name.clone());
    let state = build_state(comparison, units, Vec::new());
    publish(&transaction, &state)?;
    receipt(&json!({
        "statePath": state_path_text,
        "stateVersion": state.state_version,
        "readingUnitCount": state.reading_units.len(),
        "semanticReviewRequired": !state.reading_units.is_empty(),
        "comparison": state.comparison.kind,
        "mergeBase": state.comparison.merge_base,
        "provider": match resolved.provider {
            crate::PullRequestProvider::GitHub => "gitHub",
            crate::PullRequestProvider::AzureDevOps => "azureDevOps",
        },
        "repositoryIdentity": resolved.repository_identity,
        "remoteName": resolved.remote_name,
        "baseRefName": resolved.base_ref_name,
        "headRefName": resolved.head_ref_name,
    }))
}

/// Validates one completed semantic producer payload inside a retained transaction.
pub fn validate_findings_file(
    state_directory: &Path,
    findings_path: &Path,
    semantic_review_completed: bool,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let state_path = absolute_state_path(state_directory)?;
    let state_path_text = path_text(&state_path)?;
    let transaction = FileTransaction::open(&state_path, clock)?;
    let bytes = require_transaction_bytes(&transaction)?;
    let mut state = parse_state(&bytes, "validate-findings")?;
    let payload: Value = parse_json_file(findings_path, "semantic findings")?;
    load_payload_supporting_sources(&mut state, &payload, false, process)?;
    let count = validate_findings(&mut state, payload, semantic_review_completed)?;
    publish(&transaction, &state)?;
    receipt(&json!({
        "statePath": state_path_text,
        "findingCount": count,
        "verdict": state.verdict.value,
        "rejectionRecommended": state.verdict.rejection_recommended,
    }))
}

/// Applies one explicit feedback producer payload inside a retained transaction.
pub fn record_feedback_file(
    state_directory: &Path,
    feedback_path: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let state_path = absolute_state_path(state_directory)?;
    let state_path_text = path_text(&state_path)?;
    let transaction = FileTransaction::open(&state_path, clock)?;
    let bytes = require_transaction_bytes(&transaction)?;
    let mut state = parse_state(&bytes, "record-feedback")?;
    require_completed_semantic_review(&state)?;
    let value: Value = parse_json_file(feedback_path, "feedback")?;
    load_payload_supporting_sources(&mut state, &value, true, process)?;
    let records_value = match value {
        Value::Array(records) => Value::Array(records),
        Value::Object(mut object) => object
            .remove("feedback")
            .unwrap_or_else(|| Value::Object(object)),
        _ => Value::Array(vec![value]),
    };
    let records: Vec<FeedbackRecord> = (if records_value.is_array() {
        from_value(records_value)
    } else {
        from_value(Value::Array(vec![records_value]))
    })
    .map_err(|error| -> AppError {
        caused_by(
            ErrorKind::InvalidInput,
            "Cannot parse human feedback payload",
            error,
        )
        .into()
    })?;
    record_feedback(&mut state, records)?;
    publish(&transaction, &state)?;
    receipt(&json!({
        "statePath": state_path_text,
        "feedbackCount": state.feedback.len(),
        "verdict": state.verdict.value,
        "rejectionRecommended": state.verdict.rejection_recommended,
    }))
}

/// Reads a complete replacement-safe snapshot and optionally publishes the Markdown atomically.
pub fn render(
    state_directory: &Path,
    output_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let state_path = absolute_state_path(state_directory)?;
    let bytes = read_bytes(&state_path, clock)?.ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "Documentation audit state is missing",
        )
    })?;
    let state = parse_state(&bytes, "render-report")?;
    let report = render_report(&state);
    let output = output_path.map(resolve_output_path).transpose()?;
    if let Some((path, _)) = &output {
        let transaction = FileTransaction::open(path, clock)?;
        transaction.write_bytes(report.as_bytes())?;
    }
    receipt(&json!({
        "report": report,
        "outputPath": output.as_ref().map(|(_, text)| text),
        "verdict": state.verdict.value,
    }))
}

/// Builds an immutable state record from already scoped source snapshots.
fn build_state(
    comparison: crate::Comparison,
    reading_units: Vec<crate::ReadingUnit>,
    supporting_sources: Vec<SupportingSource>,
) -> AuditState {
    AuditState {
        state_version: crate::STATE_VERSION,
        comparison,
        reading_units,
        supporting_sources,
        semantic_review_status: SemanticReviewStatus::NotRun,
        checks_run: Vec::new(),
        findings: Vec::new(),
        feedback: Vec::new(),
        verdict: Verdict {
            value: crate::VerdictValue::NotAssessed,
            rejection_recommended: false,
            rule: 1,
        },
        diagnostics: Vec::new(),
    }
}

/// Reads explicit supporting snapshots once and binds each to a logical source path.
fn read_supporting_files(
    paths: &[PathBuf],
    labels: &[String],
    units: &[crate::ReadingUnit],
) -> Result<Vec<SupportingSource>, AppError> {
    if labels.len() > paths.len() {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Supporting label count cannot exceed supporting file count",
        ));
    }
    let mut source_paths = std::collections::HashSet::new();
    for unit in units {
        if !source_paths.insert(unit.source_path.clone()) {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!("Duplicate audit source path {}", unit.source_path),
            ));
        }
    }
    let mut sources = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let source_path = labels
            .get(index)
            .cloned()
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        if !source_paths.insert(source_path.clone()) {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!("Duplicate audit source path {source_path}"),
            ));
        }
        let content = fs::read_to_string(path).map_err(|error| {
            caused_by(
                ErrorKind::Io,
                format!("Cannot read supporting file {}", path.display()),
                error,
            )
        })?;
        sources.push(SupportingSource {
            content_sha256: format!("{:x}", Sha256::digest(content.as_bytes())),
            source_path,
            content,
        });
    }
    Ok(sources)
}

/// Loads supporting spans from immutable Git objects referenced by producer JSON.
fn load_payload_supporting_sources(
    state: &mut AuditState,
    payload: &Value,
    feedback: bool,
    process: &dyn Process,
) -> Result<(), AppError> {
    let records = if let Some(array) = payload.as_array() {
        array.as_slice()
    } else if feedback {
        payload
            .get("feedback")
            .and_then(Value::as_array)
            .map_or_else(|| std::slice::from_ref(payload), Vec::as_slice)
    } else {
        payload
            .get("findings")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let mut paths = std::collections::BTreeSet::new();
    for record in records {
        if feedback {
            if let Some(missed) = record.get("missedFinding") {
                collect_supporting_paths(missed, &mut paths);
            }
        } else {
            collect_supporting_paths(record, &mut paths);
        }
    }
    paths.retain(|source_path| {
        !state
            .reading_units
            .iter()
            .any(|unit| &unit.source_path == source_path)
            && !state
                .supporting_sources
                .iter()
                .any(|source| &source.source_path == source_path)
    });
    let (Some(repository), Some(revision)) = (
        state.comparison.repository.as_deref(),
        state.comparison.head_revision.as_deref(),
    ) else {
        return Ok(());
    };
    let repository = Path::new(repository);
    for source_path in paths {
        let path = Path::new(&source_path);
        if source_path.trim().is_empty()
            || path.is_absolute()
            || source_path.starts_with(['/', '\\'])
            || source_path
                .as_bytes()
                .get(1)
                .is_some_and(|character| *character == b':')
            || path.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
            || source_path
                .split(['/', '\\'])
                .any(|component| component == "..")
        {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!("Supporting source path must be repository-relative: {source_path}"),
            ));
        }
        state.supporting_sources.push(git_supporting_source(
            repository,
            revision,
            &source_path,
            process,
        )?);
    }
    Ok(())
}

/// Collects only non-primary evidence paths from one finding record.
fn collect_supporting_paths(finding: &Value, paths: &mut std::collections::BTreeSet<String>) {
    if let Some(evidence) = finding.get("supportingEvidence").and_then(Value::as_array) {
        for span in evidence {
            collect_span_path(span, paths);
        }
    }
    if let Some(provisional) = finding.get("provisionalConcept") {
        if let Some(definition) = provisional.get("definition") {
            collect_span_path(definition, paths);
        }
        if let Some(usages) = provisional.get("competingUsages").and_then(Value::as_array) {
            for span in usages {
                collect_span_path(span, paths);
            }
        }
    }
}

/// Adds one evidence source path to an immutable-load work set.
fn collect_span_path(span: &Value, paths: &mut std::collections::BTreeSet<String>) {
    if let Some(path) = span.get("sourcePath").and_then(Value::as_str) {
        paths.insert(path.to_owned());
    }
}

/// Rejects existing state without allowing a same-version or incompatible replacement.
fn reject_existing_state(bytes: Option<&[u8]>, operation: &str) -> Result<(), AppError> {
    if let Some(bytes) = bytes {
        let version = from_slice::<Value>(bytes)
            .ok()
            .and_then(|value| value.get("stateVersion").and_then(Value::as_u64));
        if version == Some(u64::from(crate::STATE_VERSION)) {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Cannot {operation}; audit state already exists"),
            ));
        }
        return Err(fail(
            ErrorKind::InvalidState,
            format!("Cannot {operation}; audit state has an incompatible or malformed version"),
        ));
    }
    Ok(())
}

/// Parses one strict compatible state record.
fn parse_state(bytes: &[u8], role: &str) -> Result<AuditState, AppError> {
    let value: Value = from_slice(bytes).map_err(|error| {
        caused_by(
            ErrorKind::InvalidState,
            format!("Cannot parse {role} state"),
            error,
        )
    })?;
    let version = value
        .get("stateVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Documentation audit state has no stateVersion",
            )
        })?;
    if version != u64::from(crate::STATE_VERSION) {
        return Err(fail(
            ErrorKind::InvalidState,
            format!("Unsupported documentation audit stateVersion {version}"),
        ));
    }
    validate_persisted_finding_defaults(&value)?;
    from_value(value).map_err(|error| {
        caused_by(
            ErrorKind::InvalidState,
            "Cannot parse compatible documentation audit state",
            error,
        )
        .into()
    })
}

/// Rejects persisted records that would otherwise inherit producer-only defaults.
fn validate_persisted_finding_defaults(value: &Value) -> Result<(), AppError> {
    let Some(findings) = value.get("findings").and_then(Value::as_array) else {
        return Err(fail(
            ErrorKind::InvalidState,
            "Documentation audit state requires a findings array",
        ));
    };
    for finding in findings {
        validate_persisted_finding_fields(finding)?;
    }
    let Some(feedback) = value.get("feedback").and_then(Value::as_array) else {
        return Err(fail(
            ErrorKind::InvalidState,
            "Documentation audit state requires a feedback array",
        ));
    };
    for record in feedback {
        if record.get("rationale").is_none() {
            return Err(fail(
                ErrorKind::InvalidState,
                "Persisted feedback requires rationale",
            ));
        }
        if let Some(finding) = record.get("missedFinding") {
            validate_persisted_finding_fields(finding)?;
        }
    }
    Ok(())
}

/// Validates producer-default fields on one persisted active or missed finding.
fn validate_persisted_finding_fields(finding: &Value) -> Result<(), AppError> {
    for field in ["actionable", "rejectionLevel", "dismissed"] {
        if finding.get(field).is_none() {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Persisted finding requires {field}"),
            ));
        }
    }
    Ok(())
}

/// Requires complete existing bytes while retaining the transaction lock.
fn require_transaction_bytes(transaction: &FileTransaction<'_>) -> Result<Vec<u8>, AppError> {
    transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "Documentation audit state is missing",
        )
    })
}

/// Publishes one complete state while preserving the retained transaction.
fn publish(transaction: &FileTransaction<'_>, state: &AuditState) -> Result<(), AppError> {
    transaction.write_bytes(&to_vec_pretty(state)?)?;
    Ok(())
}

/// Resolves a state destination without touching worktree-local files during tests.
fn absolute_state_path(state_directory: &Path) -> Result<PathBuf, AppError> {
    if !state_directory
        .file_name()
        .is_some_and(|name| !name.is_empty())
    {
        return Err(fail(
            ErrorKind::InvalidInput,
            "State directory requires a final directory component",
        ));
    }
    fs::create_dir_all(state_directory)
        .map_err(|error| caused_by(ErrorKind::Io, "Cannot prepare audit state directory", error))?;
    Ok(fs::canonicalize(state_directory)?.join(STATE_FILE))
}

/// Validates one receipt path before any output can be published.
fn path_text(path: &Path) -> Result<String, AppError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            "Audit receipt path must contain valid UTF-8",
        )
    })
}

/// Resolves an existing report symlink and validates the publication name.
fn resolve_output_path(path: &Path) -> Result<(PathBuf, String), AppError> {
    let path = std::path::absolute(path)?;
    let path = match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let target = fs::read_link(&path)?;
            let target = if target.is_absolute() {
                target
            } else {
                path.parent()
                    .expect("an absolute output path has a parent directory")
                    .join(target)
            };
            if target.try_exists()? {
                fs::canonicalize(target)?
            } else {
                std::path::absolute(target)?
            }
        }
        Ok(_) => fs::canonicalize(&path)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => path,
        Err(error) => return Err(error.into()),
    };
    let text = path_text(&path)?;
    Ok((path, text))
}

/// Reads and decodes one strict UTF-8 JSON producer artifact.
fn parse_json_file<T: for<'de> serde::Deserialize<'de>>(
    path: &Path,
    role: &str,
) -> Result<T, AppError> {
    let bytes = fs::read(path).map_err(|error| {
        caused_by(
            ErrorKind::Io,
            format!("Cannot read {role} file {}", path.display()),
            error,
        )
    })?;
    from_slice(&bytes).map_err(|error| {
        caused_by(
            ErrorKind::InvalidInput,
            format!("Cannot parse {role} file"),
            error,
        )
        .into()
    })
}

/// Serializes a compact command receipt for direct and injected CLI boundaries.
fn receipt(value: &Value) -> Result<String, AppError> {
    Ok(to_string_pretty(value)?)
}
