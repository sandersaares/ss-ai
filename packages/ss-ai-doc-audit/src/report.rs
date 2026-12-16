//! Deterministic self-contained Markdown report rendering.

use std::fmt::Write as _;

use crate::{AuditState, Axis, EvidenceSpan, VerdictValue};

/// Renders one deterministic report from the complete persisted source snapshot.
#[must_use]
pub(crate) fn render(state: &AuditState) -> String {
    let mut report = String::new();
    writeln!(report, "# Documentation audit report").expect("writing to String cannot fail");
    writeln!(report).expect("writing to String cannot fail");
    writeln!(report, "## Scorecard").expect("writing to String cannot fail");
    writeln!(
        report,
        "- Understandability Verdict: **{}**",
        verdict_label(state.verdict.value)
    )
    .expect("writing to String cannot fail");
    if state.verdict.rejection_recommended {
        writeln!(
            report,
            "- Pending human confirmation: a rejection-level finding is active."
        )
        .expect("writing to String cannot fail");
    }
    writeln!(
        report,
        "- Reading-unit inventory: captured {}; semantic review {}",
        state.reading_units.len(),
        if state.semantic_review_status == crate::SemanticReviewStatus::Completed {
            "completed"
        } else {
            "not run"
        }
    )
    .expect("writing to String cannot fail");

    if state.reading_units.is_empty() {
        writeln!(report, "\nNo documentation changes in scope.")
            .expect("writing to String cannot fail");
    }

    writeln!(report, "\n## Findings").expect("writing to String cannot fail");
    for (axis, title) in [
        (Axis::Terminology, "Terminology"),
        (Axis::Accuracy, "Accuracy"),
        (Axis::Concision, "Concision"),
        (Axis::ReaderEffort, "Reader effort"),
    ] {
        writeln!(report, "\n### {title}").expect("writing to String cannot fail");
        let mut matching = state
            .findings
            .iter()
            .filter(|finding| finding.axis == axis && !finding.dismissed)
            .peekable();
        if matching.peek().is_none() {
            writeln!(report, "- No active findings.").expect("writing to String cannot fail");
            continue;
        }
        for finding in matching {
            writeln!(
                report,
                "- **[{} / {}] {}** — {}\n  - Reader consequence: {}",
                axis_label(finding.axis),
                finding.check_id.as_str(),
                finding.finding_id,
                finding.summary,
                finding.reader_consequence
            )
            .expect("writing to String cannot fail");
            render_evidence(&mut report, state, "Evidence", &finding.evidence);
            if let Some(rewrite) = &finding.proposed_rewrite {
                writeln!(report, "  - Proposed rewrite: {rewrite}")
                    .expect("writing to String cannot fail");
            }
            if let Some(term) = &finding.canonical_term {
                writeln!(report, "  - Canonical term: {term}")
                    .expect("writing to String cannot fail");
            }
            for evidence in &finding.supporting_evidence {
                render_evidence(&mut report, state, "Supporting evidence", evidence);
            }
        }
    }

    writeln!(report, "\n## Comparison").expect("writing to String cannot fail");
    writeln!(
        report,
        "- Comparison: `{}`; base `{}`; head `{}`; merge base `{}`",
        comparison_label(state),
        state
            .comparison
            .base_revision
            .as_deref()
            .unwrap_or("explicit files"),
        state
            .comparison
            .head_revision
            .as_deref()
            .unwrap_or("file input"),
        state
            .comparison
            .merge_base
            .as_deref()
            .unwrap_or("not applicable")
    )
    .expect("writing to String cannot fail");
    writeln!(report, "\n## Execution diagnostics").expect("writing to String cannot fail");
    let checks_run = if state.checks_run.is_empty() {
        "none".to_owned()
    } else {
        state
            .checks_run
            .iter()
            .map(|check_id| check_id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    writeln!(report, "- Checks run: {checks_run}").expect("writing to String cannot fail");
    for diagnostic in &state.diagnostics {
        writeln!(report, "- {diagnostic}").expect("writing to String cannot fail");
    }
    if state.diagnostics.is_empty() {
        writeln!(report, "- No execution limitations recorded.")
            .expect("writing to String cannot fail");
    }
    report
}

/// Renders a complete source range and verbatim Markdown quote without parsing it.
fn render_evidence(report: &mut String, state: &AuditState, label: &str, span: &EvidenceSpan) {
    writeln!(
        report,
        "  - {label} (`{}:{}:{}-{}:{}`; {}):",
        span.source_path,
        span.start_line,
        span.start_column,
        span.end_line,
        span.end_column,
        evidence_attribution(state, span)
    )
    .expect("writing to String cannot fail");
    let mut longest_run: usize = 0;
    let mut current_run: usize = 0;
    for character in span.quote.chars() {
        if character == '`' {
            current_run = current_run.saturating_add(1);
            longest_run = longest_run.max(current_run);
        } else {
            current_run = 0;
        }
    }
    let fence_length = longest_run.saturating_add(1).max(3);
    let fence = "`".repeat(fence_length);
    writeln!(report, "    {fence}text").expect("writing to String cannot fail");
    for line in span.quote.lines() {
        writeln!(report, "    {line}").expect("writing to String cannot fail");
    }
    if span.quote.is_empty() {
        writeln!(report).expect("writing to String cannot fail");
    }
    writeln!(report, "    {fence}").expect("writing to String cannot fail");
}

/// Classifies whether a citation belongs wholly to one touched structural scope.
fn evidence_attribution(state: &AuditState, span: &EvidenceSpan) -> &'static str {
    let in_scope = state
        .reading_units
        .iter()
        .find(|unit| unit.source_path == span.source_path)
        .is_some_and(|unit| {
            unit.touched_scopes
                .iter()
                .any(|scope| span.start_line >= scope.start_line && span.end_line <= scope.end_line)
        });
    if in_scope { "in-scope" } else { "context" }
}

fn axis_label(axis: Axis) -> &'static str {
    match axis {
        Axis::Accuracy => "accuracy",
        Axis::Concision => "concision",
        Axis::Terminology => "terminology",
        Axis::ReaderEffort => "readerEffort",
    }
}

fn verdict_label(verdict: VerdictValue) -> &'static str {
    match verdict {
        VerdictValue::NotAssessed => "Not assessed",
        VerdictValue::RejectNotUnderstandableEnough => "Reject — Not understandable enough",
        VerdictValue::TargetedEditsNeeded => "Targeted edits needed",
        VerdictValue::NoMaterialIssueFound => "No material issue found",
    }
}

fn comparison_label(state: &AuditState) -> &'static str {
    match state.comparison.kind {
        crate::ComparisonKind::MergeBase => "merge-base",
        crate::ComparisonKind::Exact => "exact",
        crate::ComparisonKind::Files => "explicit files",
    }
}
