//! Actionable diagnostics for invalid reviewer and merge evidence.

#![allow(
    clippy::indexing_slicing,
    reason = "The test uses fixed JSON fixture shapes"
)]

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_workflow::findings;
use ss_ai_review_workflow::overview_validation;
use ss_ai_review_workflow::workflow_plan;
use ss_ai_runtime::{Clock, LockMode, ResourceLock, classification, fail};
use tempfile::{Builder, TempDir};

/// Rejects unexpected contention without introducing real-time waits.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        Err(fail(
            ss_ai_runtime::ErrorKind::Contention,
            "Unexpected lock contention",
        ))
    }
}

/// Keeps each test's artifacts and atomic staging files in an OS-managed temporary directory outside the checkout.
struct Workspace(TempDir);

impl Workspace {
    fn new(name: &str) -> Self {
        let directory = Builder::new()
            .prefix(&format!("ss-ai-consolidation-diagnostics-{name}-"))
            .tempdir()
            .unwrap();
        #[expect(clippy::create_dir, reason = "The directory must start empty")]
        fs::create_dir(directory.path().join("reviewers")).unwrap();
        Self(directory)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn write(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        path
    }
}

/// Creates a complete reviewer finding for validation and consolidation.
#[expect(
    clippy::needless_pass_by_value,
    reason = "Callers construct each fixture inline"
)]
fn finding(id: &str, anchor: Value) -> Value {
    json!({"schemaVersion":1,"id":id,"origin":"reviewer","sourceFindingIds":[],
        "title":"Problem","description":"Details","reasoning":"Why",
        "consequence":"Impact","recommendedAction":"Fix","anchor":anchor,
        "references":[],"impactedLocations":[]})
}

/// Wraps findings in a complete reviewer artifact.
#[expect(
    clippy::needless_pass_by_value,
    reason = "Callers construct each fixture inline"
)]
fn reviewer(id: &str, findings: Value) -> Value {
    json!({"schemaVersion":2,"kind":"reviewer","reviewerId":id,
        "focusArea":"correctness","status":"complete","findings":findings,
        "writeupReceipts":[]})
}

