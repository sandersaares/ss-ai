//! Exercises parser-backed inventory through the audit initialization boundary.
#![expect(
    clippy::indexing_slicing,
    reason = "The regression tests select named fields from their own JSON fixtures."
)]

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, from_slice, from_str, json, to_vec_pretty};
use ss_ai_runtime::{Clock, Process, ProcessOutput};
use ss_ai_test_audit::{
    initialize_from_diff_comparison, initialize_with_profile, next_batch, review_candidates,
};
use tempfile::{Builder, TempDir};

/// Creates an isolated OS-managed temporary directory for a scanner fixture.
fn fixture_dir() -> TempDir {
    Builder::new()
        .prefix("ss-ai-test-audit-scanner-")
        .tempdir()
        .unwrap()
}

/// Keeps audit initialization independent of wall time and retries.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("An isolated scanner fixture should have no lock contention")
    }
}

/// Gives each fixture a Git root distinct from the enclosing checkout.
struct FixtureGit;

impl Process for FixtureGit {
    fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
        panic!("Scanner fixtures must not launch processes")
    }

    fn isolated_git(&self, directory: &Path, arguments: &[String]) -> io::Result<ProcessOutput> {
        assert_eq!(arguments.first().map(String::as_str), Some("rev-parse"));
        let output = match arguments.get(1).map(String::as_str) {
            Some("--show-toplevel") => directory.to_str().unwrap(),
            Some("HEAD") => "0123456789abcdef0123456789abcdef01234567",
            _ => panic!("Unexpected Git query"),
        };
        Ok(ProcessOutput::new(
            true,
            output.as_bytes().to_vec(),
            Vec::new(),
        ))
    }
}

/// Reads the persisted inventory before disposable fixtures are removed.
fn scan(populate: impl FnOnce(&Path)) -> Value {
    let fixture = fixture_dir();
    let repository = fixture.path().join("repository");
    let state = fixture.path().join("state");
    write(&repository, ".git", "gitdir: ../fixture-git");
    populate(&repository);
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap()
}

/// Adds a source or evidence file to the selected repository.
fn write(repository: &Path, path: &str, source: &str) {
    let path = repository.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, source).unwrap();
}

/// Runs Git inside a disposable repository fixture.
fn git(repository: &Path, arguments: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Gives diff-scoped scanner tests exact immutable revisions.
fn git_fixture(
    populate_old: impl FnOnce(&Path),
    populate_head: impl FnOnce(&Path),
) -> (TempDir, PathBuf, String, String) {
    let fixture = fixture_dir();
    let repository = fixture.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "--quiet"]);
    git(&repository, &["config", "user.name", "Fixture"]);
    git(
        &repository,
        &["config", "user.email", "fixture@example.invalid"],
    );
    populate_old(&repository);
    git(&repository, &["add", "--all"]);
    git(&repository, &["commit", "--quiet", "-m", "old"]);
    let old = git(&repository, &["rev-parse", "HEAD"]);
    populate_head(&repository);
    git(&repository, &["add", "--all"]);
    git(&repository, &["commit", "--quiet", "-m", "head"]);
    let head = git(&repository, &["rev-parse", "HEAD"]);
    (fixture, repository, old, head)
}

#[test]
fn narrow_assertion_scope_indexes_repository_contract_evidence() {
    let fixture = fixture_dir();
    let repository = fixture.path().join("repository");
    let state = fixture.path().join("state");
    write(&repository, ".git", "gitdir: ../fixture-git");
    write(
        &repository,
        "docs/public.md",
        "# Public contract\n\n`value` returns one.\n",
    );
    write(
        &repository,
        "tests/check.rs",
        "#[test]\nfn checks_value() { assert_eq!(1, 1); }\n",
    );
    write(
        &repository,
        "unselected/check.rs",
        "#[test]\nfn outside_scope() { assert!(outside_contract()); }\n",
    );
    initialize_with_profile(
        &repository,
        &[PathBuf::from("tests")],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["scopePaths"], json!(["tests"]));
    let [test] = rows(&inventory, "tests") else {
        panic!("expected only the selected test")
    };
    assert_eq!(test["name"], "checks_value");
    let [site] = rows(&inventory, "assertions") else {
        panic!("expected only the selected assertion")
    };
    assert_eq!(site["expression"], "assert_eq!(1, 1)");
    assert!(
        rows(&inventory, "files")
            .iter()
            .any(|file| file["path"] == "docs/public.md")
    );
    let index = fs::read_to_string(state.join("search-index.jsonl")).unwrap();
    assert!(index.contains("value` returns one"));
}

#[test]
fn explicit_file_and_directory_scopes_can_include_normally_excluded_source() {
    let fixture = fixture_dir();
    let repository = fixture.path().join("repository");
    write(&repository, ".git", "gitdir: ../fixture-git");
    write(&repository, "Cargo.toml", "[workspace]");
    write(
        &repository,
        "target/selected/check.rs",
        "#[test] fn selected() { assert!(selected_contract()); }",
    );
    write(
        &repository,
        "target/neighbor.rs",
        "#[test] fn neighbor() { assert!(neighbor_contract()); }",
    );
    for (name, scope) in [
        ("default", None),
        ("directory", Some("target/selected")),
        ("excluded-root", Some("target")),
        ("file", Some("target/selected/check.rs")),
    ] {
        let state = fixture.path().join(name);
        let scopes = scope.map(PathBuf::from).into_iter().collect::<Vec<_>>();
        initialize_with_profile(
            &repository,
            &scopes,
            None,
            None,
            &state,
            &FixtureGit,
            &FixedClock,
        )
        .unwrap();
        let inventory: Value =
            from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
        let index = fs::read_to_string(state.join("search-index.jsonl")).unwrap();
        let has_selected = scope.is_some();
        assert_eq!(
            rows(&inventory, "tests")
                .iter()
                .any(|test| test["name"] == "selected"),
            has_selected
        );
        assert_eq!(
            rows(&inventory, "assertions")
                .iter()
                .any(|site| site["expression"] == "assert!(selected_contract())"),
            has_selected
        );
        assert_eq!(index.contains("target/selected/check.rs"), has_selected);
        assert_eq!(
            index.contains("target/neighbor.rs"),
            name == "excluded-root"
        );
    }
}

/// Accesses a collection in the emitted inventory by its public field name.
fn rows<'a>(inventory: &'a Value, field: &str) -> &'a [Value] {
    inventory.get(field).unwrap().as_array().unwrap()
}

/// Finds a predicate by the expression it contributes to the inventory.
fn assertion<'a>(inventory: &'a Value, expression: &str) -> &'a Value {
    rows(inventory, "assertions")
        .iter()
        .find(|row| row["expression"] == expression)
        .unwrap_or_else(|| panic!("Missing assertion: {expression}"))
}

/// Loads one initialized search index for Rustdoc role assertions.
fn search_index(state: &Path) -> Vec<Value> {
    fs::read_to_string(state.join("search-index.jsonl"))
        .unwrap()
        .lines()
        .map(|line| from_str(line).unwrap())
        .collect()
}

/// Finds the source role for an excerpt in a search index.
fn search_index_role(entries: &[Value], excerpt: &str) -> Value {
    entries
        .iter()
        .find(|entry| {
            entry["excerpt"]
                .as_str()
                .is_some_and(|text| text.contains(excerpt))
        })
        .unwrap_or_else(|| panic!("Search index is missing excerpt: {excerpt}"))["sourceRole"]
        .clone()
}

#[test]
fn links_callers_to_the_resolved_helper_not_its_terminal_name() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            "
#[cfg(test)]
mod first {
    pub(crate) fn check() { assert!(first_contract()); }

    #[test]
    fn bare() { check(); }

    #[test]
    fn shadowed() { let check = || {}; check(); }

    mod nested {
        #[test]
        fn parent() { super::check(); }
    }
}

#[cfg(test)]
mod second {
    pub(crate) fn check() { assert!(second_contract()); }
}

#[test]
fn qualified() { self::second::check(); }

#[test]
fn from_root() { crate::first::check(); }

#[test]
fn unrelated() { external_crate::check(); }
",
        );
        write(
            repository,
            "src/other.rs",
            "#[cfg(test)] fn check() { assert!(separate_file()); }",
        );
    });

    let callers = |expression| {
        rows(assertion(&inventory, expression), "callingTestIds")
            .iter()
            .map(|id| {
                rows(&inventory, "tests")
                    .iter()
                    .find(|test| test["id"] == *id)
                    .unwrap()["name"]
                    .as_str()
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        callers("assert!(first_contract())"),
        ["bare", "parent", "from_root"]
    );
    assert_eq!(callers("assert!(second_contract())"), ["qualified"]);
    assert!(callers("assert!(separate_file())").is_empty());
}

#[test]
fn resolves_unique_cross_file_imports_and_qualified_helpers_without_name_guesses() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            "
mod helpers;
mod decoy;
pub(crate) use helpers::*;

#[cfg(test)]
mod tests {
    use crate::{shared as renamed};
    #[test]
    fn imported_and_qualified() {
        renamed();
        crate::decoy::shared();
    }
    #[test]
    fn indirect_callback_remains_unresolved() {
        let callback: fn() = crate::helpers::callback_only;
        callback();
    }
}

#[cfg(test)]
mod sibling {
    fn renamed() {}
    #[test]
    fn local_name_is_not_an_import() { renamed(); }
}
",
        );
        write(
            repository,
            "src/helpers.rs",
            "
pub(crate) fn shared() { assert!(first_contract()); }
pub(crate) fn callback_only() { assert!(callback_contract()); }
",
        );
        write(
            repository,
            "src/decoy.rs",
            "
pub(crate) fn shared() { assert!(second_contract()); }
",
        );
    });
    let shared = assertion(&inventory, "assert!(first_contract())");
    assert_eq!(shared["callingTestIds"].as_array().unwrap().len(), 1);
    assert_eq!(shared["callerEvidence"][0]["kind"], "nativeImport");
    assert!(
        shared["callerEvidence"][0]["expression"]
            .as_str()
            .unwrap()
            .contains("renamed()")
    );
    let decoy = assertion(&inventory, "assert!(second_contract())");
    assert_eq!(decoy["callingTestIds"].as_array().unwrap().len(), 1);
    assert_eq!(decoy["callerEvidence"][0]["kind"], "nativeQualified");
    let unresolved = assertion(&inventory, "assert!(callback_contract())");
    assert!(unresolved["callingTestIds"].as_array().unwrap().is_empty());
    assert!(unresolved["callerEvidence"].as_array().unwrap().is_empty());
    assert_eq!(
        unresolved["unresolvedCallerCandidates"][0]["kind"],
        "unresolvedCandidate"
    );
}

