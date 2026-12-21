//! Deterministic generation of repository-owned workflow contract schemas.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use ohno::AppError;
use serde_json::{Map, Value};

/// Names one canonical schema and carries its fully rendered bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "ss-ai is an internal development package whose artifact shape is intentionally exact"
)]
pub struct SchemaArtifact {
    /// Repository-relative schema path consumed by skills or eval fixtures.
    pub path: &'static str,
    /// Canonical Draft 2020-12 document.
    pub schema: Value,
}

/// Generates every canonical schema without reading the mutable skill tree.
#[must_use]
pub fn generated_schema_artifacts() -> BTreeMap<&'static str, SchemaArtifact> {
    let mut artifacts = BTreeMap::new();

    insert(
        &mut artifacts,
        "skills/ss-review/schemas/workflow-data.schema.json",
        workflow_data_schema(),
    );
    insert(
        &mut artifacts,
        "skills/ss-review/schemas/learning-workflow.schema.json",
        learning_workflow_schema(),
    );
    insert(
        &mut artifacts,
        "skills/ss-review/schemas/comment-authorship.schema.json",
        ss_ai_review_context::generated_contract_schemas()
            .remove("commentAuthorship")
            .expect("comment authorship schema is owned by review-context"),
    );
    insert(
        &mut artifacts,
        "skills/ss-autoreapprove/schemas/focus-area-verdicts.schema.json",
        ss_ai_assessment::generated_focus_area_contract_schemas()
            .remove("focusAreaVerdicts")
            .expect("focus-area verdict schema is owned by assessment"),
    );

    let mut test_audit_schemas = ss_ai_test_audit::generated_contract_schemas();
    for name in [
        "candidate-review",
        "clarification-group-overlay",
        "classification-batch",
        "comparison",
        "compact-submission",
        "contract-profile",
        "details",
        "inventory-corrections",
        "summary",
    ] {
        let path = match name {
            "candidate-review" => "skills/ss-test-audit/schemas/candidate-review.schema.json",
            "clarification-group-overlay" => {
                "skills/ss-test-audit/schemas/clarification-group-overlay.schema.json"
            }
            "classification-batch" => {
                "skills/ss-test-audit/schemas/classification-batch.schema.json"
            }
            "comparison" => "skills/ss-test-audit/schemas/comparison.schema.json",
            "compact-submission" => "skills/ss-test-audit/schemas/compact-submission.schema.json",
            "contract-profile" => "skills/ss-test-audit/schemas/contract-profile.schema.json",
            "details" => "skills/ss-test-audit/schemas/details.schema.json",
            "inventory-corrections" => {
                "skills/ss-test-audit/schemas/inventory-corrections.schema.json"
            }
            "summary" => "skills/ss-test-audit/schemas/summary.schema.json",
            _ => unreachable!("every mapped test-audit schema has a repository path"),
        };
        insert(
            &mut artifacts,
            path,
            test_audit_schemas
                .remove(name)
                .expect("test-audit schema is present in the owned schema set"),
        );
    }

    for path in ["compact-submission", "summary", "details"] {
        let source = format!("skills/ss-test-audit/schemas/{path}.schema.json");
        let schema = artifacts
            .get(source.as_str())
            .expect("synchronized schema exists in the canonical skill directory")
            .schema
            .clone();
        insert(
            &mut artifacts,
            match path {
                "compact-submission" => {
                    "evals/ss-test-audit/fixtures/workflow/compact-submission.schema.json"
                }
                "summary" => "evals/ss-test-audit/fixtures/workflow/summary.schema.json",
                "details" => "evals/ss-test-audit/fixtures/workflow/details.schema.json",
                _ => unreachable!("only the evaluator-owned synchronized schemas are copied"),
            },
            schema,
        );
    }

    artifacts
}

