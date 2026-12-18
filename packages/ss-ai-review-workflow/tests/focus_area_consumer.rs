//! Exercises conservative focus-area applicability decisions.
#![allow(
    clippy::indexing_slicing,
    reason = "Tests mutate fixed one-chapter fixtures with known indices"
)]

use serde_json::{Value, json};
use ss_ai_review_workflow::focus_area_consumer::focus_area_applies_to_paths;

fn map(path_scope: Option<&Value>, declarations: &Value, uncertainties: &Value) -> Value {
    let mut context = json!({
        "effectiveScope": "Rust source files",
        "declarations": declarations,
        "origins": ["local"],
        "uncertainties": uncertainties
    });
    if let Some(path_scope) = path_scope {
        let object = context.as_object_mut().unwrap();
        object.insert("necessaryPathScope".to_owned(), path_scope.clone());
        if uncertainties.as_array().is_some_and(Vec::is_empty) {
            object.insert("pathScope".to_owned(), path_scope.clone());
        }
    }
    json!({
        "schemaVersion": 2,
        "categories": [{"id": "rust", "title": "Rust"}],
        "chapters": [{
            "id": "safety",
            "categoryId": "rust",
            "content": {"root": "instruction-set-raw", "path": "external/rules.md", "startLine": 1, "endLine": 1},
            "sources": [{"root": "instruction-set-source", "path": "external/rules.md", "startLine": 1, "endLine": 1}],
            "applicability": [context]
        }]
    })
}

fn declaration() -> Value {
    json!([{
        "root": "instruction-set-source",
        "path": "external/rules.md",
        "startLine": 1,
        "endLine": 1
    }])
}

fn uncertainty() -> Value {
    json!([{
        "reason": "Scope remains uncertain",
        "evidence": [{
            "root": "instruction-set-source",
            "path": "external/rules.md",
            "startLine": 1,
            "endLine": 1
        }]
    }])
}

fn scope() -> Value {
    json!({"base": "src", "include": ["**/*.rs"]})
}

#[test]
fn precise_scope_matches_either_side_of_a_rename() {
    let map = map(Some(&scope()), &declaration(), &json!([]));
    assert!(focus_area_applies_to_paths(Some(&map), &["docs/old.md", "src/new.rs"]).unwrap());
    assert!(!focus_area_applies_to_paths(Some(&map), &["docs/old.md", "docs/new.md"]).unwrap());
    assert!(!focus_area_applies_to_paths(Some(&map), &[]).unwrap());
}

#[test]
fn incomplete_applicability_is_retained_conservatively() {
    for incomplete in [
        map(None, &declaration(), &json!([])),
        map(Some(&scope()), &declaration(), &uncertainty()),
    ] {
        assert!(focus_area_applies_to_paths(Some(&incomplete), &["docs/readme.md"]).unwrap());
    }
    assert!(
        !focus_area_applies_to_paths(
            Some(&map(Some(&scope()), &json!([]), &json!([]))),
            &["docs/readme.md"]
        )
        .unwrap()
    );
    assert!(focus_area_applies_to_paths(None, &["docs/readme.md"]).unwrap());
}

#[test]
fn non_ascii_changed_paths_are_retained_conservatively() {
    let map = map(Some(&scope()), &declaration(), &json!([]));
    assert!(focus_area_applies_to_paths(Some(&map), &["src/naïve.rs"]).unwrap());
}

#[test]
fn necessary_path_scope_filters_before_semantic_assessment() {
    let mut map = map(Some(&scope()), &declaration(), &json!([]));
    map["chapters"][0]["applicability"][0]
        .as_object_mut()
        .unwrap()
        .remove("pathScope");
    assert!(!focus_area_applies_to_paths(Some(&map), &["skills/ss-review/SKILL.md"]).unwrap());
    assert!(focus_area_applies_to_paths(Some(&map), &["src/lib.rs"]).unwrap());
}
