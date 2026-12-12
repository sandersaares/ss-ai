//! Evidence validation and deterministic decision-state transitions.

use ohno::AppError;
use serde_json::{Value, from_value};
use ss_ai_runtime::{ErrorKind, caused_by, fail};
use std::collections::BTreeSet;

use crate::prose::{extract_change_prose, is_rust_source, rust_doc_comment_lines, word_count};
use crate::{
    AuditState, Axis, CheckId, CheckOutcome, CheckResult, EvidenceSnapshot, EvidenceSpan,
    FeedbackDisposition, FeedbackRecord, Finding, FindingsInput, MechanicalStatus,
    RejectionConfirmation, SemanticReviewStatus, Verdict, VerdictValue,
};

/// Derives Mechanical Status from explicit per-check outcomes in priority order.
#[must_use]
pub(crate) fn mechanical_status(checks: &[CheckOutcome]) -> MechanicalStatus {
    if checks
        .iter()
        .any(|check| check.outcome == CheckResult::Violated)
    {
        MechanicalStatus::Fail
    } else if checks.iter().any(|check| {
        matches!(
            check.outcome,
            CheckResult::Unavailable | CheckResult::Errored
        )
    }) {
        MechanicalStatus::Incomplete
    } else {
        MechanicalStatus::Pass
    }
}

/// Recomputes the five mutually exclusive verdict rules from active findings.
#[must_use]
pub(crate) fn verdict(state: &AuditState) -> Verdict {
    if state.semantic_review_status == SemanticReviewStatus::NotRun {
        return make_verdict(VerdictValue::NotAssessed, false, 1);
    }
    let active = state
        .findings
        .iter()
        .filter(|finding| !finding.dismissed)
        .collect::<Vec<_>>();
    if active.iter().any(|finding| {
        finding
            .human_confirmed_rejection
            .as_ref()
            .is_some_and(|confirmation| {
                confirmation.finding_id == finding.finding_id
                    && confirmation.reader_consequence == finding.reader_consequence
            })
    }) {
        return make_verdict(VerdictValue::RejectNotUnderstandableEnough, false, 2);
    }
    if active.iter().any(|finding| finding.rejection_level) {
        return make_verdict(VerdictValue::TargetedEditsNeeded, true, 3);
    }
    if active.iter().any(|finding| finding.actionable) {
        return make_verdict(VerdictValue::TargetedEditsNeeded, false, 4);
    }
    make_verdict(VerdictValue::NoMaterialIssueFound, false, 5)
}

/// Builds a verdict without allowing flags from producer input to select a different rule.
fn make_verdict(value: VerdictValue, rejection_recommended: bool, rule: u8) -> Verdict {
    Verdict {
        value,
        rejection_recommended,
        rule,
    }
}

/// Parses, validates, and installs one completed semantic review producer result.
pub(crate) fn validate_findings(
    state: &mut AuditState,
    payload: Value,
    semantic_review_completed: bool,
) -> Result<usize, AppError> {
    if !state.feedback.is_empty() {
        return Err(fail(
            ErrorKind::InvalidState,
            "Cannot replace findings after human feedback has been recorded",
        ));
    }
    let explicit_incomplete = payload
        .as_object()
        .and_then(|object| object.get("semanticReviewCompleted"))
        .is_some_and(|value| value.as_bool() == Some(false));
    if explicit_incomplete {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Semantic review wrapper explicitly reports incomplete review",
        ));
    }
    let payload = normalize_findings_payload(payload, semantic_review_completed)?;
    if payload.schema_version != 1 {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Unsupported findings schema version {}",
                payload.schema_version
            ),
        ));
    }
    if !semantic_review_completed && !payload.semantic_review_completed {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Semantic review completion must be explicit",
        ));
    }
    if payload.checks_run.is_empty() {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Completed semantic reviews require non-empty checksRun",
        ));
    }
    let checks_run =
        payload
            .checks_run
            .iter()
            .try_fold(BTreeSet::new(), |mut checks, check_id| {
                if checks.insert(check_id.as_str()) {
                    Ok(checks)
                } else {
                    Err(fail(
                        ErrorKind::InvalidInput,
                        format!("Duplicate checksRun entry {}", check_id.as_str()),
                    ))
                }
            })?;
    let mut finding_ids = BTreeSet::new();
    for finding in &payload.findings {
        if !finding_ids.insert(&finding.finding_id) {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!("Duplicate finding ID {}", finding.finding_id),
            ));
        }
        if !checks_run.contains(finding.check_id.as_str()) {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!(
                    "Finding checkId {} is not listed in checksRun",
                    finding.check_id.as_str()
                ),
            ));
        }
        validate_finding(state, finding)?;
    }
    state.semantic_review_status = SemanticReviewStatus::Completed;
    state.findings = payload.findings;
    state.mechanical_status = mechanical_status(&state.checks);
    state.verdict = verdict(state);
    Ok(state.findings.len())
}

/// Parses the producer wrapper and reports incomplete legacy array payloads.
fn normalize_findings_payload(
    payload: Value,
    completed_flag: bool,
) -> Result<FindingsInput, AppError> {
    match payload {
        Value::Array(findings) => {
            let checks = findings
                .iter()
                .filter_map(|finding| finding.get("checkId").and_then(Value::as_str))
                .map(str::to_owned)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(Value::String)
                .collect();
            from_value(Value::Object(
                [
                    ("schemaVersion".to_owned(), Value::from(1)),
                    (
                        "semanticReviewCompleted".to_owned(),
                        Value::from(completed_flag),
                    ),
                    ("checksRun".to_owned(), Value::Array(checks)),
                    ("findings".to_owned(), Value::Array(findings)),
                ]
                .into_iter()
                .collect(),
            ))
        }
        value => from_value(value),
    }
    .map_err(|error| {
        caused_by(
            ErrorKind::InvalidInput,
            "Cannot parse semantic findings payload",
            error,
        )
        .into()
    })
}