/// Renders a generated schema using the repository's stable JSON layout.
#[must_use]
pub fn render_schema(schema: &Value) -> String {
    let mut rendered =
        serde_json::to_string_pretty(schema).expect("JSON Schema values are serializable");
    rendered.push('\n');
    rendered
}

/// Writes generated artifacts beneath the supplied repository checkout.
///
/// This development entrypoint never writes outside the checkout it receives.
pub fn write_generated_schemas(repository_root: &Path) -> Result<(), AppError> {
    for artifact in generated_schema_artifacts().values() {
        let path = repository_root.join(artifact.path);
        let parent = path.parent().ok_or_else(|| {
            AppError::new(std::io::Error::other(format!(
                "Schema path has no parent: {}",
                path.display()
            )))
        })?;
        fs::create_dir_all(parent)?;
        fs::write(path, render_schema(&artifact.schema))?;
    }
    Ok(())
}

fn insert(
    artifacts: &mut BTreeMap<&'static str, SchemaArtifact>,
    path: &'static str,
    schema: Value,
) {
    let replaced = artifacts.insert(path, SchemaArtifact { path, schema });
    assert!(replaced.is_none(), "schema output paths are unique");
}

fn workflow_data_schema() -> Value {
    let mut definitions = Map::new();

    for (name, schema) in ss_ai_review_context::generated_contract_schemas() {
        add_definition(&mut definitions, name, schema);
    }
    for (name, schema) in ss_ai_review_workflow::contracts::generated_contract_schemas() {
        add_definition(&mut definitions, name, schema);
    }

    let selectors: Vec<Value> = [
        "inputDiagnostics",
        "sharedReadPage",
        "sharedReadPackedPage",
        "queryPage",
        "queryRequest",
        "workerAssignment",
        "commentAuthorship",
        "reviewSource",
        "inventory",
        "fileGroups",
        "mergeCandidates",
        "mergePlan",
        "updates",
        "removals",
        "decisions",
        "findingIndex",
        "mergeClusterOutcomeFile",
        "shardDecisionsInput",
        "auditFeedback",
        "mergeApproval",
        "reviewFilter",
        "filterDecision",
        "sealedFilterDecisions",
        "reviewWork",
        "reviewerInput",
        "reviewerAttempt",
        "writeupAttempt",
        "findingArtifact",
        "classificationActivePass",
        "classificationShardManifest",
        "classificationShardInput",
        "focusAreaGroups",
        "learningProposals",
        "approvedLearningPlan",
    ]
    .into_iter()
    .inspect(|name| {
        assert!(
            definitions.contains_key(*name),
            "top-level workflow definition {name} is generated"
        );
    })
    .map(|name| serde_json::json!({ "$ref": format!("#/$defs/{name}") }))
    .collect();

    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$comment": "Every definition is generated from one native Rust contract. Root selectors identify complete workflow documents; nested helper definitions are not standalone document alternatives.",
        "oneOf": selectors,
        "$defs": definitions
    })
}

fn learning_workflow_schema() -> Value {
    let mut definitions = Map::new();
    for (name, schema) in ss_ai_review_workflow::contracts::generated_contract_schemas() {
        if matches!(name, "learningProposals" | "approvedLearningPlan") {
            add_definition(&mut definitions, name, schema);
        }
    }

    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "ss-review learning workflow records",
        "$comment": "The definitions mirror the strict native Rust contracts used by learning validation.",
        "oneOf": [
            { "$ref": "#/$defs/learningProposals" },
            { "$ref": "#/$defs/approvedLearningPlan" }
        ],
        "$defs": definitions
    })
}

fn add_definition(definitions: &mut Map<String, Value>, name: &str, mut schema: Value) {
    let object = schema
        .as_object_mut()
        .expect("generated contract schema is an object");
    _ = object.remove("$schema");
    if let Some(Value::Object(nested)) = object.remove("$defs") {
        for (nested_name, nested_schema) in nested {
            definitions.insert(nested_name, nested_schema);
        }
    }
    definitions.insert(name.to_owned(), schema);
}
