//! Direct assessment checkpoint and evidence partition contracts.
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "Bounded synthetic fixture indices and counters"
)]

use std::collections::BTreeMap;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_ai_assessment::{
    Assessment, Change, Content, Disposition, FocusAreaBinding, Inventory, Judgment,
    SELF_AUTHORED_REQUEST_SCHEMA_VERSION, SelfAuthoredRequestDocument, Side, change_id,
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

/// Replacements retain exact CRLF and final-newline semantics without executing source.
fn fixture(discussion: &str, old: &str, new: &str) -> Assessment {
    let changes = if old == new {
        Vec::new()
    } else {
        let old = Some(Side {
            path: "file".into(),
            object: "a".repeat(40),
            mode: "100644".into(),
            content: Content::Text { text: old.into() },
        });
        let new = Some(Side {
            path: "file".into(),
            object: "b".repeat(40),
            mode: "100644".into(),
            content: Content::Text { text: new.into() },
        });
        vec![Change {
            id: change_id("M", old.as_ref(), new.as_ref()).unwrap(),
            kind: "M".into(),
            old,
            new,
        }]
    };
    let patches = if changes.is_empty() {
        Vec::new()
    } else {
        let mut patch = format!(
            "@@ -1,{} +1,{} @@\n",
            old.lines().count(),
            new.lines().count()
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
        vec![patch]
    };
    let mut assessment = Assessment::new_direct_with_self_requests(
        Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: if changes.is_empty() { "c" } else { "d" }.repeat(40),
            target_projection: None,
            changes,
            complete: true,
        },
        &patches,
        "snapshot",
        "policy",
        discussion,
        empty_self_authored_requests("snapshot", discussion),
    )
    .unwrap();
    assessment
        .bind_focus_areas(empty_focus_area_binding())
        .unwrap();
    assessment
}

/// Prepared assessments explicitly record that no user focus areas apply.
fn empty_focus_area_binding() -> FocusAreaBinding {
    FocusAreaBinding {
        source_digest: "source".into(),
        focus_areas: Vec::new(),
        excluded_focus_area_ids: Vec::new(),
    }
}

/// Every delivered response is bounded and advances by its exact returned scalar count.
fn read(assessment: &mut Assessment, reference: &str, discussion: &str) -> String {
    let mut offset = 0;
    let mut text = String::new();
    loop {
        let page = assessment
            .read(reference, offset, usize::MAX, "policy", discussion)
            .unwrap();
        assert!(serde_json::to_vec_pretty(&page).unwrap().len() < 16_384);
        assert_eq!(page["offset"], offset);
        let part = page["text"].as_str().unwrap();
        text.push_str(part);
        if page["complete"] == true {
            assert!(page["nextOffset"].is_null());
            assert_eq!(page["totalCharacters"], text.chars().count());
            break;
        }
        let next = usize::try_from(page["nextOffset"].as_u64().unwrap()).unwrap();
        assert!(next > offset);
        assert_eq!(next, offset + part.chars().count());
        assert!(next <= usize::try_from(page["totalCharacters"].as_u64().unwrap()).unwrap());
        offset = next;
    }
    text
}

/// Collects bounded metadata pages without assuming how many units fit each page.
fn units(assessment: &Assessment) -> Vec<Value> {
    let mut after = 0;
    let mut units = Vec::new();
    loop {
        let page = assessment.units_for(None, after, 100).unwrap();
        assert!(serde_json::to_vec_pretty(&page).unwrap().len() < 16_384);
        let items = page["items"].as_array().unwrap();
        assert!(!items.is_empty());
        units.extend(items.iter().cloned());
        let Some(next) = page["nextOffset"].as_u64() else {
            break;
        };
        let next = usize::try_from(next).unwrap();
        assert_eq!(next, after + items.len());
        assert!(next > after);
        after = next;
    }
    units
}

fn judgment(id: &str, disposition: Disposition) -> Judgment {
    Judgment {
        disposition,
        rationale: "Examined the complete synthetic effect.".into(),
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

/// Supplies direct raw evidence before exercising semantic state transitions.
fn deliver_required(assessment: &mut Assessment, discussion: &str) -> String {
    let id = assessment.inventory.changes[0].id.clone();
    read(assessment, "policy", discussion);
    read(assessment, "discussion", discussion);
    read(assessment, &format!("{id}:patch"), discussion);
    id
}

/// Reconstructs every partition and its exact original document in source order.
fn assert_partitions(assessment: &mut Assessment, discussion: &str) {
    let mut documents = BTreeMap::<String, Vec<(usize, usize, String)>>::new();
    for unit in units(assessment) {
        let data = &unit["unit"];
        assert!(data["totalCharacters"].as_u64().unwrap() <= 16_384);
        let text = read(assessment, unit["reference"].as_str().unwrap(), discussion);
        let binding = read(
            assessment,
            unit["bindingReference"].as_str().unwrap(),
            discussion,
        );
        assert!(serde_json::from_str::<Value>(&binding).unwrap().is_array());
        let mut offset = 0;
        for range in data["ranges"].as_array().unwrap() {
            let start = usize::try_from(range["startCharacter"].as_u64().unwrap()).unwrap();
            let end = usize::try_from(range["endCharacter"].as_u64().unwrap()).unwrap();
            let part = text
                .chars()
                .skip(offset)
                .take(end - start)
                .collect::<String>();
            offset += end - start;
            documents
                .entry(data["reference"].as_str().unwrap().into())
                .or_default()
                .push((start, end, part));
        }
        assert_eq!(offset, text.chars().count());
    }
    assert!(!documents.is_empty());
    for (reference, mut ranges) in documents {
        ranges.sort_by_key(|range| range.0);
        let mut offset = 0;
        let mut reconstructed = String::new();
        for (start, end, text) in ranges {
            assert_eq!(start, offset);
            assert!(end >= start);
            offset = end;
            reconstructed.push_str(&text);
        }
        assert_eq!(reconstructed, read(assessment, &reference, discussion));
        if reference == "discussion" {
            assert_eq!(reconstructed, discussion);
        }
    }
}

#[test]
fn discussion_json_spans_preserve_whitespace_order_and_escapes() {
    let documents = [
        r#" { "reviews" : [ { "body" : "a\u0062", "id" : 7 } ], "pullRequest" : { "body" : "literal \"reviews\": [x]" }, "comments" : [], "hunks" : {"z":"\u0061"} } "#.to_owned(),
        json!({"schemaVersion":1,"platform":"gitHub","pullRequest":{"body":"description"},
            "reviews":[{"id":7,"body":"objection"}],
            "reviewComments":[{"id":1,"body":"reply","hunkReference":"h"}],
            "comments":[],"hunks":{"h":"@@ -1 +1 @@\n"}}).to_string(),
    ];
    for discussion in documents {
        let mut assessment = fixture(&discussion, "", "");
        assert_partitions(&mut assessment, &discussion);
        assessment
            .validate("snapshot", "policy", "policy", &discussion)
            .unwrap();
    }
}

#[test]
fn lossless_unicode_crlf_oversized_lines_and_interleaved_threads_have_exact_coverage() {
    let body = format!("first\r\n{}\u{1f916}\0last", "x".repeat(40_000));
    let discussion = json!({"schemaVersion":1, "platform":"gitHub", "pullRequest":{"body":body},
        "reviews":[{"id":7,"body":"Review-only objection"}],
        "reviewComments":[
            {"id":1,"body":"first thread","path":"a","hunkReference":"shared"},
            {"id":2,"body":"second thread","path":"b","hunkReference":"shared"},
            {"id":3,"inReplyToId":1,"body":"human reply","commit_id":"historical"}
        ], "comments":[], "hunks":{"shared":"@@ -1 +1 @@\n-old\n+new\n"}})
    .to_string();
    let mut assessment = fixture(&discussion, "old\r\n", &body);
    assert!(
        units(&assessment)
            .iter()
            .any(|unit| unit["unit"]["ranges"].as_array().unwrap().len() > 1)
    );
    assert_partitions(&mut assessment, &discussion);
    assessment
        .validate("snapshot", "policy", "policy", &discussion)
        .unwrap();
}

#[test]
fn provider_thread_bindings_and_escaped_content_survive_partitioning() {
    let long = "x".repeat(900);
    let ado = json!({"platform":"azureDevOps","threads":[{
        "id":42,"threadContext":{"filePath":"file","line":3},
        "comments":(0..100).map(|id| json!({"id":id,"parentCommentId":0,
            "content":format!("body {id}"),"author":{"id":format!("{id}-{long}")}})).collect::<Vec<_>>()
    }]});
    let github = json!({"platform":"gitHub","reviewComments":
        (0..100).map(|id| json!({"id":id+1,"inReplyToId":if id==0 { Value::Null } else {json!(1)},
            "body":format!("body {id}"),"path":format!("{id}-{long}"),"hunkReference":"h"})).collect::<Vec<_>>(),
        "hunks":{"h":"@@ -1 +1 @@\n"}});
    let escaped = json!({"platform":"azureDevOps","threads":[{
        "id":123,"threadContext":{"filePath":"file"},"comments":[{
            "id":1,"content":"\0\t\\\"".repeat(12_000)
        }]
    }]});
    for (discussion, collection) in [
        (ado.to_string(), "threads"),
        (github.to_string(), "reviewComments"),
        (escaped.to_string(), "threads"),
    ] {
        let mut assessment = fixture(&discussion, "", "");
        let all = units(&assessment);
        assert!(all.len() > 1);
        let mut group = None;
        for unit in all {
            let binding = read(
                &mut assessment,
                unit["bindingReference"].as_str().unwrap(),
                &discussion,
            );
            let bindings: Value = serde_json::from_str(&binding).unwrap();
            if bindings
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["collection"] == collection)
            {
                let parent = unit["unit"]["parent"].as_str().unwrap();
                assert_eq!(group.get_or_insert_with(|| parent.to_owned()), parent);
                assert!(binding.contains("identityDigest"));
            }
        }
        assert!(group.is_some());
        assert_partitions(&mut assessment, &discussion);
        assessment
            .validate("snapshot", "policy", "policy", &discussion)
            .unwrap();
    }
}

#[test]
fn literal_escaped_hunk_headers_do_not_split_complete_small_hunks() {
    let assessment = fixture("", "old", "let example = \"\\n@@ -1 +1 @@\";");
    let id = &assessment.inventory.changes[0].id;
    let units = assessment
        .units_for(Some(&format!("{id}:patch")), 0, 100)
        .unwrap();
    assert_eq!(units["items"].as_array().unwrap().len(), 1);
}

#[test]
fn complete_small_hunks_keep_independent_exact_units() {
    let original = fixture("", "old\nmiddle\nlast\n", "new\nmiddle\nend\n");
    let mut assessment = Assessment::new_direct_with_self_requests(
        original.inventory,
        &["@@ -1 +1 @@\n-old\n+new\n@@ -3 +3 @@\n-last\n+end\n".into()],
        "snapshot",
        "policy",
        "",
        empty_self_authored_requests("snapshot", ""),
    )
    .unwrap();
    assessment
        .bind_focus_areas(empty_focus_area_binding())
        .unwrap();
    let id = assessment.inventory.changes[0].id.clone();
    let units = assessment
        .units_for(Some(&format!("{id}:patch")), 0, 100)
        .unwrap();
    assert_eq!(units["items"].as_array().unwrap().len(), 2);
    let mut reconstructed = String::new();
    for unit in units["items"].as_array().unwrap() {
        reconstructed.push_str(&read(
            &mut assessment,
            unit["reference"].as_str().unwrap(),
            "",
        ));
    }
    assert_eq!(
        reconstructed,
        read(&mut assessment, &format!("{id}:patch"), "")
    );
}

#[test]
fn direct_progress_distinguishes_delivery_from_semantic_work_and_replays() {
    let discussion = "A discussion objection.";
    let mut assessment = fixture(discussion, "old\n", "new\n");
    let id = assessment.inventory.changes[0].id.clone();
    let before = assessment
        .progress_with_evidence("policy", discussion)
        .unwrap();
    assert_eq!(before["requiredDocumentCount"], 3);
    assert_eq!(before["deliveredRequiredDocumentCount"], 3);
    assert_eq!(before["judgedChangeCount"], 0);
    assessment
        .read("policy", 0, 1, "policy", discussion)
        .unwrap();
    assessment
        .read("policy", 0, 1, "policy", discussion)
        .unwrap();
    let partial = assessment
        .progress_with_evidence("policy", discussion)
        .unwrap();
    assert_eq!(partial["nextRequiredRead"], Value::Null);
    read(&mut assessment, "policy", discussion);
    read(&mut assessment, &format!("{id}:patch"), discussion);
    let after = assessment
        .progress_with_evidence("policy", discussion)
        .unwrap();
    assert_eq!(after["deliveredRequiredDocumentCount"], 3);
    assert_eq!(after["judgedChangeCount"], 0);
    assert_eq!(after["cumulativeJudgmentRecorded"], false);
    assessment.checkpoint().unwrap_err();
}

#[test]
fn checkpoint_replay_and_replacement_do_not_create_progress() {
    let mut assessment = fixture("discussion", "old", "new");
    assessment.checkpoint().unwrap_err();
    let id = deliver_required(&mut assessment, "discussion");
    assessment.checkpoint().unwrap_err();
    let digest = assessment
        .record(
            &id,
            judgment(&id, Disposition::Insignificant),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    assessment.checkpoint().unwrap();
    assessment
        .record(
            &id,
            judgment(&id, Disposition::Insignificant),
            None,
            "policy",
            "discussion",
        )
        .unwrap();
    assessment.checkpoint().unwrap_err();
    let mut changed = judgment(&id, Disposition::Insignificant);
    changed.rationale.push_str(" More precise.");
    assessment
        .record(&id, changed, Some(&digest), "policy", "discussion")
        .unwrap();
    assessment.checkpoint().unwrap_err();
    assessment
        .validate("snapshot", "policy", "policy", "discussion")
        .unwrap();
}
