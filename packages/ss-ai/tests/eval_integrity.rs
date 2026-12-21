//! Verifies Waza eval configuration and immutable fixture contracts.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Binds each natural-discovery trigger lane to its owning skill.
const REQUIRED_TRIGGER_SPECS: [(&str, &str); 3] = [
    ("evals/ss-review/trigger.eval.yaml", "ss-review"),
    (
        "evals/ss-review-proactor/trigger.eval.yaml",
        "ss-review-proactor",
    ),
    ("evals/ss-test-audit/trigger.eval.yaml", "ss-test-audit"),
];

#[test]
fn eval_specs_are_valid_yaml_with_current_models() {
    let root = repository_root();
    let mut specs = Vec::new();
    collect_top_level_eval_specs(&root.join("evals"), &mut specs);
    assert!(!specs.is_empty(), "the checkout contains evaluation specs");
    for required in [
        "evals/ss-autoreapprove/focus-area-cache-e2e.eval.yaml",
        "evals/ss-review/full-self-review.eval.yaml",
        "evals/ss-review/hello-robots-self-review.eval.yaml",
        "evals/ss-review/one-focus-self-review.eval.yaml",
    ] {
        assert!(
            specs.iter().any(|path| relative(&root, path) == required),
            "top-level opt-in eval spec is missing: {required}"
        );
    }
    for (required, _) in REQUIRED_TRIGGER_SPECS {
        assert!(
            specs.iter().any(|path| relative(&root, path) == required),
            "required trigger eval spec is missing: {required}"
        );
    }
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
        for (field, pointer) in [
            ("name", "/name"),
            ("skill", "/skill"),
            ("version", "/version"),
        ] {
            assert!(
                document
                    .pointer(pointer)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.trim().is_empty()),
                "{relative_path} lacks required field {field}"
            );
        }
        assert!(
            document
                .pointer("/config/timeout_seconds")
                .and_then(Value::as_u64)
                .is_some(),
            "{relative_path} lacks config.timeout_seconds"
        );
        assert!(
            document
                .pointer("/config/parallel")
                .and_then(Value::as_bool)
                .is_some(),
            "{relative_path} lacks config.parallel"
        );
        assert!(
            document
                .pointer("/config/executor")
                .and_then(Value::as_str)
                .is_some_and(|executor| !executor.trim().is_empty()),
            "{relative_path} lacks config.executor"
        );
        for retired in ["claude-sonnet-4", "claude-sonnet-4.5", "gpt-5.3-codex"] {
            assert!(
                model != retired,
                "{relative_path} uses genuinely retired model {retired}"
            );
        }
        let required_model = required_eval_model(&relative_path);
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
        assert!(
            document
                .pointer("/metrics")
                .and_then(Value::as_array)
                .is_some_and(|metrics| metrics.iter().any(|metric| {
                    metric.pointer("/name").and_then(Value::as_str) == Some("pass_rate")
                })),
            "{relative_path} must define pass_rate"
        );
        assert_trigger_contract(&root, &relative_path, &document);

        let task_patterns = document
            .pointer("/tasks")
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("{relative_path} lacks tasks"));
        assert!(!task_patterns.is_empty(), "{relative_path} has no tasks");
        let mut referenced_tasks = Vec::new();
        for pattern in task_patterns {
            let pattern = pattern
                .as_str()
                .unwrap_or_else(|| panic!("{relative_path} has a non-string task path"));
            let prior_count = referenced_tasks.len();
            expand_task_pattern(
                &path
                    .parent()
                    .expect("top-level eval spec has a parent")
                    .join(pattern),
                &mut referenced_tasks,
            );
            assert!(
                referenced_tasks.len() > prior_count,
                "{relative_path} task pattern has no matches: {pattern}"
            );
        }
        referenced_tasks.sort();
        referenced_tasks.dedup();
        for task_path in referenced_tasks {
            let task_text = fs::read_to_string(&task_path).unwrap_or_else(|error| {
                panic!(
                    "task is unreadable {}: {error}",
                    relative(&root, &task_path)
                )
            });
            let task: Value = serde_yml::from_str(&task_text).unwrap_or_else(|error| {
                panic!(
                    "invalid task YAML at {}: {error}",
                    relative(&root, &task_path)
                )
            });
            for pointer in ["/id", "/name", "/inputs/prompt"] {
                assert!(
                    task.pointer(pointer)
                        .and_then(Value::as_str)
                        .is_some_and(|value| !value.trim().is_empty()),
                    "{} lacks task field {pointer}",
                    relative(&root, &task_path)
                );
            }
            assert_grader_scripts_exist(&root, &task_path, &task);
        }
        assert_hook_scripts_exist(&root, &path, &document);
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
fn ss_review_fixtures_ban_simulation_scripts() {
    let root = repository_root();

    // These are the migrated trees whose non-subject content must remain inert
    // evaluation data rather than executable simulation infrastructure.
    for fixture_root in [
        "evals/ss-review/fixtures",
        "evals/ss-review-proactor/fixtures",
        "evals/ss-test-audit/fixtures",
        "evals/ss-cargo-deps-tidy/fixtures/workflow/native-inventory-query",
    ] {
        let fixtures = root.join(fixture_root);
        let mut files = Vec::new();
        collect_all_files(&fixtures, &mut files);
        for path in files {
            let relative = relative(&root, &path);
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            let is_script =
                extension.eq_ignore_ascii_case("ps1") || extension.eq_ignore_ascii_case("psm1");
            if is_script {
                assert!(
                    relative.split('/').any(|part| part == "subject"),
                    "migrated fixture script is outside reviewed subject code: {relative}"
                );
                let name = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or("");
                assert!(
                    !name.starts_with("Invoke-") && !name.starts_with("Record-"),
                    "migrated fixture retains a simulation script: {relative}"
                );
            }
        }
    }
}

