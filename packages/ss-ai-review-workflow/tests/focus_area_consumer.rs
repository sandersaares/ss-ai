//! Exercises conservative focus-area applicability decisions.
#![allow(
    clippy::indexing_slicing,
    reason = "Tests mutate fixed one-chapter fixtures with known indices"
)]

use serde_json::{Value, json};
use ss_ai_review_workflow::focus_area_consumer::focus_area_applies_to_paths;

fn map(path_scope: Option<&Value>, uncertainties: &Value) -> Value {
    let mut context = json!({
        "sectionId": "s1",
        "alternativeChain": [],
        "uncertainties": uncertainties
    });
    if let Some(path_scope) = path_scope {
        let object = context.as_object_mut().unwrap();
        object.insert("necessaryPathScope".to_owned(), path_scope.clone());
    }
    json!([context])
}

fn uncertainty() -> Value {
    json!(["Scope remains uncertain"])
}

fn scope() -> Value {
    json!({"base": "src", "include": ["**/*.rs"]})
}

#[test]
fn precise_scope_matches_either_side_of_a_rename() {
    let map = map(Some(&scope()), &json!([]));
    assert!(focus_area_applies_to_paths(Some(&map), &["docs/old.md", "src/new.rs"]).unwrap());
    assert!(!focus_area_applies_to_paths(Some(&map), &["docs/old.md", "docs/new.md"]).unwrap());
    assert!(!focus_area_applies_to_paths(Some(&map), &[]).unwrap());
}

#[test]
fn incomplete_applicability_is_retained_conservatively() {
    for incomplete in [map(None, &json!([])), map(Some(&scope()), &uncertainty())] {
        assert!(focus_area_applies_to_paths(Some(&incomplete), &["docs/readme.md"]).unwrap());
    }
    assert!(
        !focus_area_applies_to_paths(Some(&map(Some(&scope()), &json!([]))), &["docs/readme.md"])
            .unwrap()
    );
    assert!(focus_area_applies_to_paths(None, &["docs/readme.md"]).unwrap());
}

#[test]
fn non_ascii_changed_paths_are_retained_conservatively() {
    let map = map(Some(&scope()), &json!([]));
    assert!(focus_area_applies_to_paths(Some(&map), &["src/naïve.rs"]).unwrap());
}

#[test]
fn necessary_path_scope_filters_before_semantic_assessment() {
    let map = map(Some(&scope()), &json!([]));
    assert!(!focus_area_applies_to_paths(Some(&map), &["skills/ss-review/SKILL.md"]).unwrap());
    assert!(focus_area_applies_to_paths(Some(&map), &["src/lib.rs"]).unwrap());
}
