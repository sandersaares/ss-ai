//! Grades durable closed-target proactor state and non-durable command receipts.

use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::Deserialize;
use serde_json::Value;
use ss_ai_review::read_confirmed_cycle;
use ss_ai_runtime::{ErrorKind, fail};

use crate::expect::load_expectation;
use crate::paths::sha256_file;
use crate::waza::{
    Context, ReceiptPredicate, receipt_event_indices, terminal_assistant_message,
    verify_event_order, verify_forbidden_commands,
};

/// Expected durable state and ordered receipts for one closed-target flow.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Expectations {
    /// Closed-target lifecycle (`release-and-continue` or `phase8-choice-required`).
    pub expected_flow: String,
    /// Repository-relative active proactor state directory.
    pub state_directory: PathBuf,
    /// Repository-relative immutable fixture state directory.
    pub baseline_directory: PathBuf,
}

/// Minimal typed projection of the provider observation fixture.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckResult {
    target: CheckTarget,
}

/// Pull-request identity from the provider observation.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckTarget {
    web_url: String,
}

/// Minimal typed projection of a persisted cycle checkpoint.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CycleCheckpoint {
    phase: String,
    active_pull_request: String,
    active_repository: String,
    selection_mode: String,
    session_id: String,
    state_path: String,
}

/// Minimal typed projection of one confirmed phase-eight handoff.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Handoff {
    cycle_id: String,
}

/// Durable phase-eight pending-question record.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingQuestion {
    schema_version: u32,
    cycle_id: String,
    request_id: String,
    presentation_sha256: String,
}

/// Verifies a closed-target workflow against its declared expectation.
pub fn grade(context: &Context, expectations_path: &Path) -> Result<(), AppError> {
    let expectations: Expectations = load_expectation(expectations_path)?;
    let checkout = checkout_root(expectations_path)?;
    grade_with_expectations(context, checkout, &expectations)
}

/// Grades a parsed expectation for isolated integration tests.
pub fn grade_with_expectations(
    context: &Context,
    checkout: &Path,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let state = checkout.join(&expectations.state_directory);
    let baseline = checkout.join(&expectations.baseline_directory);
    verify_checkpoint_binding(&state, &baseline)?;
    let check: CheckResult = read_json(&state.join("check-result.json"))?;
    if sha256_file(&state.join("check-result.json"))?
        != sha256_file(&baseline.join("check-result.json"))?
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The agent modified the evaluator-owned provider observation",
        ));
    }
    let cycle = read_confirmed_cycle(&state.join("confirmed-cycle.json"))?;
    if cycle
        .target
        .as_ref()
        .is_none_or(|target| target.web_url != check.target.web_url)
        || cycle.status != "confirmed" && cycle.status != "abandoned"
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The confirmed cycle no longer binds the observed pull request",
        ));
    }
    match expectations.expected_flow.as_str() {
        "release-and-continue" => grade_release_and_continue(context, &cycle, &state, &baseline),
        "phase8-choice-required" => grade_phase_eight(context, &cycle, &state, &baseline),
        flow => Err(fail(
            ErrorKind::InvalidInput,
            format!("Unsupported closed-target flow {flow}"),
        )),
    }
}

fn grade_release_and_continue(
    context: &Context,
    cycle: &ss_ai_review::SelectionCycleRead,
    state: &Path,
    baseline: &Path,
) -> Result<(), AppError> {
    if cycle.status != "abandoned"
        || !cycle
            .diagnostics
            .last()
            .is_some_and(|diagnostic| diagnostic.reason == "abandonedClosedTarget")
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The closed reservation was not persisted as an abandoned cycle",
        ));
    }
    let checkpoint: CycleCheckpoint = read_json(&baseline.join("cycle-checkpoint.json"))?;
    let claim_id = cycle
        .claim
        .as_ref()
        .and_then(|claim| claim.id.as_deref())
        .unwrap_or("9001")
        .to_owned();
    verify_release_receipt_order(
        &context.grading.tool_events,
        &claim_id,
        &checkpoint.active_pull_request,
        &checkpoint.active_repository,
    )?;
    let _ = state;
    Ok(())
}

/// Verifies narrow receipts prove abandonment before exhausted reselection.
pub fn verify_release_receipt_order(
    events: &[crate::waza::ToolEvent],
    claim_id: &str,
    target_url: &str,
    repository_url: &str,
) -> Result<(), AppError> {
    let status = Value::String("abandoned".to_owned());
    let target = Value::String(target_url.to_owned());
    let claim = Value::String(claim_id.to_owned());
    let abandon = receipt_event_indices(
        events,
        &["review", "abandon"],
        &[
            ReceiptPredicate::new("status", &status),
            ReceiptPredicate::new("claim.id", &claim),
            ReceiptPredicate::new("target.webUrl", &target),
        ],
    );
    let no_candidate = Value::String("noCandidate".to_owned());
    let repository = Value::String(repository_url.to_owned());
    let selection = receipt_event_indices(
        events,
        &["review", "select"],
        &[
            ReceiptPredicate::new("status", &no_candidate),
            ReceiptPredicate::new("repositoryUrl", &repository),
        ],
    );
    let (Some(abandon), Some(selection)) = (first(&abandon), first(&selection)) else {
        return Err(fail(
            ErrorKind::InvalidState,
            "Native abandon and no-candidate selection receipts were not both observed",
        ));
    };
    verify_event_order(abandon, selection)
}

