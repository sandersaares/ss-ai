//! Executable contract for the provider-independent test-audit namespace.
#![allow(
    clippy::indexing_slicing,
    reason = "The test indexes JSON fields from its own fixed executable responses."
)]

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, from_slice, json, to_vec_pretty};
use ss_ai_runtime::DEFAULT_OUTPUT_BUDGET_BYTES;
use tempfile::TempDir;

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn help_lists_the_native_workflow_without_provider_authentication() {
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .arg("test-audit")
        .arg("--help")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    for command in [
        "initialize",
        "prepare-assignment",
        "review-candidates",
        "reinitialize",
        "search",
        "context",
        "evidence",
        "next-batch",
        "record-batch",
        "advance",
        "submit",
        "compare",
        "report",
        "render-viewer",
    ] {
        assert!(stdout.contains(command), "{command}");
    }
    assert!(stdout.contains("test-audit <COMMAND>"));
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn prepare_assignment_writes_both_authority_envelopes_and_receipts() {
    let root = tempfile::tempdir().unwrap();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    let skill = root.path().join("ss-test-audit");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "# ss-test-audit\n").unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "/// Returns the documented value.\npub fn value() -> i32 { 1 }\n\n#[test]\nfn checks_value() { assert_eq!(value(), 1); }\n",
    )
    .unwrap();
    let profile = write_contract_profile(root.path(), "src/", "rustPublicItemDoc");

    let initialize = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "initialize", "--repository-path"])
        .arg(&repository)
        .args(["--contract-profile-path"])
        .arg(&profile)
        .args(["--state-directory"])
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        initialize.status.success(),
        "{}",
        String::from_utf8_lossy(&initialize.stderr)
    );

    let batch_path = state.join("batch.json");
    let next = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "next-batch", "--state-directory"])
        .arg(&state)
        .args(["--output-path"])
        .arg(&batch_path)
        .output()
        .unwrap();
    assert!(
        next.status.success(),
        "{}",
        String::from_utf8_lossy(&next.stderr)
    );

    let semantic_output = state.join("semantic-assignment.json");
    let semantic_submission = state.join("semantic-submission.json");
    let semantic = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "prepare-assignment", "--state-directory"])
        .arg(&state)
        .args(["--batch-path"])
        .arg(&batch_path)
        .args(["--contract-profile-path"])
        .arg(&profile)
        .args(["--skill-root"])
        .arg(&skill)
        .args(["--authority", "semanticClassification"])
        .args(["--submission-output-path"])
        .arg(&semantic_submission)
        .args(["--output-path"])
        .arg(&semantic_output)
        .output()
        .unwrap();
    assert!(
        semantic.status.success(),
        "{}",
        String::from_utf8_lossy(&semantic.stderr)
    );
    let semantic_receipt: Value = from_slice(&semantic.stdout).unwrap();
    assert_eq!(semantic_receipt["schemaVersion"], 1);
    assert_eq!(semantic_receipt["authority"], "semanticClassification");
    assert!(
        semantic_receipt["assignmentSha256"]
            .as_str()
            .is_some_and(|value| value.len() == 64)
    );
    let semantic_assignment: Value = from_slice(&fs::read(&semantic_output).unwrap()).unwrap();
    assert_eq!(
        semantic_assignment["submissionOutputPath"],
        semantic_submission
            .canonicalize()
            .unwrap_or_else(|_| {
                state
                    .canonicalize()
                    .unwrap()
                    .join(semantic_submission.file_name().unwrap())
            })
            .to_str()
            .unwrap()
    );
    assert!(Path::new(semantic_assignment["executable"].as_str().unwrap()).is_absolute());

    let evidence_output = state.join("evidence-assignment.json");
    let evidence = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "prepare-assignment", "--state-directory"])
        .arg(&state)
        .args(["--batch-path"])
        .arg(&batch_path)
        .args(["--contract-profile-path"])
        .arg(&profile)
        .args(["--skill-root"])
        .arg(&skill)
        .args(["--authority", "evidence-only"])
        .args(["--output-path"])
        .arg(&evidence_output)
        .output()
        .unwrap();
    assert!(
        evidence.status.success(),
        "{}",
        String::from_utf8_lossy(&evidence.stderr)
    );
    let evidence_receipt: Value = from_slice(&evidence.stdout).unwrap();
    assert_eq!(evidence_receipt["authority"], "evidenceOnly");
    assert!(evidence_receipt["submissionOutputPath"].is_null());
    let evidence_assignment: Value = from_slice(&fs::read(&evidence_output).unwrap()).unwrap();
    assert!(evidence_assignment["submissionOutputPath"].is_null());
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn prepare_assignment_rejects_missing_directory_arguments() {
    let root = tempfile::tempdir().unwrap();
    let skill = root.path().join("skill");
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "# ss-test-audit\n").unwrap();
    let missing_state = root.path().join("missing-state");
    let missing_skill = root.path().join("missing-skill");
    let output = root.path().join("assignment.json");
    for arguments in [
        vec![
            "--state-directory".to_owned(),
            missing_state.display().to_string(),
            "--batch-path".to_owned(),
            root.path().join("batch.json").display().to_string(),
            "--contract-profile-path".to_owned(),
            root.path()
                .join("contract-profile.json")
                .display()
                .to_string(),
            "--skill-root".to_owned(),
            skill.display().to_string(),
            "--authority".to_owned(),
            "evidence-only".to_owned(),
            "--output-path".to_owned(),
            output.display().to_string(),
        ],
        vec![
            "--state-directory".to_owned(),
            root.path().display().to_string(),
            "--batch-path".to_owned(),
            root.path().join("batch.json").display().to_string(),
            "--contract-profile-path".to_owned(),
            root.path()
                .join("contract-profile.json")
                .display()
                .to_string(),
            "--skill-root".to_owned(),
            missing_skill.display().to_string(),
            "--authority".to_owned(),
            "evidence-only".to_owned(),
            "--output-path".to_owned(),
            output.display().to_string(),
        ],
    ] {
        let command = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .args(["test-audit", "prepare-assignment"])
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            !command.status.success(),
            "{}",
            String::from_utf8_lossy(&command.stdout)
        );
        assert!(String::from_utf8_lossy(&command.stderr).contains("must be an existing directory"));
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn initialize_help_exposes_pinned_commit_pair_inputs() {
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "initialize", "--help"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("--base-commit"));
    assert!(stdout.contains("--head-commit"));
    assert!(stdout.contains("--base-ref"));
    assert!(stdout.contains("--head-ref"));
    assert!(stdout.contains("--comparison"));
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn comparison_rejects_working_tree_mode_instead_of_being_ignored() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    let profile = write_contract_profile(root.path(), ".", "sourceLine");
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "initialize", "--repository-path"])
        .arg(&repository)
        .args(["--comparison", "merge-base"])
        .args(["--contract-profile-path"])
        .arg(&profile)
        .args(["--state-directory"])
        .arg(root.path().join("state"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("--comparison requires --head-ref or exact commit inputs")
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn executable_accepts_multi_query_search_and_compact_submit() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "/// A documented value.\npub fn value() -> i32 { 1 }\n\n#[test]\nfn checks_value() { assert_eq!(value(), 1); }\n",
    )
    .unwrap();
    let profile_path = write_contract_profile(root.path(), "src/", "rustPublicItemDoc");

    let initialize = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "initialize", "--repository-path"])
        .arg(&repository)
        .args(["--contract-profile-path"])
        .arg(&profile_path)
        .args(["--state-directory"])
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        initialize.status.success(),
        "{}",
        String::from_utf8_lossy(&initialize.stderr)
    );
    assert_initialize_transition(&initialize.stdout, 0, "next-batch");

    let search = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "search", "--state-directory"])
        .arg(&state)
        .args(["--query", "documented", "--query", "checks value"])
        .output()
        .unwrap();
    assert!(
        search.status.success(),
        "{}",
        String::from_utf8_lossy(&search.stderr)
    );
    let search: Value = from_slice(&search.stdout).unwrap();
    assert_eq!(search["queryCount"], 2);
    let evidence_handle = search["results"][0]["matches"][0]["evidenceHandle"]
        .as_str()
        .unwrap();
    assert_evidence_card(&state, evidence_handle);

    let batch_path = state.join("batch-one.json");
    let next = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "next-batch", "--state-directory"])
        .arg(&state)
        .args(["--output-path"])
        .arg(&batch_path)
        .output()
        .unwrap();
    assert!(next.status.success());
    let next: Value = from_slice(&next.stdout).unwrap();
    let batch_path = next["batchPath"].as_str().unwrap();
    let batch: Value = from_slice(&fs::read(batch_path).unwrap()).unwrap();
    assert_context_card(&state, &batch);
    let evidence_handle = search["results"][0]["matches"][0]["evidenceHandle"].clone();
    let submission_path = state.join("submission.json");
    fs::write(
        &submission_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": next["batchFingerprint"],
            "rows": [{
                "assertionId": batch["assertions"][0]["id"],
                "actualOutcome": "The test observes the documented function value.",

                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Documented",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The function returns the documented value",
                    "rationale": "The declaration and documentation establish the checked outcome.",
                    "citationHandles": [evidence_handle],
                    "decisiveClause": "A documented value.",
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [{
                    "testId": batch["assertions"][0]["containingTestId"],
                    "subjectScopeId": "repository",
                    "perspective": "external"
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let next_path = state.join("batch-two.json");
    let submit = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "submit", "--state-directory"])
        .arg(&state)
        .args(["--batch-path"])
        .arg(batch_path)
        .args(["--submission-path"])
        .arg(&submission_path)
        .args(["--output-path"])
        .arg(&next_path)
        .output()
        .unwrap();
    assert!(
        submit.status.success(),
        "{}",
        String::from_utf8_lossy(&submit.stderr)
    );
    let submit: Value = from_slice(&submit.stdout).unwrap();
    assert_eq!(submit["record"]["remaining"], 0);
    assert_eq!(submit["nextBatch"]["batchCount"], 0);
    assert_eq!(submit["nextAction"], "report");
    assert_eq!(submit["finalResponseAllowed"], false);
    assert!(submit["nextBatch"]["displayPath"].is_string());

    let report = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "report", "--state-directory"])
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        report.status.success(),
        "{}",
        String::from_utf8_lossy(&report.stderr)
    );
    let report: Value = from_slice(&report.stdout).unwrap();
    assert_eq!(report["nextAction"], "complete");
    assert_eq!(report["finalResponseAllowed"], true);
    let summary: Value =
        from_slice(&fs::read(report["summaryJsonPath"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(summary["schemaVersion"], 10);
    assert_eq!(summary["testCount"], report["testCount"]);
    assert_eq!(summary["classificationCounts"]["Documented"], 1);
    let summary_text = fs::read_to_string(report["summaryPath"].as_str().unwrap()).unwrap();
    assert!(summary_text.contains("Documented: 1/1"));

    let details: Value =
        from_slice(&fs::read(report["detailsJsonPath"].as_str().unwrap()).unwrap()).unwrap();
    let predicate = "assert_eq!(value(), 1)";
    assert_eq!(details["testInventory"][0]["name"], "checks_value");
    assert_eq!(
        details["assertionTrace"][0]["assertion"]["expression"],
        predicate
    );
    let details_text = fs::read_to_string(report["detailsPath"].as_str().unwrap()).unwrap();
    assert!(details_text.contains("checks_value"));
    assert!(details_text.contains(predicate));
    let viewer_text = fs::read_to_string(report["viewerPath"].as_str().unwrap()).unwrap();
    assert!(viewer_text.contains("<!doctype html>"));
    assert!(viewer_text.contains("Test audit evidence viewer"));
    assert_viewer_rerender(&state, &report, &viewer_text);
    let containing_test = details["assertionTrace"][0]["assertion"]["containingTestId"]
        .as_str()
        .unwrap();
    assert!(details_text.contains(&format!("- Calling tests: {containing_test}")));
    assert_canonical_report_receipt(&report);
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn review_candidates_cli_paginates_with_offset_and_count() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "/// Public helper.\npub fn api(index: usize) -> Option<usize> { Some(index) }\n\n#[test]\nfn checks_candidates() {\n    api(1).expect(\"first\");\n    api(2).expect(\"second\");\n    api(3).expect(\"third\");\n}\n",
    )
    .unwrap();
    let profile_path = write_contract_profile(root.path(), "src/", "rustPublicItemDoc");

    let init = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "initialize", "--repository-path"])
        .arg(&repository)
        .args(["--contract-profile-path"])
        .arg(&profile_path)
        .args(["--state-directory"])
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert_initialize_transition(&init.stdout, 3, "review-candidates");

    let page_one = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "review-candidates", "--state-directory"])
        .arg(&state)
        .args(["--output-path"])
        .arg(root.path().join("page-1.json"))
        .args(["--offset", "0", "--count", "2"])
        .output()
        .unwrap();
    assert!(
        page_one.status.success(),
        "{}",
        String::from_utf8_lossy(&page_one.stderr)
    );
    let page_one: Value = from_slice(&page_one.stdout).unwrap();
    assert_eq!(page_one["pageCount"], 2);
    assert_eq!(page_one["remaining"], 1);
    assert_eq!(page_one["nextOffset"], 2);
    assert_eq!(page_one["nextAction"], "review-candidates");
    assert_eq!(page_one["finalResponseAllowed"], false);

    let page_two = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "review-candidates", "--state-directory"])
        .arg(&state)
        .args(["--output-path"])
        .arg(root.path().join("page-2.json"))
        .args(["--offset", "2", "--count", "2"])
        .output()
        .unwrap();
    assert!(
        page_two.status.success(),
        "{}",
        String::from_utf8_lossy(&page_two.stderr)
    );
    let page_two: Value = from_slice(&page_two.stdout).unwrap();
    assert_eq!(page_two["pageCount"], 1);
    assert_eq!(page_two["remaining"], 0);
    assert!(page_two["nextOffset"].is_null());
    assert_eq!(page_two["nextAction"], "next-batch");
    assert_eq!(page_two["finalResponseAllowed"], false);
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn search_spills_when_one_match_per_query_still_exceeds_output_budget() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();

    let mut source = String::new();
    for query_index in 0..10 {
        for match_index in 0..2 {
            writeln!(
                source,
                "/// budget-marker-{query_index} {}\npub fn matched_{query_index}_{match_index}() {{}}\n",
                "padding ".repeat(220)
            )
            .unwrap();
        }
    }
    fs::write(repository.join("src/lib.rs"), source).unwrap();
    let profile_path = write_contract_profile(root.path(), "src/", "rustPublicItemDoc");
    let initialize = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "initialize", "--repository-path"])
        .arg(&repository)
        .args(["--contract-profile-path"])
        .arg(&profile_path)
        .args(["--state-directory"])
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        initialize.status.success(),
        "{}",
        String::from_utf8_lossy(&initialize.stderr)
    );

    let mut search = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
    search
        .args(["test-audit", "search", "--state-directory"])
        .arg(&state)
        .args(["--limit", "1"]);
    for query_index in 0..10 {
        search
            .arg("--query")
            .arg(format!("budget-marker-{query_index}"));
    }
    let search = search.output().unwrap();
    assert!(
        search.status.success(),
        "{}",
        String::from_utf8_lossy(&search.stderr)
    );
    assert!(search.stdout.len().saturating_sub(1) <= DEFAULT_OUTPUT_BUDGET_BYTES);

    let descriptor: Value = from_slice(&search.stdout).unwrap();
    assert_eq!(descriptor["delivery"], "file");
    assert!(
        descriptor["totalBytes"].as_u64().unwrap()
            > u64::try_from(DEFAULT_OUTPUT_BUDGET_BYTES).unwrap()
    );
    let spill_path = Path::new(descriptor["path"].as_str().unwrap());
    assert!(
        fs::canonicalize(spill_path)
            .unwrap()
            .starts_with(fs::canonicalize(&state).unwrap())
    );
    let spilled: Value = from_slice(&fs::read(spill_path).unwrap()).unwrap();
    assert_eq!(spilled["queryCount"], 10);
    for result in spilled["results"].as_array().unwrap() {
        assert_eq!(result["matches"].as_array().unwrap().len(), 1);
        assert_eq!(result["truncated"], true);
    }
}

