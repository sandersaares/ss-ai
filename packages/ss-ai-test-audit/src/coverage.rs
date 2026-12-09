//! Shared test-membership projection for reports and audit comparisons.

use std::collections::{BTreeMap, BTreeSet};

use ohno::AppError;
use ss_ai_runtime::fail;

use crate::model::{Classification, ClassificationKind, TestCase};
use crate::state::LoadedState;

/// Identifies the gap policy applied to one test's effective assertions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TestGap {
    NoCountedAssertion,
    IncidentalOnly,
}

/// Projects stored and confirmed ownership into one test's effective membership.
pub(crate) struct TestMembership<'a> {
    pub(crate) test: &'a TestCase,
    pub(crate) direct_assertion_ids: BTreeSet<&'a str>,
    pub(crate) shared_assertion_ids: BTreeSet<&'a str>,
    pub(crate) gap: Option<TestGap>,
}

/// Returns true when every label is incidental to public behavior.
pub(crate) fn has_only_incidental_labels(classification: &Classification) -> bool {
    classification.labels.iter().all(|label| {
        matches!(
            label.kind,
            ClassificationKind::Incidental | ClassificationKind::IntentionalIncidental
        )
    })
}

/// Projects all accepted ownership links through one indexed test inventory.
pub(crate) fn test_memberships(loaded: &LoadedState) -> Result<Vec<TestMembership<'_>>, AppError> {
    let selected_ids = loaded.inventory.selection.as_ref().map(|selection| {
        selection
            .selected_tests
            .iter()
            .map(|test| test.id.as_str())
            .collect::<BTreeSet<_>>()
    });
    let reportable_tests = loaded
        .inventory
        .tests
        .iter()
        .filter(|test| {
            selected_ids
                .as_ref()
                .is_none_or(|selected| selected.contains(test.id.as_str()))
        })
        .collect::<Vec<_>>();
    let test_ids = reportable_tests
        .iter()
        .map(|test| test.id.as_str())
        .collect::<BTreeSet<_>>();
    if test_ids.len() != reportable_tests.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Test inventory contains duplicate IDs",
        ));
    }
    let classifications = loaded
        .journal
        .rows()
        .iter()
        .map(|classification| (classification.assertion_id.as_str(), classification))
        .collect::<BTreeMap<_, _>>();
    let mut direct_by_test = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut shared_by_test = BTreeMap::<&str, BTreeSet<&str>>::new();
    for test in &reportable_tests {
        let direct = direct_by_test.entry(test.id.as_str()).or_default();
        direct.extend(test.direct_assertion_ids.iter().map(String::as_str));
        let shared = shared_by_test.entry(test.id.as_str()).or_default();
        shared.extend(test.shared_assertion_ids.iter().map(String::as_str));
    }
    for assertion in &loaded.inventory.assertions {
        if let Some(test_id) = assertion.containing_test_id.as_deref() {
            direct_by_test
                .entry(test_id)
                .or_default()
                .insert(assertion.id.as_str());
        }
        for test_id in assertion.calling_test_ids.iter().map(String::as_str) {
            if assertion.containing_test_id.as_deref() != Some(test_id) {
                shared_by_test
                    .entry(test_id)
                    .or_default()
                    .insert(assertion.id.as_str());
            }
        }
    }
    for classification in loaded.journal.rows() {
        for test_id in classification.calling_test_ids.iter().map(String::as_str) {
            shared_by_test
                .entry(test_id)
                .or_default()
                .insert(classification.assertion_id.as_str());
        }
    }
    Ok(reportable_tests
        .into_iter()
        .map(|test| {
            let direct_assertion_ids = direct_by_test.remove(test.id.as_str()).unwrap_or_default();
            let mut shared_assertion_ids =
                shared_by_test.remove(test.id.as_str()).unwrap_or_default();
            for direct_assertion_id in &direct_assertion_ids {
                shared_assertion_ids.remove(direct_assertion_id);
            }
            let assertion_ids = direct_assertion_ids
                .iter()
                .chain(shared_assertion_ids.iter())
                .copied()
                .collect::<BTreeSet<_>>();
            let gap = if assertion_ids.is_empty() {
                Some(TestGap::NoCountedAssertion)
            } else if assertion_ids.iter().all(|id| {
                classifications
                    .get(id)
                    .is_some_and(|classification| has_only_incidental_labels(classification))
            }) {
                Some(TestGap::IncidentalOnly)
            } else {
                None
            };
            TestMembership {
                test,
                direct_assertion_ids,
                shared_assertion_ids,
                gap,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use serde_json::{from_value, json};

    use super::{TestGap, test_memberships};
    use crate::batch::ValidatedJournal;
    use crate::inventory::contract_profile_digest;
    use crate::model::{
        AUDIT_STATE_SCHEMA_VERSION, AuditState, ClassificationJournal, Inventory, RevisionKind,
    };
    use crate::state::LoadedState;

    #[test]
    fn native_and_confirmed_reverse_links_share_the_incidental_gap_policy() {
        // The stored per-test links stay empty so each caller must be projected
        // from assertion-side native evidence or the accepted classification.
        let profile_sha256 = contract_profile_digest(None).unwrap();
        let state: AuditState = from_value(json!({
            "schemaVersion": AUDIT_STATE_SCHEMA_VERSION,
            "auditId": "audit",
            "snapshotSha256": "snapshot",
            "contentSha256": "content",
            "indexSha256": "index",
            "repositoryRoot": "repository",
            "repositoryRevision": "unversioned",
            "revisionKind": RevisionKind::Unversioned,
            "scopePaths": [],
            "toolVersion": "tool",
            "rubricVersion": "rubric",
            "contractProfileSha256": profile_sha256,
            "scannedAt": "1970-01-01T00:00:00Z",
            "testCount": 2,
            "assertionCount": 1
        }))
        .unwrap();
        let inventory: Inventory = from_value(json!({
            "schemaVersion": AUDIT_STATE_SCHEMA_VERSION,
            "auditId": "audit",
            "repositoryRoot": "repository",
            "repositoryRevision": "unversioned",
            "revisionKind": RevisionKind::Unversioned,
            "scopePaths": [],
            "toolVersion": "tool",
            "rubricVersion": "rubric",
            "contentSha256": "content",
            "contractProfile": null,
            "files": [],
            "tests": [
                {
                    "id": "T000001", "name": "native", "kind": "unit",
                    "language": "rust", "path": "tests.rs", "line": 1,
                    "endLine": 1, "directAssertionIds": ["A000001"], "sharedAssertionIds": []
                },
                {
                    "id": "T000002", "name": "confirmed", "kind": "unit",
                    "language": "rust", "path": "tests.rs", "line": 2,
                    "endLine": 2, "directAssertionIds": [], "sharedAssertionIds": []
                }
            ],
            "assertions": [{
                "id": "A000001", "kind": "assertion", "language": "rust",
                "path": "lib.rs", "line": 1, "endLine": 1, "column": 1,
                "expression": "assert!(ready())", "fileSha256": "source",
                "ownerLine": 1, "ownerEndLine": 1, "containingTestId": "T000001",
                "helperName": "helper", "testTraitCallback": false,
                "callingTestIds": ["T000001", "T000002"], "callerEvidence": [],
                "unresolvedCallerCandidates": []
            }],
            "diagnostics": [], "corrections": []
        }))
        .unwrap();
        let journal = ValidatedJournal::from_persisted(
            ClassificationJournal {
                schema_version: AUDIT_STATE_SCHEMA_VERSION,
                audit_id: state.audit_id.clone(),
                snapshot_sha256: state.snapshot_sha256.clone(),
                content_sha256: state.content_sha256.clone(),
                index_sha256: state.index_sha256.clone(),
                tool_version: state.tool_version.clone(),
                rubric_version: state.rubric_version.clone(),
                contract_profile_sha256: profile_sha256,
                classifications: from_value(json!([{
                    "assertionId": "A000001",
                    "actualOutcome": "The predicate observes readiness.",
                    "judgmentBasis": "predicateEvidence",
                    "labels": [{
                        "classification": "Incidental",
                        "evidenceStatus": "Confirmed",
                        "observedFact": "The predicate is test-local.",
                        "rationale": "No public promise covers the private result.",
                        "citations": [],
                        "incidentalReason": "The test owns the private contract.",
                        "decisiveClause": null,
                        "observationStrength": "exact",
                        "passingCounterexample": null
                    }],
                    "callingTestIds": ["T000001"],
                    "testPerspectives": [],
                    "unlinkedReason": null,
                    "unresolvedCallerReason": null,
                    "reviewReason": null,
                    "clarificationGroup": null,
                    "candidateRole": null,
                    "candidateDisposition": null
                }]))
                .unwrap(),
            },
            &state,
            &inventory,
            &[],
        )
        .unwrap();
        let loaded = LoadedState {
            state,
            inventory,
            index: Vec::new(),
            journal,
        };

        let memberships = test_memberships(&loaded).unwrap();
        let direct = memberships
            .iter()
            .find(|membership| membership.test.id == "T000001")
            .unwrap();
        assert_eq!(direct.gap, Some(TestGap::IncidentalOnly));
        assert!(direct.direct_assertion_ids.contains("A000001"));
        assert!(!direct.shared_assertion_ids.contains("A000001"));
        let shared = memberships
            .iter()
            .find(|membership| membership.test.id == "T000002")
            .unwrap();
        assert_eq!(shared.gap, Some(TestGap::IncidentalOnly));
        assert!(shared.direct_assertion_ids.is_empty());
        assert!(shared.shared_assertion_ids.contains("A000001"));
    }
}