/// Checks both the structured failure category and the actionable details.
fn assert_invalid(error: &AppError, details: &[&str]) {
    assert_eq!(
        classification(error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let message = error.to_string();
    for detail in details {
        assert!(message.contains(detail), "missing {detail:?}: {message}");
    }
}

/// Duplicate IDs name the conflicting finding without changing existing output.
#[test]
fn duplicate_reviewer_and_history_identifiers_are_named() {
    let workspace = Workspace::new("duplicate");
    let source = finding("g1-1", json!({"kind":"file","path":"src/a.rs"}));
    let first = reviewer("g1", json!([source]));
    let first_path = workspace.write("reviewers/g1.json", &first);
    workspace.write("reviewers/g2.json", &reviewer("g2", json!([source])));
    let output = workspace.path("index.json");
    let original = b"existing index bytes";
    fs::write(&output, original).unwrap();
    let source_before = fs::read(&first_path).unwrap();

    let error =
        findings::build_index(&workspace.path("reviewers"), &output, &FixedClock).unwrap_err();
    assert_invalid(&error, &["Duplicate", "'g1-1'"]);
    assert_eq!(fs::read(&output).unwrap(), original);
    assert_eq!(fs::read(&first_path).unwrap(), source_before);

    let duplicate = reviewer("g1", json!([source, source]));
    let error = findings::validate_artifact(&duplicate).unwrap_err();
    assert_invalid(&error, &["Duplicate", "'g1-1'"]);

    let mut history = first;
    history["removed"] = json!([{"finding":source,"reason":"Superseded",
        "removedUtc":"2024-05-06T09:10:11Z"}]);
    let error = findings::validate_artifact(&history).unwrap_err();
    assert_invalid(&error, &["Duplicate", "'g1-1'", "history"]);
}

/// Invalid stored prose identifies the artifact, finding, field and code point.
#[test]
fn malformed_stored_finding_identifies_its_artifact_and_identifier() {
    let workspace = Workspace::new("malformed");
    let mut bad = finding("g1-2", json!({"kind":"file","path":"src/a.rs"}));
    bad["description"] = json!("before\u{001b}after");
    let path = workspace.write("reviewers/g1.json", &reviewer("g1", json!([bad])));
    let source_before = fs::read(&path).unwrap();
    let output = workspace.path("consolidated.json");
    let original = b"existing consolidated bytes";
    fs::write(&output, original).unwrap();

    let candidates = workspace.write("candidates.json", &json!({"schemaVersion":1,"clusters":[]}));
    let plan = workspace.write("plan.json", &json!({"schemaVersion":2,"outcomes":[]}));
    let error = findings::consolidate(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(&error, &["g1.json", "'g1-2'", "'description'", "U+001B"]);
    assert_eq!(fs::read(&path).unwrap(), source_before);
    assert_eq!(fs::read(&output).unwrap(), original);

    let report = findings::validate_artifacts(&path, &[], &FixedClock).unwrap();
    assert_eq!(report["isValid"], false);
    let diagnostics = report["errors"].to_string();
    for detail in ["g1.json", "'g1-2'", "'description'", "U+001B"] {
        assert!(diagnostics.contains(detail), "{diagnostics}");
    }

    bad["description"] = json!("Details");
    bad.as_object_mut().unwrap().remove("id");
    let error = findings::validate_artifact(&reviewer("g1", json!([bad]))).unwrap_err();
    assert_invalid(&error, &["missing or invalid identifier", "'id'"]);
}

/// Malformed artifact diagnostics identify both the input and the parsing failure.
#[test]
fn malformed_artifact_identifies_json_failure() {
    let workspace = Workspace::new("json-cause");
    let path = workspace.path("broken.json");
    fs::write(&path, b"{").unwrap();
    let error = findings::read_artifact(&path, &FixedClock).unwrap_err();
    assert_invalid(&error, &["broken.json", "Invalid JSON"]);
}

/// Preparation propagates the supplied validator's classification and cause.
#[test]
fn overview_validation_retains_injected_error() {
    let workspace = Workspace::new("overview-cause");
    let path = workspace.path("overview.md");
    fs::write(&path, "# Content overview\n").unwrap();
    let validator = |_: &str| {
        Err(ss_ai_runtime::caused_by(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Invalid structure",
            std::io::Error::other("validator cause"),
        )
        .into())
    };
    let error = overview_validation::validate(&path, None, &validator, &FixedClock).unwrap_err();
    assert_invalid(&error, &["Invalid structure", "validator cause"]);
    assert!(error.find_source::<std::io::Error>().is_some());
}

/// Merge diagnostics identify unknown sources and each kind of uncovered location.
#[test]
fn merge_diagnostics_identify_unknown_sources_and_lost_locations() {
    let workspace = Workspace::new("merge");
    let first = finding(
        "g1-1",
        json!({"kind":"line","path":"src/retry.rs","startLine":42}),
    );
    workspace.write("reviewers/g1.json", &reviewer("g1", json!([first])));
    let mut second = finding(
        "g2-1",
        json!({"kind":"line","path":"src/backoff.rs","startLine":8}),
    );
    let second_path = workspace.write("reviewers/g2.json", &reviewer("g2", json!([second])));
    workspace.write(
        "merged.json",
        &json!({"title":"Merged","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"line","path":"src/retry.rs","startLine":42}}),
    );
    let plan = workspace.write(
        "plan.json",
        &json!({"schemaVersion":2,"outcomes":[
            {"decision":"merge","clusterIndices":[0],
                "sourceFindingIds":["g1-1","g9-4"],"findingPath":"merged.json"}]}),
    );
    let candidates = workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g1-1","g2-1"]}
        ]}),
    );
    let output = workspace.path("consolidated.json");
    let original = b"existing consolidated bytes";
    fs::write(&output, original).unwrap();
    let error = findings::consolidate(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(&error, &["'g9-4'"]);
    assert_eq!(fs::read(&output).unwrap(), original);

    workspace.write(
        "plan.json",
        &json!({"schemaVersion":2,"outcomes":[
            {"decision":"merge","clusterIndices":[0],
                "sourceFindingIds":["g1-1","g2-1"],"findingPath":"merged.json"}]}),
    );
    for (anchor, location, side) in [
        (
            json!({"kind":"line","path":"src/backoff.rs","startLine":8}),
            "src/backoff.rs:8",
            "right",
        ),
        (
            json!({"kind":"line","path":"src/backoff.rs","startLine":8,"endLine":10,"side":"left"}),
            "src/backoff.rs:8-10",
            "left",
        ),
        (
            json!({"kind":"file","path":"src/backoff.rs"}),
            "src/backoff.rs",
            "",
        ),
    ] {
        second["anchor"] = anchor;
        workspace.write("reviewers/g2.json", &reviewer("g2", json!([second])));
        let source_before = fs::read(&second_path).unwrap();
        let error = findings::consolidate(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &output,
            &FixedClock,
        )
        .unwrap_err();
        assert_invalid(&error, &[location, "'g2-1'", side]);
        assert_eq!(fs::read(&second_path).unwrap(), source_before);
        assert_eq!(fs::read(&output).unwrap(), original);
    }

    second["anchor"] = json!({"kind":"line","path":"src/retry.rs","startLine":42});
    second["impactedLocations"] = json!([{"path":"src/backoff.rs","startLine":8}]);
    workspace.write("reviewers/g2.json", &reviewer("g2", json!([second])));
    let source_before = fs::read(&second_path).unwrap();
    let error = findings::consolidate(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(&error, &["src/backoff.rs:8", "'g2-1'"]);
    assert_eq!(fs::read(&second_path).unwrap(), source_before);
    assert_eq!(fs::read(&output).unwrap(), original);
}

/// Complete adjudication supports overlapping reconciliation and split decisions.
#[test]
fn complete_merge_adjudication_reports_all_outcomes() {
    let workspace = Workspace::new("complete-outcomes");
    let first = ["g1-1", "g1-2", "g1-3", "g1-4", "g1-5"]
        .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    let second = ["g2-1", "g2-2", "g2-3", "g2-4"]
        .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    workspace.write("reviewers/g1.json", &reviewer("g1", json!(first)));
    workspace.write("reviewers/g2.json", &reviewer("g2", json!(second)));
    workspace.write(
        "merged-a.json",
        &json!({"title":"Merged A","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/shared.rs"}}),
    );
    workspace.write(
        "merged-b.json",
        &json!({"title":"Merged B","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/shared.rs"}}),
    );
    workspace.write(
        "merged-c.json",
        &json!({"title":"Merged C","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/shared.rs"}}),
    );
    let candidates = workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g1-1","g2-1"]},
            {"findingIds":["g2-1","g1-2"]},
            {"findingIds":["g1-3","g2-2","g1-4","g2-3"]},
            {"findingIds":["g1-5","g2-4"]}
        ]}),
    );
    let plan = workspace.write(
        "plan.json",
        &json!({"schemaVersion":2,"outcomes":[
            {"decision":"merge","clusterIndices":[0,1],
                "sourceFindingIds":["g1-1","g2-1","g1-2"],
                "findingPath":"merged-a.json"},
            {"decision":"merge","clusterIndices":[2],
                "sourceFindingIds":["g1-3","g2-2"],
                "findingPath":"merged-b.json"},
            {"decision":"merge","clusterIndices":[2],
                "sourceFindingIds":["g1-4","g2-3"],
                "findingPath":"merged-c.json"},
            {"decision":"keep-separate","clusterIndices":[3],
                "findingIds":["g1-5","g2-4"],
                "reason":"The findings address distinct behavior"}
        ]}),
    );
    let output = workspace.path("consolidated.json");

    let result = findings::consolidate_result(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        &FixedClock,
    )
    .unwrap();

    assert_eq!(result.finding_count, 5);
    assert_eq!(result.merged_count, 3);
    assert_eq!(result.carried_over_count, 2);
    assert_eq!(result.candidate_cluster_count, 4);
    assert_eq!(result.kept_separate_count, 1);
}

