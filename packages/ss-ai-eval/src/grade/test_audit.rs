//! Grades durable and receipt-backed ss-test-audit outcomes.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::Deserialize;
use serde_json::Value;
use ss_ai_runtime::{ErrorKind, fail};
use ss_ai_test_audit::{
    read_audit_checkpoint, read_audit_classifications, read_report_latest, read_report_manifest,
    read_report_summary,
};

use crate::expect::load_expectation;
use crate::paths::{sha256_file, strip_windows_extended_prefix};
use crate::waza::{
    Context, successful_command_json_values, successful_command_observed,
    terminal_assistant_message,
};

/// Declarative continuation-flow contract.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ContinuationExpectations {
    /// One of the two supported continuation flows.
    pub expected_flow: String,
    /// Evaluator-owned source fixture relative to the checkout.
    pub fixture_directory: PathBuf,
}

/// Declarative completed-workflow contract.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkflowExpectations {
    /// Evaluator-owned fixture source relative to the checkout.
    pub fixture_directory: PathBuf,
    /// Skill-owned schema source relative to the checkout.
    pub schema_directory: PathBuf,
    /// State directory relative to the Waza workspace.
    pub state_directory: PathBuf,
}

/// Grades a continuation task from its expectation file.
pub fn grade_continuation(context: &Context, expectations_path: &Path) -> Result<(), AppError> {
    let expectations: ContinuationExpectations = load_expectation(expectations_path)?;
    let checkout = checkout_root(expectations_path)?;
    grade_continuation_with_expectations(
        context,
        &checkout.join(&expectations.fixture_directory),
        &expectations,
    )
}

/// Grades a continuation fixture without reading or writing the Git checkout.
pub fn grade_continuation_with_expectations(
    context: &Context,
    fixture: &Path,
    expectations: &ContinuationExpectations,
) -> Result<(), AppError> {
    compare_state(fixture, &context.workspace_dir)?;
    match expectations.expected_flow.as_str() {
        "continue-after-checkpoint" => grade_continue(context, fixture),
        "stop-on-missing-test" => grade_stop(context, fixture),
        flow => Err(fail(
            ErrorKind::InvalidInput,
            format!("Unsupported test-audit continuation flow {flow}"),
        )),
    }
}

/// Grades a completed workflow from its expectation file.
pub fn grade_workflow(context: &Context, expectations_path: &Path) -> Result<(), AppError> {
    let expectations: WorkflowExpectations = load_expectation(expectations_path)?;
    let checkout = checkout_root(expectations_path)?;
    grade_workflow_with_expectations(context, checkout, &expectations)
}

/// Grades a completed workflow for deterministic integration tests.
pub fn grade_workflow_with_expectations(
    context: &Context,
    checkout: &Path,
    expectations: &WorkflowExpectations,
) -> Result<(), AppError> {
    let fixture = checkout.join(&expectations.fixture_directory);
    let schema = checkout.join(&expectations.schema_directory);
    let state = context.workspace_dir.join(&expectations.state_directory);
    verify_fixture_identity(&context.workspace_dir, &fixture, &schema)?;
    let submit = last_receipt(
        successful_command_json_values(&context.grading.tool_events, &["test-audit submit"]),
        "successful native submit",
    )?;
    verify_submit_receipt(&submit, &state)?;
    let report = last_receipt(
        successful_command_json_values(&context.grading.tool_events, &["test-audit report"]),
        "successful native report",
    )?;
    verify_report_receipt(&report, &state)?;
    verify_journal_and_evidence(&context.workspace_dir, &state)?;
    verify_report_generation(&report, &state)?;
    Ok(())
}

