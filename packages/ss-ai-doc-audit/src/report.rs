//! Deterministic self-contained Markdown report rendering.

use std::fmt::Write as _;

use crate::model::{AuditState, Axis, CheckResult, MechanicalStatus, VerdictValue};

/// Renders one deterministic report from the complete persisted source snapshot.
#[must_use]
pub fn render(state: &AuditState) -> String {
    let mut report = String::new();
    writeln!(report, "# Documentation audit report").expect("writing to String cannot fail");
    writeln!(report).expect("writing to String cannot fail");
    writeln!(report, "## Scorecard").expect("writing to String cannot fail");
    writeln!(
        report,
        "- Mechanical Status: **{}**",
        mechanical_label(state.mechanical_status)
    )
    .expect("writing to String cannot fail");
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
        "- Reading-unit coverage: assessed {}/{}",
        if state.semantic_review_status == crate::SemanticReviewStatus::Completed {
            state.reading_units.len()
        } else {
            0
        },
        state.reading_units.len()
    )
    .expect("writing to String cannot fail");

    writeln!(report, "\n## Mechanical checks").expect("writing to String cannot fail");
    for check in &state.checks {
        writeln!(
            report,
            "- `{}`: {}{}",
            check.name,
            check_label(check.outcome),
            if check.detail.is_empty() {
                String::new()
            } else {
                format!(" — {}", check.detail)
            }
        )
        .expect("writing to String cannot fail");
    }
    if state.checks.is_empty() {
        writeln!(report, "- No mechanical checks were registered.")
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
        let matching = state
            .findings
            .iter()
            .filter(|finding| finding.axis == axis && !finding.dismissed)
            .collect::<Vec<_>>();
        if matching.is_empty() {
            writeln!(report, "- No active findings.").expect("writing to String cannot fail");
            continue;
        }
        for finding in matching {
            writeln!(
                report,
                "- **[{} / {}] {}** — {}\n  - Evidence (`{}:{}`): “{}”\n  - Reader consequence: {}",
                axis_label(finding.axis),
                finding.check_id.as_str(),
                finding.finding_id,
                finding.summary,
                finding.evidence.source_path,
                finding.evidence.start_line,
                finding.evidence.quote,
                finding.reader_consequence
            )
            .expect("writing to String cannot fail");
            if let Some(rewrite) = &finding.proposed_rewrite {
                writeln!(report, "  - Proposed rewrite: {rewrite}")
                    .expect("writing to String cannot fail");
            }
            for evidence in &finding.supporting_evidence {
                writeln!(
                    report,
                    "  - Supporting evidence (`{}:{}`): “{}”",
                    evidence.source_path, evidence.start_line, evidence.quote
                )
                .expect("writing to String cannot fail");
            }
        }
    }

    writeln!(report, "\n## Advisory metrics").expect("writing to String cannot fail");
    for metric in &state.metrics {
        writeln!(
            report,
            "- `{}`: {} prose words; sentence mean {:.2}, p90 {}, max {}; masked token share {:.2} ({} tokens)",
            metric.source_path,
            metric.prose_word_count,
            metric.mean_sentence_length,
            metric.p90_sentence_length,
            metric.max_sentence_length,
            metric.masked_token_share,
            metric.masked_token_count
        )
        .expect("writing to String cannot fail");
    }

    writeln!(report, "\n## Comparison and triggers").expect("writing to String cannot fail");
    writeln!(
        report,
        "- Comparison: `{}`; base `{}`; head `{}`; merge base `{}`",
        comparison_label(state),
        state.comparison.base_revision,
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
    for trigger in &state.triggers {
        writeln!(report, "- Trigger: {trigger}").expect("writing to String cannot fail");
    }

    writeln!(report, "\n## Execution diagnostics").expect("writing to String cannot fail");
    for diagnostic in &state.diagnostics {
        writeln!(report, "- {diagnostic}").expect("writing to String cannot fail");
    }
    if state.diagnostics.is_empty() {
        writeln!(report, "- No execution limitations recorded.")
            .expect("writing to String cannot fail");
    }
    report
}

fn mechanical_label(status: MechanicalStatus) -> &'static str {
    match status {
        MechanicalStatus::Pass => "Pass",
        MechanicalStatus::Fail => "Fail",
        MechanicalStatus::Incomplete => "Incomplete",
    }
}

fn axis_label(axis: Axis) -> &'static str {
    match axis {
        Axis::Accuracy => "accuracy",
        Axis::Concision => "concision",
        Axis::Terminology => "terminology",
        Axis::ReaderEffort => "readerEffort",
    }
}

fn check_label(check: CheckResult) -> &'static str {
    match check {
        CheckResult::Passed => "Passed",
        CheckResult::Violated => "Violated",
        CheckResult::Unavailable => "Unavailable",
        CheckResult::Errored => "Errored",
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
