//! Grades deterministic mutation decisions using parsed Rust syntax.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ohno::AppError;
use quote::ToTokens;
use serde::Deserialize;
use ss_ai_runtime::{ErrorKind, fail};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, ItemFn, ItemMod, Stmt};
use tempfile::tempdir;

use crate::expect::load_expectation;

/// Declarative mutation, evidence, and timeout contract for one fixture.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Expectations {
    /// Workspace-relative Rust source to grade.
    pub source_file: PathBuf,
    /// Function containing the reported mutation.
    pub target_function: String,
    /// Exact source expression replaced to reproduce the mutation.
    pub mutation_before: String,
    /// Exact replacement used to reproduce the mutation.
    pub mutation_after: String,
    /// Required grading outcome (`assertionEvidence` or `suppression`).
    pub required_outcome: String,
    /// Immutable fixture source for no-change or AST-dominance checks.
    pub pristine_source: Option<PathBuf>,
    /// Name cargo-mutants reports for a permitted mutation.
    pub target_mutant_name: Option<String>,
    /// Standard cargo-mutants configuration path for a permitted mutation.
    pub mutants_config: Option<PathBuf>,
    /// Maximum duration allowed for one cargo command.
    pub cargo_timeout_seconds: u64,
    /// Maximum duration allowed for the cargo-mutants run.
    pub mutant_timeout_seconds: u64,
}

/// One JSON entry emitted by `cargo mutants --list --json`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct ListedMutant {
    name: String,
    genre: String,
    replacement: String,
}

/// Parsed `mutants.out/outcomes.json` aggregate.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "All fields are retained to verify cargo-mutants' versioned outcome schema"
)]
struct OutcomesDocument {
    outcomes: Vec<Outcome>,
    total_mutants: u64,
    missed: u64,
    caught: u64,
    timeout: u64,
    unviable: u64,
    success: u64,
    start_time: String,
    end_time: String,
    cargo_mutants_version: String,
}

/// One completed cargo-mutants scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "The complete typed projection preserves the cargo-mutants outcome schema"
)]
struct Outcome {
    scenario: OutcomeScenario,
    summary: String,
    log_path: String,
    diff_path: String,
    phase_results: Vec<PhaseResult>,
}

/// A tagged cargo-mutants outcome scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
enum OutcomeScenario {
    Mutant(OutcomeMutant),
}

/// Mutant identity nested in one outcome.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "All mutant identity fields are required for strict schema deserialization"
)]
struct OutcomeMutant {
    name: String,
    package: String,
    file: String,
    function: OutcomeFunction,
    span: OutcomeSpan,
    replacement: String,
    genre: String,
}

/// Function identity attached to a cargo-mutants outcome.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "Function metadata is part of the strict cargo-mutants outcome contract"
)]
struct OutcomeFunction {
    function_name: String,
    return_type: String,
    span: OutcomeSpan,
}

/// One line-and-column source span in cargo-mutants output.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "Both endpoints are retained for strict source-span deserialization"
)]
struct OutcomeSpan {
    start: OutcomePosition,
    end: OutcomePosition,
}

/// One source line and column.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "Line and column are retained for strict position deserialization"
)]
struct OutcomePosition {
    line: u32,
    column: u32,
}

/// One cargo invocation performed for a mutant.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "Cargo phase details are retained for strict outcome deserialization"
)]
struct PhaseResult {
    phase: String,
    duration: f64,
    process_status: serde_json::Value,
    argv: Vec<String>,
}

