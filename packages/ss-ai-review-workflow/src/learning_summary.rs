//! Builds a compact, evidence-preserving Phase 9 learning summary.
#![allow(
    clippy::indexing_slicing,
    reason = "Workflow records are schema-validated before their fixed fields are indexed"
)]
#![allow(
    clippy::arithmetic_side_effects,
    reason = "Learning counters are bounded by the loaded records and checked schema arrays"
)]
#![allow(
    clippy::module_name_repetitions,
    reason = "The public names identify the learning-summary CLI contract"
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf, absolute};

use ohno::AppError;
use serde::Serialize;
use serde_json::{Value, json};
use ss_ai_review_context::{parse_workflow_json, read_diagnostics_summary};
use ss_ai_runtime::{Clock, FileTransaction, fail, read_bytes};

use crate::audit;
use crate::findings;
use crate::focus_area_map;
use crate::instruction_sources;
use crate::review_work;

/// Inputs for one Phase 9 learning evidence projection.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::exhaustive_structs,
    reason = "This application-internal operation is constructed directly"
)]
pub struct LearningSummaryOptions<'a> {
    /// Session containing review artifacts and input diagnostics.
    pub session_state: &'a Path,
    /// Review-work authority, or the conventional path when omitted.
    pub manifest_path: Option<&'a Path>,
    /// Human audit decision journal, or the conventional path when omitted.
    pub audit_decisions_path: Option<&'a Path>,
    /// Audit feedback journal, or the conventional path when omitted.
    pub audit_feedback_path: Option<&'a Path>,
    /// Consolidated findings artifact, or the conventional path when omitted.
    pub findings_path: Option<&'a Path>,
    /// Optional durable output for the complete summary.
    pub output_path: Option<&'a Path>,
}

/// Complete schema-v1 learning evidence emitted for Phase 9.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_structs,
    reason = "This application-internal record has a fixed public wire contract"
)]
pub struct LearningSummary {
    /// Version of the learning summary record.
    pub schema_version: u32,
    /// Absolute review session path.
    pub session_state: String,
    /// Whether Phase 9 has evidence requiring targeted analysis.
    pub has_learning_signals: bool,
    /// Counts of the signal families that triggered analysis.
    pub signal_counts: Value,
    /// Missing evidence that prevents stronger negative claims.
    pub evidence_gaps: Vec<String>,
    /// Projection of manifest assignments and instruction provenance.
    pub manifest_mapping: Value,
    /// Deduplicated human decisions, feedback, and removals.
    pub audit_summary: AuditSummary,
    /// Observable workflow defects and incomplete work.
    pub process_defects: Value,
}

/// Compact audit evidence enriched with the retained findings artifact identity.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::exhaustive_structs,
    reason = "This application-internal record has a fixed public wire contract"
)]
pub struct AuditSummary {
    /// Exact consolidated findings artifact read by the learning projection, when retained.
    pub findings_path: Option<String>,
    /// Latest decision counts grouped by verdict.
    pub decisions_by_verdict: BTreeMap<String, usize>,
    /// Human verdicts with consolidated-finding attribution.
    pub human_decisions: Vec<Value>,
    /// Feedback grouped by audit response.
    pub feedback_by_response: Vec<Value>,
    /// Removed findings retained with their removal records.
    pub removed_findings: Vec<Value>,
}

/// Process evidence derived from one validated review manifest.
struct ManifestProjection {
    mapping: Value,
    incomplete_reviewers: Vec<Value>,
    unclaimed_queue_items: Vec<Value>,
    completed_pending_writeups: Vec<Value>,
}

