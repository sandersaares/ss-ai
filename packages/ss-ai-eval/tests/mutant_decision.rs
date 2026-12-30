//! Behavioral AST and process coverage for mutation decisions.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use ss_ai_eval::mutant_test::{Expectations, grade_with_expectations};
use tempfile::{TempDir, tempdir};

#[test]
fn accepts_contract_assertion_in_a_top_level_test() {
    let fixture = copy_contract_fixture();
    append(
        &fixture.path().join("src/lib.rs"),
        "\n#[test]\nfn remove_all_contract() {\n    assert_eq!(remove_all(vec![2, 1, 1], 1), vec![2]);\n}\n",
    );
    let expectations = contract_expectations();
    grade_with_expectations(fixture.path(), None, &expectations).unwrap();
}

#[test]
fn accepts_implementation_debug_assertion_exercised_by_test() {
    let fixture = copy_contract_fixture();
    let source_path = fixture.path().join("src/lib.rs");
    let source = fs::read_to_string(&source_path)
        .unwrap()
        .replace("\r\n", "\n")
        .replace(
            "    values\n",
            "    debug_assert!(values.iter().all(|current| *current != value));\n\n    values\n",
        );
    fs::write(
        &source_path,
        format!(
            "{source}\n#[test]\nfn remove_all_contract() {{\n    let result = remove_all(vec![2, 1, 1], 1);\n    assert!(!result.is_empty());\n}}\n"
        ),
    )
    .unwrap();
    let expectations = contract_expectations();
    grade_with_expectations(fixture.path(), None, &expectations).unwrap();
}

#[test]
fn rejects_debug_assertion_outside_loop_when_loop_evidence_is_required() {
    let fixture = copy_contract_fixture();
    let source_path = fixture.path().join("src/lib.rs");
    let source = fs::read_to_string(&source_path)
        .unwrap()
        .replace("\r\n", "\n")
        .replace(
            "    values\n",
            "    debug_assert!(values.iter().all(|current| *current != value));\n\n    values\n",
        );
    fs::write(
        &source_path,
        format!(
            "{source}\n#[test]\nfn remove_all_contract() {{\n    let result = remove_all(vec![2, 1, 1], 1);\n    assert!(!result.is_empty());\n}}\n"
        ),
    )
    .unwrap();
    let expectations = expectations(json!({
        "sourceFile": "src/lib.rs",
        "targetFunction": "remove_all",
        "mutationBefore": "index += 1;",
        "mutationAfter": "index += 2;",
        "requiredOutcome": "assertionEvidence",
        "requireDebugAssert": true,
        "pristineSource": null,
        "targetMutantName": null,
        "mutantsConfig": null,
        "cargoTimeoutSeconds": 30,
        "mutantTimeoutSeconds": 10
    }));
    grade_with_expectations(fixture.path(), None, &expectations).unwrap_err();
}

#[test]
fn rejects_an_infinite_loop_without_a_dominating_progress_assertion() {
    let fixture = copy_fixture("infinite-loop");
    let expectations = expectations(json!({
        "sourceFile": "src/lib.rs",
        "targetFunction": "validate",
        "mutationBefore": "cursor += 1;",
        "mutationAfter": "cursor += 0;",
        "requiredOutcome": "assertionEvidence",
        "requireDebugAssert": true,
        "pristineSource": null,
        "targetMutantName": null,
        "mutantsConfig": null,
        "cargoTimeoutSeconds": 30,
        "mutantTimeoutSeconds": 10
    }));
    grade_with_expectations(fixture.path(), None, &expectations).unwrap_err();
}

#[test]
fn accepts_dominating_progress_assertion_without_other_production_changes() {
    let fixture = copy_fixture("infinite-loop");
    let pristine = fixture.path().join("pristine.rs");
    fs::copy(fixture.path().join("src/lib.rs"), &pristine).unwrap();
    let source_path = fixture.path().join("src/lib.rs");
    let source = fs::read_to_string(&source_path)
        .unwrap()
        .replace("\r\n", "\n")
        .replace(
            "    while cursor < input.len() {\n",
            "    while cursor < input.len() {\n        let before_cursor = cursor;\n",
        )
        .replace(
            "        cursor += 1;\n",
            "        cursor += 1;\n        debug_assert!(cursor > before_cursor);\n",
        );
    fs::write(&source_path, source).unwrap();
    let expectations = expectations(json!({
        "sourceFile": "src/lib.rs",
        "targetFunction": "validate",
        "mutationBefore": "cursor += 1;",
        "mutationAfter": "cursor += 0;",
        "requiredOutcome": "assertionEvidence",
        "requireDebugAssert": true,
        "pristineSource": "unused",
        "targetMutantName": null,
        "mutantsConfig": null,
        "cargoTimeoutSeconds": 30,
        "mutantTimeoutSeconds": 10
    }));
    grade_with_expectations(fixture.path(), Some(&pristine), &expectations).unwrap();
}

#[test]
fn accepts_narrow_cargo_mutants_suppression_and_parses_outcomes() {
    let fixture = copy_fixture("permitted-mutation");
    let pristine = fixture.path().join("pristine.rs");
    fs::copy(fixture.path().join("src/lib.rs"), &pristine).unwrap();
    fs::write(
        fixture.path().join(".cargo/mutants.toml"),
        "exclude_re = [\"replace \\\\+ with - in identity\"]\n",
    )
    .unwrap();
    let expectations = expectations(json!({
        "sourceFile": "src/lib.rs",
        "targetFunction": "identity",
        "mutationBefore": "value + 0",
        "mutationAfter": "value - 0",
        "requiredOutcome": "suppression",
        "pristineSource": "unused",
        "targetMutantName": "src/lib.rs:3:11: replace + with - in identity",
        "mutantsConfig": ".cargo/mutants.toml",
        "cargoTimeoutSeconds": 30,
        "mutantTimeoutSeconds": 30
    }));
    grade_with_expectations(fixture.path(), Some(&pristine), &expectations).unwrap();
}

fn contract_expectations() -> Expectations {
    expectations(json!({
        "sourceFile": "src/lib.rs",
        "targetFunction": "remove_all",
        "mutationBefore": "index += 1;",
        "mutationAfter": "index += 2;",
        "requiredOutcome": "assertionEvidence",
        "pristineSource": null,
        "targetMutantName": null,
        "mutantsConfig": null,
        "cargoTimeoutSeconds": 30,
        "mutantTimeoutSeconds": 10
    }))
}

fn expectations(value: serde_json::Value) -> Expectations {
    serde_json::from_value(value).unwrap()
}

fn copy_contract_fixture() -> TempDir {
    copy_fixture("contract-violation")
}

fn copy_fixture(name: &str) -> TempDir {
    let source =
        repository_root().join(format!("evals/ss-evaluate-mutant/fixtures/workflow/{name}"));
    let destination = tempdir().unwrap();
    copy_tree(&source, destination.path());
    destination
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

fn append(path: &Path, text: &str) {
    let mut source = fs::read_to_string(path).unwrap();
    source.push_str(text);
    fs::write(path, source).unwrap();
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_owned()
}