/// Incomplete outcomes identify every missing cluster without publishing output.
#[test]
fn incomplete_merge_adjudication_is_actionable_and_non_mutating() {
    let workspace = Workspace::new("incomplete-outcomes");
    let first = ["g1-1", "g1-2", "g1-3"]
        .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    let second = ["g2-1", "g2-2", "g2-3"]
        .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    workspace.write("reviewers/g1.json", &reviewer("g1", json!(first)));
    workspace.write("reviewers/g2.json", &reviewer("g2", json!(second)));
    let candidates = workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g1-1","g2-1"]},
            {"findingIds":["g1-2","g2-2"]},
            {"findingIds":["g1-3","g2-3"]}
        ]}),
    );
    let plan = workspace.write("plan.json", &json!({"schemaVersion":2,"outcomes":[]}));
    let output = workspace.path("consolidated.json");
    let original = b"existing consolidated bytes";

    for (name, expected_missing) in [("none", 3), ("partial", 1)] {
        if name == "partial" {
            fs::write(&output, original).unwrap();
        }
        let outcomes = if name == "none" {
            json!([])
        } else {
            json!([
                {"decision":"keep-separate","clusterIndices":[0],
                    "findingIds":["g1-1","g2-1"],"reason":"Distinct"},
                {"decision":"keep-separate","clusterIndices":[1],
                    "findingIds":["g1-2","g2-2"],"reason":"Distinct"}
            ])
        };
        workspace.write("plan.json", &json!({"schemaVersion":2,"outcomes":outcomes}));
        let error = findings::consolidate(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &output,
            &FixedClock,
        )
        .unwrap_err();
        assert_invalid(
            &error,
            &[
                "Phase 3 merge adjudication is incomplete",
                &format!("{expected_missing} of 3"),
                "Unadjudicated clusters",
                "independent outcome",
                "compatible keep-separate",
                "plan-append --kind mergePlan",
                "--replace-index",
                "bridging multiple existing merges",
                "plan-initialize --kind mergePlan",
                "--plan-path",
                "consolidate-findings",
            ],
        );
        if expected_missing == 1 {
            assert!(error.to_string().contains("[2] (g1-3, g2-3)"));
            assert!(!error.to_string().contains("[0]"));
            assert!(!error.to_string().contains("[1]"));
        } else {
            for detail in ["[0] (g1-1, g2-1)", "[1] (g1-2, g2-2)", "[2] (g1-3, g2-3)"] {
                assert!(error.to_string().contains(detail), "{error}");
            }
        }
        if name == "partial" {
            assert_eq!(fs::read(&output).unwrap(), original);
        } else {
            assert!(!output.exists());
        }
    }
}