/// Verifies the pre-batch transition fields on an `initialize` receipt.
fn assert_initialize_transition(stdout: &[u8], expected_candidates: usize, expected_action: &str) {
    let receipt: Value = from_slice(stdout).unwrap();
    assert_eq!(receipt["candidateCount"], expected_candidates);
    assert_eq!(receipt["nextAction"], expected_action);
    assert_eq!(receipt["finalResponseAllowed"], false);
}

/// Verifies that compatible report data can acquire the current viewer template.
fn assert_viewer_rerender(state: &Path, report: &Value, viewer_text: &str) {
    let refreshed_path = state.join("refreshed-index.html");
    let refreshed = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "render-viewer", "--viewer-path"])
        .arg(report["viewerPath"].as_str().unwrap())
        .args(["--output-path"])
        .arg(&refreshed_path)
        .output()
        .unwrap();
    assert!(
        refreshed.status.success(),
        "{}",
        String::from_utf8_lossy(&refreshed.stderr)
    );
    let refreshed: Value = from_slice(&refreshed.stdout).unwrap();
    assert_eq!(
        Path::new(refreshed["viewerPath"].as_str().unwrap()),
        fs::canonicalize(&refreshed_path).unwrap()
    );
    let refreshed_text = fs::read_to_string(refreshed_path).unwrap();
    assert_eq!(
        embedded_viewer_data(viewer_text),
        embedded_viewer_data(&refreshed_text)
    );

    let grouping_path = state.join("grouping.json");
    let grouping_bytes = b"not parsed after destination alias validation";
    fs::write(&grouping_path, grouping_bytes).unwrap();
    let aliased_output = state.join("grouping-output.json");
    fs::hard_link(&grouping_path, &aliased_output).unwrap();
    let rejected = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "render-viewer", "--viewer-path"])
        .arg(report["viewerPath"].as_str().unwrap())
        .args(["--output-path"])
        .arg(&aliased_output)
        .args(["--grouping-path"])
        .arg(&grouping_path)
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).starts_with("invalidInput: "));
    assert_eq!(fs::read(&grouping_path).unwrap(), grouping_bytes);
}

