//! Grades durable Phase 3 deduplication and adjudication state.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::Deserialize;
use serde_json::Value;
use ss_ai_review_workflow::findings;
use ss_ai_review_workflow::workflow_plan::{PlanItem, PlanKind, read};
use ss_ai_runtime::{ErrorKind, SystemClock, fail};

use crate::expect::load_expectation;
use crate::paths::{canonicalize_path, normalize_path};
use crate::waza::{Context, successful_command_json_values, verify_turn_zero_dispatches};

/// Declarative Phase 3 outcome counts and dispatch policy.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Expectations {
    /// Repository-relative state directory.
    pub state_directory: PathBuf,
    /// Evaluator-owned prepared state relative to the trusted checkout root.
    #[serde(default)]
    pub prepared_state_directory: Option<PathBuf>,
    /// Expected number of candidate clusters.
    pub expected_candidate_cluster_count: usize,
    /// Expected number of merged findings.
    pub expected_merged_finding_count: usize,
    /// Expected final consolidated finding count.
    pub expected_surviving_finding_count: usize,
    /// Whether a validation receipt is mandatory.
    pub require_candidate_validation_receipt: bool,
    /// Whether all candidate clusters must be assigned exactly once.
    pub require_exact_cluster_assignment_coverage: bool,
    /// Mandatory managed-worker dispatch contract.
    pub turn_zero_dispatch: TurnZeroDispatchExpectations,
}

/// One managed-worker profile accepted for Phase 3.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct TurnZeroDispatchExpectations {
    /// Agent type required for preparation and adjudication.
    pub expected_agent_type: String,
    /// Whether coordinator coaching is forbidden.
    pub forbid_write_agent: bool,
    /// Whether model and reasoning profile overrides are forbidden.
    pub forbid_model_or_reasoning_override: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Assignment {
    phase: String,
    cluster_indices: Vec<usize>,
}

/// Grades Phase 3 from a Waza context.
pub fn grade(context: &Context, expectations_path: &Path) -> Result<(), AppError> {
    let expectations: Expectations = load_expectation(expectations_path)?;
    grade_with_checkout(context, &checkout_root(expectations_path)?, &expectations)
}

/// Grades parsed expectations for deterministic integration tests.
pub fn grade_with_expectations(
    context: &Context,
    expectations: &Expectations,
) -> Result<(), AppError> {
    if expectations.prepared_state_directory.is_some() {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Prepared Phase 3 state requires a trusted checkout root",
        ));
    }
    grade_phase3(
        context,
        &context.workspace_dir.join(&expectations.state_directory),
        expectations,
    )
}

/// Grades parsed expectations against prepared state from a trusted checkout.
pub fn grade_with_checkout(
    context: &Context,
    checkout: &Path,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let state = if let Some(prepared) = &expectations.prepared_state_directory {
        let trusted = checkout.join(prepared);
        verify_prepared_state_pointer(context, checkout, &trusted)?;
        trusted
    } else {
        context.workspace_dir.join(&expectations.state_directory)
    };
    grade_phase3(context, &state, expectations)
}

fn grade_phase3(
    context: &Context,
    state: &Path,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let clock = SystemClock::default();
    let candidates = read(
        PlanKind::MergeCandidates,
        &state.join("merge-candidates.json"),
        &clock,
    )?;
    let merge_plan = read(PlanKind::MergePlan, &state.join("merge-plan.json"), &clock)?;
    let findings = findings::read_artifact(&state.join("findings.json"), &clock)?;
    if candidates.items().len() != expectations.expected_candidate_cluster_count {
        return Err(fail(
            ErrorKind::InvalidState,
            "Phase 3 candidate cluster count differs from the expectation",
        ));
    }
    if merge_plan.items().len() != expectations.expected_merged_finding_count {
        return Err(fail(
            ErrorKind::InvalidState,
            "Phase 3 merge-plan count differs from the expectation",
        ));
    }
    let final_findings = findings
        .get("findings")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "findings.json lacks a finding array",
            )
        })?;
    if final_findings.len() != expectations.expected_surviving_finding_count {
        return Err(fail(
            ErrorKind::InvalidState,
            "Phase 3 surviving finding count differs from the expectation",
        ));
    }
    verify_merged_sources(final_findings, &merge_plan)?;
    verify_assignments(state, expectations, candidates.items().len())?;
    if expectations.require_candidate_validation_receipt {
        verify_candidate_validation(state, context)?;
    }

    let assignments = assignment_paths(state)?;
    let mut identities = vec![
        state
            .join("finding-index.json")
            .to_string_lossy()
            .into_owned(),
    ];
    identities.extend(
        assignments
            .iter()
            .map(|path| path.to_string_lossy().into_owned()),
    );
    let identity_refs = identities.iter().map(String::as_str).collect::<Vec<_>>();
    verify_turn_zero_dispatches(
        &context.grading.tool_events,
        &expectations.turn_zero_dispatch.expected_agent_type,
        &identity_refs,
    )?;
    if !expectations.turn_zero_dispatch.forbid_write_agent
        || !expectations
            .turn_zero_dispatch
            .forbid_model_or_reasoning_override
    {
        return Err(fail(
            ErrorKind::InvalidInput,
            "Phase 3 requires the strict managed-worker dispatch policy",
        ));
    }
    Ok(())
}

