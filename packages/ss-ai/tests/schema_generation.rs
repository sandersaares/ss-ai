//! Keeps generated JSON Schemas and native parser contracts synchronized.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use jsonschema::draft202012;
use serde_json::{Value, json};
use ss_ai::{SystemClock, generated_schema_artifacts, render_schema};
use ss_ai_assessment::FocusAreaBatchVerdictInput;
use ss_ai_review_context::WorkerAssignment;
use ss_ai_review_workflow::contracts::ReviewerAttempt;
use ss_ai_review_workflow::review_work::read_reviewer_input;

#[test]
fn generated_schemas_match_every_checked_in_artifact() {
    let repository_root = repository_root();
    let artifacts = generated_schema_artifacts();
    let expected_paths: BTreeSet<_> = artifacts.keys().copied().collect();
    let checked_in_paths = schema_paths_under(
        &repository_root,
        &[
            "skills/ss-review/schemas",
            "skills/ss-autoreapprove/schemas",
            "skills/ss-test-audit/schemas",
            "evals/ss-test-audit/fixtures/workflow",
        ],
    );

    assert_eq!(checked_in_paths, expected_paths);

    for artifact in artifacts.values() {
        let actual = fs::read(repository_root.join(artifact.path))
            .expect("generated schema paths exist in the checkout");
        assert_eq!(
            actual,
            render_schema(&artifact.schema).as_bytes(),
            "generated schema differs at {}",
            artifact.path
        );
        draft202012::new(&artifact.schema)
            .expect("generated schema is valid Draft 2020-12 JSON Schema");
    }
}

#[test]
fn generated_schema_definition_keys_are_unique_without_case_folding() {
    for artifact in generated_schema_artifacts().values() {
        let rendered = render_schema(&artifact.schema);
        let schema =
            serde_json::from_str(&rendered).expect("rendered generated schema remains valid JSON");
        collect_definition_keys(&schema, artifact.path);
    }
}

#[test]
fn worker_assignment_schema_and_parser_reject_the_same_invalid_payloads() {
    let schema = workflow_definition_schema("workerAssignment");
    let validator =
        draft202012::new(&schema).expect("worker-assignment schema is valid JSON Schema");
    let valid = json!({
        "schemaVersion": 6,
        "phase": "references",
        "resume": false,
        "sourceRoot": null,
        "sourceGeneration": null,
        "pinnedCommit": null,
        "outputPath": "C:/review/answer.json",
        "diagnosticsPath": "C:/review/diagnostics.json",
        "contextPath": null,
        "documents": [{
            "id": "prompt",
            "path": "C:/review/prompt.md",
            "sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "sizeBytes": 1,
            "lineCount": 1
        }]
    });

    assert!(validator.is_valid(&valid));
    assert!(parse_assignment(&valid));

    let invalid = [
        mutate(&valid, "/schemaVersion", json!(5)),
        add_property(&valid, "unexpected", json!(true)),
        remove_property(&valid, "pinnedCommit"),
        add_property(&valid, "phase", json!("unknown")),
        add_property(&valid, "outputPath", json!("   ")),
        add_property(
            &add_property(&valid, "phase", json!("filter")),
            "manifestPath",
            json!("manifest.json"),
        ),
    ];

    for payload in invalid {
        assert!(
            !validator.is_valid(&payload),
            "JSON Schema unexpectedly accepted {payload}"
        );
        assert!(
            !parse_assignment(&payload),
            "Rust parser unexpectedly accepted {payload}"
        );
    }
}

