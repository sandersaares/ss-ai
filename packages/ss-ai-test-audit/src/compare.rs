//! Reproducible comparison of completed test-audit judgments.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_runtime::{Clock, fail};

use crate::coverage::{TestGap, test_memberships};
use crate::inventory::{assertion_source_key, correction_source_key};
use crate::model::{
    AssertionSite, COMPARISON_SCHEMA_VERSION, CandidateDisposition, Classification,
    ClassificationKind, ClassificationLabel, ContractProfile, DiffSelection, EvidenceStatus,
    TestCase, TestPerspective,
};
use crate::report::require_classifications_complete;
use crate::state::{LoadedState, load};

/// Keeps agreement samples small enough to serve as deterministic spot checks.
const AGREEMENT_SAMPLE_SIZE: usize = 5;

/// Preserves each authority assignment with the observed fact that owns it.
type AuthoritySignature = Vec<(String, String, Vec<String>)>;

/// Collects the measured differences needed to build one prioritized queue.
struct ReviewQueueInputs<'a> {
    same_contract_profile: bool,
    denominator_differences: &'a [Value],
    policy_groups:
        &'a BTreeMap<(String, String, AuthoritySignature, AuthoritySignature), BTreeSet<String>>,
    left_gaps: &'a (BTreeSet<String>, BTreeSet<String>),
    right_gaps: &'a (BTreeSet<String>, BTreeSet<String>),
    observed_fact_differences: &'a BTreeSet<String>,
    decisive_clause_differences: &'a BTreeSet<String>,
    observation_strength_differences: &'a BTreeSet<String>,
    passing_counterexample_differences: &'a BTreeSet<String>,
    candidate_role_differences: &'a BTreeSet<String>,
    caller_set_differences: &'a BTreeSet<String>,
    test_perspective_differences: &'a BTreeSet<String>,
}

