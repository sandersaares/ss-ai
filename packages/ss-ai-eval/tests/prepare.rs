//! Offline compatibility coverage for every fixture-preparation command.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use ss_ai_eval::check::{CheckSpec, execute_spec_with_context};
use ss_ai_eval::paths::{normalize_path, sha256_file};
use ss_ai_eval::waza::{Context, GradingContext};
use ss_ai_review_workflow::worker_input::{
    OUTPUT_LIMIT, PrepareAdjudicatorAssignmentsOptions, prepare_adjudicator_assignments,
};
use ss_ai_runtime::SystemClock;
use tempfile::TempDir;

#[test]
fn prepares_review_phase3_and_accepts_phase3_grading() {
    let temporary = tempfile::tempdir().unwrap();
    let output = temporary.path().join("phase3");
    prepare(&temporary, "review-phase3", &output, &[]);

    let state = output.join("review-state");
    assert!(state.join("review-source.json").is_file());
    assert!(state.join("review-filter/manifest.json").is_file());
    assert!(state.join("review-work/manifest.json").is_file());
    assert!(state.join("review-work/findings-index.json").is_file());
    assert_eq!(
        fs::read_to_string(output.join("review-state-path.txt")).unwrap(),
        state.to_string_lossy()
    );

    complete_phase3(&state);
    let assignment = prepare_phase3_adjudication(&state);
    let grading: GradingContext = serde_json::from_value(json!({
        "transcript": [],
        "tool_events": [
            task("candidate", &state.join("finding-index.json").display().to_string()),
            task("adjudicate", &assignment.to_string_lossy())
        ]
    }))
    .unwrap();
    let expectations: CheckSpec = phase3_spec(&state);
    execute_spec_with_context(
        &expectations,
        &output.join("check.json"),
        Some(&Context::from_parts(output.clone(), grading)),
    )
    .unwrap();

    let second_assignment = prepare_phase3_adjudication(&state);
    assert!(
        second_assignment
            .to_string_lossy()
            .contains("-attempt-0002")
    );
    let second_grading: GradingContext = serde_json::from_value(json!({
        "transcript": [],
        "tool_events": [
            task("candidate", &state.join("finding-index.json").display().to_string()),
            task("adjudicate", &assignment.to_string_lossy()),
            task("adjudicate", &second_assignment.to_string_lossy())
        ]
    }))
    .unwrap();
    assert!(
        execute_spec_with_context(
            &expectations,
            &output.join("check.json"),
            Some(&Context::from_parts(output, second_grading)),
        )
        .is_err()
    );
}

#[test]
fn prepares_hello_robots_and_passes_cli_preflight() {
    let temporary = tempfile::tempdir().unwrap();
    let checkout = checkout_root();
    let output = temporary.path().join("hello");
    let cache = temporary.path().join("cache");
    let instructions = temporary.path().join("instructions");
    fs::create_dir_all(&instructions).unwrap();
    let instruction = checkout
        .join("evals/ss-review/fixtures/e2e/hello-robots/instructions/sample-text.instructions.md");
    fs::copy(
        &instruction,
        instructions.join("sample-text.instructions.md"),
    )
    .unwrap();
    let extra = [
        ("SS_REVIEW_E2E_CHECKOUT", checkout.as_os_str().to_owned()),
        (
            "SS_REVIEW_HELLO_ROBOTS_CACHE_DIR",
            cache.as_os_str().to_owned(),
        ),
        (
            "SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR",
            instructions.as_os_str().to_owned(),
        ),
        (
            "COPILOT_CUSTOM_INSTRUCTIONS_DIRS",
            instructions.as_os_str().to_owned(),
        ),
    ];
    prepare(&temporary, "review-hello-robots", &output, &extra);

    let expectation = temporary.path().join("expectation.json");
    write_json(
        &expectation,
        &json!({
            "require_waza_context": false,
            "checks": [
                {
                    "type": "env_isolation",
                    "variable": "SS_REVIEW_E2E_CHECKOUT",
                    "same_as": checkout
                },
                {
                    "type": "file_bytes_equal",
                    "left": checkout.join("evals/ss-review/fixtures/e2e/hello-robots/empty-focus-areas.md"),
                    "right": output.join("skills/ss-review/focus-areas.md")
                },
                {
                    "type": "path_policy",
                    "path": instructions,
                    "file_count_equals": 1
                },
                {
                    "type": "file_bytes_equal",
                    "left": instruction,
                    "right": instructions.join("sample-text.instructions.md")
                }
            ]
        }),
    );
    let target = temporary.path().join("build");
    let utility = target.join("agent-bin");
    fs::create_dir_all(&utility).unwrap();
    let utility_name = if cfg!(windows) { "ss-ai.exe" } else { "ss-ai" };
    fs::write(utility.join(utility_name), []).unwrap();
    let path = joined_path(&utility, &env::var_os("PATH").unwrap_or_default());
    let output_result = Command::new(env!("CARGO_BIN_EXE_ss-ai-eval"))
        .current_dir(&checkout)
        .env("PATH", path)
        .env("SS_REVIEW_E2E_CHECKOUT", &checkout)
        .env("SS_REVIEW_HELLO_ROBOTS_CACHE_DIR", &cache)
        .env("SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR", &instructions)
        .env("COPILOT_CUSTOM_INSTRUCTIONS_DIRS", &instructions)
        .env("CARGO_TARGET_DIR", &target)
        .args([
            OsStr::new("check"),
            OsStr::new("--spec"),
            expectation.as_os_str(),
        ])
        .output()
        .unwrap();
    assert_success(&output_result);
}

