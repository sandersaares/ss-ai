//! Strict version loading and transactional documentation-audit persistence.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use ohno::AppError;
use regex::Regex;
use serde_json::{Value, from_slice, from_value, json, to_string_pretty, to_vec_pretty};
use sha2::{Digest, Sha256};
use ss_ai_runtime::{Clock, ErrorKind, FileTransaction, Process, caused_by, fail, read_bytes};

use crate::diff::git_supporting_source;
use crate::prose::{
    count_folded_word_phrase, extract_change_prose_for_source, extract_rust_doc_comments,
    is_rust_document,
};
use crate::validate::require_completed_semantic_review;
use crate::{
    AuditState, CheckOutcome, CheckResult, FeedbackRecord, FileInput, Glossary, MechanicalInput,
    SemanticReviewStatus, SupportingSource, Verdict, evaluate, from_files, from_git, measure,
    mechanical_status, record_feedback, render as render_report, validate_findings,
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
    let state_path_text = path_text(&state_path)?;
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
        "statePath": state_path_text,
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
    let state_path_text = path_text(&state_path)?;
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
        "statePath": state_path_text,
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
            ErrorKind::InvalidInput,
            "The selected comparison contains no documentation reading units",
        ));
    }
    let metrics = reading_units
        .iter()
        .map(|unit| measure(&unit.source_path, &unit.content, glossary))
        .collect::<Vec<_>>();
    let normalized_units = reading_units
        .iter()
        .map(|unit| {
            (
                extract_change_prose_for_source(&unit.source_path, &unit.baseline).to_lowercase(),
                extract_change_prose_for_source(&unit.source_path, &unit.content).to_lowercase(),
            )
        })
        .collect::<Vec<_>>();
    let violations = glossary
        .rejected_aliases
        .keys()
        .filter(|alias| {
            normalized_units.iter().any(|(baseline, content)| {
                let head_count = count_folded_word_phrase(content, alias);
                let base_count = count_folded_word_phrase(baseline, alias);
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
        let rust = is_rust_document(&unit.source_path, &unit.content);
        let content = if rust {
            extract_rust_doc_comments(&unit.content)
        } else {
            unit.content.clone()
        };
        contains_changed_internal_link(&content, &unit.changed_head_lines, rust)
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

/// Finds local or unresolved Markdown references on lines changed in the head document.
fn contains_changed_internal_link(content: &str, changed_lines: &[usize], rust: bool) -> bool {
    let visible = visible_markdown_lines(content);
    let definitions = visible
        .iter()
        .map(|line| mask_non_link_markdown(line))
        .filter_map(|line| {
            let captures = MARKDOWN_REFERENCE_DEFINITION.captures(&line)?;
            let label = captures.get(1)?.as_str();
            let destination = captures.get(2)?.as_str();
            Some((normalize_reference_label(label), destination.to_owned()))
        })
        .collect::<HashMap<_, _>>();
    visible
        .iter()
        .enumerate()
        .filter(|(index, _)| changed_lines.contains(&index.saturating_add(1)))
        .any(|(_, line)| {
            let link_line = mask_non_link_markdown(line);
            let inline_code = markdown_inline_code_ranges(line);
            MARKDOWN_LINK.captures_iter(&link_line).any(|capture| {
                capture
                    .get(1)
                    .is_some_and(|destination| !has_external_scheme(destination.as_str()))
            }) || MARKDOWN_REFERENCE_DEFINITION
                .captures(&link_line)
                .and_then(|captures| captures.get(2))
                .is_some_and(|destination| !has_external_scheme(destination.as_str()))
                || MARKDOWN_REFERENCE_LINK
                    .captures_iter(&link_line)
                    .any(|captures| {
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
                    .captures_iter(&link_line)
                    .any(|captures| {
                        let link = captures
                            .get(0)
                            .expect("shortcut-reference match has the complete span");
                        let label = captures
                            .get(1)
                            .expect("shortcut-reference match has a label");
                        let suffix = link_line
                            .get(link.end()..)
                            .and_then(|tail| tail.chars().next());
                        let prefix = link_line
                            .get(..link.start())
                            .and_then(|head| head.chars().last());
                        if matches!(suffix, Some('(' | '[' | ':')) || prefix == Some(']') {
                            return false;
                        }
                        definitions
                            .get(&normalize_reference_label(label.as_str()))
                            .is_some_and(|destination| !has_external_scheme(destination))
                    })
                || (rust
                    && MARKDOWN_SHORTCUT_REFERENCE_LINK
                        .captures_iter(line)
                        .any(|captures| {
                            let link = captures
                                .get(0)
                                .expect("shortcut-reference match has the complete span");
                            let label = captures
                                .get(1)
                                .expect("shortcut-reference match has a label");
                            let suffix =
                                line.get(link.end()..).and_then(|tail| tail.chars().next());
                            let prefix = line
                                .get(..link.start())
                                .and_then(|head| head.chars().last());
                            if link.as_str().starts_with('!')
                                || matches!(suffix, Some('(' | '[' | ':'))
                                || prefix == Some(']')
                                || is_backslash_escaped(line, link_bracket_start(&link))
                                || inline_code
                                    .iter()
                                    .any(|inline| inline.contains(&link_bracket_start(&link)))
                            {
                                return false;
                            }
                            !definitions.contains_key(&normalize_reference_label(label.as_str()))
                        }))
        })
}

/// Locates Markdown inline-code spans whose closing delimiter matches the opener.
fn markdown_inline_code_ranges(line: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    let mut ranges = Vec::new();
    let mut opener = 0;
    while opener < bytes.len() {
        let Some(byte) = bytes.get(opener) else {
            break;
        };
        if *byte != b'`' {
            opener = opener.saturating_add(1);
            continue;
        }
        let Some(delimiters) = bytes.get(opener..) else {
            break;
        };
        let delimiter_length = delimiters.iter().take_while(|byte| **byte == b'`').count();
        let after_opener = opener.saturating_add(delimiter_length);
        let mut closer = after_opener;
        let mut found = None;
        while closer < bytes.len() {
            let Some(byte) = bytes.get(closer) else {
                break;
            };
            if *byte != b'`' {
                closer = closer.saturating_add(1);
                continue;
            }
            let Some(delimiters) = bytes.get(closer..) else {
                break;
            };
            let run_length = delimiters.iter().take_while(|byte| **byte == b'`').count();
            if run_length == delimiter_length {
                found = Some(closer.saturating_add(run_length));
                break;
            }
            closer = closer.saturating_add(run_length);
        }
        if let Some(end) = found {
            ranges.push(opener..end);
            opener = end;
        } else {
            opener = after_opener;
        }
    }
    ranges
}

/// Masks inline code and escaped brackets without changing source byte offsets.
fn mask_non_link_markdown(line: &str) -> String {
    let mut masked = line.to_owned();
    for range in markdown_inline_code_ranges(line) {
        let length = range.len();
        masked.replace_range(range, &" ".repeat(length));
    }
    for (index, character) in line.char_indices() {
        if character == '[' && is_backslash_escaped(line, index) {
            masked.replace_range(index..index.saturating_add(character.len_utf8()), " ");
        }
    }
    masked
}

/// Returns the opening-bracket byte offset for one shortcut or image match.
fn link_bracket_start(link: &regex::Match<'_>) -> usize {
    link.start()
        .saturating_add(usize::from(link.as_str().starts_with('!')))
}

/// Detects Markdown backslash escaping without treating escaped backslashes as escapes.
fn is_backslash_escaped(text: &str, index: usize) -> bool {
    text.as_bytes()
        .get(..index)
        .unwrap_or_default()
        .iter()
        .rev()
        .take_while(|byte| **byte == b'\\')
        .count()
        % 2
        == 1
}

/// Removes fenced code and HTML comments while retaining original line positions.
fn visible_markdown_lines(content: &str) -> Vec<String> {
    let mut fence: Option<(char, usize)> = None;
    let mut in_comment = false;
    content
        .lines()
        .map(|line| {
            if let Some((character, length)) = fence {
                let trimmed = line.trim_start();
                let run = trimmed
                    .chars()
                    .take_while(|item| *item == character)
                    .count();
                if run >= length && trimmed.chars().skip(run).all(char::is_whitespace) {
                    fence = None;
                }
                return String::new();
            }
            let visible = strip_html_comments_line(line, &mut in_comment);
            if in_comment {
                return visible;
            }
            let trimmed = visible.trim_start();
            if let Some(character) = trimmed
                .chars()
                .next()
                .filter(|item| matches!(item, '`' | '~'))
            {
                let length = trimmed
                    .chars()
                    .take_while(|item| *item == character)
                    .count();
                if length >= 3 {
                    fence = Some((character, length));
                    return String::new();
                }
            }
            visible
        })
        .collect()
}

/// Removes active HTML-comment bytes from one line and retains its visible tail.
fn strip_html_comments_line(line: &str, in_comment: &mut bool) -> String {
    let mut remaining = line;
    let mut visible = String::new();
    loop {
        if *in_comment {
            let Some(end) = remaining.find("-->") else {
                return visible;
            };
            *in_comment = false;
            remaining = remaining
                .get(end.saturating_add(3)..)
                .expect("comment marker is a UTF-8 boundary");
        }
        let Some(start) = remaining.find("<!--") else {
            visible.push_str(remaining);
            return visible;
        };
        visible.push_str(
            remaining
                .get(..start)
                .expect("comment marker is a UTF-8 boundary"),
        );
        *in_comment = true;
        remaining = remaining
            .get(start.saturating_add(4)..)
            .expect("comment marker is a UTF-8 boundary");
    }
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
                    ErrorKind::InvalidInput,
                    "Mechanical checks must be an array",
                ));
            }
            None => vec![Value::Object(object)],
        },
        _ => {
            return Err(fail(
                ErrorKind::InvalidInput,
                "Mechanical checks JSON must be an array or object",
            ));
        }
    };
    values
        .into_iter()
        .map(|value| {
            let input: MechanicalInput = from_value(value).map_err(|error| {
                caused_by(
                    ErrorKind::InvalidInput,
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
                        ErrorKind::InvalidInput,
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::{
        CheckResult, Comparison, ComparisonKind, Genre, Glossary, ReadingUnit,
        state::{build_state, contains_changed_internal_link},
    };

    use super::validate_persisted_finding_defaults;

    #[test]
    fn rustdoc_external_inline_link_does_not_require_resolver_coverage() {
        assert!(!contains_changed_internal_link(
            "/// See [guide](https://example.org).",
            &[1],
            true,
        ));
    }

    #[test]
    fn rustdoc_inline_code_brackets_do_not_require_resolver_coverage() {
        assert!(!contains_changed_internal_link(
            "/// Index `items[0]` safely.",
            &[1],
            true,
        ));
    }

    #[test]
    fn rustdoc_matching_multi_backtick_code_spans_hide_brackets() {
        assert!(!contains_changed_internal_link(
            "/// Index `` `items[0]` `` safely.",
            &[1],
            true,
        ));
    }

    #[test]
    fn rustdoc_escaped_shortcut_brackets_are_not_links() {
        assert!(!contains_changed_internal_link(
            r"/// See \[MissingType].",
            &[1],
            true,
        ));
    }

    #[test]
    fn rustdoc_unresolved_shortcut_link_requires_resolver_coverage() {
        assert!(contains_changed_internal_link(
            "/// See [`MissingType`].",
            &[1],
            true,
        ));
    }

    #[test]
    fn glossary_rejected_alias_matching_uses_unicode_case_folding() {
        let glossary = Glossary {
            rejected_aliases: std::iter::once(("équipe".to_owned(), "équipe".to_owned())).collect(),
            ..Glossary::default()
        };
        let state = build_state(
            Comparison {
                kind: ComparisonKind::Files,
                base_revision: "empty-baseline".to_owned(),
                head_revision: None,
                base_ref: None,
                head_ref: None,
                repository: None,
                merge_base: None,
            },
            vec![ReadingUnit {
                source_path: "guide.md".to_owned(),
                genre: Genre::ApiReference,
                baseline: String::new(),
                content: "Équipe works.\n".to_owned(),
                content_sha256: "snapshot".to_owned(),
                changed_head_lines: vec![1],
                changed_baseline_lines: Vec::new(),
            }],
            Vec::new(),
            &glossary,
            Vec::new(),
            false,
        )
        .expect("the glossary check can evaluate the reading unit");
        let check = state
            .checks
            .iter()
            .find(|check| check.name == "glossary")
            .expect("the supplied glossary produces a check result");
        assert_eq!(check.outcome, CheckResult::Violated);
    }

    #[test]
    fn comparison_preserves_explicit_null_but_rejects_omitted_options() {
        let mut comparison = json!({
            "kind": "files",
            "baseRevision": "empty-baseline",
            "headRevision": null,
            "baseRef": null,
            "headRef": null,
            "repository": null,
            "mergeBase": null
        });
        let parsed: Comparison =
            serde_json::from_value(comparison.clone()).expect("explicit null is valid");
        assert_eq!(parsed.head_revision, None);

        comparison
            .as_object_mut()
            .expect("comparison fixture is an object")
            .remove("headRevision");
        let error = serde_json::from_value::<Comparison>(comparison)
            .expect_err("persisted comparison cannot omit optional keys");
        assert!(error.to_string().contains("headRevision"));
    }

    #[test]
    fn persisted_findings_require_human_disposition_fields() {
        let error = validate_persisted_finding_defaults(&json!({
            "findings": [{
                "actionable": true,
                "rejectionLevel": false
            }]
        }))
        .unwrap_err();
        assert!(error.to_string().contains("dismissed"));
    }
}