/// Compares completed audits and groups drift by policy and membership.
pub fn compare(
    left_directory: &Path,
    right_directory: &Path,
    clock: &dyn Clock,
) -> Result<String, AppError> {
    let left = load(left_directory, clock)?;
    let right = load(right_directory, clock)?;
    require_complete(&left, "left")?;
    require_complete(&right, "right")?;
    require_classifications_complete(&left, left_directory, "left")?;
    require_classifications_complete(&right, right_directory, "right")?;

    let left_assertions = assertion_map(&left);
    let right_assertions = assertion_map(&right);
    let left_test_keys = test_key_map(&left);
    let right_test_keys = test_key_map(&right);
    let mut transition_counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut policy_groups: BTreeMap<
        (String, String, AuthoritySignature, AuthoritySignature),
        BTreeSet<String>,
    > = BTreeMap::new();
    let mut matched = 0_usize;
    let mut exact_label_agreement = 0_usize;
    let mut observed_fact_differences = BTreeSet::new();
    let mut changed_rationale = 0_usize;
    let mut changed_evidence_status = 0_usize;
    let mut changed_review_reason = 0_usize;
    let mut decisive_clause_differences = BTreeSet::new();
    let mut observation_strength_differences = BTreeSet::new();
    let mut passing_counterexample_differences = BTreeSet::new();
    let mut candidate_role_differences = BTreeSet::new();
    let mut caller_set_differences = BTreeSet::new();
    let mut test_perspective_differences = BTreeSet::new();
    let mut agreement_sample = BTreeSet::new();
    let left_only_sites = left_assertions
        .keys()
        .filter(|key| !right_assertions.contains_key(*key))
        .cloned()
        .collect::<Vec<_>>();
    let right_only_sites = right_assertions
        .keys()
        .filter(|key| !left_assertions.contains_key(*key))
        .cloned()
        .collect::<Vec<_>>();
    for (key, (left_assertion, left_classification)) in &left_assertions {
        let Some((right_assertion, right_classification)) = right_assertions.get(key) else {
            continue;
        };
        matched = matched.saturating_add(1);
        let left_kind = label_signature(left_classification);
        let right_kind = label_signature(right_classification);
        let count = transition_counts
            .entry((left_kind.clone(), right_kind.clone()))
            .or_default();
        *count = count.saturating_add(1);
        let left_authority = authority_signature(left_classification);
        let right_authority = authority_signature(right_classification);
        if left_kind == right_kind {
            exact_label_agreement = exact_label_agreement.saturating_add(1);
            if agreement_sample.len() < AGREEMENT_SAMPLE_SIZE {
                agreement_sample.insert(key.clone());
            }
        }
        if left_kind != right_kind || left_authority != right_authority {
            policy_groups
                .entry((left_kind, right_kind, left_authority, right_authority))
                .or_default()
                .insert(key.clone());
        }
        changed_rationale = changed_rationale.saturating_add(usize::from(
            label_rationale_signature(left_classification)
                != label_rationale_signature(right_classification),
        ));
        if label_observed_fact_signature(left_classification)
            != label_observed_fact_signature(right_classification)
        {
            observed_fact_differences.insert(key.clone());
        }
        changed_evidence_status = changed_evidence_status.saturating_add(usize::from(
            label_evidence_status_signature(left_classification)
                != label_evidence_status_signature(right_classification),
        ));
        changed_review_reason = changed_review_reason.saturating_add(usize::from(
            left_classification.review_reason != right_classification.review_reason,
        ));
        if label_decisive_clause_signature(left_classification)
            != label_decisive_clause_signature(right_classification)
        {
            decisive_clause_differences.insert(key.clone());
        }
        if label_observation_strength_signature(left_classification)
            != label_observation_strength_signature(right_classification)
        {
            observation_strength_differences.insert(key.clone());
        }
        if label_counterexample_signature(left_classification)
            != label_counterexample_signature(right_classification)
        {
            passing_counterexample_differences.insert(key.clone());
        }
        if left_classification.candidate_role != right_classification.candidate_role {
            candidate_role_differences.insert(key.clone());
        }
        if effective_callers(left_assertion, left_classification, &left_test_keys)
            != effective_callers(right_assertion, right_classification, &right_test_keys)
        {
            caller_set_differences.insert(key.clone());
        }
        // Caller membership and caller-subject relationships drift independently: the same
        // effective callers can exercise different subjects or use different perspectives.
        let left_perspectives = test_perspective_signature(left_classification, &left_test_keys);
        let right_perspectives = test_perspective_signature(right_classification, &right_test_keys);
        if left_perspectives != right_perspectives {
            test_perspective_differences.insert(key.clone());
        }
    }

    let transitions = transition_counts
        .into_iter()
        .map(|((left, right), count)| {
            json!({
                "left": left,
                "right": right,
                "count": count
            })
        })
        .collect::<Vec<_>>();
    let authority_transitions = policy_groups
        .iter()
        .map(
            |((left, right, left_authority, right_authority), assertion_ids)| {
                json!({
                    "left": left,
                    "right": right,
                    "leftAuthorityRules": authority_rule_list(left_authority),
                    "rightAuthorityRules": authority_rule_list(right_authority),
                    "assertionKeys": assertion_ids,
                    "count": assertion_ids.len()
                })
            },
        )
        .collect::<Vec<_>>();
    let left_gaps = gap_keys(&left)?;
    let right_gaps = gap_keys(&right)?;
    let denominator_differences = denominator_differences(&left, &right);
    let authority_policy_differences = authority_policy_differences(&left, &right);
    candidate_role_differences.extend(correction_role_differences(&left, &right));
    let same_contract_profile =
        left.state.contract_profile_sha256 == right.state.contract_profile_sha256;
    let review_queue = build_review_queue(&ReviewQueueInputs {
        same_contract_profile,
        denominator_differences: &denominator_differences,
        policy_groups: &policy_groups,
        left_gaps: &left_gaps,
        right_gaps: &right_gaps,
        observed_fact_differences: &observed_fact_differences,
        decisive_clause_differences: &decisive_clause_differences,
        observation_strength_differences: &observation_strength_differences,
        passing_counterexample_differences: &passing_counterexample_differences,
        candidate_role_differences: &candidate_role_differences,
        caller_set_differences: &caller_set_differences,
        test_perspective_differences: &test_perspective_differences,
    });

    Ok(json!({
        "schemaVersion": COMPARISON_SCHEMA_VERSION,
        "comparableContent": left.state.index_sha256 == right.state.index_sha256
            && left.state.repository_revision == right.state.repository_revision
            && left.state.scope_paths == right.state.scope_paths
            && same_effective_selection(
                left.inventory.selection.as_ref(),
                right.inventory.selection.as_ref()
            ),
        "sameContractProfile": same_contract_profile,
        "left": run_identity(&left),
        "right": run_identity(&right),
        "commonActiveAssertionCount": matched,
        "matchedAssertionCount": matched,
        "exactLabelAgreementCount": exact_label_agreement,
        "exactLabelAgreementRate": ratio(exact_label_agreement, matched),
        "observedFactDifferenceCount": observed_fact_differences.len(),
        "changedRationaleCount": changed_rationale,
        "changedEvidenceStatusCount": changed_evidence_status,
        "changedReviewReasonCount": changed_review_reason,
        "decisiveClauseDifferenceCount": decisive_clause_differences.len(),
        "observationStrengthDifferenceCount": observation_strength_differences.len(),
        "passingCounterexampleDifferenceCount": passing_counterexample_differences.len(),
        "candidateRoleDifferenceCount": candidate_role_differences.len(),
        "callerSetDifferenceCount": caller_set_differences.len(),
        "testPerspectiveDifferenceCount": test_perspective_differences.len(),
        "testPerspectiveDifferences": test_perspective_differences,
        "leftOnlySites": left_only_sites,
        "rightOnlySites": right_only_sites,
        "denominatorDifferenceCount": denominator_differences.len(),
        "denominatorDifferences": denominator_differences,
        "transitionMatrix": transitions,
        "authorityRuleUsage": {
            "left": authority_rule_usage(&left),
            "right": authority_rule_usage(&right)
        },
        "authorityPolicyDifferenceCount": authority_policy_differences.len(),
        "authorityPolicyDifferences": authority_policy_differences,
        "authorityRuleTransitions": authority_transitions,
        "noCountedAssertionTests": gap_comparison(&left_gaps.0, &right_gaps.0),
        "incidentalOnlyTests": gap_comparison(&left_gaps.1, &right_gaps.1),
        "agreementSampleAssertionKeys": agreement_sample.into_iter().collect::<Vec<_>>(),
        "reviewQueue": review_queue
    })
    .to_string())
}

/// Compares effective Git content and selected source, not endpoint spelling aliases.
fn same_effective_selection(left: Option<&DiffSelection>, right: Option<&DiffSelection>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            left.base_revision == right.base_revision
                && left.head_revision == right.head_revision
                && left.comparison == right.comparison
                && left.changed_files == right.changed_files
                && left
                    .selected_tests
                    .iter()
                    .map(|test| {
                        (
                            &test.path,
                            &test.name,
                            test.line,
                            test.end_line,
                            &test.reason,
                        )
                    })
                    .eq(right.selected_tests.iter().map(|test| {
                        (
                            &test.path,
                            &test.name,
                            test.line,
                            test.end_line,
                            &test.reason,
                        )
                    }))
                && left.deleted_tests == right.deleted_tests
        }
        _ => false,
    }
}

