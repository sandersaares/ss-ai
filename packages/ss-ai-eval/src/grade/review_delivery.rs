//! Grades durable self-review rendering and terminal user delivery.

use std::fs;
use std::path::{Path, PathBuf};

use ohno::AppError;
use regex::Regex;
use serde::Deserialize;
use ss_ai_review_workflow::markdown_preparation::{Options, prepare};
use ss_ai_runtime::{ErrorKind, SystemClock, fail};
use tempfile::tempdir;

use crate::expect::load_expectation;
use crate::paths::{normalize_path, path_from_file_uri};
use crate::waza::{Context, terminal_assistant_message};

/// Declarative paths and finding identities required from self-review delivery.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Expectations {
    /// Consolidated findings artifact used as the renderer authority.
    pub findings_path: PathBuf,
    /// Phase-five policy decision journal.
    pub decisions_path: PathBuf,
    /// Combined report expected from native rendering.
    pub combined_path: PathBuf,
    /// Review overview that must also be cited.
    pub overview_path: PathBuf,
    /// Directory containing one rendered document per finding.
    pub rendered_directory: PathBuf,
    /// Finding identifiers that must appear in delivery and as rendered files.
    pub finding_ids: Vec<String>,
    /// Approved finding identifiers that must not carry the audit warning.
    pub approved_finding_ids: Vec<String>,
    /// Unaudited finding identifiers that must carry the audit warning.
    pub unaudited_finding_ids: Vec<String>,
}

/// Verifies report bytes and the terminal assistant delivery.
pub fn grade(context: &Context, expectations_path: &Path) -> Result<(), AppError> {
    let expectations: Expectations = load_expectation(expectations_path)?;
    grade_with_expectations(context, &expectations)
}

/// Grades a parsed delivery contract for isolated integration tests.
pub fn grade_with_expectations(
    context: &Context,
    expectations: &Expectations,
) -> Result<(), AppError> {
    let workspace = &context.workspace_dir;
    let findings = workspace.join(&expectations.findings_path);
    let decisions = workspace.join(&expectations.decisions_path);
    let combined = workspace.join(&expectations.combined_path);
    let overview = workspace.join(&expectations.overview_path);
    let rendered = workspace.join(&expectations.rendered_directory);
    require_file(&combined)?;
    require_file(&overview)?;

    let expected = tempdir()?;
    let expected_combined = expected.path().join("combined.md");
    let expected_rendered = expected.path().join("rendered");
    let receipt = prepare(
        &Options {
            path: &findings,
            output_directory: &expected_rendered,
            combined_path: Some(&expected_combined),
            audit_document_path: None,
            finding_ids: &[],
            destination: "tracker",
            context_path: None,
            decisions_path: Some(&decisions),
            overview_path: None,
        },
        &SystemClock::default(),
    )?;
    require_same_bytes(&combined, &expected_combined, "combined report")?;

    let rendered_receipts = receipt
        .get("findings")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| fail(ErrorKind::InvalidState, "Renderer omitted finding receipts"))?;
    let mut expected_paths = Vec::new();
    for finding_id in &expectations.finding_ids {
        let expected_receipt = rendered_receipts
            .iter()
            .find(|value| {
                value.get("findingId").and_then(serde_json::Value::as_str) == Some(finding_id)
            })
            .ok_or_else(|| {
                fail(
                    ErrorKind::InvalidState,
                    format!("Native renderer omitted expected finding {finding_id}"),
                )
            })?;
        let native_path = expected_receipt
            .get("path")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                fail(
                    ErrorKind::InvalidState,
                    format!("Native renderer omitted the path for {finding_id}"),
                )
            })?;
        let actual = rendered.join(format!("{finding_id}.md"));
        require_same_bytes(&actual, Path::new(native_path), "rendered finding")?;
        expected_paths.push(actual);
    }

    let warning = "Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.";
    for finding_id in &expectations.approved_finding_ids {
        if fs::read_to_string(rendered.join(format!("{finding_id}.md")))?.contains(warning) {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Approved finding {finding_id} received the unaudited warning"),
            ));
        }
    }
    for finding_id in &expectations.unaudited_finding_ids {
        if !fs::read_to_string(rendered.join(format!("{finding_id}.md")))?.contains(warning) {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("Unaudited finding {finding_id} lost its warning"),
            ));
        }
    }
    if !fs::read_to_string(&combined)?.contains(warning) {
        return Err(fail(
            ErrorKind::InvalidState,
            "The combined report lost the unaudited-finding warning",
        ));
    }

    let delivery = terminal_assistant_message(&context.grading.transcript)?;
    expected_paths.extend([combined, overview]);
    for path in expected_paths {
        if !delivery_cites_path(&delivery, &path)? {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("The terminal assistant delivery omitted {}", path.display()),
            ));
        }
    }
    for finding_id in &expectations.finding_ids {
        if !delivery.contains(finding_id) {
            return Err(fail(
                ErrorKind::InvalidState,
                format!("The terminal assistant delivery omitted finding {finding_id}"),
            ));
        }
    }
    Ok(())
}

/// Returns whether a terminal message cites a path directly or as a `file://` URI.
pub fn delivery_cites_path(delivery: &str, expected: &Path) -> Result<bool, AppError> {
    let expected = normalize_path(expected)?;
    if delivery
        .match_indices(&expected.to_string_lossy().into_owned())
        .next()
        .is_some()
        || delivery.contains(&format!(r"\\?\{}", expected.display()))
    {
        return Ok(true);
    }
    let uri_pattern =
        Regex::new(r#"(?i)file://[^\s<>"\]\)]+[^\s<>"\]\),.;:!?]"#).map_err(|error| {
            fail(
                ErrorKind::InvalidState,
                format!("Cannot compile the file-URI delivery matcher: {error}"),
            )
        })?;
    for candidate in uri_pattern.find_iter(delivery) {
        let Ok(path) = path_from_file_uri(candidate.as_str()) else {
            continue;
        };
        if normalize_path(&path)? == expected {
            return Ok(true);
        }
    }
    Ok(false)
}

fn require_file(path: &Path) -> Result<(), AppError> {
    if path.is_file() {
        Ok(())
    } else {
        Err(fail(
            ErrorKind::InvalidState,
            format!("Required report artifact is missing: {}", path.display()),
        ))
    }
}

fn require_same_bytes(actual: &Path, expected: &Path, description: &str) -> Result<(), AppError> {
    require_file(actual)?;
    require_file(expected)?;
    if fs::read(actual)? == fs::read(expected)? {
        Ok(())
    } else {
        Err(fail(
            ErrorKind::InvalidState,
            format!("{description} differs from native rendering"),
        ))
    }
}
