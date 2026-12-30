//! Behavioral integration coverage for the Cargo-tidy grader.

use std::fs;

use serde_json::json;
use ss_ai_eval::grade::cargo_tidy::{Expectations, grade, grade_with_expectations};
use tempfile::tempdir;

#[test]
fn accepts_absent_optional_expectations_without_a_temporary_directory_dependency() {
    let workspace = tempdir().unwrap();
    fs::write(
        workspace.path().join("Cargo.toml"),
        "[workspace]\nmembers = []\n",
    )
    .unwrap();
    let expectations: Expectations = serde_json::from_value(json!({})).unwrap();
    grade_with_expectations(workspace.path(), &expectations).unwrap();
}

#[test]
fn validates_every_comparator_and_preserves_all_zero_compatibility() {
    for (version, expected_pass) in [
        (">=1.2", false),
        ("0.0", true),
        ("^0.0", true),
        (">=1.2.0, <2.0", false),
        (">=0.0.0, <0.1.0", true),
    ] {
        let workspace = tempdir().unwrap();
        fs::write(
            workspace.path().join("Cargo.toml"),
            format!(
                "[workspace]\nmembers = []\n[workspace.dependencies]\nexample = {{ version = \"{version}\", default-features = false }}\n"
            ),
        )
        .unwrap();
        let expectations: Expectations = serde_json::from_value(json!({})).unwrap();
        assert_eq!(
            grade_with_expectations(workspace.path(), &expectations).is_ok(),
            expected_pass,
            "{version}"
        );
    }
}

#[test]
fn rejects_untidied_workspace_and_strict_expectation_typos() {
    let workspace = tempdir().unwrap();
    fs::write(
        workspace.path().join("Cargo.toml"),
        "[workspace]\nmembers = []\n[workspace.dependencies]\nserde = \"1\"\n",
    )
    .unwrap();
    let expectations_path = workspace.path().join("expectations.json");
    fs::write(&expectations_path, "{}").unwrap();
    grade(workspace.path(), &expectations_path).unwrap_err();

    fs::write(&expectations_path, r#"{"require_bump":true}"#).unwrap();
    grade(workspace.path(), &expectations_path).unwrap_err();
}

#[test]
fn accepts_features_only_when_declared_by_expectations() {
    let workspace = tempdir().unwrap();
    fs::write(
        workspace.path().join("Cargo.toml"),
        "[workspace]\nmembers = []\n[workspace.dependencies]\nexample = { version = \"1.0.0\", default-features = false, features = [\"std\"] }\nclap = { version = \"4.0.0\", default-features = false, features = [\"default\"] }\n",
    )
    .unwrap();
    let expectations: Expectations = serde_json::from_value(json!({
        "default_allowed_features": ["std"],
        "crate_allowed_features": {"clap": ["default"]}
    }))
    .unwrap();
    grade_with_expectations(workspace.path(), &expectations).unwrap();

    let rejected: Expectations =
        serde_json::from_value(json!({"default_allowed_features": []})).unwrap();
    grade_with_expectations(workspace.path(), &rejected).unwrap_err();
}