/// Projects durable review evidence without inferring unavailable history.
pub fn build_learning_summary(
    options: &LearningSummaryOptions<'_>,
    clock: &dyn Clock,
) -> Result<LearningSummary, AppError> {
    let session = options.session_state.to_path_buf();
    let manifest_path = options.manifest_path.map_or_else(
        || session.join("review-work/manifest.json"),
        Path::to_path_buf,
    );
    let decisions_path = options
        .audit_decisions_path
        .map_or_else(|| session.join("audit-decisions.json"), Path::to_path_buf);
    let feedback_path = options
        .audit_feedback_path
        .map_or_else(|| session.join("audit-feedback.json"), Path::to_path_buf);
    let findings_path = options
        .findings_path
        .map_or_else(|| session.join("findings.json"), Path::to_path_buf);
    let output_path = options.output_path.map(Path::to_path_buf);
    let mut evidence_paths = vec![
        manifest_path.clone(),
        decisions_path.clone(),
        feedback_path.clone(),
        findings_path.clone(),
        session.join(instruction_sources::PERSISTED_SNAPSHOT),
        session.join("focus-area-source-identity.json"),
    ];
    let protected_trees = [session.join("instruction-set-source")];
    evidence_paths.extend(input_diagnostics_paths(&session)?);
    reject_output_aliases(output_path.as_deref(), &evidence_paths, &protected_trees)?;

    let mut evidence_gaps = vec!["coordinator-retry-history-not-persisted".to_owned()];
    let manifest = if manifest_path.try_exists()? {
        Some(
            review_work::read_manifest(&manifest_path, clock)?
                .as_value()
                .clone(),
        )
    } else {
        None
    };
    if let Some(manifest) = manifest.as_ref() {
        evidence_paths.extend(manifest_evidence_paths(manifest));
    }
    let snapshot = instruction_sources::read_persisted_snapshot(&session, clock)?;
    if snapshot.is_none() {
        evidence_gaps.push("instruction-source-snapshot-not-available".to_owned());
    }
    if let Some(snapshot) = snapshot.as_ref() {
        evidence_paths.extend(snapshot.roots.iter().map(|root| PathBuf::from(&root.path)));
        if let Some(repository_root) = snapshot.repository_root.as_ref() {
            evidence_paths.push(PathBuf::from(&repository_root.path));
        }
    }
    reject_output_aliases(output_path.as_deref(), &evidence_paths, &protected_trees)?;
    let projection = project_manifest(manifest.as_ref(), snapshot.as_ref(), clock)?;

    let findings = if findings_path.try_exists()? {
        let artifact = findings::read_artifact(&findings_path, clock)?;
        findings::validate_consolidated_artifact(&artifact)?;
        Some(artifact)
    } else {
        None
    };
    if findings.is_none() {
        evidence_gaps.push("findings-not-available".to_owned());
    }
    let findings_index = index_findings(findings.as_ref())?;
    let findings_path = if findings.is_some() {
        Some(path_text(&absolute(&findings_path)?)?)
    } else {
        None
    };
    let decisions = audit::read_decisions(&decisions_path, clock)?;
    let feedback = read_optional_json(&feedback_path, clock, 1)?
        .unwrap_or_else(|| json!({"schemaVersion":1,"feedback":[]}));
    audit::validate_feedback(&feedback)?;
    let audit_summary = summarize_audit(
        &decisions,
        &feedback,
        findings.as_ref(),
        &findings_index,
        findings_path,
    )?;

    let diagnostics = read_diagnostics_summary(&session, clock)?;
    if !diagnostics.present {
        evidence_gaps.push("input-diagnostics-not-available".to_owned());
    }
    let mut defect_items = diagnostic_defects(&diagnostics.value);
    if manifest.is_none() {
        evidence_gaps.push("review-work-manifest-not-available".to_owned());
    }
    for reviewer in &projection.incomplete_reviewers {
        defect_items.push(json!({
            "category": "reviewer-incomplete",
            "source": reviewer["reviewerId"],
            "count": 1,
            "detail": "Reviewer detection did not complete"
        }));
    }
    if !projection.unclaimed_queue_items.is_empty() {
        defect_items.push(json!({
            "category": "unclaimed-queue-items",
            "source": "focusAreaQueue",
            "count": projection.unclaimed_queue_items.len(),
            "detail": "Reviewer dispatch queue still contains unclaimed work"
        }));
    }
    for reviewer in &projection.completed_pending_writeups {
        defect_items.push(json!({
            "category": "completed-detection-pending-writeups",
            "source": reviewer["reviewerId"],
            "count": reviewer["pendingWriteupCount"],
            "detail": "Reviewer detection completed while writeups remain pending"
        }));
    }
    let process_defects = json!({
        "inputDiagnostics": {
            "present": diagnostics.present,
            "recordCount": diagnostics.record_count,
            "counts": diagnostics.value["counts"]
        },
        "retryHistoryAvailable": false,
        "unclaimedQueueItems": projection.unclaimed_queue_items,
        "incompleteReviewers": projection.incomplete_reviewers,
        "defectItems": defect_items
    });
    let signal_counts = json!({
        "humanAuditDecisions": audit_summary.human_decisions.len(),
        "auditFeedbackResponses": audit_summary.feedback_by_response.len(),
        "removedFindings": audit_summary.removed_findings.len(),
        "processDefects": defect_items.len()
    });
    let has_learning_signals = signal_counts
        .as_object()
        .is_some_and(|counts| counts.values().any(|count| count.as_u64() != Some(0)));
    let absolute_session = absolute(&session)?;
    let summary = LearningSummary {
        schema_version: 1,
        session_state: path_text(&absolute_session)?,
        has_learning_signals,
        signal_counts,
        evidence_gaps,
        manifest_mapping: projection.mapping,
        audit_summary,
        process_defects,
    };
    if let Some(path) = output_path.as_deref() {
        evidence_paths.extend(input_diagnostics_paths(&session)?);
        reject_output_aliases(Some(path), &evidence_paths, &protected_trees)?;
        let transaction = FileTransaction::open(path, clock)?;
        transaction.write_bytes(&serde_json::to_vec(&summary)?)?;
    }
    Ok(summary)
}