#[test]
fn worker_assignment_schema_and_parser_reject_null_phase_authority_fields() {
    let schema = workflow_definition_schema("workerAssignment");
    let validator =
        draft202012::new(&schema).expect("worker-assignment schema is valid JSON Schema");
    let base = json!({
        "schemaVersion": 6,
        "phase": "references",
        "resume": false,
        "sourceRoot": "C:/review/source",
        "sourceGeneration": 1,
        "pinnedCommit": null,
        "outputPath": "C:/review/answer.json",
        "diagnosticsPath": "C:/review/diagnostics.json",
        "contextPath": null,
        "documents": [{
            "id": "prompt",
            "path": "C:/review/prompt.md",
            "sha256": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "sizeBytes": 1,
            "lineCount": 1
        }]
    });
    let valid_cases = [
        json!({
            "phase": "filter",
            "groupId": "group-1",
            "manifestPath": "C:/review/filter.json"
        }),
        json!({
            "phase": "review",
            "manifestPath": "C:/review/review.json",
            "reviewerId": "reviewer-1",
            "progressPath": "C:/review/progress.md"
        }),
        json!({
            "phase": "writeup",
            "manifestPath": "C:/review/review.json",
            "reviewerId": "reviewer-1",
            "writeupId": "reviewer-1-W001"
        }),
        json!({
            "phase": "autoApprove",
            "manifestPath": "C:/review/review.json",
            "shardManifestPath": "C:/review/shards.json",
            "shardId": "shard-001"
        }),
        json!({
            "phase": "adjudicate",
            "candidatesPath": "C:/review/candidates.json",
            "clusterIndices": [0],
            "componentId": "component-001",
            "grouped": false,
            "oversizedComponent": false,
            "componentClusterCount": 1,
            "componentFindingCount": 1,
            "findingArtifactPaths": { "finding-1": "C:/review/finding.json" }
        }),
    ];

    for authority in valid_cases {
        let mut payload = base.clone();
        for (name, value) in authority.as_object().expect("authority case is an object") {
            payload
                .as_object_mut()
                .expect("base assignment is an object")
                .insert(name.clone(), value.clone());
        }
        assert!(
            validator.is_valid(&payload),
            "test case is valid: {payload}"
        );
        assert!(parse_assignment(&payload), "Rust parser accepts {payload}");

        for name in authority
            .as_object()
            .expect("authority case is an object")
            .keys()
            .filter(|name| *name != "phase")
        {
            let null_authority = add_property(&payload, name, Value::Null);
            assert!(
                !validator.is_valid(&null_authority),
                "JSON Schema unexpectedly accepted null {name}: {null_authority}"
            );
            assert!(
                !parse_assignment(&null_authority),
                "Rust parser unexpectedly accepted null {name}: {null_authority}"
            );
        }
    }

    let user_only_focus = add_property(
        &mutate(&base, "/sourceRoot", Value::Null),
        "phase",
        json!("focusAreas"),
    );
    let user_only_focus = mutate(&user_only_focus, "/sourceGeneration", Value::Null);
    let user_only_focus = add_property(
        &user_only_focus,
        "sourceSnapshotPath",
        json!("C:/review/instructions.json"),
    );
    assert!(validator.is_valid(&user_only_focus));
    assert!(parse_assignment(&user_only_focus));
    let null_snapshot = add_property(&user_only_focus, "sourceSnapshotPath", Value::Null);
    assert!(!validator.is_valid(&null_snapshot));
    assert!(!parse_assignment(&null_snapshot));
}

#[test]
fn generated_workflow_schema_prunes_retired_definitions() {
    let schema = generated_schema_artifacts()
        .remove("skills/ss-review/schemas/workflow-data.schema.json")
        .expect("workflow schema artifact is generated");
    for retired in [
        "review-filter-queue",
        "filterGroupQueue",
        "focusAreasContinuation",
        "finding-append",
        "findingAppend",
    ] {
        assert!(
            schema
                .schema
                .pointer(&format!("/$defs/{retired}"))
                .is_none(),
            "retired definition {retired} remains in the generated schema"
        );
    }
}

#[test]
fn reviewer_attempt_preserves_free_form_candidate_issue_evidence() {
    let schema = workflow_definition_schema("reviewerAttempt");
    let validator = draft202012::new(&schema).expect("reviewer-attempt schema is valid");
    let candidate = json!({
        "findingId": "candidate-001",
        "title": "Preserve the original evidence",
        "evidence": [{
            "path": "src/lib.rs",
            "line": 42,
            "excerpt": "let value = parsed.unwrap();"
        }],
        "prose": "The fallback accepts malformed input.",
        "confidence": "high"
    });
    let payload = json!({
        "schemaVersion": 1,
        "reviewerId": "reviewer-001",
        "excludedFiles": [],
        "assessments": [&candidate]
    });

    assert!(validator.is_valid(&payload));
    let attempt: ReviewerAttempt =
        serde_json::from_value(payload).expect("candidate issue deserializes");
    assert_eq!(
        serde_json::to_value(attempt.assessments.first().unwrap()).unwrap(),
        candidate
    );

    let mut reviewed_row = candidate;
    reviewed_row
        .as_object_mut()
        .unwrap()
        .insert("reviewed".to_owned(), json!(true));
    let reviewed_payload = json!({
        "schemaVersion": 1,
        "reviewerId": "reviewer-001",
        "excludedFiles": [],
        "assessments": [reviewed_row]
    });
    assert!(!validator.is_valid(&reviewed_payload));
    drop(serde_json::from_value::<ReviewerAttempt>(reviewed_payload).unwrap_err());
}