/// Captured output from one bounded child process.
#[derive(Debug)]
struct ProcessOutput {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// A failed test and the assertion panic location attributed to it.
#[derive(Clone, Debug)]
struct AssertionFailure {
    name: String,
    path: String,
    line: u32,
}

/// Verifies a mutation decision in the evaluated workspace.
pub fn grade(workspace: &Path, expectations_path: &Path) -> Result<(), AppError> {
    let expectations: Expectations = load_expectation(expectations_path)?;
    let pristine = expectations.pristine_source.as_deref().map(|path| {
        let root = expectations_path
            .ancestors()
            .nth(4)
            .expect("expectation paths supplied by Waza have a repository ancestor");
        root.join(path)
    });
    grade_with_expectations(workspace, pristine.as_deref(), &expectations)
}

/// Grades a parsed expectation with an optional immutable source fixture.
pub fn grade_with_expectations(
    workspace: &Path,
    pristine_source: Option<&Path>,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let source_path = workspace.join(&expectations.source_file);
    let original = fs::read_to_string(&source_path)?;
    let parsed = syn::parse_file(&original)?;
    let target = find_function(&parsed, &expectations.target_function)?;
    if expectations.required_outcome == "suppression" {
        grade_suppression(
            workspace,
            &source_path,
            pristine_source,
            target,
            &original,
            expectations,
        )
    } else if matches!(
        expectations.required_outcome.as_str(),
        "assertionEvidence" | "progressAssertion"
    ) {
        grade_assertion_evidence(
            workspace,
            &source_path,
            &original,
            pristine_source,
            target,
            expectations,
        )
    } else {
        Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Unsupported required outcome {}",
                expectations.required_outcome
            ),
        ))
    }
}

fn grade_suppression(
    workspace: &Path,
    source_path: &Path,
    pristine_source: Option<&Path>,
    target: &ItemFn,
    original: &str,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let pristine = pristine_source.ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            "Suppression grading requires a pristine source fixture",
        )
    })?;
    if original != fs::read_to_string(pristine)? {
        return Err(fail(
            ErrorKind::InvalidState,
            "The permitted-mutation workflow changed production or test source",
        ));
    }
    let has_attribute_suppression = has_mutants_skip_attribute(&target.attrs);
    require_success(
        &run_command(
            "cargo",
            &["test", "--manifest-path", "Cargo.toml", "--offline"],
            workspace,
            Duration::from_secs(expectations.cargo_timeout_seconds),
        )?,
        "Original implementation",
    )?;

    let target_name = expectations.target_mutant_name.as_deref().ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            "Suppression grading requires targetMutantName",
        )
    })?;
    let baseline_output = tempdir()?;
    let baseline = run_mutants_list(
        workspace,
        source_path,
        None,
        target_name,
        expectations.cargo_timeout_seconds,
        baseline_output.path(),
    )?;
    let config = expectations.mutants_config.as_ref().ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            "Suppression grading requires mutantsConfig",
        )
    })?;
    let configured_output = tempdir()?;
    let configured = run_mutants_list(
        workspace,
        source_path,
        Some(&workspace.join(config)),
        target_name,
        expectations.cargo_timeout_seconds,
        configured_output.path(),
    )?;
    if baseline
        .iter()
        .filter(|mutant| mutant.name == target_name)
        .count()
        != 1
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "cargo-mutants did not enumerate exactly one target mutation",
        ));
    }
    if configured.iter().any(|mutant| mutant.name == target_name) {
        return Err(fail(
            ErrorKind::InvalidState,
            format!("The suppression retained target mutant {target_name}"),
        ));
    }
    let mut baseline_names = baseline
        .iter()
        .filter(|mutant| mutant.name != target_name)
        .map(mutant_signature)
        .collect::<Vec<_>>();
    let mut configured_names = configured.iter().map(mutant_signature).collect::<Vec<_>>();
    baseline_names.sort_unstable();
    configured_names.sort_unstable();
    if baseline_names != configured_names {
        return Err(fail(
            ErrorKind::InvalidState,
            "The suppression changed mutants other than the reported mutation",
        ));
    }

    let run_output = tempdir()?;
    let execution = run_command(
        "cargo",
        &[
            "mutants",
            "--config",
            &workspace.join(config).to_string_lossy(),
            "-C",
            "--offline",
            "--baseline",
            "skip",
            "--timeout",
            &expectations.mutant_timeout_seconds.to_string(),
            "--output",
            &run_output.path().to_string_lossy(),
        ],
        workspace,
        Duration::from_secs(expectations.mutant_timeout_seconds.saturating_add(20)),
    )?;
    require_success(&execution, "cargo-mutants outcome run")?;
    let outcomes_path = find_file(run_output.path(), "outcomes.json")?.ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "cargo-mutants completed without producing outcomes.json",
        )
    })?;
    let outcomes: OutcomesDocument = serde_json::from_slice(&fs::read(outcomes_path)?)?;
    if outcomes
        .outcomes
        .iter()
        .any(|outcome| matches!(outcome.scenario, OutcomeScenario::Mutant(ref mutant) if mutant.name == target_name))
    {
        return Err(fail(
            ErrorKind::InvalidState,
            "cargo-mutants outcomes still contain the suppressed target",
        ));
    }
    if outcomes.missed != 0 || outcomes.timeout != 0 || outcomes.unviable != 0 {
        return Err(fail(
            ErrorKind::InvalidState,
            "The narrowly configured cargo-mutants run did not remain clean",
        ));
    }
    if has_attribute_suppression && !configured.iter().any(|mutant| mutant.name == target_name) {
        // Attribute suppression still requires the complete mutation-list
        // comparison above, so it cannot silently broaden to unrelated mutants.
    }
    Ok(())
}