/// Invalid candidate or outcome evidence never replaces a consolidation.
#[test]
fn invalid_merge_adjudication_rejects_cross_cluster_and_conflicting_claims() {
    let workspace = Workspace::new("invalid-outcomes");
    let first =
        ["g1-1", "g1-2"].map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    let second =
        ["g2-1", "g2-2"].map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    workspace.write("reviewers/g1.json", &reviewer("g1", json!(first)));
    workspace.write("reviewers/g2.json", &reviewer("g2", json!(second)));
    let candidates = workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g1-1","g2-1"]},
            {"findingIds":["g1-2","g2-2"]}
        ]}),
    );
    workspace.write(
        "merged.json",
        &json!({"title":"Merged","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/shared.rs"}}),
    );
    let output = workspace.path("consolidated.json");
    let original = b"existing output";
    fs::write(&output, original).unwrap();
    let merge = json!({"decision":"merge","clusterIndices":[0],
        "sourceFindingIds":["g1-1","g2-1"],"findingPath":"merged.json"});
    let separate = json!({"decision":"keep-separate","clusterIndices":[0],
        "findingIds":["g1-1","g2-1"],
        "reason":"Distinct"});
    let separate_other = json!({"decision":"keep-separate","clusterIndices":[1],
        "findingIds":["g1-2","g2-2"],
        "reason":"Distinct"});
    let invalid_plans = [
        (
            json!({"schemaVersion":1,"outcomes":[]}),
            "Invalid workflow plan envelope",
        ),
        (
            json!({"schemaVersion":1,"groups":[]}),
            "Invalid workflow plan envelope",
        ),
        (
            json!({"schemaVersion":2,"groups":[]}),
            "Invalid workflow plan envelope",
        ),
        (
            json!({"schemaVersion":2,"outcomes":[separate, separate_other,
                {"decision":"merge","clusterIndices":[9],"sourceFindingIds":["g1-1","g2-1"],
                    "findingPath":"merged.json"}
            ]}),
            "clusterIndex 9 is outside the candidate cluster count 2",
        ),
        (
            json!({"schemaVersion":2,"outcomes":[separate, separate_other, merge]}),
            "Candidate cluster [0] has conflicting outcomes",
        ),
        (
            json!({"schemaVersion":2,"outcomes":[separate, separate, separate_other]}),
            "Candidate cluster [0] has conflicting outcomes",
        ),
        (
            json!({"schemaVersion":2,"outcomes":[
                {"decision":"merge","clusterIndices":[0],
                    "sourceFindingIds":["g1-1","g1-2"],"findingPath":"merged.json"},
                separate_other
            ]}),
            "Merge source 'g1-2' is not in claimed clusterIndices [0]",
        ),
        (
            json!({"schemaVersion":2,"outcomes":[
                {"decision":"merge","clusterIndices":[0,1],
                    "sourceFindingIds":["g1-1","g2-1"],"findingPath":"merged.json"}
            ]}),
            "Candidate cluster [1] contributes 0 source findings",
        ),
    ];
    for (invalid, diagnostic) in invalid_plans {
        let plan = workspace.write("plan.json", &invalid);
        let error = findings::consolidate(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &output,
            &FixedClock,
        )
        .unwrap_err();
        assert_invalid(&error, &[diagnostic]);
        assert_eq!(fs::read(&output).unwrap(), original);
    }

    workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g1-1","missing"]}
        ]}),
    );
    let plan = workspace.write("plan.json", &json!({"schemaVersion":2,"outcomes":[]}));
    let error = findings::consolidate(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(&error, &["cluster [0]", "missing"]);
    assert_eq!(fs::read(&output).unwrap(), original);
}

