//! Resolves compact agent rows into canonical semantic classifications.

use std::collections::BTreeMap;

use ohno::AppError;
use serde_json::Value;
use ss_ai_runtime::fail;

use crate::model::{
    AssertionSite, Batch, CLASSIFICATION_SCHEMA_VERSION, CandidateDisposition, Citation,
    Classification, ClassificationBatch, ClassificationKind, ClassificationLabel,
    CompactClassificationLabel, CompactSubmission, CompactSubmissionRow, ContractProfile,
    EvidenceStatus, IndexEntry, JudgmentBasis,
};
use crate::state::{LoadedState, citation_authority, evidence_index, require_audit_version};

/// Marks one exported batch as checked against the active immutable state.
#[derive(Clone, Copy)]
pub(crate) struct ValidatedBatch<'a>(&'a Batch);

/// Binds one exported batch to the active immutable state token.
pub(crate) fn validate_exported_batch<'a>(
    batch: &'a Batch,
    loaded: &LoadedState,
) -> Result<ValidatedBatch<'a>, AppError> {
    require_audit_version(batch.schema_version, "exported assertion batch")?;
    if batch.audit_id != loaded.state.audit_id
        || batch.snapshot_sha256 != loaded.state.snapshot_sha256
        || batch.content_sha256 != loaded.state.content_sha256
        || batch.index_sha256 != loaded.state.index_sha256
        || batch.tool_version != loaded.state.tool_version
        || batch.rubric_version != loaded.state.rubric_version
        || batch.contract_profile_sha256 != loaded.state.contract_profile_sha256
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleState,
            "Exported assertion batch belongs to a different audit snapshot",
        ));
    }
    Ok(ValidatedBatch(batch))
}

/// Resolves compact rows and explicit reuse into one canonical batch.
pub(crate) fn resolve_submission(
    loaded: &LoadedState,
    batch: ValidatedBatch<'_>,
    submission: CompactSubmission,
) -> Result<ClassificationBatch, AppError> {
    let batch = batch.0;
    if submission.rows.len() != batch.assertions.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!(
                "Compact submission has {} rows for {} exported assertions",
                submission.rows.len(),
                batch.assertions.len()
            ),
        ));
    }
    let mut rows = BTreeMap::new();
    for row in submission.rows {
        if row.assertion_id.trim().is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Compact submission row field assertionId must not be empty",
            ));
        }
        if rows.insert(row.assertion_id.clone(), row).is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Compact submission repeats an assertion row",
            ));
        }
    }

    let accepted: BTreeMap<&str, &Classification> = loaded
        .journal
        .rows()
        .iter()
        .map(|classification| (classification.assertion_id.as_str(), classification))
        .collect();
    let assertions: BTreeMap<&str, &AssertionSite> = loaded
        .inventory
        .assertions
        .iter()
        .map(|assertion| (assertion.id.as_str(), assertion))
        .collect();
    let handles = evidence_index(&loaded.state.snapshot_sha256, &loaded.index);
    let mut classifications = Vec::new();
    for exported in &batch.assertions {
        let assertion_id = &exported.assertion.id;
        let row = rows.remove(assertion_id).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                format!("Compact submission is missing exported assertion '{assertion_id}'"),
            )
        })?;
        let assertion = assertions
            .get(assertion_id.as_str())
            .copied()
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    format!("Exported assertion '{assertion_id}' is missing from inventory"),
                )
            })?;
        let classification = resolve_submission_row(
            row,
            assertion,
            &accepted,
            &handles,
            &loaded.index,
            loaded.inventory.contract_profile.as_ref(),
        )?;
        classifications.push(classification);
    }
    if !rows.is_empty() {
        let unexpected = rows.keys().next().cloned().unwrap_or_default();
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            format!("Compact submission row '{unexpected}' is not present in the exported batch"),
        ));
    }
    Ok(ClassificationBatch {
        schema_version: CLASSIFICATION_SCHEMA_VERSION,
        audit_id: batch.audit_id.clone(),
        snapshot_sha256: batch.snapshot_sha256.clone(),
        assertions: classifications,
    })
}

