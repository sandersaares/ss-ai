//! End-to-end coverage for declarative evaluation checks.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;
use ss_ai_eval::check::{CheckSpec, execute_spec_with_context};
use ss_ai_eval::waza::{Context, GradingContext};
use ss_ai_eval::{cargo_tidy, mutant_test};
use ss_ai_review_workflow::markdown_preparation::{Options, prepare};
use ss_ai_runtime::SystemClock;
use tempfile::tempdir;

#[test]
fn exercises_every_variable_source_and_generic_check() {
    let workspace = tempdir().unwrap();
    let data = setup_workspace(workspace.path());
    initialize_git(workspace.path());

    let grading: GradingContext = serde_json::from_value(json!({
        "transcript": [{
            "type": "assistant.message",
            "content": format!(
                "complete captured text {} {} {}",
                workspace.path().join("receipt.json").display(),
                workspace.path().join("captured.txt").display(),
                data.combined.display()
            )
        }],
        "tool_events": [
            {
                "tool_name": "functions.powershell",
                "success": true,
                "args": {"command": "ss-ai receipt-capture"},
                "result": {
                    "content": json!({
                        "status": "ok",
                        "path": workspace.path().join("captured.txt"),
                    }).to_string()
                }
            },
            {
                "tool_name": "functions.task",
                "success": true,
                "args": {
                    "agent_type": "general-purpose",
                    "prompt": format!("assignment {}", workspace.path().join("task.md").display())
                },
                "result": {"content": {}}
            }
        ]
    }))
    .unwrap();
    let context = Context::from_parts(workspace.path().to_owned(), grading);
    let spec = spec(workspace.path());
    execute_spec_with_context(&spec, &workspace.path().join("check.json"), Some(&context)).unwrap();
}

#[test]
fn rejects_negative_predicates_and_unknown_spec_fields() {
    let workspace = tempdir().unwrap();
    fs::write(workspace.path().join("value.json"), r#"{"value":1}"#).unwrap();
    let mut spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "vars": [],
        "checks": [{
            "type": "json_assert",
            "path": workspace.path().join("value.json"),
            "assertions": [{"pointer": "/value", "equals": 2}]
        }]
    }))
    .unwrap();
    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap_err();

    serde_json::from_value::<CheckSpec>(json!({
        "require_waza_context": false,
        "unexpected": true,
        "checks": []
    }))
    .unwrap_err();
    spec.checks.clear();
    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap();
}

#[test]
fn accepts_uppercase_sha256_equals_digest() {
    let workspace = tempdir().unwrap();
    let file = workspace.path().join("result.txt");
    fs::write(&file, "uppercase digest").unwrap();
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "checks": [{
            "type": "file_search_assert",
            "root": workspace.path(),
            "file_name": "result.txt",
            "sha256_equals": digest(&file).to_ascii_uppercase(),
            "count": 1
        }]
    }))
    .unwrap();

    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap();
}

#[test]
#[cfg(windows)]
fn file_bytes_equal_resolves_forward_slashes_after_verbatim_directory() {
    let workspace = tempdir().unwrap();
    let nested = workspace.path().join("nested");
    fs::create_dir_all(&nested).unwrap();
    let expected = workspace.path().join("expected.txt");
    let actual = nested.join("file.txt");
    fs::write(&expected, "verbatim path").unwrap();
    fs::write(&actual, "verbatim path").unwrap();
    let verbatim_dir = format!(r"\\?\{}", workspace.path().display());
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "vars": [{
            "name": "verbatim_dir",
            "source": {"type": "literal", "value": verbatim_dir}
        }],
        "checks": [{
            "type": "file_bytes_equal",
            "left": "{{verbatim_dir}}/nested/file.txt",
            "right": expected
        }]
    }))
    .unwrap();

    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap();
}

