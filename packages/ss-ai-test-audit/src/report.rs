//! Complete trace, test inventory, and nonjudgmental coverage summaries.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{json, to_string, to_vec_pretty};
use ss_ai_runtime::{
    Clock, FileTransaction, LockMode, ResourceLock, fail, require_existing_directory,
};

use crate::coverage::{TestGap, has_only_incidental_labels, test_memberships};
use crate::model::{
    AuditSummary, Classification, ClassificationKind, ConsistencyDiagnostic, ContractProfile,
    EvidenceStatus, InventoryCorrection, JudgmentBasis, ModuleSummary, REPORT_SCHEMA_VERSION,
    ScanDiagnostic, SemanticReview, TestPerspective, TraceRow, is_clarification_request_reason,
    is_undecidable_review_reason,
};
use crate::scan::digest;
use crate::state::{
    LoadedState, load_fresh, output_path, output_path_text, parse_json, reject_input_alias,
    validate_source_snapshot, write_bytes, write_json,
};
use crate::viewer::render;

/// Keeps completion receipts useful without duplicating a complete gap inventory.
const MAX_RECEIPT_GAP_IDENTITIES: usize = 25;
/// Bounds semantic-review input reads before JSON parsing.
const MAX_SEMANTIC_REVIEW_BYTES: u64 = 1024 * 1024;
/// Versions the immutable report generation and committed pointer records.
const REPORT_PUBLICATION_SCHEMA_VERSION: u32 = 1;
/// Names the complete report payload checked before generation completion.
const REPORT_ARTIFACT_NAMES: [&str; 5] = [
    "index.html",
    "details.json",
    "details.md",
    "summary.md",
    "summary.json",
];

/// Records the complete payload and its exact bytes for one report generation.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReportManifest {
    /// Identifies the publication-record grammar shared by manifests and pointers.
    schema_version: u32,
    /// Selects the immutable generation represented by this record.
    generation: usize,
    /// States that every listed artifact passed publication validation.
    complete: bool,
    /// Binds each required report path to the SHA-256 digest of its exact bytes.
    artifacts: ReportManifestArtifacts,
}

/// Binds each fixed report path to its exact published artifact bytes.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReportManifestArtifacts {
    /// Digest of the self-contained source viewer.
    #[serde(rename = "index.html")]
    index_html: String,
    /// Digest of the canonical machine-readable trace.
    #[serde(rename = "details.json")]
    details_json: String,
    /// Digest of the human-readable trace.
    #[serde(rename = "details.md")]
    details_markdown: String,
    /// Digest of the human-readable summary.
    #[serde(rename = "summary.md")]
    summary_markdown: String,
    /// Digest of the canonical machine-readable summary.
    #[serde(rename = "summary.json")]
    summary_json: String,
}

/// Commits one completed report generation as the latest authoritative result.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LatestReport {
    /// Identifies the committed-pointer grammar.
    schema_version: u32,
    /// Selects the generation whose manifest completed validation.
    generation: usize,
    /// Names the generation directory relative to the reports directory.
    directory: String,
    /// Binds this pointer to the exact completed manifest bytes.
    manifest_sha256: String,
}

/// Carries the semantic-review outcome into the shared summary model.
struct SemanticReportGate {
    /// Binds completion to the exact accepted semantic judgments.
    judgment_journal_sha256: String,
    /// Counts selected assertions whose counterexamples require review.
    counterexample_review_count: usize,
    /// Keeps evidence-free or template-shaped judgments structurally complete only.
    review_required: bool,
    /// Prevents path or template provenance from becoming a completed audit.
    forbidden_shortcut: bool,
}

/// Validates exact classification coverage and emits durable audit reports.
///
/// The returned paths identify a complete, immutable report generation.
pub fn report(state_directory: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    report_with_review(state_directory, None, clock)
}