/// Checks mechanically verifiable finding contracts and exact source evidence.
///
/// The producer remains responsible for semantic claims and rewrite fidelity.
pub(crate) fn validate_finding(state: &AuditState, finding: &Finding) -> Result<(), AppError> {
    if finding.finding_id.trim().is_empty() {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Finding ID must not be empty",
        ));
    }
    if finding.reader_consequence.trim().is_empty() {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Finding reader consequence must not be empty",
        ));
    }
    if finding.axis != finding.check_id.axis() {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Finding checkId {} does not match axis {:?}",
                finding.check_id.as_str(),
                finding.axis
            ),
        ));
    }
    if finding.human_confirmed_rejection.is_some() {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Automated findings cannot confirm rejection",
        ));
    }
    validate_span(state, &finding.evidence)?;
    for evidence in &finding.supporting_evidence {
        validate_supporting_span(state, evidence)?;
    }
    if requires_distinct_supporting_evidence(finding.check_id) {
        if finding.supporting_evidence.is_empty() {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!(
                    "Finding checkId {} requires supporting evidence",
                    finding.check_id.as_str()
                ),
            ));
        }
        if !finding
            .supporting_evidence
            .iter()
            .any(|evidence| !same_evidence_location(evidence, &finding.evidence))
        {
            return Err(fail(
                ErrorKind::InvalidInput,
                format!(
                    "Finding checkId {} requires supporting evidence distinct from primary evidence",
                    finding.check_id.as_str()
                ),
            ));
        }
    }
    if finding.axis == Axis::Concision {
        if finding.preserved_claims.is_empty() {
            return Err(fail(
                ErrorKind::InvalidInput,
                "Concision findings require preserved claims",
            ));
        }
        let rewrite = finding.proposed_rewrite.as_deref().ok_or_else(|| {
            fail(
                ErrorKind::InvalidInput,
                "Concision findings require a proposed rewrite",
            )
        })?;
        let rewrite_words = word_count(&extract_change_prose(rewrite));
        let evidence_words = word_count(&extract_change_prose(&finding.evidence.quote));
        if rewrite_words >= evidence_words {
            return Err(fail(
                ErrorKind::InvalidInput,
                "Concision rewrite must contain fewer prose words than its evidence",
            ));
        }
    }
    if let Some(provisional) = &finding.provisional_concept {
        if provisional.name.trim().is_empty() {
            return Err(fail(
                ErrorKind::InvalidInput,
                "A provisional concept requires a name",
            ));
        }
        validate_supporting_span(state, &provisional.definition)?;
        if provisional.competing_usages.len() < 2 {
            return Err(fail(
                ErrorKind::InvalidInput,
                "A provisional concept requires at least two competing usages",
            ));
        }
        for usage in &provisional.competing_usages {
            validate_supporting_span(state, usage)?;
        }
    }
    if finding.axis == Axis::Terminology
        && finding.canonical_term.is_none()
        && finding.provisional_concept.is_none()
    {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Terminology findings require a canonical term or provisional concept",
        ));
    }
    if finding
        .canonical_term
        .as_ref()
        .is_some_and(|term| term.trim().is_empty())
    {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Terminology canonical terms must not be empty",
        ));
    }
    Ok(())
}

/// Selects checks whose relational conclusion depends on a second distinct span.
const fn requires_distinct_supporting_evidence(check_id: CheckId) -> bool {
    matches!(
        check_id,
        CheckId::FactualContradiction
            | CheckId::SynonymDrift
            | CheckId::TermOverloading
            | CheckId::UnqualifiedGenericTerm
            | CheckId::ScatteredReconciliation
    )
}

/// Compares source coordinates without treating quote text as location identity.
fn same_evidence_location(left: &EvidenceSpan, right: &EvidenceSpan) -> bool {
    left.source_path == right.source_path
        && left.snapshot == right.snapshot
        && left.start_line == right.start_line
        && left.end_line == right.end_line
        && left.start_column == right.start_column
        && left.end_column == right.end_column
}

/// Verifies that an evidence range belongs to the named snapshot and exactly matches its quote.
pub(crate) fn validate_span(state: &AuditState, span: &EvidenceSpan) -> Result<(), AppError> {
    if span.snapshot != EvidenceSnapshot::Head {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Primary evidence must select the audited head snapshot",
        ));
    }
    let unit = state
        .reading_units
        .iter()
        .find(|unit| unit.source_path == span.source_path)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidInput,
                format!("Evidence source path is not audited: {}", span.source_path),
            )
        })?;
    validate_span_content(&unit.content, span)?;
    if is_rust_source(&unit.source_path)
        && !rust_doc_comment_lines(&unit.content)
            .get(span.start_line.get().saturating_sub(1)..=span.end_line.get().saturating_sub(1))
            .is_some_and(|lines| lines.iter().all(|line| *line))
    {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Primary Rust evidence must quote documentation-comment lines",
        ));
    }
    Ok(())
}

/// Validates non-primary evidence against audited units or retained supporting snapshots.
fn validate_supporting_span(state: &AuditState, span: &EvidenceSpan) -> Result<(), AppError> {
    let content = state
        .reading_units
        .iter()
        .find(|unit| unit.source_path == span.source_path)
        .map(|unit| match span.snapshot {
            EvidenceSnapshot::Head => unit.content.as_str(),
            EvidenceSnapshot::Baseline => unit.baseline.as_str(),
        })
        .or_else(|| {
            (span.snapshot == EvidenceSnapshot::Head)
                .then(|| {
                    state
                        .supporting_sources
                        .iter()
                        .find(|source| source.source_path == span.source_path)
                        .map(|source| source.content.as_str())
                })
                .flatten()
        })
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidInput,
                format!("Evidence source path is not audited: {}", span.source_path),
            )
        })?;
    validate_span_content(content, span)
}

/// Verifies one exact quote against a selected complete source snapshot.
fn validate_span_content(content: &str, span: &EvidenceSpan) -> Result<(), AppError> {
    if span.end_line < span.start_line {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Evidence ranges are one-based and ordered",
        ));
    }
    let selected = selected_text(content, span).ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            "Evidence range is outside its source document",
        )
    })?;
    if selected.replace("\r\n", "\n") != span.quote.replace("\r\n", "\n") {
        return Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Evidence quote does not match {}:{}:{}",
                span.source_path,
                span.start_line.get(),
                span.start_column.get()
            ),
        ));
    }
    Ok(())
}

