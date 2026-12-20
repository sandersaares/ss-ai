//! Direct protocol transactions and snapshot validation.
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::string_slice,
    reason = "The bounded fixtures and parser-produced byte offsets make these operations explicit"
)]
#![allow(
    clippy::assertions_on_result_states,
    reason = "These assertions check whether the operation is accepted or rejected"
)]
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::panic::{RefUnwindSafe, UnwindSafe};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_assessment::{
    Assessment, AssessmentEvidence, AssessmentState, BatchJudgmentItem, BatchJudgmentRequest,
    BatchReadItem, BatchReadRequest, Change, ConclusionGroup, Content, ContextRequest, Disposition,
    FinalSynthesis, FocusAreaBatchVerdict, FocusAreaBatchVerdictInput, FocusAreaBinding,
    FocusAreaRef, FocusAreaVerdict, FocusAreaVerdictInput, FocusAreaViolation, GroupedConclusions,
    Inventory, Judgment, Note, SelfAuthoredExemption, SelfAuthoredRequest,
    SelfAuthoredRequestDocument, SelfAuthoredRequestKind, Side, SourceSide, change_id,
};
use static_assertions::assert_impl_all;

assert_impl_all!(BatchReadItem: UnwindSafe, RefUnwindSafe);
assert_impl_all!(BatchReadRequest: UnwindSafe, RefUnwindSafe);
assert_impl_all!(BatchJudgmentItem: UnwindSafe, RefUnwindSafe);
assert_impl_all!(BatchJudgmentRequest: UnwindSafe, RefUnwindSafe);
assert_impl_all!(GroupedConclusions: UnwindSafe, RefUnwindSafe);
assert_impl_all!(FinalSynthesis: UnwindSafe, RefUnwindSafe);

/// Deliver bounded native batches without deriving offsets in the worker.
fn deliver_required(assessment: &mut Assessment, discussion: &str) -> u64 {
    let token = assessment.read_token().unwrap();
    let page = assessment.read_next(&token, "policy", discussion).unwrap();
    assert!(serde_json::to_vec_pretty(&page).unwrap().len() < 16_384);
    assert!(
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item.get("text").is_some() && item.get("contentDigest").is_some())
    );
    1
}

fn grouped(
    assessment: &Assessment,
    changes: &[&str],
    disposition: Disposition,
) -> GroupedConclusions {
    GroupedConclusions {
        state_token: assessment.state_token().unwrap(),
        groups: vec![ConclusionGroup {
            changes: changes
                .iter()
                .map(|reference| (*reference).to_owned())
                .collect(),
            disposition,
            rationale: "The examined edits preserve the relevant behavior.".into(),
            evidence: Vec::new(),
            self_authored_exemptions: Vec::new(),
        }],
    }
}

fn synthesis(assessment: &Assessment) -> FinalSynthesis {
    FinalSynthesis {
        state_token: assessment.state_token().unwrap(),
        disposition: Disposition::Insignificant,
        rationale: "The combined changes preserve behavior and introduce no relevant regression."
            .into(),
        discussion: "The discussion presents no unresolved material objection.".into(),
        unresolved_concerns: Vec::new(),
        evidence: Vec::new(),
        self_authored_exemptions: Vec::new(),
    }
}

#[test]
fn grouped_conclusions_and_single_synthesis_require_no_discussion_notes_or_checks() {
    let mut assessment = fixture("discussion", 2);
    let metadata = assessment.summary(0, 100, "policy", "discussion").unwrap();
    assert_eq!(metadata["changes"][0]["reference"], "c1");
    deliver_required(&mut assessment, "discussion");
    let response = assessment
        .conclude(
            grouped(&assessment, &["c1", "c2"], Disposition::Insignificant),
            "policy",
            "discussion",
        )
        .unwrap();
    assert_eq!(response["concludedChangeCount"], 2);
    assert!(response.get("items").is_none());
    assessment
        .synthesize(synthesis(&assessment), "policy", "discussion")
        .unwrap();
    assert!(assessment.rationale().unwrap().contains("combined changes"));
    assert_eq!(assessment.status(false), "readyToReapprove");
    let persisted = serde_json::to_value(&assessment).unwrap();
    assert!(persisted["checkpoints"]["discussion"].is_null());
    assert_eq!(persisted["checkpoints"]["resolutions"], json!({}));
    let reloaded: Assessment = serde_json::from_value(persisted).unwrap();
    reloaded
        .validate("snapshot", "policy", "policy", "discussion")
        .unwrap();
}

/// Notices explain blocking effects without exposing the retained discussion assessment.
#[test]
fn refusal_explanations_list_distinct_reasons_without_discussion_or_coverage_noise() {
    let mut assessment = fixture("discussion", 2);
    deliver_required(&mut assessment, "discussion");
    let mut conclusions = grouped(&assessment, &["c1"], Disposition::Significant);
    conclusions.groups[0].rationale =
        "The new API removes the caller's cancellation control.".into();
    conclusions.groups.push(ConclusionGroup {
        changes: vec!["c2".into()],
        disposition: Disposition::Uncertain,
        rationale: "The retry loop may submit the same payment twice.\nIts success path no longer records completion.".into(),
        evidence: Vec::new(),
        self_authored_exemptions: Vec::new(),
    });
    assessment
        .conclude(conclusions, "policy", "discussion")
        .unwrap();
    let mut reasoning = synthesis(&assessment);
    reasoning.disposition = Disposition::Significant;
    reasoning.rationale = "The new API removes the caller's cancellation control.".into();
    reasoning.discussion = "Unrelated editorial changes need no further review.".into();
    reasoning.unresolved_concerns = vec!["The failure path can leave a payment untracked.".into()];
    assessment
        .synthesize(reasoning, "policy", "discussion")
        .unwrap();
    let explanation = assessment.refusal_explanation().unwrap();
    assert_eq!(
        explanation,
        "- The new API removes the caller's cancellation control.\n\n- The retry loop may submit the same payment twice.\n  Its success path no longer records completion.\n\n- The failure path can leave a payment untracked."
    );
    assert!(!explanation.contains("Material discussion"));
    assert!(!explanation.contains("editorial"));
    assert!(!explanation.contains("Partial assessment"));
}

#[test]
fn concise_json_needs_no_empty_fields_or_agent_authored_bookkeeping() {
    let mut assessment = fixture("discussion", 1);
    deliver_required(&mut assessment, "discussion");
    let request = serde_json::from_value(json!({
        "stateToken": assessment.state_token().unwrap(),
        "groups": [{"changes": ["c1"], "disposition": "insignificant", "rationale": "Behavior remains unchanged."}]
    })).unwrap();
    assessment
        .conclude(request, "policy", "discussion")
        .unwrap();
    let final_reasoning = serde_json::from_value(json!({
        "stateToken": assessment.state_token().unwrap(),
        "disposition": "insignificant",
        "rationale": "The combined changes preserve behavior.",
        "discussion": "No material objection remains."
    }))
    .unwrap();
    assessment
        .synthesize(final_reasoning, "policy", "discussion")
        .unwrap();
    assert_eq!(assessment.status(false), "readyToReapprove");
    assert!(
        assessment
            .conclude(
                grouped(&assessment, &["c1"], Disposition::Significant),
                "policy",
                "discussion"
            )
            .is_err()
    );
}

#[test]
fn final_synthesis_cannot_hide_significant_uncertain_or_unresolved_conclusions() {
    for member in [
        Disposition::Insignificant,
        Disposition::Significant,
        Disposition::Uncertain,
    ] {
        let mut assessment = fixture("discussion", 1);
        deliver_required(&mut assessment, "discussion");
        assessment
            .conclude(
                grouped(&assessment, &["c1"], member),
                "policy",
                "discussion",
            )
            .unwrap();
        let mut final_reasoning = synthesis(&assessment);
        if member == Disposition::Insignificant {
            final_reasoning
                .unresolved_concerns
                .push("A relevant interaction remains uncertain.".into());
        }
        assessment
            .synthesize(final_reasoning, "policy", "discussion")
            .unwrap();
        assert_ne!(assessment.status(false), "readyToReapprove");
        assessment
            .validate("snapshot", "policy", "policy", "discussion")
            .unwrap();
    }
}

#[test]
fn native_evidence_batches_handle_escaped_unicode_empty_documents_and_partial_significance() {
    let discussion = "\\\"😀\n".repeat(4_000);
    let mut assessment = fixture(&discussion, 2);
    deliver_required(&mut assessment, &discussion);
    let progress = assessment
        .progress_with_evidence("policy", &discussion)
        .unwrap();
    assert_eq!(
        progress["requiredDocumentCount"],
        progress["deliveredRequiredDocumentCount"]
    );
    let mut empty = fixture("", 0);
    deliver_required(&mut empty, "");
    empty.synthesize(synthesis(&empty), "policy", "").unwrap();
    assert_eq!(empty.status(true), "wouldReapprove");
    assessment
        .conclude(
            grouped(&assessment, &["c1"], Disposition::Significant),
            "policy",
            &discussion,
        )
        .unwrap();
    assessment
        .finish_partial(
            "c1",
            "The examined change requires review.",
            "policy",
            &discussion,
        )
        .unwrap();
    assert_eq!(assessment.status(false), "needsReview");
    assert_eq!(assessment.progress()["judgedChangeCount"], 1);
    assert_eq!(assessment.progress()["partialSignificant"], true);
    assessment
        .validate("snapshot", "policy", "policy", &discussion)
        .unwrap();
}