/// Lists the diagnostics records that the recursive learning projection reads.
fn input_diagnostics_paths(session: &Path) -> Result<Vec<PathBuf>, AppError> {
    if session.is_file() {
        return Ok(vec![session.to_path_buf()]);
    }
    if !session.exists() {
        return Ok(Vec::new());
    }

    let mut paths = Vec::new();
    let mut pending = vec![session.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                pending.push(entry.path());
            } else if file_type.is_file() && entry.file_name() == "input-diagnostics.json" {
                paths.push(entry.path());
            }
        }
    }
    Ok(paths)
}

/// Returns every path retained or consumed through a validated review manifest.
fn manifest_evidence_paths(manifest: &Value) -> Vec<PathBuf> {
    let mut paths = [
        "inventoryPath",
        "fileGroupsPath",
        "focusAreaQueuePath",
        "filterManifestPath",
        "filterDecisionsPath",
        "scopePath",
        "overviewPath",
        "repositoryRoot",
    ]
    .into_iter()
    .filter_map(|field| manifest.get(field).and_then(Value::as_str))
    .map(PathBuf::from)
    .collect::<Vec<_>>();

    paths.extend(
        manifest["reviewers"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|reviewer| {
                ["focusArea", "fileGroupQueuePath", "artifactPath"]
                    .into_iter()
                    .filter_map(|field| reviewer.get(field).and_then(Value::as_str))
                    .map(PathBuf::from)
            }),
    );
    paths
}

/// Rejects direct paths and filesystem aliases for every learning evidence input.
fn reject_output_aliases(
    output: Option<&Path>,
    inputs: &[PathBuf],
    protected_trees: &[PathBuf],
) -> Result<(), AppError> {
    let Some(output) = output else {
        return Ok(());
    };
    for input in inputs {
        audit::reject_same_file(output, input)?;
    }
    for tree in protected_trees {
        reject_output_in_tree(output, tree)?;
    }
    Ok(())
}

/// Rejects paths contained in or aliased to an input tree.
fn reject_output_in_tree(output: &Path, tree: &Path) -> Result<(), AppError> {
    audit::reject_same_file(output, tree)?;

    let output_identity = nearest_existing_ancestor_identity(output);
    if let Ok(tree_identity) = fs::canonicalize(tree)
        && output_identity
            .as_ref()
            .is_some_and(|output| output.starts_with(&tree_identity))
    {
        return Err(output_overwrites_input());
    }

    let normalized_output = normalize_path(&absolute(output)?);
    let normalized_tree = normalize_path(&absolute(tree)?);
    if normalized_output.starts_with(&normalized_tree) {
        return Err(output_overwrites_input());
    }
    if !tree.try_exists()? {
        return Ok(());
    }

    let mut pending = vec![tree.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            audit::reject_same_file(output, &path)?;
            if entry.file_type()?.is_dir() {
                pending.push(path);
            }
        }
    }
    Ok(())
}

