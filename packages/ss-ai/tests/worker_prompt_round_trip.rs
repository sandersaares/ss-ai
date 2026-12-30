//! End-to-end validation of generated worker prompts and their native consumers.

#![expect(
    clippy::indexing_slicing,
    reason = "Fixed fixture positions identify the contract under test"
)]
#![expect(
    clippy::too_many_lines,
    reason = "The single integration target keeps every mutable round-trip fixture private"
)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use jiff::Timestamp;
use jsonschema::{Validator, draft202012};
use ohno::AppError;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai::{
    Http, HttpError, HttpResponse, Process, ProcessOutput, generated_schema_artifacts,
    parse_command_args, run_workflow as run_workflow_handler,
};
use ss_ai_assessment::{
    Assessment, Change, ConclusionGroup, Content, Disposition, FinalSynthesis,
    FocusAreaBatchVerdictInput, FocusAreaBinding, FocusAreaRef, GroupedConclusions, Inventory,
    SelfAuthoredRequestDocument, Side, change_id,
};
use ss_ai_review_context::{WorkerAssignment, bytes_hash};
use ss_ai_review_workflow::classification_shards;
use ss_ai_review_workflow::findings;
use ss_ai_review_workflow::focus_area_generation;
use ss_ai_review_workflow::focus_area_groups::FocusAreaGroups;
use ss_ai_review_workflow::focus_area_index::{FocusAreaIndex, IndexLimits};
use ss_ai_review_workflow::instruction_sources::{
    InstructionSourceOptions, RepositoryInstructionSources, SNAPSHOT_RECORD_FILE,
    snapshot_instruction_sources_with_digest,
};
use ss_ai_review_workflow::learning;
use ss_ai_review_workflow::learning_summary::{LearningSummaryOptions, build_learning_summary};
use ss_ai_review_workflow::private_outputs;
use ss_ai_review_workflow::review_filter;
use ss_ai_review_workflow::review_work;
use ss_ai_review_workflow::source_checkout::{
    PrepareSourceOptions, ReviewSourceRecord, SourceCheckoutKind, cleanup_source, prepare_source,
};
use ss_ai_review_workflow::worker_input::{
    AssignmentOptions, PrepareClassificationShardsOptions, PrepareFilterWorkersOptions,
    PrepareReviewWorkersOptions, PrepareWriteupWorkersOptions, create_assignment_with_expectations,
    prepare_classification_shards, prepare_filter_workers, prepare_review_workers,
    prepare_writeup_workers,
};
use ss_ai_runtime::{Clock, NativeProcess};
use tempfile::{Builder, TempDir};

/// Gives all file-backed workflow scenarios one deterministic clock.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        "2026-12-20T17:47:00Z"
            .parse()
            .expect("the test timestamp is valid")
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        Ok(())
    }
}

/// Keeps recorded provider evidence within the approval recency window.
struct AutoreapproveClock;

impl Clock for AutoreapproveClock {
    fn now(&self) -> Timestamp {
        "2026-09-28T09:00:00Z"
            .parse()
            .expect("the autoreapproval timestamp is valid")
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        Ok(())
    }
}

/// Supplies deterministic GitHub evidence while Git object reads remain native.
struct AutoreapproveProvider {
    evidence: RefCell<Value>,
    repository: PathBuf,
}

impl AutoreapproveProvider {
    fn from_checkout(repository: &Path) -> Self {
        let old = git_output(repository, &["rev-parse", "HEAD~1"]);
        let new = git_output(repository, &["rev-parse", "HEAD"]);
        let fixture: Value = serde_json::from_str(include_str!(
            "../../ss-ai-review/tests/fixtures/github-approval.json"
        ))
        .expect("GitHub fixture");
        let mut evidence = fixture["evidence"].clone();
        evidence["pullRequest"]["head"]["sha"] = json!(&new);
        for review in evidence["reviews"].as_array_mut().expect("fixture reviews") {
            review["commit_id"] = json!(&old);
        }
        for item in evidence["timeline"]
            .as_array_mut()
            .expect("fixture timeline")
        {
            if item["__typename"] == "PullRequestCommit" {
                item["pullRequestCommit"]["commit"]["oid"] = json!(&new);
                item["pullRequestCommit"]["commit"]["committedDate"] =
                    json!("2026-09-27T12:00:00Z");
            }
        }
        evidence["pullRequest"]["base"]
            .as_object_mut()
            .expect("fixture base")
            .remove("sha");
        Self {
            evidence: RefCell::new(evidence),
            repository: repository.to_owned(),
        }
    }

    fn graphql(&self, input: &[u8]) -> Value {
        let request: Value = serde_json::from_slice(input).expect("GraphQL request");
        let evidence = self.evidence.borrow();
        match request["query"].as_str().expect("GraphQL query") {
            query if query.contains("ApprovalPolicy") => json!({
                "data":{"repository":{"pullRequest":{
                    "headRefOid":evidence["pullRequest"]["head"]["sha"],
                    "baseRefName":"fixture-target",
                    "baseRef":{"name":"fixture-target","branchProtectionRule":null}
                }}}
            }),
            query if query.contains("ApprovalCommits") => json!({
                "data":{"repository":{"pullRequest":{"commits":{
                    "nodes":[{"commit":{
                        "oid":evidence["pullRequest"]["head"]["sha"],
                        "committedDate":"2026-09-27T12:00:00Z"
                    }}],
                    "pageInfo":{"hasNextPage":false,"endCursor":null}
                }}}}
            }),
            query if !query.contains("timelineItems") && query.contains("committedDate") => {
                json!({"data":{"repository":{"pullRequest":{"commits":{
                    "nodes":[{"commit":{"committedDate":"2026-09-27T00:00:00Z"}}],
                    "pageInfo":{"hasNextPage":false,"endCursor":null}
                }}}}})
            }
            _ => json!({"data":{"repository":{"pullRequest":{"timelineItems":{
                "nodes":evidence["timeline"],
                "pageInfo":{"hasNextPage":false,"endCursor":null}
            }}}}}),
        }
    }
}

impl Process for AutoreapproveProvider {
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        assert_eq!(program, "gh");
        let path = arguments[1].as_str();
        let method = arguments[3].as_str();
        assert!(method == "GET" || path == "graphql");
        let evidence = self.evidence.borrow();
        let value = match path {
            "user" => {
                json!({"id":42,"login":"reviewer","type":"User"})
            }
            "repos/example/widgets" => json!({"id":123}),
            path if path.contains("search/issues?q=") && path.ends_with("per_page=1") => json!({
                "total_count":2,
                "incomplete_results":false,
                "items":[]
            }),
            path if path.contains("search/issues?q=") && path.ends_with("per_page=100") => {
                json!([{
                    "total_count":2,
                    "incomplete_results":false,
                    "items":[
                        {"number":1,"state":"open","draft":false,"title":"Recent source"},
                        {"number":2,"state":"open","draft":false,"title":"Excluded old"}
                    ]
                }])
            }
            "repos/example/widgets/pulls/1" => evidence["pullRequest"].clone(),
            "repos/example/widgets/pulls/1/reviews?per_page=100" => {
                json!([evidence["reviews"]])
            }
            "repos/example/widgets/issues/1/comments?per_page=100" => {
                json!([evidence["comments"]])
            }
            "repos/example/widgets/pulls/1/comments?per_page=100" => {
                json!([evidence["reviewComments"]])
            }
            "repos/example/widgets/rules/branches/fixture-target?per_page=100" => json!([[{
                "type":"pull_request",
                "parameters":{
                    "require_last_push_approval":
                        evidence["policy"]["requireLastPushApproval"]
                }
            }]]),
            "graphql" => self.graphql(input),
            _ => panic!("Unexpected provider path {path}"),
        };
        Ok(ProcessOutput::new(
            true,
            serde_json::to_vec(&value).expect("provider JSON"),
            Vec::new(),
        ))
    }

    fn isolated_git_with_input(
        &self,
        directory: &Path,
        arguments: &[String],
        input: &[u8],
    ) -> io::Result<ProcessOutput> {
        let mut redirected = arguments.to_vec();
        for argument in &mut redirected {
            if argument.starts_with("https://github.com/") {
                *argument = self.repository.to_string_lossy().into_owned();
            }
        }
        NativeProcess::new(directory).isolated_git_with_input(directory, &redirected, input)
    }
}

impl Http for AutoreapproveProvider {
    fn send(
        &self,
        _method: &str,
        _url: &str,
        _token: &str,
        _body: Option<&[u8]>,
    ) -> Result<HttpResponse, HttpError> {
        panic!("GitHub autoreapproval uses the process boundary")
    }
}

fn git_output(repository: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repository)
        .args(arguments)
        .output()
        .expect("run Git");
    assert_success(&output);
    String::from_utf8(output.stdout)
        .expect("Git UTF-8 output")
        .trim()
        .to_owned()
}

fn create_provider_repository(workspace: &Workspace) -> PathBuf {
    let repository = workspace.path("provider repository");
    fs::create_dir_all(&repository).expect("provider repository");
    run_git(&repository, &["init", "--quiet"]);
    run_git(&repository, &["config", "user.name", "Fixture"]);
    run_git(
        &repository,
        &["config", "user.email", "fixture@example.invalid"],
    );
    fs::create_dir_all(repository.join("src")).expect("provider source");
    fs::write(
        repository.join("src/lib.rs"),
        "pub fn value() -> u8 { 1 }\n",
    )
    .expect("old provider source");
    run_git(&repository, &["add", "."]);
    run_git(&repository, &["commit", "--quiet", "-m", "Initial"]);
    fs::write(
        repository.join("src/lib.rs"),
        "pub fn value() -> u8 { 2 }\n",
    )
    .expect("new provider source");
    run_git(&repository, &["add", "."]);
    run_git(&repository, &["commit", "--quiet", "-m", "Update"]);
    repository
}

fn run_git(repository: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .current_dir(repository)
        .args(arguments)
        .output()
        .expect("run provider Git");
    assert_success(&output);
}

fn run_autoreapprove(
    root: &Path,
    provider: &AutoreapproveProvider,
    operation: &str,
    arguments: &[String],
) -> Result<Value, AppError> {
    let mut command = vec![
        OsString::from("ss-ai"),
        OsString::from("autoreapprove"),
        OsString::from(operation),
        OsString::from("--state-path"),
        root.join("run.json").into_os_string(),
    ];
    command.extend(arguments.iter().map(OsString::from));
    let output = ss_ai::run_in(
        &command,
        provider,
        provider,
        &AutoreapproveClock,
        &root.join("host-store"),
    )?;
    Ok(serde_json::from_str(&output).expect("autoreapprove JSON"))
}

/// Owns every mutable file used by one round-trip test.
struct Workspace {
    root: TempDir,
}

impl Workspace {
    fn new(label: &str) -> Self {
        Self {
            root: Builder::new()
                .prefix(&format!("worker prompt round trip '{label}' "))
                .tempdir()
                .expect("temporary workspace"),
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    fn write(&self, relative: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("fixture parent directory");
        }
        fs::write(&path, bytes).expect("fixture bytes");
        path
    }

    fn write_json(&self, relative: &str, value: &Value) -> PathBuf {
        self.write(
            relative,
            serde_json::to_vec_pretty(value).expect("serialize fixture JSON"),
        )
    }
}

/// Carries a prepared Phase 1 generation and the exact worker assignment it owns.
struct FocusPreparation {
    session: PathBuf,
    source: Option<ReviewSourceRecord>,
    assignment_path: PathBuf,
    assignment: Value,
    published_focus_directory: PathBuf,
    preparation_identity: String,
}

/// Carries a sealed Phase 2A matrix and its worker reservations.
struct FilterPreparation {
    session: PathBuf,
    source: ReviewSourceRecord,
    manifest_path: PathBuf,
    preparation: FocusPreparation,
}

/// Validates one exact workflow document against a generated root definition.
fn workflow_validator(definition: &str) -> Validator {
    let mut schema = generated_schema_artifacts()
        .remove("skills/ss-review/schemas/workflow-data.schema.json")
        .expect("workflow schema is generated")
        .schema;
    schema
        .as_object_mut()
        .expect("workflow schema is an object")
        .insert("$ref".to_owned(), json!(format!("#/$defs/{definition}")));
    draft202012::new(&schema).expect("workflow definition compiles")
}

/// Validates one learning workflow record against its dedicated generated schema.
fn learning_validator() -> Validator {
    draft202012::new(
        &generated_schema_artifacts()
            .remove("skills/ss-review/schemas/learning-workflow.schema.json")
            .expect("learning schema is generated")
            .schema,
    )
    .expect("learning schema compiles")
}

/// Validates one value and retains the complete schema diagnostic in assertion output.
fn assert_schema(validator: &Validator, value: &Value, label: &str) {
    let errors = validator
        .iter_errors(value)
        .map(|error| error.to_string())
        .collect::<Vec<_>>();
    assert!(
        errors.is_empty(),
        "{label} failed schema validation: {errors:?}"
    );
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read JSON fixture")).expect("parse JSON fixture")
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("JSON output parent");
    }
    fs::write(
        path,
        serde_json::to_vec_pretty(value).expect("serialize JSON output"),
    )
    .expect("write JSON output");
}

fn file_sha256(path: &Path) -> String {
    format!(
        "{:x}",
        Sha256::digest(fs::read(path).expect("hashed artifact"))
    )
}

fn producer_artifact_hashes(manifest_path: &Path) -> BTreeMap<PathBuf, String> {
    let review_root = manifest_path
        .parent()
        .expect("review manifest has a parent directory");
    let mut paths = vec![
        manifest_path.to_owned(),
        review_root.join("file-inventory.json"),
        review_root.join("file-inventory-grouped.json"),
    ];
    for entry in fs::read_dir(review_root.join("inputs")).expect("review inputs directory") {
        let path = entry.expect("review input entry").path();
        if path.extension() == Some(OsStr::new("json")) {
            paths.push(path);
        }
    }
    assert!(
        paths.len() > 3,
        "review work contains producer-owned reviewer inputs"
    );
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let hash = file_sha256(&path);
            (path, hash)
        })
        .collect()
}