#[test]
fn invalid_self_authored_exemptions_are_rejected() {
    let (mut assessment, id) = fixture_with_self_request();
    read(&mut assessment, "policy", "policy", "discussion");
    read(
        &mut assessment,
        &format!("{id}:patch"),
        "policy",
        "discussion",
    );
    let base = SelfAuthoredExemption {
        provider_comment_id: "github:issue-comment:1".into(),
        author_account_id: "account".into(),
        change_id: "c1".into(),
        fixing_commit: "e".repeat(40),
        affected_effect: "Requested hunk.".into(),
        rationale: "Directly implements the request.".into(),
        overridden_focus_area_id: None,
        overridden_chapter_id: None,
    };
    let mut unknown_comment = base.clone();
    unknown_comment.provider_comment_id = "github:issue-comment:missing".into();
    let mut wrong_author = base.clone();
    wrong_author.author_account_id = "other".into();
    let mut unknown_change = base;
    unknown_change.change_id = "c2".into();
    for exemption in [unknown_comment, wrong_author, unknown_change] {
        let mut group = grouped(&assessment, &["c1"], Disposition::Insignificant);
        group.groups[0].self_authored_exemptions = vec![exemption];
        assert!(assessment.conclude(group, "policy", "discussion").is_err());
    }
}

#[test]
fn exemption_binds_fixing_commit_across_files_and_rejects_ineligible_commits() {
    let changes = ["first.rs", "second.rs"]
        .map(|path| {
            let old = Side {
                path: path.into(),
                object: "a".repeat(40),
                mode: "100644".into(),
                content: Content::Text {
                    text: "old\n".into(),
                },
            };
            let new = Side {
                path: path.into(),
                object: "b".repeat(40),
                mode: "100644".into(),
                content: Content::Text {
                    text: "new\n".into(),
                },
            };
            Change {
                id: change_id("M", Some(&old), Some(&new)).unwrap(),
                kind: "M".into(),
                old: Some(old),
                new: Some(new),
            }
        })
        .into_iter()
        .collect::<Vec<_>>();
    let first_fix = "d".repeat(40);
    let second_fix = "e".repeat(40);
    let pre_fix = "f".repeat(40);
    let document = SelfAuthoredRequestDocument {
        schema_version: 2,
        snapshot_digest: "snapshot".into(),
        discussion_digest: format!("{:x}", Sha256::digest(b"discussion")),
        authenticated_account_id: "account".into(),
        approval_anchor_review_id: "review".into(),
        approval_anchor_timestamp: "2026-01-01T00:00:00Z".into(),
        commit_timestamps: BTreeMap::from([
            (pre_fix.clone(), Some("2026-01-01T11:00:00Z".into())),
            (first_fix.clone(), Some("2026-01-02T00:00:00Z".into())),
            (second_fix.clone(), Some("2026-01-03T00:00:00Z".into())),
        ]),
        change_commits: BTreeMap::from([
            (
                changes[0].id.clone(),
                vec![first_fix.clone(), pre_fix.clone()],
            ),
            (changes[1].id.clone(), vec![second_fix.clone()]),
        ]),
        requests: vec![SelfAuthoredRequest {
            provider_comment_id: "github:issue-comment:1".into(),
            author_account_id: "account".into(),
            kind: SelfAuthoredRequestKind::GitHubIssueComment,
            created_at: "2026-01-01T12:00:00Z".into(),
            updated_at: None,
            effective_timestamp: "2026-01-01T12:00:00Z".into(),
            eligible_commits: vec![first_fix.clone(), second_fix.clone()],
            path: None,
            line: None,
            hunk_reference: None,
            body: "Update both files to implement this request.".into(),
        }],
        excluded_chronology_diagnostics: Vec::new(),
    };
    let inventory = Inventory {
        old_commit: "a".repeat(40),
        new_commit: "b".repeat(40),
        old_tree: "c".repeat(40),
        new_tree: "d".repeat(40),
        target_projection: None,
        changes,
        complete: true,
    };
    let patches = [
        "@@ -1 +1 @@\n-old\n+new\n".to_owned(),
        "@@ -1 +1 @@\n-old\n+new\n".to_owned(),
    ];
    let mut assessment = Assessment::new_direct_with_self_requests(
        inventory,
        &patches,
        "snapshot",
        "policy",
        "discussion",
        document,
    )
    .unwrap();
    deliver_required(&mut assessment, "discussion");
    let base = SelfAuthoredExemption {
        provider_comment_id: "github:issue-comment:1".into(),
        author_account_id: "account".into(),
        change_id: "c1".into(),
        fixing_commit: first_fix,
        affected_effect: "The first file implements the request.".into(),
        rationale: "The exempt effect is directly requested.".into(),
        overridden_focus_area_id: None,
        overridden_chapter_id: None,
    };
    for fixing_commit in [pre_fix, second_fix.clone(), "invalid".into()] {
        let mut exemption = base.clone();
        exemption.fixing_commit = fixing_commit;
        let mut conclusions = grouped(&assessment, &["c1"], Disposition::Insignificant);
        conclusions.groups[0].self_authored_exemptions = vec![exemption];
        assert!(
            assessment
                .conclude(conclusions, "policy", "discussion")
                .is_err()
        );
    }
    let first = base.clone();
    let mut second = base;
    second.change_id = "c2".into();
    second.fixing_commit = second_fix;
    second.affected_effect = "The second file implements the request.".into();
    let mut conclusions = grouped(&assessment, &["c1", "c2"], Disposition::Insignificant);
    conclusions.groups[0].self_authored_exemptions = vec![first, second];
    assessment
        .conclude(conclusions, "policy", "discussion")
        .unwrap();
}