#[test]
fn resolves_cross_file_root_imports_and_nested_qualified_helpers() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            "
mod calls;

pub(crate) fn root_helper() { assert!(root_contract()); }

mod nested {
    pub(crate) mod deeper {
        pub(crate) fn qualified_helper() { assert!(nested_contract()); }
    }
}
",
        );
        write(
            repository,
            "src/calls.rs",
            "
use crate::root_helper;

#[test]
fn calls_root_import() { root_helper(); }

#[test]
fn calls_root_qualification() { crate::root_helper(); }

#[test]
fn calls_nested_qualification() { crate::nested::deeper::qualified_helper(); }
",
        );
    });

    let root_evidence = assertion(&inventory, "assert!(root_contract())")["callerEvidence"]
        .as_array()
        .unwrap();
    assert_eq!(root_evidence.len(), 2);
    assert!(
        root_evidence
            .iter()
            .any(|evidence| evidence["kind"] == "nativeImport")
    );
    assert!(
        root_evidence
            .iter()
            .any(|evidence| evidence["kind"] == "nativeQualified")
    );
    assert_eq!(
        assertion(&inventory, "assert!(nested_contract())")["callerEvidence"][0]["kind"],
        "nativeQualified"
    );
}

#[test]
fn binary_only_crates_resolve_callers_without_reading_a_missing_library() {
    let inventory = scan(|repository| {
        write(
            repository,
            "Cargo.toml",
            "[package]\nname = \"binary-only\"\nversion = \"0.1.0\"\n",
        );
        write(
            repository,
            "src/main.rs",
            "
fn check() { assert!(binary_contract()); }

#[test]
fn smoke() { check(); }
",
        );
    });
    let check = assertion(&inventory, "assert!(binary_contract())");
    assert_eq!(check["callingTestIds"].as_array().unwrap().len(), 1);
}

#[test]
fn separate_binary_and_integration_crates_do_not_link_to_library_helpers() {
    let inventory = scan(|repository| {
        write(
            repository,
            "Cargo.toml",
            "[package]\nname = \"separate-targets\"\nversion = \"0.1.0\"\n",
        );
        write(
            repository,
            "src/lib.rs",
            "pub fn check() { assert!(library_contract()); }\n",
        );
        write(
            repository,
            "tests/isolation.rs",
            "
fn check() {}

#[test]
fn own_crate_root() { crate::check(); }
",
        );
        write(
            repository,
            "src/bin/tool.rs",
            "
fn check() {}

#[test]
fn own_binary_root() { crate::check(); }
",
        );
    });
    assert!(
        rows(&inventory, "assertions").is_empty(),
        "an integration test must not retain a library-only helper assertion"
    );
    assert_eq!(rows(&inventory, "tests").len(), 2);
}

#[test]
fn keeps_same_name_helpers_in_distinct_inline_modules() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            "
mod calls;

mod first {
    pub(crate) fn shared() { assert!(first_contract()); }
}

mod second {
    pub(crate) fn shared() { assert!(second_contract()); }
}
",
        );
        write(
            repository,
            "src/calls.rs",
            "
#[test]
fn first() { crate::first::shared(); }

#[test]
fn second() { crate::second::shared(); }
",
        );
    });

    for (expression, owner) in [
        ("assert!(first_contract())", "first"),
        ("assert!(second_contract())", "second"),
    ] {
        let assertion = assertion(&inventory, expression);
        assert_eq!(assertion["callingTestIds"].as_array().unwrap().len(), 1);
        let caller = assertion["callerEvidence"][0]["testId"].as_str().unwrap();
        let test = rows(&inventory, "tests")
            .iter()
            .find(|test| test["id"] == caller)
            .unwrap();
        assert_eq!(test["name"], owner);
    }
}

#[test]
fn keeps_root_and_nested_helpers_with_the_same_name_distinct() {
    let inventory = scan(|repository| {
        write(repository, "src/lib.rs", "mod calls;\nmod helpers;\n");
        write(
            repository,
            "src/helpers.rs",
            "
pub(crate) fn shared() { assert!(root_contract()); }

pub(crate) mod inner {
    pub(crate) fn shared() { assert!(nested_contract()); }
}
",
        );
        write(
            repository,
            "src/calls.rs",
            "
#[test]
fn root() { crate::helpers::shared(); }

#[test]
fn nested() { crate::helpers::inner::shared(); }
",
        );
    });

    for (expression, owner) in [
        ("assert!(root_contract())", "root"),
        ("assert!(nested_contract())", "nested"),
    ] {
        let assertion = assertion(&inventory, expression);
        assert_eq!(assertion["callingTestIds"].as_array().unwrap().len(), 1);
        let caller = assertion["callerEvidence"][0]["testId"].as_str().unwrap();
        let test = rows(&inventory, "tests")
            .iter()
            .find(|test| test["id"] == caller)
            .unwrap();
        assert_eq!(test["name"], owner);
    }
}

