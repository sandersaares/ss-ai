//! Strict version loading and transactional documentation-audit persistence.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use ohno::AppError;
use regex::Regex;
use serde_json::{Value, from_slice, from_value, json, to_string_pretty, to_vec_pretty};
use sha2::{Digest, Sha256};
use ss_ai_runtime::{Clock, FileTransaction, Process, caused_by, fail, read_bytes};

use crate::diff::{FileInput, from_files, from_git, git_supporting_source};
use crate::model::{
    AuditState, CheckOutcome, CheckResult, FeedbackRecord, Glossary, MechanicalInput,
    SemanticReviewStatus, SupportingSource, Verdict,
};
use crate::prose::{
    count_word_phrase, extract_change_prose_for_source, extract_rust_doc_comments, is_rust_source,
    measure,
};
use crate::report::render as render_report;
use crate::triggers::evaluate;
use crate::validate::{
    mechanical_status, record_feedback, require_completed_semantic_review, validate_findings,
};

/// Names the only persisted state file inside an audit state directory.
const STATE_FILE: &str = "audit-state.json";
/// Detects changed inline and image links whose destinations are repository-local.
static MARKDOWN_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"!?\[[^\]]*\]\([[:space:]]*<?([^)>[:space:]]+)")
        .expect("Markdown-link regex is valid")
});
/// Detects link definitions whose changed destination requires local resolution.
static MARKDOWN_REFERENCE_DEFINITION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[[:space:]]{0,3}\[([^\]]+)\]:[[:space:]]*<?([^)>[:space:]]+)")
        .expect("Markdown reference-definition regex is valid")
});
/// Detects full and collapsed reference links on changed lines.
static MARKDOWN_REFERENCE_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"!?\[([^\]]+)\]\[([^\]]*)\]").expect("Markdown reference-link regex is valid")
});
/// Detects one-bracket candidates, filtered before use to exclude other Markdown link forms.
static MARKDOWN_SHORTCUT_REFERENCE_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"!?\[([^\]]+)\]").expect("Markdown shortcut-reference-link regex is valid")
});

/// Initializes a transactional file audit with an optional glossary and explicit checks.
#[expect(
    clippy::too_many_arguments,
    reason = "Initialization keeps source batches, policy inputs, and transaction boundaries explicit"
)]
pub fn initialize_files(
    files: &[FileInput],
    supporting_files: &[PathBuf],
    supporting_labels: &[String],
    glossary_path: Option<&Path>,
    mechanical_checks_path: Option<&Path>,
    force_semantic: bool,
    state_directory: &Path,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let state_path = absolute_state_path(state_directory)?;
    let transaction = FileTransaction::open(&state_path, clock)?;
    reject_existing_state(transaction.read_bytes()?.as_deref(), "initialize")?;
    let glossary = load_glossary(glossary_path)?;
    let (comparison, units) = from_files(files)?;
    let supporting_sources = read_supporting_files(supporting_files, supporting_labels, &units)?;
    let state = build_state(
        comparison,
        units,
        supporting_sources,
        &glossary,
        load_mechanical_checks(mechanical_checks_path)?,
        force_semantic,
    )?;
    publish(&transaction, &state)?;
    receipt(&json!({
        "statePath": state_path,
        "stateVersion": state.state_version,
        "readingUnitCount": state.reading_units.len(),
        "mechanicalStatus": state.mechanical_status,
        "semanticReviewRequired": !state.triggers.is_empty(),
    }))
}