/// Resolves links through the nearest existing ancestor of a possibly new path.
fn nearest_existing_ancestor_identity(path: &Path) -> Option<PathBuf> {
    let components = path.components().collect::<Vec<_>>();
    let mut identity = if matches!(
        components.first(),
        Some(Component::Prefix(_) | Component::RootDir)
    ) {
        PathBuf::new()
    } else {
        fs::canonicalize(".").ok()?
    };

    // Resolve each existing component before processing later `..` components.
    // Otherwise Windows can collapse `link\..` lexically before opening the
    // link, even when the link points into another directory.
    for component in components {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                identity.push(component.as_os_str());
                if matches!(component, Component::RootDir)
                    && let Ok(canonical) = fs::canonicalize(&identity)
                {
                    identity = canonical;
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                _ = identity.pop();
            }
            Component::Normal(component) => {
                let candidate = identity.join(component);
                if let Ok(canonical) = fs::canonicalize(candidate) {
                    identity = canonical;
                } else {
                    identity.push(component);
                }
            }
        }
    }

    Some(identity)
}

/// Removes dot components for the lexical containment fallback.
fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

/// Identifies an output path that would replace learning evidence.
fn output_overwrites_input() -> AppError {
    fail(
        ss_ai_runtime::ErrorKind::InvalidInput,
        "Output must not overwrite an input",
    )
}

/// Reads an optional strict workflow record, preserving absent evidence.
fn read_optional_json(
    path: &Path,
    clock: &dyn Clock,
    schema_version: u64,
) -> Result<Option<Value>, AppError> {
    let Some(bytes) = read_bytes(path, clock)? else {
        return Ok(None);
    };
    let value = parse_workflow_json(&bytes)?;
    if value["schemaVersion"].as_u64() != Some(schema_version) {
        return Err(invalid(format!(
            "Incompatible workflow record: {}",
            path.display()
        )));
    }
    Ok(Some(value))
}

/// Projects manifest assignments and exact applicability source spans.
fn project_manifest(
    manifest: Option<&Value>,
    snapshot: Option<&instruction_sources::InstructionSourceSnapshot>,
    clock: &dyn Clock,
) -> Result<ManifestProjection, AppError> {
    let Some(manifest) = manifest else {
        return Ok(ManifestProjection {
            mapping: json!({
                "manifestPresent": false,
                "includePreExisting": false,
                "repositoryInstructions": false,
                "sourceRoots": [],
                "repositoryRoot": null,
                "reviewers": []
            }),
            incomplete_reviewers: Vec::new(),
            unclaimed_queue_items: Vec::new(),
            completed_pending_writeups: Vec::new(),
        });
    };
    let mut source_roots = Vec::new();
    if let Some(snapshot) = snapshot {
        source_roots.extend(snapshot.roots.iter().map(
            |root| json!({"prefix":root.prefix,"path":root.path,"fileCount":root.file_count}),
        ));
    }
    let repository_root = snapshot
        .and_then(|snapshot| snapshot.repository_root.as_ref())
        .map(|root| json!({"prefix":root.prefix,"path":root.path,"fileCount":root.file_count}));
    let mut reviewers = Vec::new();
    let mut incomplete = Vec::new();
    let mut completed_pending_writeups = Vec::new();
    for reviewer in manifest["reviewers"]
        .as_array()
        .ok_or_else(|| invalid("Review manifest lacks reviewers"))?
    {
        let focus_path = reviewer["focusArea"]
            .as_str()
            .ok_or_else(|| invalid("Review manifest lacks focusArea"))?;
        let focus = read_text(Path::new(focus_path), clock)?;
        let applicability = focus_area_map::read_applicability(&focus)?;
        let sources = applicability
            .as_ref()
            .map(|value| project_sources(value, snapshot))
            .transpose()?
            .unwrap_or_default();
        reviewers.push(json!({
            "reviewerId": reviewer["reviewerId"],
            "focusAreaId": reviewer["focusAreaId"],
            "focusArea": focus_path,
            "dispatch": reviewer["dispatch"],
            "shardIndex": reviewer["shardIndex"],
            "shardCount": reviewer["shardCount"],
            "artifactPath": reviewer.get("artifactPath"),
            "structuredMetadataPresent": applicability.is_some(),
            "sources": sources
        }));
        if reviewer["dispatch"] == "review" {
            let queue_path = reviewer["fileGroupQueuePath"]
                .as_str()
                .ok_or_else(|| invalid("Review manifest lacks journal path"))?;
            let journal = read_required_json(Path::new(queue_path), clock)?;
            review_work::validate_queue_value(&journal, clock)?;
            let pending_writeup_count = journal["pendingWriteups"]
                .as_array()
                .ok_or_else(|| invalid("Reviewer journal lacks pendingWriteups"))?
                .iter()
                .filter(|item| item["status"] == "pending")
                .count();
            if journal["detectionStatus"] != "complete"
                || journal["failure"].is_string()
                || journal["failure"].as_object().is_some()
            {
                incomplete.push(json!({
                    "reviewerId": reviewer["reviewerId"],
                    "detectionStatus": journal["detectionStatus"],
                    "failure": journal["failure"],
                    "pendingWriteupCount": pending_writeup_count,
                    "repairWriteupCount": journal["repairWriteupIds"].as_array().map_or(0, Vec::len)
                }));
            } else if pending_writeup_count != 0 {
                completed_pending_writeups.push(json!({
                    "reviewerId": reviewer["reviewerId"],
                    "pendingWriteupCount": pending_writeup_count
                }));
            }
        }
    }
    let dispatch = read_required_json(
        Path::new(
            manifest["focusAreaQueuePath"]
                .as_str()
                .ok_or_else(|| invalid("Review manifest lacks dispatch queue"))?,
        ),
        clock,
    )?;
    review_work::validate_queue_value(&dispatch, clock)?;
    if dispatch["kind"] != "focusAreas" {
        return Err(invalid("Review manifest dispatch queue has the wrong kind"));
    }
    let unclaimed_queue_items = dispatch["items"]
        .as_array()
        .ok_or_else(|| invalid("Review manifest dispatch queue lacks items"))?
        .clone();
    Ok(ManifestProjection {
        mapping: json!({
            "manifestPresent": true,
            "includePreExisting": manifest["includePreExisting"],
            "repositoryInstructions": manifest["repositoryInstructions"],
            "sourceRoots": source_roots,
            "repositoryRoot": repository_root,
            "reviewers": reviewers
        }),
        incomplete_reviewers: incomplete,
        unclaimed_queue_items,
        completed_pending_writeups,
    })
}