fn assert_producer_artifacts_unchanged(expected: &BTreeMap<PathBuf, String>, boundary: &str) {
    for (path, digest) in expected {
        assert_eq!(
            file_sha256(path),
            *digest,
            "producer artifact changed at {boundary}: {}",
            path.display()
        );
    }
}

fn skill_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../skills/ss-review")
        .canonicalize()
        .expect("installed review skill")
}

fn executable() -> PathBuf {
    std::env::current_exe().expect("integration test executable")
}

/// Rejects external access for file-backed workflow entry points.
struct LocalWorkflowProvider;

impl Process for LocalWorkflowProvider {
    fn execute(
        &self,
        program: &str,
        arguments: &[String],
        _input: &[u8],
    ) -> io::Result<ProcessOutput> {
        panic!("Local workflow unexpectedly launched {program} with {arguments:?}")
    }
}

impl Http for LocalWorkflowProvider {
    fn send(
        &self,
        _method: &str,
        url: &str,
        _token: &str,
        _body: Option<&[u8]>,
    ) -> Result<HttpResponse, HttpError> {
        panic!("Local workflow unexpectedly sent an HTTP request to {url}")
    }
}

fn run_workflow(arguments: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .arg("workflow")
        .args(arguments)
        .output()
        .expect("run ss-ai workflow command")
}

fn run_cli_workflow_owned(arguments: &[OsString]) -> Value {
    let provider = LocalWorkflowProvider;
    let command = [OsString::from("ss-ai"), OsString::from("workflow")]
        .into_iter()
        .chain(arguments.iter().cloned())
        .collect::<Vec<_>>();
    let output = ss_ai::run(&command, &provider, &provider, &FixedClock)
        .unwrap_or_else(|error| panic!("command failed: {arguments:?}: {error}"));
    serde_json::from_str(&output).expect("ss-ai workflow JSON output")
}

fn assert_cli_failure_owned(arguments: &[OsString], diagnostic: &str) {
    let provider = LocalWorkflowProvider;
    let command = [OsString::from("ss-ai"), OsString::from("workflow")]
        .into_iter()
        .chain(arguments.iter().cloned())
        .collect::<Vec<_>>();
    let error = ss_ai::run(&command, &provider, &provider, &FixedClock)
        .expect_err("command unexpectedly succeeded");
    assert!(
        error.to_string().contains(diagnostic),
        "missing diagnostic {diagnostic:?}: {error}"
    );
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Extracts the one PowerShell command generated for a filter assignment.
fn prompted_filter_command(prompt: &str) -> Vec<OsString> {
    let commands = prompt
        .lines()
        .map(str::trim)
        .filter(|line| line.contains("workflow record-filter-decision"))
        .map(|line| {
            let command_start = line
                .find("& '")
                .expect("generated command is introduced by the PowerShell call operator");
            shell_tokens(
                line.get(command_start..)
                    .expect("command start is a UTF-8 boundary")
                    .trim_end_matches(['`', '.'])
                    .trim_end(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        commands.len(),
        1,
        "filter prompt should contain exactly one record-filter-decision command"
    );
    commands.into_iter().next().expect("filter command")
}

/// Tokenizes generated PowerShell or POSIX shell invocation without launching a shell.
fn shell_tokens(command: &str) -> Vec<OsString> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut single_quoted = false;
    let mut characters = command.chars();
    while let Some(ch) = characters.next() {
        if single_quoted && ch == '\'' {
            let mut bash_escape = characters.clone();
            if bash_escape.next() == Some('\\')
                && bash_escape.next() == Some('\'')
                && bash_escape.next() == Some('\'')
            {
                characters.next();
                characters.next();
                characters.next();
                token.push('\'');
            } else if characters.clone().next() == Some('\'') {
                characters.next();
                token.push('\'');
            } else {
                single_quoted = false;
            }
        } else if single_quoted {
            token.push(ch);
        } else if ch == '\'' {
            single_quoted = true;
        } else if ch.is_whitespace() {
            if !token.is_empty() {
                tokens.push(OsString::from(std::mem::take(&mut token)));
            }
        } else if ch != '&' {
            token.push(ch);
        }
    }
    assert!(
        !single_quoted,
        "generated PowerShell command has closed quotes: {command}"
    );
    if !token.is_empty() {
        tokens.push(OsString::from(token));
    }
    tokens
}

/// Instantiates the bundled semantic-filter example for one concrete assignment.
fn bundled_filter_decision(group_id: &str, focus_id: &str, relevant: bool) -> Value {
    let example = include_str!("../../../skills/ss-review/data-guides/review-filter.md");
    let body = example
        .split_once("```json")
        .and_then(|(_, remainder)| remainder.split_once("```"))
        .map(|(body, _)| body)
        .expect("bundled review-filter decision example");
    let mut decision: Value =
        serde_json::from_str(body).expect("bundled review-filter decision JSON");
    decision["groupId"] = json!(group_id);
    decision["decisions"][0]["focusAreaId"] = json!(focus_id);
    decision["decisions"][0]["relevant"] = json!(relevant);
    decision["decisions"][0]["reason"] = json!(format!(
        "The changed path is {} for this focus area.",
        if relevant { "relevant" } else { "excluded" }
    ));
    decision
}

/// Validates and executes the command copied from the generated worker prompt.
fn run_prompted_filter_command(
    arguments: &[OsString],
    directory: &Path,
    expected_manifest: &Path,
    expected_assignment: &Path,
    expected_draft: &Path,
) -> Result<String, AppError> {
    parse_command_args(arguments.iter().cloned()).expect("prompted command parses");
    assert_eq!(arguments.get(1), Some(&OsString::from("workflow")));
    assert_eq!(
        arguments.get(2),
        Some(&OsString::from("record-filter-decision"))
    );
    assert_option_path(arguments, "--manifest-path", expected_manifest);
    assert_option_path(arguments, "--assignment-path", expected_assignment);
    assert_option_path(arguments, "--decision-path", expected_draft);
    let expected_assignment_parent = expected_assignment
        .parent()
        .expect("assignment has an attempt directory");
    assert!(
        expected_assignment_parent
            .file_name()
            .expect("attempt directory has a name")
            .to_string_lossy()
            .starts_with(".attempt-")
            && expected_assignment_parent
                .file_name()
                .expect("attempt directory has a name")
                .to_string_lossy()
                .ends_with("-assignment"),
        "assignment does not belong to an attempt assignment directory"
    );
    assert_eq!(
        expected_draft,
        expected_assignment_parent.join("draft.json")
    );

    let workflow_arguments = arguments
        .first()
        .into_iter()
        .chain(arguments.iter().skip(2))
        .cloned();
    run_workflow_handler(
        workflow_arguments,
        &NativeProcess::new(directory),
        &FixedClock,
    )
}

/// Verifies one generated command option names the assignment-owned path.
fn assert_option_path(arguments: &[OsString], option: &str, expected: &Path) {
    let value = arguments
        .windows(2)
        .find(|pair| pair[0] == OsStr::new(option))
        .map(|pair| &pair[1])
        .expect("prompted command contains required path option");
    assert_eq!(Path::new(value), expected);
}

/// Creates a real source snapshot, generation, index, worker assignment, and publication.
fn prepare_focus(workspace: &Workspace, label: &str, repository_backed: bool) -> FocusPreparation {
    let session = workspace.path(&format!("{label}/session with spaces"));
    fs::create_dir_all(&session).expect("focus session");

    let source = if repository_backed {
        let repository = workspace.path(&format!("{label}/review source"));
        fs::create_dir_all(repository.join("src")).expect("repository source directory");
        fs::write(
            repository.join("src/lib.rs"),
            "pub fn run() -> bool { true }\n",
        )
        .expect("repository source file");
        fs::write(
            repository.join("AGENTS.md"),
            "# Rules\n\n## Exactness\nKeep behavior exact.\n",
        )
        .expect("repository instruction");
        Some(
            prepare_source(
                &PrepareSourceOptions {
                    session_state: &session,
                    worktree_root_override: None,
                    kind: SourceCheckoutKind::DirectorySnapshot,
                    origin_repository_root: None,
                    source_root: Some(&repository),
                    pinned_commit: None,
                    base_commit: None,
                    head_commit: None,
                    diff_capture_path: None,
                    reuse_existing: false,
                    refresh: false,
                },
                &NativeProcess::new(&session),
                &FixedClock,
            )
            .expect("prepared review source"),
        )
    } else {
        None
    };

    let configured = workspace.path(&format!("{label}/configured instructions"));
    fs::create_dir_all(&configured).expect("configured instruction root");
    fs::write(
        session.join("references.md"),
        "# References\n\nNo additional external references are required.\n",
    )
    .expect("worker references");
    fs::write(
        configured.join("rules.instructions.md"),
        "---\napplyTo: src/**\n---\n# Review focus\n\n## Deterministic behavior\nKeep observable behavior deterministic.\n",
    )
    .expect("configured instructions");

    let repository_paths = [PathBuf::from("AGENTS.md")];
    let snapshot = snapshot_instruction_sources_with_digest(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &skill_root(),
            user_instructions_only: !repository_backed,
            directory_list: Some(configured.to_str().expect("configured path")),
            base_directory: workspace.root.path(),
            repository_sources: source.as_ref().map(|source| RepositoryInstructionSources {
                root: Path::new(&source.source_root),
                paths: &repository_paths,
            }),
        },
        &FixedClock,
    )
    .expect("instruction snapshot")
    .0;
    let preparation_identity = {
        let identity = focus_area_generation::bind_restore_locked(
            &session,
            Path::new(&snapshot.source_directory),
            None,
            &FixedClock,
        )
        .expect("bind focus restore");
        focus_area_generation::record_confirmed_miss_locked(&session, &identity, &FixedClock)
            .expect("confirm focus cache miss");
        identity
    };
    let generation = focus_area_generation::begin(&session, &preparation_identity, &FixedClock)
        .expect("begin focus generation");
    focus_area_generation::index_active(
        &session,
        Some(&generation.generation_id),
        IndexLimits::default(),
        &FixedClock,
    )
    .expect("index focus sources");
    let generation_path = Path::new(&generation.preparation_state);
    let index_path = generation_path.join("instruction-set-source/focus-area-index.json");
    let index = FocusAreaIndex::parse(&fs::read(&index_path).expect("focus index"))
        .expect("strict focus index");
    let section_ids = index
        .sections
        .iter()
        .filter(|section| section.reachable)
        .map(|section| section.id.clone())
        .collect::<Vec<_>>();
    assert!(
        !section_ids.is_empty(),
        "the real source snapshot has indexed sections"
    );

    let assignment_directory = session.join(".attempt-1-assignment");
    fs::create_dir_all(&assignment_directory).expect("assignment directory");
    let assignment = create_assignment_with_expectations(
        &AssignmentOptions {
            phase: "focusAreas",
            session_state: &session,
            scope_path: None,
            output_directory: &assignment_directory,
            skill_root: &skill_root(),
            executable: &executable(),
            manifest_path: None,
            shard_manifest_path: None,
            shard_id: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: None,
            group_id: None,
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            resume: false,
            repository_instructions: Some(repository_backed),
            include_pre_existing: Some(false),
        },
        None,
        source.as_ref().map(|record| record.generation),
        &FixedClock,
    )
    .expect("real focus-area assignment");
    let assignment_path = PathBuf::from(
        assignment["assignmentPath"]
            .as_str()
            .expect("focus assignment path"),
    );
    let assignment_value = read_json(&assignment_path);
    assert_schema(
        &workflow_validator("workerAssignment"),
        &assignment_value,
        "prepared focus-area assignment",
    );
    assert_eq!(
        PathBuf::from(
            assignment_value["sourceSnapshotPath"]
                .as_str()
                .expect("source snapshot path")
        ),
        generation_path.join(SNAPSHOT_RECORD_FILE)
    );
    if repository_backed {
        assert_eq!(
            assignment_value["sourceRoot"],
            source.as_ref().map(|s| json!(&s.source_root)).unwrap()
        );
    } else {
        assert!(assignment_value["sourceRoot"].is_null());
        assert!(assignment_value["sourceGeneration"].is_null());
        assert!(assignment_value["pinnedCommit"].is_null());
    }
    let grouping_path = PathBuf::from(
        assignment_value["outputPath"]
            .as_str()
            .expect("focus grouping output path"),
    );
    assert_eq!(
        grouping_path,
        generation_path.join("focus-area-groups.json")
    );
    let groups = json!({
        "schemaVersion": 1,
        "normativeLinks": [],
        "unresolvedNormativeImports": if label == "autoreapprove" {
            json!([])
        } else {
            json!(["External import status remains explicit."])
        },
        "focusAreas": [{
            "id": "focus-main",
            "title": "Deterministic behavior",
            "sectionIds": section_ids,
            "sectionOverrides": [{
                "sectionId": section_ids[0],
                "uncertainties": ["Section applicability needs broader evidence."]
            }]
        }],
        "excludedSectionIds": []
    });
    assert_schema(
        &workflow_validator("focusAreaGroups"),
        &groups,
        "generated focus-area output",
    );
    write_json(&grouping_path, &groups);
    let consumed =
        FocusAreaGroups::parse(&fs::read(&grouping_path).expect("generated grouping output"))
            .expect("production grouping parser");
    consumed
        .validate(&index)
        .expect("production focus grouping validation");
    let published =
        focus_area_generation::publish(&session, &generation.generation_id, &FixedClock)
            .expect("publish focus generation");

    FocusPreparation {
        session,
        source,
        assignment_path,
        assignment: assignment_value,
        published_focus_directory: PathBuf::from(
            published["focusAreaDirectory"]
                .as_str()
                .expect("published focus directory"),
        ),
        preparation_identity,
    }
}

/// Builds and seals a real filter from a generated Phase 1 publication.
fn prepare_filter(workspace: &Workspace) -> FilterPreparation {
    prepare_filter_with_groups(workspace, 3, 2)
}

/// Builds and seals a filter with an exact number of relevant and excluded groups.
fn prepare_filter_with_groups(
    workspace: &Workspace,
    group_count: usize,
    relevant_count: usize,
) -> FilterPreparation {
    assert!(relevant_count <= group_count);
    let preparation = prepare_focus(workspace, "filter and review", true);
    let session = preparation.session.join("reviewer's session");
    fs::create_dir_all(session.join("src")).expect("review session root");
    fs::copy(
        preparation.session.join("review-source.json"),
        session.join("review-source.json"),
    )
    .expect("bind session-local review source authority");
    let source = preparation
        .source
        .as_ref()
        .expect("filter requires review source")
        .clone();
    let repository = PathBuf::from(&source.source_root);
    let ordinary = [
        ("src/first.rs", "pub fn first() {}\n"),
        ("src/second file.rs", "pub fn second() {}\n"),
        ("src/excluded's.rs", "pub fn excluded() {}\n"),
    ];
    let files = (0..group_count)
        .map(|index| {
            if let Some((path, contents)) = ordinary.get(index) {
                ((*path).to_owned(), (*contents).to_owned())
            } else {
                let number = index.checked_add(1).expect("group number");
                (
                    format!("src/additional-{number}.rs"),
                    format!("pub fn additional_{number}() {{}}\n"),
                )
            }
        })
        .collect::<Vec<_>>();
    for (name, content) in &files {
        let path = repository.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("source fixture parent");
        }
        fs::write(path, content).expect("source fixture file");
    }
    let inventory = files
        .iter()
        .map(|(name, contents)| {
            json!({"path":repository.join(name),"sizeBytes":contents.len(),"change":"modified"})
        })
        .collect::<Vec<_>>();
    let groups = inventory
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let number = index.checked_add(1).expect("group number");
            json!({"groupId":format!("group-{number}"),"files":[file]})
        })
        .collect::<Vec<_>>();
    let scope = workspace.write(
        "filter inputs/scope.md",
        "# Scope\n\nReview the complete source snapshot.\n",
    );
    let overview = workspace.write(
        "filter inputs/content-overview.md",
        "# Overview\n\nReview every changed file.\n",
    );
    let inventory_path = workspace.write_json(
        "filter inputs/file-inventory.json",
        &Value::Array(inventory),
    );
    let groups_path = workspace.write_json(
        "filter inputs/file-inventory-grouped.json",
        &Value::Array(groups),
    );
    let created = review_filter::create(
        &review_filter::CreateOptions {
            session_state: &preparation.session,
            scope_path: &scope,
            overview_path: &overview,
            inventory_path: &inventory_path,
            file_groups_path: &groups_path,
            focus_area_directory: &preparation.published_focus_directory,
            repository_root: &repository,
            output_directory: &session.join("review-filter"),
            include_pre_existing: false,
            repository_instructions: true,
            preparation: Some(&review_filter::PreparationBinding {
                session: &preparation.session,
                identity: &preparation.preparation_identity,
            }),
            context_path: None,
        },
        &FixedClock,
    )
    .expect("real filter preparation");
    let manifest_path = PathBuf::from(
        created["manifestPath"]
            .as_str()
            .expect("filter manifest path"),
    );
    let manifest = read_json(&manifest_path);
    assert_schema(
        &workflow_validator("reviewFilter"),
        &manifest,
        "real filter manifest",
    );
    let prepared = prepare_filter_workers(
        &PrepareFilterWorkersOptions {
            filter_manifest_path: &manifest_path,
            session_state: &preparation.session,
            output_directory: &session.join("review-filter"),
            skill_root: &skill_root(),
            executable: &executable(),
            count: NonZeroUsize::new(group_count).expect("filter assignment count"),
            include_open_assignments: false,
            max_bytes: 65536,
            expected_commit: None,
            expected_generation: Some(source.generation),
            context_path: None,
        },
        &FixedClock,
    )
    .expect("real filter assignments");
    let focus_id = manifest["focusAreas"][0]["focusAreaId"]
        .as_str()
        .expect("focus id");
    assert_eq!(
        prepared["items"].as_array().map(Vec::len),
        Some(group_count)
    );
    let drafts = (0..group_count)
        .map(|index| {
            let number = index.checked_add(1).expect("group number");
            (format!("group-{number}"), index < relevant_count)
        })
        .collect::<Vec<_>>();
    for item in prepared["items"]
        .as_array()
        .expect("prepared filter items")
        .iter()
        .zip(drafts)
        .rev()
    {
        let (assignment_item, (group_id, relevant)) = item;
        let assignment_path = PathBuf::from(
            assignment_item["assignmentPath"]
                .as_str()
                .expect("assignment path"),
        );
        let assignment = read_json(&assignment_path);
        assert_schema(
            &workflow_validator("workerAssignment"),
            &assignment,
            "prepared filter assignment",
        );
        assert_eq!(assignment["groupId"], group_id);
        let draft_path = PathBuf::from(
            assignment["outputPath"]
                .as_str()
                .expect("filter draft path"),
        );
        assert_ne!(
            draft_path,
            PathBuf::from(
                assignment_item["attemptPath"]
                    .as_str()
                    .expect("reserved filter attempt")
            )
        );
        let prompt = fs::read_to_string(
            assignment["documents"]
                .as_array()
                .expect("assignment documents")
                .iter()
                .find(|document| document["id"] == "prompt")
                .expect("prompt document")["path"]
                .as_str()
                .expect("prompt path"),
        )
        .expect("prompt");
        let prompted_command = prompted_filter_command(&prompt);
        assert_eq!(
            prompted_command.first().map(OsString::as_os_str),
            Some(executable().as_os_str())
        );
        let mut invalid = bundled_filter_decision(&group_id, focus_id, relevant);
        invalid["schemaVersion"] = json!(2);
        assert!(
            !workflow_validator("filterDecision").is_valid(&invalid),
            "v2 filter draft unexpectedly validates"
        );
        write_json(&draft_path, &invalid);
        if group_id == format!("group-{group_count}") && relevant_count < group_count {
            let unpublished = run_workflow(&[
                OsStr::new("review-status"),
                OsStr::new("--phase"),
                OsStr::new("filter"),
                OsStr::new("--manifest-path"),
                manifest_path.as_os_str(),
            ]);
            assert_success(&unpublished);
            let unpublished: Value =
                serde_json::from_slice(&unpublished.stdout).expect("unpublished draft status");
            assert_eq!(unpublished["completedGroupIds"], json!([]));
        }
        assert!(
            run_prompted_filter_command(
                &prompted_command,
                &session,
                &manifest_path,
                &assignment_path,
                &draft_path,
            )
            .is_err(),
            "v2 draft was recorded"
        );

        let mut stale_assignment = assignment.clone();
        stale_assignment["sourceGeneration"] = json!(source.generation.saturating_add(1));
        let original_assignment = fs::read(&assignment_path).expect("assignment bytes");
        write_json(&assignment_path, &stale_assignment);
        assert!(
            run_prompted_filter_command(
                &prompted_command,
                &session,
                &manifest_path,
                &assignment_path,
                &draft_path,
            )
            .is_err(),
            "stale assignment was accepted"
        );
        fs::write(&assignment_path, original_assignment).expect("restore assignment");

        let decision = bundled_filter_decision(&group_id, focus_id, relevant);
        assert_schema(
            &workflow_validator("filterDecision"),
            &decision,
            "worker filter decision",
        );
        write_json(&draft_path, &decision);
        let recorded = run_prompted_filter_command(
            &prompted_command,
            &session,
            &manifest_path,
            &assignment_path,
            &draft_path,
        )
        .expect("prompted command records decision");
        assert!(
            serde_json::from_str::<Value>(&recorded).is_ok(),
            "recorded command returns JSON"
        );
        let replay: Value = serde_json::from_str(
            &run_prompted_filter_command(
                &prompted_command,
                &session,
                &manifest_path,
                &assignment_path,
                &draft_path,
            )
            .expect("prompted replay"),
        )
        .expect("record-filter-decision receipt");
        assert_eq!(replay["alreadyRecorded"], true);

        let mut conflict = decision;
        conflict["decisions"][0]["reason"] = json!("A conflicting retry.");
        write_json(&draft_path, &conflict);
        assert!(
            run_prompted_filter_command(
                &prompted_command,
                &session,
                &manifest_path,
                &assignment_path,
                &draft_path,
            )
            .is_err(),
            "conflicting retry was accepted"
        );
    }
    let status = run_workflow(&[
        OsStr::new("review-status"),
        OsStr::new("--phase"),
        OsStr::new("filter"),
        OsStr::new("--manifest-path"),
        manifest_path.as_os_str(),
    ]);
    assert_success(&status);
    let status: Value = serde_json::from_slice(&status.stdout).expect("filter status");
    assert_eq!(
        status["completedGroupIds"].as_array().map(Vec::len),
        Some(group_count)
    );
    let aggregate = run_workflow(&[
        OsStr::new("aggregate-review-phase"),
        OsStr::new("--phase"),
        OsStr::new("filter"),
        OsStr::new("--manifest-path"),
        manifest_path.as_os_str(),
    ]);
    assert_success(&aggregate);
    let sealed_path = PathBuf::from(
        manifest["sealedDecisionsPath"]
            .as_str()
            .expect("sealed decision path"),
    );
    let sealed = read_json(&sealed_path);
    assert_schema(
        &workflow_validator("sealedFilterDecisions"),
        &sealed,
        "sealed filter decisions",
    );

    FilterPreparation {
        session,
        source,
        manifest_path,
        preparation,
    }
}