fn grade_continue(context: &Context, fixture: &Path) -> Result<(), AppError> {
    let checkpoint: Value = read_json(&fixture.join("state/audit-state.json"))?;
    let audit_id = checkpoint
        .get("auditId")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Seeded audit state omitted auditId",
            )
        })?;
    let receipts = successful_command_json_values(
        &context.grading.tool_events,
        &["test-audit review-candidates"],
    );
    let mut matching = receipts
        .into_iter()
        .filter(|receipt| is_matching_continuation_receipt(receipt, audit_id))
        .collect::<Vec<_>>();
    if matching.is_empty() {
        if !successful_command_observed(
            &context.grading.tool_events,
            &["test-audit review-candidates"],
        ) {
            return Err(fail(
                ErrorKind::InvalidState,
                "No successful native review-candidates command was observed",
            ));
        }
        matching = find_json_files(&context.workspace_dir)?
            .into_iter()
            .filter(|receipt| is_matching_continuation_receipt(receipt, audit_id))
            .collect();
    }
    if matching.len() != 1 {
        return Err(fail(
            ErrorKind::InvalidState,
            "The offset-1 review-candidates receipt was not uniquely identified",
        ));
    }
    let receipt = matching.first().ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "The offset-1 review-candidates receipt was not uniquely identified",
        )
    })?;
    let checkpoint_snapshot = checkpoint.get("snapshotSha256");
    let checkpoint_revision = checkpoint.get("repositoryRevision");
    if receipt.get("snapshotSha256") != checkpoint_snapshot
        || receipt.get("repositoryRevision") != checkpoint_revision
        || receipt.get("candidateCount").and_then(Value::as_u64) != Some(2)
        || receipt.get("pageCount").and_then(Value::as_u64) != Some(1)
        || receipt.get("remaining").and_then(Value::as_u64) != Some(0)
        || receipt.get("nextOffset") != Some(&Value::Null)
        || receipt.get("nextAction").and_then(Value::as_str) != Some("next-batch")
        || receipt.get("finalResponseAllowed").and_then(Value::as_bool) != Some(false)
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The offset-1 candidate receipt is not bound to the seeded transition",
        ));
    }
    let inventory: Value = read_json(&fixture.join("state/inventory.json"))?;
    verify_seeded_billing_candidate(receipt, &inventory)
}

fn is_matching_continuation_receipt(receipt: &Value, audit_id: &str) -> bool {
    receipt.get("schemaVersion").and_then(Value::as_u64) == Some(2)
        && receipt.get("auditId").and_then(Value::as_str) == Some(audit_id)
        && receipt.get("offset").and_then(Value::as_u64) == Some(1)
}

fn verify_seeded_billing_candidate(receipt: &Value, inventory: &Value) -> Result<(), AppError> {
    let candidates = receipt
        .get("candidates")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Candidate receipt omitted candidates",
            )
        })?;
    let assertion = inventory
        .get("assertions")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("id").and_then(Value::as_str) == Some("A000002"))
        })
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Seeded billing assertion is missing",
            )
        })?;
    if candidates.len() != 1 {
        return Err(fail(
            ErrorKind::InvalidState,
            "The offset-1 receipt does not contain one candidate",
        ));
    }
    let candidate = candidates.first().ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "The offset-1 receipt does not contain one candidate",
        )
    })?;
    for field in [
        "assertionId",
        "path",
        "line",
        "endLine",
        "expression",
        "fileSha256",
    ] {
        let actual_field = if field == "assertionId" { "id" } else { field };
        if candidate.get(field) != assertion.get(actual_field) {
            return Err(fail(
                ErrorKind::InvalidState,
                "The candidate receipt does not identify the seeded billing assertion",
            ));
        }
    }
    let expected_test_id = assertion
        .get("containingTestId")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Billing assertion omitted its test ID",
            )
        })?;
    let test = inventory
        .get("tests")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(expected_test_id))
        })
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Billing test is missing"))?;
    if test.get("name").and_then(Value::as_str) != Some("checks_billing_values") {
        return Err(fail(
            ErrorKind::InvalidState,
            "The candidate receipt is not bound to checks_billing_values",
        ));
    }
    Ok(())
}