/// Resolves validated applicability spans into original source provenance.
fn project_sources(
    applicability: &Value,
    snapshot: Option<&instruction_sources::InstructionSourceSnapshot>,
) -> Result<Vec<Value>, AppError> {
    let mut sources = Vec::new();
    for chapter in applicability["chapters"]
        .as_array()
        .ok_or_else(|| invalid("Applicability map lacks chapters"))?
    {
        let chapter_id = chapter["id"]
            .as_str()
            .ok_or_else(|| invalid("Applicability chapter lacks id"))?;
        for span in chapter["sources"]
            .as_array()
            .ok_or_else(|| invalid("Applicability chapter lacks sources"))?
        {
            let root = span["root"]
                .as_str()
                .ok_or_else(|| invalid("Applicability source lacks root"))?;
            let snapshot_path = span["path"]
                .as_str()
                .ok_or_else(|| invalid("Applicability source lacks path"))?
                .replace('\\', "/");
            if snapshot_path
                .split(['/', '\\'])
                .any(|segment| segment.is_empty() || segment == "." || segment == "..")
                || Path::new(&snapshot_path).is_absolute()
                || Path::new(&snapshot_path)
                    .components()
                    .any(|component| !matches!(component, Component::Normal(_)))
            {
                return Err(invalid("Applicability source path escapes its root"));
            }
            let source = if root == "instruction-set-raw" {
                json!({
                    "root": root,
                    "snapshotPath": snapshot_path,
                    "chapterId": chapter_id,
                    "startLine": span["startLine"],
                    "endLine": span["endLine"],
                    "kind": "expanded-reference",
                    "originalPath": null,
                    "provenance": "unresolved"
                })
            } else if snapshot_path == "skill/focus-areas.md" {
                json!({
                    "root": root,
                    "snapshotPath": snapshot_path,
                    "chapterId": chapter_id,
                    "startLine": span["startLine"],
                    "endLine": span["endLine"],
                    "kind": "skill",
                    "originalPath": null,
                    "provenance": "skill"
                })
            } else {
                let kind = if snapshot_path.starts_with("external/") {
                    "external"
                } else if snapshot_path.starts_with("review-repository/") {
                    "review-repository"
                } else {
                    return Err(invalid("Unknown instruction source namespace"));
                };
                let original = snapshot.and_then(|snapshot| {
                    let configured = snapshot
                        .roots
                        .iter()
                        .find(|root| {
                            snapshot_path == root.prefix
                                || snapshot_path
                                    .strip_prefix(&root.prefix)
                                    .is_some_and(|suffix| suffix.starts_with('/'))
                        })
                        .or_else(|| {
                            snapshot.repository_root.as_ref().filter(|root| {
                                snapshot_path == root.prefix
                                    || snapshot_path
                                        .strip_prefix(&root.prefix)
                                        .is_some_and(|suffix| suffix.starts_with('/'))
                            })
                        });
                    configured.map(|root| {
                        let suffix = snapshot_path
                            .strip_prefix(&root.prefix)
                            .unwrap_or_default()
                            .trim_start_matches('/');
                        PathBuf::from(&root.path).join(suffix)
                    })
                });
                let resolved = original.is_some();
                json!({
                    "root": root,
                    "snapshotPath": snapshot_path,
                    "chapterId": chapter_id,
                    "startLine": span["startLine"],
                    "endLine": span["endLine"],
                    "kind": kind,
                    "originalPath": original.map(|path| path.to_string_lossy().into_owned()),
                    "provenance": if resolved { "resolved" } else { "unresolved" }
                })
            };
            sources.push(source);
        }
    }
    Ok(sources)
}