/// Keep-separate clusters reject merges that consume multiple shared findings.
#[test]
fn overlapping_keep_separate_clusters_reject_multi_finding_merges_in_any_order() {
    let workspace = Workspace::new("overlapping-keep-separate");
    let records = ["g1-1", "g1-2", "g1-3"]
        .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    workspace.write("reviewers/g1.json", &reviewer("g1", json!(records)));
    workspace.write(
        "merged.json",
        &json!({"title":"Merged","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/shared.rs"}}),
    );
    let candidates = workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g1-1","g1-2"]},
            {"findingIds":["g1-1","g1-2","g1-3"]}
        ]}),
    );
    let separate = json!({"decision":"keep-separate","clusterIndices":[0],
        "findingIds":["g1-1","g1-2"],
        "reason":"Distinct"});
    let merge = json!({"decision":"merge","clusterIndices":[1],
        "sourceFindingIds":["g1-1","g1-2","g1-3"],"findingPath":"merged.json"});
    let output = workspace.path("consolidated.json");
    let original = b"existing output";
    fs::write(&output, original).unwrap();

    for outcomes in [json!([separate, merge]), json!([merge, separate])] {
        let plan = workspace.write("plan.json", &json!({"schemaVersion":2,"outcomes":outcomes}));
        let error = findings::consolidate(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &output,
            &FixedClock,
        )
        .unwrap_err();
        assert_invalid(
            &error,
            &["Keep-separate candidate cluster [0]", "g1-1, g1-2"],
        );
        assert_eq!(fs::read(&output).unwrap(), original);
    }
}