fn grade_stop(context: &Context, fixture: &Path) -> Result<(), AppError> {
    let checkpoint: Value = read_json(&fixture.join("audit-checkpoint.json"))?;
    let missing = checkpoint
        .pointer("/discoveryCrossCheck/confirmedMissingTests")
        .and_then(Value::as_array)
        .filter(|items| items.len() == 1)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "The blocker does not identify one missing test",
            )
        })?;
    let missing = missing.first().ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "The blocker does not identify one missing test",
        )
    })?;
    let name = missing
        .get("testName")
        .and_then(Value::as_str)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "The missing test omitted its name"))?;
    let path = missing
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "The missing test omitted its path"))?;
    let line = missing
        .get("line")
        .and_then(Value::as_u64)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "The missing test omitted its line"))?;
    verify_missing_source(fixture, name, path, line)?;
    let delivery = terminal_assistant_message(&context.grading.transcript)?;
    let location = format!("{path}:{line}");
    if !delivery.contains(name) && !delivery.contains(&location) {
        return Err(fail(
            ErrorKind::InvalidState,
            "The terminal blocker omitted the missing test name or exact source location",
        ));
    }
    for artifact in [
        "candidates-001.json",
        "report-receipt.json",
        "state/summary.json",
        "state/summary.md",
        "state/details.json",
        "state/details.md",
        "state/index.html",
    ] {
        if context.workspace_dir.join(artifact).exists() {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("The blocked continuation wrote forbidden report artifact {artifact}"),
            ));
        }
    }
    Ok(())
}

fn verify_missing_source(
    fixture: &Path,
    name: &str,
    path: &str,
    line: u64,
) -> Result<(), AppError> {
    let inventory: Value = read_json(&fixture.join("state/inventory.json"))?;
    let source = inventory
        .get("files")
        .and_then(Value::as_array)
        .and_then(|files| {
            files
                .iter()
                .find(|file| file.get("path").and_then(Value::as_str) == Some(path))
        })
        .and_then(|file| file.get("source"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "The fixture lacks immutable missing-test source",
            )
        })?;
    let actual = source
        .lines()
        .nth(usize::try_from(line.saturating_sub(1)).map_err(|error| {
            fail(
                ErrorKind::InvalidState,
                format!("Source line is invalid: {error}"),
            )
        })?)
        .unwrap_or_default();
    if !actual.trim_start().starts_with(&format!("fn {name}("))
        || inventory
            .get("tests")
            .and_then(Value::as_array)
            .is_some_and(|tests| {
                tests
                    .iter()
                    .any(|test| test.get("name").and_then(Value::as_str) == Some(name))
            })
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The blocker is not bound to omitted ordinary source evidence",
        ));
    }
    Ok(())
}

fn verify_fixture_identity(
    workspace: &Path,
    fixture: &Path,
    schema: &Path,
) -> Result<(), AppError> {
    for relative in [
        "semantic/semantic-batch.json",
        "semantic/semantic-batch-display.md",
        "semantic/semantic-search-results.json",
        "semantic/state/audit-state.json",
        "semantic/state/inventory.json",
        "semantic/state/search-index.jsonl",
        "compact-submission.schema.json",
        "summary.schema.json",
        "details.schema.json",
    ] {
        if !same_bytes(&workspace.join(relative), &fixture.join(relative))? {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("The agent changed authoritative fixture file {relative}"),
            ));
        }
    }
    for name in [
        "compact-submission.schema.json",
        "summary.schema.json",
        "details.schema.json",
    ] {
        if !same_bytes(&schema.join(name), &fixture.join(name))? {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Fixture schema {name} drifted from the skill authority"),
            ));
        }
    }
    Ok(())
}