/// Resolves one fresh or explicitly reused compact semantic row.
fn resolve_submission_row(
    mut row: CompactSubmissionRow,
    assertion: &AssertionSite,
    accepted: &BTreeMap<&str, &Classification>,
    handles: &BTreeMap<String, usize>,
    index: &[IndexEntry],
    profile: Option<&ContractProfile>,
) -> Result<Classification, AppError> {
    match row.reuse_from.take() {
        None => resolve_explicit_row(row, assertion, handles, index, profile),
        Some(reuse_from) => resolve_reuse_row(
            row,
            assertion,
            &reuse_from,
            accepted,
            handles,
            index,
            profile,
        ),
    }
}

/// Derives the evidence certainty dictated by the semantic classification.
fn evidence_status(classification: ClassificationKind) -> EvidenceStatus {
    match classification {
        ClassificationKind::Implicit => EvidenceStatus::Ambiguous,
        ClassificationKind::Documented
        | ClassificationKind::Incidental
        | ClassificationKind::IntentionalIncidental => EvidenceStatus::Confirmed,
    }
}

/// Requires the semantic fields to be supplied directly rather than inherited.
fn resolve_explicit_row(
    row: CompactSubmissionRow,
    assertion: &AssertionSite,
    handles: &BTreeMap<String, usize>,
    index: &[IndexEntry],
    profile: Option<&ContractProfile>,
) -> Result<Classification, AppError> {
    let calling_test_ids = resolve_calling_test_ids(
        row.calling_test_ids,
        assertion,
        "Fresh rows for shared assertions require explicit caller attribution",
    )?;
    let labels = row.labels.ok_or_else(|| {
        submission_error(
            &row.assertion_id,
            "labels",
            "The field is required and must describe at least one independently observed relationship",
        )
    })?;
    Ok(Classification {
        assertion_id: row.assertion_id.clone(),
        actual_outcome: required_row_value(row.actual_outcome, &assertion.id, "actualOutcome")?,
        judgment_basis: row.judgment_basis,
        labels: labels
            .into_iter()
            .enumerate()
            .map(|(position, label)| {
                resolve_explicit_label(&row.assertion_id, position, label, handles, index, profile)
            })
            .collect::<Result<Vec<_>, _>>()?,
        calling_test_ids,
        test_perspectives: row.test_perspectives.ok_or_else(|| {
            submission_error(
                &row.assertion_id,
                "testPerspectives",
                "The field is required and must classify every effective caller-subject relationship",
            )
        })?,
        unlinked_reason: row.unlinked_reason,
        unresolved_caller_reason: row.unresolved_caller_reason,
        review_reason: row.review_reason,
        clarification_group: row.clarification_group,
        candidate_role: row.candidate_role,
        candidate_disposition: row
            .candidate_role
            .map(|_| CandidateDisposition::Included),
    })
}