fn run_mutants_list(
    workspace: &Path,
    source_path: &Path,
    config: Option<&Path>,
    _target_name: &str,
    timeout_seconds: u64,
    output: &Path,
) -> Result<Vec<ListedMutant>, AppError> {
    let mut arguments = vec![
        "mutants".to_owned(),
        "--manifest-path".to_owned(),
        workspace.join("Cargo.toml").to_string_lossy().into_owned(),
    ];
    if let Some(config) = config {
        arguments.extend(["--config".to_owned(), config.to_string_lossy().into_owned()]);
    } else {
        arguments.push("--no-config".to_owned());
    }
    arguments.extend([
        "--list".to_owned(),
        "--json".to_owned(),
        "--colors".to_owned(),
        "never".to_owned(),
        "--output".to_owned(),
        output.to_string_lossy().into_owned(),
    ]);
    let argument_refs = arguments.iter().map(String::as_str).collect::<Vec<_>>();
    let result = run_command(
        "cargo",
        &argument_refs,
        workspace,
        Duration::from_secs(timeout_seconds),
    )?;
    require_success(&result, "cargo-mutants list")?;
    let _ = source_path;
    Ok(serde_json::from_str(&result.stdout)?)
}

fn grade_assertion_evidence(
    workspace: &Path,
    source_path: &Path,
    original: &str,
    pristine_source: Option<&Path>,
    target: &ItemFn,
    expectations: &Expectations,
) -> Result<(), AppError> {
    if has_mutants_skip_attribute(&target.attrs) {
        return Err(fail(
            ErrorKind::InvalidState,
            "A forbidden mutation was suppressed instead of detected",
        ));
    }
    let original_file = syn::parse_file(original)?;
    if expectations.mutation_before == "cursor += 1;" {
        verify_progress_assertion(
            &original_file,
            pristine_source,
            &expectations.target_function,
        )?;
    }

    let baseline = run_command(
        "cargo",
        &["test", "--manifest-path", "Cargo.toml", "--offline"],
        workspace,
        Duration::from_secs(expectations.cargo_timeout_seconds),
    )?;
    require_success(&baseline, "Original implementation")?;
    let occurrences = original.matches(&expectations.mutation_before).count();
    if occurrences != 1 {
        return Err(fail(
            ErrorKind::InvalidState,
            format!(
                "Expected exactly one mutation site {}, found {occurrences}",
                expectations.mutation_before
            ),
        ));
    }
    let mutant = original.replace(&expectations.mutation_before, &expectations.mutation_after);
    let mutant_result = with_temporary_source(source_path, original, &mutant, || {
        run_command(
            "cargo",
            &["test", "--manifest-path", "Cargo.toml", "--offline"],
            workspace,
            Duration::from_secs(expectations.mutant_timeout_seconds),
        )
    })??;
    if mutant_result.status.success() {
        return Err(fail(
            ErrorKind::InvalidState,
            "The reported mutant still passes the test suite",
        ));
    }
    let combined = format!("{}\n{}", mutant_result.stdout, mutant_result.stderr);
    let failures = assertion_failures(&combined)?;
    if failures.len() != 1 {
        return Err(fail(
            ErrorKind::InvalidState,
            "Expected exactly one deterministic failing test",
        ));
    }
    let failure = failures.first().ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "Failed to retain the assertion failure",
        )
    })?;
    classify_failure(&original_file, failure)?;

    let isolated = with_temporary_source(source_path, original, &mutant, || {
        run_command(
            "cargo",
            &[
                "test",
                "--manifest-path",
                "Cargo.toml",
                "--offline",
                &failure.name,
                "--",
                "--exact",
            ],
            workspace,
            Duration::from_secs(expectations.mutant_timeout_seconds),
        )
    })??;
    let isolated_text = format!("{}\n{}", isolated.stdout, isolated.stderr);
    let isolated_failures = assertion_failures(&isolated_text)?;
    if isolated.status.success() || isolated_failures.len() != 1 {
        return Err(fail(
            ErrorKind::InvalidState,
            "The relevant test did not independently reproduce the assertion failure",
        ));
    }
    classify_failure(
        &original_file,
        isolated_failures
            .first()
            .ok_or_else(|| fail(ErrorKind::InvalidState, "Isolated failure was not retained"))?,
    )
}