/// Emits a structural report and optionally proves selected semantic review.
pub fn report_with_review(
    state_directory: &Path,
    semantic_review_path: Option<&Path>,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    require_existing_directory(state_directory)?;
    let loaded = load_fresh(state_directory, clock)?;
    if loaded.journal.rows().len() != loaded.inventory.assertions.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::IncompleteState,
            format!(
                "Cannot report before classification is complete: {} of {} assertions classified",
                loaded.journal.rows().len(),
                loaded.inventory.assertions.len()
            ),
        ));
    }
    let trace = assertion_trace(&loaded)?;
    let tests = complete_test_inventory(&loaded)?;
    let gaps = TestGaps::collect(&tests);
    let consistency_diagnostics =
        consistency_diagnostics(&trace, loaded.inventory.contract_profile.as_ref());
    let counterexample_review_count = consistency_diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.kind == "counterexampleReviewSample")
        .flat_map(|diagnostic| diagnostic.assertion_ids.iter())
        .collect::<BTreeSet<_>>()
        .len();
    let forbidden_shortcut = consistency_diagnostics.iter().any(|diagnostic| {
        matches!(
            diagnostic.kind.as_str(),
            "pathPredictedJudgment" | "templatedJudgment"
        )
    });
    if forbidden_shortcut && semantic_review_path.is_some() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Path-predicted or templated semantic judgments cannot be completed; initialize a fresh audit and rerun evidence selection",
        ));
    }
    let stored_review_path = state_directory.join("semantic-review.json");
    let review_path = if forbidden_shortcut {
        None
    } else if let Some(path) = semantic_review_path {
        Some(path)
    } else if stored_review_path.try_exists()? {
        Some(stored_review_path.as_path())
    } else {
        None
    };
    let semantic_review = review_path
        .map(|path| validate_semantic_review(path, &loaded, &consistency_diagnostics))
        .transpose()?;
    if let Some(path) = semantic_review_path {
        let review = semantic_review.as_ref().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Validated semantic review is missing",
            )
        })?;
        let serialized = to_vec_pretty(review)?;
        if serialized.len() > usize::try_from(MAX_SEMANTIC_REVIEW_BYTES)? {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Serialized semantic review exceeds the bounded input size",
            ));
        }
        _ = output_path_text(&stored_review_path)?;
        reject_review_alias(path, &stored_review_path)?;
        write_bytes(&stored_review_path, &serialized, clock)?;
    }
    let semantic_review_required =
        counterexample_review_count > 0 && !forbidden_shortcut && semantic_review.is_none();
    let judgment_journal_sha256 = judgment_journal_digest(&loaded)?;
    let summary = build_summary(
        &loaded,
        &trace,
        &tests,
        module_summaries(&trace),
        &gaps,
        consistency_diagnostics.len(),
        SemanticReportGate {
            judgment_journal_sha256,
            counterexample_review_count,
            review_required: semantic_review_required,
            forbidden_shortcut,
        },
    );
    let summary_text = render_summary(&summary, &gaps, &loaded.inventory.diagnostics);
    let details_document = json!({
        "schemaVersion": REPORT_SCHEMA_VERSION,
        "auditId": loaded.state.audit_id,
        "snapshotSha256": loaded.state.snapshot_sha256,
        "contentSha256": loaded.state.content_sha256,
        "indexSha256": loaded.state.index_sha256,
        "toolVersion": loaded.state.tool_version,
        "rubricVersion": loaded.state.rubric_version,
        "contractProfileSha256": loaded.state.contract_profile_sha256,
        "judgmentJournalSha256": summary.judgment_journal_sha256,
        "contractProfile": loaded.inventory.contract_profile,
        "repositoryRevision": loaded.inventory.repository_revision,
        "repositoryRoot": loaded.inventory.repository_root,
        "scopePaths": loaded.inventory.scope_paths,
        "selection": loaded.inventory.selection,
        "assertionTrace": trace,
        "testInventory": tests,
        "diagnostics": loaded.inventory.diagnostics,
        "corrections": loaded.inventory.corrections,
        "consistencyDiagnostics": consistency_diagnostics,
        "semanticReview": semantic_review,
    });
    let details_text = render_details(&DetailRender {
        audit_id: &loaded.state.audit_id,
        repository_root: &loaded.inventory.repository_root,
        revision: &loaded.inventory.repository_revision,
        scope_paths: &loaded.inventory.scope_paths,
        tests: &tests,
        trace: &trace,
        diagnostics: &loaded.inventory.diagnostics,
        corrections: &loaded.inventory.corrections,
        consistency_diagnostics: &consistency_diagnostics,
    })?;
    let viewer_text = render(&loaded, &summary, &details_document)?;
    let no_counted_assertion_tests = gaps
        .no_counted
        .iter()
        .take(MAX_RECEIPT_GAP_IDENTITIES)
        .map(|test| {
            json!({
                "id": test.id,
                "name": test.name,
                "kind": test.kind,
                "path": test.path,
                "line": test.line
            })
        })
        .collect::<Vec<_>>();
    let output_directory = publish_report(
        state_directory,
        clock,
        |generation| {
            write_bytes(
                &generation.join("index.html"),
                viewer_text.as_bytes(),
                clock,
            )?;
            write_json(&generation.join("details.json"), &details_document, clock)?;
            write_bytes(
                &generation.join("details.md"),
                details_text.as_bytes(),
                clock,
            )?;
            write_bytes(
                &generation.join("summary.md"),
                summary_text.as_bytes(),
                clock,
            )?;
            write_json(&generation.join("summary.json"), &summary, clock)
        },
        || validate_source_snapshot(&loaded.inventory, &loaded.state.repository_root),
    )?;
    Ok(json!({
        "schemaVersion": summary.schema_version,
        "status": summary.status,
        "nextAction": summary.next_action,
        "finalResponseAllowed": summary.final_response_allowed,
        "auditId": summary.audit_id,
        "snapshotSha256": summary.snapshot_sha256,
        "contentSha256": summary.content_sha256,
        "indexSha256": summary.index_sha256,
        "toolVersion": summary.tool_version,
        "rubricVersion": summary.rubric_version,
        "contractProfileSha256": summary.contract_profile_sha256,
        "judgmentJournalSha256": summary.judgment_journal_sha256,
        "testCount": summary.test_count,
        "assertionCount": summary.assertion_count,
        "classificationCounts": summary.classification_counts,
        "testPerspectiveCounts": summary.test_perspective_counts,
        "noCountedAssertionCount": summary.no_counted_assertion_count,
        "noCountedAssertionTests": no_counted_assertion_tests,
        "noCountedAssertionTestsTruncated": summary.no_counted_assertion_count > MAX_RECEIPT_GAP_IDENTITIES,
        "incidentalOnlyCount": summary.incidental_only_count,
        "unlinkedAssertionCount": summary.unlinked_assertion_count,
        "fallibleValueCheckCount": summary.fallible_value_check_count,
        "conditionalAssertionCount": summary.conditional_assertion_count,
        "diagnosticCount": summary.diagnostic_count,
        "correctionCount": summary.correction_count,
        "consistencyDiagnosticCount": summary.consistency_diagnostic_count,
        "counterexampleReviewCount": summary.counterexample_review_count,
        "clarificationRequestCount": summary.clarification_request_count,
        "clarificationGroupCount": summary.clarification_group_count,
        "undecidableReviewCount": summary.undecidable_review_count,
        "semanticReviewRequired": summary.semantic_review_required,
        "summaryJsonPath": output_path_text(&output_directory.join("summary.json"))?,
        "summaryPath": output_path_text(&output_directory.join("summary.md"))?,
        "detailsJsonPath": output_path_text(&output_directory.join("details.json"))?,
        "detailsPath": output_path_text(&output_directory.join("details.md"))?,
        "viewerPath": output_path_text(&output_directory.join("index.html"))?,
        "moduleCount": summary.module_count
    })
    .to_string())
}

/// Rejects structurally complete audits that lack semantic completion.
pub(crate) fn require_semantic_complete(
    loaded: &LoadedState,
    state_directory: &Path,
    side: &str,
) -> Result<(), AppError> {
    let trace = assertion_trace(loaded)?;
    let diagnostics = consistency_diagnostics(&trace, loaded.inventory.contract_profile.as_ref());
    if diagnostics.iter().any(|diagnostic| {
        matches!(
            diagnostic.kind.as_str(),
            "pathPredictedJudgment" | "templatedJudgment"
        )
    }) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::IncompleteState,
            format!("The {side} audit has path-predicted or templated semantic judgments"),
        ));
    }
    let review_required = diagnostics
        .iter()
        .any(|diagnostic| diagnostic.kind == "counterexampleReviewSample");
    if review_required {
        let review_path = state_directory.join("semantic-review.json");
        if !review_path.try_exists()? {
            return Err(fail(
                ss_ai_runtime::ErrorKind::IncompleteState,
                format!("The {side} audit is awaiting counterexample review"),
            ));
        }
        _ = validate_semantic_review(&review_path, loaded, &diagnostics)?;
    }
    Ok(())
}

/// Builds one trace row for every accepted assertion without duplicating IDs.
fn assertion_trace(loaded: &LoadedState) -> Result<Vec<TraceRow<'_>>, AppError> {
    let classifications: BTreeMap<&str, &Classification> = loaded
        .journal
        .rows()
        .iter()
        .map(|classification| (classification.assertion_id.as_str(), classification))
        .collect();
    let mut trace = Vec::new();
    for assertion in &loaded.inventory.assertions {
        let classification = classifications
            .get(assertion.id.as_str())
            .copied()
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::IncompleteState,
                    format!("Assertion '{}' has no classified trace row", assertion.id),
                )
            })?;
        trace.push(TraceRow {
            assertion,
            classification,
        });
    }
    if trace.len() != loaded.inventory.assertions.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Trace does not contain exactly one row per assertion",
        ));
    }
    Ok(trace)
}