/// Copies only the accepted semantic judgment, with new evidence and callers.
fn resolve_reuse_row(
    row: CompactSubmissionRow,
    assertion: &AssertionSite,
    reuse_from: &str,
    accepted: &BTreeMap<&str, &Classification>,
    handles: &BTreeMap<String, usize>,
    index: &[IndexEntry],
    profile: Option<&ContractProfile>,
) -> Result<Classification, AppError> {
    for (field, present) in [("actualOutcome", row.actual_outcome.is_some())] {
        if present {
            return Err(submission_error(
                &row.assertion_id,
                field,
                format!("The field must be omitted when reuseFrom is '{reuse_from}'"),
            ));
        }
    }
    let calling_test_ids = resolve_calling_test_ids(
        row.calling_test_ids,
        assertion,
        format!("Reuse from '{reuse_from}' requires explicit caller attribution"),
    )?;
    let source = accepted.get(reuse_from).copied().ok_or_else(|| {
        submission_error(
            &row.assertion_id,
            "reuseFrom",
            format!(
                "Previously assessed assertion '{reuse_from}' is not present in the accepted journal; reuseFrom accepts an earlier accepted row, not an unsubmitted row from this batch"
            ),
        )
    })?;
    if source.judgment_basis != JudgmentBasis::PredicateEvidence {
        return Err(submission_error(
            &row.assertion_id,
            "reuseFrom",
            format!(
                "Cannot reuse shortcut-derived judgment from '{reuse_from}'; classify this assertion from predicate evidence"
            ),
        ));
    }
    let replacements = row.labels.ok_or_else(|| {
        submission_error(
            &row.assertion_id,
            "labels",
            format!(
                "Reuse from '{reuse_from}' requires one citation replacement for every source label"
            ),
        )
    })?;
    let labels = resolve_reuse_labels(
        &row.assertion_id,
        reuse_from,
        &source.labels,
        replacements,
        handles,
        index,
        profile,
    )?;
    Ok(Classification {
        assertion_id: row.assertion_id.clone(),
        actual_outcome: source.actual_outcome.clone(),
        judgment_basis: row.judgment_basis,
        labels,
        calling_test_ids,
        test_perspectives: row.test_perspectives.ok_or_else(|| {
            submission_error(
                &row.assertion_id,
                "testPerspectives",
                "The field is required even when semantic labels are reused",
            )
        })?,
        unlinked_reason: row.unlinked_reason,
        unresolved_caller_reason: row.unresolved_caller_reason,
        // Reuse preserves the source clarification judgment when equivalence
        // keeps the same maintainer request. An explicit override must still
        // describe that equivalent request rather than create unrelated intent.
        review_reason: row.review_reason.or_else(|| source.review_reason.clone()),
        clarification_group: row
            .clarification_group
            .or_else(|| source.clarification_group.clone()),
        candidate_role: row.candidate_role,
        candidate_disposition: row.candidate_role.map(|_| CandidateDisposition::Included),
    })
}

/// Resolves exact evidence for every independently authored semantic label.
fn resolve_explicit_label(
    assertion_id: &str,
    position: usize,
    label: CompactClassificationLabel,
    handles: &BTreeMap<String, usize>,
    index: &[IndexEntry],
    profile: Option<&ContractProfile>,
) -> Result<ClassificationLabel, AppError> {
    let field = format!("labels[{position}]");
    let citation_handles = required_string_array(
        label.citation_handles,
        assertion_id,
        &format!("{field}.citationHandles"),
        "The field is required, including an explicit empty array when this label has no citation",
    )?;
    let citations = resolve_citation_handles(
        assertion_id,
        &format!("{field}.citationHandles"),
        &citation_handles,
        handles,
        index,
        profile,
    )?;
    let citation_decisive_clauses = match label.citation_decisive_clauses {
        Some(value) => {
            let clauses = required_string_array(
                Some(value),
                assertion_id,
                &format!("{field}.citationDecisiveClauses"),
                "The field is required",
            )?;
            if !clauses.is_empty() && clauses.len() != citations.len() {
                return Err(submission_error(
                    assertion_id,
                    &format!("{field}.citationDecisiveClauses"),
                    "The field must contain one clause for each citation handle",
                ));
            }
            clauses
        }
        None => Vec::new(),
    };
    Ok(ClassificationLabel {
        kind: label.classification,
        evidence_status: evidence_status(label.classification),
        observed_fact: required_row_value(
            label.observed_fact,
            assertion_id,
            &format!("{field}.observedFact"),
        )?,
        rationale: required_row_value(
            label.rationale,
            assertion_id,
            &format!("{field}.rationale"),
        )?,
        citations,
        inspected_authority_rule_ids: label.inspected_authority_rule_ids.unwrap_or_default(),
        missing_premise: label.missing_premise,
        incidental_reason: label.incidental_reason,
        decisive_clause: label.decisive_clause,
        citation_decisive_clauses,
        observation_strength: label.observation_strength,
        passing_counterexample: label.passing_counterexample,
        claim_scope: label.claim_scope,
    })
}