/// Extracts the immutable viewer payload to prove a presentation refresh changes no audit data.
fn embedded_viewer_data(html: &str) -> Value {
    let marker = r#"<script id="audit-data" type="application/json">"#;
    let (_, after_marker) = html.split_once(marker).unwrap();
    let (payload, _) = after_marker.split_once("</script>").unwrap();
    from_slice(payload.as_bytes()).unwrap()
}

/// Verifies complete owner context through the executable boundary.
fn assert_context_card(state: &Path, batch: &Value) {
    let context = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "context", "--state-directory"])
        .arg(state)
        .args(["--assertion-id"])
        .arg(batch["assertions"][0]["id"].as_str().unwrap())
        .output()
        .unwrap();
    assert!(
        context.status.success(),
        "{}",
        String::from_utf8_lossy(&context.stderr)
    );
    let context: Value = from_slice(&context.stdout).unwrap();
    assert!(
        context["owner"]["source"]
            .as_str()
            .unwrap()
            .contains("fn checks_value()")
    );
    assert_eq!(context["assertion"]["id"], batch["assertions"][0]["id"]);
    assert_eq!(context["containingTest"]["name"], "checks_value");
    assert!(
        context["bindingCandidates"].is_array() && context["relatedEvidenceCandidates"].is_array()
    );
}