#[test]
fn ss_autoreapprove_fixtures_ban_simulation_scripts() {
    let root = repository_root();
    let fixtures = root.join("evals/ss-autoreapprove/fixtures");
    let mut files = Vec::new();
    collect_all_files(&fixtures, &mut files);
    for path in files {
        let relative = relative(&root, &path).replace('\\', "/");
        if relative.contains("/.eval-cache/") {
            continue;
        }
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        let is_script = ["ps1", "psm1", "psd1", "sh", "cmd", "bat", "py", "js"]
            .iter()
            .any(|candidate| extension.eq_ignore_ascii_case(candidate));
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        assert!(
            !is_script && !name.starts_with("Invoke-"),
            "ss-autoreapprove fixture retains a simulation script: {relative}"
        );
    }
}

#[test]
fn pre_seeded_stage_evals_have_complete_referenced_fixtures() {
    let root = repository_root();
    let cases = [
        (
            "evals/ss-review/tasks/stages/phase1-focus-area-prep-and-cache.yaml",
            "evals/ss-review/workflow.eval.yaml",
            "tasks/stages/*.yaml",
        ),
        (
            "evals/ss-review/tasks/stages/phase1-inventory-and-overview-prep.yaml",
            "evals/ss-review/workflow.eval.yaml",
            "tasks/stages/*.yaml",
        ),
        (
            "evals/ss-review/tasks/workers/phase2c-finding-writeup-and-aggregation.yaml",
            "evals/ss-review/workers.eval.yaml",
            "tasks/workers/*.yaml",
        ),
        (
            "evals/ss-review/tasks/stages/phase3-deduplication-and-adjudication.yaml",
            "evals/ss-review/workflow.eval.yaml",
            "tasks/stages/*.yaml",
        ),
        (
            "evals/ss-review/tasks/workers/phase4-synthesis-and-subsumption.yaml",
            "evals/ss-review/workers.eval.yaml",
            "tasks/workers/*.yaml",
        ),
        (
            "evals/ss-review/tasks/workers/phase5-policy-classification-and-auto-approval.yaml",
            "evals/ss-review/workers.eval.yaml",
            "tasks/workers/*.yaml",
        ),
        (
            "evals/ss-review/tasks/analysis/publication-recovery.yaml",
            "evals/ss-review/workflow.eval.yaml",
            "tasks/analysis/*.yaml",
        ),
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

        let generated_fixture = task
            .pointer("/inputs/context/fixture")
            .and_then(Value::as_str);
        let context = task.pointer("/context_dir").and_then(Value::as_str);
        assert!(
            generated_fixture.is_some() ^ context.is_some(),
            "stage task must use exactly one workspace materialization strategy"
        );
        let spec_file = root.join(spec_path);
        let spec_directory = spec_file
            .parent()
            .expect("eval spec has a parent directory");
        let context_root = if let Some(fixture) = generated_fixture {
            assert!(
                fixture.contains("fixtures/.eval-cache/"),
                "generated stage fixture is outside the eval cache: {fixture}"
            );
            spec_directory.join(fixture)
        } else {
            root.join(context.expect("stage task declares a context_dir"))
        };
        if generated_fixture.is_none() {
            assert!(
                context_root.is_dir(),
                "stage fixture root is missing: {}",
                context.expect("stage task declares a context_dir")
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
        }

        let spec = fs::read_to_string(spec_file).expect("eval spec is readable");
        assert!(
            spec.contains(task_glob),
            "{spec_path} does not cleanly include {task_path} through {task_glob}"
        );
    }
}

#[test]
fn ss_review_trigger_lane_has_balanced_skill_invocation_tasks() {
    assert_trigger_lane_has_balanced_skill_invocation_tasks(
        &repository_root(),
        "evals/ss-review/tasks/trigger",
        "ss-review",
    );
}

#[test]
fn ss_review_proactor_trigger_lane_has_balanced_skill_invocation_tasks() {
    assert_trigger_lane_has_balanced_skill_invocation_tasks(
        &repository_root(),
        "evals/ss-review-proactor/tasks/trigger",
        "ss-review-proactor",
    );
}

#[test]
fn ss_test_audit_trigger_lane_has_balanced_skill_invocation_tasks() {
    assert_trigger_lane_has_balanced_skill_invocation_tasks(
        &repository_root(),
        "evals/ss-test-audit/tasks/trigger",
        "ss-test-audit",
    );
}

/// Verifies that one skill's trigger lane covers positive and negative activation.
fn assert_trigger_lane_has_balanced_skill_invocation_tasks(
    root: &Path,
    task_relative_directory: &str,
    skill: &str,
) {
    let task_directory = root.join(task_relative_directory);
    let mut tasks = Vec::new();
    collect_files(&task_directory, ".yaml", &mut tasks);
    assert_eq!(
        tasks.len(),
        // A bounded equal-sized prompt sample keeps trigger evaluation fast and
        // gives activation and non-activation behavior comparable weight.
        6,
        "the trigger lane must cover six focused prompts"
    );
    let mut positive: usize = 0;
    let mut negative: usize = 0;
    for path in tasks {
        let task: Value = serde_yml::from_str(&fs::read_to_string(&path).expect("trigger task"))
            .unwrap_or_else(|error| {
                panic!("invalid trigger task {}: {error}", relative(root, &path))
            });
        assert!(
            task.pointer("/tags")
                .and_then(Value::as_array)
                .is_some_and(|tags| tags.iter().any(|tag| tag == "trigger")),
            "{} is not tagged trigger",
            relative(root, &path)
        );
        let graders = task
            .pointer("/graders")
            .and_then(Value::as_array)
            .expect("trigger task has graders");
        assert_eq!(
            graders.len(),
            1,
            "trigger tasks use one exact invocation grader"
        );
        let grader = graders.first().expect("one trigger grader");
        assert_eq!(
            grader.pointer("/type").and_then(Value::as_str),
            Some("skill_invocation")
        );
        if grader
            .pointer("/config/required_skills")
            .and_then(Value::as_array)
            .is_some_and(|skills| skills.iter().any(|candidate| candidate == skill))
        {
            positive = positive.saturating_add(1);
        } else if grader
            .pointer("/config/forbidden_skills")
            .and_then(Value::as_array)
            .is_some_and(|skills| skills.iter().any(|candidate| candidate == skill))
        {
            negative = negative.saturating_add(1);
        } else {
            panic!("{} does not target {skill}", relative(root, &path));
        }
    }
    assert_eq!((positive, negative), (3, 3));
}

#[test]
fn ss_autoreapprove_trigger_lane_has_balanced_skill_invocation_tasks() {
    let root = repository_root();
    let task_directory = root.join("evals/ss-autoreapprove/tasks/trigger");
    let mut tasks = Vec::new();
    collect_files(&task_directory, ".yaml", &mut tasks);
    assert_eq!(
        tasks.len(),
        6,
        "the ss-autoreapprove trigger lane must cover six focused prompts"
    );
    let mut positive = 0;
    let mut negative = 0;
    for path in tasks {
        let task: Value = serde_yml::from_str(&fs::read_to_string(&path).expect("trigger task"))
            .unwrap_or_else(|error| {
                panic!("invalid trigger task {}: {error}", relative(&root, &path))
            });
        assert!(
            task.pointer("/tags")
                .and_then(Value::as_array)
                .is_some_and(|tags| tags.iter().any(|tag| tag == "trigger")),
            "{} is not tagged trigger",
            relative(&root, &path)
        );
        let context = task
            .pointer("/context_dir")
            .and_then(Value::as_str)
            .expect("trigger task declares a context_dir");
        assert!(
            root.join(context).is_dir(),
            "{} references a missing context_dir: {context}",
            relative(&root, &path)
        );
        let graders = task
            .pointer("/graders")
            .and_then(Value::as_array)
            .expect("trigger task has graders");
        assert_eq!(
            graders.len(),
            1,
            "trigger tasks use one exact invocation grader"
        );
        let grader = graders.first().expect("one trigger grader");
        assert_eq!(
            grader.pointer("/type").and_then(Value::as_str),
            Some("skill_invocation")
        );
        if grader
            .pointer("/config/required_skills")
            .and_then(Value::as_array)
            .is_some_and(|skills| skills.iter().any(|skill| skill == "ss-autoreapprove"))
        {
            positive += 1;
        } else if grader
            .pointer("/config/forbidden_skills")
            .and_then(Value::as_array)
            .is_some_and(|skills| skills.iter().any(|skill| skill == "ss-autoreapprove"))
        {
            negative += 1;
        } else {
            panic!(
                "{} does not target ss-autoreapprove",
                relative(&root, &path)
            );
        }
    }
    assert_eq!((positive, negative), (3, 3));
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

/// Collects every file so fixture integrity tests can enforce executable boundaries.
fn collect_all_files(root: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).expect("evaluation directory is readable") {
        let path = entry.expect("evaluation entry is readable").path();
        if path.is_dir() {
            collect_all_files(&path, output);
        } else {
            output.push(path);
        }
    }
}

/// Collects lane specs without admitting recursively nested task YAML files.
fn collect_top_level_eval_specs(root: &Path, output: &mut Vec<PathBuf>) {
    for skill_entry in fs::read_dir(root).expect("evaluation directory is readable") {
        let skill = skill_entry.expect("evaluation skill is readable").path();
        if !skill.is_dir() {
            continue;
        }
        for lane_entry in fs::read_dir(skill).expect("evaluation skill directory is readable") {
            let lane = lane_entry.expect("evaluation lane is readable").path();
            if lane.is_file()
                && lane
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("yaml"))
            {
                output.push(lane);
            }
        }
    }
}