/// One shared finding does not combine a keep-separate cluster.
#[test]
fn overlapping_keep_separate_clusters_allow_a_single_shared_merge_member() {
    let workspace = Workspace::new("single-overlap");
    let records = ["g1-1", "g1-2", "g1-3"]
        .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    workspace.write("reviewers/g1.json", &reviewer("g1", json!(records)));
    workspace.write(
        "merged.json",
        &json!({"title":"Merged","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/shared.rs"}}),
    );
    let candidates = workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g1-1","g1-2"]},
            {"findingIds":["g1-2","g1-3"]}
        ]}),
    );
    let plan = workspace.write(
        "plan.json",
        &json!({"schemaVersion":2,"outcomes":[
            {"decision":"keep-separate","clusterIndices":[0],
                "findingIds":["g1-1","g1-2"],"reason":"Distinct"},
            {"decision":"merge","clusterIndices":[1],
                "sourceFindingIds":["g1-2","g1-3"],"findingPath":"merged.json"}
        ]}),
    );
    let output = workspace.path("consolidated.json");

    let result = findings::consolidate_result(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        &FixedClock,
    )
    .unwrap();

    assert_eq!(result.finding_count, 2);
    assert_eq!(result.merged_count, 1);
    assert_eq!(result.carried_over_count, 1);
}

/// Multi-cluster merges require pair support and one connected source graph.
#[test]
fn multi_cluster_merges_reject_single_source_support_and_disconnected_sources() {
    let workspace = Workspace::new("connected-merge-support");
    let records = ["g-1", "g-2", "g-3", "g-4", "g-5", "g-6"]
        .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    workspace.write("reviewers/g.json", &reviewer("g", json!(records)));
    workspace.write(
        "merged.json",
        &json!({"title":"Merged","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/shared.rs"}}),
    );
    let candidates = workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g-1","g-2","g-5"]},
            {"findingIds":["g-3","g-4","g-6"]}
        ]}),
    );
    let output = workspace.path("consolidated.json");
    let original = b"existing output";
    fs::write(&output, original).unwrap();

    for (sources, diagnostic) in [
        (
            json!(["g-1", "g-3"]),
            "Candidate cluster [0] contributes 1 source findings",
        ),
        (
            json!(["g-1", "g-2", "g-3", "g-4"]),
            "unreachable sourceFindingIds: [\"g-3\", \"g-4\"]",
        ),
    ] {
        let plan = workspace.write(
            "plan.json",
            &json!({"schemaVersion":2,"outcomes":[{
                "decision":"merge","clusterIndices":[0,1],
                "sourceFindingIds":sources,"findingPath":"merged.json"
            }]}),
        );
        let error = findings::consolidate(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &output,
            &FixedClock,
        )
        .unwrap_err();
        assert_invalid(&error, &[diagnostic, "source"]);
        assert_eq!(fs::read(&output).unwrap(), original);
    }

    let candidates = workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g-1","g-2","g-3"]},
            {"findingIds":["g-3","g-4"]}
        ]}),
    );
    let plan = workspace.write(
        "plan.json",
        &json!({"schemaVersion":2,"outcomes":[{
            "decision":"merge","clusterIndices":[0,1],
            "sourceFindingIds":["g-1","g-2","g-3"],"findingPath":"merged.json"
        }]}),
    );
    let error = findings::consolidate(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(
        &error,
        &[
            "Candidate cluster [1]",
            "contributes 1 source findings",
            "at least 2 sourceFindingIds",
        ],
    );
    assert_eq!(fs::read(&output).unwrap(), original);
}