#[test]
fn imported_helpers_do_not_link_through_lexical_shadows() {
    let inventory = scan(|repository| {
        write(repository, "src/lib.rs", "mod helpers;\nmod calls;\n");
        write(
            repository,
            "src/helpers.rs",
            "pub(crate) fn imported() { assert!(imported_contract()); }\n",
        );
        write(
            repository,
            "src/calls.rs",
            "
use crate::helpers::imported;

#[test]
fn unshadowed_import() { imported(); }

#[test]
fn local_binding() { let imported = || {}; imported(); }

#[test]
fn parameter_binding(imported: fn()) { imported(); }

#[test]
fn closure_binding() {
    (|imported: fn()| { imported(); })(|| {});
}

#[test]
fn item_binding() {
    fn imported() {}
    imported();
}

#[test]
fn loop_binding() {
    for imported in [|| {}] { imported(); }
}

#[test]
fn if_let_binding() {
    if let Some(imported) = Some(|| {}) { imported(); }
}

#[test]
fn while_let_binding() {
    while let Some(imported) = Some(|| {}) { imported(); break; }
}

#[test]
fn unused_nested_function() {
    fn nested_unrelated() { imported(); }
    let _ = nested_unrelated;
}
",
        );
    });

    let imported = assertion(&inventory, "assert!(imported_contract())");
    assert_eq!(imported["callingTestIds"].as_array().unwrap().len(), 1);
    assert_eq!(imported["callerEvidence"].as_array().unwrap().len(), 1);
    let caller = imported["callerEvidence"][0]["testId"].as_str().unwrap();
    let test = rows(&inventory, "tests")
        .iter()
        .find(|test| test["id"] == caller)
        .unwrap();
    assert_eq!(test["name"], "unshadowed_import");
    assert!(
        imported["unresolvedCallerCandidates"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn heuristic_go_production_assertions_are_diagnostics_not_test_counts() {
    let inventory = scan(|repository| {
        write(
            repository,
            "checks_test.go",
            r#"package checks

func TestReady(t *testing.T) {
    t.Error("test-owned")
}

func production() {
    log.Error("production-only")
}
"#,
        );
    });

    assert_eq!(rows(&inventory, "tests").len(), 1);
    let assertions = rows(&inventory, "assertions");
    assert_eq!(assertions.len(), 1);
    assert!(
        assertions[0]["expression"]
            .as_str()
            .unwrap()
            .contains("t.Error")
    );
    assert!(rows(&inventory, "diagnostics").iter().any(|diagnostic| {
        diagnostic["kind"] == "unownedHeuristicAssertion" && diagnostic["line"] == 8
    }));
    let cross_check = rows(&inventory, "diagnostics")
        .iter()
        .find(|diagnostic| diagnostic["kind"] == "sourceCrossCheck")
        .unwrap();
    assert_eq!(
        cross_check["detail"],
        "Independent marker lines: 1; inventoried assertion sites: 1"
    );
}

#[test]
fn heuristic_python_multiline_signatures_keep_body_assertions() {
    let inventory = scan(|repository| {
        write(
            repository,
            "test_value.py",
            "def test_value(
    fixture_value,
):
    assert fixture_value == 1
",
        );
    });

    let [test] = rows(&inventory, "tests") else {
        panic!("expected one Python test")
    };
    assert_eq!(test["endLine"], 4);
    let [assertion] = rows(&inventory, "assertions") else {
        panic!("expected one Python assertion")
    };
    assert_eq!(assertion["line"], 4);
    assert!(
        rows(&inventory, "diagnostics")
            .iter()
            .all(|diagnostic| diagnostic["kind"] != "unownedHeuristicAssertion")
    );
}

#[test]
fn heuristic_python_ignores_unindented_comment_lines_inside_tests() {
    let inventory = scan(|repository| {
        write(
            repository,
            "test_comment.py",
            "def test_value():\n    setup = 1\n# Explains the following invariant.\n    assert setup == 1\n",
        );
    });

    let [test] = rows(&inventory, "tests") else {
        panic!("expected one Python test")
    };
    assert_eq!(test["endLine"], 4);
    let [assertion] = rows(&inventory, "assertions") else {
        panic!("expected one Python assertion")
    };
    assert_eq!(assertion["line"], 4);
}

#[test]
fn heuristic_javascript_uses_callback_body_after_options_object() {
    let inventory = scan(|repository| {
        write(
            repository,
            "options.test.js",
            "test(\n  'checks value',\n  { timeout: 1000 },\n  () => {\n    expect(value()).toBe(1)\n  }\n)\n",
        );
    });

    let [test] = rows(&inventory, "tests") else {
        panic!("expected one JavaScript test")
    };
    assert_eq!(test["endLine"], 6);
    let [assertion] = rows(&inventory, "assertions") else {
        panic!("expected one JavaScript assertion")
    };
    assert_eq!(assertion["line"], 5);
}

#[test]
fn heuristic_javascript_ignores_destructured_function_parameters() {
    let inventory = scan(|repository| {
        write(
            repository,
            "function-options.test.js",
            "test(\n  'checks value',\n  { timeout: 1000 },\n  function ({ mock = { ready: true } }) {\n    expect(mock.ready).toBe(true)\n  }\n)\n",
        );
    });

    let [test] = rows(&inventory, "tests") else {
        panic!("expected one JavaScript test")
    };
    assert_eq!(test["endLine"], 6);
    let [assertion] = rows(&inventory, "assertions") else {
        panic!("expected one JavaScript assertion")
    };
    assert_eq!(assertion["line"], 5);
}

#[test]
fn heuristic_go_braces_in_literals_and_comments_do_not_end_tests() {
    let inventory = scan(|repository| {
        write(
            repository,
            "braces_test.go",
            r#"package checks

func TestBraces(t *testing.T) {
    closing := "}"
    opening := "{"
    // }
    /* { */
    t.Error("test-owned")
}
"#,
        );
    });

    let [test] = rows(&inventory, "tests") else {
        panic!("expected one Go test")
    };
    assert_eq!(test["endLine"], 9);
    let [assertion] = rows(&inventory, "assertions") else {
        panic!("expected one Go assertion")
    };
    assert!(
        assertion["expression"]
            .as_str()
            .unwrap()
            .contains("t.Error")
    );
    assert!(
        rows(&inventory, "diagnostics")
            .iter()
            .all(|diagnostic| diagnostic["kind"] != "unownedHeuristicAssertion")
    );
    let cross_check = rows(&inventory, "diagnostics")
        .iter()
        .find(|diagnostic| diagnostic["kind"] == "sourceCrossCheck")
        .unwrap();
    assert_eq!(
        cross_check["detail"],
        "Independent marker lines: 1; inventoried assertion sites: 1"
    );
}

#[test]
fn heuristic_go_excludes_test_main_suite_hook_but_keeps_regular_test_main() {
    let inventory = scan(|repository| {
        write(
            repository,
            "main_test.go",
            "package checks\n\nfunc TestMain(m *testing.M) { os.Exit(m.Run()) }\nfunc TestMain(t *testing.T) { t.Error(\"regular test\") }\n",
        );
    });

    let [test] = rows(&inventory, "tests") else {
        panic!("expected only the regular TestMain test")
    };
    assert_eq!(test["line"], 4);
    let [assertion] = rows(&inventory, "assertions") else {
        panic!("expected only the regular TestMain assertion")
    };
    assert_eq!(assertion["line"], 4);
}

#[test]
fn heuristic_powershell_paths_and_doubled_quotes_keep_body_assertions() {
    let inventory = scan(|repository| {
        write(
            repository,
            "checks.Tests.ps1",
            r#"It 'reads a path' {
    $root = 'C:\'
    $message = "The ""path"" is ready"
    $value | Should -Be 1
}
"#,
        );
    });

    let [test] = rows(&inventory, "tests") else {
        panic!("expected one PowerShell test")
    };
    assert_eq!(test["endLine"], 5);
    let [assertion] = rows(&inventory, "assertions") else {
        panic!("expected one PowerShell assertion")
    };
    assert_eq!(assertion["line"], 4);
    assert!(
        rows(&inventory, "diagnostics")
            .iter()
            .all(|diagnostic| diagnostic["kind"] != "unownedHeuristicAssertion")
    );
}

#[test]
fn heuristic_powershell_here_strings_ignore_embedded_tests_and_assertions() {
    let inventory = scan(|repository| {
        write(
            repository,
            "checks.Tests.ps1",
            r#"It 'writes a fixture script' {
    $fixture = @'
Describe 'embedded' {
    It 'should not be inventoried' {
        $x | Should -Be 1
    }
}
'@.Replace('x', $(if ($true) { 'y' }))
    $expanded = @"
It 'also embedded' {
    $y | Should -BeTrue
}
"@
    $fixture | Should -Not -BeNullOrEmpty
}
"#,
        );
    });

    let [test] = rows(&inventory, "tests") else {
        panic!("expected only the outer PowerShell test: {inventory:#}")
    };
    assert_eq!(test["line"], 1);
    assert_eq!(test["endLine"], 15);
    let [assertion] = rows(&inventory, "assertions") else {
        panic!("expected only the outer PowerShell assertion: {inventory:#}")
    };
    assert_eq!(assertion["line"], 14);
    assert!(
        rows(&inventory, "diagnostics")
            .iter()
            .all(|diagnostic| diagnostic["kind"] != "unownedHeuristicAssertion")
    );
    let cross_check = rows(&inventory, "diagnostics")
        .iter()
        .find(|diagnostic| diagnostic["kind"] == "sourceCrossCheck")
        .unwrap();
    assert_eq!(
        cross_check["detail"],
        "Independent marker lines: 1; inventoried assertion sites: 1"
    );
}

#[test]
fn compile_checks_require_the_matching_bounded_function() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            "
mod bounded { pub(crate) fn check<T: Copy>() {} }
mod unbounded { pub(crate) fn check<T>() {} }
mod ambiguous {
    #[cfg(unix)] pub(crate) fn check<T: Copy>() {}
    #[cfg(not(unix))] pub(crate) fn check<T>() {}
}

#[test]
fn instantiate() {
    bounded::check::<u8>();
    unbounded::check::<u8>();
    ambiguous::check::<u8>();
    external_crate::check::<u8>();
    fn check<T: Copy>() {}
    check::<u8>();
}
",
        );
    });

    let sites = rows(&inventory, "assertions");
    assert_eq!(sites.len(), 2);
    for expression in ["bounded::check::<u8>()", "check::<u8>()"] {
        assert_eq!(
            assertion(&inventory, expression)["kind"],
            "compileTimeAssertion"
        );
    }
}

#[test]
fn cfg_diagnostics_follow_ast_owners_and_keep_same_line_sites_distinct() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            r#"
#[cfg(test)]
#[cfg(feature = "outer")]
mod nested {
    #[cfg(unix)]
    fn check() {
        #[cfg(debug_assertions)] static_assertions::const_assert!(a()); static_assertions::const_assert!(b());
    }
}

#[cfg(test)]
mod tests {
    fn check<T: Copy>() {}
    #[cfg(debug_assertions)]
    #[cfg_attr(coverage_nightly, coverage(off))]
    #[test]
    fn gated_runtime_assertion() {
        assert!(runtime_value());
    }
    #[test]
    fn compile() {
        #[cfg_attr(unix, cfg(debug_assertions))]
        check::<u8>();
        static_assertions::const_assert!(ungated());
    }
}
"#,
        );
    });
    let conditional = rows(&inventory, "diagnostics")
        .iter()
        .filter(|row| row["kind"] == "conditionalAssertion")
        .collect::<Vec<_>>();
    for (expression, gates) in [
        (
            "static_assertions::const_assert!(a())",
            r#"#[cfg(feature = "outer")] #[cfg(unix)] #[cfg(debug_assertions)]"#,
        ),
        (
            "static_assertions::const_assert!(b())",
            r#"#[cfg(feature = "outer")] #[cfg(unix)]"#,
        ),
        ("check::<u8>()", "#[cfg_attr(unix, cfg(debug_assertions))]"),
        ("assert!(runtime_value())", "#[cfg(debug_assertions)]"),
    ] {
        let site = assertion(&inventory, expression);
        let id = site["id"].as_str().unwrap();
        let expected = format!("Assertion '{id}' is conditional on {gates}");
        assert!(
            conditional
                .iter()
                .any(|row| row["line"] == site["line"] && row["detail"] == expected),
            "{expected}"
        );
    }
    assert_eq!(conditional.len(), 4);
    assert!(!conditional.iter().any(|row| {
        row["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("coverage(off)"))
    }));
}

#[test]
fn detects_static_assertion_families_and_evaluated_const_blocks() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            "
#[cfg(test)]
mod compile_checks {
static_assertions::const_assert!(true);
static_assertions::const_assert_eq!(1, 1);
static_assertions::const_assert_ne!(1, 2);
static_assertions::assert_type_eq_all!(u8, u8);
static_assertions::assert_eq_size!(u8, i8);
const _: () = { assert!(true); };
struct Value;
impl Value { const CHECK: () = assert!(1 < 2); }
}

#[test]
fn inline_const() {
    let _ = const { assert!(2 < 3); };
    assert!(runtime());
}
",
        );
    });
    for expression in [
        "static_assertions::const_assert!(true)",
        "static_assertions::const_assert_eq!(1, 1)",
        "static_assertions::const_assert_ne!(1, 2)",
        "static_assertions::assert_type_eq_all!(u8, u8)",
        "static_assertions::assert_eq_size!(u8, i8)",
        "assert!(true)",
        "assert!(1 < 2)",
        "assert!(2 < 3)",
    ] {
        assert_eq!(
            assertion(&inventory, expression)["kind"],
            "compileTimeAssertion"
        );
    }
    assert_eq!(
        assertion(&inventory, "assert!(runtime())")["kind"],
        "assertion"
    );
}

#[test]
fn production_compile_time_guards_do_not_enter_test_inventory() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            "
const _: () = assert!(
    std::mem::align_of::<u64>() <= std::mem::align_of::<usize>()
);
static_assertions::assert_eq_size!(u64, usize);