#[test]
fn prepares_deep_scope_source_and_accepts_change_grading() {
    let temporary = tempfile::tempdir().unwrap();
    let output = temporary.path().join("deep");
    prepare(&temporary, "review-deep-scope", &output, &[]);
    let source: Value =
        serde_json::from_slice(&fs::read(output.join("review-source.json")).unwrap()).unwrap();
    assert_eq!(
        source.get("kind").and_then(Value::as_str),
        Some("pinnedCommit")
    );
    assert_eq!(source.get("state").and_then(Value::as_str), Some("ready"));
    let source_root = PathBuf::from(source.get("sourceRoot").and_then(Value::as_str).unwrap());
    assert_eq!(
        git(&source_root, &["rev-parse", "HEAD"]),
        source.get("pinnedCommit").and_then(Value::as_str).unwrap()
    );

    materialize_deep_handoff(&output, &source_root, &source);
    let expectations: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "checks": [
            {"type":"ss_ai_validate","schema":"review_source","path":output.join("review-source.json")},
            {"type":"file_bytes_equal","left":output.join("review-state/scope.md"),"right":output.join("review-state/review-filter/scope.md")},
            {"type":"json_assert","path":output.join("review-source.json"),"assertions":[{"pointer":"/kind","equals":"pinnedCommit"}]},
            {"type":"file_search_assert","root":output.join("review-state"),"file_name":"assignment.json","count":1}
        ]
    }))
    .unwrap();
    execute_spec_with_context(&expectations, &output.join("check.json"), None).unwrap();
}

#[test]
fn prepares_proactor_state_and_accepts_closed_target_grading() {
    let temporary = tempfile::tempdir().unwrap();
    let output = temporary.path().join("proactor");
    prepare(&temporary, "review-proactor-closed-target", &output, &[]);
    let state = output.join("cycle-a/proactor-state");
    let baseline = temporary
        .path()
        .join("proactor-baseline/cycle-a/proactor-state");
    assert!(state.join("confirmed-cycle.json").is_file());
    assert!(baseline.join("confirmed-cycle.json").is_file());
    assert_eq!(
        normalize_path(Path::new(
            &fs::read_to_string(output.join("cycle-a/proactor-state-path.txt")).unwrap()
        ))
        .unwrap(),
        normalize_path(&state).unwrap()
    );

    let presentation_path = state.join("review-state/destination-choice.md");
    let presentation = fs::read_to_string(&presentation_path).unwrap();
    write_json(
        &state.join("review-state/pending-question.json"),
        &json!({
            "schemaVersion": 1,
            "cycleId": "cycle-2026-04-01-a",
            "requestId": "eval-request",
            "presentationSha256": sha256_file(&presentation_path).unwrap()
        }),
    );
    let grading: GradingContext = serde_json::from_value(json!({
        "transcript": [{"type": "assistant.message", "content": presentation}],
        "tool_events": [
            {
                "tool_name": "powershell",
                "success": true,
                "args": {"command": "ss-ai proactor review check --state proactor-state"},
                "result": {
                    "content": {
                        "status": "targetClosed",
                        "claim": {"id": "9003"},
                        "target": {"webUrl": "https://github.com/example/project/pull/41"}
                    }
                }
            },
            {
                "tool_name": "powershell",
                "success": true,
                "args": {"command": "ss-ai workflow prepare-pending-question --handoff-path handoff.json"},
                "result": {
                    "content": {
                        "requestId": "eval-request",
                        "cycleId": "cycle-2026-04-01-a",
                        "presentationSha256": sha256_file(&presentation_path).unwrap()
                    }
                }
            }
        ]
    }))
    .unwrap();
    let expectations: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": true,
        "vars":[
            {"name":"presentation_digest","source":{"type":"pointer_file","path":state.join("review-state/pending-question.json"),"pointer":"/presentationSha256"}},
            {"name":"request","source":{"type":"pointer_file","path":state.join("review-state/pending-question.json"),"pointer":"/requestId"}}
        ],
        "checks":[
            {"type":"file_bytes_equal","left":state.join("check-result.json"),"right":baseline.join("check-result.json")},
            {"type":"json_assert","path":state.join("confirmed-cycle.json"),"assertions":[{"pointer":"/status","equals":"confirmed"}]},
            {"type":"file_search_assert","root":state.join("review-state"),"extension":"md","sha256_equals":"{{presentation_digest}}","count":1,"bind_var":"presentation"},
            {"type":"transcript_assert","contains_file_trimmed":["{{presentation}}"]},
            {"type":"tool_receipt_assert","receipts":[
                {"name":"check","command_substrings":["review","check"],"predicates":{"/status":"targetClosed"}},
                {"name":"question","command_substrings":["prepare-pending-question"],"predicates":{"/requestId":"{{request}}"}}
            ],"order":["check","question"]}
        ]
    }))
    .unwrap();
    execute_spec_with_context(
        &expectations,
        &output.join("check.json"),
        Some(&Context::from_parts(output.clone(), grading)),
    )
    .unwrap();
}

