//! Prepares the Phase 1-2 state consumed by the Phase 3 deduplication task.

use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;

use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_workflow::file_inventory::{
    BuildFileInventoryOptions, GroupFileInventoryOptions, InventoryBuildMode, MAX_GROUP_BYTES,
    MAX_GROUP_FILES, build_file_inventory, group_file_inventory,
};
use ss_ai_review_workflow::review_filter;
use ss_ai_review_workflow::review_work::{self, ValidationPhase};
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, SourceCheckoutKind, prepare_source,
};
use ss_ai_review_workflow::worker_input::{
    OUTPUT_LIMIT, PrepareFilterWorkersOptions, PrepareReviewWorkersOptions,
    PrepareWriteupWorkersOptions, prepare_filter_workers, prepare_review_workers,
    prepare_writeup_workers,
};
use ss_ai_runtime::{ErrorKind, LockMode, NativeProcess, ResourceLock, SystemClock, fail};

use super::{
    checkout_root, copy_directory, find_on_path, output_root, required_value_path, write_json,
};

/// Creates a clean Phase 3 workspace and native review state.
pub fn prepare(output: Option<&Path>) -> Result<(), AppError> {
    let checkout = checkout_root();
    let fixture =
        checkout.join("evals/ss-review/fixtures/stages/phase3-deduplication-and-adjudication");
    let default = checkout
        .join("evals/ss-review/fixtures/.eval-cache/stages/phase3-deduplication-and-adjudication");
    let output = output_root(output, &default)?;
    let utility = find_on_path("ss-ai")?;
    let clock = SystemClock::default();
    let _lock = ResourceLock::open(&output, LockMode::Exclusive, &clock)?;

    super::review_deep::remove_if_exists(&output)?;
    copy_directory(&fixture, &output)?;
    let state = output.join("review-state");
    fs::write(
        output.join("review-state-path.txt"),
        state.to_string_lossy().as_bytes(),
    )?;
    for generated in [
        "review-source.json",
        "file-inventory.json",
        "file-groups.json",
        "review-filter",
        "review-work",
        "findings",
    ] {
        super::review_deep::remove_if_exists(&state.join(generated))?;
    }
    fs::create_dir_all(state.join("findings"))?;

    let source_root = crate::paths::canonicalize_path(&output.join("subject"))?;
    let process = NativeProcess::new(&state);
    let _source = prepare_source(
        &PrepareSourceOptions {
            session_state: &state,
            worktree_root_override: None,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(&source_root),
            pinned_commit: None,
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &process,
        &clock,
    )?;
    fs::write(
        state.join("scope.md"),
        [
            "Review mode: existing-state",
            "Content boundary: subject",
            &format!(
                "Source revision: directory snapshot {}",
                source_root.display()
            ),
            "Comparison: none",
            "Pre-existing findings: excluded",
            "Repository instructions: not authorized",
            "Review cache lookup behavior in the existing subject.",
        ]
        .join("\n"),
    )?;
    fs::write(
        state.join("references.md"),
        "No additional reference material applies.",
    )?;

    let inventory_path = state.join("file-inventory.json");
    let groups_path = state.join("file-groups.json");
    build_file_inventory(
        &BuildFileInventoryOptions {
            session_state: &state,
            mode: InventoryBuildMode::ExistingState,
            base_commit: None,
            head_commit: None,
            include_paths: &[],
            output_path: &inventory_path,
            expected_commit: None,
            expected_generation: None,
            replace: true,
        },
        &process,
        &clock,
    )?;
    group_file_inventory(
        &GroupFileInventoryOptions {
            inventory_path: &inventory_path,
            output_path: &groups_path,
            max_files: MAX_GROUP_FILES,
            max_bytes: MAX_GROUP_BYTES,
            replace: true,
        },
        &clock,
    )?;

    let filter_directory = state.join("review-filter");
    let filter_receipt = review_filter::create(
        &review_filter::CreateOptions {
            session_state: &state,
            scope_path: &state.join("scope.md"),
            overview_path: &state.join("content-overview.md"),
            inventory_path: &inventory_path,
            file_groups_path: &groups_path,
            focus_area_directory: &state.join("focus-areas"),
            repository_root: &source_root,
            output_directory: &filter_directory,
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &clock,
    )?;
    let filter_manifest_path = required_value_path(&filter_receipt, "manifestPath")?;
    let filter_manifest: Value = serde_json::from_slice(&fs::read(&filter_manifest_path)?)?;
    let filter_workers = prepare_filter_workers(
        &PrepareFilterWorkersOptions {
            filter_manifest_path: &filter_manifest_path,
            session_state: &state,
            output_directory: &filter_directory,
            skill_root: &checkout.join("skills/ss-review"),
            executable: &utility,
            count: NonZeroUsize::new(10).expect("ten is nonzero"),
            include_open_assignments: false,
            context_path: None,
            max_bytes: OUTPUT_LIMIT,
            expected_commit: None,
            expected_generation: None,
        },
        &clock,
    )?;
    let focus_areas = filter_manifest
        .get("focusAreas")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ErrorKind::InvalidState,
                "Filter manifest omitted focus areas",
            )
        })?;
    for worker in items(&filter_workers)? {
        let assignment_path = required_value_path(worker, "assignmentPath")?;
        let draft_path = assignment_output_path(&assignment_path)?;
        let decisions = focus_areas
            .iter()
            .filter_map(|focus| focus.get("focusAreaId").and_then(Value::as_str))
            .map(|id| {
                let relevant = id == "focus-001";
                json!({
                    "focusAreaId": id,
                    "relevant": relevant,
                    "reason": if relevant {
                        "The cache replacement and read behavior are in scope."
                    } else {
                        "The selected cache behavior is covered by the primary focus area."
                    }
                })
            })
            .collect::<Vec<_>>();
        write_json(
            &draft_path,
            &json!({
                "schemaVersion": 3,
                "groupId": worker["groupId"],
                "inspectedFileContents": true,
                "decisions": decisions
            }),
        )?;
        review_filter::record_decision(
            &filter_manifest_path,
            &draft_path,
            &assignment_path,
            &clock,
        )?;
    }
    let sealed = review_filter::validate(&filter_manifest_path, true, &clock)?;
    if sealed.get("isValid").and_then(Value::as_bool) != Some(true)
        || sealed.get("sealed").and_then(Value::as_bool) != Some(true)
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "Native review filter preparation did not produce a valid sealed checkpoint",
        ));
    }

    let work_directory = state.join("review-work");
    let work_receipt = review_work::create_from_filter(
        &filter_manifest_path,
        &state.join("findings"),
        &work_directory,
        NonZeroUsize::new(2).expect("two is nonzero"),
        &clock,
    )?;
    let manifest_path = required_value_path(&work_receipt, "manifestPath")?;
    let reviewers = prepare_review_workers(
        &PrepareReviewWorkersOptions {
            manifest_path: &manifest_path,
            session_state: &state,
            output_directory: &work_directory,
            skill_root: &checkout.join("skills/ss-review"),
            executable: &utility,
            count: None,
            include_open_assignments: false,
            context_path: None,
            max_bytes: OUTPUT_LIMIT,
            expected_commit: None,
            expected_generation: None,
        },
        &clock,
    )?;
    for reviewer in items(&reviewers)? {
        let draft_path = assignment_output_path(&required_value_path(reviewer, "assignmentPath")?)?;
        write_json(
            &draft_path,
            &json!({
                "schemaVersion": 1,
                "reviewerId": reviewer["reviewerId"],
                "excludedFiles": [],
                "assessments": [
                    {
                        "findingId": "R01-001",
                        "path": "src/cache.rs",
                        "title": "Record replaced",
                        "evidence": [{"path": "src/cache.rs", "line": 2}],
                        "prose": "Replacement lacks durable provenance."
                    },
                    {
                        "findingId": "R01-002",
                        "path": "src/cache.rs",
                        "title": "Distinguish miss",
                        "evidence": [{"path": "src/cache.rs", "line": 5}],
                        "prose": "Missing values need a distinct result."
                    },
                    {
                        "findingId": "R02-001",
                        "path": "src/cache.rs",
                        "title": "Preserve provenance",
                        "evidence": [{"path": "src/cache.rs", "line": 2}],
                        "prose": "The overwrite loses replacement history."
                    }
                ]
            }),
        )?;
    }
    review_work::aggregate_detection(&manifest_path, &clock)?;
    let detection = review_work::validate_phase(
        &manifest_path,
        &state.join("findings"),
        ValidationPhase::Detection,
        &clock,
    )?;
    require_valid(&detection, "Native review detection preparation")?;

    let writeups = prepare_writeup_workers(
        &PrepareWriteupWorkersOptions {
            manifest_path: &manifest_path,
            session_state: &state,
            output_directory: &work_directory,
            skill_root: &checkout.join("skills/ss-review"),
            executable: &utility,
            count: NonZeroUsize::new(3).expect("three is nonzero"),
            include_open_assignments: false,
            context_path: None,
            max_bytes: OUTPUT_LIMIT,
            expected_commit: None,
            expected_generation: None,
        },
        &clock,
    )?;
    let details = [
        (
            "Record the replaced cache entry",
            "The replacement is not recorded.",
            "The cache overwrites an entry without recording its prior value.",
            "The previous entry cannot be audited.",
            "Record the previous value before replacement.",
            2,
        ),
        (
            "Distinguish a cache miss",
            "Missing entries collapse into the value domain.",
            "No explicit miss state is returned.",
            "Callers cannot distinguish absence from absence-sensitive values.",
            "Return a typed miss result.",
            5,
        ),
        (
            "Preserve replacement provenance",
            "The previous cache value is overwritten without a record.",
            "The operation duplicates the missing provenance observation.",
            "Operators lose replacement history.",
            "Persist replacement provenance.",
            2,
        ),
    ];
    let writeup_items = items(&writeups)?;
    if writeup_items.len() != details.len() {
        return Err(fail(
            ErrorKind::InvalidState,
            "Native writeup preparation produced an unexpected item count",
        ));
    }
    for (item, detail) in writeup_items.iter().zip(details) {
        let draft_path = assignment_output_path(&required_value_path(item, "assignmentPath")?)?;
        write_json(
            &draft_path,
            &json!({
                "schemaVersion": 1,
                "finding": {
                    "title": detail.0,
                    "description": detail.1,
                    "reasoning": detail.2,
                    "consequence": detail.3,
                    "recommendedAction": detail.4,
                    "references": [],
                    "impactedLocations": [],
                    "anchor": {
                        "kind": "line",
                        "path": "src/cache.rs",
                        "startLine": detail.5,
                        "endLine": detail.5,
                        "side": "right"
                    }
                }
            }),
        )?;
    }
    review_work::aggregate_writeups(&manifest_path, &clock)?;
    let verified = review_work::validate_phase(
        &manifest_path,
        &state.join("findings"),
        ValidationPhase::Writeups,
        &clock,
    )?;
    require_valid(&verified, "Native Phase 2 fixture verification")?;

    println!("Prepared review stage fixture at {}.", output.display());
    Ok(())
}

fn items(value: &Value) -> Result<&[Value], AppError> {
    value
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Worker preparation omitted items"))
}

fn assignment_output_path(path: &Path) -> Result<std::path::PathBuf, AppError> {
    let assignment: Value = serde_json::from_slice(&fs::read(path)?)?;
    required_value_path(&assignment, "outputPath")
}

fn require_valid(receipt: &Value, label: &str) -> Result<(), AppError> {
    if receipt.get("isValid").and_then(Value::as_bool) == Some(true) {
        Ok(())
    } else {
        Err(fail(ErrorKind::InvalidState, format!("{label} failed")))
    }
}