#[cfg(test)]
mod tests {
    const _: () = assert!(std::mem::align_of::<u64>() > 0);
    static_assertions::assert_type_eq_all!(usize, usize);
}
",
        );
        write(
            repository,
            "tests/abi.rs",
            "const _: () = assert!(std::mem::size_of::<usize>() > 0);\n",
        );
    });
    let sites = rows(&inventory, "assertions");
    assert_eq!(sites.len(), 3, "{inventory:#}");
    assert!(
        sites
            .iter()
            .all(|site| site["kind"] == "compileTimeAssertion")
    );
    assert!(
        sites
            .iter()
            .all(|site| { site["path"] == "tests/abi.rs" || site["line"].as_u64().unwrap() > 3 })
    );
    let tests = rows(&inventory, "tests");
    assert_eq!(tests.len(), 3);
}

#[test]
fn mock_argument_and_cardinality_constraints_are_assertion_sites() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            "
#[test]
fn mocks() {
    bindings.expect_constrained()
        .withf(|groups| groups.len() == 1 && groups[0] == 2)
        .return_const(());
    bindings.expect_counted()
        .times(2)
        .return_const(());
    bindings.expect_unconstrained()
        .return_const(());
    bindings.expect_sequence()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|group| *group == 0)
        .return_const(());
}
",
        );
    });
    let sites = rows(&inventory, "assertions");
    assert_eq!(sites.len(), 4, "{inventory:#}");
    let kinds = sites
        .iter()
        .map(|site| site["kind"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        kinds,
        BTreeSet::from(["mockArgumentCheck", "mockCallCount"])
    );
    assert!(sites.iter().all(|site| {
        site["expression"]
            .as_str()
            .is_some_and(|expression| !expression.contains("return_const"))
    }));
    let mock_cross_check = rows(&inventory, "diagnostics")
        .iter()
        .find(|diagnostic| diagnostic["kind"] == "mockPredicateCrossCheck")
        .unwrap();
    assert!(
        mock_cross_check["detail"]
            .as_str()
            .unwrap()
            .contains("2 argument matchers, 2 call counts")
    );
    assert!(
        mock_cross_check["detail"]
            .as_str()
            .unwrap()
            .ends_with("inventoried mock predicates: 2 argument matchers, 2 call counts")
    );
    assert_eq!(rows(&inventory, "tests").len(), 1);
}

#[test]
fn mock_cross_check_ignores_strings_and_comments() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/strings_only.rs",
            r##"
fn scanner_patterns() -> usize {
    let literal = ".withf(.times(";
    let raw = r#"bindings.expect_x().withf(|v| *v == 1).times(1)"#;
    // bindings.expect_y().withf(|_| true).times(2)
    /* bindings.expect_z().withf(|_| true).times(3) */
    literal.len() + raw.len()
}
"##,
        );
        write(
            repository,
            "src/real_and_strings.rs",
            r#"
#[test]
fn mocks_with_char_and_string_literals() {
    let quote = '"';
    let ignored = "bindings.expect_fake().withf(|_| true).times(9)";
    let _ = (quote, ignored);
    bindings.expect_real()
        .withf(|v| *v == ".times(")
        .times(1)
        .return_const(());
}
"#,
        );
    });

    assert!(
        rows(&inventory, "diagnostics").iter().all(|diagnostic| {
            !(diagnostic["kind"] == "mockPredicateCrossCheck"
                && diagnostic["path"] == "src/strings_only.rs")
        }),
        "string-only occurrences must not emit mockPredicateCrossCheck: {inventory:#}"
    );
    let mock_cross_check = rows(&inventory, "diagnostics")
        .iter()
        .find(|diagnostic| {
            diagnostic["kind"] == "mockPredicateCrossCheck"
                && diagnostic["path"] == "src/real_and_strings.rs"
        })
        .unwrap();
    assert_eq!(
        mock_cross_check["detail"],
        "Independent mock markers: 1 argument matchers, 1 call counts; structured inventory supplies exact mock predicate spans before classification; inventoried mock predicates: 1 argument matchers, 1 call counts"
    );
}

#[test]
fn retains_expect_candidates_without_evidence_of_fixture_access() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            r#"
#[test]
fn fixture_and_api_access() {
    let reader = api();
    let mut buffer = [];
    reader.read(&mut buffer).expect("API read");
    reader.read().expect("zero-argument API read");
    reader.as_ref().expect("API reference");
    reader.join().expect("API join");
    unsafe { reader.as_ref() }.expect("ambiguous unsafe access");

    let lock = std::sync::RwLock::new(0);
    lock.read().expect("fixture lock");
    let hook = &std::sync::Mutex::new(None);
    hook.lock().expect("fixture hook lock");
    let worker = std::thread::spawn(|| {});
    worker.join().expect("fixture thread");
    unsafe { (&raw const buffer).as_ref() }.expect("fixture pointer");
    unsafe { storage.inner.get().as_ref() }.expect("fixture unsafe cell");
}
"#,
        );
    });
    let sites = rows(&inventory, "assertions");
    assert_eq!(sites.len(), 5);
    for expression in [
        r#"reader.read(&mut buffer).expect("API read")"#,
        r#"reader.read().expect("zero-argument API read")"#,
        r#"reader.as_ref().expect("API reference")"#,
        r#"reader.join().expect("API join")"#,
        r#"unsafe { reader.as_ref() }.expect("ambiguous unsafe access")"#,
    ] {
        assert_eq!(
            assertion(&inventory, expression)["kind"],
            "fallibleValueCheck"
        );
    }
}

#[test]
fn discarded_result_errors_are_predicates_without_double_counting_nested_checks() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            r#"
//! ```rust
//! parse("ignored").unwrap_err();
//! println!("display only");
//! ```

#[test]
fn invalid_inputs() {
    parse("a").unwrap_err();
    parse("b").expect_err("invalid b");
    let error = parse("c").unwrap_err();
    assert_eq!(error, expected_error());
    let block_error = { parse("tail").unwrap_err() };
    assert_eq!(block_error, expected_error());
    assert!(parse("d").unwrap_err().is_invalid());
}
"#,
        );
    });
    let sites = rows(&inventory, "assertions");
    assert_eq!(
        sites
            .iter()
            .filter(|site| site["kind"] == "fallibleErrorCheck")
            .count(),
        2,
        "{inventory:#}"
    );
    assert_eq!(
        sites
            .iter()
            .filter(|site| site["kind"] == "assertion")
            .count(),
        3
    );
    assert!(sites.iter().any(|site| {
        site["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains(r#"expect_err("invalid b")"#))
    }));
    assert!(!sites.iter().any(|site| {
        site["kind"] == "fallibleErrorCheck"
            && site["expression"].as_str().is_some_and(|expression| {
                expression.contains("parse(\"c\")") || expression.contains("parse(\"tail\")")
            })
    }));
    assert!(!sites.iter().any(|site| {
        site["kind"] == "fallibleErrorCheck"
            && site["expression"]
                .as_str()
                .is_some_and(|expression| expression.contains("parse(\"d\")"))
    }));
    assert!(!sites.iter().any(|site| {
        site["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("parse(\"ignored\")"))
    }));
}

#[test]
fn named_rejections_are_predicates_when_the_next_statement_only_drops_the_error() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            r#"
#[test]
fn invalid_inputs() {
    let first = parse("a").unwrap_err();
    drop(first);
    let second = parse("b").expect_err("invalid b");
    std::mem::drop(second);
    let observed = parse("c").unwrap_err();
    assert_eq!(observed, expected_error());
    let displayed = parse("d").unwrap_err();
    println!("{displayed}");
}
"#,
        );
    });
    let sites = rows(&inventory, "assertions");
    let rejected = sites
        .iter()
        .filter(|site| site["kind"] == "fallibleErrorCheck")
        .collect::<Vec<_>>();
    assert_eq!(rejected.len(), 2, "{inventory:#}");
    assert!(rejected.iter().any(|site| {
        site["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("parse(\"a\").unwrap_err()"))
    }));
    assert!(rejected.iter().any(|site| {
        site["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("parse(\"b\").expect_err"))
    }));
    assert!(!rejected.iter().any(|site| {
        site["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("parse(\"c\")"))
    }));
    assert!(!rejected.iter().any(|site| {
        site["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("parse(\"d\")"))
    }));
}

#[test]
fn typed_mutex_parameters_and_unsafe_cell_getters_are_fixture_access() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            r#"
use std::sync::{Arc, RwLock};
use rand::prelude::*;

#[cfg(test)]
fn release_hook(
    hook: &std::sync::Mutex<Option<Box<dyn Fn()>>>,
    storage: &Storage,
) {
    hook.lock().expect("fixture hook mutex");
    let _event = unsafe { storage.inner.get().as_ref() }
        .expect("fixture unsafe cell");
    api_value().expect("genuine API result");
}

pub(crate) struct FixtureHolder {
    receiver: Option<Box<i32>>,
    #[cfg(test)]
    override_value: RwLock<Option<i32>>,
}

#[cfg(test)]
impl FixtureHolder {
    fn new(receiver: Box<i32>) -> Self {
        Self {
            receiver: Some(receiver),
            override_value: RwLock::new(None),
        }
    }

    fn access(&mut self) {
        self.receiver
            .as_mut()
            .expect("fixture receiver borrow");
        self.receiver
            .take()
            .expect("fixture receiver extraction");
    }

    #[cfg(test)]
    fn set_override(&self, value: i32) {
        *self
            .override_value
            .write()
            .expect("override_value lock should never be poisoned") = Some(value);
    }
}
"#,
        );
    });
    let sites = rows(&inventory, "assertions");
    assert_eq!(sites.len(), 1);
    assert_eq!(
        sites[0]["expression"],
        r#"api_value().expect("genuine API result")"#
    );
    assert_eq!(rows(&inventory, "corrections").len(), 5, "{inventory:#}");
    assert!(rows(&inventory, "corrections").iter().any(|correction| {
        correction["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("\n            .write()"))
    }));
}