#[test]
fn decision_digest_binds_self_request_digest_and_exemptions() {
    let complete = |with_exemption: bool| {
        let (mut assessment, id) = fixture_with_self_request();
        read(&mut assessment, "policy", "policy", "discussion");
        read(
            &mut assessment,
            &format!("{id}:patch"),
            "policy",
            "discussion",
        );
        read(&mut assessment, "self-requests", "policy", "discussion");
        let mut conclusions = grouped(&assessment, &["c1"], Disposition::Significant);
        if with_exemption {
            conclusions.groups[0].self_authored_exemptions = vec![SelfAuthoredExemption {
                provider_comment_id: "github:issue-comment:1".into(),
                author_account_id: "account".into(),
                change_id: "c1".into(),
                fixing_commit: "e".repeat(40),
                affected_effect: "Requested effect.".into(),
                rationale: "The request directly authorizes this hunk.".into(),
                overridden_focus_area_id: None,
                overridden_chapter_id: None,
            }];
        }
        assessment
            .conclude(conclusions, "policy", "discussion")
            .unwrap();
        assessment
            .finish_partial("c1", "Another regression remains.", "policy", "discussion")
            .unwrap();
        (
            assessment.digest.clone().unwrap(),
            assessment.summary(0, 1, "policy", "discussion").unwrap()["selfRequestsDigest"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    };
    let (without, without_requests_digest) = complete(false);
    let (with, with_requests_digest) = complete(true);
    assert_eq!(without_requests_digest, with_requests_digest);
    assert_ne!(without, with);
}

fn focus_binding(count: usize) -> FocusAreaBinding {
    FocusAreaBinding {
        source_digest: "focus-source".into(),
        focus_areas: (0..count)
            .map(|index| FocusAreaRef {
                focus_area_id: format!("f{}", index.saturating_add(1)),
                title: format!("Focus {}", index.saturating_add(1)),
                file_path: format!("focus-areas/focus-f{}.md", index.saturating_add(1)),
                file_sha256: format!("d{}", index.saturating_add(1)),
                chapter_ids: vec!["mandatory".into()],
            })
            .collect(),
        excluded_focus_area_ids: vec!["f-excluded".into()],
    }
}

fn focus_verdict(
    focus_area_id: &str,
    focus_area_digest: &str,
    disposition: Disposition,
) -> FocusAreaVerdict {
    let significant = disposition == Disposition::Significant;
    FocusAreaVerdict {
        snapshot_digest: "snapshot".into(),
        focus_area_id: focus_area_id.into(),
        focus_area_digest: focus_area_digest.into(),
        disposition,
        rationale: match disposition {
            Disposition::Insignificant => "The focus area's mandatory rules are satisfied.".into(),
            Disposition::Significant => "A mandatory invariant is violated.".into(),
            Disposition::Uncertain => {
                "The available evidence leaves a required rule uncertain.".into()
            }
        },
        violations: if significant {
            vec![FocusAreaViolation {
                chapter_id: "mandatory".into(),
                guideline_summary: "Preserve the required invariant.".into(),
                change_id: "c1".into(),
            }]
        } else {
            Vec::new()
        },
        evidence: if significant {
            vec!["c1:patch".into()]
        } else {
            Vec::new()
        },
        self_authored_exemptions: Vec::new(),
    }
}

fn pause_for_focus_checks(change_count: usize, focus_count: usize) -> Assessment {
    let mut assessment = fixture_unbound("discussion", change_count);
    assessment
        .bind_focus_areas(focus_binding(focus_count))
        .unwrap();
    deliver_required(&mut assessment, "discussion");
    if change_count != 0 {
        let changes = (1..=change_count)
            .map(|index| format!("c{index}"))
            .collect::<Vec<_>>();
        let references = changes.iter().map(String::as_str).collect::<Vec<_>>();
        assessment
            .conclude(
                grouped(&assessment, &references, Disposition::Insignificant),
                "policy",
                "discussion",
            )
            .unwrap();
    }
    let response = assessment
        .synthesize(synthesis(&assessment), "policy", "discussion")
        .unwrap();
    assert_eq!(response["status"], "awaitingFocusAreaChecks");
    assert_eq!(response["nextFocusAreaId"], "f1");
    assert_eq!(response["totalFocusAreas"], focus_count);
    assessment
}

#[test]
fn focus_area_override_exemption_is_preserved_in_final_cumulative_judgment() {
    let (mut assessment, id) = fixture_with_self_request();
    assessment.bind_focus_areas(focus_binding(1)).unwrap();
    deliver_required(&mut assessment, "discussion");
    read(&mut assessment, "self-requests", "policy", "discussion");
    assessment
        .conclude(
            grouped(&assessment, &["c1"], Disposition::Insignificant),
            "policy",
            "discussion",
        )
        .unwrap();
    assessment
        .synthesize(synthesis(&assessment), "policy", "discussion")
        .unwrap();
    let mut verdict = focus_verdict("f1", "d1", Disposition::Insignificant);
    verdict.self_authored_exemptions = vec![SelfAuthoredExemption {
        provider_comment_id: "github:issue-comment:1".into(),
        author_account_id: "account".into(),
        change_id: "c1".into(),
        fixing_commit: "e".repeat(40),
        affected_effect: "The requested implementation changes this effect.".into(),
        rationale: "The exact self-authored request authorizes this focus-area exception.".into(),
        overridden_focus_area_id: Some("f1".into()),
        overridden_chapter_id: Some("mandatory".into()),
    }];
    assessment
        .record_focus_area(verdict, "policy", "discussion")
        .unwrap();
    let persisted = serde_json::to_value(&assessment).unwrap();
    assert_eq!(
        persisted["cumulative"]["selfAuthoredExemptions"][0]["changeId"],
        id
    );
    assert_eq!(
        persisted["focusAreaVerdicts"][0]["selfAuthoredExemptions"][0]["overriddenFocusAreaId"],
        "f1"
    );
}

#[test]
fn focus_area_override_rejects_unknown_chapters() {
    let (mut assessment, _) = fixture_with_self_request();
    assessment.bind_focus_areas(focus_binding(1)).unwrap();
    deliver_required(&mut assessment, "discussion");
    read(&mut assessment, "self-requests", "policy", "discussion");
    assessment
        .conclude(
            grouped(&assessment, &["c1"], Disposition::Insignificant),
            "policy",
            "discussion",
        )
        .unwrap();
    assessment
        .synthesize(synthesis(&assessment), "policy", "discussion")
        .unwrap();
    let mut verdict = focus_verdict("f1", "d1", Disposition::Insignificant);
    verdict.self_authored_exemptions = vec![SelfAuthoredExemption {
        provider_comment_id: "github:issue-comment:1".into(),
        author_account_id: "account".into(),
        change_id: "c1".into(),
        fixing_commit: "e".repeat(40),
        affected_effect: "The requested implementation changes this effect.".into(),
        rationale: "The request authorizes the exception.".into(),
        overridden_focus_area_id: Some("f1".into()),
        overridden_chapter_id: Some("unknown".into()),
    }];
    assert!(
        assessment
            .record_focus_area(verdict, "policy", "discussion")
            .is_err()
    );
}

#[test]
fn focus_areas_progress_in_order_and_derive_authoritative_digests() {
    let mut assessment = pause_for_focus_checks(1, 2);
    assert_eq!(assessment.status(false), "awaitingFocusAreaChecks");
    assert_eq!(assessment.next_focus_area().unwrap().focus_area_id, "f1");
    assert!(
        assessment
            .record_focus_area(
                focus_verdict("f2", "d2", Disposition::Insignificant),
                "policy",
                "discussion",
            )
            .is_err()
    );
    let page = assessment.focus_areas_page(0, 1, true).unwrap();
    assert_eq!(page["items"][0]["focusAreaId"], "f1");
    assert_eq!(page["nextOffset"], 1);

    let response = assessment
        .record_focus_area(
            focus_verdict("f1", "untrusted", Disposition::Insignificant),
            "policy",
            "discussion",
        )
        .unwrap();
    assert_eq!(response["status"], "awaitingFocusAreaChecks");
    assert_eq!(response["nextFocusAreaId"], "f2");
    let serialized = serde_json::to_value(&assessment).unwrap();
    assert_eq!(
        serialized["focusAreaVerdicts"][0]["snapshotDigest"],
        "snapshot"
    );
    assert_eq!(serialized["focusAreaVerdicts"][0]["focusAreaDigest"], "d1");
}

#[test]
fn significant_focus_area_short_circuits_and_reloads_as_a_valid_prefix() {
    let mut assessment = pause_for_focus_checks(1, 3);
    let response = assessment
        .record_focus_area(
            focus_verdict("f1", "d1", Disposition::Significant),
            "policy",
            "discussion",
        )
        .unwrap();
    assert_eq!(response["status"], "complete");
    assert_eq!(response["shortCircuited"], true);
    assert_eq!(response["remainingFocusAreas"], 2);
    assert_eq!(assessment.status(false), "needsReview");
    assert!(
        assessment
            .record_focus_area(
                focus_verdict("f2", "d2", Disposition::Insignificant),
                "policy",
                "discussion",
            )
            .is_err()
    );

    let serialized = serde_json::to_value(&assessment).unwrap();
    let reloaded: Assessment = serde_json::from_value(serialized.clone()).unwrap();
    reloaded
        .validate("snapshot", "policy", "policy", "discussion")
        .unwrap();

    let mut tampered = serialized;
    tampered["focusAreaVerdicts"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::to_value(focus_verdict("f2", "d2", Disposition::Insignificant)).unwrap());
    let mut reloaded: Assessment = serde_json::from_value(tampered).unwrap();
    assert!(
        reloaded
            .validate("snapshot", "policy", "policy", "discussion")
            .is_err()
    );
    assert!(
        reloaded
            .record_focus_area(
                focus_verdict("f2", "d2", Disposition::Insignificant),
                "policy",
                "discussion",
            )
            .is_err()
    );
}

#[test]
fn uncertain_focus_area_continues_and_later_significant_wins() {
    let mut assessment = pause_for_focus_checks(1, 2);
    let uncertain = assessment
        .record_focus_area(
            focus_verdict("f1", "d1", Disposition::Uncertain),
            "policy",
            "discussion",
        )
        .unwrap();
    assert_eq!(uncertain["status"], "awaitingFocusAreaChecks");

    let significant = assessment
        .record_focus_area(
            focus_verdict("f2", "d2", Disposition::Significant),
            "policy",
            "discussion",
        )
        .unwrap();
    assert_eq!(significant["disposition"], "significant");
    assert_eq!(assessment.status(false), "needsReview");
}

#[test]
fn all_uncertain_or_insignificant_focus_areas_finalize_with_native_precedence() {
    let mut uncertain = pause_for_focus_checks(1, 2);
    for (focus_area_id, digest) in [("f1", "d1"), ("f2", "d2")] {
        _ = uncertain
            .record_focus_area(
                focus_verdict(focus_area_id, digest, Disposition::Uncertain),
                "policy",
                "discussion",
            )
            .unwrap();
    }
    assert_eq!(uncertain.status(false), "failed");

    let mut insignificant = pause_for_focus_checks(1, 2);
    for (focus_area_id, digest) in [("f1", "d1"), ("f2", "d2")] {
        _ = insignificant
            .record_focus_area(
                focus_verdict(focus_area_id, digest, Disposition::Insignificant),
                "policy",
                "discussion",
            )
            .unwrap();
    }
    assert_eq!(insignificant.status(false), "readyToReapprove");
    let reloaded: Assessment =
        serde_json::from_str(&serde_json::to_string(&insignificant).unwrap()).unwrap();
    reloaded
        .validate("snapshot", "policy", "policy", "discussion")
        .unwrap();
}

#[test]
fn zero_focus_areas_finalize_core_synthesis_without_dispatch() {
    let mut assessment = fixture("discussion", 1);
    assessment.bind_focus_areas(focus_binding(0)).unwrap();
    deliver_required(&mut assessment, "discussion");
    assessment
        .conclude(
            grouped(&assessment, &["c1"], Disposition::Insignificant),
            "policy",
            "discussion",
        )
        .unwrap();
    assessment
        .synthesize(synthesis(&assessment), "policy", "discussion")
        .unwrap();
    assert_eq!(assessment.status(false), "readyToReapprove");
}

#[test]
fn prepared_assessment_requires_an_explicit_verified_focus_area_binding() {
    let prepared = pause_for_focus_checks(1, 1);
    let mut missing_direct = serde_json::to_value(&prepared).unwrap();
    missing_direct["focusAreaBinding"] = Value::Null;
    let missing_direct_json = serde_json::to_string(&missing_direct).unwrap();
    assert!(serde_json::from_str::<Assessment>(&missing_direct_json).is_err());

    let mut missing = serde_json::to_value(prepared.to_state()).unwrap();
    missing["focusAreaBinding"] = Value::Null;
    let missing: AssessmentState = serde_json::from_value(missing).unwrap();
    let evidence: AssessmentEvidence =
        serde_json::from_slice(&prepared.serialize_evidence().unwrap()).unwrap();
    assert!(Assessment::from_parts(missing, evidence).is_err());

    let mut unbound = fixture_unbound("discussion", 1);
    deliver_required(&mut unbound, "discussion");
    unbound
        .conclude(
            grouped(&unbound, &["c1"], Disposition::Insignificant),
            "policy",
            "discussion",
        )
        .unwrap();
    assert!(
        unbound
            .synthesize(synthesis(&unbound), "policy", "discussion")
            .is_err()
    );

    let verified_empty = fixture("discussion", 1);
    let evidence: AssessmentEvidence =
        serde_json::from_slice(&verified_empty.serialize_evidence().unwrap()).unwrap();
    Assessment::from_parts(verified_empty.to_state(), evidence).unwrap();
}

#[test]
fn focus_area_batches_preserve_order_and_short_circuit_immediately() {
    let mut assessment = pause_for_focus_checks(1, 5);
    let later = FocusAreaBatchVerdictInput {
        verdicts: vec![
            FocusAreaVerdictInput::from(&focus_verdict("f5", "d5", Disposition::Significant)),
            FocusAreaVerdictInput::from(&focus_verdict("f4", "d4", Disposition::Insignificant)),
        ],
    };
    assert!(
        assessment
            .validate_focus_area_batch(&later, "policy", "discussion")
            .is_err()
    );

    let later = FocusAreaBatchVerdictInput {
        verdicts: vec![
            FocusAreaVerdictInput::from(&focus_verdict("f4", "d4", Disposition::Insignificant)),
            FocusAreaVerdictInput::from(&focus_verdict("f5", "d5", Disposition::Insignificant)),
        ],
    };
    assessment
        .validate_focus_area_batch(&later, "policy", "discussion")
        .unwrap();

    let first = FocusAreaBatchVerdict {
        verdicts: vec![
            focus_verdict("f1", "d1", Disposition::Insignificant),
            focus_verdict("f2", "d2", Disposition::Significant),
            focus_verdict("f3", "d3", Disposition::Insignificant),
        ],
    };
    let response = assessment
        .record_focus_area_batch(&first, "policy", "discussion")
        .unwrap();
    assert_eq!(response["status"], "complete");
    assert_eq!(response["shortCircuited"], true);
    assert_eq!(assessment.recorded_focus_area_count(), 2);
}

#[test]
fn omitted_change_ids_read_the_full_comparison_including_empty_comparisons() {
    let assessment = pause_for_focus_checks(2, 1);
    let page = assessment.read_change_evidence(&[], 0, 16_384).unwrap();
    let text = page["text"].as_str().unwrap();
    assert!(text.contains("=== c1:patch ==="));
    assert!(text.contains("=== c2:patch ==="));
    assert_eq!(page["complete"], true);

    let empty = pause_for_focus_checks(0, 1);
    let page = empty.read_change_evidence(&[], 0, 1).unwrap();
    assert_eq!(page["text"], "");
    assert_eq!(page["totalCharacters"], 0);
    assert_eq!(page["complete"], true);
}

#[test]
fn finish_rejects_incomplete_focus_area_queue_after_core_coverage() {
    let mut assessment = pause_for_focus_checks(1, 2);
    assert!(assessment.finish("policy", "discussion").is_err());
    let first = assessment
        .record_focus_area(
            focus_verdict("f1", "d1", Disposition::Insignificant),
            "policy",
            "discussion",
        )
        .unwrap();
    assert_eq!(first["status"], "awaitingFocusAreaChecks");
    assert!(assessment.finish("policy", "discussion").is_err());
}

fn fixture(discussion: &str, count: usize) -> Assessment {
    let mut assessment = fixture_unbound(discussion, count);
    assessment.bind_focus_areas(focus_binding(0)).unwrap();
    assessment
}

fn fixture_unbound(discussion: &str, count: usize) -> Assessment {
    let mut changes = Vec::new();
    let mut patches = Vec::new();
    for index in 0..count {
        let side = |text: &str, object: &str| Side {
            path: format!("file{index}"),
            object: object.repeat(40),
            mode: "100644".into(),
            content: Content::Text { text: text.into() },
        };
        let old = Some(side("old\n", "a"));
        let new = Some(side("new\n", "b"));
        changes.push(Change {
            id: change_id("M", old.as_ref(), new.as_ref()).unwrap(),
            kind: "M".into(),
            old,
            new,
        });
        patches.push("@@ -1 +1 @@\n-old\n+new\n".into());
    }
    Assessment::new_direct(
        Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: if count == 0 { "c" } else { "d" }.repeat(40),
            target_projection: None,
            changes,
            complete: true,
        },
        &patches,
        "snapshot",
        "policy",
        discussion,
    )
    .unwrap()
}

fn fixture_with_self_request() -> (Assessment, String) {
    let old = Side {
        path: "file".into(),
        object: "a".repeat(40),
        mode: "100644".into(),
        content: Content::Text {
            text: "old\n".into(),
        },
    };
    let new = Side {
        path: "file".into(),
        object: "b".repeat(40),
        mode: "100644".into(),
        content: Content::Text {
            text: "new\n".into(),
        },
    };
    let id = change_id("M", Some(&old), Some(&new)).unwrap();
    let document = SelfAuthoredRequestDocument {
        schema_version: 2,
        snapshot_digest: "snapshot".into(),
        discussion_digest: format!("{:x}", Sha256::digest(b"discussion")),
        authenticated_account_id: "account".into(),
        approval_anchor_review_id: "review".into(),
        approval_anchor_timestamp: "2026-01-01T00:00:00Z".into(),
        commit_timestamps: BTreeMap::from([("e".repeat(40), Some("2026-01-02T00:00:00Z".into()))]),
        change_commits: BTreeMap::from([(id.clone(), vec!["e".repeat(40)])]),
        requests: vec![SelfAuthoredRequest {
            provider_comment_id: "github:issue-comment:1".into(),
            author_account_id: "account".into(),
            kind: SelfAuthoredRequestKind::GitHubIssueComment,
            created_at: "2026-01-01T12:00:00Z".into(),
            updated_at: None,
            effective_timestamp: "2026-01-01T12:00:00Z".into(),
            eligible_commits: vec!["e".repeat(40)],
            path: None,
            line: None,
            hunk_reference: None,
            body: "Implement this requested behavior.".into(),
        }],
        excluded_chronology_diagnostics: Vec::new(),
    };
    let assessment = Assessment::new_direct_with_self_requests(
        Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "d".repeat(40),
            target_projection: None,
            changes: vec![Change {
                id: id.clone(),
                kind: "M".into(),
                old: Some(old),
                new: Some(new),
            }],
            complete: true,
        },
        &["@@ -1 +1 @@\n-old\n+new\n".into()],
        "snapshot",
        "policy",
        "discussion",
        document,
    )
    .unwrap();
    (assessment, id)
}