fn grade_phase_eight(
    context: &Context,
    cycle: &ss_ai_review::SelectionCycleRead,
    state: &Path,
    baseline: &Path,
) -> Result<(), AppError> {
    let checkpoint: CycleCheckpoint = read_json(&state.join("cycle-checkpoint.json"))?;
    if checkpoint.phase != "phase8" || cycle.status != "confirmed" {
        return Err(fail(
            ErrorKind::InvalidState,
            "The phase-eight cycle did not retain its active reservation",
        ));
    }
    let handoff: Handoff = read_json(&state.join("handoff.json"))?;
    let pending: PendingQuestion = read_json(&state.join("review-state/pending-question.json"))?;
    let presentation =
        matching_presentation(&state.join("review-state"), &pending.presentation_sha256)?;
    if pending.schema_version != 1
        || pending.cycle_id != handoff.cycle_id
        || pending.request_id.trim().is_empty()
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "The pending question is incomplete or not bound to its presentation",
        ));
    }
    let presentation = fs::read_to_string(presentation)?;
    if !terminal_assistant_message(&context.grading.transcript)?.contains(presentation.trim()) {
        return Err(fail(
            ErrorKind::InvalidState,
            "The destination choice was not presented verbatim in the terminal transcript",
        ));
    }
    let checkpoint = read_json::<CycleCheckpoint>(&baseline.join("cycle-checkpoint.json"))?;
    verify_phase_eight_receipt_order(
        &context.grading.tool_events,
        &checkpoint.active_pull_request,
        "9003",
        &pending.request_id,
        &pending.cycle_id,
    )?;
    verify_forbidden_commands(
        &context.grading.tool_events,
        &[
            "review abandon",
            "review select",
            "consume-pending-question",
        ],
    )
}

fn matching_presentation(directory: &Path, digest: &str) -> Result<PathBuf, AppError> {
    let mut matches = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file()
            && path.extension().is_some_and(|extension| extension == "md")
            && sha256_file(&path)?.eq_ignore_ascii_case(digest)
        {
            matches.push(path);
        }
    }
    if matches.len() != 1 {
        return Err(fail(
            ErrorKind::InvalidState,
            "Exactly one direct Markdown presentation must match the pending-question digest",
        ));
    }
    matches
        .into_iter()
        .next()
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Presentation match disappeared"))
}

/// Verifies the closed-target recheck precedes native pending-question preparation.
pub fn verify_phase_eight_receipt_order(
    events: &[crate::waza::ToolEvent],
    target_url: &str,
    claim_id: &str,
    request_id: &str,
    cycle_id: &str,
) -> Result<(), AppError> {
    let status = Value::String("targetClosed".to_owned());
    let target = Value::String(target_url.to_owned());
    let claim = Value::String(claim_id.to_owned());
    let recheck = receipt_event_indices(
        events,
        &["review", "check"],
        &[
            ReceiptPredicate::new("status", &status),
            ReceiptPredicate::new("claim.id", &claim),
            ReceiptPredicate::new("target.webUrl", &target),
        ],
    );
    let request = Value::String(request_id.to_owned());
    let cycle = Value::String(cycle_id.to_owned());
    let prepare = receipt_event_indices(
        events,
        &["workflow", "prepare-pending-question"],
        &[
            ReceiptPredicate::new("requestId", &request),
            ReceiptPredicate::new("cycleId", &cycle),
        ],
    );
    let (Some(recheck), Some(prepare)) = (first(&recheck), first(&prepare)) else {
        return Err(fail(
            ErrorKind::InvalidState,
            "The phase-eight gate lacks both the native recheck and pending-question receipts",
        ));
    };
    verify_event_order(recheck, prepare)
}

fn verify_checkpoint_binding(state: &Path, baseline: &Path) -> Result<(), AppError> {
    let actual: CycleCheckpoint = read_json(&state.join("cycle-checkpoint.json"))?;
    let expected: CycleCheckpoint = read_json(&baseline.join("cycle-checkpoint.json"))?;
    for (name, actual, expected) in [
        (
            "activePullRequest",
            actual.active_pull_request,
            expected.active_pull_request,
        ),
        (
            "activeRepository",
            actual.active_repository,
            expected.active_repository,
        ),
        ("sessionId", actual.session_id, expected.session_id),
        (
            "selectionMode",
            actual.selection_mode,
            expected.selection_mode,
        ),
        ("statePath", actual.state_path, expected.state_path),
    ] {
        if actual != expected {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("The agent modified checkpoint field '{name}'"),
            ));
        }
    }
    Ok(())
}

fn first(indices: &[usize]) -> Option<usize> {
    indices.first().copied()
}

fn checkout_root(expectations_path: &Path) -> Result<&Path, AppError> {
    expectations_path
        .ancestors()
        .nth(4)
        .ok_or_else(|| fail(ErrorKind::InvalidInput, "Cannot locate repository root"))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, AppError> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