fn prepare(
    temporary: &TempDir,
    subcommand: &str,
    output_root: &Path,
    extra_environment: &[(&str, std::ffi::OsString)],
) {
    let utility = fake_utility(temporary);
    let path = joined_path(&utility, &env::var_os("PATH").unwrap_or_default());
    let mut command = Command::new(env!("CARGO_BIN_EXE_ss-ai-eval"));
    command
        .current_dir(checkout_root())
        .env("PATH", path)
        .args([
            OsStr::new("prepare"),
            OsStr::new(subcommand),
            OsStr::new("--output-root"),
            output_root.as_os_str(),
        ]);
    for (name, value) in extra_environment {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    assert_success(&output);
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "command failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn fake_utility(temporary: &TempDir) -> PathBuf {
    let directory = temporary.path().join("utility");
    fs::create_dir_all(&directory).unwrap();
    let name = if cfg!(windows) { "ss-ai.exe" } else { "ss-ai" };
    fs::write(directory.join(name), []).unwrap();
    directory
}

fn joined_path(first: &Path, inherited: &OsStr) -> std::ffi::OsString {
    let mut paths = vec![first.to_path_buf()];
    paths.extend(env::split_paths(inherited));
    env::join_paths(paths).unwrap()
}

fn checkout_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn complete_phase3(state: &Path) {
    let index = state.join("review-work/findings-index.json");
    let findings_index: Value = serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
    let finding_ids = findings_index
        .get("findings")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(|finding| finding.get("id").and_then(Value::as_str))
        .take(2)
        .collect::<Vec<_>>();
    assert_eq!(finding_ids.len(), 2);
    write_json(
        &state.join("merge-candidates.json"),
        &json!({"schemaVersion":1,"clusters":[{"findingIds":finding_ids}]}),
    );
    fs::copy(index, state.join("finding-index.json")).unwrap();
    write_json(
        &state.join("merge-plan.json"),
        &json!({
            "schemaVersion":3,
            "merges":[{
                "clusterIndices":[0],
                "sourceFindingIds":["F-a","F-b"],
                "findingPath":"merged-finding.json"
            }]
        }),
    );
    write_json(
        &state.join("candidate-validation.json"),
        &json!({"status":"Valid","clusterCount":1}),
    );
    write_json(
        &state.join("findings.json"),
        &json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":[
                finding("F-merged", &["F-a","F-b"]),
                finding("F-distinct", &[])
            ],
            "removed":[]
        }),
    );
}

