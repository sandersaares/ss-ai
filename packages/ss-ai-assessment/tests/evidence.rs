//! Evidence delivery limits and semantic completion remain independent of comparison size.
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "Tests use bounded fixture arrays and counters"
)]

use std::collections::BTreeMap;
use std::num::NonZeroUsize;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_assessment::{
    Assessment, Change, Content, ContextRequest, FocusAreaBinding, Inventory,
    SELF_AUTHORED_REQUEST_SCHEMA_VERSION, SelfAuthoredRequestDocument, Side, SourceSide, change_id,
};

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

/// Full replacement patches isolate coverage tests from the Git producer.
fn assessment(inventory: Inventory, discussion: &str) -> Assessment {
    let patches = inventory
        .changes
        .iter()
        .map(|change| {
            let old = side_text(change.old.as_ref());
            let new = side_text(change.new.as_ref());
            if old == new {
                return String::new();
            }
            let old_count = old.split_inclusive('\n').count();
            let new_count = new.split_inclusive('\n').count();
            let mut patch = format!(
                "@@ -{},{old_count} +{},{new_count} @@\n",
                usize::from(old_count > 0),
                usize::from(new_count > 0)
            );
            for (prefix, text) in [('-', old), ('+', new)] {
                for line in text.split_inclusive('\n') {
                    patch.push(prefix);
                    patch.push_str(line);
                    if !line.ends_with('\n') {
                        patch.push_str("\n\\ No newline at end of file\n");
                    }
                }
            }
            patch
        })
        .collect::<Vec<_>>();
    let mut assessment = Assessment::new_direct_with_self_requests(
        inventory,
        &patches,
        "snapshot",
        "policy",
        discussion,
        empty_self_authored_requests("snapshot", discussion),
    )
    .unwrap();
    assessment
        .bind_focus_areas(FocusAreaBinding {
            source_digest: "source".into(),
            focus_areas: Vec::new(),
            excluded_focus_area_ids: Vec::new(),
        })
        .unwrap();
    assessment
}

fn side_text(side: Option<&Side>) -> &str {
    match side.map(|side| &side.content) {
        Some(Content::Text { text }) => text,
        _ => "",
    }
}

/// Matches the public delivered-response contract, including pretty formatting and newline.
fn assert_bounded(value: &Value) {
    assert!(serde_json::to_vec_pretty(value).unwrap().len() < 16_384);
}

/// Ordinary immutable endpoints let each scenario vary only evidence content and coverage.
fn inventory(changes: Vec<Change>) -> Inventory {
    Inventory {
        old_commit: "a".repeat(40),
        new_commit: "b".repeat(40),
        old_tree: "c".repeat(40),
        new_tree: if changes.is_empty() { "c" } else { "d" }.repeat(40),
        target_projection: None,
        changes,
        complete: true,
    }
}

/// Both sides remain explicit even when their content is unreadable.
fn change(path: &str, old: Content, new: Content) -> Change {
    let old = Some(Side {
        path: path.to_owned(),
        object: "a".repeat(40),
        mode: "100644".to_owned(),
        content: old,
    });
    let new = Some(Side {
        path: path.to_owned(),
        object: "b".repeat(40),
        mode: "100644".to_owned(),
        content: new,
    });
    Change {
        id: change_id("M", old.as_ref(), new.as_ref()).unwrap(),
        kind: "M".to_owned(),
        old,
        new,
    }
}

/// Follows native offsets, bounding progress by captured length rather than a watchdog.
fn read_all(
    assessment: &mut Assessment,
    reference: &str,
    expected: &str,
    policy: &str,
    discussion: &str,
) -> usize {
    let mut offset = 0;
    let mut received = String::new();
    let mut pages = 0;
    loop {
        let page = assessment
            .read(reference, offset, usize::MAX, policy, discussion)
            .unwrap();
        pages += 1;
        assert_bounded(&page);
        assert_eq!(page["offset"], offset);
        assert_eq!(page["totalCharacters"], expected.chars().count());
        let text = page["text"].as_str().unwrap();
        received.push_str(text);
        if page["complete"] == true {
            assert!(page["nextOffset"].is_null());
            break;
        }
        let next = usize::try_from(page["nextOffset"].as_u64().unwrap()).unwrap();
        assert!(next > offset && next <= expected.chars().count());
        assert_eq!(next, offset + text.chars().count());
        offset = next;
    }
    assert_eq!(received, expected);
    pages
}