/// Replaces evidence for every reused label without inheriting source citations.
fn resolve_reuse_labels(
    assertion_id: &str,
    reuse_from: &str,
    source_labels: &[ClassificationLabel],
    replacements: Vec<CompactClassificationLabel>,
    handles: &BTreeMap<String, usize>,
    index: &[IndexEntry],
    profile: Option<&ContractProfile>,
) -> Result<Vec<ClassificationLabel>, AppError> {
    let replacement_count = replacements.len();
    let mut replacements = replacements
        .into_iter()
        .enumerate()
        .map(|(position, replacement)| {
            (
                replacement.observed_fact.clone().ok_or_else(|| {
                    submission_error(
                        assertion_id,
                        &format!("labels[{position}].observedFact"),
                        "Reuse replacements identify source labels by their exact observed fact",
                    )
                }),
                (position, replacement),
            )
        })
        .map(|(fact, replacement)| Ok((fact?, replacement)))
        .collect::<Result<BTreeMap<String, _>, AppError>>()?;
    if replacement_count != source_labels.len() || replacements.len() != replacement_count {
        return Err(submission_error(
            assertion_id,
            "labels",
            format!(
                "Reuse from '{reuse_from}' requires exactly one distinct replacement per source label"
            ),
        ));
    }
    source_labels
        .iter()
        .enumerate()
        .map(|(source_position, source)| {
            let (position, replacement) = replacements
                .remove(&source.observed_fact)
                .ok_or_else(|| {
                    submission_error(
                        assertion_id,
                        &format!("labels[{source_position}].observedFact"),
                        format!(
                            "Reuse from '{reuse_from}' is missing the replacement for observed fact '{}'",
                            source.observed_fact
                        ),
                    )
                })?;
            if replacement.classification != source.kind {
                return Err(submission_error(
                    assertion_id,
                    &format!("labels[{position}].classification"),
                    format!(
                        "Replacement for observed fact '{}' must retain classification '{}'",
                        source.observed_fact,
                        classification_name(source.kind)
                    ),
                ));
            }
            for (field, present) in [
                ("rationale", replacement.rationale.is_some()),
                ("incidentalReason", replacement.incidental_reason.is_some()),
                ("decisiveClause", replacement.decisive_clause.is_some()),
                (
                    "observationStrength",
                    replacement.observation_strength.is_some(),
                ),
                (
                    "passingCounterexample",
                    replacement.passing_counterexample.is_some(),
                ),
                ("claimScope", replacement.claim_scope.is_some()),
                (
                    "inspectedAuthorityRuleIds",
                    replacement.inspected_authority_rule_ids.is_some(),
                ),
                ("missingPremise", replacement.missing_premise.is_some()),
            ] {
                if present {
                    return Err(submission_error(
                        assertion_id,
                        &format!("labels[{position}].{field}"),
                        format!(
                            "The field must be omitted when reusing labels from '{reuse_from}'"
                        ),
                    ));
                }
            }
            let citation_handles = required_string_array(
                replacement.citation_handles,
                assertion_id,
                &format!("labels[{position}].citationHandles"),
                "The field is required for each reused label",
            )?;
            if citation_handles.is_empty() {
                return Err(submission_error(
                    assertion_id,
                    &format!("labels[{position}].citationHandles"),
                    format!("Citation replacement for reuse from '{reuse_from}' must not be empty"),
                ));
            }
            let citations = resolve_citation_handles(
                assertion_id,
                &format!("labels[{position}].citationHandles"),
                &citation_handles,
                handles,
                index,
                profile,
            )?;
            let citation_decisive_clauses = match replacement.citation_decisive_clauses {
                Some(value) => {
                    let clauses = required_string_array(
                        Some(value),
                        assertion_id,
                        &format!("labels[{position}].citationDecisiveClauses"),
                        "The field is required",
                    )?;
                    if !clauses.is_empty() && clauses.len() != citations.len() {
                        return Err(submission_error(
                            assertion_id,
                            &format!("labels[{position}].citationDecisiveClauses"),
                            "The field must contain one clause for each citation handle",
                        ));
                    }
                    clauses
                }
                None if source.citation_decisive_clauses.is_empty() => Vec::new(),
                None if citations == source.citations => {
                    source.citation_decisive_clauses.clone()
                }
                None => {
                    return Err(submission_error(
                        assertion_id,
                        &format!("labels[{position}].citationDecisiveClauses"),
                        "Citation changes for a label with positional decisive clauses require explicit replacement citationDecisiveClauses, or [] to use decisiveClause",
                    ));
                }
            };
            Ok(ClassificationLabel {
                kind: source.kind,
                evidence_status: source.evidence_status,
                observed_fact: source.observed_fact.clone(),
                rationale: source.rationale.clone(),
                citations,
                inspected_authority_rule_ids: source.inspected_authority_rule_ids.clone(),
                missing_premise: source.missing_premise.clone(),
                incidental_reason: source.incidental_reason.clone(),
                decisive_clause: source.decisive_clause.clone(),
                citation_decisive_clauses,
                observation_strength: source.observation_strength.clone(),
                passing_counterexample: source.passing_counterexample.clone(),
                claim_scope: source.claim_scope.clone(),
            })
        })
        .collect()
}