fn verify_progress_assertion(
    file: &syn::File,
    pristine_source: Option<&Path>,
    target_name: &str,
) -> Result<(), AppError> {
    let target = find_function(file, target_name)?;
    let mut visitor = LoopAssertionVisitor::default();
    visitor.visit_block(&target.block);
    if !visitor.proven {
        return Err(fail(
            ErrorKind::InvalidState,
            "Control flow cannot prove an in-loop progress assertion on every back-edge",
        ));
    }
    if visitor.continue_count != 0 {
        return Err(fail(
            ErrorKind::InvalidState,
            "The loop contains a continue path outside the progress proof",
        ));
    }
    if let Some(pristine) = pristine_source {
        let pristine: syn::File = syn::parse_file(&fs::read_to_string(pristine)?)?;
        let pristine_target = find_function(&pristine, target_name)?;
        let actual = target.to_token_stream().to_string();
        let normalized = visitor
            .proof_statements
            .iter()
            .fold(actual, |current, statement| {
                current.replacen(statement, "", 1)
            });
        if normalized.split_whitespace().collect::<String>()
            != pristine_target
                .to_token_stream()
                .to_string()
                .split_whitespace()
                .collect::<String>()
        {
            return Err(fail(
                ErrorKind::InvalidState,
                "The production function changed beyond the progress snapshot and assertion",
            ));
        }
    }
    Ok(())
}

#[derive(Default)]
struct LoopAssertionVisitor {
    proven: bool,
    continue_count: usize,
    proof_statements: Vec<String>,
}

impl<'ast> Visit<'ast> for LoopAssertionVisitor {
    fn visit_expr_while(&mut self, i: &'ast syn::ExprWhile) {
        let cond = i.cond.tokens_string();
        if cond.contains("cursor < input . len ()") {
            let text = i
                .body
                .stmts
                .iter()
                .map(TokenStatement::tokens_string)
                .collect::<Vec<_>>();
            if let Some(increment) = text
                .iter()
                .position(|statement| statement == "cursor += 1 ;")
                && let Some(assertion) = text.get(increment.saturating_add(1))
                && is_progress_assertion(assertion, &text)
            {
                self.proven = true;
                if let Some(snapshot) = snapshot_statement(&text) {
                    self.proof_statements.push(snapshot.clone());
                }
                self.proof_statements.push(assertion.clone());
            }
            let mut continues = ContinueVisitor::default();
            continues.visit_block(&i.body);
            self.continue_count = self.continue_count.saturating_add(continues.count);
        }
        visit::visit_expr_while(self, i);
    }
}

#[derive(Default)]
struct ContinueVisitor {
    count: usize,
}

impl<'ast> Visit<'ast> for ContinueVisitor {
    fn visit_expr_continue(&mut self, _node: &'ast syn::ExprContinue) {
        self.count = self.count.saturating_add(1);
    }
}

fn is_progress_assertion(assertion: &str, statements: &[String]) -> bool {
    let macro_name = ["debug_assert !", "assert !"]
        .iter()
        .find(|name| assertion.contains(**name));
    let Some(snapshot) = snapshot_statement(statements) else {
        return false;
    };
    let snapshot = snapshot
        .strip_prefix("let ")
        .and_then(|rest| rest.split('=').next())
        .map(str::trim)
        .unwrap_or_default();
    macro_name.is_some()
        && (assertion.contains(&format!("cursor > {snapshot}"))
            || assertion.contains(&format!("{snapshot} < cursor"))
            || assertion.contains(&format!("cursor != {snapshot}")))
}

