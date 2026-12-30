//! Preflight and evidence coverage for the hello-robots grader.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;
use ss_ai_eval::grade::review_hello_robots::verify_managed_worker_dispatches;
use ss_ai_eval::waza::ToolEvent;
use tempfile::tempdir;

#[test]
fn preflight_accepts_isolated_staged_skill_and_instructions() {
    let harness = Harness::new();
    let output = harness.run_preflight();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn preflight_rejects_tampered_focus_criterion() {
    let harness = Harness::new();
    fs::write(
        harness.skill.join("focus-areas.md"),
        "tampered evaluator criterion\n",
    )
    .unwrap();
    let output = harness.run_preflight();
    assert!(!output.status.success());
}

#[test]
fn preflight_rejects_tampered_cache_binding() {
    let harness = Harness::new();
    fs::write(
        harness.skill.join("pwsh-calls/prepare-focus-areas.md"),
        "--cache-directory \"elsewhere\"\n",
    )
    .unwrap();
    let output = harness.run_preflight();
    assert!(!output.status.success());
}

#[test]
fn grader_rejects_managed_worker_profile_override() {
    let review = "review/.attempt-1-assignment/assignment.json".to_owned();
    let writeup = "writeup/.attempt-1-assignment/assignment.json".to_owned();
    let events = vec![
        managed_task("ss-review-worker", &review, Some(json!("custom-model"))),
        managed_task("ss-review-writeup", &writeup, None),
    ];
    assert!(verify_managed_worker_dispatches(&events, &[review], &[writeup]).is_err());
}

#[test]
fn grader_rejects_missing_writeup_dispatch() {
    let review = "review/.attempt-1-assignment/assignment.json".to_owned();
    let writeup = "writeup/.attempt-1-assignment/assignment.json".to_owned();
    let events = vec![managed_task("ss-review-worker", &review, None)];
    assert!(verify_managed_worker_dispatches(&events, &[review], &[writeup]).is_err());
}

fn managed_task(agent_type: &str, assignment: &str, model: Option<serde_json::Value>) -> ToolEvent {
    let mut args = json!({
        "agent_type":agent_type,
        "mode":"sync",
        "prompt":format!("Complete {assignment}")
    });
    if let Some(model) = model {
        args.as_object_mut()
            .unwrap()
            .insert("model".to_owned(), model);
    }
    serde_json::from_value(json!({
        "tool_name":"task",
        "success":true,
        "args":args,
        "result":{"content":"completed"}
    }))
    .unwrap()
}

struct Harness {
    _temporary: tempfile::TempDir,
    checkout: PathBuf,
    cache: PathBuf,
    instructions: PathBuf,
    target: PathBuf,
    skill: PathBuf,
    expectation: PathBuf,
    bin: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let temporary = tempdir().unwrap();
        let root = temporary.path();
        let checkout = root.join("checkout");
        let cache = root.join("cache");
        let instructions = root.join("instructions");
        let target = root.join("build");
        let bin = target.join("agent-bin");
        let skill =
            checkout.join("evals/ss-review/fixtures/.eval-cache/hello-robots/skills/ss-review");
        let fixture = checkout.join("evals/ss-review/fixtures/e2e/hello-robots");
        let expectation =
            checkout.join("evals/ss-review/expectations/hello-robots-self-review.json");
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&instructions).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(skill.join("pwsh-calls")).unwrap();
        fs::create_dir_all(fixture.join("instructions")).unwrap();
        fs::create_dir_all(expectation.parent().unwrap()).unwrap();
        fs::write(fixture.join("empty-focus-areas.md"), "empty criterion\n").unwrap();
        fs::copy(
            fixture.join("empty-focus-areas.md"),
            skill.join("focus-areas.md"),
        )
        .unwrap();
        let instruction = fixture.join("instructions/sample-text.instructions.md");
        fs::write(&instruction, "synthetic evaluator instruction\n").unwrap();
        fs::copy(
            &instruction,
            instructions.join("sample-text.instructions.md"),
        )
        .unwrap();
        fs::write(
            skill.join("pwsh-calls/prepare-focus-areas.md"),
            format!("--cache-directory \"{}\"\n", cache.display()),
        )
        .unwrap();
        fs::write(
            &expectation,
            br#"{
  "fixtureDirectory":"evals/ss-review/fixtures/e2e/hello-robots",
  "stagedSkillRoot":"evals/ss-review/fixtures/.eval-cache/hello-robots/skills/ss-review",
  "expectedFocusFile":"evals/ss-review/fixtures/e2e/hello-robots/empty-focus-areas.md",
  "expectedInstructionFile":"evals/ss-review/fixtures/e2e/hello-robots/instructions/sample-text.instructions.md"
}"#,
        )
        .unwrap();
        let fake_name = if cfg!(windows) { "ss-ai.exe" } else { "ss-ai" };
        fs::copy(env::current_exe().unwrap(), bin.join(fake_name)).unwrap();
        Self {
            _temporary: temporary,
            checkout,
            cache,
            instructions,
            target,
            skill,
            expectation,
            bin,
        }
    }

    fn run_preflight(&self) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_ss-ai-eval"))
            .current_dir(&self.checkout)
            .env("SS_REVIEW_E2E_CHECKOUT", &self.checkout)
            .env("SS_REVIEW_HELLO_ROBOTS_CACHE_DIR", &self.cache)
            .env("SS_REVIEW_HELLO_ROBOTS_INSTRUCTION_DIR", &self.instructions)
            .env("COPILOT_CUSTOM_INSTRUCTIONS_DIRS", &self.instructions)
            .env(
                "PATH",
                join_paths(self.bin.as_path(), env::var_os("PATH").as_deref()),
            )
            .env("CARGO_TARGET_DIR", &self.target)
            .args(["grade", "review-hello-robots", "--expect"])
            .arg(&self.expectation)
            .arg("--preflight")
            .output()
            .unwrap()
    }
}

fn join_paths(first: &Path, rest: Option<&std::ffi::OsStr>) -> OsString {
    let mut paths = vec![first.to_path_buf()];
    if let Some(rest) = rest {
        paths.extend(env::split_paths(rest));
    }
    env::join_paths(paths).unwrap()
}