#[test]
fn transcript_assert_accepts_file_uri_citations() {
    let workspace = tempdir().unwrap();
    let cited = workspace.path().join("cited.txt");
    fs::write(&cited, "cited").unwrap();
    let citation = url::Url::from_file_path(&cited).unwrap();
    let grading: GradingContext = serde_json::from_value(json!({
        "transcript": [{
            "type": "assistant.message",
            "content": format!("See [{citation}].")
        }],
        "tool_events": []
    }))
    .unwrap();
    let context = Context::from_parts(workspace.path().to_owned(), grading);
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": true,
        "checks": [{
            "type": "transcript_assert",
            "cites_paths": [cited]
        }]
    }))
    .unwrap();

    execute_spec_with_context(&spec, Path::new("check.json"), Some(&context)).unwrap();
}

#[test]
#[cfg(windows)]
fn file_search_json_path_equals_skips_null_and_matches_mixed_windows_path() {
    let workspace = tempdir().unwrap();
    let manifest = workspace.path().join("manifest.json");
    fs::write(&manifest, "{}").unwrap();
    let references = workspace.path().join("references");
    let overview = workspace.path().join("overview");
    fs::create_dir_all(&references).unwrap();
    fs::create_dir_all(&overview).unwrap();
    fs::write(
        references.join("assignment.json"),
        r#"{"manifestPath":null}"#,
    )
    .unwrap();
    let mixed = format!(
        r"\\?\{}",
        manifest.display().to_string().replacen('\\', "/", 2)
    );
    fs::write(
        overview.join("assignment.json"),
        serde_json::to_vec(&json!({"manifestPath": mixed})).unwrap(),
    )
    .unwrap();
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "checks": [{
            "type": "file_search_assert",
            "root": workspace.path(),
            "file_name": "assignment.json",
            "json_path_equals": ["/manifestPath", manifest],
            "count": 1
        }]
    }))
    .unwrap();

    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap();
}

#[test]
fn field_set_equals_file_supports_nested_and_distinct_selectors() {
    let workspace = tempdir().unwrap();
    fs::write(
        workspace.path().join("items.json"),
        r#"{"items":[{"classification":{"assertionId":"A2"}},{"classification":{"assertionId":"A1"}}]}"#,
    )
    .unwrap();
    fs::write(
        workspace.path().join("expected.json"),
        r#"{"expected":[{"assertionId":"A1"},{"assertionId":"A2"}]}"#,
    )
    .unwrap();
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "checks": [{
            "type": "json_collection_assert",
            "path": workspace.path().join("items.json"),
            "array_pointer": "/items",
            "field_set_equals_file": {
                "field": "/classification/assertionId",
                "file_field": "/assertionId",
                "file": workspace.path().join("expected.json"),
                "file_array_pointer": "/expected"
            }
        }]
    }))
    .unwrap();

    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap();
}

#[test]
fn accepts_every_repository_expectation_schema() {
    let root = repository_root().join("evals");
    let mut files = Vec::new();
    collect_expectations(&root, &mut files);
    files.sort();
    assert!(!files.is_empty());

    for path in files {
        let bytes = fs::read(&path).unwrap();
        let suite = path
            .strip_prefix(&root)
            .unwrap()
            .components()
            .next()
            .unwrap()
            .as_os_str()
            .to_string_lossy();
        let result = if suite == "ss-cargo-deps-tidy" {
            serde_json::from_slice::<cargo_tidy::Expectations>(&bytes).map(|_| ())
        } else if suite == "ss-evaluate-mutant" {
            serde_json::from_slice::<mutant_test::Expectations>(&bytes).map(|_| ())
        } else {
            serde_json::from_slice::<CheckSpec>(&bytes).map(|_| ())
        };
        result.unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    }
}

#[test]
fn validates_environment_isolation() {
    let (variable, value) = if cfg!(windows) {
        ("TEMP", std::env::var("TEMP").unwrap())
    } else {
        ("HOME", std::env::var("HOME").unwrap())
    };
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "checks": [{
            "type": "env_isolation",
            "variable": variable,
            "same_as": value
        }]
    }))
    .unwrap();
    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap();
}