/// Verifies complete handle-bound evidence through the executable boundary.
fn assert_evidence_card(state: &Path, evidence_handle: &str) {
    let evidence = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "evidence", "--state-directory"])
        .arg(state)
        .args(["--evidence-handle"])
        .arg(evidence_handle)
        .output()
        .unwrap();
    assert!(
        evidence.status.success(),
        "{}",
        String::from_utf8_lossy(&evidence.stderr)
    );
    let evidence: Value = from_slice(&evidence.stdout).unwrap();
    assert_eq!(evidence["evidenceHandle"], evidence_handle);
    assert!(evidence["text"].as_str().unwrap().contains("documented"));
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn executable_accepts_exact_initialization_corrections() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("tests")).unwrap();
    fs::write(
        repository.join("tests/check.rs"),
        "#[test]\nfn checks() {\n    let holder = callback_fixture;\n    holder.expect(\"fixture still present\");\n}\n",
    )
    .unwrap();
    let correction_path = root.path().join("inventory-corrections.json");
    fs::write(
        &correction_path,
        to_vec_pretty(&json!({
            "schemaVersion": 1,
            "repositoryRevision": "unversioned",
            "corrections": [{
                "path": "tests/check.rs",
                "line": 4,
                "endLine": 4,
                "expression": "holder.expect(\"fixture still present\")",
                "candidateRole": "fixtureSetup",
                "candidateDisposition": "excluded",
                "reason": "This option is populated only by callback-local test state."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let profile_path = write_contract_profile(root.path(), "tests/", "sourceLine");

    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["test-audit", "initialize", "--repository-path"])
        .arg(&repository)
        .args(["--correction-path"])
        .arg(&correction_path)
        .args(["--contract-profile-path"])
        .arg(&profile_path)
        .args(["--state-directory"])
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["schemaVersion"], 16);
    assert!(
        receipt["sourceRoles"]
            .as_array()
            .unwrap()
            .contains(&json!("rustPublicItemDoc"))
    );
    assert_eq!(receipt["assertionCount"], 0);
    assert_eq!(receipt["correctionCount"], 1);
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["corrections"][0]["assertionId"], "A000001");
    assert_eq!(
        inventory["corrections"][0]["fileSha256"],
        inventory["files"][0]["sha256"]
    );
}

/// Supplies the explicit public-source policy required by the CLI.
fn write_contract_profile(root: &Path, path_prefix: &str, source_role: &str) -> std::path::PathBuf {
    let path = root.join("contract-profile.json");
    fs::write(
        &path,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "library API",
            "interface": "Rust library",
            "audience": "crate users",
            "entryPoints": ["pub items"],
            "internalSurfaces": ["test fixtures"],
            "subjectScopes": [{"id": "repository", "pathPrefix": "."}],
            "authorities": [{
                "id": "rustPublicDocs",
                "pathPrefix": path_prefix,
                "interface": "Rust library",
                "purpose": "behavioralDesign",
                "documentationScope": "external",
                "subjectScopeIds": ["repository"],
                "sourceRoles": [source_role],
                "admissible": true,
                "authority": "public item documentation",
                "scope": "documented Rust API behavior"
            }],
            "unresolved": []
        }))
        .unwrap(),
    )
    .unwrap();
    path
}

/// Verifies that the CLI receipt exposes the canonical report artifacts.
fn assert_canonical_report_receipt(report: &Value) {
    assert!(report.get("tracePath").is_none());
    assert!(report.get("testInventoryPath").is_none());
    assert!(report["viewerPath"].as_str().is_some_and(|path| {
        Path::new(path)
            .file_name()
            .is_some_and(|name| name == "index.html")
    }));
    assert!(
        !report["detailsJsonPath"]
            .as_str()
            .map(Path::new)
            .unwrap()
            .parent()
            .unwrap()
            .join("trace.json")
            .exists()
    );
    assert!(
        !report["detailsJsonPath"]
            .as_str()
            .map(Path::new)
            .unwrap()
            .parent()
            .unwrap()
            .join("test-inventory.json")
            .exists()
    );
}