fn authored_finding(title: &str, path: &str) -> Value {
    json!({
        "title": title,
        "description": format!("{title} description."),
        "reasoning": "The source behavior can regress under this condition.",
        "consequence": "Users can observe incorrect behavior.",
        "recommendedAction": "Preserve the documented contract.",
        "anchor": {"kind":"line","path":path,"startLine":1,"endLine":1,"side":"right"},
        "impactedLocations": [{"path":path,"startLine":1,"endLine":1,"side":"right"}]
    })
}

fn reviewer_finding(id: &str, path: &str) -> Value {
    let mut finding = authored_finding(&format!("Finding {id}"), path);
    finding["schemaVersion"] = json!(1);
    finding["id"] = json!(id);
    finding["origin"] = json!("reviewer");
    finding["sourceFindingIds"] = json!([]);
    finding
}

/// Covers repository-backed and user-only Phase 1 assignments and v6 diagnostics.
#[test]
fn phase_one_assignments_and_diagnostics_round_trip_generated_contracts() {
    for repository_backed in [false, true] {
        let workspace = Workspace::new(if repository_backed {
            "phase-one-repository"
        } else {
            "phase-one-user"
        });
        let prepared = prepare_focus(&workspace, "phase one", repository_backed);
        let assignment: WorkerAssignment =
            serde_json::from_value(prepared.assignment.clone()).expect("native assignment");
        assignment
            .validate_contract()
            .expect("native assignment contract");
        assert_eq!(assignment.phase.as_str(), "focusAreas");

        ss_ai_review_context::increment_diagnostic(
            Path::new(&assignment.diagnostics_path),
            "documentReadCalls",
            2.try_into().expect("nonzero count"),
            &FixedClock,
        )
        .expect("prepared v6 diagnostics");
        let summary =
            ss_ai_review_context::read_diagnostics_summary(&prepared.session, &FixedClock)
                .expect("aggregate prepared diagnostics");
        assert!(summary.present);
        assert_eq!(summary.record_count, 1);
        assert_eq!(summary.value["counts"]["documentReadCalls"], 2);

        let mut legacy = prepared.assignment;
        legacy["schemaVersion"] = json!(5);
        write_json(&prepared.assignment_path, &legacy);
        assert!(
            serde_json::from_value::<WorkerAssignment>(legacy.clone()).is_err()
                || serde_json::from_value::<WorkerAssignment>(legacy)
                    .expect("legacy assignment shape deserializes")
                    .validate_contract()
                    .is_err()
        );
        let rejected =
            ss_ai_review_context::read_diagnostics_summary(&prepared.session, &FixedClock)
                .expect("aggregate rejects legacy assignment");
        assert_eq!(rejected.record_count, 0);
        assert_eq!(rejected.value["counts"]["documentReadCalls"], 0);
    }
}

