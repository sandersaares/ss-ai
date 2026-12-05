//! Caller-subject evidence and perspective policy for classification ingestion.

use std::collections::BTreeSet;

use ohno::AppError;

use crate::model::{
    AssertionSite, Citation, Classification, ClassificationKind, ClassificationLabel,
    ContractAuthority, ContractProfile, DocumentationScope, IndexEntry, TestPerspective,
    TestPerspectiveRecord,
};
use crate::state::profile_path_matches;

use super::row_error;

/// Establishes one citation's complete eligibility for one caller-subject pair.
pub(super) fn citation_eligible_for_perspective(
    citation: &Citation,
    rule: &ContractAuthority,
    perspective: &TestPerspectiveRecord,
    label: &ClassificationLabel,
    profile: Option<&ContractProfile>,
    entry: &IndexEntry,
    decisive_clause: &str,
) -> bool {
    if !citation.excerpt.contains(decisive_clause) {
        return false;
    }
    let subject_applies = rule
        .subject_scope_ids
        .iter()
        .any(|id| contract_subject_applies(profile, id, &perspective.subject_scope_id));
    let scope_applies = perspective.perspective == TestPerspective::Internal
        || rule.documentation_scope == DocumentationScope::External;
    if !subject_applies || !scope_applies || !rule.admissible {
        return false;
    }
    if !citation_has_authority_policy(citation, rule, Some(perspective), label, profile, entry) {
        return false;
    }
    true
}

/// Applies source-role and purpose policy before caller-subject scope is considered.
pub(super) fn citation_has_authority_policy(
    citation: &Citation,
    rule: &ContractAuthority,
    perspective: Option<&TestPerspectiveRecord>,
    label: &ClassificationLabel,
    profile: Option<&ContractProfile>,
    entry: &IndexEntry,
) -> bool {
    if !rule.admissible {
        return false;
    }
    let normative = matches!(
        citation.source_role.as_str(),
        "markdownDocumentation" | "rustPublicItemDoc" | "rustModuleDoc"
    );
    let private_rustdoc = matches!(
        citation.source_role.as_str(),
        "rustItemDoc" | "rustTraitDoc" | "rustPrivateModuleDoc"
    );
    let internal_context = rule.documentation_scope == DocumentationScope::Internal
        && perspective.is_none_or(|record| record.perspective == TestPerspective::Internal);
    match rule.purpose.as_str() {
        "behavioralDesign" => normative || (private_rustdoc && internal_context),
        "implementation" => internal_context && (normative || private_rustdoc),
        "schema" => {
            citation.source_role == "sourceLine"
                && matches!(entry.language.as_str(), "json" | "yaml" | "toml")
        }
        "cliHelp" => {
            label.claim_scope.as_deref() == Some("helpSurface")
                && profile
                    .and_then(|profile| profile.cli_help.as_ref())
                    .is_some_and(|help| help.evidence_path == citation.path)
        }
        _ => false,
    }
}

/// Applies a parent governed subject to a child governed subject.
pub(super) fn contract_subject_applies(
    profile: Option<&ContractProfile>,
    authority_subject_id: &str,
    tested_subject_id: &str,
) -> bool {
    let Some(profile) = profile else {
        return false;
    };
    let Some(authority_subject) = profile
        .subject_scopes
        .iter()
        .find(|scope| scope.id == authority_subject_id)
    else {
        return false;
    };
    let Some(tested_subject) = profile
        .subject_scopes
        .iter()
        .find(|scope| scope.id == tested_subject_id)
    else {
        return false;
    };
    authority_subject.id == tested_subject.id
        || authority_subject.path_prefix == "."
        || profile_path_matches(&tested_subject.path_prefix, &authority_subject.path_prefix)
}

/// Validates complete caller-subject perspective coverage without inferring missing records.
pub(super) fn validate_test_perspectives(
    classification: &Classification,
    assertion: &AssertionSite,
    tests: &BTreeSet<&str>,
    profile: Option<&ContractProfile>,
) -> Result<(), AppError> {
    let Some(profile) = profile else {
        if !classification.test_perspectives.is_empty() {
            return Err(row_error(
                &assertion.id,
                "testPerspectives",
                "Perspective records require a contract profile",
            ));
        }
        return Ok(());
    };
    let effective_callers = assertion
        .containing_test_id
        .iter()
        .chain(assertion.calling_test_ids.iter())
        .chain(classification.calling_test_ids.iter())
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut pairs = BTreeSet::new();
    for (position, record) in classification.test_perspectives.iter().enumerate() {
        if !tests.contains(record.test_id.as_str())
            || !effective_callers.contains(record.test_id.as_str())
        {
            return Err(row_error(
                &assertion.id,
                &format!("testPerspectives[{position}].testId"),
                "Perspective must identify an effective native, containing, or confirmed caller",
            ));
        }
        if !profile
            .subject_scopes
            .iter()
            .any(|scope| scope.id == record.subject_scope_id)
        {
            return Err(row_error(
                &assertion.id,
                &format!("testPerspectives[{position}].subjectScopeId"),
                "Perspective references a subject scope absent from the contract profile",
            ));
        }
        if !pairs.insert((record.test_id.as_str(), record.subject_scope_id.as_str())) {
            return Err(row_error(
                &assertion.id,
                &format!("testPerspectives[{position}]"),
                "Perspective records must not repeat a caller-subject pair",
            ));
        }
    }
    for caller in effective_callers {
        if !classification
            .test_perspectives
            .iter()
            .any(|record| record.test_id == caller)
        {
            return Err(row_error(
                &assertion.id,
                "testPerspectives",
                format!(
                    "Effective caller '{caller}' has no tested-subject perspective; missing coverage cannot be inferred as internal"
                ),
            ));
        }
    }
    let unresolved = classification
        .test_perspectives
        .iter()
        .any(|record| record.perspective == TestPerspective::Unresolved);
    if unresolved
        && (classification
            .labels
            .iter()
            .any(|label| label.kind == ClassificationKind::Documented)
            || !classification.labels.iter().all(|label| {
                label.kind == ClassificationKind::Implicit
                    && label.evidence_status == crate::model::EvidenceStatus::Ambiguous
            }))
    {
        return Err(row_error(
            &assertion.id,
            "testPerspectives",
            "Unresolved perspectives require Implicit Ambiguous classification and the existing clarification workflow",
        ));
    }
    Ok(())
}