#[test]
fn excludes_pop_expect_only_after_a_positive_nonempty_witness() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            r#"
#[test]
fn extractions() {
    let mut unknown = values();
    unknown.pop().expect("pop is the first presence check");

    let mut known = values();
    assert_eq!(known.len(), 1);
    known.pop().expect("presence was already checked");
}
"#,
        );
    });
    let sites = rows(&inventory, "assertions");
    assert_eq!(
        sites
            .iter()
            .filter(|site| site["kind"] == "fallibleValueCheck")
            .count(),
        1
    );
    assert!(sites.iter().any(|site| {
        site["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("first presence check"))
    }));
    assert_eq!(
        rows(&inventory, "corrections")
            .iter()
            .filter(|correction| correction["expression"]
                .as_str()
                .is_some_and(|expression| expression.contains("presence was already checked")))
            .count(),
        1
    );
}

#[test]
fn excludes_some_backed_fixture_holders_but_retains_api_checks_inside_callbacks() {
    let source = r#"
#[test]
fn first_callback() {
    let receiver_holder: Rc<RefCell<Option<Pin<Box<_>>>>> =
        Rc::new(RefCell::new(Some(Box::pin(receiver))));
    let receiver_for_waker = Rc::clone(&receiver_holder);
    let observed = Rc::new(RefCell::new(None));
    run(move || {
        let mut holder = receiver_for_waker.borrow_mut();
        holder.as_mut().expect("receiver still held");
        api_value().expect("real API result in callback");
        *observed.borrow_mut() = Some(api_result());
    });
    let mut holder = receiver_holder.borrow_mut();
    holder.as_mut().expect("receiver still held");
}

#[test]
fn second_callback() {
    let receiver_holder: Rc<RefCell<Option<Pin<Box<_>>>>> =
        Rc::new(RefCell::new(Some(Box::pin(receiver))));
    let receiver_for_waker = Rc::clone(&receiver_holder);
    let observed = Rc::new(RefCell::new(None));
    run(move || {
        let mut holder = receiver_for_waker.borrow_mut();
        holder.as_mut().expect("receiver still held");
        let actual = observed.borrow_mut().take();
        actual.expect("real observed API result");
    });
    let mut holder = receiver_holder.borrow_mut();
    holder.as_mut().expect("receiver still held");
}

#[test]
fn sync_callback() {
    let receiver_holder: Arc<Mutex<Option<Pin<Box<_>>>>> =
        Arc::new(Mutex::new(Some(Box::pin(receiver))));
    let receiver_for_waker = Arc::clone(&receiver_holder);
    run(move || {
        let mut holder = receiver_for_waker
            .lock()
            .expect("receiver mutex is not poisoned");
        holder.as_mut().expect("receiver still held");
    });
    let mut holder = receiver_holder.lock().expect("receiver mutex is not poisoned");
    holder.as_mut().expect("receiver still held");
}
"#;
    let inventory = scan(|repository| {
        write(repository, "src/lib.rs", source);
    });
    // Opaque holder constructors preserve source order and candidate text while
    // disabling fixture recognition, exposing every pre-exclusion ID for an
    // expression-by-expression stability comparison.
    let unfiltered_source = source
        .replace(
            "Rc::new(RefCell::new(Some(Box::pin(receiver))))",
            "unknown_holder()",
        )
        .replace(
            "Arc::new(Mutex::new(Some(Box::pin(receiver))))",
            "unknown_holder()",
        );
    let unfiltered = scan(|repository| {
        write(repository, "src/lib.rs", &unfiltered_source);
    });
    let sites = rows(&inventory, "assertions");
    let unfiltered_sites = rows(&unfiltered, "assertions");
    assert_eq!(sites.len(), 2);
    let corrections = rows(&inventory, "corrections");
    assert_eq!(corrections.len(), 8);
    assert!(corrections.iter().all(|correction| {
        correction["expression"].as_str().is_some_and(|expression| {
            expression.contains("receiver still held")
                || expression.contains("receiver mutex is not poisoned")
        })
    }));
    assert_eq!(
        rows(&inventory, "diagnostics")
            .iter()
            .filter(|diagnostic| diagnostic["kind"] == "fixtureAccessExcluded")
            .count(),
        8
    );
    assert!(
        sites
            .iter()
            .all(|site| site["kind"] == "fallibleValueCheck")
    );
    assert!(sites.iter().any(|site| {
        site["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("real API result in callback"))
    }));
    assert!(sites.iter().any(|site| {
        site["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("real observed API result"))
    }));
    assert_eq!(unfiltered_sites.len(), 10);
    for site in sites {
        let expression = site["expression"].as_str().unwrap();
        let original = unfiltered_sites
            .iter()
            .find(|candidate| candidate["expression"] == expression)
            .unwrap();
        assert_eq!(
            site["id"], original["id"],
            "fixture exclusion changed the source-site identity for {expression}"
        );
    }
}

#[test]
fn initialization_can_correct_an_exact_ambiguous_fixture_candidate() {
    let fixture = fixture_dir();
    let repository = fixture.path().join("repository");
    let state = fixture.path().join("state");
    let correction = fixture.path().join("correction.json");
    write(&repository, ".git", "gitdir: ../fixture-git");
    write(
        &repository,
        "tests/correction.rs",
        "#[test]\nfn checks() {\n    let value = callback_result;\n    value.expect(\"fixture placeholder\");\n}\n",
    );
    fs::write(
        &correction,
        to_vec_pretty(&json!({
            "corrections": [{
                "path": "tests/correction.rs",
                "line": 4,
                "endLine": 4,
                "expression": "value.expect(\"fixture placeholder\")",
                "candidateRole": "fixtureSetup",
                "reason": "The value is inserted by a test callback and its presence does not check the audited API."
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    initialize_with_profile(
        &repository,
        &[],
        Some(&correction),
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["schemaVersion"], 16);
    assert!(rows(&inventory, "assertions").is_empty());
    let [correction] = rows(&inventory, "corrections") else {
        panic!("expected one exact inventory correction")
    };
    assert_eq!(correction["assertionId"], "A000001");
    assert_eq!(correction["path"], "tests/correction.rs");
    assert_eq!(correction["candidateRole"], "fixtureSetup");
    assert_eq!(correction["candidateDisposition"], "excluded");
    assert_eq!(
        correction["reason"],
        "The value is inserted by a test callback and its presence does not check the audited API."
    );
    assert!(rows(&inventory, "diagnostics").iter().any(|diagnostic| {
        diagnostic["kind"] == "inventoryCorrection"
            && diagnostic["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("A000001"))
    }));

    let invalid = fixture.path().join("invalid-correction.json");
    let invalid_state = fixture.path().join("invalid-state");
    fs::write(
        &invalid,
        to_vec_pretty(&json!({
            "corrections": [{
                "path": "tests/correction.rs",
                "line": 4,
                "endLine": 4,
                "expression": "value.expect(\"different expression\")",
                "candidateRole": "fixtureSetup",
                "reason": "This must not match another source predicate."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let _error = initialize_with_profile(
        &repository,
        &[],
        Some(&invalid),
        None,
        &invalid_state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap_err();
}

#[test]
fn corrections_preserve_injected_fault_roles_without_excluding_observation_panics() {
    let fixture = fixture_dir();
    let repository = fixture.path().join("repository");
    let state = fixture.path().join("state");
    let correction = fixture.path().join("correction.json");
    write(&repository, ".git", "gitdir: ../fixture-git");
    write(
        &repository,
        "tests/fault.rs",
        r#"#[test]
fn observes_fault() {
    let result = std::panic::catch_unwind(|| panic!("injected fault"));
    assert!(result.is_err());
}

#[test]
fn rejects_unexpected_branch() {
    panic!("unexpected branch");
}
"#,
    );
    fs::write(
        &correction,
        to_vec_pretty(&json!({
            "corrections": [{
                "path": "tests/fault.rs",
                "line": 3,
                "endLine": 3,
                "expression": "panic!(\"injected fault\")",
                "candidateRole": "faultInjection",
                "reason": "This panic supplies a fault consumed by the later catch_unwind observation."
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    initialize_with_profile(
        &repository,
        &[],
        Some(&correction),
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    let assertions = rows(&inventory, "assertions");
    assert!(
        assertions
            .iter()
            .any(|assertion| { assertion["expression"] == "assert!(result.is_err())" })
    );
    assert!(
        assertions
            .iter()
            .any(|assertion| { assertion["expression"] == "panic!(\"unexpected branch\")" })
    );
    let [correction] = rows(&inventory, "corrections") else {
        panic!("expected one fault-injection correction")
    };
    assert_eq!(correction["candidateRole"], "faultInjection");
    assert_eq!(correction["candidateDisposition"], "excluded");
}

#[test]
fn trait_callback_assertions_are_flagged_for_disposition_without_exclusion() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            r#"
#[cfg(test)]
mod tests {
    #[derive(Debug)]
    struct Fault;

    impl Clone for Fault {
        fn clone(&self) -> Self {
            assert!(false, "inject clone failure");
            Fault
        }
    }

    #[test]
    fn observes_recovery() {
        let fault = Fault;
        let result = std::panic::catch_unwind(|| fault.clone());
        result.unwrap_err();
    }
}
"#,
        );
    });
    let injection = assertion(&inventory, r#"assert!(false, "inject clone failure")"#);
    assert_eq!(injection["testTraitCallback"], true);
    assert_eq!(
        assertion(&inventory, "result.unwrap_err()")["kind"],
        "fallibleErrorCheck"
    );
    assert!(rows(&inventory, "corrections").is_empty());
}

#[test]
fn source_identity_is_independent_of_checkout_root() {
    let mut identities = Vec::new();
    for _ in 0..2 {
        let fixture = fixture_dir();
        let repository = fixture.path().join("repository");
        let state = fixture.path().join("state");
        write(&repository, ".git", "gitdir: ../fixture-git");
        write(
            &repository,
            "src/lib.rs",
            "/// A stable promise.\npub fn value() -> i32 { 1 }\n",
        );
        initialize_with_profile(
            &repository,
            &[],
            None,
            None,
            &state,
            &FixtureGit,
            &FixedClock,
        )
        .unwrap();
        let state: Value = from_slice(&fs::read(state.join("audit-state.json")).unwrap()).unwrap();
        identities.push((
            state["snapshotSha256"].as_str().unwrap().to_owned(),
            state["contentSha256"].as_str().unwrap().to_owned(),
            state["indexSha256"].as_str().unwrap().to_owned(),
        ));
    }
    assert_ne!(identities[0].0, identities[1].0);
    assert_eq!(identities[0].1, identities[1].1);
    assert_eq!(identities[0].2, identities[1].2);
}

#[test]
fn rustdoc_examples_remain_evidence_without_entering_test_inventory() {
    let fixture = fixture_dir();
    let repository = fixture.path().join("repository");
    let state = fixture.path().join("state");
    write(&repository, ".git", "gitdir: ../fixture-git");
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        r#"
/// Returns the documented value.
///
/// ```
/// assert_eq!(documented(), 1);
/// ```
pub fn documented() -> u32 {
    1
}

/// ```ignore
/// assert!(ignored_example());
/// ```
///
/// ```should_panic
/// panic!("example");
/// ```
///
/// ```no_run
/// value().expect("example");
/// ```
pub fn examples() {}

#[cfg(test)]
mod tests {
    #[test]
    fn actual_test() {
        assert!(true);
    }
}
"#,
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(rows(&inventory, "tests").len(), 1);
    assert_eq!(rows(&inventory, "assertions").len(), 1);
    assert_eq!(
        assertion(&inventory, "assert!(true)"),
        &rows(&inventory, "assertions")[0]
    );
    let cross_check = rows(&inventory, "diagnostics")
        .iter()
        .find(|diagnostic| diagnostic["kind"] == "sourceCrossCheck")
        .unwrap();
    assert_eq!(
        cross_check["detail"],
        "Independent marker lines: 1; inventoried assertion sites: 1"
    );
    let documentation = search_index(&state);
    assert!(documentation.iter().any(|entry| {
        entry["sourceRole"] == "rustPublicExample"
            && entry["excerpt"]
                .as_str()
                .is_some_and(|excerpt| excerpt.contains("assert_eq!(documented(), 1)"))
    }));
    assert!(documentation.iter().any(|entry| {
        entry["sourceRole"] == "rustPublicExample"
            && entry["excerpt"]
                .as_str()
                .is_some_and(|excerpt| excerpt.contains("ignored_example()"))
    }));
}

#[test]
fn malformed_rustdoc_example_is_documentation_not_a_scan_failure() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            "//! ```rust\n//! assert!(unparseable()); let =\n//! ```\nfn broken( {\n",
        );
    });
    assert!(rows(&inventory, "tests").is_empty());
    assert!(rows(&inventory, "assertions").is_empty());
    assert!(
        rows(&inventory, "diagnostics")
            .iter()
            .any(|row| row["kind"] == "rustParseFallback")
    );
    assert!(rows(&inventory, "diagnostics").iter().all(|row| {
        row["kind"] != "rustdocParseLimitation" && row["kind"] != "unterminatedDoctest"
    }));
}

#[test]
fn rustdoc_index_distinguishes_public_and_private_item_authority() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(&repository).unwrap();
    fs::create_dir_all(repository.join("src")).unwrap();
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        "/// Public operation contract.\npub fn public_operation() {}\n\n/// Private implementation note.\nfn private_helper() {}\n",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    assert!(entries.iter().any(|entry| {
        entry["sourceRole"] == "rustPublicItemDoc"
            && entry["excerpt"]
                .as_str()
                .is_some_and(|excerpt| excerpt.contains("Public operation contract"))
    }));
    assert!(entries.iter().any(|entry| {
        entry["sourceRole"] == "rustItemDoc"
            && entry["excerpt"]
                .as_str()
                .is_some_and(|excerpt| excerpt.contains("Private implementation note"))
    }));
}

#[test]
fn rustdoc_keeps_test_only_public_declarations_out_of_external_roles() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        "/// Ordinary public contract.\npub fn ordinary() {}\n\n#[cfg(test)]\n/// Direct test-only contract.\npub fn direct_test_only() {}\n\n#[cfg(test)]\npub mod test_only {\n    //! Test-only module contract.\n\n    /// Inherited test-only contract.\n    pub fn inherited() {}\n}\n\n#[cfg(test)]\npub mod external_test_only;\n",
    );
    write(
        &repository,
        "src/external_test_only.rs",
        "//! Out-of-line test-only contract.\n\n/// Out-of-line test-only item.\npub fn value() {}\n",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    let role = |text: &str| search_index_role(&entries, text);
    assert_eq!(role("Ordinary public contract."), "rustPublicItemDoc");
    assert_eq!(role("Direct test-only contract."), "rustItemDoc");
    assert_eq!(role("Test-only module contract."), "rustPrivateModuleDoc");
    assert_eq!(role("Inherited test-only contract."), "rustItemDoc");
    assert_eq!(
        role("Out-of-line test-only contract."),
        "rustReachabilityUnresolvedDoc"
    );
    assert_eq!(role("Out-of-line test-only item."), "rustItemDoc");
}

#[test]
fn rustdoc_reachability_respects_modules_attributes_and_public_impls() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(&repository).unwrap();
    fs::create_dir_all(repository.join("src")).unwrap();
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        "//! Root API promise.\npub struct Public;\n\nimpl Public {\n    /// Public method promise.\n    #[must_use]\n    pub fn method(&self) -> bool { true }\n}\n\nmod private {\n    //! Private module promise.\n\n    /// Private nested public-looking item.\n    pub fn hidden() {}\n}\n\npub mod visible {\n    //! Visible module promise.\n\n    /// Visible function promise.\n    pub fn shown() {}\n}\n",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    let role = |excerpt: &str| search_index_role(&entries, excerpt);
    assert_eq!(role("Root API promise."), "rustModuleDoc");
    assert_eq!(role("Public method promise."), "rustPublicItemDoc");
    assert_eq!(role("Private module promise."), "rustPrivateModuleDoc");
    assert_eq!(role("Private nested public-looking item."), "rustItemDoc");
    assert_eq!(role("Visible module promise."), "rustModuleDoc");
    assert_eq!(role("Visible function promise."), "rustPublicItemDoc");
}

#[test]
fn rustdoc_out_of_line_and_reexport_reachability_is_conservative() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        "mod hidden;\npub mod visible;\n\nmod reexported {\n    /// Re-exported public type.\n    pub struct Public;\n}\npub use reexported::Public;\n",
    );
    write(
        &repository,
        "src/hidden.rs",
        "//! Private out-of-line module.\n\n/// Hidden item.\npub fn hidden() {}\n",
    );
    write(
        &repository,
        "src/visible.rs",
        "//! Public out-of-line module.\n\n/// Visible item.\npub fn visible() {}\n",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    let role = |text: &str| search_index_role(&entries, text);
    assert_eq!(
        role("Private out-of-line module."),
        "rustReachabilityUnresolvedDoc"
    );
    assert_eq!(role("Hidden item."), "rustItemDoc");
    assert_eq!(role("Public out-of-line module."), "rustModuleDoc");
    assert_eq!(role("Visible item."), "rustPublicItemDoc");
    assert_eq!(role("Re-exported public type."), "rustPublicItemDoc");
}

#[test]
fn rustdoc_nested_paths_and_fixture_roots_stay_conservative() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src/outer")).unwrap();
    fs::create_dir_all(repository.join("src")).unwrap();
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        "pub mod outer;\n\nmod hidden {\n    mod implementation { pub struct Nested; }\n    pub use implementation::Nested;\n}\n",
    );
    write(&repository, "src/outer.rs", "pub mod inner;\n");
    write(
        &repository,
        "src/outer/inner.rs",
        "//! Nested public module.\n\n/// Nested public function.\npub fn value() {}\n",
    );
    write(
        &repository,
        "src/inner.rs",
        "//! Unrelated source file.\n\n/// Unrelated function.\npub fn other() {}\n",
    );
    fs::create_dir_all(repository.join("tests/fixture")).unwrap();
    write(
        &repository,
        "tests/fixture/lib.rs",
        "//! Fixture root docs.\npub fn fixture() {}\n",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    let role = |text: &str| search_index_role(&entries, text);
    assert_eq!(role("Nested public module."), "rustModuleDoc");
    assert_eq!(role("Nested public function."), "rustPublicItemDoc");
    assert_eq!(
        role("Unrelated source file."),
        "rustReachabilityUnresolvedDoc"
    );
    assert_eq!(role("Fixture root docs."), "rustReachabilityUnresolvedDoc");
}

#[test]
fn rustdoc_nested_crate_like_files_and_path_modules_stay_unresolved() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src/test_data")).unwrap();
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        "#[path = \"actual.rs\"]\npub mod api;\n#[cfg_attr(all(), path = \"conditional.rs\")]\npub mod conditional;\n#[cfg_attr(feature = \"paths\", allow(dead_code))]\npub mod ordinary;\n#[cfg_attr(all(), cfg_attr(all(), path = \"nested.rs\"))]\npub mod nested;\n",
    );
    write(
        &repository,
        "src/api.rs",
        "//! Wrong default-path module.\n",
    );
    write(
        &repository,
        "src/actual.rs",
        "//! Actual overridden module.\n",
    );
    write(
        &repository,
        "src/conditional.rs",
        "//! Conditional overridden module.\n",
    );
    write(
        &repository,
        "src/conditional/mod.rs",
        "//! Wrong conditional default module.\n",
    );
    write(
        &repository,
        "src/ordinary.rs",
        "//! Ordinary cfg_attr module.\n",
    );
    write(
        &repository,
        "src/nested.rs",
        "//! Nested cfg_attr overridden module.\n",
    );
    write(
        &repository,
        "src/nested/mod.rs",
        "//! Wrong nested cfg_attr default module.\n",
    );
    write(
        &repository,
        "src/test_data/lib.rs",
        "//! Nested test-data crate-like root.\n",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    for text in [
        "Wrong default-path module.",
        "Actual overridden module.",
        "Conditional overridden module.",
        "Wrong conditional default module.",
        "Nested cfg_attr overridden module.",
        "Wrong nested cfg_attr default module.",
        "Nested test-data crate-like root.",
    ] {
        assert_eq!(
            entries
                .iter()
                .find(|entry| entry["excerpt"]
                    .as_str()
                    .is_some_and(|excerpt| excerpt.contains(text)))
                .unwrap()["sourceRole"],
            "rustReachabilityUnresolvedDoc",
            "{text}"
        );
    }
    assert_eq!(
        search_index_role(&entries, "Ordinary cfg_attr module."),
        "rustModuleDoc"
    );
}

#[test]
fn rustdoc_marks_public_fields_and_variants_but_not_qualified_private_methods() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        "pub struct Public {\n    /// Public field contract.\n    pub value: usize,\n}\n\npub enum Kind {\n    /// Public variant contract.\n    Ready,\n}\n\nmod private {\n    pub struct Public;\n}\n\nimpl Public {\n    /// Public method contract.\n    pub fn method(&self) {}\n}\n\nimpl private::Public {\n    /// Private qualified method.\n    pub fn method(&self) {}\n}\n",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    let role = |text: &str| search_index_role(&entries, text);
    assert_eq!(role("Public field contract."), "rustPublicItemDoc");
    assert_eq!(role("Public variant contract."), "rustPublicItemDoc");
    assert_eq!(role("Public method contract."), "rustPublicItemDoc");
    assert_eq!(role("Private qualified method."), "rustItemDoc");
}

#[test]
fn rustdoc_requires_proven_library_targets_and_reexports() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"custom\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"api.rs\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        "//! Unused conventional library.\n\n/// Unused public item.\npub fn unused() {}\n",
    );
    write(
        &repository,
        "src/main.rs",
        "//! Binary root.\n\n/// Binary item.\npub fn binary() {}\n",
    );
    write(
        &repository,
        "api.rs",
        "//! Selected library root.\nmod private_mod {\n    /// Re-exported type contract.\n    pub struct ExportedStruct;\n    impl ExportedStruct {\n        /// Exported inherent method.\n        pub fn method(&self) {}\n    }\n}\npub use private_mod::ExportedStruct;\n",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    let role = |text: &str| search_index_role(&entries, text);
    assert_eq!(
        role("Unused conventional library."),
        "rustReachabilityUnresolvedDoc"
    );
    assert_eq!(role("Unused public item."), "rustItemDoc");
    assert_eq!(role("Binary root."), "rustReachabilityUnresolvedDoc");
    assert_eq!(role("Binary item."), "rustItemDoc");
    assert_eq!(role("Selected library root."), "rustModuleDoc");
    assert_eq!(role("Re-exported type contract."), "rustPublicItemDoc");
    assert_eq!(role("Exported inherent method."), "rustPublicItemDoc");
}

#[test]
fn rustdoc_recognizes_equivalent_test_only_cfg_gates() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        "
/// Visible contract.
pub trait Visible {
    /// Any test-only method.
    #[cfg(any(test, all(test, unix)))]
    fn any_test_only(&self);

    /// Attr test-only method.
    #[cfg_attr(all(), cfg_attr(all(), cfg(test)))]
    fn attr_test_only(&self);

    /// Ordinary method.
    fn ordinary(&self);
}
",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    let role = |text: &str| search_index_role(&entries, text);
    assert_eq!(role("Any test-only method."), "rustItemDoc");
    assert_eq!(role("Attr test-only method."), "rustItemDoc");
    assert_eq!(role("Ordinary method."), "rustPublicItemDoc");
}

#[test]
fn rustdoc_examples_in_private_modules_and_test_only_trait_methods_are_not_public() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    write(
        &repository,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(
        &repository,
        "src/lib.rs",
        "
mod private {
    /// Private example.
    ///
    /// ```
    /// assert!(true);
    /// ```
    pub fn hidden() {}
}

pub trait Contract {
    /// Test-only trait method.
    #[cfg(test)]
    fn test_only(&self);

    /// Ordinary trait method.
    fn ordinary(&self);
}
",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    let role = |text: &str| search_index_role(&entries, text);
    assert_eq!(role("Private example."), "rustItemDoc");
    assert_eq!(role("Test-only trait method."), "rustItemDoc");
    assert_eq!(role("Ordinary trait method."), "rustPublicItemDoc");
    let private_example = entries
        .iter()
        .find(|entry| {
            entry["excerpt"]
                .as_str()
                .is_some_and(|text| text.contains("assert!(true)"))
        })
        .unwrap();
    assert_eq!(private_example["sourceRole"], "rustExample");
}

#[test]
fn unresolved_inline_modules_distinguish_private_and_unresolved_docs() {
    let root = fixture_dir();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    write(
        &repository,
        "src/orphan.rs",
        "mod private_inner {
    //! Private orphan module.
}

pub mod still_unresolved {
    //! Unresolved orphan module.
}
",
    );
    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();
    let entries = search_index(&state);
    assert_eq!(
        search_index_role(&entries, "Private orphan module."),
        "rustPrivateModuleDoc"
    );
    assert_eq!(
        search_index_role(&entries, "Unresolved orphan module."),
        "rustReachabilityUnresolvedDoc"
    );
}

#[test]
fn diff_selection_retains_indirect_test_identity_but_excludes_context_ranges() {
    let (root, repository, base, head) = git_fixture(
        |repository| {
            write(
                repository,
                "tests/cases.rs",
                r#"
fn selected_helper() { assert!(selected_contract()); }
fn middle() { selected_helper(); }

#[test]
fn selected() { middle(); }

#[test]
fn context_only(hook: &std::sync::Mutex<Option<usize>>) {
    hook.lock().expect("context fixture");
}
"#,
            );
        },
        |repository| {
            write(
                repository,
                "tests/cases.rs",
                r#"
fn selected_helper() { assert!(updated_contract()); }
fn middle() { selected_helper(); }

#[test]
fn selected() { middle(); }

#[test]
fn context_only(hook: &std::sync::Mutex<Option<usize>>) {
    hook.lock().expect("context fixture");
}
"#,
            );
        },
    );
    let state = root.path().join("state");
    initialize_from_diff_comparison(
        &repository,
        &[],
        None,
        None,
        &base,
        &head,
        "exact",
        &state,
        &ss_ai_runtime::NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(rows(&inventory, "assertions").len(), 1);
    assert!(
        rows(&inventory, "tests")
            .iter()
            .any(|test| test["name"] == "context_only"),
        "all discovered identities remain available for downstream agent confirmation when a helper assertion is selected"
    );
    assert_eq!(
        inventory["selection"]["selectedTests"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(
        rows(&inventory, "tests")
            .iter()
            .filter(|test| test["name"] == "context_only")
            .all(
                |test| test["directAssertionIds"].as_array().unwrap().is_empty()
                    && test["sharedAssertionIds"].as_array().unwrap().is_empty()
            ),
        "context-only tests must not gain assertion links"
    );
    assert!(
        rows(&inventory, "corrections").is_empty(),
        "fixture diagnostics from context-only tests must not enter the diff report"
    );
}

#[test]
fn only_a_test_owned_destructor_suppresses_panics_based_on_its_role() {
    let inventory = scan(|repository| {
        write(
            repository,
            "src/lib.rs",
            r#"
#[cfg(test)]
mod named_test {
    #[test] fn drop() { panic!("ordinary test"); }
    struct Trigger;
    impl Drop for Trigger {
        fn drop(&mut self) { panic!("destructor"); }
    }
}
#[cfg(test)]
mod helper_test {
    fn drop() { panic!("ordinary helper"); }
    #[test] fn call_helper() { drop(); }
}
"#,
        );
    });
    assert_eq!(rows(&inventory, "assertions").len(), 2);
    let test = assertion(&inventory, r#"panic!("ordinary test")"#);
    assert!(test["containingTestId"].is_string());
    let helper = assertion(&inventory, r#"panic!("ordinary helper")"#);
    assert_eq!(helper["callingTestIds"].as_array().unwrap().len(), 1);
}

#[test]
fn scans_source_bin_directories_without_indexing_build_outputs() {
    let inventory = scan(|repository| {
        write(repository, "Cargo.toml", "[workspace]");
        // The .NET marker overlaps Cargo's reserved source directory to check precedence.
        write(repository, "src/mixed.csproj", "<Project />");
        write(
            repository,
            "src/bin/cli.rs",
            "#[test] fn cli() { assert!(cli_contract()); }",
        );
        write(
            repository,
            "crates/app/src/bin/tool/main.rs",
            "#[test] fn tool() { assert!(tool_contract()); }",
        );
        write(
            repository,
            "src/target/module.rs",
            "#[test] fn module() { assert!(not_build_output()); }",
        );
        write(
            repository,
            "target/debug/generated.rs",
            "#[test] fn generated() {}",
        );
        write(repository, "dotnet/example.csproj", "<Project />");
        write(repository, "dotnet/bin/Generated.cs", "generated");
    });
    for expression in [
        "assert!(cli_contract())",
        "assert!(tool_contract())",
        "assert!(not_build_output())",
    ] {
        assert_eq!(assertion(&inventory, expression)["kind"], "assertion");
    }
    assert!(!rows(&inventory, "files").iter().any(|file| {
        let path = file["path"].as_str().unwrap();
        matches!(
            path,
            ".git" | "target/debug/generated.rs" | "dotnet/bin/Generated.cs"
        )
    }));
}

#[test]
fn preserves_utf8_spans_and_byte_columns_for_rust_assertions() {
    let source = r#"
#[test]
fn unicode() {
    let café = "🦀"; assert_eq!(café, "🦀");
    let é = "é"; assert_eq!(
        é, "é");
}
"#;
    let bom_source = "\u{feff}#[test] fn bom() { assert!(true); }";
    let inventory = scan(|repository| {
        write(repository, "src/lib.rs", source);
        write(repository, "src/bom.rs", bom_source);
    });
    for (expression, source_line) in [
        (
            r#"assert_eq!(café, "🦀")"#,
            r#"    let café = "🦀"; assert_eq!(café, "🦀");"#,
        ),
        (
            "assert_eq!(\n        é, \"é\")",
            r#"    let é = "é"; assert_eq!("#,
        ),
    ] {
        let site = assertion(&inventory, expression);
        let byte_column = source_line.find("assert_eq!").unwrap().saturating_add(1);
        assert_eq!(site["column"], byte_column);
    }
    let bom_column = bom_source.find("assert!").unwrap().saturating_add(1);
    assert_eq!(assertion(&inventory, "assert!(true)")["column"], bom_column);
}

#[test]
fn accepts_the_file_limit_and_excludes_larger_inputs() {
    // Whitespace exercises the source read cap without creating a huge index.
    const LIMIT: usize = 4 * 1024 * 1024;
    let inventory = scan(|repository| {
        fs::write(repository.join("limit.md"), vec![b' '; LIMIT]).unwrap();
        File::create(repository.join("over.md"))
            .unwrap()
            .set_len(LIMIT.saturating_add(1) as u64)
            .unwrap();
    });

    assert!(
        rows(&inventory, "files")
            .iter()
            .any(|row| { row["path"] == "limit.md" && row["byteCount"] == LIMIT })
    );
    assert!(
        !rows(&inventory, "files")
            .iter()
            .any(|row| row["path"] == "over.md")
    );
    assert!(
        rows(&inventory, "diagnostics")
            .iter()
            .any(|row| { row["path"] == "over.md" && row["kind"] == "oversizedFile" })
    );
}

#[test]
fn heuristic_powershell_foreach_and_testcases_own_body_assertions() {
    let inventory = scan(|repository| {
        write(
            repository,
            "tests/Parameterized.Tests.ps1",
            "
Describe 'Parameterized' {
    It 'checks <Case> via ForEach' -ForEach @(
        @{ Case = 'first'; Expected = 1 }
        @{ Case = 'second'; Expected = 2 }
    ) {
        $Expected | Should -BeGreaterThan 0
        <# block comment with } #>
        $Case | Should -Not -BeNullOrEmpty
    }

    It 'checks single hashtable via TestCases' -TestCases @{ Value = 'ok' } {
        $Value | Should -Be 'ok'
    }
}
",
        );
    });
    let tests = rows(&inventory, "tests");
    let assertions = rows(&inventory, "assertions");
    assert_eq!(tests.len(), 2, "{inventory:#}");
    assert_eq!(assertions.len(), 3, "{inventory:#}");
    assert!(tests.iter().all(|test| {
        test["directAssertionIds"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty())
    }));
    assert!(
        !rows(&inventory, "diagnostics")
            .iter()
            .any(|diagnostic| diagnostic["kind"] == "unownedHeuristicAssertion"),
        "{inventory:#}"
    );
}

#[test]
fn heuristic_powershell_strings_comments_escapes_and_subexpressions_are_not_assertions() {
    let inventory = scan(|repository| {
        write(
            repository,
            "tests/Lexical.Tests.ps1",
            r#"
Describe 'PowerShell lexical boundaries' {
    BeforeEach {
        $fixture = "[IO.File]::WriteAllText('$($marker.Replace("'", "''"))', 'Should -Be 1')"
        $fenced = "Scope:`n``````powershell`n`$x | Should -Be 1`n``````"
        # $commented | Should -BeTrue
        <#
        It 'commented out test' {
            $ignored | Should -Be 0
        }
        #>
    }

    It 'ignores Should inside string literals and comments' {
        $text = 'literal Should -Be 1'
        $double = "literal `$truth | Should -BeTrue"
        $Should = 1
        $Should | Should -Be 1
    }

    It 'keeps scanning after escaped backticks and subexpressions' {
        $value | Should -Match ([regex]::Escape(('````' + "`n$text`n" + '````')))
    }
}
"#,
        );
    });
    // Contract: string literals, comments, and variable names are not assertions, while
    // escaped backticks and `$(...)` subexpressions must not swallow following tests or predicates.
    let tests = rows(&inventory, "tests");
    let assertions = rows(&inventory, "assertions");
    assert_eq!(tests.len(), 2, "{inventory:#}");
    assert_eq!(assertions.len(), 2, "{inventory:#}");
    assert!(
        !rows(&inventory, "diagnostics")
            .iter()
            .any(|diagnostic| diagnostic["kind"] == "unownedHeuristicAssertion"),
        "{inventory:#}"
    );
    let cross_check = rows(&inventory, "diagnostics")
        .iter()
        .find(|diagnostic| {
            diagnostic["kind"] == "sourceCrossCheck"
                && diagnostic["path"] == "tests/Lexical.Tests.ps1"
        })
        .expect("PowerShell file must emit sourceCrossCheck");
    assert_eq!(
        cross_check["detail"],
        "Independent marker lines: 2; inventoried assertion sites: 2"
    );
}

#[test]
fn heuristic_powershell_shared_helpers_and_lifecycle_hooks_link_callers() {
    let inventory = scan(|repository| {
        write(
            repository,
            "tests/SharedHelpers.Tests.ps1",
            "
BeforeAll {
    function Assert-Leaf {
        param($Value)
        $Value | Should -Be 1
    }

    function Invoke-Checked {
        param($Value)
        Assert-Leaf -Value $Value
    }
}

Describe 'Scoped hooks and helpers' {
    BeforeEach {
        Mock Invoke-Work {
            $InputValue | Should -Not -BeNullOrEmpty
        }
    }

    It 'calls helper transitively' {
        Invoke-Checked -Value 1
    }
}

Describe 'Unrelated suite' {
    It 'has its own direct check' {
        $true | Should -BeTrue
    }
}
",
        );
    });
    // Contract: PowerShell helper functions and Pester lifecycle hooks own their assertions
    // as shared sites and link only to tests that call them or fall inside the hook's container.
    let tests = rows(&inventory, "tests");
    let assertions = rows(&inventory, "assertions");
    assert_eq!(tests.len(), 2, "{inventory:#}");
    assert_eq!(assertions.len(), 3, "{inventory:#}");
    assert!(
        !rows(&inventory, "diagnostics")
            .iter()
            .any(|diagnostic| diagnostic["kind"] == "unownedHeuristicAssertion"),
        "{inventory:#}"
    );

    let first_test = tests
        .iter()
        .find(|test| {
            test["name"]
                .as_str()
                .is_some_and(|name| name.contains("calls helper transitively"))
        })
        .expect("first test must be inventoried");
    let second_test = tests
        .iter()
        .find(|test| {
            test["name"]
                .as_str()
                .is_some_and(|name| name.contains("has its own direct check"))
        })
        .expect("second test must be inventoried");
    let first_test_id = first_test["id"].as_str().unwrap();

    let helper_assertion = assertions
        .iter()
        .find(|site| site["helperName"] == "Assert-Leaf")
        .expect("helper assertion must record its function name");
    assert!(helper_assertion["containingTestId"].is_null());
    assert_eq!(helper_assertion["callingTestIds"], json!([first_test_id]));
    assert_eq!(
        helper_assertion["callerEvidence"][0]["kind"],
        "heuristicDirectCall"
    );

    let hook_assertion = assertions
        .iter()
        .find(|site| site["helperName"] == "BeforeEach")
        .expect("lifecycle hook assertion must record its hook name");
    assert!(hook_assertion["containingTestId"].is_null());
    assert_eq!(hook_assertion["callingTestIds"], json!([first_test_id]));
    assert_eq!(
        hook_assertion["callerEvidence"][0]["kind"],
        "heuristicLifecycleHook"
    );

    assert_eq!(
        first_test["sharedAssertionIds"].as_array().unwrap().len(),
        2
    );
    assert!(
        second_test["sharedAssertionIds"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn heuristic_powershell_lifecycle_hook_state_loads_for_review_and_batching() {
    let fixture = fixture_dir();
    let repository = fixture.path().join("repository");
    let state = fixture.path().join("state");
    write(&repository, ".git", "gitdir: ../fixture-git");
    write(
        &repository,
        "tests/LifecycleHook.Tests.ps1",
        "
Describe 'Lifecycle hook suite' {
    BeforeEach {
        Mock Invoke-Work {
            $InputValue | Should -Not -BeNullOrEmpty
        }
    }

    It 'runs with hook' {
        $true | Should -BeTrue
    }
}
",
    );

    initialize_with_profile(
        &repository,
        &[],
        None,
        None,
        &state,
        &FixtureGit,
        &FixedClock,
    )
    .unwrap();

    // Contract: an initialized audit containing Pester lifecycle-hook provenance
    // must pass state validation when loaded by downstream review and batching commands.
    let review_path = fixture.path().join("candidates.json");
    review_candidates(&state, &review_path, 0, 25, &FixedClock).unwrap();

    let batch_path = fixture.path().join("batch.json");
    let receipt: Value =
        from_str(&next_batch(&state, &batch_path, 10, &FixedClock).unwrap()).unwrap();
    assert_eq!(receipt["nextAction"], "continue");
    let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
    let assertions = rows(&batch, "assertions");
    assert_eq!(assertions.len(), 2);
    assert!(
        assertions
            .iter()
            .any(|site| site["helperName"] == "BeforeEach")
    );
}