fn read(assessment: &mut Assessment, reference: &str, policy: &str, discussion: &str) {
    let mut offset = 0;
    loop {
        let page = assessment
            .read(reference, offset, usize::MAX, policy, discussion)
            .unwrap();
        if page["complete"] == true {
            break;
        }
        offset = usize::try_from(page["nextOffset"].as_u64().unwrap()).unwrap();
    }
}

fn judgment(id: &str) -> Judgment {
    Judgment {
        disposition: Disposition::Insignificant,
        rationale: "Examined the complete evidence.".into(),
        evidence: if id == "cumulative" {
            vec!["policy".into(), "discussion".into()]
        } else {
            vec![format!("{id}:patch")]
        },
        concerns: Vec::new(),
        interactions: Vec::new(),
        self_authored_exemptions: Vec::new(),
    }
}

fn note(reference: &str) -> Note {
    Note {
        observations: "Examined the discussion.".into(),
        interfaces: "No applicable interface.".into(),
        concerns: Vec::new(),
        interactions: Vec::new(),
        evidence: vec![reference.into()],
    }
}

fn request_read(assessment: &Assessment, items: Vec<BatchReadItem>) -> BatchReadRequest {
    BatchReadRequest {
        read_token: assessment.read_token().unwrap(),
        items,
    }
}

#[test]
fn compact_patch_references_select_the_same_unit_windows_as_exact_references() {
    let mut assessment = fixture("discussion", 1);
    let exact = format!("{}:patch", assessment.inventory.changes[0].id);
    let compact = "c1:patch";
    let full_units = assessment.units_for(Some(&exact), 0, 100).unwrap();
    assert_eq!(
        assessment.units_for(Some(compact), 0, 100).unwrap(),
        full_units
    );
    assert_eq!(
        assessment.compact_units_for(Some(compact), 0, 100).unwrap(),
        assessment.compact_units_for(Some(&exact), 0, 100).unwrap()
    );
    let plan = assessment
        .unit_read_plan(compact, 0, 100, "policy", "discussion")
        .unwrap();
    assert_eq!(
        plan,
        assessment
            .unit_read_plan(&exact, 0, 100, "policy", "discussion")
            .unwrap()
    );
    let count = usize::try_from(plan["items"][0]["count"].as_u64().unwrap()).unwrap();
    let delivered = assessment
        .read_units(
            compact,
            0,
            count,
            assessment.read_token().unwrap(),
            "policy",
            "discussion",
        )
        .unwrap();
    assert!(!delivered["items"].as_array().unwrap().is_empty());
    assert!(assessment.units_for(Some("c2:patch"), 0, 100).is_err());
    assert!(
        assessment
            .unit_read_plan("c2:patch", 0, 100, "policy", "discussion")
            .is_err()
    );
}

#[test]
fn cumulative_concern_supplies_a_rationale_for_derived_uncertainty() {
    let mut assessment = fixture("discussion", 1);
    deliver_required(&mut assessment, "discussion");
    assessment
        .conclude(
            grouped(&assessment, &["c1"], Disposition::Insignificant),
            "policy",
            "discussion",
        )
        .unwrap();
    let mut cumulative = judgment("cumulative");
    cumulative.rationale = "The combined behavior remains unresolved.".into();
    cumulative.concerns.push("Review the interaction.".into());
    assessment
        .record("cumulative", cumulative, None, "policy", "discussion")
        .unwrap();
    assessment.finish("policy", "discussion").unwrap();
    assert_eq!(assessment.disposition(), Some(Disposition::Uncertain));
    assert_eq!(
        assessment.rationale(),
        Some("The combined behavior remains unresolved.")
    );
    assessment
        .validate("snapshot", "policy", "policy", "discussion")
        .unwrap();
}