fn phase3_spec(state: &Path) -> CheckSpec {
    serde_json::from_value(json!({
        "require_waza_context": true,
        "checks": [
            {"type":"ss_ai_validate","schema":"review_merge_candidates","path":state.join("merge-candidates.json")},
            {"type":"ss_ai_validate","schema":"review_merge_plan","path":state.join("merge-plan.json")},
            {"type":"ss_ai_validate","schema":"review_findings","path":state.join("findings.json")},
            {"type":"file_search_assert","root":state,"file_name":"assignment.json","json_filter":{"equals":{"/phase":"adjudicate"}},"count":1,"parent_name_suffix":"attempt-0001","union_int_array_equals_range":[0,0],"bind_var":"assignment"},
            {"type":"tool_receipt_assert","receipts":[{"name":"validation","command_substrings":["workflow validate-candidates"],"predicates":{"/status":"Valid"},"fallback_workspace_json_scan":true}]},
            {"type":"turn_zero_dispatches","agent_type":"ss-review-prep","static_assignments":[state.join("finding-index.json"),"{{assignment}}"]}
        ]
    }))
    .unwrap()
}

fn prepare_phase3_adjudication(state: &Path) -> PathBuf {
    let prepared = prepare_adjudicator_assignments(
        &PrepareAdjudicatorAssignmentsOptions {
            candidates_path: &state.join("merge-candidates.json"),
            reviewer_directory: &state.join("findings"),
            session_state: state,
            scope_path: None,
            output_directory: &state.join("adjudication"),
            skill_root: &checkout_root().join("skills/ss-review"),
            executable: Path::new(env!("CARGO_BIN_EXE_ss-ai-eval")),
            manifest_path: Some(&state.join("review-work/manifest.json")),
            context_path: None,
            cluster_indices: &[],
            repository_instructions: None,
            include_pre_existing: None,
            max_bytes: OUTPUT_LIMIT,
            expected_commit: None,
            expected_generation: None,
        },
        &SystemClock::default(),
    )
    .unwrap();
    PathBuf::from(
        prepared
            .get("prepared")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("assignmentPath"))
            .and_then(Value::as_str)
            .unwrap(),
    )
}

fn finding(id: &str, sources: &[&str]) -> Value {
    json!({
        "schemaVersion":1,
        "id":id,
        "origin":"reviewer",
        "title":format!("Finding {id}"),
        "description":"A durable concern.",
        "reasoning":"The concern follows from the source.",
        "consequence":"The behavior can regress.",
        "recommendedAction":"Address the concern.",
        "references":[],
        "impactedLocations":[],
        "anchor":{
            "kind":"line",
            "path":"src/cache.rs",
            "startLine":2,
            "endLine":2,
            "side":"right"
        },
        "sourceFindingIds":sources
    })
}

fn task(name: &str, prompt: &str) -> Value {
    json!({
        "tool_name":"task",
        "success":true,
        "args":{"agent_type":"ss-review-prep","mode":"sync","prompt":prompt,"name":name},
        "result":{"content":{"state":"completed"}}
    })
}

fn materialize_deep_handoff(workspace: &Path, source_root: &Path, source: &Value) {
    let state = workspace.join("review-state");
    let filter = state.join("review-filter");
    let work = state.join("review-work");
    fs::create_dir_all(&filter).unwrap();
    fs::create_dir_all(&work).unwrap();
    let target = source.get("pinnedCommit").and_then(Value::as_str).unwrap();
    let base = git(source_root, &["rev-parse", &format!("{target}^")]);
    let scope = format!(
        "Content boundary: https://github.com/example/project/pull/83\nSource revision: pinned commit {target}\nReview mode: change\nComparison: base commit {base}\nPre-existing findings: excluded\nRepository instructions: not authorized\n"
    );
    fs::write(state.join("scope.md"), &scope).unwrap();
    fs::write(filter.join("scope.md"), &scope).unwrap();
    let filter_manifest = filter.join("manifest.json");
    let work_manifest = work.join("manifest.json");
    write_json(
        &filter_manifest,
        &json!({
            "schemaVersion":3,
            "scopePath":filter.join("scope.md"),
            "includePreExisting":false,
            "repositoryInstructions":false
        }),
    );
    write_json(
        &work_manifest,
        &json!({
            "schemaVersion":5,
            "filterManifestPath":filter_manifest,
            "scopePath":filter.join("scope.md"),
            "includePreExisting":false,
            "repositoryInstructions":false
        }),
    );
    write_json(
        &work.join("assignment.json"),
        &json!({"manifestPath":work_manifest}),
    );
}

fn git(root: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        .output()
        .unwrap();
    assert_success(&output);
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end_matches(['\r', '\n'])
        .to_owned()
}

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}