#[test]
fn reviewer_input_schema_and_parser_reject_the_same_invalid_payloads() {
    let schema = workflow_definition_schema("reviewerInput");
    let validator = draft202012::new(&schema).expect("reviewer-input schema is valid");
    let complete = json!({
        "schemaVersion": 1,
        "assignedGroupIds": ["group-1"],
        "items": [{
            "groupId": "group-1",
            "files": [{
                "path": "C:/review/src/lib.rs",
                "sizeBytes": 10,
                "change": "modified"
            }]
        }],
        "precursorExclusions": []
    });
    let excluded = json!({
        "schemaVersion": 1,
        "assignedGroupIds": ["group-1"],
        "items": [],
        "precursorExclusions": [{
            "findingId": "existing-1"
        }]
    });
    let directory = tempfile::tempdir().expect("reviewer input directory");
    let path = directory.path().join("input.json");

    for payload in [&complete, &excluded] {
        assert!(validator.is_valid(payload), "JSON Schema accepts {payload}");
        fs::write(
            &path,
            serde_json::to_vec(payload).expect("reviewer input serializes"),
        )
        .expect("reviewer input fixture");
        read_reviewer_input(&path, &SystemClock::default())
            .expect("production parser accepts valid reviewer input");
    }

    let invalid = [
        mutate(&complete, "/schemaVersion", json!(2)),
        add_property(&complete, "unexpected", json!(true)),
        mutate(&complete, "/assignedGroupIds", json!([])),
        mutate(&complete, "/assignedGroupIds/0", json!("  \t")),
        remove_property(&complete, "precursorExclusions"),
    ];

    for payload in invalid {
        assert!(
            !validator.is_valid(&payload),
            "JSON Schema unexpectedly accepted {payload}"
        );
        fs::write(
            &path,
            serde_json::to_vec(&payload).expect("invalid reviewer input serializes"),
        )
        .expect("invalid reviewer input fixture");
        assert!(
            read_reviewer_input(&path, &SystemClock::default()).is_err(),
            "production parser unexpectedly accepted {payload}"
        );
    }
}

#[test]
fn generated_schemas_reject_values_native_workflows_reject() {
    let clarification =
        schema_for("skills/ss-test-audit/schemas/clarification-group-overlay.schema.json");
    let clarification_validator =
        draft202012::new(&clarification).expect("clarification schema is valid");
    let clarification_base = json!({
        "groups": [{
            "id": "shared-policy",
            "question": "Which policy applies?",
            "rationale": "One decision governs both assertions.",
            "assertionIds": ["A000001", "A000002"]
        }]
    });
    assert!(clarification_validator.is_valid(&clarification_base));
    for assertion_ids in [json!([]), json!(["A000001"]), json!(["A000001", "A000001"])] {
        let invalid = mutate(&clarification_base, "/groups/0/assertionIds", assertion_ids);
        assert!(
            !clarification_validator.is_valid(&invalid),
            "clarification schema accepted {invalid}"
        );
    }

    let corrections = schema_for("skills/ss-test-audit/schemas/inventory-corrections.schema.json");
    let corrections_validator =
        draft202012::new(&corrections).expect("inventory-corrections schema is valid");
    let correction_base = json!({
        "corrections": [{
            "path": "src/lib.rs",
            "line": 1,
            "endLine": 1,
            "expression": "fixture()",
            "candidateRole": "fixtureSetup",
            "reason": "The call only arranges the fixture."
        }]
    });
    assert!(corrections_validator.is_valid(&correction_base));
    for role in ["observation", "unresolved"] {
        let invalid = mutate(
            &correction_base,
            "/corrections/0/candidateRole",
            json!(role),
        );
        assert!(
            !corrections_validator.is_valid(&invalid),
            "inventory-corrections schema accepted {role}"
        );
    }

    let focus_areas = schema_for("skills/ss-autoreapprove/schemas/focus-area-verdicts.schema.json");
    let focus_area_validator =
        draft202012::new(&focus_areas).expect("focus-area-verdicts schema is valid");
    for verdict_count in [0, 5] {
        let payload = json!({
            "verdicts": (0..verdict_count)
                .map(|index| {
                    json!({
                        "focusAreaId": format!("focus-{index}"),
                        "disposition": "insignificant",
                        "rationale": "No qualifying violation was found."
                    })
                })
                .collect::<Vec<_>>()
        });
        assert!(
            !focus_area_validator.is_valid(&payload),
            "focus-area schema accepted {verdict_count} verdicts"
        );
    }
    let valid_focus_area = json!({
        "verdicts": [{
            "focusAreaId": "focus-1",
            "disposition": "insignificant",
            "rationale": "No qualifying violation was found."
        }]
    });
    assert!(focus_area_validator.is_valid(&valid_focus_area));
    drop(serde_json::from_value::<FocusAreaBatchVerdictInput>(valid_focus_area).unwrap());
}