/// Initializes a transactional Git audit after resolving each endpoint exactly once.
#[expect(
    clippy::too_many_arguments,
    reason = "The command keeps independent source, policy, and transaction inputs explicit"
)]
pub fn initialize_git(
    repository: &Path,
    base: &str,
    head: &str,
    comparison_kind: &str,
    glossary_path: Option<&Path>,
    mechanical_checks_path: Option<&Path>,
    force_semantic: bool,
    state_directory: &Path,
    process: &dyn Process,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let state_path = absolute_state_path(state_directory)?;
    let transaction = FileTransaction::open(&state_path, clock)?;
    reject_existing_state(transaction.read_bytes()?.as_deref(), "initialize")?;
    let glossary = load_glossary(glossary_path)?;
    let (comparison, units) = from_git(repository, base, head, comparison_kind, process)?;
    let state = build_state(
        comparison,
        units,
        Vec::new(),
        &glossary,
        load_mechanical_checks(mechanical_checks_path)?,
        force_semantic,
    )?;
    publish(&transaction, &state)?;
    receipt(&json!({
        "statePath": state_path,
        "stateVersion": state.state_version,
        "readingUnitCount": state.reading_units.len(),
        "mechanicalStatus": state.mechanical_status,
        "semanticReviewRequired": !state.triggers.is_empty(),
        "comparison": state.comparison.kind,
        "mergeBase": state.comparison.merge_base,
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
    let transaction = FileTransaction::open(&state_path, clock)?;
    let bytes = require_transaction_bytes(&transaction)?;
    let mut state = parse_state(&bytes, "validate-findings")?;
    let payload: Value = parse_json_file(findings_path, "semantic findings")?;
    load_payload_supporting_sources(&mut state, &payload, false, process)?;
    let count = validate_findings(&mut state, payload, semantic_review_completed)?;
    publish(&transaction, &state)?;
    receipt(&json!({
        "statePath": state_path,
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
    let transaction = FileTransaction::open(&state_path, clock)?;
    let bytes = require_transaction_bytes(&transaction)?;
    let mut state = parse_state(&bytes, "record-feedback")?;
    require_completed_semantic_review(&state)?;
    let value: Value = parse_json_file(feedback_path, "feedback")?;
    let records: Vec<FeedbackRecord> = if let Value::Array(records) = value.clone() {
        from_value(Value::Array(records))
    } else if let Some(records) = value.get("feedback") {
        from_value(records.clone())
    } else {
        from_value(Value::Array(vec![value.clone()]))
    }
    .map_err(|error| -> AppError {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot parse human feedback payload",
            error,
        )
        .into()
    })?;
    load_payload_supporting_sources(&mut state, &value, true, process)?;
    record_feedback(&mut state, records)?;
    publish(&transaction, &state)?;
    receipt(&json!({
        "statePath": state_path,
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
            ss_ai_runtime::ErrorKind::InvalidState,
            "Documentation audit state is missing",
        )
    })?;
    let state = parse_state(&bytes, "render-report")?;
    let report = render_report(&state);
    if let Some(path) = output_path {
        let path = std::path::absolute(path)?;
        let transaction = FileTransaction::open(&path, clock)?;
        transaction.write_bytes(report.as_bytes())?;
    }
    receipt(&json!({
        "report": report,
        "outputPath": output_path.map(std::path::absolute).transpose()?,
        "verdict": state.verdict.value,
    }))
}

/// Calculates immutable metrics and deterministic trigger/check state.
fn build_state(
    comparison: crate::Comparison,
    reading_units: Vec<crate::ReadingUnit>,
    supporting_sources: Vec<SupportingSource>,
    glossary: &Glossary,
    mut checks: Vec<CheckOutcome>,
    force_semantic: bool,
) -> Result<AuditState, AppError> {
    if reading_units.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "The selected comparison contains no documentation reading units",
        ));
    }
    let metrics = reading_units
        .iter()
        .map(|unit| measure(&unit.source_path, &unit.content, glossary))
        .collect::<Vec<_>>();
    let violations = glossary
        .rejected_aliases
        .keys()
        .filter(|alias| {
            reading_units.iter().any(|unit| {
                let head_count = count_word_phrase(
                    &extract_change_prose_for_source(&unit.source_path, &unit.content),
                    alias,
                );
                let base_count = count_word_phrase(
                    &extract_change_prose_for_source(&unit.source_path, &unit.baseline),
                    alias,
                );
                head_count > base_count
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    if !violations.is_empty() {
        checks.push(CheckOutcome {
            name: "glossary".to_owned(),
            outcome: CheckResult::Violated,
            detail: format!("Disallowed aliases: {}", violations.join(", ")),
        });
    } else if !glossary.rejected_aliases.is_empty() {
        checks.push(CheckOutcome {
            name: "glossary".to_owned(),
            outcome: CheckResult::Passed,
            detail: String::new(),
        });
    }
    if reading_units.iter().any(|unit| {
        let content = if is_rust_source(&unit.source_path) {
            extract_rust_doc_comments(&unit.content)
        } else {
            unit.content.clone()
        };
        contains_changed_internal_link(&content, &unit.changed_head_lines)
    }) && !checks.iter().any(|check| check.name == "internal-links")
    {
        checks.push(CheckOutcome {
            name: "internal-links".to_owned(),
            outcome: CheckResult::Unavailable,
            detail: "No internal-link check result was supplied for changed links.".to_owned(),
        });
    }
    if checks.is_empty() {
        checks.push(CheckOutcome {
            name: "prose-extraction".to_owned(),
            outcome: CheckResult::Passed,
            detail: "Complete documentation snapshot extracted.".to_owned(),
        });
    }
    let triggers = evaluate(&reading_units, &metrics, glossary, force_semantic);
    let mechanical = mechanical_status(&checks);
    let mut state = AuditState {
        state_version: crate::STATE_VERSION,
        comparison,
        reading_units,
        supporting_sources,
        checks,
        metrics,
        triggers,
        semantic_review_status: SemanticReviewStatus::NotRun,
        findings: Vec::new(),
        feedback: Vec::new(),
        mechanical_status: mechanical,
        verdict: Verdict {
            value: crate::VerdictValue::NotAssessed,
            rejection_recommended: false,
            rule: 1,
        },
        diagnostics: Vec::new(),
    };
    for check in &state.checks {
        if matches!(
            check.outcome,
            CheckResult::Unavailable | CheckResult::Errored
        ) {
            state.diagnostics.push(format!(
                "Mechanical check '{}' has no coverage: {}",
                check.name, check.detail
            ));
        }
    }
    Ok(state)
}

/// Reads explicit supporting snapshots once and binds each to a logical source path.
fn read_supporting_files(
    paths: &[PathBuf],
    labels: &[String],
    units: &[crate::ReadingUnit],
) -> Result<Vec<SupportingSource>, AppError> {
    if labels.len() > paths.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Supporting label count cannot exceed supporting file count",
        ));
    }
    let mut source_paths = std::collections::HashSet::new();
    for unit in units {
        if !source_paths.insert(unit.source_path.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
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
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Duplicate audit source path {source_path}"),
            ));
        }
        let content = fs::read_to_string(path).map_err(|error| {
            caused_by(
                ss_ai_runtime::ErrorKind::Io,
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
                ss_ai_runtime::ErrorKind::InvalidInput,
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

/// Finds local or unresolved Markdown references on lines changed in the head document.
fn contains_changed_internal_link(content: &str, changed_lines: &[usize]) -> bool {
    let definitions = content
        .lines()
        .filter_map(|line| MARKDOWN_REFERENCE_DEFINITION.captures(line))
        .filter_map(|captures| {
            let label = captures.get(1)?.as_str();
            let destination = captures.get(2)?.as_str();
            Some((normalize_reference_label(label), destination.to_owned()))
        })
        .collect::<HashMap<_, _>>();
    content
        .lines()
        .enumerate()
        .filter(|(index, _)| changed_lines.contains(&index.saturating_add(1)))
        .any(|(_, line)| {
            MARKDOWN_LINK.captures_iter(line).any(|capture| {
                capture
                    .get(1)
                    .is_some_and(|destination| !has_external_scheme(destination.as_str()))
            }) || MARKDOWN_REFERENCE_DEFINITION
                .captures(line)
                .and_then(|captures| captures.get(2))
                .is_some_and(|destination| !has_external_scheme(destination.as_str()))
                || MARKDOWN_REFERENCE_LINK.captures_iter(line).any(|captures| {
                    let label = captures
                        .get(2)
                        .map(|value| value.as_str())
                        .filter(|value| !value.is_empty())
                        .or_else(|| captures.get(1).map(|value| value.as_str()))
                        .unwrap_or_default();
                    definitions
                        .get(&normalize_reference_label(label))
                        .is_none_or(|destination| !has_external_scheme(destination))
                })
                || MARKDOWN_SHORTCUT_REFERENCE_LINK
                    .captures_iter(line)
                    .any(|captures| {
                        let link = captures
                            .get(0)
                            .expect("shortcut-reference match has the complete span");
                        let label = captures
                            .get(1)
                            .expect("shortcut-reference match has a label");
                        let suffix = line.get(link.end()..).and_then(|tail| tail.chars().next());
                        let prefix = line
                            .get(..link.start())
                            .and_then(|head| head.chars().last());
                        if matches!(suffix, Some('(' | '[' | ':')) || prefix == Some(']') {
                            return false;
                        }
                        definitions
                            .get(&normalize_reference_label(label.as_str()))
                            .is_some_and(|destination| !has_external_scheme(destination))
                    })
        })
}

/// Canonicalizes Markdown reference labels using Markdown's case-insensitive comparison.
fn normalize_reference_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Distinguishes external URI schemes from repository-local link destinations.
fn has_external_scheme(destination: &str) -> bool {
    destination.contains(':') || destination.starts_with("//")
}

/// Rejects existing state without allowing a same-version or incompatible replacement.
fn reject_existing_state(bytes: Option<&[u8]>, operation: &str) -> Result<(), AppError> {
    if let Some(bytes) = bytes {
        let version = from_slice::<Value>(bytes)
            .ok()
            .and_then(|value| value.get("stateVersion").and_then(Value::as_u64));
        if version == Some(u64::from(crate::STATE_VERSION)) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Cannot {operation}; audit state already exists"),
            ));
        }
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Cannot {operation}; audit state has an incompatible or malformed version"),
        ));
    }
    Ok(())
}

/// Parses one strict compatible state record.
fn parse_state(bytes: &[u8], role: &str) -> Result<AuditState, AppError> {
    let value: Value = from_slice(bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Cannot parse {role} state"),
            error,
        )
    })?;
    let version = value
        .get("stateVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Documentation audit state has no stateVersion",
            )
        })?;
    if version != u64::from(crate::STATE_VERSION) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Unsupported documentation audit stateVersion {version}"),
        ));
    }
    from_value(value).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Cannot parse compatible documentation audit state",
            error,
        )
        .into()
    })
}