/// Renders a canonical input name for a semantic label.
fn classification_name(kind: ClassificationKind) -> &'static str {
    match kind {
        ClassificationKind::Documented => "Documented",
        ClassificationKind::Implicit => "Implicit",
        ClassificationKind::Incidental => "Incidental",
        ClassificationKind::IntentionalIncidental => "IntentionalIncidental",
    }
}

/// Requires one explicit semantic field and names its compact-row location.
fn required_row_value<T>(value: Option<T>, assertion_id: &str, field: &str) -> Result<T, AppError> {
    value.ok_or_else(|| submission_error(assertion_id, field, "The field is required"))
}

/// Defaults direct-owner rows to native ownership while preserving shared-site attribution.
fn resolve_calling_test_ids(
    value: Option<Value>,
    assertion: &AssertionSite,
    missing_detail: impl Into<String>,
) -> Result<Vec<String>, AppError> {
    if value.is_none() && assertion.containing_test_id.is_some() {
        return Ok(Vec::new());
    }
    required_string_array(value, &assertion.id, "callingTestIds", missing_detail)
}

/// Parses an agent-owned string array after preserving field-level error context.
fn required_string_array(
    value: Option<Value>,
    assertion_id: &str,
    field: &str,
    missing_detail: impl Into<String>,
) -> Result<Vec<String>, AppError> {
    let value =
        value.ok_or_else(|| submission_error(assertion_id, field, missing_detail.into()))?;
    let values = value.as_array().ok_or_else(|| {
        submission_error(
            assertion_id,
            field,
            format!("Expected an array of strings, received {value}"),
        )
    })?;
    values
        .iter()
        .enumerate()
        .map(|(offset, value)| {
            value.as_str().map(str::to_owned).ok_or_else(|| {
                submission_error(
                    assertion_id,
                    &format!("{field}[{offset}]"),
                    format!("Expected a string, received {value}"),
                )
            })
        })
        .collect()
}

/// Resolves one or more snapshot handles to exact immutable citations.
fn resolve_citation_handles(
    assertion_id: &str,
    field: &str,
    handles: &[String],
    evidence: &BTreeMap<String, usize>,
    index: &[IndexEntry],
    profile: Option<&ContractProfile>,
) -> Result<Vec<Citation>, AppError> {
    let mut citations = Vec::new();
    for (offset, handle) in handles.iter().enumerate() {
        if handle.trim().is_empty() {
            return Err(submission_error(
                assertion_id,
                &format!("{field}[{offset}]"),
                format!("Evidence reference '{handle}' must not be empty"),
            ));
        }

        let index_offset = evidence.get(handle).copied().ok_or_else(|| {
            submission_error(
                assertion_id,
                &format!("{field}[{offset}]"),
                format!("Evidence reference '{handle}' is not bound to this audit snapshot"),
            )
        })?;
        let entry = index.get(index_offset).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                format!(
                    "Assertion '{assertion_id}' evidence reference '{handle}' has no index entry"
                ),
            )
        })?;
        citations.push(Citation {
            path: entry.path.clone(),
            line: entry.line,
            end_line: entry.end_line,
            owner: entry.owner.clone(),
            source_role: entry.source_role.clone(),
            excerpt: entry.text.clone(),
            authority_rule_id: citation_authority(profile, entry).map(|rule| rule.id.clone()),
        });
    }
    Ok(citations)
}

