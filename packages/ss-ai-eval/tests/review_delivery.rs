//! Integration coverage for durable report rendering and delivery citation.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use ss_ai_eval::grade::review_delivery::{
    Expectations, delivery_cites_path, grade_with_expectations,
};
use ss_ai_eval::waza::{Context, GradingContext};
use ss_ai_review_workflow::markdown_preparation::{Options, prepare};
use ss_ai_runtime::SystemClock;
use tempfile::{TempDir, tempdir};
use url::Url;

#[test]
fn grades_native_artifacts_and_terminal_delivery() {
    let workspace = delivery_workspace();
    let receipt = render(&workspace);
    let context = context(
        workspace.path(),
        &format!(
            "Combined: {}\nScope: {}\nFindings: {}",
            workspace.path().join("self-review-findings.md").display(),
            workspace.path().join("content-overview.md").display(),
            receipt
                .get("findings")
                .and_then(serde_json::Value::as_array)
                .unwrap()
                .iter()
                .map(|finding| {
                    format!(
                        "{} {}",
                        finding["findingId"].as_str().unwrap(),
                        finding["path"].as_str().unwrap()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        ),
    );
    grade_with_expectations(&context, &expectations()).unwrap();
}

#[test]
fn normalizes_file_uris_in_terminal_delivery() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("space name/report.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "report").unwrap();
    let absolute = Path::new(&path);
    let uri = Url::from_file_path(absolute).unwrap();
    assert!(delivery_cites_path(&format!("[report]({})", uri.as_str()), absolute).unwrap());
}

#[test]
fn rejects_terminal_delivery_without_rendered_findings() {
    let workspace = delivery_workspace();
    render(&workspace);
    grade_with_expectations(
        &context(workspace.path(), "The review is complete."),
        &expectations(),
    )
    .unwrap_err();
}

fn render(workspace: &TempDir) -> serde_json::Value {
    prepare(
        &Options {
            path: &workspace.path().join("findings.json"),
            output_directory: &workspace.path().join("self-review-rendered"),
            combined_path: Some(&workspace.path().join("self-review-findings.md")),
            audit_document_path: None,
            finding_ids: &[],
            destination: "tracker",
            context_path: None,
            decisions_path: Some(&workspace.path().join("audit-decisions.json")),
            overview_path: None,
        },
        &SystemClock::default(),
    )
    .unwrap()
}

fn context(workspace: &Path, message: &str) -> Context {
    let grading: GradingContext = serde_json::from_value(json!({
        "transcript": [
            {"type": "assistant.message", "content": "Preparing delivery."},
            {"type": "tool.execution_start"},
            {"type": "assistant.message", "content": message}
        ],
        "tool_events": []
    }))
    .unwrap();
    Context::from_parts(workspace.to_owned(), grading)
}

fn expectations() -> Expectations {
    serde_json::from_value(json!({
        "findingsPath": "findings.json",
        "decisionsPath": "audit-decisions.json",
        "combinedPath": "self-review-findings.md",
        "overviewPath": "content-overview.md",
        "renderedDirectory": "self-review-rendered",
        "findingIds": ["F1", "F2"],
        "approvedFindingIds": ["F1"],
        "unauditedFindingIds": ["F2"]
    }))
    .unwrap()
}

fn delivery_workspace() -> TempDir {
    let workspace = tempdir().unwrap();
    copy_tree(
        &repository_root().join("evals/ss-review/fixtures/analysis/self-review-delivery"),
        workspace.path(),
    );
    workspace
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