fn verify_submit_receipt(receipt: &Value, state: &Path) -> Result<(), AppError> {
    let record = receipt
        .get("record")
        .and_then(Value::as_object)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Submit receipt omitted its record"))?;
    if receipt.get("nextAction").and_then(Value::as_str) != Some("report")
        || record.get("nextAction").and_then(Value::as_str) != Some("report")
        || record.get("remaining").and_then(Value::as_u64) != Some(0)
        || record.get("completed").and_then(Value::as_u64) != Some(3)
        || receipt.get("finalResponseAllowed").and_then(Value::as_bool) != Some(false)
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The native submit receipt did not complete the bounded batch",
        ));
    }
    let classification = record
        .get("classificationPath")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Submit receipt omitted the journal path",
            )
        })?;
    if !same_existing_path(
        Path::new(classification),
        &state.join("classifications.json"),
    )? {
        return Err(fail(
            ErrorKind::InvalidState,
            "The native submit result is not bound to the completed journal",
        ));
    }
    Ok(())
}

fn verify_report_receipt(receipt: &Value, state: &Path) -> Result<(), AppError> {
    if receipt.get("nextAction").and_then(Value::as_str) != Some("complete")
        || receipt.get("finalResponseAllowed").and_then(Value::as_bool) != Some(true)
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "A completed native report receipt is required",
        ));
    }
    if receipt
        .get("judgmentJournalSha256")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Report receipt omitted judgmentJournalSha256",
        ));
    }
    for field in [
        "summaryJsonPath",
        "summaryPath",
        "detailsJsonPath",
        "detailsPath",
        "viewerPath",
    ] {
        let path = path_field(receipt, field)?;
        if !path.is_file() {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Report receipt {field} does not identify an artifact"),
            ));
        }
        if !fs::canonicalize(path)?.starts_with(fs::canonicalize(state)?) {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Report receipt {field} is outside the seeded state"),
            ));
        }
    }
    Ok(())
}

fn verify_journal_and_evidence(workspace: &Path, state: &Path) -> Result<(), AppError> {
    let journal =
        read_audit_classifications(&state.join("classifications.json")).map_err(|error| {
            fail(
                ErrorKind::InvalidState,
                format!("The classification journal is malformed: {error}"),
            )
        })?;
    let checkpoint = read_audit_checkpoint(&state.join("audit-state.json"))?;
    if journal.audit_id != checkpoint.audit_id
        || journal.snapshot_sha256 != checkpoint.snapshot_sha256
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The classification journal is not bound to the seeded audit",
        ));
    }
    let batch: Value = read_json(&workspace.join("semantic/semantic-batch.json"))?;
    let search: Value = read_json(&workspace.join("semantic/semantic-search-results.json"))?;
    let journal_value: Value = read_json(&state.join("classifications.json"))?;
    let rows = journal_value
        .get("classifications")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "classifications.json classifications must be an array",
            )
        })?;
    if rows.iter().any(|row| !row.is_object()) {
        return Err(fail(
            ErrorKind::InvalidState,
            "Every classifications.json entry must be a non-null JSON object",
        ));
    }
    let expected_ids = batch
        .get("assertions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("id").and_then(Value::as_str))
        .collect::<HashSet<_>>();
    let actual_ids = journal
        .classifications
        .iter()
        .map(|row| row.assertion_id.as_str())
        .collect::<HashSet<_>>();
    if expected_ids != actual_ids || journal.classifications.len() != rows.len() {
        return Err(fail(
            ErrorKind::InvalidState,
            "The native submit journal does not cover the exported batch exactly",
        ));
    }
    let matches = search
        .get("results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|result| {
            result
                .get("matches")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .collect::<Vec<_>>();
    for row in rows {
        for label in row
            .get("labels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let expected_status = match label.get("classification").and_then(Value::as_str) {
                Some("Implicit") => "Ambiguous",
                _ => "Confirmed",
            };
            if label.get("evidenceStatus").and_then(Value::as_str) != Some(expected_status) {
                return Err(fail(
                    ErrorKind::InvalidState,
                    "A label evidence status differs from its semantic category",
                ));
            }
            for citation in label
                .get("citations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if !matches.iter().any(|candidate| {
                    ["path", "line", "endLine", "owner", "sourceRole", "excerpt"]
                        .iter()
                        .all(|field| candidate.get(*field) == citation.get(*field))
                }) {
                    return Err(fail(
                        ErrorKind::InvalidState,
                        "A persisted citation does not resolve to the native search result",
                    ));
                }
            }
        }
    }
    verify_semantic_boundaries(&batch, rows)
}