/// Names the exact compact input row and field in a recoverable diagnostic.
fn submission_error(assertion_id: &str, field: &str, detail: impl Into<String>) -> AppError {
    fail(
        ss_ai_runtime::ErrorKind::InvalidInput,
        format!(
            "Assertion '{assertion_id}' field '{field}': {}",
            detail.into()
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;

    use jsonschema::draft202012;
    use serde_json::{Value, json};

    use super::resolve_submission_row;
    use crate::model::{AssertionSite, CompactSubmission};

    #[test]
    fn compact_submission_schema_and_parser_enforce_fresh_and_reuse_authority() {
        let schema = crate::schema::generated_contract_schemas()
            .remove("compact-submission")
            .expect("compact-submission schema is generated");
        let validator =
            draft202012::new(&schema).expect("compact-submission schema is valid JSON Schema");
        let fresh = json!({
            "rows": [{
                "assertionId": "A000001",
                "labels": [],
                "actualOutcome": "The predicate observes readiness.",
                "judgmentBasis": "predicateEvidence",
                "testPerspectives": []
            }]
        });
        assert!(validator.is_valid(&fresh));
        assert_native_valid(&fresh);

        for missing in ["labels", "actualOutcome", "testPerspectives"] {
            let payload = remove_row_property(&fresh, missing);
            assert!(
                !validator.is_valid(&payload),
                "JSON Schema unexpectedly accepted fresh row without {missing}: {payload}"
            );
            assert_native_invalid(&payload, &format!("native row without {missing}"));
        }

        let reuse = json!({
            "rows": [{
                "assertionId": "A000001",
                "labels": [],
                "judgmentBasis": "predicateEvidence",
                "testPerspectives": [],
                "reuseFrom": "A000000"
            }]
        });
        assert!(validator.is_valid(&reuse));
        let with_actual_outcome =
            add_row_property(&reuse, "actualOutcome", json!("Reuse inherits this value."));
        assert!(
            !validator.is_valid(&with_actual_outcome),
            "JSON Schema unexpectedly accepted actualOutcome on a reused row"
        );
        assert_native_invalid(&with_actual_outcome, "native reused row with actualOutcome");
    }

    fn assertion() -> AssertionSite {
        AssertionSite {
            id: "A000001".to_owned(),
            kind: "assert_eq".to_owned(),
            language: "rust".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: NonZeroUsize::MIN,
            end_line: 1,
            column: NonZeroUsize::MIN,
            expression: "assert_eq!(value(), 1)".to_owned(),
            file_sha256: "A".repeat(64),
            owner_line: NonZeroUsize::MIN,
            owner_end_line: 1,
            test_code: true,
            fixture_exclusion_reason: None,
            containing_test_id: Some("T000001".to_owned()),
            helper_name: None,
            test_trait_callback: false,
            calling_test_ids: Vec::new(),
            caller_evidence: Vec::new(),
            unresolved_caller_candidates: Vec::new(),
        }
    }

    fn assert_native_valid(value: &Value) {
        let row = parse_row(value);
        resolve_submission_row(
            row,
            &assertion(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &[],
            None,
        )
        .expect("native production validator accepts the fresh row");
    }

    fn assert_native_invalid(value: &Value, reason: &str) {
        let row = parse_row(value);
        assert!(
            resolve_submission_row(
                row,
                &assertion(),
                &BTreeMap::new(),
                &BTreeMap::new(),
                &[],
                None,
            )
            .is_err(),
            "{reason}"
        );
    }

    fn parse_row(value: &Value) -> crate::model::CompactSubmissionRow {
        serde_json::from_value::<CompactSubmission>(value.clone())
            .expect("malformed semantic authority still parses to the raw input boundary")
            .rows
            .into_iter()
            .next()
            .expect("test submission has one row")
    }

    fn remove_row_property(value: &Value, name: &str) -> Value {
        let mut value = value.clone();
        _ = value
            .pointer_mut("/rows/0")
            .expect("submission has one row")
            .as_object_mut()
            .expect("row is an object")
            .remove(name);
        value
    }

    fn add_row_property(value: &Value, name: &str, property: Value) -> Value {
        let mut value = value.clone();
        _ = value
            .pointer_mut("/rows/0")
            .expect("submission has one row")
            .as_object_mut()
            .expect("row is an object")
            .insert(name.to_owned(), property);
        value
    }
}