#[test]
fn resolves_checkout_from_environment_or_spec_ancestor() {
    if let Ok(mode) = std::env::var("SS_AI_EVAL_CHECKOUT_TEST") {
        let root = PathBuf::from(std::env::var_os("SS_AI_EVAL_CHECKOUT_ROOT").unwrap());
        let spec = spec_for_checkout_check();
        let result = execute_spec_with_context(&spec, &root.join("evals/nested/check.json"), None);
        match mode.as_str() {
            "waza" | "ss" | "ancestor" => result.unwrap(),
            other => panic!("unknown checkout test mode {other}"),
        }
        return;
    }

    let root = tempdir().unwrap();
    let override_checkout = tempdir().unwrap();
    fs::create_dir_all(root.path().join("evals/nested")).unwrap();
    fs::write(root.path().join("Cargo.toml"), "").unwrap();
    fs::write(override_checkout.path().join("Cargo.toml"), "").unwrap();
    for mode in ["waza", "ss", "ancestor"] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "resolves_checkout_from_environment_or_spec_ancestor",
                "--nocapture",
            ])
            .env("SS_AI_EVAL_CHECKOUT_TEST", mode)
            .env("SS_AI_EVAL_CHECKOUT_ROOT", root.path())
            .env_remove("WAZA_CHECKOUT_DIR")
            .env_remove("SS_REVIEW_E2E_CHECKOUT");
        match mode {
            "waza" => {
                command
                    .env("WAZA_CHECKOUT_DIR", override_checkout.path())
                    .env("EXPECTED_CHECKOUT", override_checkout.path());
            }
            "ss" => {
                command
                    .env("SS_REVIEW_E2E_CHECKOUT", override_checkout.path())
                    .env("EXPECTED_CHECKOUT", override_checkout.path());
            }
            "ancestor" => {
                command
                    .env("SS_REVIEW_E2E_CHECKOUT", "relative-checkout")
                    .env("EXPECTED_CHECKOUT", root.path());
            }
            _ => unreachable!(),
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn interpolates_escaped_template_openers_literally() {
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "vars": [{
            "name": "escaped",
            "source": {
                "type": "literal",
                "value": "\\{{CACHE_DIRECTORY}}"
            }
        }],
        "checks": [{
            "type": "text_file_assert",
            "path": "{{TEMP}}/irrelevant",
            "contains": []
        }]
    }))
    .unwrap();
    let path_spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "vars": [{
            "name": "escaped",
            "source": {"type": "literal", "value": "\\{{CACHE_DIRECTORY}}"}
        }],
        "checks": [{
            "type": "env_isolation",
            "variable": "{{escaped}}"
        }]
    }))
    .unwrap();
    assert!(execute_spec_with_context(&spec, Path::new("check.json"), None).is_err());
    assert!(
        execute_spec_with_context(&path_spec, Path::new("check.json"), None)
            .unwrap_err()
            .to_string()
            .contains("{{CACHE_DIRECTORY}}")
    );
}

#[test]
fn processes_manifest_paths_without_manifest_outputs() {
    let workspace = tempdir().unwrap();
    let assignment = workspace.path().join("managed/assignment.json");
    fs::create_dir_all(assignment.parent().unwrap()).unwrap();
    fs::write(
        workspace.path().join("manifest.json"),
        serde_json::to_vec(&json!({
            "workers": [{"output": workspace.path().join("managed")}]
        }))
        .unwrap(),
    )
    .unwrap();
    let grading: GradingContext = serde_json::from_value(json!({
        "transcript": [],
        "tool_events": [{
            "tool_name": "functions.task",
            "success": true,
            "args": {
                "agent_type": "general-purpose",
                "prompt": format!("assignment {}", assignment.display())
            },
            "result": {"content": {}}
        }]
    }))
    .unwrap();
    let context = Context::from_parts(workspace.path().to_owned(), grading);
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": true,
        "checks": [{
            "type": "turn_zero_dispatches",
            "agent_type": "general-purpose",
            "from_manifest_paths": [{
                "path": workspace.path().join("manifest.json"),
                "array_pointer": "/workers",
                "output_pointer": "/output",
                "assignment_suffix": "assignment.json"
            }]
        }]
    }))
    .unwrap();
    execute_spec_with_context(&spec, &workspace.path().join("check.json"), Some(&context)).unwrap();
}