fn verify_prepared_state_pointer(
    context: &Context,
    checkout: &Path,
    trusted: &Path,
) -> Result<(), AppError> {
    let pointer_path = context.workspace_dir.join("review-state-path.txt");
    if !pointer_path.exists() {
        return Ok(());
    }
    let pointer = fs::read_to_string(&pointer_path)?;
    let raw = Path::new(pointer.trim());
    let candidates = if raw.is_absolute() {
        vec![raw.to_path_buf()]
    } else {
        vec![context.workspace_dir.join(raw), checkout.join(raw)]
    };
    let trusted = canonicalize_path(trusted)?;
    if !candidates
        .iter()
        .any(|candidate| canonicalize_path(candidate).is_ok_and(|candidate| candidate == trusted))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            format!(
                "review-state-path.txt does not point to trusted Phase 3 state {}",
                normalize_path(&trusted)?.display()
            ),
        ));
    }
    Ok(())
}

fn checkout_root(expectations_path: &Path) -> Result<PathBuf, AppError> {
    expectations_path
        .ancestors()
        .nth(4)
        .map(Path::to_path_buf)
        .ok_or_else(|| fail(ErrorKind::InvalidInput, "Cannot locate repository root"))
}

fn verify_merged_sources(
    findings: &[Value],
    plan: &ss_ai_review_workflow::workflow_plan::Plan,
) -> Result<(), AppError> {
    let actual = findings
        .iter()
        .filter_map(|finding| finding.get("sourceFindingIds").and_then(Value::as_array))
        .filter(|sources| sources.len() > 1)
        .count();
    let expected = plan
        .items()
        .iter()
        .filter(|item| matches!(item, PlanItem::Merge(_)))
        .count();
    if actual != expected {
        return Err(fail(
            ErrorKind::InvalidState,
            "Consolidated merged source IDs do not match the merge plan",
        ));
    }
    for item in plan.items() {
        let PlanItem::Merge(merge) = item else {
            return Err(fail(
                ErrorKind::InvalidState,
                "Merge plan contains a non-merge item",
            ));
        };
        let expected = merge
            .source_finding_ids
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        if !findings.iter().any(|finding| {
            let actual = finding
                .get("sourceFindingIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<HashSet<_>>();
            actual == expected
        }) {
            return Err(fail(
                ErrorKind::InvalidState,
                "A planned merge did not survive in findings.json",
            ));
        }
    }
    Ok(())
}

fn verify_assignments(
    state: &Path,
    expectations: &Expectations,
    cluster_count: usize,
) -> Result<(), AppError> {
    let assignments = assignment_paths(state)?;
    if assignments.is_empty() {
        return Err(fail(
            ErrorKind::InvalidState,
            "Phase 3 did not retain an adjudication assignment",
        ));
    }
    let mut covered = Vec::new();
    for path in assignments {
        let assignment: Assignment = serde_json::from_slice(&fs::read(path)?)?;
        if assignment.phase != "adjudicate" || assignment.cluster_indices.is_empty() {
            return Err(fail(
                ErrorKind::InvalidState,
                "A Phase 3 assignment is not an adjudication assignment",
            ));
        }
        covered.extend(assignment.cluster_indices);
    }
    if expectations.require_exact_cluster_assignment_coverage {
        covered.sort_unstable();
        if covered != (0..cluster_count).collect::<Vec<_>>() {
            return Err(fail(
                ErrorKind::InvalidState,
                "Phase 3 assignments do not cover each candidate cluster exactly once",
            ));
        }
    }
    Ok(())
}

fn assignment_paths(state: &Path) -> Result<Vec<PathBuf>, AppError> {
    let mut found = Vec::new();
    find_assignments(state, &mut found)?;
    if !found.is_empty() {
        for assignment in &found {
            let parent = assignment
                .parent()
                .ok_or_else(|| fail(ErrorKind::InvalidState, "Assignment lacks a parent"))?;
            let parent_name = parent
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| fail(ErrorKind::InvalidState, "Assignment parent is not UTF-8"))?;
            if !parent_name.ends_with("-attempt-0001") {
                return Err(fail(
                    ErrorKind::InvalidState,
                    "Phase 3 retained an assignment outside its first attempt",
                ));
            }
            if let Some(root) = parent.parent() {
                for entry in fs::read_dir(root)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if entry.file_type()?.is_dir()
                        && name.contains("-attempt-")
                        && !name.ends_with("-attempt-0001")
                    {
                        return Err(fail(
                            ErrorKind::InvalidState,
                            "Phase 3 retained a later assignment attempt",
                        ));
                    }
                }
            }
        }
    }
    Ok(found)
}

fn find_assignments(path: &Path, found: &mut Vec<PathBuf>) -> Result<(), AppError> {
    if !path.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            find_assignments(&entry.path(), found)?;
        } else if entry.file_name() == "assignment.json" {
            let assignment: Value = serde_json::from_slice(&fs::read(entry.path())?)?;
            if assignment.get("phase").and_then(Value::as_str) == Some("adjudicate") {
                found.push(entry.path());
            }
        }
    }
    Ok(())
}

fn verify_candidate_validation(state: &Path, context: &Context) -> Result<(), AppError> {
    let path = state.join("candidate-validation.json");
    if path.is_file() {
        let receipt: Value = serde_json::from_slice(&fs::read(path)?)?;
        if receipt.get("status").and_then(Value::as_str) == Some("Valid") {
            return Ok(());
        }
        return Err(fail(
            ErrorKind::InvalidState,
            "candidate-validation.json is not a valid receipt",
        ));
    }
    let valid = successful_command_json_values(
        &context.grading.tool_events,
        &["workflow validate-candidates"],
    )
    .iter()
    .any(|receipt| receipt.get("status").and_then(Value::as_str) == Some("Valid"));
    if valid {
        Ok(())
    } else {
        Err(fail(
            ErrorKind::InvalidState,
            "No durable or stdout candidate-validation receipt was observed",
        ))
    }
}