/// Computes the metrics shared by the human report, JSON summary and receipt.
fn build_summary(
    loaded: &LoadedState,
    trace: &[TraceRow<'_>],
    tests: &[TestReportRow<'_>],
    modules: Vec<ModuleSummary>,
    gaps: &TestGaps<'_>,
    consistency_diagnostic_count: usize,
    gate: SemanticReportGate,
) -> AuditSummary {
    let mut languages: BTreeMap<&str, usize> = BTreeMap::new();
    for file in &loaded.inventory.files {
        let count = languages.entry(file.language.as_str()).or_default();
        *count = count.saturating_add(1);
    }

    let clarification_request_count = trace
        .iter()
        .filter(|row| {
            row.classification
                .review_reason
                .as_deref()
                .is_some_and(is_clarification_request_reason)
        })
        .count();
    let clarification_group_count = trace
        .iter()
        .filter_map(|row| {
            row.classification
                .clarification_group
                .as_ref()
                .map(|group| group.id.as_str())
        })
        .collect::<BTreeSet<_>>()
        .len();
    let undecidable_review_count = trace
        .iter()
        .filter(|row| {
            row.classification
                .review_reason
                .as_deref()
                .is_some_and(is_undecidable_review_reason)
        })
        .count();

    AuditSummary {
        schema_version: REPORT_SCHEMA_VERSION,
        status: if gate.review_required || gate.forbidden_shortcut {
            "reviewRequired".to_owned()
        } else {
            "complete".to_owned()
        },
        next_action: if gate.forbidden_shortcut {
            "reinitialize".to_owned()
        } else if gate.review_required {
            "reviewCounterexamples".to_owned()
        } else {
            "complete".to_owned()
        },
        final_response_allowed: !gate.review_required && !gate.forbidden_shortcut,
        semantic_review_required: gate.review_required,
        audit_id: loaded.state.audit_id.clone(),
        snapshot_sha256: loaded.state.snapshot_sha256.clone(),
        content_sha256: loaded.state.content_sha256.clone(),
        index_sha256: loaded.state.index_sha256.clone(),
        tool_version: loaded.state.tool_version.clone(),
        rubric_version: loaded.state.rubric_version.clone(),
        contract_profile_sha256: loaded.state.contract_profile_sha256.clone(),
        judgment_journal_sha256: gate.judgment_journal_sha256,
        repository_root: loaded.inventory.repository_root.clone(),
        repository_revision: loaded.inventory.repository_revision.clone(),
        scope_paths: loaded.inventory.scope_paths.clone(),
        indexed_file_count: loaded.inventory.files.len(),
        selection: loaded.inventory.selection.clone(),
        source_languages: languages
            .into_iter()
            .map(|(name, count)| (name.to_owned(), count))
            .collect(),
        test_count: tests.len(),
        assertion_count: trace.len(),
        module_count: modules.len(),
        classification_counts: classification_counts(trace)
            .into_iter()
            .map(|(name, count)| (name.to_owned(), count))
            .collect(),
        test_perspective_counts: {
            // Each record represents one submitted caller-subject judgment on this assertion.
            // The same test can contribute multiple records, including across different rows.
            let mut counts: BTreeMap<TestPerspective, usize> = BTreeMap::new();
            for row in trace {
                for record in &row.classification.test_perspectives {
                    let count = counts.entry(record.perspective).or_default();
                    *count = count.saturating_add(1);
                }
            }
            counts
        },
        no_counted_assertion_count: gaps.no_counted.len(),
        incidental_only_count: gaps.incidental_only.len(),
        unlinked_assertion_count: trace
            .iter()
            .filter(|row| {
                row.assertion.containing_test_id.is_none() && callers(row).next().is_none()
            })
            .count(),
        fallible_value_check_count: trace
            .iter()
            .filter(|row| row.assertion.kind == "fallibleValueCheck")
            .count(),
        conditional_assertion_count: loaded
            .inventory
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.kind == "conditionalAssertion")
            .count(),
        diagnostic_count: loaded.inventory.diagnostics.len(),
        correction_count: loaded.inventory.corrections.len(),
        consistency_diagnostic_count,
        counterexample_review_count: gate.counterexample_review_count,
        clarification_request_count,
        clarification_group_count,
        undecidable_review_count,
        modules,
    }
}

/// Publishes immutable artifacts and commits the report pointer last.
fn publish_report(
    state_directory: &Path,
    clock: &dyn Clock,
    write_artifacts: impl FnOnce(&Path) -> Result<(), AppError>,
    validate: impl FnOnce() -> Result<(), AppError>,
) -> Result<PathBuf, AppError> {
    require_existing_directory(state_directory)?;
    let publication = output_path(&state_directory.join("reports").join("publication"))?;
    let directory = publication.parent().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Report publication requires a parent directory",
        )
    })?;
    let _publication =
        ResourceLock::open_existing_parent(&publication, LockMode::Exclusive, clock)?;
    validate_committed_report(directory)?;
    let (generation, destination) = allocate_report_directory(directory)?;
    output_path_text(&destination)?;
    write_artifacts(&destination)?;
    let artifacts = report_manifest_artifacts(&destination)?;
    validate()?;

    let manifest = ReportManifest {
        schema_version: REPORT_PUBLICATION_SCHEMA_VERSION,
        generation,
        complete: true,
        artifacts,
    };
    let manifest_bytes = to_vec_pretty(&manifest)?;
    FileTransaction::open_existing_parent(&destination.join("manifest.json"), clock)?
        .write_bytes(&manifest_bytes)?;

    let directory_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Report generation directory must have a UTF-8 name",
            )
        })?
        .to_owned();
    let latest = LatestReport {
        schema_version: REPORT_PUBLICATION_SCHEMA_VERSION,
        generation,
        directory: directory_name,
        manifest_sha256: digest(&manifest_bytes),
    };
    let latest_bytes = to_vec_pretty(&latest)?;
    FileTransaction::open_existing_parent(&directory.join("latest.json"), clock)?
        .write_bytes(&latest_bytes)?;
    Ok(destination)
}

/// Rejects incompatible or malformed committed pointers before new publication work begins.
fn validate_committed_report(directory: &Path) -> Result<(), AppError> {
    let latest_path = directory.join("latest.json");
    match fs::symlink_metadata(&latest_path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Committed report pointer must be a regular file",
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }

    let latest_bytes = fs::read(&latest_path)?;
    let latest: LatestReport = parse_json(&latest_bytes, "committed report pointer")?;
    require_publication_version(latest.schema_version, "committed report pointer")?;
    let expected_directory = format!("generation-{}", latest.generation);
    if latest.directory != expected_directory {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Committed report pointer does not name its generation directory",
        ));
    }

    let generation = directory.join(&latest.directory);
    match fs::symlink_metadata(&generation) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Committed report generation must be a directory",
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Committed report generation is missing",
            ));
        }
        Err(error) => return Err(error.into()),
    }

    let manifest_path = generation.join("manifest.json");
    let manifest_bytes = match fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Committed report manifest is missing",
            ));
        }
        Err(error) => return Err(error.into()),
    };
    let manifest: ReportManifest = parse_json(&manifest_bytes, "committed report manifest")?;
    require_publication_version(manifest.schema_version, "committed report manifest")?;
    if manifest.generation != latest.generation {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Committed report manifest generation does not match its pointer",
        ));
    }
    if !manifest.complete {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Committed report manifest is incomplete",
        ));
    }
    if latest.manifest_sha256 != digest(&manifest_bytes) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Committed report pointer does not match its manifest",
        ));
    }
    Ok(())
}

/// Rejects publication records from an unsupported utility grammar.
fn require_publication_version(version: u32, role: &str) -> Result<(), AppError> {
    if version != REPORT_PUBLICATION_SCHEMA_VERSION {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            format!("Unsupported {role} schema version {version}"),
        ));
    }
    Ok(())
}

