//! Shared driver for bounded malformed-patch and operation-order coverage.
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "Bounded fuzz assertions inspect native response shapes and a proven nonzero unit count"
)]

use std::collections::BTreeMap;
use std::num::NonZeroUsize;

use sha2::{Digest, Sha256};
use ss_ai_assessment::{
    Assessment, Change, ConclusionGroup, Content, ContextRequest, Disposition, FinalSynthesis,
    FocusAreaBinding, FocusAreaRef, FocusAreaVerdict, FocusAreaViolation, GroupedConclusions,
    Inventory, Judgment, SELF_AUTHORED_REQUEST_SCHEMA_VERSION, SelfAuthoredRequestDocument, Side,
    SourceSide, change_id,
};
use ss_ai_git::validate_patch;

// Keep individual parser and state-machine cases small, including oversized-line cases.
const MAX_INPUT_BYTES: usize = 64 * 1024;
// Exercise permutations without allowing a generated operation stream to run indefinitely.
const MAX_OPERATIONS: usize = 64;

fn empty_self_authored_requests(snapshot: &str, discussion: &str) -> SelfAuthoredRequestDocument {
    SelfAuthoredRequestDocument {
        schema_version: SELF_AUTHORED_REQUEST_SCHEMA_VERSION,
        snapshot_digest: snapshot.to_owned(),
        discussion_digest: format!("{:x}", Sha256::digest(discussion.as_bytes())),
        authenticated_account_id: String::new(),
        approval_anchor_review_id: String::new(),
        approval_anchor_timestamp: String::new(),
        commit_timestamps: BTreeMap::new(),
        change_commits: BTreeMap::new(),
        requests: Vec::new(),
        excluded_chronology_diagnostics: Vec::new(),
    }
}