/// Covers the complete review, adjudication, synthesis, classification, and finalization chain.
#[test]
fn filter_through_finalization_round_trips_real_worker_assignments() {
    let workspace = Workspace::new("review chain");
    let filter = prepare_filter(&workspace);
    let review_root = filter.session.join("review-work");
    let artifacts = filter.session.join("artifacts");
    fs::create_dir_all(&artifacts).expect("artifact directory");
    let work = review_work::create_from_filter(
        &filter.manifest_path,
        &artifacts,
        &review_root,
        NonZeroUsize::new(2).expect("two groups per reviewer"),
        &FixedClock,
    )
    .expect("review work from sealed filter");
    let review_manifest_path =
        PathBuf::from(work["manifestPath"].as_str().expect("review manifest path"));
    let producer_hashes = producer_artifact_hashes(&review_manifest_path);
    let prepared_reviewers = prepare_review_workers(
        &PrepareReviewWorkersOptions {
            manifest_path: &review_manifest_path,
            session_state: &filter.preparation.session,
            output_directory: &review_root,
            skill_root: &skill_root(),
            executable: &executable(),
            count: None,
            include_open_assignments: false,
            max_bytes: 65536,
            expected_commit: None,
            expected_generation: Some(filter.source.generation),
            context_path: None,
        },
        &FixedClock,
    )
    .expect("real reviewer assignments");
    assert_producer_artifacts_unchanged(&producer_hashes, "Phase 2B dispatch");
    let reviewer_item = &prepared_reviewers["items"][0];
    let reviewer_assignment_path = PathBuf::from(
        reviewer_item["assignmentPath"]
            .as_str()
            .expect("reviewer assignment path"),
    );
    let reviewer_assignment = read_json(&reviewer_assignment_path);
    assert_schema(
        &workflow_validator("workerAssignment"),
        &reviewer_assignment,
        "reviewer assignment",
    );
    assert!(
        reviewer_assignment["documents"]
            .as_array()
            .expect("review documents")
            .iter()
            .all(|document| document["id"] != "reviewInput")
    );
    assert_eq!(
        Path::new(
            reviewer_assignment["inputPath"]
                .as_str()
                .expect("review input path")
        )
        .extension(),
        Some(OsStr::new("json"))
    );
    let reviewer_input_path = Path::new(
        reviewer_assignment["inputPath"]
            .as_str()
            .expect("review input path"),
    );
    let reviewer_input_value = read_json(reviewer_input_path);
    assert_schema(
        &workflow_validator("reviewerInput"),
        &reviewer_input_value,
        "reviewer input",
    );
    let reviewer_input = review_work::read_reviewer_input(reviewer_input_path, &FixedClock)
        .expect("production reviewer input round trip");
    assert_eq!(
        serde_json::to_value(reviewer_input).expect("reviewer input serializes"),
        reviewer_input_value
    );
    let reviewer_id = reviewer_item["reviewerId"].as_str().expect("reviewer id");
    let first_path = "src/first.rs".to_owned();
    let second_path = "src/second file.rs".to_owned();
    let excluded_path = "src/excluded's.rs".to_owned();
    let reviewer_attempt = json!({
        "schemaVersion": 1,
        "reviewerId": reviewer_id,
        "excludedFiles": [excluded_path],
        "assessments": [
            {"findingId":"candidate-1","path":first_path,"title":"First candidate","evidence":[{"path":first_path,"line":4}],"prose":"The first path violates the contract."},
            {"findingId":"candidate-2","path":second_path,"title":"Second candidate","evidence":[{"path":second_path,"line":8}],"prose":"The second path violates the contract."}
        ]
    });
    assert_schema(
        &workflow_validator("reviewerAttempt"),
        &reviewer_attempt,
        "reviewer assessment",
    );
    private_outputs::publish_reserved_attempt(
        Path::new(
            reviewer_item["attemptPath"]
                .as_str()
                .expect("reviewer attempt path"),
        ),
        &reviewer_attempt,
        &FixedClock,
    )
    .expect("publish reviewer attempt");
    let detection = review_work::aggregate_detection(&review_manifest_path, &FixedClock)
        .expect("aggregate reviewer assessments");
    assert_producer_artifacts_unchanged(&producer_hashes, "Phase 2B aggregation");
    assert_eq!(
        detection["reviewers"][0]["assessments"],
        reviewer_attempt["assessments"]
    );

    let prepared_writeups = prepare_writeup_workers(
        &PrepareWriteupWorkersOptions {
            manifest_path: &review_manifest_path,
            session_state: &filter.preparation.session,
            output_directory: &review_root.join("writeup-outputs"),
            skill_root: &skill_root(),
            executable: &executable(),
            count: NonZeroUsize::new(2).expect("two writeups"),
            include_open_assignments: false,
            max_bytes: 65536,
            expected_commit: None,
            expected_generation: Some(filter.source.generation),
            context_path: None,
        },
        &FixedClock,
    )
    .expect("real writeup assignments");
    let refill = prepare_writeup_workers(
        &PrepareWriteupWorkersOptions {
            manifest_path: &review_manifest_path,
            session_state: &filter.preparation.session,
            output_directory: &review_root.join("writeup-outputs"),
            skill_root: &skill_root(),
            executable: &executable(),
            count: NonZeroUsize::new(2).expect("two writeups"),
            include_open_assignments: false,
            max_bytes: 65536,
            expected_commit: None,
            expected_generation: Some(filter.source.generation),
            context_path: None,
        },
        &FixedClock,
    )
    .expect("sliding-window refill");
    assert!(refill["items"].as_array().expect("refill items").is_empty());
    let recovery = prepare_writeup_workers(
        &PrepareWriteupWorkersOptions {
            manifest_path: &review_manifest_path,
            session_state: &filter.preparation.session,
            output_directory: &review_root.join("writeup-outputs"),
            skill_root: &skill_root(),
            executable: &executable(),
            count: NonZeroUsize::new(2).expect("two writeups"),
            include_open_assignments: true,
            max_bytes: 65536,
            expected_commit: None,
            expected_generation: Some(filter.source.generation),
            context_path: None,
        },
        &FixedClock,
    )
    .expect("open assignment recovery");
    assert_eq!(
        recovery["items"].as_array().expect("recovered items").len(),
        prepared_writeups["items"]
            .as_array()
            .expect("prepared items")
            .len()
    );
    assert_producer_artifacts_unchanged(&producer_hashes, "Phase 2C dispatch");
    for (index, item) in prepared_writeups["items"]
        .as_array()
        .expect("writeup assignments")
        .iter()
        .enumerate()
    {
        let assignment = read_json(Path::new(
            item["assignmentPath"].as_str().expect("writeup assignment"),
        ));
        let prompt = fs::read_to_string(
            Path::new(item["assignmentPath"].as_str().expect("writeup assignment"))
                .parent()
                .expect("writeup assignment directory")
                .join("prompt.md"),
        )
        .expect("writeup prompt");
        assert!(!prompt.contains("ARTIFACT_PATH"));
        assert_schema(
            &workflow_validator("workerAssignment"),
            &assignment,
            "writeup assignment",
        );
        assert_eq!(assignment["outputPath"], item["attemptPath"]);
        let attempt = json!({
            "schemaVersion": 1,
            "finding": authored_finding(
                if index == 0 { "Preserve first behavior" } else { "Preserve second behavior" },
                if index == 0 { first_path.as_str() } else { second_path.as_str() }
            )
        });
        assert_schema(
            &workflow_validator("writeupAttempt"),
            &attempt,
            "writeup attempt",
        );
        private_outputs::publish_reserved_attempt(
            Path::new(item["attemptPath"].as_str().expect("writeup attempt path")),
            &attempt,
            &FixedClock,
        )
        .expect("publish writeup");
    }
    let index = review_work::aggregate_writeups(&review_manifest_path, &FixedClock)
        .expect("aggregate writeups");
    assert_producer_artifacts_unchanged(&producer_hashes, "Phase 2C aggregation");
    assert_eq!(index["findings"].as_array().map(Vec::len), Some(2));
    let reviewer_artifact = artifacts.join(format!("{reviewer_id}.json"));
    let artifact = findings::read_artifact(&reviewer_artifact, &FixedClock)
        .expect("materialized reviewer artifact");
    let finding_ids = artifact["findings"]
        .as_array()
        .expect("reviewer findings")
        .iter()
        .map(|finding| finding["id"].as_str().expect("finding id").to_owned())
        .collect::<Vec<_>>();
    let candidates_path = filter.session.join("merge-candidates.json");
    findings::build_index_result_with_manifest(
        &artifacts,
        &filter.session.join("finding-index.json"),
        Some(&review_manifest_path),
        &FixedClock,
    )
    .expect("finding index");
    write_json(
        &candidates_path,
        &json!({"schemaVersion":1,"clusters":[{"findingIds": finding_ids}]}),
    );
    let prepared_adjudication =
        ss_ai_review_workflow::worker_input::prepare_adjudicator_assignments(
            &ss_ai_review_workflow::worker_input::PrepareAdjudicatorAssignmentsOptions {
                candidates_path: &candidates_path,
                reviewer_directory: &artifacts,
                session_state: &filter.preparation.session,
                scope_path: None,
                output_directory: &filter.session.join("adjudication"),
                skill_root: &skill_root(),
                executable: &executable(),
                manifest_path: Some(&review_manifest_path),
                context_path: None,
                cluster_indices: &[],
                repository_instructions: Some(true),
                include_pre_existing: Some(false),
                max_bytes: 65536,
                expected_commit: None,
                expected_generation: Some(filter.source.generation),
            },
            &FixedClock,
        )
        .expect("real adjudicator assignment");
    let adjudication = &prepared_adjudication["prepared"][0];
    let adjudication_assignment = read_json(Path::new(
        adjudication["assignmentPath"]
            .as_str()
            .expect("adjudication assignment"),
    ));
    assert_schema(
        &workflow_validator("workerAssignment"),
        &adjudication_assignment,
        "adjudicator assignment",
    );
    assert!(adjudication_assignment["outputPath"].as_str().is_some());
    let merged_finding_path = filter.session.join("merged-finding.json");
    let mut merged_finding = authored_finding("Synthesize duplicate behavior", &first_path);
    merged_finding["impactedLocations"] = json!([
        {"path":first_path,"startLine":1,"endLine":1,"side":"right"},
        {"path":second_path,"startLine":1,"endLine":1,"side":"right"}
    ]);
    write_json(&merged_finding_path, &merged_finding);
    let outcome = json!({
        "merges": [{
            "clusterIndices": [0],
            "sourceFindingIds": adjudication["findingIds"].clone(),
            "findingPath": merged_finding_path
        }]
    });
    assert_schema(
        &workflow_validator("mergeClusterOutcomeFile"),
        &outcome,
        "adjudicator outcome",
    );
    let outcome_path = PathBuf::from(
        adjudication["outcomeDraftPath"]
            .as_str()
            .expect("adjudicator outcome path"),
    );
    assert_eq!(
        outcome_path.file_name().and_then(OsStr::to_str),
        Some("outcome.json")
    );
    let adjudicator_assignment_prompt = adjudication_assignment["documents"]
        .as_array()
        .expect("adjudicator documents")
        .iter()
        .find(|document| document["id"] == "prompt")
        .expect("adjudicator prompt");
    let prompt = fs::read_to_string(
        adjudicator_assignment_prompt["path"]
            .as_str()
            .expect("adjudicator prompt path"),
    )
    .expect("read adjudicator prompt");
    assert!(prompt.contains(outcome_path.to_string_lossy().as_ref()));
    write_json(&outcome_path, &outcome);
    let merge_plan = filter.session.join("merge-plan.json");
    write_json(&merge_plan, &json!({"schemaVersion":3,"merges":[]}));
    let consolidated = findings::consolidate_result_from_adjudicator_drafts(
        &artifacts,
        &candidates_path,
        &merge_plan,
        &[outcome_path],
        &filter.session.join("findings.json"),
        Some(&review_manifest_path),
        None,
        &FixedClock,
    )
    .expect("adjudicated consolidation");
    assert_eq!(consolidated.finding_count, 1);
    assert_eq!(consolidated.merged_count, 1);
    let mut consolidated_value =
        findings::read_artifact(&filter.session.join("findings.json"), &FixedClock)
            .expect("consolidated findings");
    let consolidated_id = consolidated_value["findings"][0]["id"]
        .as_str()
        .expect("consolidated finding id")
        .to_owned();
    let synthesis_path = filter.session.join("synthesis-finding.json");
    write_json(
        &synthesis_path,
        &authored_finding("Record the consolidated follow-up", &first_path),
    );
    findings::add_with_context(
        &filter.session.join("findings.json"),
        &synthesis_path,
        None,
        "synthesis",
        std::slice::from_ref(&consolidated_id),
        &FixedClock,
    )
    .expect("publish synthesis finding");
    consolidated_value =
        findings::read_artifact(&filter.session.join("findings.json"), &FixedClock)
            .expect("consolidated findings with synthesis");
    assert!(
        consolidated_value["findings"]
            .as_array()
            .expect("consolidated findings")
            .iter()
            .any(|finding| finding["origin"] == "synthesis")
    );

    let decisions_path = filter.session.join("audit-decisions.json");
    let classification_directory = filter.session.join("classification");
    let classification = classification_shards::prepare(
        &filter.preparation.session,
        &filter.session.join("findings.json"),
        &decisions_path,
        &review_manifest_path,
        read_json(&review_manifest_path)["scopePath"]
            .as_str()
            .map(Path::new)
            .expect("review scope"),
        None,
        &classification_directory,
        NonZeroUsize::new(16).expect("bounded classification shard"),
        NonZeroUsize::new(16384).expect("classification bytes"),
        &FixedClock,
    )
    .expect("classification preparation");
    let shard_manifest_path = classification_directory
        .join(
            classification["passId"]
                .as_str()
                .expect("classification pass"),
        )
        .join("manifest.json");
    assert_schema(
        &workflow_validator("classificationShardManifest"),
        &read_json(&shard_manifest_path),
        "classification manifest",
    );
    let shard_input_path = PathBuf::from(
        classification["shards"][0]["shardInputPath"]
            .as_str()
            .expect("classification input path"),
    );
    assert_schema(
        &workflow_validator("classificationShardInput"),
        &read_json(&shard_input_path),
        "classification shard input",
    );
    let assignments = prepare_classification_shards(
        &PrepareClassificationShardsOptions {
            shard_manifest_path: &shard_manifest_path,
            session_state: &filter.preparation.session,
            output_directory: &classification_directory,
            skill_root: &skill_root(),
            executable: &executable(),
            count: NonZeroUsize::new(1),
            max_bytes: 16384,
            expected_commit: None,
            expected_generation: Some(filter.source.generation),
        },
        &FixedClock,
    )
    .expect("classification assignment");
    let assignment = read_json(Path::new(
        assignments["items"][0]["assignmentPath"]
            .as_str()
            .expect("classification assignment path"),
    ));
    assert_schema(
        &workflow_validator("workerAssignment"),
        &assignment,
        "classification assignment",
    );
    let shard_decisions = json!({
        "decisions": consolidated_value["findings"]
            .as_array()
            .expect("consolidated findings")
            .iter()
            .map(|finding| json!({
                "findingId": finding["id"],
                "decision": "auto-approved",
                "reason": "The finding conforms to the review policy."
            }))
            .collect::<Vec<_>>()
    });
    assert_schema(
        &workflow_validator("shardDecisionsInput"),
        &shard_decisions,
        "classification worker decisions",
    );
    private_outputs::publish_reserved_attempt(
        Path::new(
            assignments["items"][0]["attemptPath"]
                .as_str()
                .expect("classification attempt"),
        ),
        &shard_decisions,
        &FixedClock,
    )
    .expect("publish classification decision");
    classification_shards::aggregate(&shard_manifest_path, &FixedClock)
        .expect("commit classification decisions");
    let filter_manifest = read_json(&filter.manifest_path);
    for (name, manifest_field) in [
        ("scope.md", "scopePath"),
        ("content-overview.md", "overviewPath"),
        ("file-inventory.json", "inventoryPath"),
        ("file-inventory-grouped.json", "fileGroupsPath"),
    ] {
        fs::copy(
            manifest_field_path(&filter_manifest, manifest_field),
            filter.session.join(name),
        )
        .expect("publish Phase 1 evidence at the completion boundary");
    }
    cleanup_source(
        &filter.session,
        &NativeProcess::new(&filter.session),
        &FixedClock,
    )
    .expect("clean review source");
    let report = filter.session.join("combined-report.md");
    fs::write(
        &report,
        "# Review complete\n\nNo unresolved audit items remain.\n",
    )
    .expect("combined report");
    let completion = ss_ai_review_workflow::completion::verify_complete(
        &ss_ai_review_workflow::completion::VerifyCompleteOptions {
            session_state: &filter.session,
            mode: ss_ai_review_workflow::completion::ReviewCompletionMode::SelfReview,
            expected_state: ss_ai_review_workflow::completion::ExpectedCompletionState::Completed,
            destination: None,
            combined_report_path: Some(&report),
            pause_reason: None,
        },
        &FixedClock,
    )
    .expect("finalization verifies complete chain");
    assert!(completion.verified);
    assert_producer_artifacts_unchanged(&producer_hashes, "workflow finalization");
}