/// Translates measured differences into the stable prioritized review queue.
fn build_review_queue(inputs: &ReviewQueueInputs<'_>) -> Vec<Value> {
    let mut review_queue = Vec::new();
    if !inputs.same_contract_profile {
        review_queue.push(review_item(
            "high",
            "contractProfileMismatch",
            "The runs used different contract-authority profiles; resolve that policy mismatch before interpreting row-level agreement",
            &[],
        ));
    }
    if !inputs.denominator_differences.is_empty() {
        let keys = inputs
            .denominator_differences
            .iter()
            .filter_map(|value| value["assertionKey"].as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        review_queue.push(review_item(
            "high",
            "denominatorDifference",
            "Active assertion and correction membership differs; compare denominator membership separately from semantic labels",
            &keys,
        ));
    }
    for ((left_kind, right_kind, left_rules, right_rules), assertion_keys) in inputs.policy_groups {
        review_queue.push(review_item(
            "high",
            "authorityPolicyTransition",
            format!(
                "Transition {left_kind} to {right_kind} uses authority rules [{}] to [{}]",
                authority_rule_list(left_rules).join(", "),
                authority_rule_list(right_rules).join(", ")
            ),
            &assertion_keys.iter().cloned().collect::<Vec<_>>(),
        ));
    }
    for (kind, detail, keys) in [
        (
            "observedFactDifference",
            "The runs assign different observed facts to the same source labels",
            inputs.observed_fact_differences,
        ),
        (
            "decisiveClauseDifference",
            "The runs use different decisive wording for the same active assertion",
            inputs.decisive_clause_differences,
        ),
        (
            "observationStrengthDifference",
            "The runs claim different predicate strength for the same active assertion",
            inputs.observation_strength_differences,
        ),
        (
            "passingCounterexampleDifference",
            "The runs describe different alternatives that still satisfy the predicate",
            inputs.passing_counterexample_differences,
        ),
        (
            "candidateRoleDifference",
            "The runs disagree about whether a source candidate observes, arranges, injects, or cleans up",
            inputs.candidate_role_differences,
        ),
        (
            "callerSetDifference",
            "Effective caller identity differs; reconcile native and agent-confirmed links before comparing labels",
            inputs.caller_set_differences,
        ),
        (
            "testPerspectiveDifference",
            "The runs differ in caller-subject perspective records or in the recorded internal, external, or unresolved perspective",
            inputs.test_perspective_differences,
        ),
    ] {
        add_group_review(&mut review_queue, "medium", kind, detail, keys);
    }
    let changing_gaps = inputs
        .left_gaps
        .0
        .symmetric_difference(&inputs.right_gaps.0)
        .chain(
            inputs
                .left_gaps
                .1
                .symmetric_difference(&inputs.right_gaps.1),
        )
        .cloned()
        .collect::<BTreeSet<_>>();
    add_group_review(
        &mut review_queue,
        "medium",
        "testGapDifference",
        "No-counted-assertion or incidental-only test membership differs between runs",
        &changing_gaps,
    );
    review_queue
}

/// Refuses a partial comparison that could be mistaken for an audit result.
fn require_complete(loaded: &LoadedState, side: &str) -> Result<(), AppError> {
    if loaded.journal.rows().len() != loaded.inventory.assertions.len() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::IncompleteState,
            format!(
                "The {side} audit is incomplete: {} of {} assertions classified",
                loaded.journal.rows().len(),
                loaded.inventory.assertions.len()
            ),
        ));
    }
    Ok(())
}

/// Maps source identities to exact assertion and semantic records.
fn assertion_map(loaded: &LoadedState) -> BTreeMap<String, (&AssertionSite, &Classification)> {
    let classifications = loaded
        .journal
        .rows()
        .iter()
        .map(|classification| (classification.assertion_id.as_str(), classification))
        .collect::<BTreeMap<_, _>>();
    loaded
        .inventory
        .assertions
        .iter()
        .filter_map(|assertion| {
            let classification = classifications.get(assertion.id.as_str())?;
            Some((
                assertion_source_key(assertion),
                (assertion, *classification),
            ))
        })
        .collect()
}

/// Resolves audit-local test IDs to checkout-independent test identities.
fn effective_callers<'a>(
    assertion: &'a AssertionSite,
    classification: &'a Classification,
    test_keys: &'a BTreeMap<&str, String>,
) -> BTreeSet<&'a str> {
    effective_caller_ids(assertion, classification)
        .filter_map(|id| test_keys.get(id).map(String::as_str))
        .collect()
}

/// Normalizes audit-local caller IDs while preserving subject and perspective identity.
fn test_perspective_signature<'a>(
    classification: &'a Classification,
    test_keys: &'a BTreeMap<&str, String>,
) -> BTreeSet<(&'a str, &'a str, TestPerspective)> {
    classification
        .test_perspectives
        .iter()
        .map(|record| {
            (
                test_keys
                    .get(record.test_id.as_str())
                    .map_or(record.test_id.as_str(), String::as_str),
                record.subject_scope_id.as_str(),
                record.perspective,
            )
        })
        .collect()
}

