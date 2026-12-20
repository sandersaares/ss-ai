//! Keeps generated JSON Schemas and native parser contracts synchronized.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use jsonschema::draft202012;
use serde_json::{Value, json};
use ss_ai::{generated_schema_artifacts, render_schema};
use ss_ai_review_context::WorkerAssignment;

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