/// Allocates a fresh generation directory without replacing retained attempts.
#[expect(
    clippy::create_dir,
    reason = "Publication intentionally creates one fresh immutable generation directory"
)]
fn allocate_report_directory(directory: &Path) -> Result<(usize, PathBuf), AppError> {
    for generation in 1..=usize::MAX {
        let path = directory.join(format!("generation-{generation}"));
        match fs::create_dir(&path) {
            Ok(()) => return Ok((generation, path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::Io,
        "No unused report generation is available",
    ))
}

/// Computes digests from the exact completed artifact files.
fn report_manifest_artifacts(directory: &Path) -> Result<ReportManifestArtifacts, AppError> {
    let digests = REPORT_ARTIFACT_NAMES
        .into_iter()
        .map(|name| {
            let bytes = fs::read(directory.join(name))?;
            Ok::<_, AppError>((name, digest(&bytes)))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let artifact = |name: &str| {
        digests.get(name).cloned().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!("Completed report is missing artifact '{name}'"),
            )
        })
    };
    Ok(ReportManifestArtifacts {
        index_html: artifact("index.html")?,
        details_json: artifact("details.json")?,
        details_markdown: artifact("details.md")?,
        summary_markdown: artifact("summary.md")?,
        summary_json: artifact("summary.json")?,
    })
}

/// Combines native and agent attribution for both human and machine views.
fn callers<'a>(row: &TraceRow<'a>) -> impl Iterator<Item = &'a str> {
    row.assertion
        .containing_test_id
        .iter()
        .map(String::as_str)
        .chain(
            row.assertion
                .calling_test_ids
                .iter()
                .chain(&row.classification.calling_test_ids)
                .map(String::as_str),
        )
}

/// Counts each explicit semantic category without turning it into a quality score.
fn classification_counts(trace: &[TraceRow<'_>]) -> BTreeMap<&'static str, usize> {
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for row in trace {
        for label in &row.classification.labels {
            let count = counts.entry(classification_name(label.kind)).or_default();
            *count = count.saturating_add(1);
        }
    }
    counts
}

/// Returns the wire name for one independently applicable semantic label.
fn classification_name(kind: ClassificationKind) -> &'static str {
    match kind {
        ClassificationKind::Documented => "Documented",
        ClassificationKind::Implicit => "Implicit",
        ClassificationKind::Incidental => "Incidental",
        ClassificationKind::IntentionalIncidental => "IntentionalIncidental",
    }
}

/// Reports the presence of a `Documented` label for the absence metric.
///
/// Module summaries negate this predicate when counting `No explicitly
/// documented promise`, so independently applicable labels still contribute
/// only once to that metric.
fn has_public_documentation(classification: &Classification) -> bool {
    classification
        .labels
        .iter()
        .any(|label| label.kind == ClassificationKind::Documented)
}

/// Shares complete test attribution and coverage between both report formats.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TestReportRow<'a> {
    id: &'a str,
    name: &'a str,
    kind: &'a str,
    language: &'a str,
    path: &'a str,
    line: NonZeroUsize,
    end_line: usize,
    repository_revision: &'a str,
    direct_assertion_ids: BTreeSet<String>,
    shared_assertion_ids: BTreeSet<String>,
    assertion_count: usize,
    incidental_only: bool,
}

/// Retains the rows that explain the two test-level gap counts.
struct TestGaps<'a> {
    no_counted: Vec<&'a TestReportRow<'a>>,
    incidental_only: Vec<&'a TestReportRow<'a>>,
}

impl<'a> TestGaps<'a> {
    /// Selects named gaps once for both the summary counts and Markdown lists.
    fn collect(tests: &'a [TestReportRow<'a>]) -> Self {
        let mut gaps = Self {
            no_counted: Vec::new(),
            incidental_only: Vec::new(),
        };
        for test in tests {
            if test.assertion_count == 0 {
                gaps.no_counted.push(test);
            } else if test.incidental_only {
                gaps.incidental_only.push(test);
            }
        }
        gaps
    }
}

/// Projects final assertion ownership into the complete test inventory.
fn complete_test_inventory(loaded: &LoadedState) -> Result<Vec<TestReportRow<'_>>, AppError> {
    let mut result = Vec::new();
    for membership in test_memberships(loaded)? {
        let direct: BTreeSet<String> = membership
            .direct_assertion_ids
            .into_iter()
            .map(str::to_owned)
            .collect();
        let shared: BTreeSet<String> = membership
            .shared_assertion_ids
            .into_iter()
            .map(str::to_owned)
            .collect();
        let test = membership.test;
        result.push(TestReportRow {
            id: &test.id,
            name: &test.name,
            kind: &test.kind,
            language: &test.language,
            path: &test.path,
            line: test.line,
            end_line: test.end_line,
            repository_revision: &loaded.inventory.repository_revision,
            assertion_count: direct.len().saturating_add(shared.len()),
            direct_assertion_ids: direct,
            shared_assertion_ids: shared,
            incidental_only: membership.gap == Some(TestGap::IncidentalOnly),
        });
    }
    let expected = loaded
        .inventory
        .selection
        .as_ref()
        .map_or(loaded.inventory.tests.len(), |selection| {
            selection.selected_tests.len()
        });
    if result.len() != expected {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Final test inventory does not represent every inventoried test",
        ));
    }
    Ok(result)
}

/// Calculates descriptive contract-evidence rates for each path module.
fn module_summaries(trace: &[TraceRow<'_>]) -> Vec<ModuleSummary> {
    let mut modules: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    for row in trace {
        let module = Path::new(&row.assertion.path).parent().map_or_else(
            || "<root>".to_owned(),
            |path| {
                if path.as_os_str().is_empty() {
                    "<root>".to_owned()
                } else {
                    path.to_string_lossy().replace('\\', "/")
                }
            },
        );
        let value = modules.entry(module).or_default();
        value.0 = value.0.saturating_add(1);
        if !has_public_documentation(row.classification) {
            value.1 = value.1.saturating_add(1);
        }
        if has_only_incidental_labels(row.classification) {
            value.2 = value.2.saturating_add(1);
        }
    }
    modules
        .into_iter()
        .map(
            |(module, (total, undocumented, incidental))| ModuleSummary {
                module,
                assertion_count: total,
                no_explicitly_documented_promise_count: undocumented,
                no_applicable_contract_check_count: incidental,
                no_explicitly_documented_promise_rate: ratio(undocumented, total),
                no_applicable_contract_check_rate: ratio(incidental, total),
            },
        )
        .collect()
}

/// Expresses a finite assertion-site percentage without dividing by zero.
fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        let numerator = f64::from(u32::try_from(numerator).unwrap_or(u32::MAX));
        let denominator = f64::from(u32::try_from(denominator).unwrap_or(u32::MAX));
        numerator * 100.0 / denominator
    }
}