/// Expands the repository's terminal `*.yaml` task patterns without recursive discovery.
fn expand_task_pattern(pattern: &Path, output: &mut Vec<PathBuf>) {
    let file_pattern = pattern.file_name().unwrap_or_default().to_string_lossy();
    if let Some((prefix, suffix)) = file_pattern.split_once('*') {
        let directory = pattern
            .parent()
            .expect("wildcard task pattern has a parent");
        for entry in fs::read_dir(directory).unwrap_or_else(|error| {
            panic!(
                "task pattern directory {} is unreadable: {error}",
                directory.display()
            )
        }) {
            let path = entry.expect("task directory entry is readable").path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if path.is_file() && name.starts_with(prefix) && name.ends_with(suffix) {
                output.push(path);
            }
        }
        return;
    }
    if pattern.is_file() {
        output.push(pattern.to_path_buf());
    }
}

/// Validates every PowerShell grader path named by a referenced task.
fn assert_grader_scripts_exist(root: &Path, task_path: &Path, task: &Value) {
    let graders = task
        .pointer("/graders")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{} lacks graders", relative(root, task_path)));
    for grader in graders {
        let args = grader
            .pointer("/config/args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut arguments = args.iter();
        while let Some(argument) = arguments.next() {
            if argument.as_str() != Some("-File") {
                continue;
            }
            let script = arguments.next().and_then(Value::as_str).unwrap_or_else(|| {
                panic!("{} has -File without a script", relative(root, task_path))
            });
            assert!(
                root.join(script).is_file(),
                "{} references missing grader script {script}",
                relative(root, task_path)
            );
        }
    }
}

/// Validates PowerShell scripts named by top-level before-run hooks.
fn assert_hook_scripts_exist(root: &Path, spec_path: &Path, spec: &Value) {
    let hooks = spec
        .pointer("/hooks/before_run")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for hook in hooks {
        let command = hook
            .pointer("/command")
            .and_then(Value::as_str)
            .unwrap_or_else(|| {
                panic!("{} has a hook without a command", relative(root, spec_path))
            });
        let script = command
            .split_whitespace()
            .find(|token| token.ends_with(".ps1"))
            .unwrap_or_else(|| {
                panic!(
                    "{} has a before-run command without a PowerShell script",
                    relative(root, spec_path)
                )
            });
        assert!(
            root.join(script).is_file(),
            "{} references missing hook script {script}",
            relative(root, spec_path)
        );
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

/// Selects the production coordinator model required by each constrained lane.
fn required_eval_model(relative_path: &str) -> Option<&'static str> {
    if relative_path == "evals/ss-autoreapprove/workers.eval.yaml" {
        Some("gpt-6.2-sol")
    } else if relative_path.ends_with("/workflow.eval.yaml")
        || is_trigger_eval_spec(relative_path)
        || relative_path == "evals/ss-review/workers.eval.yaml"
        || relative_path == "evals/ss-review/worker-boundary.eval.yaml"
        || relative_path == "evals/ss-autoreapprove/trigger.eval.yaml"
        || relative_path == "evals/ss-autoreapprove/focus-area-cache-e2e.eval.yaml"
        || relative_path.ends_with("-self-review.eval.yaml")
    {
        Some("gpt-6.1-terra")
    } else {
        None
    }
}

/// Identifies trigger lanes that exercise natural skill discovery.
fn is_trigger_eval_spec(relative_path: &str) -> bool {
    REQUIRED_TRIGGER_SPECS
        .iter()
        .any(|(path, _)| *path == relative_path)
}

/// Enforces one isolated, complete natural-discovery trigger lane.
fn assert_trigger_contract(root: &Path, relative_path: &str, document: &Value) {
    if relative_path == "evals/ss-autoreapprove/trigger.eval.yaml" {
        assert_eq!(
            document
                .pointer("/config/inject_skill_body")
                .and_then(Value::as_bool),
            Some(false),
            "{relative_path} must preserve natural skill discovery"
        );
        return;
    }

    let Some((_, skill)) = REQUIRED_TRIGGER_SPECS
        .iter()
        .find(|(path, _)| *path == relative_path)
    else {
        return;
    };

    assert_eq!(
        document.pointer("/skill").and_then(Value::as_str),
        Some(*skill),
        "{relative_path} must activate its owning skill"
    );
    assert_eq!(
        document
            .pointer("/config/inject_skill_body")
            .and_then(Value::as_bool),
        Some(false),
        "{relative_path} must preserve natural skill discovery"
    );

    let task_patterns = document
        .pointer("/tasks")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{relative_path} lacks tasks"))
        .iter()
        .map(|pattern| {
            pattern
                .as_str()
                .unwrap_or_else(|| panic!("{relative_path} has a non-string task path"))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        task_patterns,
        ["tasks/trigger/*.yaml"],
        "{relative_path} must reference exactly its trigger task set"
    );

    let mut disabled_skills = document
        .pointer("/config/disabled_skills")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{relative_path} lacks disabled_skills"))
        .iter()
        .map(|value| {
            value
                .as_str()
                .unwrap_or_else(|| panic!("{relative_path} has a non-string disabled skill"))
                .to_owned()
        })
        .collect::<Vec<_>>();
    disabled_skills.sort();
    let mut expected_disabled = fs::read_dir(root.join("skills"))
        .expect("skills directory is readable")
        .map(|entry| entry.expect("skill entry is readable").path())
        .filter(|path| path.is_dir())
        .map(|path| {
            path.file_name()
                .expect("skill directory has a name")
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.as_str() != *skill)
        .collect::<Vec<_>>();
    expected_disabled.sort();
    assert_eq!(
        disabled_skills, expected_disabled,
        "{relative_path} must disable every other checked-in skill"
    );
}