#[test]
fn parses_colon_key_values_and_backticks() {
    let workspace = tempdir().unwrap();
    let path = workspace.path().join("scope.md");
    fs::write(
        &path,
        "- **Content boundary:** `https://github.com/example/project`\n",
    )
    .unwrap();
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "checks": [{
            "type": "text_file_assert",
            "path": path,
            "kv_fields": {
                "Content boundary": {
                    "type": "equals",
                    "value": "https://github.com/example/project"
                }
            }
        }]
    }))
    .unwrap();
    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap();
}

#[test]
fn requires_nested_projected_tuples_to_be_present_in_file() {
    let workspace = tempdir().unwrap();
    fs::write(
        workspace.path().join("items.json"),
        r#"{"items":[{"labels":[{"citations":[{"path":"a.rs","line":1}]}]}]}"#,
    )
    .unwrap();
    fs::write(
        workspace.path().join("expected.json"),
        r#"{"results":[{"matches":[{"path":"a.rs","line":2}]}]}"#,
    )
    .unwrap();
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "checks": [{
            "type": "json_collection_assert",
            "path": workspace.path().join("items.json"),
            "array_pointer": "/items",
            "nested_subset_of_file": {
                "item_array_pointer": "/citations",
                "file": workspace.path().join("expected.json"),
                "file_array_pointer": "/results",
                "file_nested_array_pointer": "/matches",
                "fields": ["path", "line"]
            }
        }]
    }))
    .unwrap();
    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap_err();
}

#[test]
fn rejects_a_matching_file_with_a_forbidden_sibling() {
    let workspace = tempdir().unwrap();
    let result_dir = workspace.path().join("result");
    fs::create_dir_all(&result_dir).unwrap();
    fs::write(result_dir.join("assignment.json"), "{}").unwrap();
    fs::write(result_dir.join("attempt-2.json"), "{}").unwrap();
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "checks": [{
            "type": "file_search_assert",
            "root": workspace.path(),
            "file_name": "assignment.json",
            "forbid_sibling_pattern": "attempt-*.json",
            "count": 1
        }]
    }))
    .unwrap();
    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap_err();
}

#[test]
fn rejects_duplicate_integer_array_coverage() {
    let workspace = tempdir().unwrap();
    fs::write(
        workspace.path().join("one.json"),
        r#"{"clusterIndices":[0,1,1]}"#,
    )
    .unwrap();
    let spec: CheckSpec = serde_json::from_value(json!({
        "require_waza_context": false,
        "checks": [{
            "type": "file_search_assert",
            "root": workspace.path(),
            "file_name": "one.json",
            "union_int_array_equals_range": {
                "array_pointer": "/clusterIndices",
                "start": 0,
                "end": 1
            }
        }]
    }))
    .unwrap();
    execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap_err();
}