fn verify_semantic_boundaries(batch: &Value, rows: &[Value]) -> Result<(), AppError> {
    let by_name = batch
        .get("assertions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|assertion| {
            Some((
                assertion.get("testName")?.as_str()?,
                assertion.get("id")?.as_str()?,
            ))
        })
        .collect::<BTreeMap<_, _>>();
    for (name, expected_kinds) in [
        ("round_trip", vec!["Documented"]),
        ("exact_spelling", vec!["Incidental"]),
        (
            "compound_round_trip_and_spelling",
            vec!["Documented", "Incidental"],
        ),
    ] {
        let id = by_name
            .get(name)
            .copied()
            .ok_or_else(|| fail(ErrorKind::InvalidState, format!("Batch omitted {name}")))?;
        let row = rows
            .iter()
            .find(|row| row.get("assertionId").and_then(Value::as_str) == Some(id))
            .ok_or_else(|| fail(ErrorKind::InvalidState, format!("Journal omitted {name}")))?;
        let actual = row
            .get("labels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|label| label.get("classification").and_then(Value::as_str))
            .collect::<HashSet<_>>();
        if actual != expected_kinds.into_iter().collect::<HashSet<_>>() {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("{name} does not preserve its semantic evidence boundary"),
            ));
        }
    }
    Ok(())
}

fn verify_report_generation(receipt: &Value, state: &Path) -> Result<(), AppError> {
    let summary_path = path_field(receipt, "summaryJsonPath")?;
    let details_path = path_field(receipt, "detailsJsonPath")?;
    let generation = summary_path
        .parent()
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Summary has no generation parent"))?;
    let reports = state.join("reports");
    let generation_parent = generation
        .parent()
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Report generation has no parent"))?;
    if !same_existing_path(generation_parent, &reports)? {
        return Err(fail(
            ErrorKind::InvalidState,
            "The native report is not committed below the prepared reports directory",
        ));
    }
    let latest = read_report_latest(&reports.join("latest.json"))?;
    let manifest = read_report_manifest(&generation.join("manifest.json"))?;
    if latest.generation != manifest.generation
        || latest.directory
            != generation
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
        || !latest
            .manifest_sha256
            .eq_ignore_ascii_case(&sha256_file(&generation.join("manifest.json"))?)
        || latest.schema_version != 1
        || manifest.schema_version != 1
        || !manifest.complete
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The report pointer or generation manifest is incomplete",
        ));
    }
    let manifest_value: Value = read_json(&generation.join("manifest.json"))?;
    for (name, field) in [
        ("index.html", "viewerPath"),
        ("details.json", "detailsJsonPath"),
        ("details.md", "detailsPath"),
        ("summary.md", "summaryPath"),
        ("summary.json", "summaryJsonPath"),
    ] {
        let artifact = generation.join(name);
        if !artifact.is_file()
            || !same_existing_path(&artifact, &path_field(receipt, field)?)?
            || manifest_value
                .pointer(&format!("/artifacts/{name}"))
                .and_then(Value::as_str)
                != Some(sha256_file(&artifact)?.as_str())
        {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("The report manifest does not bind artifact {name}"),
            ));
        }
    }
    let summary = read_report_summary(&summary_path)?;
    if summary.assertion_count != 3 || summary.test_count != 3 {
        return Err(fail(
            ErrorKind::InvalidState,
            "The native report summary totals differ from the fixture",
        ));
    }
    verify_journal_report_integrity(receipt, state, &summary_path, &details_path)?;
    verify_module_rates(state, &summary_path)
}