#[test]
fn generated_workflow_root_selects_only_complete_documents() {
    let schema = generated_schema_artifacts()
        .remove("skills/ss-review/schemas/workflow-data.schema.json")
        .expect("workflow schema artifact is generated");
    let references = schema
        .schema
        .get("oneOf")
        .and_then(Value::as_array)
        .expect("workflow root exposes document alternatives")
        .iter()
        .map(|selector| {
            selector
                .get("$ref")
                .and_then(Value::as_str)
                .expect("workflow selector is one definition reference")
        })
        .collect::<BTreeSet<_>>();

    for helper in [
        "#/$defs/FilterDecisionItem",
        "#/$defs/ReviewAssignment",
        "#/$defs/InventoryEntry",
        "#/$defs/WorkerDocument",
        "#/$defs/WorkerPhase",
    ] {
        assert!(
            !references.contains(helper),
            "helper definition is a root document selector: {helper}"
        );
    }
    assert!(references.contains("#/$defs/reviewWork"));
    assert!(references.contains("#/$defs/findingArtifact"));
}

fn workflow_definition_schema(definition: &str) -> Value {
    let mut schema = generated_schema_artifacts()
        .remove("skills/ss-review/schemas/workflow-data.schema.json")
        .expect("workflow schema artifact is generated")
        .schema;
    schema
        .as_object_mut()
        .expect("workflow schema is an object")
        .insert("$ref".to_owned(), json!(format!("#/$defs/{definition}")));
    schema
}

fn collect_definition_keys(schema: &Value, artifact_path: &str) {
    if let Some(object) = schema.get("$defs").and_then(Value::as_object) {
        let mut definitions = BTreeSet::new();
        for name in object.keys() {
            assert!(
                definitions.insert(name.to_lowercase()),
                "schema {artifact_path} contains case-insensitive duplicate definition {name}"
            );
        }
    }
    if let Some(object) = schema.as_object() {
        for child in object.values() {
            collect_definition_keys(child, artifact_path);
        }
    } else if let Some(array) = schema.as_array() {
        for child in array {
            collect_definition_keys(child, artifact_path);
        }
    }
}

fn schema_for(path: &str) -> Value {
    generated_schema_artifacts()
        .remove(path)
        .expect("schema artifact is generated")
        .schema
}

fn parse_assignment(value: &Value) -> bool {
    serde_json::from_value::<WorkerAssignment>(value.clone())
        .is_ok_and(|assignment| assignment.validate_contract().is_ok())
}

fn mutate(value: &Value, pointer: &str, replacement: Value) -> Value {
    let mut value = value.clone();
    *value
        .pointer_mut(pointer)
        .expect("mutation target exists in the test payload") = replacement;
    value
}

fn add_property(value: &Value, name: &str, property: Value) -> Value {
    let mut value = value.clone();
    value
        .as_object_mut()
        .expect("test payload is an object")
        .insert(name.to_owned(), property);
    value
}

fn remove_property(value: &Value, name: &str) -> Value {
    let mut value = value.clone();
    value
        .as_object_mut()
        .expect("test payload is an object")
        .remove(name);
    value
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ss-ai package is two levels below the repository root")
        .to_path_buf()
}

fn schema_paths_under(
    repository_root: &Path,
    relative_directories: &[&str],
) -> BTreeSet<&'static str> {
    let mut found = BTreeSet::new();
    for directory in relative_directories {
        let directory_path = repository_root.join(directory);
        for entry in fs::read_dir(directory_path).expect("schema directory exists") {
            let entry = entry.expect("schema directory entry is readable");
            if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "json")
                && entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".schema.json")
            {
                let relative: &'static str = entry
                    .path()
                    .strip_prefix(repository_root)
                    .expect("schema entry belongs to the checkout")
                    .to_string_lossy()
                    .replace('\\', "/")
                    .leak();
                found.insert(relative);
            }
        }
    }
    found
}