/// Indexes audit-local test IDs once for linear-edge caller normalization.
fn test_key_map(loaded: &LoadedState) -> BTreeMap<&str, String> {
    loaded
        .inventory
        .tests
        .iter()
        .map(|test| (test.id.as_str(), test_key(test)))
        .collect()
}

/// Combines direct ownership with native and agent-confirmed shared callers.
fn effective_caller_ids<'a>(
    assertion: &'a AssertionSite,
    classification: &'a Classification,
) -> impl Iterator<Item = &'a str> {
    assertion
        .containing_test_id
        .iter()
        .chain(assertion.calling_test_ids.iter())
        .chain(classification.calling_test_ids.iter())
        .map(String::as_str)
}

/// Finds test-level gap membership independently of audit-local IDs.
fn gap_keys(loaded: &LoadedState) -> Result<(BTreeSet<String>, BTreeSet<String>), AppError> {
    let mut no_counted = BTreeSet::new();
    let mut incidental_only = BTreeSet::new();
    for membership in test_memberships(loaded)? {
        match membership.gap {
            Some(TestGap::NoCountedAssertion) => {
                no_counted.insert(test_key(membership.test));
            }
            Some(TestGap::IncidentalOnly) => {
                incidental_only.insert(test_key(membership.test));
            }
            None => {}
        }
    }
    Ok((no_counted, incidental_only))
}

/// Supplies active/excluded membership for every source candidate in both runs.
fn denominator_differences(left: &LoadedState, right: &LoadedState) -> Vec<Value> {
    let memberships = |loaded: &LoadedState| {
        let mut memberships = BTreeMap::new();
        for assertion in &loaded.inventory.assertions {
            memberships.insert(
                assertion_source_key(assertion),
                json!({
                    "membership": "active",
                    "candidateRole": "observation",
                    "reason": null
                }),
            );
        }
        for correction in &loaded.inventory.corrections {
            memberships.insert(
                correction_source_key(correction),
                json!({
                    "membership": "excluded",
                    "candidateRole": correction.candidate_role,
                    "candidateDisposition": CandidateDisposition::Excluded,
                    "reason": correction.reason
                }),
            );
        }
        memberships
    };
    let left = memberships(left);
    let right = memberships(right);
    left.keys()
        .chain(right.keys())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|key| {
            let left_membership = left.get(&key);
            let right_membership = right.get(&key);
            let same_membership = left_membership.and_then(|value| value["membership"].as_str())
                == right_membership.and_then(|value| value["membership"].as_str());
            if same_membership {
                return None;
            }
            Some(json!({
                "assertionKey": key,
                "left": left_membership.cloned().unwrap_or_else(|| json!({"membership":"missing"})),
                "right": right_membership.cloned().unwrap_or_else(|| json!({"membership":"missing"}))
            }))
        })
        .collect()
}

/// Finds correction-role drift even when both runs exclude the same source site.
fn correction_role_differences(left: &LoadedState, right: &LoadedState) -> BTreeSet<String> {
    let roles = |loaded: &LoadedState| {
        loaded
            .inventory
            .corrections
            .iter()
            .map(|correction| (correction_source_key(correction), correction.candidate_role))
            .collect::<BTreeMap<_, _>>()
    };
    let left = roles(left);
    let right = roles(right);
    left.keys()
        .chain(right.keys())
        .filter(|key| left.get(*key) != right.get(*key))
        .cloned()
        .collect()
}

/// Uses source coordinates and names rather than generated test identifiers.
fn test_key(test: &TestCase) -> String {
    format!("{}:{}:{}", test.path, test.line, test.name)
}

/// Supplies stable run metadata for reproducibility reports.
fn run_identity(loaded: &LoadedState) -> Value {
    json!({
        "auditId": loaded.state.audit_id,
        "snapshotSha256": loaded.state.snapshot_sha256,
        "contentSha256": loaded.state.content_sha256,
        "indexSha256": loaded.state.index_sha256,
        "toolVersion": loaded.state.tool_version,
        "rubricVersion": loaded.state.rubric_version,
        "contractProfileSha256": loaded.state.contract_profile_sha256,
        "contractProfileName": loaded.inventory.contract_profile.as_ref().map(|profile| profile.name.clone()),
        "contractProfileInterface": loaded.inventory.contract_profile.as_ref().map(|profile| profile.interface.clone()),
        "repositoryRevision": loaded.state.repository_revision,
        "testCount": loaded.state.test_count,
        "assertionCount": loaded.inventory.assertions.len(),
        "correctionCount": loaded.inventory.corrections.len(),
        "candidateCount": loaded.inventory.assertions.len()
            .saturating_add(loaded.inventory.corrections.len())
    })
}