/// Renders a concise human report with denominators and execution diagnostics.
fn render_summary(
    summary: &AuditSummary,
    gaps: &TestGaps<'_>,
    diagnostics: &[ScanDiagnostic],
) -> String {
    let mut output = String::new();
    let audit_id = &summary.audit_id;
    let repository_root = &summary.repository_root;
    let revision = &summary.repository_revision;
    let scope_paths = &summary.scope_paths;
    let modules = &summary.modules;
    let file_count = summary.indexed_file_count;
    output.push_str("# Test audit\n\n");
    _ = writeln!(output, "- Schema version: {}", summary.schema_version);
    _ = writeln!(output, "- Status: {}", summary.status);
    _ = writeln!(output, "- Next action: {}", summary.next_action);
    _ = writeln!(
        output,
        "- Final response allowed: {}\n",
        summary.final_response_allowed
    );
    _ = writeln!(
        output,
        "- Semantic review required: {}",
        summary.semantic_review_required
    );
    _ = writeln!(
        output,
        "- Counterexample review sites: {}\n",
        summary.counterexample_review_count
    );
    _ = writeln!(
        output,
        "Audit: `{audit_id}`  \nSnapshot: `{}`  \nContent digest: `{}`  \nIndex digest: `{}`  \nTool version: `{}`  \nRubric version: `{}`  \nContract profile digest: `{}`  \nJudgment journal digest: `{}`  \nRepository: `{}`  \nRevision: `{revision}`  \nScope: `{}`  \nIndexed files: {file_count}\n",
        summary.snapshot_sha256,
        summary.content_sha256,
        summary.index_sha256,
        summary.tool_version,
        summary.rubric_version,
        summary.contract_profile_sha256,
        summary.judgment_journal_sha256,
        repository_root,
        if scope_paths.is_empty() {
            "<repository>".to_owned()
        } else {
            scope_paths.join(", ")
        }
    );
    if let Some(selection) = &summary.selection {
        _ = writeln!(
            output,
            "Diff selection: base `{}` to head `{}` using `{}` (base ref `{}`, head ref `{}`); changed files: {}; selected live tests: {}; deleted tests: {}.",
            selection.base_revision,
            selection.head_revision,
            selection.comparison,
            selection
                .base_ref
                .as_deref()
                .unwrap_or(&selection.base_revision),
            selection
                .head_ref
                .as_deref()
                .unwrap_or(&selection.head_revision),
            selection.changed_files.len(),
            selection.selected_tests.len(),
            selection.deleted_tests.len()
        );
        for test in &selection.deleted_tests {
            _ = writeln!(
                output,
                "- Deleted test retained only as provenance: `{}` at `{}:{}`.",
                test.name, test.path, test.line
            );
        }
        output.push('\n');
    }
    output.push_str(
        "These rates describe assertion evidence. They are not a test-quality score.\n\n",
    );
    output.push_str("## Coverage summary\n\n");
    _ = writeln!(output, "- Tests: {}", summary.test_count);
    _ = writeln!(output, "- Assertions: {}", summary.assertion_count);
    _ = writeln!(output, "- Modules: {}", summary.module_count);
    _ = writeln!(output, "- Indexed files: {}", summary.indexed_file_count);
    let perspectives = summary
        .test_perspective_counts
        .iter()
        .map(|(perspective, count)| {
            format!(
                "{}: {count}",
                match perspective {
                    TestPerspective::Internal => "internal",
                    TestPerspective::External => "external",
                    TestPerspective::Unresolved => "unresolved",
                }
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    _ = writeln!(
        output,
        "- Test perspective records (per-assertion caller-subject records, not distinct tests): {}",
        if perspectives.is_empty() {
            "none".to_owned()
        } else {
            perspectives
        }
    );
    let languages = summary
        .source_languages
        .iter()
        .map(|(language, count)| format!("{language}: {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    _ = writeln!(
        output,
        "- Source languages: {}\n",
        if languages.is_empty() {
            "none".to_owned()
        } else {
            languages
        }
    );
    _ = writeln!(
        output,
        "- Tests with no counted assertion: {}",
        summary.no_counted_assertion_count
    );
    _ = writeln!(
        output,
        "- Incidental-only tests: {}",
        summary.incidental_only_count
    );
    _ = writeln!(
        output,
        "- Unlinked assertion sites: {}",
        summary.unlinked_assertion_count
    );
    _ = writeln!(
        output,
        "- Fallible-value candidates: {}",
        summary.fallible_value_check_count
    );
    _ = writeln!(
        output,
        "- Conditional assertion diagnostics: {}",
        summary.conditional_assertion_count
    );
    _ = writeln!(output, "- Scan diagnostics: {}", summary.diagnostic_count);
    _ = writeln!(
        output,
        "- Inventory corrections: {}",
        summary.correction_count
    );
    _ = writeln!(
        output,
        "- Consistency diagnostics: {}",
        summary.consistency_diagnostic_count
    );
    _ = writeln!(
        output,
        "- Clarification requests: {}",
        summary.clarification_request_count
    );
    _ = writeln!(
        output,
        "- Clarification groups: {}",
        summary.clarification_group_count
    );
    _ = writeln!(
        output,
        "- Undecidable review sites: {}\n",
        summary.undecidable_review_count
    );
    output.push_str(
        "No explicitly documented promise counts assertion sites with no `Documented` label. \
         No applicable contract check counts sites whose applicable labels are only `Incidental` or \
         `IntentionalIncidental`. Label totals overlap, so they do not add to the assertion denominator.\n\n",
    );
    output.push_str(
        "| Module | Assertions | No explicitly documented promise | No applicable contract check |\n",
    );
    output.push_str("| --- | ---: | ---: | ---: |\n");
    let total = modules
        .iter()
        .map(|module| module.assertion_count)
        .sum::<usize>();
    let undocumented = modules
        .iter()
        .map(|module| module.no_explicitly_documented_promise_count)
        .sum::<usize>();
    let incidental = modules
        .iter()
        .map(|module| module.no_applicable_contract_check_count)
        .sum::<usize>();
    _ = writeln!(
        output,
        "| Total | {total} | {undocumented}/{total} ({:.1}%) | {incidental}/{total} ({:.1}%) |",
        ratio(undocumented, total),
        ratio(incidental, total)
    );
    for module in modules {
        _ = writeln!(
            output,
            "| {} | {} | {}/{} ({:.1}%) | {}/{} ({:.1}%) |",
            escape_table(&module.module),
            module.assertion_count,
            module.no_explicitly_documented_promise_count,
            module.assertion_count,
            module.no_explicitly_documented_promise_rate,
            module.no_applicable_contract_check_count,
            module.assertion_count,
            module.no_applicable_contract_check_rate
        );
    }
    output.push_str("\n## Classification totals\n\n");
    for name in [
        "Documented",
        "Implicit",
        "Incidental",
        "IntentionalIncidental",
    ] {
        _ = writeln!(
            output,
            "- {name}: {}/{total}",
            summary
                .classification_counts
                .get(name)
                .copied()
                .unwrap_or_default()
        );
    }
    output.push_str("\nDefinitions:\n\n");
    output
        .push_str("- `No explicitly documented promise = no Documented label` assertion sites.\n");
    output.push_str(
        "- `No applicable contract check = only Incidental or IntentionalIncidental labels` assertion sites.\n",
    );
    output.push('\n');

    output.push_str("## Tests with only incidental checks or no counted assertions\n\n");
    _ = writeln!(
        output,
        "Incidental-only tests: {}\n",
        gaps.incidental_only.len()
    );
    _ = writeln!(
        output,
        "Tests with no counted assertion: {}\n",
        gaps.no_counted.len()
    );
    for test in &gaps.incidental_only {
        _ = writeln!(
            output,
            "- `{}` (`{}` at line {}) has only incidental checks.\n",
            test.name, test.path, test.line
        );
    }
    for test in &gaps.no_counted {
        _ = writeln!(
            output,
            "- `{}` (`{}` at line {}) has no counted assertion.\n",
            test.name, test.path, test.line
        );
    }
    if diagnostics.is_empty() {
        output.push_str("\n## Diagnostics\n\nNo scan diagnostics.\n");
    } else {
        output.push_str("\n## Diagnostics\n\n");
        for diagnostic in diagnostics {
            _ = writeln!(
                output,
                "- `{}` at `{}`{}: {}\n",
                diagnostic.kind,
                diagnostic.path,
                diagnostic
                    .line
                    .map(|line| format!(":{line}"))
                    .unwrap_or_default(),
                diagnostic.detail
            );
        }
    }
    output
}

/// Supplies the complete evidence set for one human detail rendering.
#[derive(Clone, Copy)]
struct DetailRender<'a> {
    audit_id: &'a str,
    repository_root: &'a str,
    revision: &'a str,
    scope_paths: &'a [String],
    tests: &'a [TestReportRow<'a>],
    trace: &'a [TraceRow<'a>],
    diagnostics: &'a [ScanDiagnostic],
    corrections: &'a [InventoryCorrection],
    consistency_diagnostics: &'a [ConsistencyDiagnostic],
}

/// Renders the complete human-readable companion to `details.json`.
fn render_details(input: &DetailRender<'_>) -> Result<String, AppError> {
    let DetailRender {
        audit_id,
        repository_root,
        revision,
        scope_paths,
        tests,
        trace,
        diagnostics,
        corrections,
        consistency_diagnostics,
    } = *input;
    let mut output = String::new();
    _ = writeln!(
        output,
        "# Test audit details\n\nAudit: `{audit_id}`  \nRepository: `{repository_root}`  \nRevision: `{revision}`  \nScope: `{}`\n",
        if scope_paths.is_empty() {
            "<repository>".to_owned()
        } else {
            scope_paths.join(", ")
        }
    );
    output.push_str("\n## Assertion trace\n\n");
    for row in trace {
        let callers: BTreeSet<_> = callers(row).collect();
        let labels = row
            .classification
            .labels
            .iter()
            .map(|label| classification_name(label.kind))
            .collect::<Vec<_>>()
            .join(", ");
        _ = writeln!(
            output,
            "### {} — {} — `{}:{}`\n",
            row.assertion.id, labels, row.assertion.path, row.assertion.line
        );
        _ = writeln!(
            output,
            "- Actual outcome: {}",
            row.classification.actual_outcome
        );
        for label in &row.classification.labels {
            _ = writeln!(
                output,
                "- Label: {} (observed fact: {}; evidence: {:?}; rationale: {})",
                classification_name(label.kind),
                label.observed_fact,
                label.evidence_status,
                label.rationale
            );
            if let Some(reason) = &label.incidental_reason {
                _ = writeln!(output, "  - Incidental reason: {reason}");
            }
            if let Some(clause) = &label.decisive_clause {
                _ = writeln!(output, "  - Decisive clause: {clause}");
            }
            if let Some(strength) = &label.observation_strength {
                _ = writeln!(output, "  - Observation strength: {strength}");
            }
            if let Some(counterexample) = &label.passing_counterexample {
                _ = writeln!(output, "  - Passing counterexample: {counterexample}");
            }
            for citation in &label.citations {
                _ = writeln!(
                    output,
                    "  - Citation: `{}:{}` — {}",
                    citation.path, citation.line, citation.excerpt
                );
            }
        }
        _ = writeln!(
            output,
            "- Source: {}",
            row.assertion.expression.replace('\n', " ")
        );
        _ = writeln!(
            output,
            "- Calling tests: {}",
            if callers.is_empty() {
                "none".to_owned()
            } else {
                callers.into_iter().collect::<Vec<_>>().join(", ")
            }
        );
        for perspective in &row.classification.test_perspectives {
            _ = writeln!(
                output,
                "- Calling test: {} · Tested subject: {} · Perspective relative to that subject: {:?}",
                perspective.test_id, perspective.subject_scope_id, perspective.perspective
            );
        }
        if let Some(reason) = &row.classification.unlinked_reason {
            _ = writeln!(output, "- Unlinked reason: {reason}");
        }
        if let Some(reason) = &row.classification.unresolved_caller_reason {
            _ = writeln!(output, "- Unresolved caller candidate: {reason}");
        }
        if let Some(reason) = &row.classification.review_reason {
            _ = writeln!(output, "- Review reason: {reason}");
        }
        for evidence in &row.assertion.caller_evidence {
            _ = writeln!(
                output,
                "- Native caller evidence ({}): `{}` `{}:{}`",
                evidence.kind, evidence.test_id, evidence.path, evidence.line
            );
        }
        for candidate in &row.assertion.unresolved_caller_candidates {
            _ = writeln!(
                output,
                "- Unresolved caller candidate: `{}` `{}:{}` {}",
                candidate.test_id, candidate.path, candidate.line, candidate.expression
            );
        }
        output.push('\n');
    }

    output.push_str("## Test inventory\n\n");
    for test in tests {
        _ = writeln!(
            output,
            "- `{}`: {} (`{}:{}`), direct={}, shared={}, incidentalOnly={}\n",
            test.id,
            test.name,
            test.path,
            test.line,
            to_string(&test.direct_assertion_ids)?,
            to_string(&test.shared_assertion_ids)?,
            test.incidental_only
        );
    }

    output.push_str("\n## Diagnostics\n\n");
    if diagnostics.is_empty() {
        output.push_str("No scan diagnostics.\n");
    } else {
        for diagnostic in diagnostics {
            _ = writeln!(
                output,
                "- `{}` at `{}`{}: {}",
                diagnostic.kind,
                diagnostic.path,
                diagnostic
                    .line
                    .map(|line| format!(":{line}"))
                    .unwrap_or_default(),
                diagnostic.detail
            );
        }
    }
    output.push_str("\n## Inventory corrections\n\n");
    if corrections.is_empty() {
        output.push_str("No inventory corrections.\n");
    } else {
        for correction in corrections {
            _ = writeln!(
                output,
                "- `{}` at `{}:{}-{}` ({}, {}): {}",
                correction.assertion_id,
                correction.path,
                correction.line,
                correction.end_line,
                to_string(&correction.candidate_role)?,
                to_string(&correction.candidate_disposition)?,
                correction.reason
            );
        }
    }
    output.push_str("\n## Consistency diagnostics\n\n");
    if consistency_diagnostics.is_empty() {
        output.push_str("No consistency diagnostics.\n");
    } else {
        for diagnostic in consistency_diagnostics {
            _ = writeln!(
                output,
                "- `{}` / {} ({}): {}",
                diagnostic.priority,
                diagnostic.kind,
                diagnostic.assertion_ids.join(", "),
                diagnostic.detail
            );
        }
    }
    Ok(output)
}

/// Flags review patterns without changing semantic judgments or rates.
/// Validates a bounded attestation for the native counterexample sample.
fn validate_semantic_review(
    path: &Path,
    loaded: &LoadedState,
    diagnostics: &[ConsistencyDiagnostic],
) -> Result<SemanticReview, AppError> {
    let required = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.kind == "counterexampleReviewSample")
        .flat_map(|diagnostic| diagnostic.assertion_ids.iter())
        .cloned()
        .collect::<BTreeSet<_>>();
    if required.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Semantic review is not required for this assertion set",
        ));
    }
    // Do not open a known nonregular file: opening a FIFO could block.
    if !path
        .metadata()
        .map_err(|error| {
            ss_ai_runtime::caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Cannot inspect semantic review '{}'", path.display()),
                error,
            )
        })?
        .is_file()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Semantic review must be a regular file",
        ));
    }
    let file = File::open(path).map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot open semantic review '{}'", path.display()),
            error,
        )
    })?;
    let metadata = file.metadata().map_err(|error| {
        ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Cannot inspect semantic review '{}'", path.display()),
            error,
        )
    })?;
    if !metadata.is_file() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Semantic review must be a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_SEMANTIC_REVIEW_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| {
            ss_ai_runtime::caused_by(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Cannot read semantic review '{}'", path.display()),
                error,
            )
        })?;
    if bytes.len() > usize::try_from(MAX_SEMANTIC_REVIEW_BYTES)? {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Semantic review exceeds the bounded input size",
        ));
    }
    let review: SemanticReview = parse_json(&bytes, "semantic review")?;
    let journal_sha256 = judgment_journal_digest(loaded)?;
    if review.schema_version != 1
        || review.audit_id != loaded.state.audit_id
        || review.snapshot_sha256 != loaded.state.snapshot_sha256
        || review.journal_sha256 != journal_sha256
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleState,
            "Semantic review does not match this audit, snapshot, and accepted judgment journal",
        ));
    }

    let mut reviewed = BTreeSet::new();
    for entry in &review.reviews {
        if !required.contains(&entry.assertion_id) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Semantic review contains assertion '{}' outside the required counterexample sample",
                    entry.assertion_id
                ),
            ));
        }
        if entry.counterexample.trim().is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Semantic review assertion '{}' requires a concrete counterexample",
                    entry.assertion_id
                ),
            ));
        }
        if entry.disposition != "retained" {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!(
                    "Semantic review assertion '{}' has disposition '{}'; initialize a fresh audit when the judgment changes",
                    entry.assertion_id, entry.disposition
                ),
            ));
        }
        if !reviewed.insert(entry.assertion_id.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Semantic review repeats an assertion",
            ));
        }
    }
    if reviewed != required {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Semantic review must cover every assertion in the native counterexample sample",
        ));
    }
    Ok(review)
}

