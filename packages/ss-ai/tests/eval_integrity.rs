//! Verifies Waza eval configuration and immutable fixture contracts.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

#[test]
fn eval_specs_are_valid_yaml_with_current_models() {
    let root = repository_root();
    let mut specs = Vec::new();
    collect_files(&root.join("evals"), ".eval.yaml", &mut specs);
    assert!(!specs.is_empty(), "the checkout contains evaluation specs");
    specs.sort();

    for path in specs {
        let text = fs::read_to_string(&path).expect("eval spec is valid UTF-8");
        let document: Value = serde_yml::from_str(&text)
            .unwrap_or_else(|error| panic!("invalid YAML at {}: {error}", relative(&root, &path)));
        let model = document
            .pointer("/config/model")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{} lacks config.model", relative(&root, &path)));
        let relative_path = relative(&root, &path);
        for retired in ["claude-sonnet-4", "claude-sonnet-4.5", "gpt-5.3-codex"] {
            assert!(
                model != retired,
                "{relative_path} uses genuinely retired model {retired}"
            );
        }
        let required_model = if relative_path == "evals/ss-autoreapprove/workers.eval.yaml" {
            Some("gpt-6.2-sol")
        } else if relative_path.ends_with("/workflow.eval.yaml")
            || relative_path == "evals/ss-review/workers.eval.yaml"
        {
            Some("gpt-6.1-terra")
        } else {
            None
        };
        if let Some(required_model) = required_model {
            assert_eq!(
                model, required_model,
                "{relative_path} does not use its lane's required model"
            );
        }
        assert_eq!(
            document
                .pointer("/config/trials_per_task")
                .and_then(Value::as_u64),
            Some(1),
            "{} must remain a single-trial deterministic eval",
            relative(&root, &path)
        );
    }
}

#[test]
fn audit_eval_schemas_match_skill_schemas_byte_for_byte() {
    let root = repository_root();
    let skill = root.join("skills/ss-test-audit/schemas");
    let fixtures = root.join("evals/ss-test-audit/fixtures/workflow");
    let mut schemas = Vec::new();
    collect_files(&fixtures, ".schema.json", &mut schemas);
    assert!(
        !schemas.is_empty(),
        "test-audit schema fixtures are present"
    );

    for fixture in schemas {
        let name = fixture.file_name().expect("schema fixture has a file name");
        let canonical = skill.join(name);
        assert!(
            canonical.is_file(),
            "canonical test-audit schema is missing for {}",
            name.to_string_lossy()
        );
        assert_eq!(
            fs::read(&fixture).expect("fixture schema bytes"),
            fs::read(&canonical).expect("canonical schema bytes"),
            "{} differs from {}",
            relative(&root, &fixture),
            relative(&root, &canonical)
        );
    }
}

#[test]
fn precursor_filter_evals_use_only_v3_file_backed_contracts() {
    let root = repository_root();
    let paths = [
        root.join("evals/ss-review/tasks/workers/precursor-filter-path-pruning.yaml"),
        root.join("evals/ss-review/tasks/workers/precursor-filter-content-pruning.yaml"),
        root.join("evals/ss-review/tasks/workers/precursor-filter-content-inclusion.yaml"),
        root.join("evals/ss-review/fixtures/analysis/precursor-filter-path-pruning/Invoke-PrecursorFilterBoundary.ps1"),
        root.join("evals/ss-review/fixtures/analysis/precursor-filter-content-pruning/Invoke-PrecursorFilterBoundary.ps1"),
        root.join("evals/ss-review/fixtures/analysis/precursor-filter-content-inclusion/Invoke-PrecursorFilterBoundary.ps1"),
        root.join("evals/ss-review/fixtures/continuation/precursor-matrix-to-review-dispatch/Invoke-PrecursorHandoffBoundary.ps1"),
        root.join("dev/ss-review/evals/Grade-PrecursorFilterTask.ps1"),
    ];
    for path in paths {
        let text = fs::read_to_string(&path).expect("precursor artifact is valid UTF-8");
        for retired in [
            "review-filter-queue",
            "group-queue.json",
            "next-review-item",
            "--replace",
            "--group-id",
        ] {
            assert!(
                !text.contains(retired),
                "{} retains retired precursor contract text {retired}",
                relative(&root, &path)
            );
        }
        for retired_v2 in [
            "schemaVersion = 2\r\n    groupId",
            "schemaVersion = 2\n    groupId",
            "\"schemaVersion\": 2",
            "schemaVersion\" -ne 2",
        ] {
            assert!(
                !text.contains(retired_v2),
                "{} retains a schema-version-2 precursor contract",
                relative(&root, &path)
            );
        }
    }
}

#[test]
fn pre_seeded_stage_evals_have_complete_referenced_fixtures() {
    let root = repository_root();
    let cases = [
        (
            "evals/ss-review/tasks/analysis/self-review-delivery.yaml",
            "evals/ss-review/workflow.eval.yaml",
            "tasks/analysis/*.yaml",
        ),
        (
            "evals/ss-autoreapprove/tasks/workflow/warm-focus-area-cache-hit.yaml",
            "evals/ss-autoreapprove/workflow.eval.yaml",
            "tasks/workflow/*.yaml",
        ),
    ];
    for (task_path, spec_path, task_glob) in cases {
        let task_file = root.join(task_path);
        assert!(task_file.is_file(), "stage task is missing: {task_path}");
        let task: Value = serde_yml::from_str(
            &fs::read_to_string(&task_file).expect("stage task is valid UTF-8"),
        )
        .unwrap_or_else(|error| panic!("invalid stage task YAML at {task_path}: {error}"));
        let tags = task
            .pointer("/tags")
            .and_then(Value::as_array)
            .expect("stage task tags are an array");
        assert!(tags.iter().any(|tag| tag == "workflow"));
        assert!(!tags.iter().any(|tag| tag == "heavy"));

        let context = task
            .pointer("/context_dir")
            .and_then(Value::as_str)
            .expect("stage task declares a context_dir");
        let context_root = root.join(context);
        assert!(
            context_root.is_dir(),
            "stage fixture root is missing: {context}"
        );
        for fixture in task
            .pointer("/inputs/files")
            .and_then(Value::as_array)
            .expect("stage task declares fixture files")
        {
            let relative_path = fixture
                .pointer("/path")
                .and_then(Value::as_str)
                .expect("fixture entry declares a path");
            assert!(
                context_root.join(relative_path).is_file(),
                "{task_path} references missing fixture {relative_path}"
            );
        }

        let spec = fs::read_to_string(root.join(spec_path)).expect("eval spec is readable");
        assert!(
            spec.contains(task_glob),
            "{spec_path} does not cleanly include {task_path} through {task_glob}"
        );
    }
}

fn collect_files(root: &Path, suffix: &str, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).expect("evaluation directory is readable") {
        let path = entry.expect("evaluation entry is readable").path();
        if path.is_dir() {
            collect_files(&path, suffix, output);
        } else if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(suffix))
        {
            output.push(path);
        }
    }
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .expect("fixture belongs to the repository")
        .to_string_lossy()
        .replace('\\', "/")
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ss-ai package is two levels below the repository root")
        .to_path_buf()
}