/// Selects exact UTF-8 characters from an inclusive one-based line and column range.
fn selected_text(source: &str, span: &EvidenceSpan) -> Option<String> {
    let start_line = span.start_line.get();
    let end_line = span.end_line.get();
    let start_column = span.start_column.get();
    let end_column = span.end_column.get();
    let mut lines = source.lines().skip(start_line.checked_sub(1)?);
    let first = lines.next()?;
    if start_column > first.chars().count() {
        return None;
    }
    if start_line == end_line {
        let length = first.chars().count();
        let start = start_column.checked_sub(1)?;
        if end_column > length || start >= end_column {
            return None;
        }
        return Some(
            first
                .chars()
                .skip(start)
                .take(end_column.saturating_sub(start))
                .collect(),
        );
    }
    let mut selected = first
        .chars()
        .skip(start_column.checked_sub(1)?)
        .collect::<String>();
    for _ in start_line.saturating_add(1)..end_line {
        selected.push('\n');
        selected.push_str(lines.next()?);
    }
    let last = lines.next()?;
    if end_column > last.chars().count() {
        return None;
    }
    selected.push('\n');
    selected.extend(last.chars().take(end_column));
    Some(selected)
}

/// Applies explicit human dispositions and invalidates stale consequence bindings after edits.
pub(crate) fn record_feedback(
    state: &mut AuditState,
    records: Vec<FeedbackRecord>,
) -> Result<usize, AppError> {
    require_completed_semantic_review(state)?;
    for record in &records {
        if record.disposition == FeedbackDisposition::ConfirmedReject {
            let rationale = if let Some(confirmation) = &record.confirm_rejection {
                confirmation.rationale.as_str()
            } else {
                record.rationale.as_str()
            };
            if rationale.trim().is_empty() {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    "Rejection confirmation requires a nonblank rationale",
                ));
            }
        }
    }
    let mut next_findings = state.findings.clone();
    for record in &records {
        if record.disposition == FeedbackDisposition::Missed {
            let missed = record.missed_finding.as_ref().ok_or_else(|| {
                fail(
                    ErrorKind::InvalidInput,
                    "Missed feedback requires a missed finding",
                )
            })?;
            if missed.finding_id != record.finding_id {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    "Missed finding ID does not match feedback finding ID",
                ));
            }
            if next_findings
                .iter()
                .any(|finding| finding.finding_id == record.finding_id)
            {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    format!("Feedback finding ID already exists: {}", record.finding_id),
                ));
            }
            if missed.dismissed {
                return Err(fail(
                    ErrorKind::InvalidInput,
                    "Missed findings cannot be dismissed",
                ));
            }
            validate_finding(state, missed)?;
            next_findings.push(missed.clone());
            continue;
        }
        let position = next_findings
            .iter()
            .position(|finding| finding.finding_id == record.finding_id)
            .ok_or_else(|| {
                fail(
                    ErrorKind::InvalidInput,
                    format!("Feedback references unknown finding {}", record.finding_id),
                )
            })?;
        match record.disposition {
            FeedbackDisposition::Kept => {}
            FeedbackDisposition::Dismissed => {
                let finding = next_findings
                    .get_mut(position)
                    .expect("position was validated");
                finding.dismissed = true;
                finding.human_confirmed_rejection = None;
            }
            FeedbackDisposition::Edited => {
                let replacement = record.replacement.as_ref().ok_or_else(|| {
                    fail(
                        ErrorKind::InvalidInput,
                        "Edited feedback requires replacement fields",
                    )
                })?;
                let original = next_findings.get(position).expect("position was validated");
                let mut candidate = original.clone();
                candidate.summary.clone_from(&replacement.summary);
                candidate
                    .reader_consequence
                    .clone_from(&replacement.reader_consequence);
                candidate
                    .proposed_rewrite
                    .clone_from(&replacement.proposed_rewrite);
                candidate.human_confirmed_rejection = None;
                candidate.dismissed = false;
                validate_finding(state, &candidate)?;
                *next_findings
                    .get_mut(position)
                    .expect("position was validated") = candidate;
            }
            FeedbackDisposition::ConfirmedReject => {
                let finding = next_findings.get(position).expect("position was validated");
                let owned_confirmation;
                let confirmation = if let Some(confirmation) = &record.confirm_rejection {
                    confirmation
                } else {
                    let consequence = record.confirmed_consequence.as_deref().ok_or_else(|| {
                        fail(
                            ErrorKind::InvalidInput,
                            "Rejection confirmation requires an exact consequence binding",
                        )
                    })?;
                    owned_confirmation = RejectionConfirmation {
                        finding_id: record.finding_id.clone(),
                        reader_consequence: consequence.to_owned(),
                        rationale: record.rationale.clone(),
                    };
                    &owned_confirmation
                };
                if confirmation.finding_id != finding.finding_id
                    || confirmation.reader_consequence != finding.reader_consequence
                {
                    return Err(fail(
                        ErrorKind::InvalidInput,
                        "Rejection confirmation does not match finding ID and consequence",
                    ));
                }
                let finding = next_findings
                    .get_mut(position)
                    .expect("position was validated");
                finding.human_confirmed_rejection = Some(confirmation.clone());
                finding.dismissed = false;
            }
            FeedbackDisposition::Missed => unreachable!("missed feedback was handled above"),
        }
    }
    state.findings = next_findings;
    state.feedback.extend(records);
    state.verdict = verdict(state);
    Ok(state.feedback.len())
}