/// Exposes material source-authority drift independently of profile names and IDs.
///
/// Evidence path, source roles, documentation scope, and governed subject IDs form the
/// pairing key. Rules governing different subjects or perspectives must remain distinct;
/// therefore a key-field change produces left-only and right-only entries, while an unkeyed
/// property change produces one paired entry.
fn authority_policy_differences(left: &LoadedState, right: &LoadedState) -> Vec<Value> {
    let index = |loaded: &LoadedState| {
        loaded
            .inventory
            .contract_profile
            .iter()
            .flat_map(|profile| profile.authorities.iter())
            .filter_map(|rule| {
                let profile = loaded.inventory.contract_profile.as_ref()?;
                let governed_subjects =
                    authority_subject_signature(profile, rule.subject_scope_ids.as_slice());
                let roles = rule.source_roles.join(",");
                let subject_scope_ids = governed_subjects
                    .iter()
                    .map(|(id, _)| id.as_str())
                    .collect::<Vec<_>>();
                let subjects = subject_scope_ids.join(",");
                let key = format!(
                    "{}|{roles}|{:?}|{subjects}",
                    rule.path_prefix, rule.documentation_scope
                );
                Some((
                    key,
                    json!({
                        "id": rule.id,
                        "pathPrefix": rule.path_prefix,
                        "interface": rule.interface,
                        "purpose": rule.purpose,
                        "documentationScope": rule.documentation_scope,
                        "subjectScopeIds": subject_scope_ids,
                        "governedSubjectRoots": governed_subjects,
                        "sourceRoles": rule.source_roles,
                        "admissible": rule.admissible,
                        "authority": rule.authority,
                        "scope": rule.scope
                    }),
                ))
            })
            .collect::<BTreeMap<_, _>>()
    };
    let left_map = index(left);
    let right_map = index(right);
    let mut differences = left_map
        .keys()
        .chain(right_map.keys())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|key| {
            let left = left_map.get(&key);
            let right = right_map.get(&key);
            if left == right {
                return None;
            }
            let (path, remainder) = key.split_once('|')?;
            let (roles, _) = remainder.split_once('|')?;
            Some(json!({
                "pathPrefix": path,
                "sourceRoles": roles.split(',').filter(|role| !role.is_empty()).collect::<Vec<_>>(),
                "left": left.cloned(),
                "right": right.cloned()
            }))
        })
        .collect::<Vec<_>>();
    let cli_help_projection = |loaded: &LoadedState| {
        loaded
            .inventory
            .contract_profile
            .as_ref()
            .and_then(|profile| profile.cli_help.as_ref())
            .map(|help| {
                json!({
                    "evidencePath": help.evidence_path,
                    "command": help.command,
                    "buildProvenance": help.build_provenance,
                    "capture": help.capture,
                    "limitations": help.limitations
                })
            })
    };
    let left_help = cli_help_projection(left);
    let right_help = cli_help_projection(right);
    if left_help != right_help {
        differences.push(json!({
            "pathPrefix": "cliHelp",
            "sourceRoles": [],
            "left": left_help,
            "right": right_help
        }));
    }
    differences
}