fn manifest_field_path(manifest: &Value, field: &str) -> PathBuf {
    PathBuf::from(
        manifest[field]
            .as_str()
            .unwrap_or_else(|| panic!("manifest field {field}")),
    )
}

/// The review CLI default distributes five pending groups exactly once.
#[test]
fn default_sharding_distributes_five_groups_once_across_three_reviewers_without_explicit_flag() {
    let workspace = Workspace::new("default review sharding");
    let filter = prepare_filter_with_groups(&workspace, 5, 5);
    let output = filter.session.join("default-sharded-review");
    let created = run_cli_workflow_owned(&[
        "create-review-work".into(),
        "--filter-manifest-path".into(),
        filter.manifest_path.as_os_str().into(),
        "--artifact-directory".into(),
        filter.session.join("default-findings").as_os_str().into(),
        "--output-directory".into(),
        output.as_os_str().into(),
    ]);
    let manifest_path = PathBuf::from(
        created["manifestPath"]
            .as_str()
            .expect("default-sharded manifest path"),
    );
    let manifest = read_json(&manifest_path);
    let reviewers = manifest["reviewers"].as_array().expect("reviewer shards");
    assert_eq!(reviewers.len(), 3);
    let assignments = reviewers
        .iter()
        .flat_map(|reviewer| {
            reviewer["assignedGroupIds"]
                .as_array()
                .expect("assigned groups")
                .iter()
                .map(|group| group.as_str().expect("group identity"))
        })
        .collect::<Vec<_>>();
    assert_eq!(assignments.len(), 5);
    for group in ["group-1", "group-2", "group-3", "group-4", "group-5"] {
        assert_eq!(
            assignments
                .iter()
                .filter(|assigned| **assigned == group)
                .count(),
            1,
            "default shard coverage for {group}"
        );
    }
}

/// A missing Phase 2B reviewer keeps both aggregate artifacts absent until resume.
#[test]
fn incomplete_detection_blocks_aggregation_until_missing_reviewer_resumes() {
    let workspace = Workspace::new("incomplete review detection");
    let filter = prepare_filter_with_groups(&workspace, 5, 4);
    let output = filter.session.join("resumable-review");
    let created = run_cli_workflow_owned(&[
        "create-review-work".into(),
        "--filter-manifest-path".into(),
        filter.manifest_path.as_os_str().into(),
        "--artifact-directory".into(),
        filter.session.join("resumable-findings").as_os_str().into(),
        "--output-directory".into(),
        output.as_os_str().into(),
    ]);
    let manifest_path = PathBuf::from(
        created["manifestPath"]
            .as_str()
            .expect("resumable manifest path"),
    );
    let manifest = read_json(&manifest_path);
    let reviewers = manifest["reviewers"].as_array().expect("reviewer shards");
    assert_eq!(reviewers.len(), 2);
    let first = &reviewers[0];
    write_json(
        &PathBuf::from(
            first["outputDirectory"]
                .as_str()
                .expect("first reviewer output"),
        )
        .join("attempt-1.json"),
        &json!({
            "schemaVersion": 1,
            "reviewerId": first["reviewerId"],
            "excludedFiles": [],
            "assessments": []
        }),
    );

    let error = review_work::aggregate_detection(&manifest_path, &FixedClock)
        .expect_err("one complete reviewer must block aggregation");
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        !PathBuf::from(
            manifest["reviewDetectionPath"]
                .as_str()
                .expect("detection path")
        )
        .exists()
    );
    assert!(
        !PathBuf::from(
            manifest["writeupManifestPath"]
                .as_str()
                .expect("writeup manifest path")
        )
        .exists()
    );

    let second = &reviewers[1];
    write_json(
        &PathBuf::from(
            second["outputDirectory"]
                .as_str()
                .expect("second reviewer output"),
        )
        .join("attempt-1.json"),
        &json!({
            "schemaVersion": 1,
            "reviewerId": second["reviewerId"],
            "excludedFiles": [],
            "assessments": []
        }),
    );
    let detection = review_work::aggregate_detection(&manifest_path, &FixedClock)
        .expect("resume completes detection");
    assert_eq!(detection["reviewers"].as_array().map(Vec::len), Some(2));
    assert!(
        PathBuf::from(
            manifest["reviewDetectionPath"]
                .as_str()
                .expect("detection path")
        )
        .exists()
    );
}

/// A review-filter publication retains the structured focus catalog for Phase 9.
#[test]
fn learning_summary_projects_catalog_snapshot_preserved_by_review_filter() {
    let workspace = Workspace::new("learning catalog handoff");
    let filter = prepare_filter(&workspace);
    let catalog_path = filter.session.join("review-filter/catalog.json");
    let source_catalog_path = filter
        .preparation
        .published_focus_directory
        .parent()
        .expect("published focus-area parent")
        .join("catalog.json");
    assert_eq!(
        fs::read(&catalog_path).expect("preserved filter catalog"),
        fs::read(source_catalog_path).expect("published source catalog")
    );

    let review_root = filter.session.join("review-work");
    let artifacts = filter.session.join("artifacts");
    fs::create_dir_all(&artifacts).expect("artifact directory");
    _ = review_work::create_from_filter(
        &filter.manifest_path,
        &artifacts,
        &review_root,
        NonZeroUsize::new(2).expect("two groups per reviewer"),
        &FixedClock,
    )
    .expect("review work from sealed filter");
    let review_manifest = read_json(&review_root.join("manifest.json"));
    let expected_catalog_path = Path::new(
        review_manifest["reviewers"][0]["focusArea"]
            .as_str()
            .expect("reviewer focus area path"),
    )
    .parent()
    .and_then(Path::parent)
    .expect("reviewer focus area publication parent")
    .join("catalog.json");
    let output_path = filter.session.join("learning-summary.json");

    let options = LearningSummaryOptions {
        session_state: &filter.session,
        manifest_path: None,
        audit_decisions_path: None,
        audit_feedback_path: None,
        findings_path: None,
        output_path: Some(&output_path),
    };
    let summary =
        build_learning_summary(&options, &FixedClock).expect("Phase 9 catalog projection");
    let reviewers = summary.manifest_mapping["reviewers"]
        .as_array()
        .expect("projected reviewers");
    assert!(!reviewers.is_empty());
    assert!(
        reviewers
            .iter()
            .all(|reviewer| reviewer["structuredMetadataPresent"].as_bool() == Some(true))
    );
    assert!(reviewers.iter().all(|reviewer| {
        !reviewer["sources"]
            .as_array()
            .expect("projected reviewer sources")
            .is_empty()
    }));

    fs::remove_file(&catalog_path).expect("remove preserved catalog");
    let error = build_learning_summary(&options, &FixedClock).expect_err("missing catalog");
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    assert!(
        error
            .to_string()
            .contains(&expected_catalog_path.display().to_string()),
        "error must identify the attempted catalog path: {error}"
    );
}