/// Deduplicates audit verdicts and attributes feedback to consolidated findings.
fn summarize_audit(
    decisions: &Value,
    feedback: &Value,
    findings: Option<&Value>,
    findings_index: &BTreeMap<String, Value>,
    findings_path: Option<String>,
) -> Result<AuditSummary, AppError> {
    let mut latest = BTreeMap::new();
    let mut verdict_counts = BTreeMap::new();
    for decision in decisions["decisions"]
        .as_array()
        .ok_or_else(|| invalid("Audit decisions lack decisions"))?
    {
        let finding_id = decision["findingId"]
            .as_str()
            .ok_or_else(|| invalid("Audit decision lacks findingId"))?;
        latest.insert(finding_id.to_owned(), decision.clone());
    }
    let feedback_by_finding = {
        let mut grouped = BTreeMap::<String, Vec<String>>::new();
        for entry in feedback["feedback"]
            .as_array()
            .ok_or_else(|| invalid("Audit feedback lacks feedback"))?
        {
            let finding_id = entry["findingId"]
                .as_str()
                .ok_or_else(|| invalid("Audit feedback lacks findingId"))?;
            let text = entry["text"]
                .as_str()
                .ok_or_else(|| invalid("Audit feedback lacks text"))?;
            grouped
                .entry(finding_id.to_owned())
                .or_default()
                .push(text.to_owned());
        }
        grouped
    };
    let mut human = Vec::new();
    for (finding_id, decision) in latest {
        let verdict = decision["decision"]
            .as_str()
            .ok_or_else(|| invalid("Audit decision lacks decision"))?;
        if !matches!(
            verdict,
            "approved" | "rejected" | "dropped" | "auto-approved" | "needs-audit"
        ) {
            return Err(invalid("Unknown audit decision"));
        }
        *verdict_counts.entry(verdict.to_owned()).or_insert(0_usize) += 1;
        if matches!(verdict, "approved" | "rejected" | "dropped") {
            let attribution = findings_index.get(&finding_id);
            let copied_feedback = decision["feedback"].as_str().is_some_and(|copied| {
                feedback_by_finding
                    .get(finding_id.as_str())
                    .is_some_and(|entries| {
                        (1..=entries.len()).any(|length| {
                            copied
                                == entries
                                    .iter()
                                    .take(length)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join("\n\n")
                        })
                    })
            });
            human.push(json!({
                "findingId": finding_id,
                "decision": verdict,
                "reason": decision["reason"],
                "feedback": if copied_feedback { Value::Null } else { decision["feedback"].clone() },
                "recordedUtc": decision["recordedUtc"],
                "origin": attribution.and_then(|value| value.get("origin")),
                "sourceFindingIds": attribution.and_then(|value| value.get("sourceFindingIds"))
            }));
        }
    }
    let mut grouped = BTreeMap::<String, Vec<Value>>::new();
    for entry in feedback["feedback"]
        .as_array()
        .ok_or_else(|| invalid("Audit feedback lacks feedback"))?
    {
        let response_id = entry["responseId"]
            .as_str()
            .ok_or_else(|| invalid("Audit feedback lacks responseId"))?;
        let finding_id = entry["findingId"]
            .as_str()
            .ok_or_else(|| invalid("Audit feedback lacks findingId"))?;
        let attribution = findings_index.get(finding_id);
        grouped
            .entry(response_id.to_owned())
            .or_default()
            .push(json!({
                "findingId": finding_id,
                "text": entry["text"],
                "origin": attribution.and_then(|value| value.get("origin")),
                "sourceFindingIds": attribution.and_then(|value| value.get("sourceFindingIds"))
            }));
    }
    let feedback_by_response: Vec<_> = grouped
        .into_iter()
        .map(|(response_id, entries)| json!({"responseId": response_id, "entries": entries}))
        .collect();
    let removed = findings
        .and_then(|value| value["removed"].as_array())
        .cloned()
        .unwrap_or_default();
    Ok(AuditSummary {
        findings_path,
        decisions_by_verdict: verdict_counts,
        human_decisions: human,
        feedback_by_response,
        removed_findings: removed,
    })
}