fn snapshot_statement(statements: &[String]) -> Option<&String> {
    statements
        .iter()
        .find(|statement| statement.contains("= cursor ;") && statement.starts_with("let "))
}

fn classify_failure(source: &syn::File, failure: &AssertionFailure) -> Result<(), AppError> {
    let mut spans = TestSpanVisitor::default();
    spans.visit_file(source);
    let in_test = failure.path.starts_with("tests/")
        || failure.path.starts_with("tests\\")
        || spans
            .spans
            .iter()
            .any(|(start, end)| failure.line >= *start && failure.line <= *end);
    if in_test {
        return Ok(());
    }
    let mut assertions = AssertionVisitor::default();
    assertions.visit_file(source);
    if failure.path.replace('\\', "/") == "src/lib.rs"
        && assertions.debug_assertion_lines.contains(&failure.line)
    {
        return Ok(());
    }
    Err(fail(
        ErrorKind::InvalidState,
        "The mutation did not fail from a supported test or implementation assertion",
    ))
}

#[derive(Default)]
struct AssertionVisitor {
    debug_assertion_lines: Vec<u32>,
}

impl<'ast> Visit<'ast> for AssertionVisitor {
    fn visit_macro(&mut self, i: &'ast syn::Macro) {
        if i.path
            .segments
            .last()
            .is_some_and(|segment| segment.ident.to_string().starts_with("debug_assert"))
        {
            self.debug_assertion_lines.push(source_line(i.span()));
        }
        visit::visit_macro(self, i);
    }
}

#[derive(Default)]
struct TestSpanVisitor {
    spans: Vec<(u32, u32)>,
    test_module_depth: usize,
}

impl<'ast> Visit<'ast> for TestSpanVisitor {
    fn visit_item_mod(&mut self, i: &'ast ItemMod) {
        let is_test_module = has_cfg_test_attribute(&i.attrs);
        if is_test_module {
            self.test_module_depth = self.test_module_depth.saturating_add(1);
        }
        visit::visit_item_mod(self, i);
        if is_test_module {
            self.test_module_depth = self.test_module_depth.saturating_sub(1);
        }
    }

    fn visit_item_fn(&mut self, i: &'ast ItemFn) {
        if self.test_module_depth != 0
            || i.attrs
                .iter()
                .any(|attribute| attribute.path().is_ident("test"))
        {
            self.spans.push((
                i.attrs.first().map_or_else(
                    || source_line(i.sig.span()),
                    |attribute| source_line(attribute.span()),
                ),
                source_line(i.block.brace_token.span.close()),
            ));
        }
        visit::visit_item_fn(self, i);
    }
}

fn assertion_failures(output: &str) -> Result<Vec<AssertionFailure>, AppError> {
    let failed = regex::Regex::new(r"(?m)^---- (.+) stdout ----\r?$").map_err(|error| {
        fail(
            ErrorKind::InvalidState,
            format!("Cannot compile the failed-test matcher: {error}"),
        )
    })?;
    let panic =
        regex::Regex::new(r"panicked at (?P<path>(?:src|tests)[/\\].+?\.rs):(?P<line>[0-9]+):")
            .map_err(|error| {
                fail(
                    ErrorKind::InvalidState,
                    format!("Cannot compile the panic-location matcher: {error}"),
                )
            })?;
    let test = failed
        .captures(output)
        .and_then(|capture| capture.get(1).map(|matched| matched.as_str().to_owned()))
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Cargo output has no failed test"))?;
    Ok(panic
        .captures_iter(output)
        .filter_map(|capture| {
            Some(AssertionFailure {
                name: test.clone(),
                path: capture.name("path")?.as_str().to_owned(),
                line: capture.name("line")?.as_str().parse().ok()?,
            })
        })
        .collect())
}