#[test]
fn large_context_limit_completes_ordinary_ranges_and_preserves_escaped_continuations() {
    for (text, complete) in [("a".repeat(8000), true), ("\\".repeat(8000), false)] {
        let text = format!("{text}\n");
        let change = change(
            "file",
            Content::Text {
                text: "old\n".into(),
            },
            Content::Text { text: text.clone() },
        );
        let id = change.id.clone();
        let mut assessment = assessment(inventory(vec![change]), "discussion");
        let first = assessment
            .source_context(
                ContextRequest {
                    change_id: id,
                    side: SourceSide::New,
                    start_line: NonZeroUsize::MIN,
                    line_count: NonZeroUsize::MIN,
                },
                16_384,
                "policy",
                "discussion",
            )
            .unwrap();
        assert_bounded(&first);
        assert_eq!(first["complete"], complete);
        let mut delivered = first["text"].as_str().unwrap().to_owned();
        let reference = first["reference"].as_str().unwrap();
        while delivered.chars().count() < text.chars().count() {
            let page = assessment
                .read(
                    reference,
                    delivered.chars().count(),
                    16_384,
                    "policy",
                    "discussion",
                )
                .unwrap();
            assert_bounded(&page);
            let fragment = page["text"].as_str().unwrap();
            assert!(!fragment.is_empty());
            delivered.push_str(fragment);
        }
        assert_eq!(delivered, text);
    }
}

/// Checks that bounded inventory pages deliver every change in order.
fn assert_inventory_pages(assessment: &Assessment, ids: &[String], discussion: &str) {
    let mut after = 0;
    let mut calls = 0_usize;
    loop {
        let page = assessment
            .summary(after, 100, "policy", discussion)
            .unwrap();
        calls += 1;
        assert_bounded(&page);
        assert_eq!(page["pendingChangeCount"], ids.len());
        assert_eq!(page["nextChangeOffset"], 0);
        let changes = page["changes"].as_array().unwrap();
        assert!(!changes.is_empty());
        for (index, change) in changes.iter().enumerate() {
            assert_eq!(change["id"], ids[after + index]);
        }
        let end = after + changes.len();
        if page["nextOffset"].is_null() {
            assert_eq!(end, ids.len());
            break;
        }
        assert_eq!(page["nextOffset"], end);
        assert!(end > after && end < ids.len());
        after = end;
    }
    // Require fewer pages than half the path count, rounding down.
    assert!(
        calls.saturating_mul(2) < ids.len().saturating_sub(1),
        "{calls} summary pages"
    );
}

#[test]
fn incident_scale_inventory_pages_without_skipping_changes_or_completing_early() {
    // The larger incident exercises inventory pagination independently of the
    // successful replay, avoiding repeated work across hundreds of full judgments.
    const PATHS: usize = 923;
    // This exceeds the delivery page limit while avoiding repeated hashing of incident-size prose.
    const DISCUSSION_LINES: usize = 2_048;
    let discussion = "discussion\n".repeat(DISCUSSION_LINES);
    let changes = (0..PATHS)
        .map(|index| {
            change(
                &format!("source-{index}.rs"),
                Content::Text {
                    text: "old\n".into(),
                },
                Content::Text {
                    text: "new\n".into(),
                },
            )
        })
        .collect();
    let mut assessment = assessment(inventory(changes), &discussion);
    let ids = assessment
        .inventory
        .changes
        .iter()
        .map(|change| change.id.clone())
        .collect::<Vec<_>>();
    read_all(&mut assessment, "policy", "policy", "policy", &discussion);
    let pages = read_all(
        &mut assessment,
        "discussion",
        &discussion,
        "policy",
        &discussion,
    );
    assert!(pages > 1 && pages < 100);
    assert_inventory_pages(&assessment, &ids, &discussion);
    assessment = serde_json::from_slice(&serde_json::to_vec(&assessment).unwrap()).unwrap();
    assessment
        .validate("snapshot", "policy", "policy", &discussion)
        .unwrap();
    assert_eq!(assessment.progress()["judgedChangeCount"], 0);
    assessment.finish("policy", &discussion).unwrap_err();
}

#[test]
fn malformed_source_manifests_and_missing_documents_never_become_empty_evidence() {
    let change = change(
        "file",
        Content::Text {
            text: "old\n".into(),
        },
        Content::Text {
            text: "new\n".into(),
        },
    );
    let id = change.id.clone();
    let assessment = assessment(inventory(vec![change]), "");
    let _diagnostic = format!("{assessment:?}");
    let original = serde_json::to_value(&assessment).unwrap();
    for field in ["sourceEvidence", "sourceEvidenceDigest", "contexts"] {
        let mut record = original.clone();
        record.as_object_mut().unwrap().remove(field);
        serde_json::from_value::<Assessment>(record).unwrap_err();
    }
    for pointer in [
        "/patch",
        "/hunks/0/oldStart",
        "/old/object",
        "/new/mode",
        "/snapshotDigest",
        "/changeId",
        "/kind",
    ] {
        let mut record = original.clone();
        let target = record["sourceEvidence"][&id].pointer_mut(pointer).unwrap();
        *target = if pointer.contains("Start") {
            json!(2)
        } else {
            json!("changed")
        };
        let record: Assessment = serde_json::from_value(record).unwrap();
        record
            .validate("snapshot", "policy", "policy", "")
            .unwrap_err();
    }
    let mut record = original;
    record["sourceEvidence"] = json!({});
    let record: Assessment = serde_json::from_value(record).unwrap();
    record
        .validate("snapshot", "policy", "policy", "")
        .unwrap_err();
}