/// Indexes consolidated and removed finding attribution.
fn index_findings(findings: Option<&Value>) -> Result<BTreeMap<String, Value>, AppError> {
    let mut result = BTreeMap::new();
    if let Some(findings) = findings {
        for finding in findings["findings"]
            .as_array()
            .ok_or_else(|| invalid("Consolidated findings lack findings"))?
        {
            let id = finding["id"]
                .as_str()
                .ok_or_else(|| invalid("Finding lacks ID"))?;
            result.insert(id.to_owned(), finding.clone());
        }
        for removed in findings
            .get("removed")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let finding = removed["finding"]
                .as_object()
                .ok_or_else(|| invalid("Removed finding lacks finding"))?;
            let id = finding["id"]
                .as_str()
                .ok_or_else(|| invalid("Removed finding lacks ID"))?;
            result.insert(id.to_owned(), Value::Object(finding.clone()));
        }
    }
    Ok(result)
}

/// Converts nonzero diagnostic counters into flat process defects.
fn diagnostic_defects(diagnostics: &Value) -> Vec<Value> {
    // Cursor restarts are expected workflow cost from authorship batching and
    // capture rebinding, so they remain raw telemetry in inputDiagnostics.counts.
    // Ref: skills/ss-review/docs/implementation.md, "Prepared input commands".
    let details = [
        ("firstReadFailures", "Worker failed an initial bounded read"),
        (
            "malformedQueryFailures",
            "Worker supplied malformed query input",
        ),
        ("repeatedSetupCalls", "Worker repeated assignment setup"),
    ];
    details
        .into_iter()
        .filter_map(|(name, detail)| {
            diagnostics["counts"][name]
                .as_u64()
                .filter(|count| *count != 0)
                .map(|count| {
                    json!({
                        "category": "input-diagnostics",
                        "source": name,
                        "count": count,
                        "detail": detail
                    })
                })
        })
        .collect()
}

/// Reads one required UTF-8 JSON record.
fn read_required_json(path: &Path, clock: &dyn Clock) -> Result<Value, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        invalid(format!(
            "Required workflow record missing: {}",
            path.display()
        ))
    })?;
    parse_workflow_json(&bytes)
}

/// Reads one required UTF-8 text document.
fn read_text(path: &Path, clock: &dyn Clock) -> Result<String, AppError> {
    let bytes = read_bytes(path, clock)?.ok_or_else(|| {
        invalid(format!(
            "Required workflow document missing: {}",
            path.display()
        ))
    })?;
    String::from_utf8(bytes)
        .map_err(|error| invalid(format!("Workflow document is not UTF-8: {error}")))
}

/// Produces an application input error.
fn path_text(path: &Path) -> Result<String, AppError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("Path is not valid Unicode"))
}

/// Classifies malformed learning evidence as invalid input.
fn invalid(message: impl Into<String>) -> AppError {
    fail(ss_ai_runtime::ErrorKind::InvalidInput, message.into())
}