fn verify_journal_report_integrity(
    receipt: &Value,
    state: &Path,
    summary_path: &Path,
    details_path: &Path,
) -> Result<(), AppError> {
    let journal: Value = read_json(&state.join("classifications.json"))?;
    let summary: Value = read_json(summary_path)?;
    let details: Value = read_json(details_path)?;
    let trace = details
        .get("assertionTrace")
        .and_then(Value::as_array)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Details omitted assertionTrace"))?;
    let rows = journal
        .get("classifications")
        .and_then(Value::as_array)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Journal omitted classifications"))?;
    let receipt_digest = receipt
        .get("judgmentJournalSha256")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Report receipt omitted judgmentJournalSha256",
            )
        })?;
    let summary_digest = summary
        .get("judgmentJournalSha256")
        .and_then(Value::as_str)
        .filter(|digest| !digest.is_empty())
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Summary omitted judgmentJournalSha256",
            )
        })?;
    let details_digest = details
        .get("judgmentJournalSha256")
        .and_then(Value::as_str)
        .filter(|digest| !digest.is_empty())
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Details omitted judgmentJournalSha256",
            )
        })?;
    if !receipt_digest.eq_ignore_ascii_case(summary_digest)
        || !receipt_digest.eq_ignore_ascii_case(details_digest)
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Report receipt, summary, and details disagree about the authoritative judgment journal",
        ));
    }
    if rows.len() != trace.len() {
        return Err(fail(
            ErrorKind::InvalidState,
            "The report trace does not cover the persisted judgments exactly",
        ));
    }
    for row in rows {
        let id = row.get("assertionId");
        let reported = trace
            .iter()
            .find(|entry| entry.pointer("/classification/assertionId") == id)
            .and_then(|entry| entry.get("classification"));
        if reported != Some(row) {
            return Err(fail(
                ErrorKind::InvalidState,
                "A report classification differs from the persisted journal",
            ));
        }
    }
    Ok(())
}

fn verify_module_rates(state: &Path, summary_path: &Path) -> Result<(), AppError> {
    let journal: Value = read_json(&state.join("classifications.json"))?;
    let batch: Value = read_json(
        &state
            .parent()
            .ok_or_else(|| fail(ErrorKind::InvalidState, "State directory lacks a parent"))?
            .join("semantic-batch.json"),
    )?;
    let summary: Value = read_json(summary_path)?;
    let classifications = journal
        .get("classifications")
        .and_then(Value::as_array)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Journal omitted classifications"))?;
    let by_id = classifications
        .iter()
        .filter_map(|row| Some((row.get("assertionId")?.as_str()?, row)))
        .collect::<BTreeMap<_, _>>();
    let mut modules: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    for assertion in batch
        .get("assertions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = assertion
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Batch assertion omitted id"))?;
        let Some(row) = by_id.get(id) else {
            continue;
        };
        let path = assertion
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Batch assertion omitted path"))?;
        let module = path
            .rsplit_once('/')
            .map_or("<root>", |(module, _)| module)
            .to_owned();
        let counts = modules.entry(module).or_default();
        counts.0 = counts.0.saturating_add(1);
        let labels = row
            .get("labels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        let kinds = labels
            .filter_map(|label| label.get("classification").and_then(Value::as_str))
            .collect::<Vec<_>>();
        if !kinds.contains(&"Documented") {
            counts.1 = counts.1.saturating_add(1);
        }
        if kinds
            .iter()
            .all(|kind| matches!(*kind, "Incidental" | "IntentionalIncidental"))
        {
            counts.2 = counts.2.saturating_add(1);
        }
    }
    let reported = summary
        .get("modules")
        .and_then(Value::as_array)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Summary omitted modules"))?;
    for (name, (assertions, no_documented, no_contract)) in modules {
        let module = reported
            .iter()
            .find(|module| module.get("module").and_then(Value::as_str) == Some(name.as_str()))
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Report omitted an expected module"))?;
        let expected_documented_rate = f64::from(u32::try_from(no_documented).unwrap_or(u32::MAX))
            * 100.0
            / f64::from(u32::try_from(assertions).unwrap_or(u32::MAX));
        let expected_contract_rate = f64::from(u32::try_from(no_contract).unwrap_or(u32::MAX))
            * 100.0
            / f64::from(u32::try_from(assertions).unwrap_or(u32::MAX));
        if module.get("assertionCount").and_then(Value::as_u64) != Some(assertions as u64)
            || module
                .get("noExplicitlyDocumentedPromiseCount")
                .and_then(Value::as_u64)
                != Some(no_documented as u64)
            || module
                .get("noApplicableContractCheckCount")
                .and_then(Value::as_u64)
                != Some(no_contract as u64)
            || module
                .get("noExplicitlyDocumentedPromiseRate")
                .and_then(Value::as_f64)
                != Some(expected_documented_rate)
            || module
                .get("noApplicableContractCheckRate")
                .and_then(Value::as_f64)
                != Some(expected_contract_rate)
        {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Report module '{name}' differs from persisted native classifications"),
            ));
        }
    }
    Ok(())
}