/// Binds semantic review to the exact accepted classification journal.
fn judgment_journal_digest(loaded: &LoadedState) -> Result<String, AppError> {
    Ok(digest(&to_vec_pretty(loaded.journal.rows())?))
}

/// Prevents a separate review path from aliasing the retained state record.
fn reject_review_alias(input: &Path, retained: &Path) -> Result<(), AppError> {
    let input = fs::canonicalize(input)?;
    if retained.exists() {
        let retained = fs::canonicalize(retained)?;
        if retained == input {
            return Ok(());
        }
    }
    reject_input_alias(retained, &[&input])
}

fn consistency_diagnostics(
    trace: &[TraceRow<'_>],
    profile: Option<&ContractProfile>,
) -> Vec<ConsistencyDiagnostic> {
    let profile_backed = profile.is_some();
    let mut diagnostics = Vec::new();
    for row in trace {
        if let Some(reason) = &row.classification.review_reason {
            diagnostics.push(ConsistencyDiagnostic {
                priority: "medium".to_owned(),
                kind: "manualClarificationReview".to_owned(),
                assertion_ids: vec![row.assertion.id.clone()],
                detail: format!(
                    "Classification remains unchanged while manual review requests clarification: {reason}"
                ),
            });
        }
    }
    let clarification_request_count = trace
        .iter()
        .filter(|row| {
            row.classification
                .review_reason
                .as_deref()
                .is_some_and(is_clarification_request_reason)
        })
        .count();
    let implicit_ids = trace
        .iter()
        .filter(|row| {
            row.classification.labels.iter().any(|label| {
                label.kind == ClassificationKind::Implicit
                    || label.evidence_status == EvidenceStatus::Ambiguous
            })
        })
        .map(|row| row.assertion.id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let has_unresolved_profile = profile.is_some_and(|profile| !profile.unresolved.is_empty());
    if clarification_request_count == 0 && (!implicit_ids.is_empty() || has_unresolved_profile) {
        let detail = match (!implicit_ids.is_empty(), has_unresolved_profile) {
            (true, true) => {
                "Audit has Implicit assertions and unresolved contract-profile authorities but recorded 0 clarification requests; verify whether actionable documentation gaps or undecidable evidence items were omitted"
            }
            (true, false) => {
                "Audit has Implicit assertions but recorded 0 clarification requests; verify whether actionable documentation gaps or undecidable evidence items were omitted"
            }
            (false, true) => {
                "Contract profile records unresolved authority items but the audit recorded 0 clarification requests; verify whether affected assertions need clarification or undecidable review"
            }
            (false, false) => unreachable!(),
        };
        diagnostics.push(ConsistencyDiagnostic {
            priority: "high".to_owned(),
            kind: "missingClarificationRequests".to_owned(),
            assertion_ids: implicit_ids,
            detail: detail.to_owned(),
        });
    }
    let mut by_rationale: BTreeMap<&str, Vec<&TraceRow<'_>>> = BTreeMap::new();
    let mut by_expression: BTreeMap<&str, Vec<&TraceRow<'_>>> = BTreeMap::new();
    for row in trace {
        for label in &row.classification.labels {
            by_rationale
                .entry(label.rationale.as_str())
                .or_default()
                .push(row);
        }
        by_expression
            .entry(row.assertion.expression.as_str())
            .or_default()
            .push(row);
    }
    for (rationale, rows) in &by_rationale {
        let assertion_ids = row_ids(rows);
        let predicates = rows
            .iter()
            .map(|row| row.assertion.expression.as_str())
            .collect::<BTreeSet<_>>();
        if predicates.len() > 1 {
            diagnostics.push(ConsistencyDiagnostic {
                priority: "medium".to_owned(),
                kind: "sharedRationaleDifferentPredicates".to_owned(),
                assertion_ids: row_ids(rows),
                detail: "One rationale explains different source predicates; verify that its contract claim applies to each".to_owned(),
            });
        }
        let classifications = rows
            .iter()
            .map(|row| {
                row.classification
                    .labels
                    .iter()
                    .map(|label| label.kind)
                    .collect::<Vec<_>>()
            })
            .collect::<BTreeSet<_>>();
        // These are pragmatic noise filters rather than calibrated quality
        // bounds. A small repeated rationale is often ordinary copy, while a
        // short sentence reused across at least five sites in one uniform
        // classification set is more likely to warrant a discriminating detail.
        if assertion_ids.len() >= 5
            && classifications.len() == 1
            && rationale.chars().count() <= 120
        {
            diagnostics.push(ConsistencyDiagnostic {
                priority: "medium".to_owned(),
                kind: "repeatedShortRationale".to_owned(),
                assertion_ids,
                detail: "This short rationale repeats across many sites; add the discriminating operation, condition, or permitted alternative before relying on it".to_owned(),
            });
        }
    }
    for rows in by_expression.values() {
        let classifications = rows
            .iter()
            .map(|row| {
                row.classification
                    .labels
                    .iter()
                    .map(|label| label.kind)
                    .collect::<Vec<_>>()
            })
            .collect::<BTreeSet<_>>();
        if classifications.len() > 1 {
            diagnostics.push(ConsistencyDiagnostic {
                priority: "high".to_owned(),
                kind: "samePredicateDifferentClassifications".to_owned(),
                assertion_ids: row_ids(rows),
                detail: "The same predicate has different classifications; record the distinct applicability condition".to_owned(),
            });
        }
    }

    let mut by_citation: BTreeMap<(&str, NonZeroUsize, NonZeroUsize), Vec<&TraceRow<'_>>> =
        BTreeMap::new();
    for row in trace {
        for label in &row.classification.labels {
            for citation in &label.citations {
                by_citation
                    .entry((citation.path.as_str(), citation.line, citation.end_line))
                    .or_default()
                    .push(row);
            }
        }
    }
    for rows in by_citation.values() {
        let classifications = rows
            .iter()
            .map(|row| {
                row.classification
                    .labels
                    .iter()
                    .map(|label| label.kind)
                    .collect::<Vec<_>>()
            })
            .collect::<BTreeSet<_>>();
        let predicates = rows
            .iter()
            .map(|row| row.assertion.expression.as_str())
            .collect::<BTreeSet<_>>();
        if classifications.len() > 1 {
            diagnostics.push(ConsistencyDiagnostic {
                priority: "high".to_owned(),
                kind: "citationSupportsConflictingClassifications".to_owned(),
                assertion_ids: row_ids(rows),
                detail: "One evidence range supports conflicting classifications; verify subject, conditions, and extracted facts".to_owned(),
            });
        }
        // Three distinct predicates is a pragmatic cutoff: it avoids warning
        // for ordinary supporting reuse while surfacing evidence asked to carry
        // several unrelated operation-specific relationships.
        if predicates.len() >= 3 {
            diagnostics.push(ConsistencyDiagnostic {
                priority: "medium".to_owned(),
                kind: "broadCitationReuse".to_owned(),
                assertion_ids: row_ids(rows),
                detail: "One evidence range supports several different predicates; verify each operation-specific relationship".to_owned(),
            });
        }
    }
    for row in trace {
        let (kind, detail) = match row.classification.judgment_basis {
            JudgmentBasis::PredicateEvidence => continue,
            JudgmentBasis::PathPrediction => (
                "pathPredictedJudgment",
                "The submitted semantic label was predicted from source location rather than the predicate and governing clause; rerun semantic review",
            ),
            JudgmentBasis::Template => (
                "templatedJudgment",
                "The submitted semantic rationale came from a template rather than independent predicate calibration; rerun semantic review",
            ),
        };
        diagnostics.push(ConsistencyDiagnostic {
            priority: "high".to_owned(),
            kind: kind.to_owned(),
            assertion_ids: vec![row.assertion.id.clone()],
            detail: detail.to_owned(),
        });
    }
    if profile_backed {
        let mut review_candidates = trace
            .iter()
            .filter(|row| {
                row.classification
                    .labels
                    .iter()
                    .any(|label| label.citations.is_empty())
            })
            .map(|row| row.assertion.id.clone())
            .collect::<BTreeSet<_>>();
        for diagnostic in &diagnostics {
            if matches!(
                diagnostic.kind.as_str(),
                "sharedRationaleDifferentPredicates" | "repeatedShortRationale"
            ) {
                review_candidates.extend(diagnostic.assertion_ids.iter().cloned());
            }
        }
        let sample = counterexample_review_sample(trace, &review_candidates);
        if !sample.is_empty() {
            diagnostics.push(ConsistencyDiagnostic {
                priority: "medium".to_owned(),
                kind: "counterexampleReviewSample".to_owned(),
                assertion_ids: sample,
                detail: "Review a concrete contract-conforming alternative for these evidence-free or template-shaped judgments before semantic completion; the label remains unchanged by sampling".to_owned(),
            });
        }
    }
    diagnostics.sort_by(|left, right| {
        (
            priority_rank(&left.priority),
            &left.kind,
            &left.assertion_ids,
            &left.detail,
        )
            .cmp(&(
                priority_rank(&right.priority),
                &right.kind,
                &right.assertion_ids,
                &right.detail,
            ))
    });
    diagnostics.dedup_by(|left, right| {
        left.kind == right.kind && left.assertion_ids == right.assertion_ids
    });
    diagnostics
}

/// Selects a bounded sample across modules and label combinations.
fn counterexample_review_sample(
    trace: &[TraceRow<'_>],
    candidates: &BTreeSet<String>,
) -> Vec<String> {
    let mut groups: BTreeMap<(String, Vec<ClassificationKind>), VecDeque<String>> = BTreeMap::new();
    for row in trace {
        if !candidates.contains(&row.assertion.id) {
            continue;
        }
        let module = Path::new(&row.assertion.path).parent().map_or_else(
            || "<root>".to_owned(),
            |path| {
                if path.as_os_str().is_empty() {
                    "<root>".to_owned()
                } else {
                    path.to_string_lossy().replace('\\', "/")
                }
            },
        );
        let kinds = row
            .classification
            .labels
            .iter()
            .map(|label| label.kind)
            .collect();
        groups
            .entry((module, kinds))
            .or_default()
            .push_back(row.assertion.id.clone());
    }
    let mut sample = Vec::new();
    while sample.len() < MAX_RECEIPT_GAP_IDENTITIES {
        let mut added = false;
        for values in groups.values_mut() {
            if let Some(id) = values.pop_front() {
                sample.push(id);
                added = true;
                if sample.len() == MAX_RECEIPT_GAP_IDENTITIES {
                    break;
                }
            }
        }
        if !added {
            break;
        }
    }
    sample
}

/// Orders actionable consistency defects before advisory sampling prompts.
fn priority_rank(priority: &str) -> usize {
    match priority {
        "high" => 0,
        "medium" => 1,
        _ => 2,
    }
}

/// Returns stable source-site identities for one consistency warning.
fn row_ids(rows: &[&TraceRow<'_>]) -> Vec<String> {
    rows.iter()
        .map(|row| row.assertion.id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Escapes table delimiters in Markdown without changing the report data.
fn escape_table(value: &str) -> String {
    value.replace('|', "&#124;")
}

#[cfg(test)]
mod tests {
    use ss_ai_runtime::{ErrorKind, SystemClock, classification};

    use super::report;

    #[test]
    fn report_publication_does_not_create_a_missing_state_directory() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("mistyped-session");

        let error = report(&missing, &SystemClock::default()).unwrap_err();

        assert_eq!(classification(&error), ErrorKind::InvalidInput);
        assert!(error.to_string().contains("typos"));
        assert!(!missing.exists());
    }

    #[test]
    fn report_preserves_invalid_state_for_an_existing_directory_without_state() {
        let state = tempfile::tempdir().unwrap();

        let error = report(state.path(), &SystemClock::default()).unwrap_err();

        assert_eq!(classification(&error), ErrorKind::InvalidState);
        assert!(error.to_string().contains("Required audit file is missing"));
    }
}