/// Prevents feedback from replacing or extending a semantic review that never ran.
pub(crate) fn require_completed_semantic_review(state: &AuditState) -> Result<(), AppError> {
    if state.semantic_review_status != SemanticReviewStatus::Completed {
        return Err(fail(
            ErrorKind::InvalidState,
            "Feedback requires a completed semantic review",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use crate::model::{
        AuditState, Axis, CheckId, CheckOutcome, CheckResult, Comparison, ComparisonKind,
        EditedFinding, EvidenceSnapshot, EvidenceSpan, FeedbackDisposition, FeedbackRecord,
        Finding, FindingsInput, Genre, MechanicalStatus, ProvisionalConcept, ReadingUnit,
        RejectionConfirmation, SemanticReviewStatus, SupportingSource, Verdict, VerdictValue,
    };

    use super::{mechanical_status, record_feedback, validate_finding, verdict};

    fn state() -> AuditState {
        AuditState {
            state_version: 2,
            comparison: Comparison {
                kind: ComparisonKind::Files,
                base_revision: "empty".to_owned(),
                head_revision: None,
                base_ref: None,
                head_ref: None,
                repository: None,
                merge_base: None,
            },
            reading_units: vec![
                ReadingUnit {
                    source_path: "one.md".to_owned(),
                    genre: Genre::DesignDoc,
                    baseline: String::new(),
                    content: "The owner acts.\nAnother line.\n".to_owned(),
                    content_sha256: String::new(),
                    changed_head_lines: vec![1],
                    changed_baseline_lines: vec![],
                },
                ReadingUnit {
                    source_path: "two.md".to_owned(),
                    genre: Genre::DesignDoc,
                    baseline: String::new(),
                    content: "The worker follows.\n".to_owned(),
                    content_sha256: String::new(),
                    changed_head_lines: vec![1],
                    changed_baseline_lines: vec![],
                },
            ],
            supporting_sources: vec![],
            checks: vec![],
            metrics: vec![],
            triggers: vec![],
            semantic_review_status: SemanticReviewStatus::NotRun,
            findings: vec![],
            feedback: vec![],
            mechanical_status: MechanicalStatus::Pass,
            verdict: Verdict {
                value: VerdictValue::NotAssessed,
                rejection_recommended: false,
                rule: 1,
            },
            diagnostics: vec![],
        }
    }

    #[test]
    fn cross_document_evidence_is_independently_validated() {
        let mut audit = state();
        let finding = Finding {
            finding_id: "reader-1".to_owned(),
            axis: Axis::ReaderEffort,
            check_id: CheckId::HiddenActor,
            summary: "Clarify actors".to_owned(),
            reader_consequence: "Readers cannot connect actor roles.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };
        validate_finding(&audit, &finding).unwrap();
        audit.semantic_review_status = SemanticReviewStatus::Completed;
        audit.findings.push(finding);
        assert_eq!(verdict(&audit).value, VerdictValue::TargetedEditsNeeded);
    }

    fn span(path: &str, quote: &str, start: usize, end: usize) -> EvidenceSpan {
        EvidenceSpan {
            source_path: path.to_owned(),
            snapshot: EvidenceSnapshot::Head,
            quote: quote.to_owned(),
            start_line: NonZeroUsize::MIN,
            end_line: NonZeroUsize::MIN,
            start_column: NonZeroUsize::new(start).unwrap(),
            end_column: NonZeroUsize::new(end).unwrap(),
        }
    }

    #[test]
    fn every_canonical_check_accepts_its_parent_axis() {
        let audit = state();
        for (check_id, axis) in [
            (CheckId::FactualContradiction, Axis::Accuracy),
            (CheckId::LosslessBloat, Axis::Concision),
            (CheckId::SynonymDrift, Axis::Terminology),
            (CheckId::TermOverloading, Axis::Terminology),
            (CheckId::UnqualifiedGenericTerm, Axis::Terminology),
            (CheckId::StiltedTerminology, Axis::Terminology),
            (CheckId::HiddenActor, Axis::ReaderEffort),
            (CheckId::AmbiguousLifecycleBoundary, Axis::ReaderEffort),
            (CheckId::ScatteredReconciliation, Axis::ReaderEffort),
        ] {
            let finding = Finding {
                finding_id: check_id.as_str().to_owned(),
                axis,
                check_id,
                summary: "The passage creates reader effort.".to_owned(),
                reader_consequence: "The reader may make the wrong decision.".to_owned(),
                evidence: span("one.md", "The owner acts.", 1, 15),
                proposed_rewrite: (axis == Axis::Concision).then(|| "Owner acts.".to_owned()),
                preserved_claims: if axis == Axis::Concision {
                    vec!["The owner acts.".to_owned()]
                } else {
                    Vec::new()
                },
                canonical_term: (axis == Axis::Terminology).then(|| "owner".to_owned()),
                provisional_concept: None,
                supporting_evidence: if super::requires_distinct_supporting_evidence(check_id) {
                    vec![span("two.md", "The worker follows.", 1, 19)]
                } else {
                    vec![]
                },
                actionable: true,
                rejection_level: false,
                human_confirmed_rejection: None,
                dismissed: false,
            };

            validate_finding(&audit, &finding).unwrap();
        }
    }

    #[test]
    fn check_id_rejects_an_axis_mismatch() {
        let audit = state();
        let finding = Finding {
            finding_id: "mismatch".to_owned(),
            axis: Axis::Accuracy,
            check_id: CheckId::HiddenActor,
            summary: "The actor is hidden.".to_owned(),
            reader_consequence: "The reader cannot identify responsibility.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };

        let error = validate_finding(&audit, &finding).unwrap_err();
        assert!(error.to_string().contains("checkId hidden-actor"));
    }

    #[test]
    fn findings_input_rejects_unknown_check_ids() {
        let finding = serde_json::json!({
            "findingId": "unknown",
            "checkId": "not-a-check",
            "axis": "accuracy",
            "summary": "A contradiction.",
            "readerConsequence": "The reader may make the wrong choice.",
            "evidence": {
                "sourcePath": "one.md",
                "quote": "The owner acts.",
                "startLine": 1,
                "endLine": 1,
                "startColumn": 1,
                "endColumn": 15
            }
        });
        let invalid_finding = serde_json::json!({
            "schemaVersion": 1,
            "semanticReviewCompleted": true,
            "checksRun": [],
            "findings": [finding]
        });
        serde_json::from_value::<FindingsInput>(invalid_finding).unwrap_err();

        let invalid_checks_run = serde_json::json!({
            "schemaVersion": 1,
            "semanticReviewCompleted": true,
            "checksRun": ["not-a-check"],
            "findings": []
        });
        serde_json::from_value::<FindingsInput>(invalid_checks_run).unwrap_err();
    }

    #[test]
    fn completed_review_requires_non_empty_checks_run() {
        let mut audit = state();
        let error = super::validate_findings(
            &mut audit,
            serde_json::json!({
                "schemaVersion": 1,
                "semanticReviewCompleted": true,
                "checksRun": [],
                "findings": []
            }),
            false,
        )
        .unwrap_err();

        assert!(error.to_string().contains("non-empty checksRun"));
        assert_eq!(audit.semantic_review_status, SemanticReviewStatus::NotRun);
    }

    #[test]
    fn completed_review_rejects_duplicate_checks_run_entries() {
        let mut audit = state();
        let error = super::validate_findings(
            &mut audit,
            serde_json::json!({
                "schemaVersion": 1,
                "semanticReviewCompleted": true,
                "checksRun": ["hidden-actor", "hidden-actor"],
                "findings": []
            }),
            false,
        )
        .unwrap_err();

        assert!(error.to_string().contains("Duplicate checksRun entry"));
    }

    #[test]
    fn completed_review_rejects_explicit_false_even_with_flag() {
        let mut audit = state();
        let error = super::validate_findings(
            &mut audit,
            serde_json::json!({
                "schemaVersion": 1,
                "semanticReviewCompleted": false,
                "checksRun": ["hidden-actor"],
                "findings": []
            }),
            true,
        )
        .unwrap_err();

        assert!(error.to_string().contains("explicitly reports incomplete"));
        assert_eq!(audit.semantic_review_status, SemanticReviewStatus::NotRun);
    }

    #[test]
    fn completed_review_rejects_finding_from_unlisted_check() {
        let mut audit = state();
        let error = super::validate_findings(
            &mut audit,
            serde_json::json!({
                "schemaVersion": 1,
                "semanticReviewCompleted": true,
                "checksRun": ["stilted-terminology"],
                "findings": [{
                    "findingId": "actor",
                    "axis": "readerEffort",
                    "checkId": "hidden-actor",
                    "summary": "Name the actor.",
                    "readerConsequence": "The reader cannot identify responsibility.",
                    "evidence": {
                        "sourcePath": "one.md",
                        "quote": "The owner acts.",
                        "startLine": 1,
                        "endLine": 1,
                        "startColumn": 1,
                        "endColumn": 15
                    }
                }]
            }),
            false,
        )
        .unwrap_err();

        assert!(error.to_string().contains("not listed in checksRun"));
    }

    #[test]
    fn relational_finding_requires_supporting_evidence() {
        let audit = state();
        let finding = Finding {
            finding_id: "contradiction".to_owned(),
            axis: Axis::Accuracy,
            check_id: CheckId::FactualContradiction,
            summary: "The claims disagree.".to_owned(),
            reader_consequence: "The reader may rely on incompatible claims.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };

        let error = validate_finding(&audit, &finding).unwrap_err();
        assert!(error.to_string().contains("requires supporting evidence"));
    }

    #[test]
    fn comparative_supporting_evidence_can_select_the_baseline_snapshot() {
        let mut audit = state();
        audit
            .reading_units
            .first_mut()
            .expect("fixture has a reading unit")
            .baseline = "The previous owner acted.\n".to_owned();
        let mut supporting = span("one.md", "The previous owner acted.", 1, 25);
        supporting.snapshot = EvidenceSnapshot::Baseline;
        let finding = Finding {
            finding_id: "removed-definition".to_owned(),
            axis: Axis::Accuracy,
            check_id: CheckId::FactualContradiction,
            summary: "A definition was removed.".to_owned(),
            reader_consequence: "The remaining use lacks its definition.".to_owned(),
            evidence: span("two.md", "The worker follows.", 1, 19),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![supporting],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };
        validate_finding(&audit, &finding).unwrap();
    }

    #[test]
    fn relational_finding_rejects_supporting_evidence_at_primary_location() {
        let audit = state();
        let primary = span("one.md", "The owner acts.", 1, 15);
        let finding = Finding {
            finding_id: "contradiction".to_owned(),
            axis: Axis::Accuracy,
            check_id: CheckId::FactualContradiction,
            summary: "The claims disagree.".to_owned(),
            reader_consequence: "The reader may rely on incompatible claims.".to_owned(),
            evidence: primary.clone(),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![primary],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };

        let error = validate_finding(&audit, &finding).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("requires supporting evidence distinct")
        );
    }

    #[test]
    fn report_finding_header_names_check_id_and_axis() {
        let mut audit = state();
        audit
            .reading_units
            .first_mut()
            .expect("fixture has a reading unit")
            .content = "See [site](target.md).\n".to_owned();
        audit.semantic_review_status = SemanticReviewStatus::Completed;
        audit.findings.push(Finding {
            finding_id: "actor".to_owned(),
            axis: Axis::ReaderEffort,
            check_id: CheckId::HiddenActor,
            summary: "Name the actor.".to_owned(),
            reader_consequence: "The reader cannot identify responsibility.".to_owned(),
            evidence: span("one.md", "See [site](target.md).", 1, 22),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: Some("responsible owner".to_owned()),
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        });

        let report = crate::report::render(&audit);
        assert!(report.contains("**[readerEffort / hidden-actor] actor**"));
        assert!(report.contains("Canonical term: responsible owner"));
        assert!(report.contains("`one.md:1:1-1:22`; head; changed"));
        assert!(report.contains("    See [site](target.md)."));
        assert!(report.contains("    ```text"));
    }

    #[test]
    fn mechanical_status_prioritizes_verified_violation_over_missing_coverage() {
        let checks = [
            CheckOutcome {
                name: "links".to_owned(),
                outcome: CheckResult::Violated,
                detail: "Broken introduced link".to_owned(),
            },
            CheckOutcome {
                name: "symbols".to_owned(),
                outcome: CheckResult::Errored,
                detail: "Resolver crashed".to_owned(),
            },
        ];
        assert_eq!(mechanical_status(&checks), MechanicalStatus::Fail);
        assert_eq!(
            mechanical_status(std::slice::from_ref(&checks[1])),
            MechanicalStatus::Incomplete
        );
    }

    #[test]
    fn evidence_columns_are_bounded_by_each_selected_line() {
        let audit = state();
        for span in [
            EvidenceSpan {
                source_path: "one.md".to_owned(),
                snapshot: EvidenceSnapshot::Head,
                quote: "The owner acts.".to_owned(),
                start_line: NonZeroUsize::MIN,
                end_line: NonZeroUsize::MIN,
                start_column: NonZeroUsize::new(16).unwrap(),
                end_column: NonZeroUsize::new(16).unwrap(),
            },
            EvidenceSpan {
                source_path: "one.md".to_owned(),
                snapshot: EvidenceSnapshot::Head,
                quote: "The owner acts.".to_owned(),
                start_line: NonZeroUsize::MIN,
                end_line: NonZeroUsize::new(2).unwrap(),
                start_column: NonZeroUsize::MIN,
                end_column: NonZeroUsize::new(14).unwrap(),
            },
        ] {
            assert!(
                validate_finding(
                    &audit,
                    &Finding {
                        finding_id: "range".to_owned(),
                        axis: Axis::ReaderEffort,
                        check_id: CheckId::HiddenActor,
                        summary: "Invalid range".to_owned(),
                        reader_consequence: "The evidence is outside the document.".to_owned(),
                        evidence: span,
                        proposed_rewrite: None,
                        preserved_claims: vec![],
                        canonical_term: None,
                        provisional_concept: None,
                        supporting_evidence: vec![],
                        actionable: true,
                        rejection_level: false,
                        human_confirmed_rejection: None,
                        dismissed: false,
                    },
                )
                .is_err()
            );
        }
    }

    #[test]
    fn multiline_evidence_accepts_equivalent_crlf_quotes() {
        let mut audit = state();
        let unit = audit
            .reading_units
            .first_mut()
            .expect("fixture has a reading unit");
        unit.content = "First line.\r\nSecond line.\r\n".to_owned();
        let span = EvidenceSpan {
            source_path: "one.md".to_owned(),
            snapshot: EvidenceSnapshot::Head,
            quote: "First line.\r\nSecond line.".to_owned(),
            start_line: NonZeroUsize::MIN,
            end_line: NonZeroUsize::new(2).unwrap(),
            start_column: NonZeroUsize::MIN,
            end_column: NonZeroUsize::new(12).unwrap(),
        };
        super::validate_span_content(&unit.content, &span).unwrap();
    }

    #[test]
    fn mismatched_supporting_evidence_is_rejected() {
        let audit = state();
        let finding = Finding {
            finding_id: "contradiction".to_owned(),
            axis: Axis::Accuracy,
            check_id: CheckId::FactualContradiction,
            summary: "The claims disagree.".to_owned(),
            reader_consequence: "The reader may rely on incompatible claims.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![span("two.md", "The worker leads.", 1, 16)],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };
        let error = validate_finding(&audit, &finding).unwrap_err();
        assert!(error.to_string().contains("Evidence quote does not match"));
    }

    #[test]
    fn rejection_confirmation_requires_rationale_without_mutation() {
        let mut audit = state();
        audit.semantic_review_status = SemanticReviewStatus::Completed;
        audit.findings.push(Finding {
            finding_id: "reject-1".to_owned(),
            axis: Axis::ReaderEffort,
            check_id: CheckId::HiddenActor,
            summary: "The actors are ambiguous.".to_owned(),
            reader_consequence: "The reader may assign work to the owner.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: true,
            human_confirmed_rejection: None,
            dismissed: false,
        });
        let original_verdict = audit.verdict.clone();

        for record in [
            FeedbackRecord {
                finding_id: "reject-1".to_owned(),
                disposition: FeedbackDisposition::ConfirmedReject,
                missed_finding: None,
                replacement: None,
                confirm_rejection: None,
                confirmed_consequence: Some("The reader may assign work to the owner.".to_owned()),
                rationale: " \n ".to_owned(),
            },
            FeedbackRecord {
                finding_id: "reject-1".to_owned(),
                disposition: FeedbackDisposition::ConfirmedReject,
                missed_finding: None,
                replacement: None,
                confirm_rejection: Some(RejectionConfirmation {
                    finding_id: "reject-1".to_owned(),
                    reader_consequence: "The reader may assign work to the owner.".to_owned(),
                    rationale: String::new(),
                }),
                confirmed_consequence: None,
                rationale: "The outer rationale cannot replace the nested rationale.".to_owned(),
            },
        ] {
            record_feedback(&mut audit, vec![record]).unwrap_err();
            assert_eq!(
                audit.verdict.value, original_verdict.value,
                "blank rationale must not select the rejection verdict"
            );
            assert!(
                audit
                    .findings
                    .first()
                    .unwrap()
                    .human_confirmed_rejection
                    .is_none()
            );
            assert!(audit.feedback.is_empty());
        }
    }

    #[test]
    fn verdict_feedback_state_machine_preserves_exact_confirmation_binding() {
        let mut audit = state();
        assert_eq!(verdict(&audit).value, VerdictValue::NotAssessed);
        audit.semantic_review_status = SemanticReviewStatus::Completed;
        assert_eq!(verdict(&audit).value, VerdictValue::NoMaterialIssueFound);
        audit.findings.push(Finding {
            finding_id: "reject-1".to_owned(),
            axis: Axis::ReaderEffort,
            check_id: CheckId::HiddenActor,
            summary: "The actors are ambiguous.".to_owned(),
            reader_consequence: "The reader may assign work to the owner.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: true,
            human_confirmed_rejection: None,
            dismissed: false,
        });
        assert_eq!(verdict(&audit).value, VerdictValue::TargetedEditsNeeded);
        assert!(verdict(&audit).rejection_recommended);

        record_feedback(
            &mut audit,
            vec![FeedbackRecord {
                finding_id: "reject-1".to_owned(),
                disposition: FeedbackDisposition::ConfirmedReject,
                missed_finding: None,
                replacement: None,
                confirm_rejection: Some(RejectionConfirmation {
                    finding_id: "reject-1".to_owned(),
                    reader_consequence: "The reader may assign work to the owner.".to_owned(),
                    rationale: "The consequence materially breaks the documented workflow."
                        .to_owned(),
                }),
                confirmed_consequence: None,
                rationale: String::new(),
            }],
        )
        .unwrap();
        assert_eq!(
            verdict(&audit).value,
            VerdictValue::RejectNotUnderstandableEnough
        );
        assert!(!verdict(&audit).rejection_recommended);

        record_feedback(
            &mut audit,
            vec![FeedbackRecord {
                finding_id: "reject-1".to_owned(),
                disposition: FeedbackDisposition::Edited,
                missed_finding: None,
                replacement: Some(EditedFinding {
                    summary: "Clarify the actor.".to_owned(),
                    reader_consequence: "The reader may assign work to the owner or worker."
                        .to_owned(),
                    proposed_rewrite: None,
                }),
                confirm_rejection: None,
                confirmed_consequence: None,
                rationale: "The consequence is more precise.".to_owned(),
            }],
        )
        .unwrap();
        assert!(
            audit
                .findings
                .first()
                .unwrap()
                .human_confirmed_rejection
                .is_none()
        );
        assert!(verdict(&audit).rejection_recommended);

        record_feedback(
            &mut audit,
            vec![FeedbackRecord {
                finding_id: "reject-1".to_owned(),
                disposition: FeedbackDisposition::Dismissed,
                missed_finding: None,
                replacement: None,
                confirm_rejection: None,
                confirmed_consequence: None,
                rationale: "The cited section supplies adequate context.".to_owned(),
            }],
        )
        .unwrap();
        assert_eq!(verdict(&audit).value, VerdictValue::NoMaterialIssueFound);
        assert!(!verdict(&audit).rejection_recommended);
    }

    #[test]
    fn bounded_feedback_transitions_keep_verdict_and_confirmations_consistent() {
        for first in [FeedbackDisposition::Kept, FeedbackDisposition::Dismissed] {
            for second in [FeedbackDisposition::Kept, FeedbackDisposition::Dismissed] {
                let mut audit = state();
                audit.semantic_review_status = SemanticReviewStatus::Completed;
                audit.findings.push(Finding {
                    finding_id: "actor".to_owned(),
                    axis: Axis::ReaderEffort,
                    check_id: CheckId::HiddenActor,
                    summary: "Name the actor.".to_owned(),
                    reader_consequence: "The reader cannot identify responsibility.".to_owned(),
                    evidence: span("one.md", "The owner acts.", 1, 15),
                    proposed_rewrite: None,
                    preserved_claims: vec![],
                    canonical_term: None,
                    provisional_concept: None,
                    supporting_evidence: vec![],
                    actionable: true,
                    rejection_level: true,
                    human_confirmed_rejection: None,
                    dismissed: false,
                });
                for disposition in [first, second] {
                    record_feedback(
                        &mut audit,
                        vec![FeedbackRecord {
                            finding_id: "actor".to_owned(),
                            disposition,
                            missed_finding: None,
                            replacement: None,
                            confirm_rejection: None,
                            confirmed_consequence: None,
                            rationale: "Bounded transition".to_owned(),
                        }],
                    )
                    .unwrap();
                }
                assert_eq!(
                    audit
                        .findings
                        .first()
                        .expect("transition retains the finding")
                        .dismissed,
                    matches!(first, FeedbackDisposition::Dismissed)
                        || matches!(second, FeedbackDisposition::Dismissed)
                );
                assert_eq!(
                    audit.verdict.value,
                    if audit
                        .findings
                        .first()
                        .expect("transition retains the finding")
                        .dismissed
                    {
                        VerdictValue::NoMaterialIssueFound
                    } else {
                        VerdictValue::TargetedEditsNeeded
                    }
                );
            }
        }
    }

    #[test]
    fn concision_and_provisional_terminology_enforce_axis_contracts() {
        let audit = state();
        let mut concision = Finding {
            finding_id: "shorter".to_owned(),
            axis: Axis::Concision,
            check_id: CheckId::LosslessBloat,
            summary: "Remove redundant framing.".to_owned(),
            reader_consequence: "The reader spends time parsing repeated framing.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: Some("Owner acts.".to_owned()),
            preserved_claims: vec!["The owner acts.".to_owned()],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };
        validate_finding(&audit, &concision).unwrap();
        concision.proposed_rewrite = Some("The documentation says the owner acts now.".to_owned());
        assert!(validate_finding(&audit, &concision).is_err());

        let terminology = Finding {
            finding_id: "term".to_owned(),
            axis: Axis::Terminology,
            check_id: CheckId::SynonymDrift,
            summary: "The document uses competing labels.".to_owned(),
            reader_consequence: "The reader may infer two different concepts.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: Some("The owner follows the worker and then acts.".to_owned()),
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: Some(ProvisionalConcept {
                name: "actor".to_owned(),
                definition: span("one.md", "The owner acts.", 1, 15),
                competing_usages: vec![
                    span("one.md", "owner", 5, 9),
                    span("two.md", "worker", 5, 10),
                ],
            }),
            supporting_evidence: vec![span("two.md", "The worker follows.", 1, 19)],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };
        validate_finding(&audit, &terminology).unwrap();
    }

    #[test]
    fn primary_evidence_cannot_use_supporting_source() {
        let mut audit = state();
        audit.supporting_sources.push(SupportingSource {
            source_path: "support.md".to_owned(),
            content: "The support text is exact.\n".to_owned(),
            content_sha256: String::new(),
        });
        let mut finding = Finding {
            finding_id: "support".to_owned(),
            axis: Axis::ReaderEffort,
            check_id: CheckId::HiddenActor,
            summary: "Support the claim.".to_owned(),
            reader_consequence: "The reader needs supporting context.".to_owned(),
            evidence: span("support.md", "The support text is exact.", 1, 26),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };
        assert!(validate_finding(&audit, &finding).is_err());

        finding.evidence = span("one.md", "The owner acts.", 1, 15);
        finding.supporting_evidence = vec![span("support.md", "The support text is exact.", 1, 26)];
        validate_finding(&audit, &finding).unwrap();
    }

    #[test]
    fn primary_rust_evidence_must_select_only_documentation_comments() {
        let mut audit = state();
        audit.reading_units.push(ReadingUnit {
            source_path: "source.rs".to_owned(),
            genre: Genre::ApiReference,
            baseline: String::new(),
            content: "/// Public contract.\npub fn implementation() {}\n".to_owned(),
            content_sha256: String::new(),
            changed_head_lines: vec![1],
            changed_baseline_lines: vec![],
        });
        let mut finding = Finding {
            finding_id: "rust".to_owned(),
            axis: Axis::ReaderEffort,
            check_id: CheckId::HiddenActor,
            summary: "Use primary documentation.".to_owned(),
            reader_consequence: "The reader needs a documented contract.".to_owned(),
            evidence: span("source.rs", "/// Public contract.", 1, 20),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };
        validate_finding(&audit, &finding).unwrap();

        finding.evidence = EvidenceSpan {
            source_path: "source.rs".to_owned(),
            snapshot: EvidenceSnapshot::Head,
            quote: "pub fn implementation() {}".to_owned(),
            start_line: NonZeroUsize::new(2).unwrap(),
            end_line: NonZeroUsize::new(2).unwrap(),
            start_column: NonZeroUsize::MIN,
            end_column: NonZeroUsize::new(26).unwrap(),
        };
        let error = validate_finding(&audit, &finding).unwrap_err();
        assert!(error.to_string().contains("documentation-comment"));

        finding.evidence = span("source.rs", "/// Public contract.", 1, 20);
        finding.supporting_evidence = vec![EvidenceSpan {
            source_path: "source.rs".to_owned(),
            snapshot: EvidenceSnapshot::Head,
            quote: "pub fn implementation() {}".to_owned(),
            start_line: NonZeroUsize::new(2).unwrap(),
            end_line: NonZeroUsize::new(2).unwrap(),
            start_column: NonZeroUsize::MIN,
            end_column: NonZeroUsize::new(26).unwrap(),
        }];
        validate_finding(&audit, &finding).unwrap();
    }

    #[test]
    fn provisional_concept_contract_applies_outside_terminology_axis() {
        let audit = state();
        let finding = Finding {
            finding_id: "provisional".to_owned(),
            axis: Axis::Accuracy,
            check_id: CheckId::FactualContradiction,
            summary: "The definition conflicts.".to_owned(),
            reader_consequence: "The reader may rely on the wrong definition.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: Some(ProvisionalConcept {
                name: " ".to_owned(),
                definition: span("one.md", "The owner acts.", 1, 15),
                competing_usages: vec![
                    span("one.md", "owner", 5, 9),
                    span("two.md", "worker", 5, 10),
                ],
            }),
            supporting_evidence: vec![span("two.md", "The worker follows.", 1, 19)],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };

        assert!(validate_finding(&audit, &finding).is_err());
    }

    #[test]
    fn missed_feedback_inserts_finding_atomically_and_prevents_resubmission() {
        let mut audit = state();
        audit.semantic_review_status = SemanticReviewStatus::Completed;
        let missed = Finding {
            finding_id: "missed-1".to_owned(),
            axis: Axis::ReaderEffort,
            check_id: CheckId::HiddenActor,
            summary: "Name the actor.".to_owned(),
            reader_consequence: "The reader cannot identify the actor.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        };
        record_feedback(
            &mut audit,
            vec![FeedbackRecord {
                finding_id: missed.finding_id.clone(),
                disposition: FeedbackDisposition::Missed,
                replacement: None,
                missed_finding: Some(missed),
                confirm_rejection: None,
                confirmed_consequence: None,
                rationale: "The producer omitted this reader issue.".to_owned(),
            }],
        )
        .unwrap();
        assert_eq!(audit.findings.len(), 1);
        assert_eq!(audit.feedback.len(), 1);

        let error = super::validate_findings(
            &mut audit,
            serde_json::json!({
                "schemaVersion": 1,
                "semanticReviewCompleted": true,
                "checksRun": ["hidden-actor"],
                "findings": []
            }),
            false,
        )
        .unwrap_err();
        assert!(error.to_string().contains("human feedback"));
    }

    #[test]
    fn feedback_requires_a_completed_semantic_review() {
        let mut audit = state();
        let original_verdict = audit.verdict.clone();
        let error = record_feedback(
            &mut audit,
            vec![FeedbackRecord {
                finding_id: "missing".to_owned(),
                disposition: FeedbackDisposition::Missed,
                replacement: None,
                missed_finding: None,
                confirm_rejection: None,
                confirmed_consequence: None,
                rationale: "A producer should report this.".to_owned(),
            }],
        )
        .unwrap_err();

        assert!(error.to_string().contains("completed semantic review"));
        assert!(audit.feedback.is_empty());
        assert!(audit.findings.is_empty());
        assert_eq!(audit.verdict.value, original_verdict.value);
    }

    #[test]
    fn invalid_feedback_batch_does_not_mutate_existing_findings() {
        let mut audit = state();
        audit.semantic_review_status = SemanticReviewStatus::Completed;
        audit.findings.push(Finding {
            finding_id: "existing".to_owned(),
            axis: Axis::ReaderEffort,
            check_id: CheckId::HiddenActor,
            summary: "Original summary.".to_owned(),
            reader_consequence: "Original consequence.".to_owned(),
            evidence: span("one.md", "The owner acts.", 1, 15),
            proposed_rewrite: None,
            preserved_claims: vec![],
            canonical_term: None,
            provisional_concept: None,
            supporting_evidence: vec![],
            actionable: true,
            rejection_level: false,
            human_confirmed_rejection: None,
            dismissed: false,
        });
        let original_summary = audit
            .findings
            .first()
            .expect("the test inserted one finding")
            .summary
            .clone();

        let result = record_feedback(
            &mut audit,
            vec![
                FeedbackRecord {
                    finding_id: "existing".to_owned(),
                    disposition: FeedbackDisposition::Dismissed,
                    replacement: None,
                    missed_finding: None,
                    confirm_rejection: None,
                    confirmed_consequence: None,
                    rationale: "Dismissed first.".to_owned(),
                },
                FeedbackRecord {
                    finding_id: "missing".to_owned(),
                    disposition: FeedbackDisposition::Missed,
                    replacement: None,
                    missed_finding: None,
                    confirm_rejection: None,
                    confirmed_consequence: None,
                    rationale: "Invalid second record.".to_owned(),
                },
            ],
        );

        result.unwrap_err();
        let unchanged = audit
            .findings
            .first()
            .expect("the invalid batch cannot remove existing findings");
        assert_eq!(unchanged.summary, original_summary);
        assert!(!unchanged.dismissed);
        assert!(audit.feedback.is_empty());
    }
}