/// Exercises the native state machine and reports whether completion succeeded.
pub(crate) fn exercise(input: &[u8]) -> bool {
    if input.len() > MAX_INPUT_BYTES {
        return false;
    }
    let Ok(text) = str::from_utf8(input) else {
        return false;
    };
    // Independent discussion input reaches unit segmentation even when the patch is malformed.
    if let Ok(mut discussion) = Assessment::new_direct_with_self_requests(
        Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "c".repeat(40),
            target_projection: None,
            changes: Vec::new(),
            complete: true,
        },
        &[],
        "snapshot",
        "policy",
        text,
        empty_self_authored_requests("snapshot", text),
    ) {
        discussion
            .bind_focus_areas(fuzz_focus_area_binding())
            .unwrap();
        for operation in input.iter().take(MAX_OPERATIONS) {
            unit_operation(
                &mut discussion,
                usize::from(*operation),
                usize::from(*operation).saturating_add(1),
                text,
            );
            discussion.validate("snapshot", "policy", "", text).unwrap();
        }
    }
    // Checked-out seed files may use CRLF, while arbitrary input also exercises LF.
    let separator = if text.contains("\r\n===\r\n") {
        "\r\n===\r\n"
    } else {
        "\n===\n"
    };
    let mut fields = text.splitn(3, separator);
    let old_text = fields.next().unwrap_or("");
    let new_text = fields.next().unwrap_or("");
    let patch = fields.next().unwrap_or("");
    let _parsed = validate_patch(patch, old_text, new_text);
    let old = Some(Side {
        path: "file".into(),
        object: "a".repeat(40),
        mode: "100644".into(),
        content: Content::Text {
            text: old_text.into(),
        },
    });
    let new = Some(Side {
        path: "file".into(),
        object: "b".repeat(40),
        mode: "100644".into(),
        content: Content::Text {
            text: new_text.into(),
        },
    });
    let id = change_id("M", old.as_ref(), new.as_ref()).unwrap();
    let inventory = Inventory {
        old_commit: "a".repeat(40),
        new_commit: "b".repeat(40),
        old_tree: "c".repeat(40),
        new_tree: "d".repeat(40),
        target_projection: None,
        complete: true,
        changes: vec![Change {
            id: id.clone(),
            kind: "M".into(),
            old,
            new,
        }],
    };
    let Ok(mut assessment) = Assessment::new_direct_with_self_requests(
        inventory,
        &[patch.into()],
        "snapshot",
        "policy",
        "",
        empty_self_authored_requests("snapshot", ""),
    ) else {
        return false;
    };
    assessment
        .bind_focus_areas(fuzz_focus_area_binding())
        .unwrap();
    let mut patch_offset = 0;
    let mut completed = false;
    for (index, operation) in old_text.as_bytes().iter().take(MAX_OPERATIONS).enumerate() {
        // Restrict selectors to the first field so line endings do not alter operation order.
        // Preserve existing ASCII completion seeds (< 128) on opcodes 0..=15 while
        // routing high-bit fuzz bytes to focus-area state-machine transitions.
        let opcode = if *operation < 128 {
            operation % 16
        } else {
            16 + (operation % 5)
        };
        match opcode {
            0 => {
                let read = assessment.read(
                    &format!("{id}:patch"),
                    patch_offset,
                    MAX_INPUT_BYTES,
                    "",
                    "",
                );
                if let Ok(page) = read {
                    patch_offset = page
                        .get("nextOffset")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|offset| usize::try_from(offset).ok())
                        .unwrap_or(patch_offset);
                }
            }
            1 => {
                let _context = assessment.source_context(
                    ContextRequest {
                        change_id: id.clone(),
                        side: SourceSide::New,
                        start_line: NonZeroUsize::new(index.saturating_add(1)).unwrap(),
                        line_count: NonZeroUsize::MIN,
                    },
                    1,
                    "",
                    "",
                );
            }
            2 => {
                let _read = assessment.read("policy", 0, 1, "", "");
            }
            3 => {
                let _judgment = assessment.record(
                    &id,
                    Judgment {
                        concerns: Vec::new(),
                        interactions: Vec::new(),
                        disposition: Disposition::Significant,
                        rationale: "synthetic".into(),
                        evidence: vec![format!("{id}:patch")],
                        self_authored_exemptions: Vec::new(),
                    },
                    None,
                    "",
                    "",
                );
            }
            4 => {
                let _change =
                    assessment.read(&format!("judgment:{id}"), 0, MAX_INPUT_BYTES, "", "");
                let _judgment = assessment.record(
                    "cumulative",
                    Judgment {
                        concerns: Vec::new(),
                        interactions: Vec::new(),
                        disposition: Disposition::Significant,
                        rationale: "synthetic".into(),
                        evidence: vec!["policy".into(), "discussion".into()],
                        self_authored_exemptions: Vec::new(),
                    },
                    None,
                    "",
                    "",
                );
            }
            5 => {
                let _read = assessment.read("discussion", 0, 1, "", "");
            }
            6 => {
                completed |= assessment.finish("", "").is_ok();
            }
            8 => {
                let limit = if operation & 32 == 0 {
                    MAX_INPUT_BYTES
                } else {
                    index.saturating_add(1)
                };
                unit_operation(&mut assessment, index, limit, "");
            }
            9 => {
                let _checkpoint = assessment.checkpoint();
            }
            11 => {
                let token = assessment.read_token().unwrap();
                let _delivery = assessment.read_next_page(&token, &[], None, 0, "", "");
            }
            12 => {
                let _conclusions = assessment.conclude(
                    GroupedConclusions {
                        state_token: assessment.state_token().unwrap(),
                        groups: vec![ConclusionGroup {
                            changes: vec!["c1".into()],
                            disposition: Disposition::Significant,
                            rationale: "Synthetic group".into(),
                            evidence: Vec::new(),
                            self_authored_exemptions: Vec::new(),
                        }],
                    },
                    "",
                    "",
                );
            }
            13 => {
                completed |= assessment
                    .synthesize(
                        FinalSynthesis {
                            state_token: assessment.state_token().unwrap(),
                            disposition: Disposition::Significant,
                            rationale: "Synthetic combined effects".into(),
                            discussion: "Synthetic material discussion".into(),
                            unresolved_concerns: Vec::new(),
                            evidence: Vec::new(),
                            self_authored_exemptions: Vec::new(),
                        },
                        "",
                        "",
                    )
                    .is_ok();
            }
            14 => {
                completed |= assessment
                    .finish_partial("c1", "Synthetic refusal", "", "")
                    .is_ok();
            }
            16 => {
                let _bind = assessment.bind_focus_areas(fuzz_focus_area_binding());
            }
            17 => {
                let _pause = assessment.synthesize(
                    FinalSynthesis {
                        state_token: assessment.state_token().unwrap(),
                        disposition: Disposition::Insignificant,
                        rationale: "Synthetic core".into(),
                        discussion: "Synthetic discussion".into(),
                        unresolved_concerns: Vec::new(),
                        evidence: Vec::new(),
                        self_authored_exemptions: Vec::new(),
                    },
                    "",
                    "",
                );
            }
            19 => {
                let focus_area = if index % 2 == 0 {
                    ("f1", "d1")
                } else {
                    ("f2", "d2")
                };
                let disposition = match (index >> 1) % 3 {
                    0 => Disposition::Insignificant,
                    1 => Disposition::Significant,
                    _ => Disposition::Uncertain,
                };
                let _record = assessment.record_focus_area(
                    FocusAreaVerdict {
                        snapshot_digest: "snapshot".into(),
                        focus_area_id: focus_area.0.into(),
                        focus_area_digest: focus_area.1.into(),
                        disposition,
                        rationale: "Synthetic focus-area verdict".into(),
                        violations: if disposition == Disposition::Significant {
                            vec![FocusAreaViolation {
                                chapter_id: "chapter".into(),
                                guideline_summary: "Mandatory invariant".into(),
                                change_id: id.clone(),
                            }]
                        } else {
                            Vec::new()
                        },
                        evidence: if disposition == Disposition::Significant {
                            vec![format!("{id}:patch")]
                        } else {
                            Vec::new()
                        },
                        self_authored_exemptions: Vec::new(),
                    },
                    "",
                    "",
                );
            }
            20 => {
                let _valid = assessment.validate("snapshot", "policy", "", "");
            }
            _ => {
                let _read = assessment.read(&format!("{id}:patch"), index, 1, "", "");
            }
        }
        assessment.validate("snapshot", "policy", "", "").unwrap();
        let restored: Assessment =
            serde_json::from_slice(&serde_json::to_vec(&assessment).unwrap()).unwrap();
        restored.validate("snapshot", "policy", "", "").unwrap();
    }
    completed
}