/// Drives native phase boundaries without changing any producer-owned review artifact.
#[test]
#[expect(
    clippy::cognitive_complexity,
    reason = "One end-to-end scenario keeps every phase authority and immutability assertion in one fixture"
)]
fn cli_review_workflow_round_trips_unaltered_artifacts_across_all_phases() {
    let workspace = Workspace::new("unaltered CLI review");
    let preparation = prepare_focus(&workspace, "unaltered CLI", true);
    let session = &preparation.session;
    let source = preparation.source.as_ref().expect("repository source");
    let repository = PathBuf::from(&source.source_root);
    for (name, contents) in [
        ("src/first.rs", "pub fn first() {}\n"),
        ("src/second file.rs", "pub fn second() {}\n"),
        ("src/excluded's.rs", "pub fn excluded() {}\n"),
    ] {
        workspace.write(&format!("source copy/{name}"), contents);
        let path = repository.join(name);
        fs::create_dir_all(path.parent().expect("source parent")).expect("source parent");
        fs::write(path, contents).expect("source file");
    }
    let inventory = json!([
        {"path":repository.join("src/first.rs"),"sizeBytes":19,"change":"modified"},
        {"path":repository.join("src/second file.rs"),"sizeBytes":20,"change":"modified"},
        {"path":repository.join("src/excluded's.rs"),"sizeBytes":21,"change":"modified"}
    ]);
    let groups = json!([
        {"groupId":"group-1","files":[inventory[0].clone()]},
        {"groupId":"group-2","files":[inventory[1].clone()]},
        {"groupId":"group-3","files":[inventory[2].clone()]}
    ]);
    let scope = workspace.write("cli inputs/scope.md", "# Scope\n\nReview changed source.\n");
    let overview = workspace.write(
        "cli inputs/overview.md",
        "# Overview\n\nReview all selected files.\n",
    );
    let inventory_path = workspace.write_json("cli inputs/inventory.json", &inventory);
    let groups_path = workspace.write_json("cli inputs/groups.json", &groups);
    workspace.write(
        "session references.md",
        "# References\n\nThe source snapshot is authoritative.\n",
    );
    fs::copy(
        workspace.path("session references.md"),
        session.join("references.md"),
    )
    .expect("seed review references");
    let mut context: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/ss-review-query-capture.json"
    ))
    .expect("PR context fixture");
    context["pullRequestUrl"] = json!("https://github.com/example/widgets/pull/1");
    context["repositoryUrl"] = json!("https://github.com/example/widgets");
    context["pullRequest"]["reviewedSourceCommit"] = json!("source");
    let context_path = session.join("pr-context.json");
    write_json(&context_path, &context);

    let filter_output = session.join("cli-review-filter");
    let filter = run_cli_workflow_owned(&[
        "create-review-filter".into(),
        "--scope-path".into(),
        scope.as_os_str().into(),
        "--overview-path".into(),
        overview.as_os_str().into(),
        "--inventory-path".into(),
        inventory_path.as_os_str().into(),
        "--file-groups-path".into(),
        groups_path.as_os_str().into(),
        "--focus-area-directory".into(),
        preparation.published_focus_directory.as_os_str().into(),
        "--repository-root".into(),
        repository.as_os_str().into(),
        "--output-directory".into(),
        filter_output.as_os_str().into(),
        "--repository-instructions".into(),
        "--session-state".into(),
        session.as_os_str().into(),
        "--context-path".into(),
        context_path.as_os_str().into(),
    ]);
    let filter_manifest_path = PathBuf::from(
        filter["manifestPath"]
            .as_str()
            .expect("filter manifest path"),
    );
    let filter_manifest = read_json(&filter_manifest_path);

    let overview_assignment = run_cli_workflow_owned(&[
        "worker-assignment".into(),
        "--phase".into(),
        "overview".into(),
        "--session-state".into(),
        session.as_os_str().into(),
        "--scope-path".into(),
        scope.as_os_str().into(),
        "--output-directory".into(),
        session.join("overview-assignment").as_os_str().into(),
        "--skill-root".into(),
        skill_root().as_os_str().into(),
    ]);
    let overview_assignment = read_json(Path::new(
        overview_assignment["assignmentPath"]
            .as_str()
            .expect("overview assignment"),
    ));
    assert_eq!(
        fs::canonicalize(Path::new(
            overview_assignment["contextPath"]
                .as_str()
                .expect("overview context path")
        ))
        .expect("canonical overview context"),
        fs::canonicalize(&context_path).expect("canonical fixture context")
    );

    let prepared_filters = run_cli_workflow_owned(&[
        "prepare-filter-workers".into(),
        "--manifest-path".into(),
        filter_manifest_path.as_os_str().into(),
        "--session-state".into(),
        session.as_os_str().into(),
        "--skill-root".into(),
        skill_root().as_os_str().into(),
        "--count".into(),
        "3".into(),
    ]);
    assert_eq!(prepared_filters["items"].as_array().map(Vec::len), Some(3));
    let direct_filter = run_cli_workflow_owned(&[
        "worker-assignment".into(),
        "--phase".into(),
        "filter".into(),
        "--session-state".into(),
        session.as_os_str().into(),
        "--output-directory".into(),
        filter_manifest["groups"][0]["outputDirectory"]
            .as_str()
            .expect("filter output directory")
            .into(),
        "--skill-root".into(),
        skill_root().as_os_str().into(),
        "--filter-manifest-path".into(),
        filter_manifest_path.as_os_str().into(),
        "--group-id".into(),
        "group-1".into(),
    ]);
    let direct_filter = read_json(Path::new(
        direct_filter["assignmentPath"]
            .as_str()
            .expect("direct filter assignment"),
    ));
    assert_eq!(
        fs::canonicalize(Path::new(
            direct_filter["contextPath"]
                .as_str()
                .expect("filter context path")
        ))
        .expect("canonical filter context"),
        fs::canonicalize(&context_path).expect("canonical fixture context")
    );

    assert_cli_failure_owned(
        &[
            "worker-assignment".into(),
            "--phase".into(),
            "filter".into(),
            "--session-state".into(),
            session.as_os_str().into(),
            "--scope-path".into(),
            overview.as_os_str().into(),
            "--output-directory".into(),
            filter_manifest["groups"][0]["outputDirectory"]
                .as_str()
                .expect("filter output directory")
                .into(),
            "--skill-root".into(),
            skill_root().as_os_str().into(),
            "--filter-manifest-path".into(),
            filter_manifest_path.as_os_str().into(),
            "--group-id".into(),
            "group-1".into(),
        ],
        "scope",
    );

    let focus_id = filter_manifest["focusAreas"][0]["focusAreaId"]
        .as_str()
        .expect("filter focus id");
    for (index, item) in prepared_filters["items"]
        .as_array()
        .expect("filter assignments")
        .iter()
        .enumerate()
    {
        let assignment_path = PathBuf::from(
            item["assignmentPath"]
                .as_str()
                .expect("filter assignment path"),
        );
        let decision = bundled_filter_decision(
            item["groupId"].as_str().expect("filter group"),
            focus_id,
            index < 2,
        );
        let assignment = read_json(&assignment_path);
        let draft_path = PathBuf::from(
            assignment["outputPath"]
                .as_str()
                .expect("filter assignment draft"),
        );
        write_json(&draft_path, &decision);
        run_cli_workflow_owned(&[
            "record-filter-decision".into(),
            "--manifest-path".into(),
            filter_manifest_path.as_os_str().into(),
            "--assignment-path".into(),
            assignment_path.as_os_str().into(),
            "--decision-path".into(),
            draft_path.as_os_str().into(),
        ]);
    }
    run_cli_workflow_owned(&[
        "validate-review-filter".into(),
        "--manifest-path".into(),
        filter_manifest_path.as_os_str().into(),
        "--seal".into(),
    ]);

    let review_root = session.join("cli-review-work");
    let artifacts = session.join("cli-findings");
    let work = run_cli_workflow_owned(&[
        "create-review-work".into(),
        "--filter-manifest-path".into(),
        filter_manifest_path.as_os_str().into(),
        "--artifact-directory".into(),
        artifacts.as_os_str().into(),
        "--output-directory".into(),
        review_root.as_os_str().into(),
        "--max-groups-per-reviewer".into(),
        "2".into(),
    ]);
    let review_manifest_path =
        PathBuf::from(work["manifestPath"].as_str().expect("review manifest path"));
    let producer_hashes = producer_artifact_hashes(&review_manifest_path);

    let prepared_review = run_cli_workflow_owned(&[
        "prepare-review-workers".into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
        "--session-state".into(),
        session.as_os_str().into(),
        "--skill-root".into(),
        skill_root().as_os_str().into(),
    ]);
    assert_producer_artifacts_unchanged(&producer_hashes, "CLI Phase 2B dispatch");
    let first_reviewer = &prepared_review["items"][0];
    let reviewer_id = first_reviewer["reviewerId"].as_str().expect("reviewer id");
    let direct_review = run_cli_workflow_owned(&[
        "worker-assignment".into(),
        "--phase".into(),
        "review".into(),
        "--session-state".into(),
        session.as_os_str().into(),
        "--output-directory".into(),
        first_reviewer["outputDirectory"]
            .as_str()
            .expect("review output directory")
            .into(),
        "--skill-root".into(),
        skill_root().as_os_str().into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
        "--reviewer-id".into(),
        reviewer_id.into(),
        "--context-path".into(),
        context_path.as_os_str().into(),
        "--repository-instructions".into(),
    ]);
    let direct_review_path = PathBuf::from(
        direct_review["assignmentPath"]
            .as_str()
            .expect("direct review assignment"),
    );
    let direct_review = read_json(&direct_review_path);
    assert_eq!(
        fs::canonicalize(Path::new(
            direct_review["contextPath"]
                .as_str()
                .expect("review context path")
        ))
        .expect("canonical review context"),
        fs::canonicalize(&context_path).expect("canonical fixture context")
    );
    assert!(
        direct_review["documents"]
            .as_array()
            .expect("review documents")
            .iter()
            .all(|document| document["id"] != "reviewInput")
    );
    let reviewer_input = PathBuf::from(
        direct_review["inputPath"]
            .as_str()
            .expect("direct review input path"),
    );
    assert_eq!(reviewer_input.extension(), Some(OsStr::new("json")));
    assert_eq!(
        read_json(&reviewer_input)["schemaVersion"],
        json!(1),
        "structured reviewer input remains JSON"
    );
    assert_cli_failure_owned(
        &[
            "worker-assignment".into(),
            "--phase".into(),
            "review".into(),
            "--session-state".into(),
            session.as_os_str().into(),
            "--scope-path".into(),
            overview.as_os_str().into(),
            "--output-directory".into(),
            first_reviewer["outputDirectory"]
                .as_str()
                .expect("review output directory")
                .into(),
            "--skill-root".into(),
            skill_root().as_os_str().into(),
            "--manifest-path".into(),
            review_manifest_path.as_os_str().into(),
            "--reviewer-id".into(),
            reviewer_id.into(),
        ],
        "scope",
    );
    assert_cli_failure_owned(
        &[
            "worker-assignment".into(),
            "--phase".into(),
            "review".into(),
            "--session-state".into(),
            session.as_os_str().into(),
            "--output-directory".into(),
            first_reviewer["outputDirectory"]
                .as_str()
                .expect("review output directory")
                .into(),
            "--skill-root".into(),
            skill_root().as_os_str().into(),
            "--manifest-path".into(),
            review_manifest_path.as_os_str().into(),
            "--reviewer-id".into(),
            reviewer_id.into(),
            "--include-pre-existing".into(),
        ],
        "authorization",
    );
    assert_cli_failure_owned(
        &[
            "worker-assignment".into(),
            "--phase".into(),
            "review".into(),
            "--session-state".into(),
            session.as_os_str().into(),
            "--output-directory".into(),
            first_reviewer["outputDirectory"]
                .as_str()
                .expect("review output directory")
                .into(),
            "--skill-root".into(),
            skill_root().as_os_str().into(),
            "--manifest-path".into(),
            review_manifest_path.as_os_str().into(),
            "--reviewer-id".into(),
            reviewer_id.into(),
            "--context-path".into(),
            overview.as_os_str().into(),
        ],
        "JSON",
    );

    let mut page = run_cli_workflow_owned(&[
        "worker-document".into(),
        "--assignment-path".into(),
        direct_review_path.as_os_str().into(),
        "--all".into(),
        "--max-bytes".into(),
        "4096".into(),
    ]);
    loop {
        if page["complete"] == true {
            break;
        }
        let command = page["nextCommand"].as_str().expect("next command");
        let command = shell_tokens(command);
        let provider = LocalWorkflowProvider;
        let output = ss_ai::run(&command, &provider, &provider, &FixedClock)
            .expect("execute packed continuation in process");
        page = serde_json::from_str(&output).expect("next packed page");
    }

    for (index, item) in prepared_review["items"]
        .as_array()
        .expect("review assignments")
        .iter()
        .enumerate()
    {
        let id = item["reviewerId"].as_str().expect("reviewer id");
        let path = if index == 0 {
            "src/first.rs"
        } else {
            "src/second file.rs"
        };
        let mut assessments = vec![json!({
            "findingId":format!("candidate-{index}"),
            "path":path,
            "title":"Review candidate",
            "evidence":[{"path":path,"line":1}],
            "prose":"The changed path violates the selected contract."
        })];
        if index == 0 {
            assessments.push(json!({
                "findingId":"candidate-duplicate",
                "path":"src/second file.rs",
                "title":"Related review candidate",
                "evidence":[{"path":"src/second file.rs","line":1}],
                "prose":"The changed path repeats the same contract violation."
            }));
        }
        let attempt = json!({
            "schemaVersion":1,
            "reviewerId":id,
            "excludedFiles":[],
            "assessments":assessments
        });
        write_json(
            &PathBuf::from(item["attemptPath"].as_str().expect("review attempt path")),
            &attempt,
        );
    }
    let detection_status = run_cli_workflow_owned(&[
        "review-status".into(),
        "--phase".into(),
        "detection".into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
    ]);
    assert_eq!(detection_status["missingItemIds"], json!([]));
    run_cli_workflow_owned(&[
        "aggregate-review-phase".into(),
        "--phase".into(),
        "detection".into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
    ]);
    run_cli_workflow_owned(&[
        "validate-review-work".into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
        "--artifact-directory".into(),
        artifacts.as_os_str().into(),
        "--phase".into(),
        "detection".into(),
    ]);
    assert_producer_artifacts_unchanged(&producer_hashes, "CLI Phase 2B aggregation");

    let prepared_writeups = run_cli_workflow_owned(&[
        "prepare-writeup-workers".into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
        "--session-state".into(),
        session.as_os_str().into(),
        "--skill-root".into(),
        skill_root().as_os_str().into(),
        "--count".into(),
        "20".into(),
    ]);
    assert!(
        !prepared_writeups["items"]
            .as_array()
            .expect("writeups")
            .is_empty()
    );
    assert_producer_artifacts_unchanged(&producer_hashes, "CLI Phase 2C dispatch");
    let first_writeup = &prepared_writeups["items"][0];
    let first_writeup_assignment = read_json(Path::new(
        first_writeup["assignmentPath"]
            .as_str()
            .expect("writeup assignment path"),
    ));
    let direct_writeup = run_cli_workflow_owned(&[
        "worker-assignment".into(),
        "--phase".into(),
        "writeup".into(),
        "--session-state".into(),
        session.as_os_str().into(),
        "--output-directory".into(),
        first_writeup["outputDirectory"]
            .as_str()
            .expect("writeup output directory")
            .into(),
        "--skill-root".into(),
        skill_root().as_os_str().into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
        "--reviewer-id".into(),
        first_writeup_assignment["reviewerId"]
            .as_str()
            .expect("writeup reviewer")
            .into(),
        "--writeup-id".into(),
        first_writeup["writeupId"]
            .as_str()
            .expect("writeup id")
            .into(),
    ]);
    let direct_writeup = read_json(Path::new(
        direct_writeup["assignmentPath"]
            .as_str()
            .expect("direct writeup assignment"),
    ));
    assert_eq!(
        fs::canonicalize(Path::new(
            direct_writeup["contextPath"]
                .as_str()
                .expect("writeup context path")
        ))
        .expect("canonical writeup context"),
        fs::canonicalize(&context_path).expect("canonical fixture context")
    );
    let invalid_writeup = json!({
        "schemaVersion":1,
        "finding":authored_finding("Invalid inventory path", "outside/not-in-inventory.rs")
    });
    write_json(
        &PathBuf::from(
            first_writeup["attemptPath"]
                .as_str()
                .expect("invalid writeup attempt"),
        ),
        &invalid_writeup,
    );
    let pending = run_cli_workflow_owned(&[
        "review-status".into(),
        "--phase".into(),
        "writeups".into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
    ]);
    assert!(
        pending["missingItemIds"]
            .as_array()
            .expect("pending writeups")
            .contains(&first_writeup["writeupId"].clone())
    );
    assert!(
        !pending["invalidAttempts"]
            .as_array()
            .expect("invalid writeups")
            .is_empty()
    );
    assert_cli_failure_owned(
        &[
            "aggregate-review-phase".into(),
            "--phase".into(),
            "writeups".into(),
            "--manifest-path".into(),
            review_manifest_path.as_os_str().into(),
        ],
        "no valid attempt",
    );

    for (index, item) in prepared_writeups["items"]
        .as_array()
        .expect("writeup items")
        .iter()
        .enumerate()
    {
        let attempt_path = if index == 0 {
            PathBuf::from(
                item["outputDirectory"]
                    .as_str()
                    .expect("writeup output directory"),
            )
            .join("attempt-2.json")
        } else {
            PathBuf::from(item["attemptPath"].as_str().expect("writeup attempt path"))
        };
        let path = if index == 0 {
            "src/first.rs"
        } else {
            "src/second file.rs"
        };
        write_json(
            &attempt_path,
            &json!({"schemaVersion":1,"finding":authored_finding("Validated writeup", path)}),
        );
    }
    let completed = run_cli_workflow_owned(&[
        "review-status".into(),
        "--phase".into(),
        "writeups".into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
    ]);
    assert_eq!(completed["missingItemIds"], json!([]));
    run_cli_workflow_owned(&[
        "aggregate-review-phase".into(),
        "--phase".into(),
        "writeups".into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
    ]);
    let validated = run_cli_workflow_owned(&[
        "validate-review-work".into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
        "--artifact-directory".into(),
        artifacts.as_os_str().into(),
        "--phase".into(),
        "writeups".into(),
    ]);
    assert_eq!(validated["isValid"], true);
    assert_producer_artifacts_unchanged(&producer_hashes, "CLI Phase 2C aggregation");

    let manifest = read_json(&review_manifest_path);
    let finding_ids = fs::read_dir(&artifacts)
        .expect("review artifacts")
        .flat_map(|entry| {
            let path = entry.expect("artifact entry").path();
            if !path.is_file() || path.extension() != Some(OsStr::new("json")) {
                return Vec::new();
            }
            read_json(&path)["findings"]
                .as_array()
                .expect("artifact findings")
                .iter()
                .filter_map(|finding| finding["id"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let candidates_path = session.join("cli-merge-candidates.json");
    write_json(
        &candidates_path,
        &json!({"schemaVersion":1,"clusters":[{"findingIds":finding_ids}]}),
    );
    let adjudication = run_cli_workflow_owned(&[
        "prepare-adjudicator-assignments".into(),
        "--candidates-path".into(),
        candidates_path.as_os_str().into(),
        "--session-state".into(),
        session.as_os_str().into(),
        "--output-directory".into(),
        session.join("adjudication").as_os_str().into(),
        "--skill-root".into(),
        skill_root().as_os_str().into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
        "--reviewer-directory".into(),
        artifacts.as_os_str().into(),
    ]);
    assert!(
        !adjudication["prepared"]
            .as_array()
            .expect("adjudication")
            .is_empty()
    );
    let direct_adjudication = run_cli_workflow_owned(&[
        "worker-assignment".into(),
        "--phase".into(),
        "adjudicate".into(),
        "--session-state".into(),
        session.as_os_str().into(),
        "--output-directory".into(),
        session.join("direct-adjudication").as_os_str().into(),
        "--skill-root".into(),
        skill_root().as_os_str().into(),
        "--manifest-path".into(),
        review_manifest_path.as_os_str().into(),
        "--candidates-path".into(),
        candidates_path.as_os_str().into(),
        "--reviewer-directory".into(),
        artifacts.as_os_str().into(),
        "--cluster-index".into(),
        "0".into(),
    ]);
    let direct_adjudication = read_json(Path::new(
        direct_adjudication["assignmentPath"]
            .as_str()
            .expect("direct adjudication"),
    ));
    assert_eq!(
        fs::canonicalize(Path::new(
            direct_adjudication["documents"]
                .as_array()
                .expect("adjudication documents")
                .iter()
                .find(|document| document["id"] == "scope")
                .expect("adjudication scope document")["path"]
                .as_str()
                .expect("adjudication scope path")
        ))
        .expect("canonical adjudication scope"),
        fs::canonicalize(Path::new(
            manifest["scopePath"].as_str().expect("manifest scope path")
        ))
        .expect("canonical manifest scope")
    );
    assert_cli_failure_owned(
        &[
            "prepare-adjudicator-assignments".into(),
            "--candidates-path".into(),
            candidates_path.as_os_str().into(),
            "--session-state".into(),
            session.as_os_str().into(),
            "--scope-path".into(),
            overview.as_os_str().into(),
            "--output-directory".into(),
            session.join("bad-adjudication").as_os_str().into(),
            "--skill-root".into(),
            skill_root().as_os_str().into(),
            "--manifest-path".into(),
            review_manifest_path.as_os_str().into(),
            "--reviewer-directory".into(),
            artifacts.as_os_str().into(),
        ],
        "scope",
    );

    let merged_finding_path = session.join("classification-merged-finding.json");
    let mut merged_finding = authored_finding("Consolidated CLI finding", "src/first.rs");
    merged_finding["impactedLocations"] = json!([
        {"path":"src/first.rs","startLine":1,"endLine":1,"side":"right"},
        {"path":"src/second file.rs","startLine":1,"endLine":1,"side":"right"}
    ]);
    write_json(&merged_finding_path, &merged_finding);
    let adjudication_outcome_path = PathBuf::from(
        adjudication["prepared"][0]["outcomeDraftPath"]
            .as_str()
            .expect("adjudication outcome draft path"),
    );
    write_json(
        &adjudication_outcome_path,
        &json!({
            "merges":[{
                "clusterIndices":[0],
                "sourceFindingIds":adjudication["prepared"][0]["findingIds"],
                "findingPath":merged_finding_path
            }]
        }),
    );
    let merge_plan_path = session.join("classification-merge-plan.json");
    write_json(&merge_plan_path, &json!({"schemaVersion":3,"merges":[]}));
    findings::build_index_result_with_manifest(
        &artifacts,
        &session.join("finding-index.json"),
        Some(&review_manifest_path),
        &FixedClock,
    )
    .expect("build adjudication finding index");
    let findings_path = session.join("classification-findings.json");
    findings::consolidate_result_from_adjudicator_drafts(
        &artifacts,
        &candidates_path,
        &merge_plan_path,
        &[adjudication_outcome_path],
        &findings_path,
        Some(&review_manifest_path),
        None,
        &FixedClock,
    )
    .expect("consolidate adjudication outcome");
    let artifact = read_json(&findings_path);
    assert!(
        !artifact["findings"]
            .as_array()
            .expect("consolidated findings")
            .is_empty()
    );
    let decisions_path = session.join("classification-decisions.json");
    for (name, shard_context) in [
        ("active-context", Some(context_path.as_path())),
        ("absent-context", None),
    ] {
        let active_scope = scope.as_path();
        let pass = classification_shards::prepare(
            session,
            &findings_path,
            &decisions_path,
            &review_manifest_path,
            active_scope,
            shard_context,
            &session.join(format!("classification-{name}")),
            NonZeroUsize::new(16).expect("classification shard size"),
            NonZeroUsize::new(16384).expect("classification bytes"),
            &FixedClock,
        )
        .expect("active classification pass");
        let shard_manifest = session
            .join(format!("classification-{name}"))
            .join(pass["passId"].as_str().expect("classification pass id"))
            .join("manifest.json");
        let shard_id = pass["shards"][0]["shardId"]
            .as_str()
            .expect("classification shard id");
        let assignment = run_cli_workflow_owned(&[
            "worker-assignment".into(),
            "--phase".into(),
            "autoApprove".into(),
            "--session-state".into(),
            session.as_os_str().into(),
            "--output-directory".into(),
            session
                .join(format!("auto-approve-{name}"))
                .as_os_str()
                .into(),
            "--skill-root".into(),
            skill_root().as_os_str().into(),
            "--manifest-path".into(),
            review_manifest_path.as_os_str().into(),
            "--shard-manifest-path".into(),
            shard_manifest.as_os_str().into(),
            "--shard-id".into(),
            shard_id.into(),
        ]);
        let assignment = read_json(Path::new(
            assignment["assignmentPath"]
                .as_str()
                .expect("auto-approve assignment"),
        ));
        assert_eq!(
            fs::canonicalize(Path::new(
                assignment["documents"]
                    .as_array()
                    .expect("auto-approve documents")
                    .iter()
                    .find(|document| document["id"] == "scope")
                    .expect("auto-approve scope document")["path"]
                    .as_str()
                    .expect("auto-approve scope path")
            ))
            .expect("canonical auto-approve scope"),
            fs::canonicalize(active_scope).expect("canonical active shard scope")
        );
        if let Some(context_path) = shard_context {
            assert_eq!(
                fs::canonicalize(Path::new(
                    assignment["contextPath"]
                        .as_str()
                        .expect("auto-approve context path")
                ))
                .expect("canonical auto-approve context"),
                fs::canonicalize(context_path).expect("canonical shard context")
            );
        } else {
            assert!(
                assignment["contextPath"].is_null(),
                "auto-approve preserves a shard with absent context"
            );
        }
    }
    let index_path = PathBuf::from(
        manifest["findingsIndexPath"]
            .as_str()
            .expect("findings index path"),
    );
    assert!(
        !read_json(&index_path)["findings"]
            .as_array()
            .expect("final findings")
            .is_empty()
    );
    assert_producer_artifacts_unchanged(&producer_hashes, "all CLI downstream phases");
}

/// Covers the empty review path from sealed exclusions through consolidation.
#[test]
fn empty_review_results_round_trip_without_worker_attempts() {
    let workspace = Workspace::new("empty review");
    let filter = prepare_filter(&workspace);
    let sealed_path = manifest_field_path(&read_json(&filter.manifest_path), "sealedDecisionsPath");
    let mut sealed = read_json(&sealed_path);
    for group in sealed["groups"].as_array_mut().expect("sealed groups") {
        for decision in group["decisions"].as_array_mut().expect("sealed decisions") {
            decision["relevant"] = json!(false);
            decision["reason"] = json!("No focus-area applicability remains for this path.");
        }
    }
    write_json(&sealed_path, &sealed);
    let artifacts = filter.session.join("empty-artifacts");
    let review_root = filter.session.join("empty-review-work");
    fs::create_dir_all(&artifacts).expect("empty artifact directory");
    review_work::create_from_filter(
        &filter.manifest_path,
        &artifacts,
        &review_root,
        NonZeroUsize::new(2).expect("reviewer width"),
        &FixedClock,
    )
    .expect("empty review preparation");
    let manifest_path = review_root.join("manifest.json");
    let assignments = prepare_review_workers(
        &PrepareReviewWorkersOptions {
            manifest_path: &manifest_path,
            session_state: &filter.preparation.session,
            output_directory: &review_root,
            skill_root: &skill_root(),
            executable: &executable(),
            count: None,
            include_open_assignments: false,
            max_bytes: 65536,
            expected_commit: None,
            expected_generation: Some(filter.source.generation),
            context_path: None,
        },
        &FixedClock,
    )
    .expect("excluded reviewers require no assignment");
    assert_eq!(assignments["items"], json!([]));
    review_work::aggregate_detection(&manifest_path, &FixedClock)
        .expect("aggregate excluded reviewers");
    let writeups = review_work::aggregate_writeups(&manifest_path, &FixedClock)
        .expect("aggregate empty writeups");
    assert_eq!(writeups["findings"], json!([]));
    let index_path = filter.session.join("empty-finding-index.json");
    findings::build_index_result_with_manifest(&artifacts, &index_path, None, &FixedClock)
        .expect("empty finding index");
    let candidates_path = filter.session.join("empty-merge-candidates.json");
    write_json(&candidates_path, &json!({"schemaVersion":1,"clusters":[]}));
    fs::copy(&index_path, filter.session.join("finding-index.json"))
        .expect("candidate index authority");
    let plan_path = filter.session.join("empty-merge-plan.json");
    write_json(&plan_path, &json!({"schemaVersion":3,"merges":[]}));
    let output = filter.session.join("empty-findings.json");
    let consolidated = findings::consolidate_result_with_manifest_and_context(
        &artifacts,
        &candidates_path,
        &plan_path,
        &output,
        None,
        None,
        &FixedClock,
    )
    .expect("empty consolidation");
    assert_eq!(consolidated.finding_count, 0);
    let classification = classification_shards::prepare(
        &filter.preparation.session,
        &output,
        &filter.session.join("empty-audit-decisions.json"),
        &manifest_path,
        &PathBuf::from(
            read_json(&manifest_path)["scopePath"]
                .as_str()
                .expect("empty review scope"),
        ),
        None,
        &filter.session.join("empty-classification"),
        NonZeroUsize::new(16).expect("classification width"),
        NonZeroUsize::new(16384).expect("classification bytes"),
        &FixedClock,
    )
    .expect("empty classification preparation");
    assert_eq!(classification["isComplete"], true);
    assert_eq!(classification["shards"], json!([]));
}

/// Covers split adjudication conflicts and one coordinator reconciliation.
#[test]
fn split_adjudication_assignments_reconcile_conflicting_worker_drafts() {
    let workspace = Workspace::new("split reconciliation");
    let prepared = prepare_focus(&workspace, "split", true);
    let session = workspace.path("split/session with apostrophe's");
    fs::create_dir_all(&session).expect("split session");
    fs::copy(
        prepared.session.join("review-source.json"),
        session.join("review-source.json"),
    )
    .expect("split source authority");
    let scope = workspace.write(
        "split/scope.md",
        "# Scope\n\nReconcile overlapping candidate clusters.\n",
    );
    let reviewers = session.join("reviewers");
    fs::create_dir_all(&reviewers).expect("split reviewer directory");
    let ids = [
        "g-0", "g-1", "g-2", "g-3", "g-4", "g-5", "g-6", "u-0", "u-1", "u-3", "u-4", "u-5",
    ];
    let reviewer = json!({
        "schemaVersion":4,
        "kind":"reviewer",
        "reviewerId":"reviewer-1",
        "focusArea":"Focus",
        "findings": ids.iter().map(|id| reviewer_finding(id, "src/lib.rs")).collect::<Vec<_>>()
    });
    write_json(&reviewers.join("reviewer-1.json"), &reviewer);
    let candidates = session.join("candidates.json");
    write_json(
        &candidates,
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g-0","g-1","u-0"]},
            {"findingIds":["g-1","g-2","u-1"]},
            {"findingIds":["g-2","g-3"]},
            {"findingIds":["g-3","g-4","u-3"]},
            {"findingIds":["g-4","g-5","u-4"]},
            {"findingIds":["g-5","g-6","u-5"]},
            {"findingIds":["g-6","u-0"]}
        ]}),
    );
    findings::build_index_result_with_manifest(
        &reviewers,
        &session.join("finding-index.json"),
        None,
        &FixedClock,
    )
    .expect("split finding index");
    let assignments = ss_ai_review_workflow::worker_input::prepare_adjudicator_assignments(
        &ss_ai_review_workflow::worker_input::PrepareAdjudicatorAssignmentsOptions {
            candidates_path: &candidates,
            reviewer_directory: &reviewers,
            session_state: &session,
            scope_path: Some(&scope),
            output_directory: &session.join("adjudication"),
            skill_root: &skill_root(),
            executable: &executable(),
            manifest_path: None,
            context_path: None,
            cluster_indices: &[],
            repository_instructions: Some(false),
            include_pre_existing: Some(false),
            max_bytes: 65536,
            expected_commit: None,
            expected_generation: Some(
                prepared
                    .source
                    .as_ref()
                    .expect("split review source")
                    .generation,
            ),
        },
        &FixedClock,
    )
    .expect("split adjudicator assignments");
    let prepared_items = assignments["prepared"]
        .as_array()
        .expect("split assignments");
    assert_eq!(prepared_items.len(), 7);
    let draft_paths = prepared_items
        .iter()
        .map(|item| {
            let assignment_path = PathBuf::from(
                item["assignmentPath"]
                    .as_str()
                    .expect("split assignment path"),
            );
            assert_schema(
                &workflow_validator("workerAssignment"),
                &read_json(&assignment_path),
                "split adjudicator assignment",
            );
            PathBuf::from(
                item["outcomeDraftPath"]
                    .as_str()
                    .expect("split outcome path"),
            )
        })
        .collect::<Vec<_>>();
    let merge_files = (0..6)
        .map(|index| {
            let path = session.join(format!("merged-{index}.json"));
            write_json(
                &path,
                &authored_finding(&format!("Resolved cluster {index}"), "src/lib.rs"),
            );
            path
        })
        .collect::<Vec<_>>();
    for (index, draft_path) in draft_paths.iter().enumerate() {
        let merges = match index {
            0 => {
                json!([{"clusterIndices":[0],"sourceFindingIds":["g-0","g-1"],"findingPath":merge_files[0]}])
            }
            1 => {
                json!([{"clusterIndices":[1],"sourceFindingIds":["g-1","g-2"],"findingPath":merge_files[1]}])
            }
            3 => {
                json!([{"clusterIndices":[3],"sourceFindingIds":["g-3","g-4"],"findingPath":merge_files[2]}])
            }
            4 => {
                json!([{"clusterIndices":[4],"sourceFindingIds":["g-4","g-5"],"findingPath":merge_files[3]}])
            }
            _ => json!([]),
        };
        let outcome = json!({"merges":merges});
        assert_schema(
            &workflow_validator("mergeClusterOutcomeFile"),
            &outcome,
            "split outcome",
        );
        write_json(draft_path, &outcome);
    }
    let plan = session.join("split-merge-plan.json");
    write_json(&plan, &json!({"schemaVersion":3,"merges":[]}));
    let conflict =
        findings::ingest_adjudicator_drafts(&candidates, &plan, &draft_paths, &FixedClock)
            .expect_err("overlapping split workers conflict");
    assert!(conflict.to_string().contains("g-1"));
    let first_resolution = draft_paths[0]
        .parent()
        .expect("first draft parent")
        .join("resolution-first.json");
    let second_resolution = draft_paths[3]
        .parent()
        .expect("second draft parent")
        .join("resolution-second.json");
    write_json(
        &first_resolution,
        &json!({"merges":[{
            "clusterIndices":[0,1],
            "sourceFindingIds":["g-0","g-1","g-2"],
            "findingPath":merge_files[4]
        }]}),
    );
    write_json(
        &second_resolution,
        &json!({"merges":[{
            "clusterIndices":[3,4],
            "sourceFindingIds":["g-3","g-4","g-5"],
            "findingPath":merge_files[5]
        }]}),
    );
    let mut reconciled = draft_paths;
    reconciled.extend([first_resolution, second_resolution]);
    let result = findings::consolidate_result_from_adjudicator_drafts(
        &reviewers,
        &candidates,
        &plan,
        &reconciled,
        &session.join("split-consolidated.json"),
        None,
        None,
        &FixedClock,
    )
    .expect("coordinator reconciliation");
    assert_eq!(result.finding_count, 8);
    assert_eq!(result.merged_count, 2);
}