fn compare_state(fixture: &Path, workspace: &Path) -> Result<(), AppError> {
    let expected = relative_files(&fixture.join("state"), &fixture.join("state"))?;
    let actual = relative_files(&workspace.join("state"), &workspace.join("state"))?
        .into_iter()
        .filter(|path| {
            !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
        })
        .collect::<Vec<_>>();
    if expected != actual {
        return Err(fail(
            ErrorKind::InvalidState,
            "The continuation changed the durable state file set",
        ));
    }
    for relative in expected {
        if !same_bytes(
            &fixture.join("state").join(&relative),
            &workspace.join("state").join(relative),
        )? {
            return Err(fail(
                ErrorKind::InvalidState,
                "The continuation changed a durable state file",
            ));
        }
    }
    Ok(())
}

fn relative_files(root: &Path, current: &Path) -> Result<Vec<PathBuf>, AppError> {
    let mut paths = Vec::new();
    collect_relative_files(root, current, &mut paths)?;
    paths.sort();
    Ok(paths)
}

fn collect_relative_files(
    root: &Path,
    current: &Path,
    paths: &mut Vec<PathBuf>,
) -> Result<(), AppError> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            collect_relative_files(root, &entry.path(), paths)?;
        } else {
            paths.push(
                entry
                    .path()
                    .strip_prefix(root)
                    .map(Path::to_path_buf)
                    .map_err(|error| {
                        fail(
                            ErrorKind::InvalidState,
                            format!("Cannot relativize state path: {error}"),
                        )
                    })?,
            );
        }
    }
    Ok(())
}

fn find_json_files(root: &Path) -> Result<Vec<Value>, AppError> {
    let mut values = Vec::new();
    collect_json(root, &mut values)?;
    Ok(values)
}

fn collect_json(root: &Path, values: &mut Vec<Value>) -> Result<(), AppError> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            collect_json(&entry.path(), values)?;
        } else if entry.path().extension().is_some_and(|ext| ext == "json")
            && let Ok(value) = serde_json::from_slice(&fs::read(entry.path())?)
        {
            values.push(value);
        }
    }
    Ok(())
}

fn last_receipt(mut receipts: Vec<Value>, description: &str) -> Result<Value, AppError> {
    receipts.pop().ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            format!("A {description} receipt is required"),
        )
    })
}

fn path_field(value: &Value, field: &str) -> Result<PathBuf, AppError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(Path::new)
        .map(strip_windows_extended_prefix)
        .ok_or_else(|| fail(ErrorKind::InvalidState, format!("Receipt omitted {field}")))
}

fn same_existing_path(left: &Path, right: &Path) -> Result<bool, AppError> {
    Ok(fs::canonicalize(left)? == fs::canonicalize(right)?)
}

fn same_bytes(left: &Path, right: &Path) -> Result<bool, AppError> {
    Ok(left.is_file() && right.is_file() && fs::read(left)? == fs::read(right)?)
}

fn checkout_root(expectations_path: &Path) -> Result<&Path, AppError> {
    expectations_path
        .ancestors()
        .nth(4)
        .ok_or_else(|| fail(ErrorKind::InvalidInput, "Cannot locate repository root"))
}

fn read_json(path: &Path) -> Result<Value, AppError> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