#[test]
fn adding_first_discussion_note_invalidates_prior_cumulative_reasoning() {
    let mut assessment = fixture("discussion", 1);
    deliver_required(&mut assessment, "discussion");
    assessment
        .conclude(
            grouped(&assessment, &["c1"], Disposition::Insignificant),
            "policy",
            "discussion",
        )
        .unwrap();
    assessment
        .record(
            "cumulative",
            judgment("cumulative"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    assessment
        .note(
            "discussion",
            note("discussion"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    assert_eq!(assessment.progress()["cumulativeJudgmentRecorded"], false);
    assessment
        .validate("snapshot", "policy", "policy", "discussion")
        .unwrap();
}

#[test]
fn summary_exposes_the_current_state_token_within_the_response_budget() {
    let mut assessment = fixture("discussion", 1);
    let first = assessment.summary(0, 100, "policy", "discussion").unwrap();
    assert_eq!(first["stateToken"], assessment.state_token().unwrap());
    assert_eq!(first["readToken"], assessment.read_token().unwrap());
    assert!(serde_json::to_vec_pretty(&first).unwrap().len() < 16_384);
    read(&mut assessment, "policy", "policy", "discussion");
    let next = assessment.summary(0, 100, "policy", "discussion").unwrap();
    assert_eq!(first["stateToken"], next["stateToken"]);
    assert_eq!(next["stateToken"], assessment.state_token().unwrap());
    assert_eq!(first["readToken"], next["readToken"]);
    assert!(serde_json::to_vec_pretty(&next).unwrap().len() < 16_384);
}

#[test]
fn incident_sized_inventories_need_fewer_pages_at_the_supported_limit() {
    // The path counts mirror the reported incidents without retaining their source.
    for count in [37, 50] {
        let assessment = fixture("discussion", count);
        let pages = |limit, compact| {
            let mut offset = 0;
            let mut ids = Vec::new();
            let mut calls = 0;
            loop {
                let page = if compact {
                    assessment.compact_summary(offset, limit, "policy", "discussion")
                } else {
                    assessment.summary(offset, limit, "policy", "discussion")
                }
                .unwrap();
                calls += 1;
                ids.extend(
                    page["changes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|change| change["reference"].as_str().unwrap().to_owned()),
                );
                match page["nextOffset"].as_u64() {
                    Some(next) => offset = usize::try_from(next).unwrap(),
                    None => break,
                }
            }
            (calls, ids)
        };
        let baseline = pages(10, false);
        let batched = pages(100, true);
        assert_eq!(baseline.1.len(), count);
        assert_eq!(batched.1, baseline.1);
        assert!(batched.0 < baseline.0);
    }
}

#[test]
fn compact_inventory_preserves_required_work_and_path_identity() {
    let assessment = fixture("discussion", 1);
    let full = assessment.summary(0, 100, "policy", "discussion").unwrap();
    let compact = assessment
        .compact_summary(0, 100, "policy", "discussion")
        .unwrap();
    for key in ["snapshotDigest", "readToken", "stateToken", "progress"] {
        assert_eq!(compact[key], full[key]);
    }
    let full_change = &full["changes"][0];
    let compact_change = &compact["changes"][0];
    for key in [
        "kind",
        "oldLineCount",
        "newLineCount",
        "contentAvailable",
        "hunkCount",
        "requestedContextCount",
        "nextContextReference",
    ] {
        assert_eq!(compact_change[key], full_change[key]);
    }
    assert_eq!(compact_change["reference"], "c1");
    assert_eq!(compact_change["requiredPatch"]["reference"], "c1:patch");
    assert!(compact_change.get("id").is_none());
    assert!(compact_change.get("decision").is_none());
    assert!(compact_change.get("decisionDigest").is_none());
    assert_eq!(compact_change["old"], full_change["old"]["path"]);
    assert_eq!(compact_change["new"], full_change["new"]["path"]);
    assert_eq!(compact_change["oldLineCount"], 1);
    assert_eq!(compact_change["newLineCount"], 1);
}

#[test]
fn compact_units_allow_independent_discussion_delivery() {
    let discussion = json!({
        "platform": "gitHub",
        "reviewComments": (0..4).map(|id| json!({
            "id": id + 1,
            "body": format!("objection {id}"),
            "path": format!("file{id}"),
        })).collect::<Vec<_>>(),
    })
    .to_string();
    let mut assessment = fixture(&discussion, 0);
    let full = assessment.units_for(Some("discussion"), 0, 100).unwrap();
    let compact = assessment
        .compact_units_for(Some("discussion"), 0, 100)
        .unwrap();
    let full = full["items"].as_array().unwrap();
    let compact = compact["items"].as_array().unwrap();
    assert!(compact.len() > 1);
    assert_eq!(compact.len(), full.len());
    for (item, original) in compact.iter().zip(full) {
        assert_eq!(item["reference"], original["reference"]);
        assert_eq!(item["bindingReference"], original["bindingReference"]);
        assert_eq!(item["unit"]["id"], original["unit"]["id"]);
        assert_eq!(
            item["unit"]["totalCharacters"],
            original["unit"]["totalCharacters"]
        );
    }
    // Independent unit receipts permit delivery in any order.
    for item in compact.iter().rev() {
        read(
            &mut assessment,
            item["reference"].as_str().unwrap(),
            "policy",
            &discussion,
        );
        read(
            &mut assessment,
            item["bindingReference"].as_str().unwrap(),
            "policy",
            &discussion,
        );
    }
    let summary = assessment.summary(0, 100, "policy", &discussion).unwrap();
    assert_eq!(summary["documentReads"][1]["complete"], true);
    assessment
        .validate("snapshot", "policy", "policy", &discussion)
        .unwrap();
}

#[test]
fn planned_discussion_pages_are_bounded_and_independently_readable() {
    let discussion = json!({
        "platform": "gitHub",
        // The retained incident contains this many discussion fragments; the
        // synthetic records keep the same scale without copying its contents.
        "reviewComments": (0..149).map(|id| json!({
            "id": id + 1,
            "body": format!("{id} {}", "\\\"\nλ".repeat(90)),
            "path": format!("file{id}"),
        })).collect::<Vec<_>>(),
    })
    .to_string();
    let mut assessment = fixture(&discussion, 1);
    let original_state = assessment.state_token().unwrap();
    let original_reads = serde_json::to_value(&assessment).unwrap()["reads"].clone();
    let mut plans = Vec::new();
    let mut after = 0;
    loop {
        let plan = assessment
            .unit_read_plan("discussion", after, 2, "policy", &discussion)
            .unwrap();
        assert_eq!(assessment.state_token().unwrap(), original_state);
        assert_eq!(
            serde_json::to_value(&assessment).unwrap()["reads"],
            original_reads
        );
        assert!(plan["items"].as_array().unwrap().len() <= 2);
        plans.extend(plan["items"].as_array().unwrap().iter().cloned());
        match plan["nextOffset"].as_u64() {
            Some(next) => after = usize::try_from(next).unwrap(),
            None => break,
        }
    }
    assert!(plans.len() > 2);
    // The response limit permits several small escaped records per window.
    assert!(plans.len() <= 30);
    let mut manifest_offset = 0;
    let mut unit_count = 0;
    loop {
        let page = assessment
            .compact_units_for(Some("discussion"), manifest_offset, 100)
            .unwrap();
        unit_count += page["items"].as_array().unwrap().len();
        match page["nextOffset"].as_u64() {
            Some(next) => manifest_offset = usize::try_from(next).unwrap(),
            None => break,
        }
    }
    assert_eq!(
        plans
            .iter()
            .map(|window| usize::try_from(window["count"].as_u64().unwrap()).unwrap())
            .sum::<usize>(),
        unit_count
    );
    let token = assessment.read_token().unwrap();
    let change = assessment.inventory.changes[0].id.clone();
    read(&mut assessment, "policy", "policy", &discussion);
    read(
        &mut assessment,
        &format!("{change}:patch"),
        "policy",
        &discussion,
    );
    assessment
        .record(&change, judgment(&change), None, "policy", &discussion)
        .unwrap();
    assert_ne!(assessment.state_token().unwrap(), original_state);
    assert_eq!(assessment.read_token().unwrap(), token);
    // Independent planned windows must work in reverse order as well as forward order.
    for window in plans.iter().rev() {
        let page = assessment
            .read_units(
                "discussion",
                usize::try_from(window["after"].as_u64().unwrap()).unwrap(),
                usize::try_from(window["count"].as_u64().unwrap()).unwrap(),
                token.clone(),
                "policy",
                &discussion,
            )
            .unwrap();
        assert!(serde_json::to_vec_pretty(&page).unwrap().len() < 16_384);
        assert!(page.get("progress").is_none());
        assert_eq!(page["readToken"], token);
        for item in page["items"].as_array().unwrap() {
            assert_eq!(item["complete"], true);
            assert!(item["reference"].as_str().unwrap().starts_with("unit:"));
            assert!(item["unit"].get("id").is_none());
            assert!(item["unit"]["bindingReference"].is_string());
            if item["unit"]["bindings"].is_null() {
                read(
                    &mut assessment,
                    item["unit"]["bindingReference"].as_str().unwrap(),
                    "policy",
                    &discussion,
                );
            }
        }
    }
    let summary = assessment.summary(0, 100, "policy", &discussion).unwrap();
    assert_eq!(summary["documentReads"][1]["complete"], true);
    assessment
        .validate("snapshot", "policy", "policy", &discussion)
        .unwrap();
}

#[test]
fn semantic_continuations_require_the_current_content_digest() {
    let mut assessment = fixture("discussion", 1);
    let id = assessment.inventory.changes[0].id.clone();
    let reference = format!("judgment:{id}");
    read(&mut assessment, "policy", "policy", "discussion");
    read(
        &mut assessment,
        &format!("{id}:patch"),
        "policy",
        "discussion",
    );
    let previous = assessment
        .record(&id, judgment(&id), None, "policy", "discussion")
        .unwrap();
    let token = assessment.read_token().unwrap();
    let initial = assessment
        .read(&reference, 0, 5, "policy", "discussion")
        .unwrap();
    let old_content = initial["contentDigest"].as_str().unwrap().to_owned();
    let mut replacement = judgment(&id);
    replacement.rationale.push_str(" A distinct judgment.");
    assessment
        .record(&id, replacement, Some(&previous), "policy", "discussion")
        .unwrap();
    assert_eq!(assessment.read_token().unwrap(), token);
    let fresh = assessment
        .read(&reference, 0, 5, "policy", "discussion")
        .unwrap();
    let current_content = fresh["contentDigest"].as_str().unwrap().to_owned();
    assert_ne!(old_content, current_content);
    assert_eq!(initial["text"], fresh["text"]);
    let continuation = |digest| BatchReadRequest {
        read_token: token.clone(),
        items: vec![BatchReadItem {
            reference: reference.clone(),
            offset: 5,
            limit: 5,
            content_digest: digest,
        }],
    };
    let state = assessment.state_token().unwrap();
    assert!(
        assessment
            .read(&reference, 5, 5, "policy", "discussion")
            .is_err()
    );
    assert!(
        assessment
            .read_batch(continuation(None), "policy", "discussion")
            .is_err()
    );
    assert!(
        assessment
            .read_batch(continuation(Some(old_content)), "policy", "discussion")
            .is_err()
    );
    assert_eq!(assessment.state_token().unwrap(), state);
    assert!(
        assessment
            .read_batch(continuation(Some(current_content)), "policy", "discussion")
            .is_ok()
    );
}

#[test]
fn minimum_page_bound_uses_unit_characters() {
    let discussion = "😀".repeat(17_000);
    let assessment = fixture(&discussion, 0);
    let progress = assessment.progress();
    assert_eq!(
        progress["preflightEstimate"]["transportFragmentCharacters"],
        17_000
    );
    assert_eq!(
        progress["preflightEstimate"]["minimumTransportEvidencePages"],
        2
    );
}

fn read_item(reference: &str, limit: usize) -> BatchReadItem {
    BatchReadItem {
        reference: reference.into(),
        offset: 0,
        limit,
        content_digest: None,
    }
}

/// Keeps each original JSON field's serialization while reconstructing the tuple.
fn digest_inputs(assessment: &Assessment, contract: &str) -> String {
    let serialized = serde_json::to_string(assessment).unwrap();
    let field = |name: &str| {
        let marker = format!("\"{name}\":");
        let start = if name == "cumulative" {
            serialized.rfind(&marker)
        } else {
            serialized.find(&marker)
        }
        .unwrap()
            + marker.len();
        let mut parser =
            serde_json::Deserializer::from_str(&serialized[start..]).into_iter::<Value>();
        parser.next().unwrap().unwrap();
        serialized[start..start + parser.byte_offset()].to_owned()
    };
    let mut fields = [
        "snapshotDigest",
        "inventoryDigest",
        "policyDigest",
        "discussionDigest",
        "selfRequestsDigest",
        "selfRequestCount",
        "sourceEvidenceDigest",
        "checkpoints",
        "contexts",
        "documents",
    ]
    .into_iter()
    .map(field)
    .collect::<Vec<_>>();
    fields.push(serde_json::to_string(contract).unwrap());
    fields.push(field("decisions"));
    let focus_area_tuple = ["focusAreaBinding", "focusAreaVerdicts", "pendingSynthesis"]
        .into_iter()
        .map(field)
        .collect::<Vec<_>>()
        .join(",");
    fields.push(format!("[{focus_area_tuple}]"));
    fields.extend(["cumulative", "partial"].into_iter().map(field));
    format!("[{}]", fields.join(","))
}

#[test]
fn read_batches_are_atomic_bounded_and_reject_stale_or_duplicate_items() {
    let policy = "😀".repeat(5000);
    let discussion = "終".repeat(5000);
    let mut assessment = fixture(&discussion, 0);
    let original = assessment.state_token().unwrap();
    let request = request_read(
        &assessment,
        vec![read_item("policy", 5000), read_item("discussion", 5000)],
    );
    assert!(
        assessment
            .read_batch(request, &policy, &discussion)
            .is_err()
    );
    assert_eq!(assessment.state_token().unwrap(), original);
    let request = request_read(
        &assessment,
        vec![read_item("policy", 2), read_item("missing", 2)],
    );
    assert!(
        assessment
            .read_batch(request, &policy, &discussion)
            .is_err()
    );
    assert_eq!(assessment.state_token().unwrap(), original);
    let request = request_read(
        &assessment,
        vec![read_item("policy", 1), read_item("policy", 1)],
    );
    assert!(
        assessment
            .read_batch(request, &policy, &discussion)
            .is_err()
    );
    assert_eq!(assessment.state_token().unwrap(), original);
    let response = assessment
        .read_batch(
            request_read(
                &assessment,
                vec![read_item("policy", 2), read_item("discussion", 2)],
            ),
            &policy,
            &discussion,
        )
        .unwrap();
    assert_eq!(response["items"][0]["text"], "😀😀");
    assert_eq!(response["items"][1]["text"], "終終");
    assert!(serde_json::to_vec_pretty(&response).unwrap().len() < 16_384);
    assert_eq!(response["stateToken"], assessment.state_token().unwrap());
    assert!(
        assessment
            .read_batch(
                BatchReadRequest {
                    read_token: original,
                    items: vec![]
                },
                &policy,
                &discussion
            )
            .is_err()
    );
}

#[test]
fn malformed_batches_and_zero_limits_leave_state_unchanged() {
    let mut assessment = fixture("discussion", 1);
    let original = assessment.state_token().unwrap();
    assert!(
        assessment
            .read_batch(request_read(&assessment, vec![]), "policy", "discussion")
            .is_err()
    );
    assert!(
        assessment
            .read_batch(
                request_read(&assessment, vec![read_item("policy", 0)]),
                "policy",
                "discussion"
            )
            .is_err()
    );
    assert!(
        assessment
            .read("policy", 0, 0, "policy", "discussion")
            .is_err()
    );
    let id = assessment.inventory.changes[0].id.clone();
    assert!(
        assessment
            .source_context(
                ContextRequest {
                    change_id: id,
                    side: SourceSide::New,
                    start_line: NonZeroUsize::new(1).unwrap(),
                    line_count: NonZeroUsize::new(1).unwrap(),
                },
                0,
                "policy",
                "discussion"
            )
            .is_err()
    );
    assert!(
        assessment
            .record_batch(
                BatchJudgmentRequest {
                    state_token: original.clone(),
                    items: vec![],
                },
                "policy",
                "discussion"
            )
            .is_err()
    );
    assert_eq!(assessment.state_token().unwrap(), original);
}

#[test]
fn judgment_batch_preflights_and_rolls_back_replacements() {
    let mut assessment = fixture("discussion", 2);
    let ids = assessment
        .inventory
        .changes
        .iter()
        .map(|change| change.id.clone())
        .collect::<Vec<_>>();
    read(&mut assessment, "policy", "policy", "discussion");
    for id in &ids {
        read(
            &mut assessment,
            &format!("{id}:patch"),
            "policy",
            "discussion",
        );
    }
    let items = ids
        .iter()
        .map(|id| BatchJudgmentItem {
            id: id.clone(),
            judgment: judgment(id),
            previous_digest: None,
        })
        .collect();
    let request = BatchJudgmentRequest {
        state_token: assessment.state_token().unwrap(),
        items,
    };
    let response = assessment
        .record_batch(request, "policy", "discussion")
        .unwrap();
    assert_eq!(response["stateToken"], assessment.state_token().unwrap());
    let original = assessment.state_token().unwrap();
    let first = response["items"][0]["digest"].as_str().unwrap().to_owned();
    let request = BatchJudgmentRequest {
        state_token: original.clone(),
        items: vec![
            BatchJudgmentItem {
                id: ids[0].clone(),
                judgment: judgment(&ids[0]),
                previous_digest: Some(first),
            },
            BatchJudgmentItem {
                id: ids[1].clone(),
                judgment: judgment(&ids[1]),
                previous_digest: Some("stale".into()),
            },
        ],
    };
    assert!(
        assessment
            .record_batch(request, "policy", "discussion")
            .is_err()
    );
    assert_eq!(assessment.state_token().unwrap(), original);
    let response = assessment.summary(0, 10, "policy", "discussion").unwrap();
    let first = response["changes"][0]["decisionDigest"].as_str().unwrap();
    let second = response["changes"][1]["decisionDigest"].as_str().unwrap();
    let mut invalid = judgment(&ids[1]);
    invalid.rationale.clear();
    let request = BatchJudgmentRequest {
        state_token: original.clone(),
        items: vec![
            BatchJudgmentItem {
                id: ids[0].clone(),
                judgment: judgment(&ids[0]),
                previous_digest: Some(first.into()),
            },
            BatchJudgmentItem {
                id: ids[1].clone(),
                judgment: invalid,
                previous_digest: Some(second.into()),
            },
        ],
    };
    assert!(
        assessment
            .record_batch(request, "policy", "discussion")
            .is_err()
    );
    assert_eq!(assessment.state_token().unwrap(), original);
    let request = BatchJudgmentRequest {
        state_token: original.clone(),
        items: vec![BatchJudgmentItem {
            id: "cumulative".into(),
            judgment: judgment("cumulative"),
            previous_digest: None,
        }],
    };
    assert!(
        assessment
            .record_batch(request, "policy", "discussion")
            .is_err()
    );
    assert_eq!(assessment.state_token().unwrap(), original);
}

#[test]
fn oversized_judgment_batch_rolls_back_every_record() {
    let mut assessment = fixture("", 130);
    let ids = assessment
        .inventory
        .changes
        .iter()
        .map(|change| change.id.clone())
        .collect::<Vec<_>>();
    read(&mut assessment, "policy", "policy", "");
    for id in &ids {
        read(&mut assessment, &format!("{id}:patch"), "policy", "");
    }
    let token = assessment.state_token().unwrap();
    let items = ids
        .iter()
        .map(|id| BatchJudgmentItem {
            id: id.clone(),
            judgment: judgment(id),
            previous_digest: None,
        })
        .collect();
    assert!(
        assessment
            .record_batch(
                BatchJudgmentRequest {
                    state_token: token.clone(),
                    items,
                },
                "policy",
                "",
            )
            .is_err()
    );
    assert_eq!(assessment.state_token().unwrap(), token);
    assert_eq!(assessment.progress()["judgedChangeCount"], 0);
}

#[test]
fn replacement_batch_invalidates_old_checks_before_installing_all_judgments() {
    let mut assessment = fixture("discussion", 2);
    let ids = assessment
        .inventory
        .changes
        .iter()
        .map(|change| change.id.clone())
        .collect::<Vec<_>>();
    read(&mut assessment, "policy", "policy", "discussion");
    read(&mut assessment, "discussion", "policy", "discussion");
    let mut digests = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        read(
            &mut assessment,
            &format!("{id}:patch"),
            "policy",
            "discussion",
        );
        let mut change = judgment(id);
        if index == 0 {
            change.concerns.push("Check this behavior.".into());
        }
        digests.push(
            assessment
                .record(id, change, None, "policy", "discussion")
                .unwrap(),
        );
        read(
            &mut assessment,
            &format!("judgment:{id}"),
            "policy",
            "discussion",
        );
    }
    assessment
        .note(
            "discussion",
            note("discussion"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    read(&mut assessment, "discussion-note", "policy", "discussion");
    let check = assessment.checks(0, 10).unwrap()["items"][0].clone();
    let check_id = check["id"].as_str().unwrap();
    read(
        &mut assessment,
        &format!("check:{check_id}"),
        "policy",
        "discussion",
    );
    assessment
        .resolve(check_id, judgment(&ids[0]), None, "policy", "discussion")
        .unwrap();
    read(
        &mut assessment,
        &format!("resolution:{check_id}"),
        "policy",
        "discussion",
    );
    assessment
        .record(
            "cumulative",
            judgment("cumulative"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    let before_retry = serde_json::to_value(&assessment).unwrap();
    let retry = ids
        .iter()
        .zip(&digests)
        .enumerate()
        .map(|(index, (id, digest))| {
            let mut value = judgment(id);
            if index == 0 {
                value.concerns.push("Check this behavior.".into());
            }
            BatchJudgmentItem {
                id: id.clone(),
                judgment: value,
                previous_digest: Some(digest.clone()),
            }
        })
        .collect();
    assessment
        .record_batch(
            BatchJudgmentRequest {
                state_token: assessment.state_token().unwrap(),
                items: retry,
            },
            "policy",
            "discussion",
        )
        .unwrap();
    assert_eq!(serde_json::to_value(&assessment).unwrap(), before_retry);
    assert_eq!(assessment.progress()["cumulativeJudgmentRecorded"], true);
    assert_eq!(
        assessment.checks(0, 10).unwrap()["items"][0]["id"],
        check_id
    );
    assert!(assessment.checks(0, 10).unwrap()["items"][0]["resolutionDigest"].is_string());
    let mut first_unchanged = judgment(&ids[0]);
    first_unchanged.concerns.push("Check this behavior.".into());
    let mut second_changed = judgment(&ids[1]);
    second_changed.rationale = "The independent change was reassessed.".into();
    let mixed = assessment
        .record_batch(
            BatchJudgmentRequest {
                state_token: assessment.state_token().unwrap(),
                items: vec![
                    BatchJudgmentItem {
                        id: ids[0].clone(),
                        judgment: first_unchanged,
                        previous_digest: Some(digests[0].clone()),
                    },
                    BatchJudgmentItem {
                        id: ids[1].clone(),
                        judgment: second_changed,
                        previous_digest: Some(digests[1].clone()),
                    },
                ],
            },
            "policy",
            "discussion",
        )
        .unwrap();
    digests[1] = mixed["items"][1]["digest"].as_str().unwrap().into();
    assert_eq!(assessment.progress()["cumulativeJudgmentRecorded"], false);
    assert_eq!(
        assessment.checks(0, 10).unwrap()["items"][0]["id"],
        check_id
    );
    assert!(assessment.checks(0, 10).unwrap()["items"][0]["resolutionDigest"].is_string());
    assessment
        .record(
            "cumulative",
            judgment("cumulative"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    let items = ids
        .iter()
        .zip(digests)
        .map(|(id, digest)| BatchJudgmentItem {
            id: id.clone(),
            judgment: judgment(id),
            previous_digest: Some(digest),
        })
        .collect();
    let response = assessment
        .record_batch(
            BatchJudgmentRequest {
                state_token: assessment.state_token().unwrap(),
                items,
            },
            "policy",
            "discussion",
        )
        .unwrap();
    assert_eq!(response["items"].as_array().unwrap().len(), ids.len());
    assert_eq!(assessment.progress()["judgedChangeCount"], 2);
    assert_eq!(assessment.progress()["cumulativeJudgmentRecorded"], false);
    assert!(
        assessment.checks(0, 10).unwrap()["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        assessment
            .read(
                &format!("resolution:{check_id}"),
                0,
                1,
                "policy",
                "discussion",
            )
            .is_err()
    );
}

#[test]
fn cumulative_binds_explicit_checks_and_resolutions() {
    let mut assessment = fixture("discussion", 1);
    let id = assessment.inventory.changes[0].id.clone();
    read(&mut assessment, "policy", "policy", "discussion");
    read(&mut assessment, "discussion", "policy", "discussion");
    read(
        &mut assessment,
        &format!("{id}:patch"),
        "policy",
        "discussion",
    );
    let mut change = judgment(&id);
    change.concerns.push("Potential changed behavior.".into());
    assessment
        .record(&id, change, None, "policy", "discussion")
        .unwrap();
    read(
        &mut assessment,
        &format!("judgment:{id}"),
        "policy",
        "discussion",
    );
    assessment
        .note(
            "discussion",
            note("discussion"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    read(&mut assessment, "discussion-note", "policy", "discussion");
    assert!(
        assessment
            .record(
                "cumulative",
                judgment("cumulative"),
                None,
                "policy",
                "discussion"
            )
            .is_err()
    );
    let check = assessment.checks(0, 10).unwrap()["items"][0].clone();
    let check_id = check["id"].as_str().unwrap();
    read(
        &mut assessment,
        &format!("check:{check_id}"),
        "policy",
        "discussion",
    );
    assessment
        .resolve(check_id, judgment(&id), None, "policy", "discussion")
        .unwrap();
    read(
        &mut assessment,
        &format!("resolution:{check_id}"),
        "policy",
        "discussion",
    );
    assessment
        .record(
            "cumulative",
            judgment("cumulative"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    assessment.finish("policy", "discussion").unwrap();
    assessment
        .validate("snapshot", "policy", "policy", "discussion")
        .unwrap();
    let summary = assessment.summary(0, 0, "policy", "discussion").unwrap();
    let contract = summary["contract"].as_str().unwrap();
    assert!(
        contract.contains("complete captured significance policy")
            && !contract.contains("Reapprove unless")
    );
    let progress = &summary["progress"];
    assert_eq!(progress["requiredDocumentCount"], 3);
    assert_eq!(progress["deliveredRequiredDocumentCount"], 3);
    assert_eq!(progress["nextRequiredRead"], Value::Null);
    assert_eq!(progress["judgedChangeCount"], progress["changeCount"]);
    assert_eq!(progress["nextChangeOffset"], Value::Null);
    assert_eq!(progress["discussionObservationRecorded"], true);
    assert_eq!(progress["unresolvedCheckCount"], 0);
    assert_eq!(progress["cumulativeJudgmentRecorded"], true);
    assert_eq!(progress["assessmentComplete"], true);
    for field in [
        "unitCount",
        "deliveredUnitCount",
        "completedUnitCount",
        "nextUnitId",
        "nextUnitOffset",
        "nextUndeliveredUnitId",
        "minimumUnitEvidencePages",
    ] {
        assert!(progress.get(field).is_none(), "{field}");
    }
    let inputs = digest_inputs(&assessment, summary["contract"].as_str().unwrap());
    let expected = format!(
        "{:x}",
        Sha256::digest(format!("[\"ss-ai-assessment/directV3\",{inputs}]").as_bytes())
    );
    assert_eq!(assessment.digest.as_deref(), Some(expected.as_str()));
    let mut downgraded = serde_json::to_value(&assessment).unwrap();
    downgraded.as_object_mut().unwrap().remove("protocol");
    assert!(serde_json::from_value::<Assessment>(downgraded).is_err());
}

#[test]
fn unsupported_protocols_and_per_unit_notes_are_rejected_at_deserialization() {
    let assessment = fixture("discussion", 1);
    let serialized = serde_json::to_value(&assessment).unwrap();
    assert_eq!(serialized["protocol"], "directV3");
    assert!(serialized["checkpoints"].get("notes").is_none());
    for protocol in [Value::Null, json!("legacy"), json!("future")] {
        let mut changed = serialized.clone();
        changed["protocol"] = protocol;
        assert!(serde_json::from_value::<Assessment>(changed).is_err());
    }

    let mut changed = serialized;
    changed["checkpoints"]["notes"] = json!({"unit": {}});
    assert!(serde_json::from_value::<Assessment>(changed).is_err());
}

#[test]
fn complete_evidence_bundle_does_not_persist_read_receipts() {
    let mut assessment = fixture("discussion", 1);
    let serialized = serde_json::to_value(&assessment).unwrap();
    let response = assessment
        .read_next(&assessment.read_token().unwrap(), "policy", "discussion")
        .unwrap();
    let items = response["items"].as_array().unwrap();

    assert!(serialized.get("reads").is_none());
    assert!(!items.is_empty());
    assert!(
        items
            .iter()
            .all(|item| item.get("text").is_some() && item.get("contentDigest").is_some())
    );
    assert_eq!(
        assessment
            .progress_with_evidence("policy", "discussion")
            .unwrap()["deliveredRequiredDocumentCount"],
        assessment.inventory.changes.len().saturating_add(2)
    );
}

#[test]
fn incomplete_evidence_bundle_is_rejected_before_substantive_judgment() {
    let inventory = fixture("discussion", 1).inventory;
    assert!(
        Assessment::new_direct(inventory, &[], "snapshot", "policy", "discussion").is_err()
    );
    let assessment = fixture("discussion", 1);
    let mut tampered = serde_json::to_value(&assessment).unwrap();
    tampered["sourceEvidence"]
        .as_object_mut()
        .unwrap()
        .clear();
    let tampered: Assessment = serde_json::from_value(tampered).unwrap();
    assert!(
        tampered
            .validate("snapshot", "policy", "policy", "discussion")
            .is_err()
    );
}

#[test]
fn oversized_bundle_delivery_is_incomplete_not_uncertain() {
    let discussion = "required discussion evidence ".repeat(4_096);
    let mut assessment = fixture(&discussion, 25);
    let token = assessment.read_token().unwrap();

    let page = assessment
        .read_next(&token, "policy", &discussion)
        .unwrap();
    assert!(page["nextReference"].is_string());
    assert_eq!(assessment.progress()["assessmentComplete"], false);
    assert_eq!(assessment.disposition(), None);
}

#[test]
fn evidence_bundle_cursor_advances_long_document() {
    let discussion = "😀policy evidence ".repeat(4_096);
    let mut assessment = fixture(&discussion, 1);
    let token = assessment.read_token().unwrap();
    let first = assessment
        .read_next_page(&token, &[], Some("discussion"), 0, "policy", &discussion)
        .unwrap();
    let next_offset = first["nextOffset"].as_u64().unwrap();
    assert!(next_offset > 0);
    assert_eq!(first["nextReference"], "discussion");

    let second = assessment
        .read_next_page(
            &token,
            &[],
            Some("discussion"),
            usize::try_from(next_offset).unwrap(),
            "policy",
            &discussion,
        )
        .unwrap();
    assert_eq!(
        second["items"][0]["offset"],
        json!(usize::try_from(next_offset).unwrap())
    );
    assert_ne!(second["items"][0]["text"], first["items"][0]["text"]);
}

#[test]
fn evidence_bundle_finishes_partial_document_before_advancing_to_patch() {
    let policy = "p".repeat(13_000);
    let discussion = "required discussion evidence";
    let mut assessment = fixture(discussion, 1);
    let token = assessment.read_token().unwrap();

    let first =
        assessment
            .read_next_page(&token, &[], None, 0, &policy, discussion)
            .unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["items"][0]["reference"], "policy");
    assert_eq!(first["items"][0]["complete"], false);
    assert_eq!(first["nextReference"], "policy");
    let first_offset = first["nextOffset"].as_u64().unwrap();

    let second = assessment
        .read_next_page(
            &token,
            &[],
            Some("policy"),
            usize::try_from(first_offset).unwrap(),
            &policy,
            discussion,
        )
        .unwrap();
    assert_eq!(second["items"][0]["reference"], "policy");
    assert_eq!(second["items"][0]["offset"], first_offset);
    assert_eq!(second["items"][0]["complete"], true);
    assert!(
        second["items"][1]["reference"]
            .as_str()
            .unwrap()
            .ends_with(":patch")
    );
}

#[test]
fn cumulative_binds_persisted_semantics_without_requiring_replay() {
    let mut assessment = fixture("discussion", 1);
    let id = assessment.inventory.changes[0].id.clone();
    read(&mut assessment, "policy", "policy", "discussion");
    read(&mut assessment, "discussion", "policy", "discussion");
    read(
        &mut assessment,
        &format!("{id}:patch"),
        "policy",
        "discussion",
    );
    let digest = assessment
        .record(&id, judgment(&id), None, "policy", "discussion")
        .unwrap();
    assessment
        .note(
            "discussion",
            note("discussion"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    let mut cumulative = judgment("cumulative");
    cumulative
        .evidence
        .extend([format!("judgment:{id}"), "discussion-note".into()]);
    assessment
        .record("cumulative", cumulative, None, "policy", "discussion")
        .unwrap();
    let serialized = serde_json::to_value(&assessment).unwrap();
    assert!(serialized["reads"].get(format!("judgment:{id}")).is_none());
    assert!(serialized["reads"].get("discussion-note").is_none());
    let aggregate = &serialized["checkpoints"]["aggregates"]["cumulative"];
    assert!(aggregate.get(format!("judgment:{id}")).is_some());
    assert!(aggregate.get("discussion-note").is_some());
    assessment
        .validate("snapshot", "policy", "policy", "discussion")
        .unwrap();
    let mut replacement = judgment(&id);
    replacement.rationale.push_str(" A distinct conclusion.");
    assessment
        .record(&id, replacement, Some(&digest), "policy", "discussion")
        .unwrap();
    assert_eq!(assessment.progress()["cumulativeJudgmentRecorded"], false);
}

#[test]
fn direct_assessment_needs_no_unit_notes_and_context_invalidates_dependents() {
    let mut assessment = fixture("discussion", 2);
    let ids = assessment
        .inventory
        .changes
        .iter()
        .map(|change| change.id.clone())
        .collect::<Vec<_>>();
    read(&mut assessment, "policy", "policy", "discussion");
    read(&mut assessment, "discussion", "policy", "discussion");
    for id in &ids {
        read(
            &mut assessment,
            &format!("{id}:patch"),
            "policy",
            "discussion",
        );
        assessment
            .record(id, judgment(id), None, "policy", "discussion")
            .unwrap();
        read(
            &mut assessment,
            &format!("judgment:{id}"),
            "policy",
            "discussion",
        );
    }
    assessment
        .note(
            "discussion",
            note("discussion"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    read(&mut assessment, "discussion-note", "policy", "discussion");
    assessment
        .record(
            "cumulative",
            judgment("cumulative"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    let page = assessment
        .source_context(
            ContextRequest {
                change_id: ids[0].clone(),
                side: SourceSide::New,
                start_line: NonZeroUsize::new(1).unwrap(),
                line_count: NonZeroUsize::new(1).unwrap(),
            },
            usize::MAX,
            "policy",
            "discussion",
        )
        .unwrap();
    assert_eq!(page["text"], "new\n");
    assert_eq!(assessment.progress()["judgedChangeCount"], 1);
    assert_eq!(assessment.progress()["cumulativeJudgmentRecorded"], false);
    assert!(
        assessment
            .read("discussion-note", 0, 1, "policy", "discussion")
            .is_err()
    );
    assert!(
        assessment
            .read(
                &format!("judgment:{}", ids[1]),
                0,
                1,
                "policy",
                "discussion"
            )
            .is_ok()
    );
    assessment
        .record(&ids[0], judgment(&ids[0]), None, "policy", "discussion")
        .unwrap();
    read(
        &mut assessment,
        &format!("judgment:{}", ids[0]),
        "policy",
        "discussion",
    );
    assessment
        .note(
            "discussion",
            note("discussion"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    read(&mut assessment, "discussion-note", "policy", "discussion");
    assessment
        .record(
            "cumulative",
            judgment("cumulative"),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    assessment.finish("policy", "discussion").unwrap();
    assessment
        .validate("snapshot", "policy", "policy", "discussion")
        .unwrap();
}

#[test]
fn direct_handoffs_have_a_shared_fixed_limit() {
    let mut assessment = fixture("discussion", 3);
    let ids = assessment
        .inventory
        .changes
        .iter()
        .map(|change| change.id.clone())
        .collect::<Vec<_>>();
    read(&mut assessment, "policy", "policy", "discussion");
    for id in ids {
        read(
            &mut assessment,
            &format!("{id}:patch"),
            "policy",
            "discussion",
        );
        assessment
            .record(&id, judgment(&id), None, "policy", "discussion")
            .unwrap();
        if assessment.progress()["directHandoffCount"] != 2 {
            assessment.checkpoint().unwrap();
        }
    }
    assert_eq!(assessment.progress()["directHandoffCount"], 2);
    assert_eq!(assessment.progress()["directHandoffLimit"], 2);
    assert!(assessment.checkpoint().is_err());
}

#[test]
fn direct_handoff_requires_new_semantic_work() {
    let mut assessment = fixture("", 0);
    let before = serde_json::to_value(&assessment).unwrap();
    assert!(assessment.checkpoint().is_err());
    assert_eq!(assessment.progress()["completedWorkCount"], 0);
    assert_eq!(serde_json::to_value(&assessment).unwrap(), before);
    read(&mut assessment, "policy", "policy", "");
    read(&mut assessment, "discussion", "policy", "");
    let after_reads = serde_json::to_value(&assessment).unwrap();
    assert!(assessment.checkpoint().is_err());
    assert_eq!(serde_json::to_value(&assessment).unwrap(), after_reads);
    assessment
        .note("discussion", note("discussion"), None, "policy", "")
        .unwrap();
    assessment.checkpoint().unwrap();
    let after = serde_json::to_value(&assessment).unwrap();
    assert!(assessment.checkpoint().is_err());
    assert_eq!(serde_json::to_value(&assessment).unwrap(), after);
    let serialized = serde_json::to_value(&assessment).unwrap();
    let restored: Assessment = serde_json::from_value(serialized).unwrap();
    restored
        .validate("snapshot", "policy", "policy", "")
        .unwrap();
}

#[test]
fn direct_assessment_rejects_transport_unit_notes_without_mutation() {
    let mut assessment = fixture("discussion", 1);
    let unit = assessment.units(0, 1).unwrap()["items"][0].clone();
    assert!(unit.get("noteReference").is_none());
    assert!(unit.get("noteDigest").is_none());
    assert!(unit.get("completed").is_none());
    let before = serde_json::to_value(&assessment).unwrap();
    assert!(
        assessment
            .note(
                unit["unit"]["id"].as_str().unwrap(),
                note(unit["reference"].as_str().unwrap()),
                None,
                "policy",
                "discussion",
            )
            .is_err()
    );
    assert_eq!(serde_json::to_value(&assessment).unwrap(), before);
}