fn fuzz_focus_area_binding() -> FocusAreaBinding {
    FocusAreaBinding {
        source_digest: "fuzz-focus-digest".into(),
        focus_areas: vec![
            FocusAreaRef {
                focus_area_id: "f1".into(),
                title: "First".into(),
                file_path: "focus-areas/focus-f1.md".into(),
                file_sha256: "d1".into(),
                chapter_ids: vec!["chapter".into()],
            },
            FocusAreaRef {
                focus_area_id: "f2".into(),
                title: "Second".into(),
                file_path: "focus-areas/focus-f2.md".into(),
                file_sha256: "d2".into(),
                chapter_ids: vec!["chapter".into()],
            },
        ],
        excluded_focus_area_ids: Vec::new(),
    }
}

/// Generated unit reads exercise partial delivery and binding pagination.
fn unit_operation(assessment: &mut Assessment, selector: usize, limit: usize, discussion: &str) {
    let _policy = assessment.read("policy", 0, 1, "", discussion);
    let count = usize::try_from(
        assessment.progress()["preflightEstimate"]["transportFragmentCount"]
            .as_u64()
            .unwrap(),
    )
    .unwrap();
    assert!(count > 0);
    let page = assessment.units_for(None, selector % count, 1).unwrap();
    let unit = &page["items"][0];
    let reference = unit["reference"].as_str().unwrap();
    let offset = unit["readOffset"]
        .as_u64()
        .map_or(0, |offset| usize::try_from(offset).unwrap());
    let result = assessment.read(reference, offset, limit, "", discussion);
    if let Ok(result) = result
        && result["complete"] == false
    {
        assert!(result["nextOffset"].as_u64().unwrap() > u64::try_from(offset).unwrap());
    }
    let _binding = assessment.read(
        unit["bindingReference"].as_str().unwrap(),
        0,
        limit,
        "",
        discussion,
    );
    let _checkpoint = assessment.checkpoint();
}