/// Validates Phase 9 proposals and approved plans in both generated schema and Rust.
#[test]
fn learning_documents_round_trip_schema_and_production_validators() {
    let workspace = Workspace::new("learning");
    let prepared = prepare_focus(&workspace, "learning", false);
    let external = PathBuf::from(
        read_json(&prepared.session.join(SNAPSHOT_RECORD_FILE))["roots"][0]["path"]
            .as_str()
            .expect("configured instruction root"),
    );
    let proposals_path = prepared.session.join("learning-proposals.json");
    let proposals = json!({
        "schemaVersion": 1,
        "sessionState": prepared.session,
        "sourceSnapshotPath": prepared.session.join(SNAPSHOT_RECORD_FILE),
        "snapshotIdentity": read_json(&prepared.session.join(SNAPSHOT_RECORD_FILE))["snapshotIdentity"],
        "reviewedRepositoryPath": null,
        "skillRepositoryPath": null,
        "proposals": [{
            "proposalId": "clarify-determinism",
            "targetRepository": external,
            "targetFilePath": external.join("rules.instructions.md"),
            "sourceKind": "userInstructions",
            "causalRationale": "The rule materially influenced the review.",
            "minimalEdit": "Clarify that observable behavior must remain deterministic."
        }]
    });
    assert_schema(&learning_validator(), &proposals, "learning proposals");
    write_json(&proposals_path, &proposals);
    let validated = learning::validate_learning_proposals(&proposals_path, &FixedClock)
        .expect("production learning proposal validation");
    let digest = validated.proposal_sha256[0].1.clone();
    let plan = json!({
        "schemaVersion": 1,
        "proposalsPath": proposals_path,
        "proposalsSha256": validated.proposals_sha256,
        "approved": [{
            "proposalId": "clarify-determinism",
            "proposalSha256": digest,
            "targetRepository": external,
            "targetFilePath": external.join("rules.instructions.md"),
            "approvedEdit": "Clarify that observable behavior must remain deterministic.",
            "userAdjusted": false
        }]
    });
    assert_schema(&learning_validator(), &plan, "approved learning plan");
    let plan_path = prepared.session.join("approved-learning-plan.json");
    write_json(&plan_path, &plan);
    learning::validate_learning_plan(&plan_path, &FixedClock)
        .expect("production approved learning plan validation");
}