/// Requires complete existing bytes while retaining the transaction lock.
fn require_transaction_bytes(transaction: &FileTransaction<'_>) -> Result<Vec<u8>, AppError> {
    transaction.read_bytes()?.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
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
            ss_ai_runtime::ErrorKind::InvalidInput,
            "State directory requires a final directory component",
        ));
    }
    Ok(std::path::absolute(state_directory)?.join(STATE_FILE))
}

/// Parses a strict glossary document, accepting an optional absent input.
fn load_glossary(path: Option<&Path>) -> Result<Glossary, AppError> {
    match path {
        Some(path) => parse_json_file(path, "glossary"),
        None => Ok(Glossary::default()),
    }
}

/// Parses explicit mechanical outcomes and normalizes accepted status aliases.
fn load_mechanical_checks(path: Option<&Path>) -> Result<Vec<CheckOutcome>, AppError> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    let value: Value = parse_json_file(path, "mechanical checks")?;
    let values = match value {
        Value::Array(values) => values,
        Value::Object(mut object) => match object.remove("checks") {
            Some(Value::Array(values)) => values,
            Some(_) => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Mechanical checks must be an array",
                ));
            }
            None => vec![Value::Object(object)],
        },
        _ => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Mechanical checks JSON must be an array or object",
            ));
        }
    };
    values
        .into_iter()
        .map(|value| {
            let input: MechanicalInput = from_value(value).map_err(|error| {
                caused_by(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Cannot parse mechanical check",
                    error,
                )
            })?;
            let outcome = match input.status.as_str() {
                "passed" => CheckResult::Passed,
                "violated" => CheckResult::Violated,
                "unavailable" | "skipped" => CheckResult::Unavailable,
                "errored" | "error" => CheckResult::Errored,
                _ => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::InvalidInput,
                        format!("Unknown mechanical check status {}", input.status),
                    ));
                }
            };
            Ok(CheckOutcome {
                name: input.name,
                outcome,
                detail: input.detail,
            })
        })
        .collect()
}

/// Reads and decodes one strict UTF-8 JSON producer artifact.
fn parse_json_file<T: for<'de> serde::Deserialize<'de>>(
    path: &Path,
    role: &str,
) -> Result<T, AppError> {
    let bytes = fs::read(path).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::Io,
            format!("Cannot read {role} file {}", path.display()),
            error,
        )
    })?;
    from_slice(&bytes).map_err(|error| {
        caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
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

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use crate::STATE_VERSION;

    use super::{absolute_state_path, reject_existing_state};

    #[test]
    fn incompatible_initialize_preserves_original_bytes() {
        let root = TempDir::new().unwrap();
        let path = absolute_state_path(root.path()).unwrap();
        let bytes = br#"{"stateVersion":999,"sentinel":"keep"}"#;
        fs::write(&path, bytes).unwrap();
        reject_existing_state(Some(bytes), "initialize").unwrap_err();
        assert_eq!(fs::read(path).unwrap(), bytes);
        assert_ne!(STATE_VERSION, 999);
    }
}