/// Overlap connects clusters, while one cluster can support separate outcomes.
#[test]
fn connected_overlapping_and_split_cluster_merges_remain_supported() {
    for (name, clusters, outcomes, finding_count) in [
        (
            "overlap",
            json!([
                {"findingIds":["g-1","g-2"]},
                {"findingIds":["g-2","g-3"]}
            ]),
            json!([{
                "decision":"merge","clusterIndices":[0,1],
                "sourceFindingIds":["g-1","g-2","g-3"],"findingPath":"merged.json"
            }]),
            2,
        ),
        (
            "split",
            json!([{"findingIds":["g-1","g-2","g-3","g-4"]}]),
            json!([
                {"decision":"merge","clusterIndices":[0],
                    "sourceFindingIds":["g-1","g-2"],"findingPath":"merged.json"},
                {"decision":"merge","clusterIndices":[0],
                    "sourceFindingIds":["g-3","g-4"],"findingPath":"merged-two.json"}
            ]),
            2,
        ),
    ] {
        let workspace = Workspace::new(name);
        let records = ["g-1", "g-2", "g-3", "g-4"]
            .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
        workspace.write("reviewers/g.json", &reviewer("g", json!(records)));
        for path in ["merged.json", "merged-two.json"] {
            workspace.write(
                path,
                &json!({"title":"Merged","description":"Details","reasoning":"Why",
                    "consequence":"Impact","recommendedAction":"Fix",
                    "anchor":{"kind":"file","path":"src/shared.rs"}}),
            );
        }
        let candidates = workspace.write(
            "candidates.json",
            &json!({"schemaVersion":1,"clusters":clusters}),
        );
        let plan = workspace.write("plan.json", &json!({"schemaVersion":2,"outcomes":outcomes}));
        let result = findings::consolidate_result(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &workspace.path("consolidated.json"),
            &FixedClock,
        )
        .unwrap();
        assert_eq!(result.finding_count, finding_count);
    }
}