/// Sorts governed subject IDs together with their roots for order-independent policy comparison.
fn authority_subject_signature(
    profile: &ContractProfile,
    subject_scope_ids: &[String],
) -> Vec<(String, String)> {
    subject_scope_ids
        .iter()
        .filter_map(|id| {
            profile
                .subject_scopes
                .iter()
                .find(|subject| subject.id == *id)
                .map(|subject| (subject.id.clone(), subject.path_prefix.clone()))
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Canonicalizes the contract rules cited by one judgment.
fn authority_signature(classification: &Classification) -> AuthoritySignature {
    classification
        .labels
        .iter()
        .map(|label| {
            let rules = label
                .citations
                .iter()
                .map(|citation| {
                    citation
                        .authority_rule_id
                        .clone()
                        .unwrap_or_else(|| "unresolved".to_owned())
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            (
                classification_name(label.kind).to_owned(),
                label.observed_fact.clone(),
                if rules.is_empty() {
                    vec!["none".to_owned()]
                } else {
                    rules
                },
            )
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
}

/// Projects one full authority identity onto rule-only reviewer display values.
fn authority_rule_list(signature: &AuthoritySignature) -> Vec<&str> {
    signature
        .iter()
        .flat_map(|(_, _, rules)| rules.iter().map(String::as_str))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Counts exact authority-rule use without converting it into a correctness score.
fn authority_rule_usage(loaded: &LoadedState) -> BTreeMap<String, usize> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for classification in loaded.journal.rows() {
        let citations = classification
            .labels
            .iter()
            .flat_map(|label| label.citations.iter())
            .collect::<Vec<_>>();
        if citations.is_empty() {
            let count = counts.entry("none".to_owned()).or_default();
            *count = count.saturating_add(1);
            continue;
        }
        for citation in citations {
            let rule = citation
                .authority_rule_id
                .clone()
                .unwrap_or_else(|| "unresolved".to_owned());
            let count = counts.entry(rule).or_default();
            *count = count.saturating_add(1);
        }
    }
    counts
}

/// Adds one nonempty group to the prioritized review queue.
fn add_group_review(
    review_queue: &mut Vec<Value>,
    priority: &str,
    kind: &str,
    detail: &str,
    keys: &BTreeSet<String>,
) {
    if !keys.is_empty() {
        review_queue.push(review_item(
            priority,
            kind,
            detail,
            &keys.iter().cloned().collect::<Vec<_>>(),
        ));
    }
}

/// Builds one stable queue record without selecting a winning run.
fn review_item(priority: &str, kind: &str, detail: impl Into<String>, keys: &[String]) -> Value {
    json!({
        "priority": priority,
        "kind": kind,
        "detail": detail.into(),
        "assertionKeys": keys,
        "count": keys.len()
    })
}

/// Returns comparable test-gap membership without run-local test IDs.
fn gap_comparison(left: &BTreeSet<String>, right: &BTreeSet<String>) -> Value {
    json!({
        "leftOnly": left.difference(right).cloned().collect::<Vec<_>>(),
        "rightOnly": right.difference(left).cloned().collect::<Vec<_>>(),
        "both": left.intersection(right).cloned().collect::<Vec<_>>()
    })
}

/// Renders one canonical classification name for the transition matrix.
fn classification_name(kind: ClassificationKind) -> &'static str {
    match kind {
        ClassificationKind::Documented => "Documented",
        ClassificationKind::Implicit => "Implicit",
        ClassificationKind::Incidental => "Incidental",
        ClassificationKind::IntentionalIncidental => "IntentionalIncidental",
    }
}

/// Renders one canonical sorted set of overlapping labels.
fn label_signature(classification: &Classification) -> String {
    classification
        .labels
        .iter()
        .map(|label| classification_name(label.kind))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join("+")
}

/// Compares one scalar field independently for every applicable label.
fn label_field_signature<'a>(
    classification: &'a Classification,
    field: impl Fn(&'a ClassificationLabel) -> Option<&'a str>,
) -> BTreeSet<(ClassificationKind, &'a str, &'a str)> {
    classification
        .labels
        .iter()
        .filter_map(|label| {
            field(label).map(|value| (label.kind, label.observed_fact.as_str(), value))
        })
        .collect()
}

/// Compares label-specific rationale without conflating separate observed facts.
fn label_rationale_signature(
    classification: &Classification,
) -> BTreeSet<(ClassificationKind, &str, &str)> {
    label_field_signature(classification, |label| Some(label.rationale.as_str()))
}

/// Compares each label's independently observed fact.
fn label_observed_fact_signature(
    classification: &Classification,
) -> BTreeSet<(ClassificationKind, &str)> {
    classification
        .labels
        .iter()
        .map(|label| (label.kind, label.observed_fact.as_str()))
        .collect()
}

/// Compares each label's evidence certainty independently.
fn label_evidence_status_signature(
    classification: &Classification,
) -> BTreeSet<(ClassificationKind, &str, &str)> {
    label_field_signature(classification, |label| {
        Some(match label.evidence_status {
            EvidenceStatus::Confirmed => "Confirmed",
            EvidenceStatus::Ambiguous => "Ambiguous",
        })
    })
}

/// Compares decisive wording only for labels that record it.
type CitationClauseSignature<'a> = (&'a str, usize, usize, &'a str, Option<&'a str>);
type LabelDecisiveClauseSignature<'a> = (
    ClassificationKind,
    &'a str,
    Option<&'a str>,
    Vec<CitationClauseSignature<'a>>,
);

fn label_decisive_clause_signature(
    classification: &Classification,
) -> BTreeSet<LabelDecisiveClauseSignature<'_>> {
    classification
        .labels
        .iter()
        .filter(|label| {
            label.decisive_clause.is_some() || !label.citation_decisive_clauses.is_empty()
        })
        .map(|label| {
            (
                label.kind,
                label.observed_fact.as_str(),
                label.decisive_clause.as_deref(),
                label
                    .citations
                    .iter()
                    .enumerate()
                    .map(|(position, citation)| {
                        (
                            citation.path.as_str(),
                            citation.line.get(),
                            citation.end_line.get(),
                            citation.source_role.as_str(),
                            label
                                .citation_decisive_clauses
                                .get(position)
                                .map(String::as_str)
                                .or(label.decisive_clause.as_deref()),
                        )
                    })
                    .collect(),
            )
        })
        .collect()
}

/// Compares predicate strength only for labels that record it.
fn label_observation_strength_signature(
    classification: &Classification,
) -> BTreeSet<(ClassificationKind, &str, &str)> {
    label_field_signature(classification, |label| {
        label.observation_strength.as_deref()
    })
}

/// Compares passing alternatives only for labels that record them.
fn label_counterexample_signature(
    classification: &Classification,
) -> BTreeSet<(ClassificationKind, &str, &str)> {
    label_field_signature(classification, |label| {
        label.passing_counterexample.as_deref()
    })
}

/// Avoids NaN in an empty matched set.
fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        f64::from(u32::try_from(numerator).unwrap_or(u32::MAX))
            / f64::from(u32::try_from(denominator).unwrap_or(u32::MAX))
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use super::{
        authority_rule_list, authority_signature, authority_subject_signature,
        effective_caller_ids, effective_callers, label_counterexample_signature,
        label_decisive_clause_signature, label_observation_strength_signature,
        label_rationale_signature, same_effective_selection, test_perspective_signature,
    };
    use crate::model::{
        AssertionSite, CandidateDisposition, CandidateRole, Citation, Classification,
        ClassificationKind, ClassificationLabel, ContractProfile, ContractSubjectScope,
        DiffSelection, EvidenceStatus, JudgmentBasis, TestPerspective, TestPerspectiveRecord,
    };
    use serde_json::from_value;
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn effective_selection_ignores_endpoint_alias_spelling() {
        let left: DiffSelection = from_value(serde_json::json!({
            "baseRef": "refs/heads/main",
            "headRef": "refs/heads/feature",
            "comparison": "merge-base",
            "baseRevision": "a".repeat(40),
            "headRevision": "b".repeat(40),
            "changedFiles": [],
            "selectedTests": [],
            "deletedTests": []
        }))
        .unwrap();
        let mut right = left.clone();
        right.base_ref = Some("main".to_owned());
        right.head_ref = Some("feature".to_owned());
        assert!(same_effective_selection(Some(&left), Some(&right)));
        right.head_revision = "c".repeat(40);
        assert!(!same_effective_selection(Some(&left), Some(&right)));
    }

    #[test]
    fn comparison_caller_ids_include_direct_ownership() {
        let assertion = AssertionSite {
            id: "A000001".to_owned(),
            kind: "assertion".to_owned(),
            language: "rust".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: NonZeroUsize::MIN,
            end_line: 1,
            column: NonZeroUsize::MIN,
            expression: "assert!(ready())".to_owned(),
            file_sha256: "source".to_owned(),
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
        };
        let classification = Classification {
            assertion_id: assertion.id.clone(),
            actual_outcome: "ready".to_owned(),
            judgment_basis: JudgmentBasis::PredicateEvidence,
            labels: vec![ClassificationLabel {
                kind: ClassificationKind::Incidental,
                evidence_status: EvidenceStatus::Confirmed,
                observed_fact: "The test-owned predicate observes ready".to_owned(),
                rationale: "The test owns this predicate".to_owned(),
                citations: Vec::new(),
                inspected_authority_rule_ids: Vec::new(),
                missing_premise: None,
                incidental_reason: Some("test-local".to_owned()),
                decisive_clause: None,
                citation_decisive_clauses: Vec::new(),
                observation_strength: None,
                passing_counterexample: None,
                claim_scope: None,
            }],
            calling_test_ids: Vec::new(),
            test_perspectives: Vec::new(),
            unlinked_reason: None,
            unresolved_caller_reason: None,
            review_reason: None,
            clarification_group: None,
            candidate_role: Some(CandidateRole::Observation),
            candidate_disposition: Some(CandidateDisposition::Included),
        };

        assert_eq!(
            effective_caller_ids(&assertion, &classification).collect::<Vec<_>>(),
            ["T000001"]
        );
        let keys = BTreeMap::from([("T000001", "src/lib.rs:1:owner".to_owned())]);
        assert_eq!(
            effective_callers(&assertion, &classification, &keys),
            BTreeSet::from(["src/lib.rs:1:owner"])
        );
    }

    #[test]
    fn comparison_detects_perspective_only_drift_without_changing_callers() {
        let left = Classification {
            assertion_id: "A000001".to_owned(),
            actual_outcome: "ready".to_owned(),
            judgment_basis: JudgmentBasis::PredicateEvidence,
            labels: Vec::new(),
            calling_test_ids: vec!["T000001".to_owned()],
            test_perspectives: vec![TestPerspectiveRecord {
                test_id: "T000001".to_owned(),
                subject_scope_id: "subject".to_owned(),
                perspective: TestPerspective::Internal,
            }],
            unlinked_reason: None,
            unresolved_caller_reason: None,
            review_reason: None,
            clarification_group: None,
            candidate_role: None,
            candidate_disposition: None,
        };
        let mut right = left.clone();
        right
            .test_perspectives
            .first_mut()
            .expect("generated perspective")
            .perspective = TestPerspective::External;
        let left_keys = BTreeMap::from([("T000001", "src/lib.rs:1:owner".to_owned())]);
        let right_keys = BTreeMap::from([("T000001", "src/lib.rs:1:owner".to_owned())]);

        assert_eq!(
            left.calling_test_ids
                .iter()
                .map(|id| left_keys.get(id.as_str()).unwrap().as_str())
                .collect::<BTreeSet<_>>(),
            right
                .calling_test_ids
                .iter()
                .map(|id| right_keys.get(id.as_str()).unwrap().as_str())
                .collect::<BTreeSet<_>>()
        );
        assert_ne!(
            test_perspective_signature(&left, &left_keys),
            test_perspective_signature(&right, &right_keys)
        );
    }

    #[test]
    fn decisive_clause_signature_binds_each_clause_to_its_citation() {
        let classification = Classification {
            assertion_id: "A000001".to_owned(),
            actual_outcome: "ready".to_owned(),
            judgment_basis: JudgmentBasis::PredicateEvidence,
            labels: vec![ClassificationLabel {
                kind: ClassificationKind::Documented,
                evidence_status: EvidenceStatus::Confirmed,
                observed_fact: "The operation is ready".to_owned(),
                rationale: "The cited clauses define readiness.".to_owned(),
                citations: vec![Citation {
                    path: "docs/api.md".to_owned(),
                    line: NonZeroUsize::MIN,
                    end_line: NonZeroUsize::MIN,
                    owner: "api".to_owned(),
                    source_role: "markdownDocumentation".to_owned(),
                    excerpt: "Ready values are available.".to_owned(),
                    authority_rule_id: None,
                }],
                inspected_authority_rule_ids: Vec::new(),
                missing_premise: None,
                incidental_reason: None,
                decisive_clause: Some("Ready values are available.".to_owned()),
                citation_decisive_clauses: vec!["Ready values".to_owned()],
                observation_strength: None,
                passing_counterexample: None,
                claim_scope: None,
            }],
            calling_test_ids: Vec::new(),
            test_perspectives: Vec::new(),
            unlinked_reason: None,
            unresolved_caller_reason: None,
            review_reason: None,
            clarification_group: None,
            candidate_role: None,
            candidate_disposition: None,
        };
        let mut changed = classification.clone();
        changed
            .labels
            .first_mut()
            .expect("generated label")
            .citation_decisive_clauses = vec!["values are available".to_owned()];

        assert_ne!(
            label_decisive_clause_signature(&classification),
            label_decisive_clause_signature(&changed)
        );
    }

    #[test]
    fn authority_subject_comparison_ignores_subject_binding_order() {
        let profile = ContractProfile {
            schema_version: 3,
            name: "profile".to_owned(),
            interface: "API".to_owned(),
            audience: "users".to_owned(),
            entry_points: vec!["API.run".to_owned()],
            internal_surfaces: Vec::new(),
            subject_scopes: vec![
                ContractSubjectScope {
                    id: "first".to_owned(),
                    path_prefix: "first".to_owned(),
                },
                ContractSubjectScope {
                    id: "second".to_owned(),
                    path_prefix: "second".to_owned(),
                },
            ],
            authorities: Vec::new(),
            cli_help: None,
            unresolved: Vec::new(),
        };

        assert_eq!(
            authority_subject_signature(&profile, &["second".to_owned(), "first".to_owned()]),
            authority_subject_signature(&profile, &["first".to_owned(), "second".to_owned()])
        );
        let mut changed_root_profile = profile.clone();
        changed_root_profile
            .subject_scopes
            .get_mut(1)
            .expect("second subject scope")
            .path_prefix = "changed".to_owned();
        assert_ne!(
            authority_subject_signature(&profile, &["first".to_owned(), "second".to_owned()]),
            authority_subject_signature(
                &changed_root_profile,
                &["first".to_owned(), "second".to_owned()]
            )
        );
    }

    #[test]
    fn comparison_keeps_same_category_field_values_bound_to_observed_facts() {
        let label =
            |fact: &str, rationale: &str, clause: &str, strength: &str, counterexample: &str| {
                ClassificationLabel {
                    kind: ClassificationKind::Documented,
                    evidence_status: EvidenceStatus::Confirmed,
                    observed_fact: fact.to_owned(),
                    rationale: rationale.to_owned(),
                    citations: Vec::new(),
                    inspected_authority_rule_ids: Vec::new(),
                    missing_premise: None,
                    incidental_reason: None,
                    decisive_clause: Some(clause.to_owned()),
                    citation_decisive_clauses: Vec::new(),
                    observation_strength: Some(strength.to_owned()),
                    passing_counterexample: Some(counterexample.to_owned()),
                    claim_scope: None,
                }
            };
        let left = Classification {
            assertion_id: "A000001".to_owned(),
            actual_outcome: "outcome".to_owned(),
            judgment_basis: JudgmentBasis::PredicateEvidence,
            labels: vec![
                label(
                    "fact F",
                    "rationale F",
                    "clause F",
                    "exact",
                    "alternative F",
                ),
                label(
                    "fact G",
                    "rationale G",
                    "clause G",
                    "ordering",
                    "alternative G",
                ),
            ],
            calling_test_ids: Vec::new(),
            test_perspectives: Vec::new(),
            unlinked_reason: None,
            unresolved_caller_reason: None,
            review_reason: None,
            clarification_group: None,
            candidate_role: None,
            candidate_disposition: None,
        };
        let right = Classification {
            labels: vec![
                label(
                    "fact F",
                    "rationale G",
                    "clause G",
                    "ordering",
                    "alternative G",
                ),
                label(
                    "fact G",
                    "rationale F",
                    "clause F",
                    "exact",
                    "alternative F",
                ),
            ],
            ..left.clone()
        };

        assert_ne!(
            label_rationale_signature(&left),
            label_rationale_signature(&right)
        );
        assert_ne!(
            label_decisive_clause_signature(&left),
            label_decisive_clause_signature(&right)
        );
        assert_ne!(
            label_observation_strength_signature(&left),
            label_observation_strength_signature(&right)
        );
        assert_ne!(
            label_counterexample_signature(&left),
            label_counterexample_signature(&right)
        );
        assert_eq!(
            label_rationale_signature(&left),
            label_rationale_signature(&left)
        );
    }

    #[test]
    fn comparison_detects_authority_swaps_between_observed_facts() {
        let label = |fact: &str, rule: &str| ClassificationLabel {
            kind: ClassificationKind::Documented,
            evidence_status: EvidenceStatus::Confirmed,
            observed_fact: fact.to_owned(),
            rationale: "The cited public rule requires the observed predicate.".to_owned(),
            citations: vec![Citation {
                path: "docs/api.md".to_owned(),
                line: NonZeroUsize::MIN,
                end_line: NonZeroUsize::MIN,
                owner: "api".to_owned(),
                source_role: "markdownDocumentation".to_owned(),
                excerpt: "Required behavior.".to_owned(),
                authority_rule_id: Some(rule.to_owned()),
            }],
            inspected_authority_rule_ids: Vec::new(),
            missing_premise: None,
            incidental_reason: None,
            decisive_clause: None,
            citation_decisive_clauses: Vec::new(),
            observation_strength: None,
            passing_counterexample: None,
            claim_scope: None,
        };
        let mut left = Classification {
            assertion_id: "A000001".to_owned(),
            actual_outcome: "ready".to_owned(),
            judgment_basis: JudgmentBasis::PredicateEvidence,
            labels: vec![label("fact A", "rule-a"), label("fact B", "rule-b")],
            calling_test_ids: Vec::new(),
            test_perspectives: Vec::new(),
            unlinked_reason: None,
            unresolved_caller_reason: None,
            review_reason: None,
            clarification_group: None,
            candidate_role: None,
            candidate_disposition: None,
        };
        let right = Classification {
            labels: vec![label("fact A", "rule-b"), label("fact B", "rule-a")],
            ..left.clone()
        };
        let left_signature = authority_signature(&left);
        let right_signature = authority_signature(&right);

        assert_ne!(left_signature, right_signature);
        assert_eq!(authority_rule_list(&left_signature), ["rule-a", "rule-b"]);
        assert_eq!(authority_rule_list(&right_signature), ["rule-a", "rule-b"]);
        left.labels.reverse();
        assert_eq!(authority_signature(&left), left_signature);
    }
}