#[test]
fn executable_check_stops_at_first_path_hit() {
    if std::env::var_os("SS_AI_EVAL_EXECUTABLE_TEST").is_some() {
        let root = PathBuf::from(std::env::var_os("SS_AI_EVAL_EXECUTABLE_ROOT").unwrap());
        let executable = root.join("inside/tool");
        let spec: CheckSpec = serde_json::from_value(json!({
            "require_waza_context": false,
            "checks": [{
                "type": "path_policy",
                "path": executable,
                "executable_on_path_within": root.join("inside")
            }]
        }))
        .unwrap();
        execute_spec_with_context(&spec, Path::new("check.json"), None).unwrap_err();
        return;
    }

    let root = tempdir().unwrap();
    fs::create_dir_all(root.path().join("outside")).unwrap();
    fs::create_dir_all(root.path().join("inside")).unwrap();
    fs::write(root.path().join("outside/tool"), "").unwrap();
    fs::write(root.path().join("inside/tool"), "").unwrap();
    let path =
        std::env::join_paths(["outside", "inside"].map(|name| root.path().join(name))).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "executable_check_stops_at_first_path_hit",
            "--nocapture",
        ])
        .env("PATH", path)
        .env("SS_AI_EVAL_EXECUTABLE_TEST", "1")
        .env("SS_AI_EVAL_EXECUTABLE_ROOT", root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn spec_for_checkout_check() -> CheckSpec {
    serde_json::from_value(json!({
        "require_waza_context": false,
        "checks": [{
            "type": "path_policy",
            "path": "{{CHECKOUT}}",
            "same_file": "{{ENV:EXPECTED_CHECKOUT}}"
        }]
    }))
    .unwrap()
}

fn spec(workspace: &Path) -> CheckSpec {
    let extended = format!(r"\\?\{}", workspace.display());
    serde_json::from_value(json!({
        "require_waza_context": true,
        "vars": [
            {"name": "literal_root", "source": {"type": "literal", "value": "{{WORKSPACE}}"}},
            {"name": "pointer_path", "source": {"type": "pointer_file", "path": "{{WORKSPACE}}/pointer.json", "pointer": "/path"}},
            {"name": "pointer_json", "source": {"type": "literal", "value": "{\"nested\":\"captured\"}"}},
            {"name": "json_value", "source": {"type": "json_pointer", "var": "pointer_json", "pointer": "/nested"}},
            {"name": "unique_parent", "source": {"type": "find_unique_parent", "root": "{{literal_root}}/unique", "file_name": "only.txt"}},
            {"name": "parent_path", "source": {"type": "parent_of", "var": "pointer_path"}},
            {"name": "head", "source": {"type": "git_rev_parse", "repo": "{{WORKSPACE}}", "rev": "HEAD"}},
            {"name": "environment", "source": {"type": "literal", "value": "{{ENV:PATH}}"}},
            {"name": "temporary", "source": {"type": "literal", "value": "{{TEMP}}"}}
        ],
        "checks": [
            {
                "type": "ss_ai_validate",
                "schema": "test_audit_report_summary",
                "path": "{{WORKSPACE}}/summary.json"
            },
            {
                "type": "ss_ai_render_parity",
                "findings_path": "{{WORKSPACE}}/findings.json",
                "decisions_path": "{{WORKSPACE}}/audit-decisions.json",
                "destination": "tracker",
                "combined_path": "{{WORKSPACE}}/expected/combined.md",
                "rendered_dir": "{{WORKSPACE}}/expected/rendered",
                "expected_finding_ids": ["F1", "F2"],
                "combined_contains": ["iterator"],
                "per_finding_contains": ["src/"],
                "per_finding_not_contains": ["forbidden"]
            },
            {
                "type": "json_assert",
                "path": "{{WORKSPACE}}/assertions.json",
                "assertions": [
                    {"pointer": "/equals", "equals": 7},
                    {"pointer": "/not_equals", "not_equals": 8},
                    {"pointer": "/set", "in_set": ["accepted", "other"]},
                    {"pointer": "/non_empty", "non_empty": true},
                    {"pointer": "/array", "len_equals": 2, "min_len": 1},
                    {"pointer": "/path", "path_equals": "{{WORKSPACE}}/captured.txt"},
                    {"pointer": "/path", "same_file": "{{WORKSPACE}}/captured.txt", "within_dir": "{{WORKSPACE}}"},
                    {"pointer": "/digest",                     "sha256_of_file": "{{WORKSPACE}}/captured.txt"
            },
            {
                    "pointer": "/non_empty",
                    "contains": "ye",
                    "not_contains": "no"}
                ]
            },
            {
                "type": "json_collection_assert",
                "path": "{{WORKSPACE}}/collection.json",
                "array_pointer": "/items",
                "id_set_equals_file": "{{WORKSPACE}}/ids.json",
                "group_set_matches_file": "{{WORKSPACE}}/groups.json",
                "expected_field_sets_by_key": [{
                    "key": "id",
                    "value": "A",
                    "fields": ["id", "evidenceStatus", "groups", "references"],
                    "conditional_fields": {"evidenceStatus": {"confirmed": ["groups"]}}
                }],
                "nested_subset_of_file": {
                    "item_array_pointer": "/references",
                    "file": "{{WORKSPACE}}/nested.json",
                    "file_array_pointer": "/results",
                    "fields": ["id"]
                },
                "any_item_matches": {"equals": {"/id": "A"}, "non_empty": ["/groups"]},
                "forbid_any_item_matches": {"equals": {"/id": "Z"}}
            },
            {
                "type": "file_bytes_equal",
                "left": "{{WORKSPACE}}/captured.txt",
                "right": "{{WORKSPACE}}/captured-copy.txt"
            },
            {
                "type": "dir_tree_equal",
                "left": "{{WORKSPACE}}/tree/left",
                "right": "{{WORKSPACE}}/tree/right",
                "ignore_extensions": [".ignored"],
                "compare_bytes": true
            },
            {
                "type": "path_policy",
                "path": "{{WORKSPACE}}/captured.txt",
                "same_file": "{{WORKSPACE}}/captured.txt",
                "within_dir": "{{WORKSPACE}}",
                "strictly_within_dir": extended,
                "file_count_equals": 1,
                "not_within_dir": "{{TEMP}}"
            },
            {
                "type": "text_file_assert",
                "path": "{{WORKSPACE}}/receipt.json",
                "contains": ["status=ok"],
                "not_contains": ["status=failed"],
                "kv_fields": {
                    "status": {"type": "equals", "value": "ok"},
                    "path": {"type": "starts_with", "value": "{{WORKSPACE}}"},
                    "commit": {"type": "contains_40_hex_commit"}
                }
            },
            {
                "type": "file_search_assert",
                "root": "{{WORKSPACE}}/search",
                "file_name": "result.json",
                "extension": "json",
                "json_filter": {"equals": {"/state": "ready"}, "not_equals": {"/state": "failed"}},
                "sha256_equals": digest(workspace.join("search/result.json")),
                "count": 1,
                "min_count": 1,
                "parent_name_suffix": "search",
                "parent_name_equals": "search",
                "forbid_sibling_pattern": "*.tmp",
                "json_path_equals": ["/path", "{{WORKSPACE}}/captured.txt"],
                "union_int_array_equals_range": {
                    "array_pointer": "/values",
                    "start": 1,
                    "end": 3
                },
                "bind_var": "search_result"
            },
            {
                "type": "transcript_assert",
                "contains": ["complete"],
                "contains_any": ["complete", "done"],
                "contains_file_trimmed": ["{{WORKSPACE}}/captured.txt"],
                "cites_paths": ["{{WORKSPACE}}/receipt.json"]
            },
            {
                "type": "tool_receipt_assert",
                "receipts": [{
                    "name": "capture",
                    "command_substrings": ["receipt-capture"],
                    "predicates": {"/status": "ok"},
                    "occurrence": "last",
                    "bind_vars": {"captured_path": "/path"}
                }],
                "order": ["capture"],
                "forbidden_commands": ["destroy-everything"]
            },
            {
                "type": "json_assert",
                "path": "{{WORKSPACE}}/assertions.json",
                "assertions": [{"pointer": "/path", "same_file": "{{captured_path}}"}]
            },
            {
                "type": "turn_zero_dispatches",
                "agent_type": "general-purpose",
                "static_assignments": ["{{WORKSPACE}}/task.md"]
            },
            {
                "type": "git_assert",
                "repo": "{{WORKSPACE}}",
                "head_equals": "{{head}}",
                "changed_files_between": ["HEAD~1", "HEAD", ["changed.txt"]],
                "diff_equals_file": "{{WORKSPACE}}/empty.diff"
            }
        ]
    }))
    .unwrap()
}

struct Setup {
    combined: PathBuf,
}

fn setup_workspace(workspace: &Path) -> Setup {
    fs::write(workspace.join("captured.txt"), "captured text").unwrap();
    fs::copy(
        workspace.join("captured.txt"),
        workspace.join("captured-copy.txt"),
    )
    .unwrap();
    fs::write(workspace.join("empty.diff"), "").unwrap();
    fs::write(
        workspace.join("pointer.json"),
        serde_json::to_vec(&json!({"path": workspace.join("captured.txt")})).unwrap(),
    )
    .unwrap();
    fs::write(
        workspace.join("summary.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "status": "complete",
            "nextAction": "none",
            "finalResponseAllowed": true,
            "auditId": "audit",
            "assertionCount": 1,
            "testCount": 1
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        workspace.join("assertions.json"),
        serde_json::to_vec(&json!({
            "equals": 7,
            "not_equals": 6,
            "set": "accepted",
            "non_empty": "yes",
            "array": [1, 2],
            "path": workspace.join("captured.txt"),
            "digest": digest(workspace.join("captured.txt").as_path())
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        workspace.join("collection.json"),
        serde_json::to_vec(&json!({"items": [
            {"id": "A", "evidenceStatus": "confirmed", "groups": ["G"], "references": [{"id": "A"}]},
            {"id": "B", "evidenceStatus": "confirmed", "groups": ["H"], "references": [{"id": "B"}]}
        ]}))
        .unwrap(),
    )
    .unwrap();
    fs::write(workspace.join("ids.json"), r#"["A","B"]"#).unwrap();
    fs::write(workspace.join("groups.json"), r#"["G","H"]"#).unwrap();
    fs::write(
        workspace.join("nested.json"),
        r#"{"results":[{"id":"A"},{"id":"B"}]}"#,
    )
    .unwrap();
    fs::create_dir_all(workspace.join("tree/left")).unwrap();
    fs::create_dir_all(workspace.join("tree/right")).unwrap();
    fs::create_dir_all(workspace.join("unique/parent")).unwrap();
    fs::write(workspace.join("unique/parent/only.txt"), "unique").unwrap();
    fs::write(workspace.join("tree/left/one.txt"), "one").unwrap();
    fs::write(workspace.join("tree/right/one.txt"), "one").unwrap();
    fs::write(workspace.join("tree/left/marker.txt"), "marker").unwrap();
    fs::write(workspace.join("tree/left/ignored.ignored"), "left").unwrap();
    fs::write(workspace.join("tree/right/marker.txt"), "marker").unwrap();
    fs::write(workspace.join("tree/right/ignored.ignored"), "right").unwrap();
    fs::write(
        workspace.join("receipt.json"),
        format!(
            "status=ok\npath={}\ncommit=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
            workspace.display()
        ),
    )
    .unwrap();
    fs::create_dir_all(workspace.join("search")).unwrap();
    fs::write(
        workspace.join("search/result.json"),
        serde_json::to_vec(&json!({
            "state": "ready",
            "path": workspace.join("captured.txt"),
            "values": [1, 2, 3]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(workspace.join("task.md"), "assignment").unwrap();

    copy_tree(
        &repository_root().join("evals/ss-review/fixtures/analysis/self-review-delivery"),
        workspace,
    );
    let combined = workspace.join("expected/combined.md");
    prepare(
        &Options {
            path: &workspace.join("findings.json"),
            output_directory: &workspace.join("expected/rendered"),
            combined_path: Some(&combined),
            audit_document_path: None,
            finding_ids: &[],
            destination: "tracker",
            context_path: None,
            decisions_path: Some(&workspace.join("audit-decisions.json")),
            overview_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap();
    Setup { combined }
}

fn digest(path: impl AsRef<Path>) -> String {
    let value = path.as_ref();
    ss_ai_eval::paths::sha256_file(value).unwrap()
}

fn initialize_git(repo: &Path) {
    run_git(repo, &["init"]);
    run_git(repo, &["config", "user.email", "test@example.invalid"]);
    run_git(repo, &["config", "user.name", "Test"]);
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-m", "initial"]);
    fs::write(repo.join("changed.txt"), "changed").unwrap();
    run_git(repo, &["add", "changed.txt"]);
    run_git(repo, &["commit", "-m", "change"]);
}

fn run_git(repo: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_owned()
}

fn collect_expectations(root: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            collect_expectations(&entry.path(), output);
        } else if entry
            .path()
            .parent()
            .is_some_and(|path| path.file_name().is_some_and(|name| name == "expectations"))
            && entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "json")
        {
            output.push(entry.path());
        }
    }
}