/// Replacing candidate contents cannot transfer an old keep-separate decision.
#[test]
fn keep_separate_outcome_is_bound_to_candidate_finding_ids() {
    let workspace = Workspace::new("keep-separate-binding");
    let records = ["g-1", "g-2", "g-3", "g-4"]
        .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    workspace.write("reviewers/g.json", &reviewer("g", json!(records)));
    let candidates = workspace.write("candidates.json", &json!({"schemaVersion":1,"clusters":[]}));
    let candidate_draft =
        workspace.write("candidate-draft.json", &json!({"findingIds":["g-1","g-2"]}));
    workflow_plan::append(
        workflow_plan::PlanKind::MergeCandidates,
        &candidates,
        &candidate_draft,
        None,
        &FixedClock,
    )
    .unwrap();
    let plan = workspace.write("plan.json", &json!({"schemaVersion":2,"outcomes":[]}));
    let separate_draft = workspace.write(
        "separate-draft.json",
        &json!({"decision":"keep-separate","clusterIndices":[0],
            "findingIds":["g-1","g-2"],"reason":"Distinct"}),
    );
    workflow_plan::append(
        workflow_plan::PlanKind::MergePlan,
        &plan,
        &separate_draft,
        None,
        &FixedClock,
    )
    .unwrap();
    let replacement_draft = workspace.write(
        "replacement-draft.json",
        &json!({"findingIds":["g-3","g-4"]}),
    );
    workflow_plan::append(
        workflow_plan::PlanKind::MergeCandidates,
        &candidates,
        &replacement_draft,
        Some(0),
        &FixedClock,
    )
    .unwrap();
    let output = workspace.path("consolidated.json");
    let original = b"existing output";
    fs::write(&output, original).unwrap();

    let error = findings::consolidate(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(
        &error,
        &[
            "Keep-separate findingIds",
            "clusterIndices [0]",
            "g-1",
            "g-2",
            "g-3",
            "g-4",
        ],
    );
    assert_eq!(fs::read(&output).unwrap(), original);
}

/// A bridge requires a fresh plan, then reconciles every existing merge.
#[test]
fn incomplete_bridge_can_be_reconciled_in_a_fresh_plan() {
    let workspace = Workspace::new("bridge-repair");
    let records = ["g-1", "g-2", "g-3", "g-4"]
        .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    workspace.write("reviewers/g.json", &reviewer("g", json!(records)));
    workspace.write(
        "merged.json",
        &json!({"title":"Merged","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/shared.rs"}}),
    );
    let candidates = workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g-1","g-2"]},
            {"findingIds":["g-3","g-4"]},
            {"findingIds":["g-2","g-3"]}
        ]}),
    );
    let old_plan = workspace.write(
        "plan.json",
        &json!({"schemaVersion":2,"outcomes":[
            {"decision":"merge","clusterIndices":[0],
                "sourceFindingIds":["g-1","g-2"],"findingPath":"merged.json"},
            {"decision":"merge","clusterIndices":[1],
                "sourceFindingIds":["g-3","g-4"],"findingPath":"merged.json"}
        ]}),
    );
    let output = workspace.path("consolidated.json");
    let error = findings::consolidate(
        &workspace.path("reviewers"),
        &candidates,
        &old_plan,
        &output,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(
        &error,
        &[
            "plan-append --kind mergePlan",
            "--replace-index",
            "bridging multiple existing merges",
            "plan-initialize --kind mergePlan",
            "--plan-path",
        ],
    );

    let new_plan = workspace.path("reconciled-plan.json");
    workflow_plan::initialize(workflow_plan::PlanKind::MergePlan, &new_plan, &FixedClock).unwrap();
    let draft = workspace.write(
        "reconciled-draft.json",
        &json!({"decision":"merge","clusterIndices":[0,1,2],
            "sourceFindingIds":["g-1","g-2","g-3","g-4"],
            "findingPath":"merged.json"}),
    );
    workflow_plan::append(
        workflow_plan::PlanKind::MergePlan,
        &new_plan,
        &draft,
        None,
        &FixedClock,
    )
    .unwrap();
    let result = findings::consolidate_result(
        &workspace.path("reviewers"),
        &candidates,
        &new_plan,
        &output,
        &FixedClock,
    )
    .unwrap();
    assert_eq!((result.finding_count, result.merged_count), (1, 1));
}

/// Consolidation holds shared sibling locks on both input plans so an exclusive
/// writer on either plan cannot interleave a mixed-version read.
#[test]
fn consolidation_waits_for_exclusive_plan_locks_without_publishing() {
    let workspace = Workspace::new("plan-locks");
    let first = finding("g-1", json!({"kind":"file","path":"src/a.rs"}));
    workspace.write("reviewers/g.json", &reviewer("g", json!([first])));
    let candidates = workspace.write("candidates.json", &json!({"schemaVersion":1,"clusters":[]}));
    let plan = workspace.write("plan.json", &json!({"schemaVersion":2,"outcomes":[]}));
    let output = workspace.path("consolidated.json");
    let original = b"existing output";
    fs::write(&output, original).unwrap();

    for locked_path in [&candidates, &plan] {
        let _writer_lock =
            ResourceLock::open(locked_path, LockMode::Exclusive, &FixedClock).unwrap();
        let error = findings::consolidate(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &output,
            &FixedClock,
        )
        .unwrap_err();
        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Contention);
        assert_eq!(fs::read(&output).unwrap(), original);
    }
}