/// Exercises the native autoreapproval verdict consumer with generated-contract payloads.
#[test]
fn autoreapprove_batch_verdicts_round_trip_schema_and_native_consumer() {
    let old = Side {
        path: "src/lib.rs".into(),
        object: "a".repeat(40),
        mode: "100644".into(),
        content: Content::Text {
            text: "old\n".into(),
        },
    };
    let new = Side {
        path: "src/lib.rs".into(),
        object: "b".repeat(40),
        mode: "100644".into(),
        content: Content::Text {
            text: "new\n".into(),
        },
    };
    let change = Change {
        id: change_id("M", Some(&old), Some(&new)).expect("change id"),
        kind: "M".into(),
        old: Some(old),
        new: Some(new),
    };
    let requests = SelfAuthoredRequestDocument {
        schema_version: ss_ai_assessment::SELF_AUTHORED_REQUEST_SCHEMA_VERSION,
        snapshot_digest: "snapshot".into(),
        discussion_digest: format!("{:x}", Sha256::digest(b"discussion")),
        authenticated_account_id: String::new(),
        approval_anchor_review_id: String::new(),
        approval_anchor_timestamp: String::new(),
        commit_timestamps: BTreeMap::new(),
        change_commits: BTreeMap::new(),
        requests: Vec::new(),
        excluded_chronology_diagnostics: Vec::new(),
    };
    let change_id = change.id.clone();
    let mut assessment = Assessment::new_direct_with_self_requests(
        Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "d".repeat(40),
            target_projection: None,
            changes: vec![change],
            complete: true,
        },
        &["@@ -1 +1 @@\n-old\n+new\n".to_owned()],
        "snapshot",
        "policy",
        "discussion",
        requests,
    )
    .expect("direct assessment");
    let workspace = Workspace::new("autoreapprove verdict");
    let focus_area_path = workspace.write(
        "focus-areas/focus-001.md",
        "---\napplyTo: src/**\n---\n# Focus\n\n## Contract\nPreserve behavior.\n",
    );
    let focus_area_digest = bytes_hash(&fs::read(&focus_area_path).expect("focus bytes"));
    assessment
        .bind_focus_areas(FocusAreaBinding {
            source_digest: "focus-source".into(),
            focus_areas: vec![FocusAreaRef {
                focus_area_id: "focus-001".into(),
                title: "Contract".into(),
                file_path: focus_area_path.to_string_lossy().into_owned(),
                file_sha256: focus_area_digest,
                chapter_ids: vec!["contract".into()],
            }],
            excluded_focus_area_ids: Vec::new(),
        })
        .expect("focus binding");
    let read_token = assessment.read_token().expect("read token");
    assessment
        .read_next_page(&read_token, &[], None, 0, "policy", "discussion")
        .expect("deliver required documents");
    assessment
        .conclude(
            GroupedConclusions {
                state_token: assessment.state_token().expect("state token"),
                groups: vec![ConclusionGroup {
                    changes: vec![change_id],
                    disposition: Disposition::Insignificant,
                    rationale: "The change preserves behavior.".into(),
                    evidence: Vec::new(),
                    self_authored_exemptions: Vec::new(),
                }],
            },
            "policy",
            "discussion",
        )
        .expect("core conclusion");
    assessment
        .synthesize(
            FinalSynthesis {
                state_token: assessment.state_token().expect("state token"),
                disposition: Disposition::Insignificant,
                rationale: "The combined result preserves behavior.".into(),
                discussion: "No unresolved objection exists.".into(),
                unresolved_concerns: Vec::new(),
                evidence: Vec::new(),
                self_authored_exemptions: Vec::new(),
            },
            "policy",
            "discussion",
        )
        .expect("focus-aware synthesis");
    let input_value = json!({
        "verdicts": [{
            "focusAreaId": "focus-001",
            "disposition": "insignificant",
            "rationale": "The edited path preserves the focus contract.",
            "violations": [],
            "evidence": [],
            "selfAuthoredExemptions": []
        }]
    });
    let schema = generated_schema_artifacts()
        .remove("skills/ss-autoreapprove/schemas/focus-area-verdicts.schema.json")
        .expect("focus verdict schema")
        .schema;
    assert_schema(
        &draft202012::new(&schema).expect("focus verdict schema"),
        &input_value,
        "focus-area batch verdicts",
    );
    let input: FocusAreaBatchVerdictInput =
        serde_json::from_value(input_value).expect("native verdict input");
    let validated = assessment
        .validate_focus_area_batch(&input, "policy", "discussion")
        .expect("native verdict validation");
    assert_eq!(validated.verdicts.len(), 1);
    let response = assessment
        .record_focus_area_batch(&validated, "policy", "discussion")
        .expect("native verdict recording");
    assert_eq!(response["status"], "complete");
}

/// Produces the batch assignment through `ss-ai-review` before validating and consuming it.
#[test]
fn autoreapprove_prepared_batch_assignment_and_recording_round_trip() {
    let workspace = Workspace::new("autoreapprove assignment");
    let root = workspace.path("run's state");
    fs::create_dir_all(&root).expect("autoreapprove run root");
    let focus = prepare_focus(&workspace, "autoreapprove", false);
    let policy = workspace.write(
        "policy.md",
        fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../skills/ss-autoreapprove/significance.md"),
        )
        .expect("significance policy"),
    );
    let repository = create_provider_repository(&workspace);
    let provider = AutoreapproveProvider::from_checkout(&repository);
    run_autoreapprove(
        &root,
        &provider,
        "discover",
        &[
            "--repository-url".into(),
            "https://github.com/example/widgets".into(),
            "--policy-path".into(),
            policy.to_string_lossy().into_owned(),
        ],
    )
    .expect("discover pull request");
    let inspected = run_autoreapprove(
        &root,
        &provider,
        "inspect",
        &["--pull-request-id".into(), "1".into()],
    )
    .expect("inspect pull request");
    assert_eq!(inspected["items"][0]["status"], "assessmentRequired");
    run_autoreapprove(
        &root,
        &provider,
        "prepare",
        &[
            "--pull-request-id".into(),
            "1".into(),
            "--focus-areas-session".into(),
            focus.session.to_string_lossy().into_owned(),
        ],
    )
    .expect("prepare autoreapproval");
    let assessment = run_autoreapprove(
        &root,
        &provider,
        "assessment",
        &["--pull-request-id".into(), "1".into()],
    )
    .expect("assessment inventory");
    run_autoreapprove(
        &root,
        &provider,
        "read-next",
        &[
            "--pull-request-id".into(),
            "1".into(),
            "--read-token".into(),
            assessment["readToken"]
                .as_str()
                .expect("assessment read token")
                .into(),
        ],
    )
    .expect("deliver assessment documents");
    let mut current = assessment;
    let concluded = loop {
        let changes = current["changes"]
            .as_array()
            .expect("assessment changes")
            .iter()
            .map(|change| change["reference"].clone())
            .collect::<Vec<_>>();
        let conclusions = json!({
            "stateToken": current["stateToken"],
            "groups":[{
                "changes":changes,
                "disposition":"insignificant",
                "rationale":"The fixture edits preserve behavior."
            }]
        });
        let conclusions_path = root.join("conclusions.json");
        write_json(&conclusions_path, &conclusions);
        let concluded = run_autoreapprove(
            &root,
            &provider,
            "conclude",
            &[
                "--pull-request-id".into(),
                "1".into(),
                "--conclusions-path".into(),
                conclusions_path.to_string_lossy().into_owned(),
            ],
        )
        .expect("record core conclusions");
        if concluded["progress"]["judgedChangeCount"] == concluded["progress"]["changeCount"] {
            break concluded;
        }
        current = run_autoreapprove(
            &root,
            &provider,
            "assessment",
            &["--pull-request-id".into(), "1".into()],
        )
        .expect("next assessment page");
    };
    let synthesis = json!({
        "stateToken":concluded["stateToken"],
        "disposition":"insignificant",
        "rationale":"The combined fixture preserves behavior.",
        "discussion":"No material objection remains.",
        "unresolvedConcerns":[],
        "evidence":[],
        "selfAuthoredExemptions":[]
    });
    let synthesis_path = root.join("synthesis.json");
    write_json(&synthesis_path, &synthesis);
    run_autoreapprove(
        &root,
        &provider,
        "synthesize",
        &[
            "--pull-request-id".into(),
            "1".into(),
            "--synthesis-path".into(),
            synthesis_path.to_string_lossy().into_owned(),
        ],
    )
    .expect("complete core synthesis");
    let reserved = run_autoreapprove(
        &root,
        &provider,
        "advance-focus-areas",
        &[
            "--pull-request-id".into(),
            "1".into(),
            "--skill-root".into(),
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../skills/ss-autoreapprove")
                .to_string_lossy()
                .into_owned(),
            "--executable".into(),
            executable().to_string_lossy().into_owned(),
        ],
    )
    .expect("reserve real focus batch assignment");
    let batch = &reserved["batches"][0];
    let assignment_path = PathBuf::from(
        batch["assignmentPath"]
            .as_str()
            .expect("real focus batch assignment path"),
    );
    let assignment = read_json(&assignment_path);
    assert_eq!(assignment["schemaVersion"], 5);
    assert_eq!(
        assignment["assignmentDigest"], batch["assignmentDigest"],
        "production assignment must match its dispatch reservation"
    );
    let draft_path = PathBuf::from(
        assignment["payload"]["draftVerdictPath"]
            .as_str()
            .expect("assignment draft verdict path"),
    );
    assert!(
        draft_path
            .to_string_lossy()
            .contains(batch["attemptId"].as_str().expect("attempt ID"))
    );
    let verdicts = assignment["payload"]["focusAreas"]
        .as_array()
        .expect("assigned focus areas")
        .iter()
        .map(|area| {
            json!({
                "focusAreaId":area["focusAreaId"],
                "disposition":"insignificant",
                "rationale":"The assigned focus area found no contract violation.",
                "violations":[],
                "evidence":[],
                "selfAuthoredExemptions":[]
            })
        })
        .collect::<Vec<_>>();
    let draft = json!({"verdicts":verdicts});
    assert_schema(
        &draft202012::new(
            &generated_schema_artifacts()
                .remove("skills/ss-autoreapprove/schemas/focus-area-verdicts.schema.json")
                .expect("focus verdict schema")
                .schema,
        )
        .expect("focus verdict schema"),
        &draft,
        "real assignment verdict payload",
    );
    write_json(&draft_path, &draft);
    let recorded = run_autoreapprove(
        &root,
        &provider,
        "record-focus-area-batch",
        &[
            "--pull-request-id".into(),
            "1".into(),
            "--batch-id".into(),
            batch["batchId"].as_str().expect("batch ID").into(),
            "--attempt-id".into(),
            batch["attemptId"].as_str().expect("attempt ID").into(),
            "--assignment-digest".into(),
            batch["assignmentDigest"]
                .as_str()
                .expect("assignment digest")
                .into(),
            "--verdict-path".into(),
            draft_path.to_string_lossy().into_owned(),
        ],
    )
    .expect("record real batch verdict");
    assert_eq!(recorded["status"], "complete");
}