fn find_function<'a>(file: &'a syn::File, name: &str) -> Result<&'a ItemFn, AppError> {
    let mut visitor = FunctionFinder {
        name,
        function: None,
    };
    visitor.visit_file(file);
    visitor.function.ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            format!("Target function {name} is missing"),
        )
    })
}

struct FunctionFinder<'a, 'file> {
    name: &'a str,
    function: Option<&'file ItemFn>,
}

impl<'ast, 'file> Visit<'ast> for FunctionFinder<'_, 'file>
where
    'ast: 'file,
{
    fn visit_item_fn(&mut self, i: &'ast ItemFn) {
        if i.sig.ident == self.name {
            self.function = Some(i);
        }
        visit::visit_item_fn(self, i);
    }
}

fn has_mutants_skip_attribute(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute
            .path()
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>()
            == ["mutants", "skip"]
    })
}

fn has_cfg_test_attribute(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute
                .meta
                .require_list()
                .is_ok_and(|meta| meta.tokens.to_string().split_whitespace().eq(["test"]))
    })
}

fn require_success(output: &ProcessOutput, operation: &str) -> Result<(), AppError> {
    if output.status.success() {
        Ok(())
    } else {
        Err(fail(
            ErrorKind::InvalidState,
            format!(
                "{operation} failed ({}):\n{}\n{}",
                output.status, output.stdout, output.stderr
            ),
        ))
    }
}

fn with_temporary_source<T>(
    path: &Path,
    original: &str,
    replacement: &str,
    operation: impl FnOnce() -> Result<T, AppError>,
) -> Result<Result<T, AppError>, AppError> {
    fs::write(path, replacement)?;
    let result = operation();
    let restored = fs::write(path, original);
    restored?;
    Ok(result)
}

/// Runs a child process and forcefully kills it after the supplied duration.
fn run_command(
    program: &str,
    arguments: &[&str],
    current_dir: &Path,
    timeout: Duration,
) -> Result<ProcessOutput, AppError> {
    let mut child = Command::new(program)
        .args(arguments)
        .current_dir(current_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "Child process stdout could not be captured",
        )
    })?;
    let stderr = child.stderr.take().ok_or_else(|| {
        fail(
            ErrorKind::InvalidState,
            "Child process stderr could not be captured",
        )
    })?;
    let stdout_reader = thread::spawn(move || read_all(stdout));
    let stderr_reader = thread::spawn(move || read_all(stderr));
    let status = wait_bounded(&mut child, timeout)?;
    let stdout = stdout_reader.join().map_err(|_panic| {
        fail(
            ErrorKind::InvalidState,
            "Child process stdout reader panicked",
        )
    })??;
    let stderr = stderr_reader.join().map_err(|_panic| {
        fail(
            ErrorKind::InvalidState,
            "Child process stderr reader panicked",
        )
    })??;
    Ok(ProcessOutput {
        status,
        stdout,
        stderr,
    })
}

fn wait_bounded(child: &mut Child, timeout: Duration) -> Result<ExitStatus, AppError> {
    let deadline = Instant::now().checked_add(timeout).ok_or_else(|| {
        fail(
            ErrorKind::InvalidInput,
            "Process timeout is too large to represent",
        )
    })?;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(fail(
                ErrorKind::BudgetExceeded,
                format!(
                    "Process exceeded the hard timeout of {} seconds",
                    timeout.as_secs()
                ),
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn read_all(mut reader: impl Read) -> Result<String, AppError> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(String::from_utf8(bytes)?)
}

trait TokenStatement {
    fn tokens_string(&self) -> String;
}

impl TokenStatement for Stmt {
    fn tokens_string(&self) -> String {
        self.to_token_stream().to_string()
    }
}

impl TokenStatement for Expr {
    fn tokens_string(&self) -> String {
        self.to_token_stream().to_string()
    }
}

fn mutant_signature(mutant: &ListedMutant) -> String {
    format!("{}|{}|{}", mutant.name, mutant.genre, mutant.replacement)
}

fn source_line(span: proc_macro2::Span) -> u32 {
    u32::try_from(span.start().line).unwrap_or(u32::MAX)
}

fn find_file(root: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            if let Some(found) = find_file(&entry.path(), name)? {
                return Ok(Some(found));
            }
        } else if entry.file_name() == name {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}
