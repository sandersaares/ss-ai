//! Actionable diagnostics for invalid reviewer and merge evidence.

#![allow(
    clippy::indexing_slicing,
    reason = "The test uses fixed JSON fixture shapes"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_workflow::{
    findings,
    source_checkout::{PrepareSourceOptions, SourceCheckoutKind, prepare_source},
    worker_input::{PrepareAdjudicatorAssignmentsOptions, prepare_adjudicator_assignments},
};
use ss_ai_runtime::{Clock, LockMode, NativeProcess, ResourceLock, classification, fail};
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
    json!({"schemaVersion":4,"kind":"reviewer","reviewerId":id,
        "focusArea":"correctness","findings":findings})
}

/// Checks both the structured failure category and the actionable details.
fn assert_invalid(error: &AppError, details: &[&str]) {
    assert_eq!(
        classification(error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    let diagnostic = format!("{error:?}");
    for detail in details {
        assert!(
            diagnostic.contains(detail),
            "diagnostic did not contain {detail:?}: {diagnostic}"
        );
    }
}

/// Resolves the immutable installed skill root from this test crate.
fn skill_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("skills")
        .join("ss-review")
        .canonicalize()
        .unwrap()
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

    let error = findings::build_index_result_with_manifest(
        &workspace.path("reviewers"),
        &output,
        None,
        &FixedClock,
    )
    .unwrap_err();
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
    let plan = workspace.write("plan.json", &json!({"schemaVersion":3,"merges":[]}));
    let error = findings::consolidate_result_with_manifest_and_context(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        None,
        None,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(&error, &["g1.json", "'g1-2'", "'description'", "U+001B"]);
    assert_eq!(fs::read(&path).unwrap(), source_before);
    assert_eq!(fs::read(&output).unwrap(), original);

    let report = findings::validate_artifacts(&path, &[], &FixedClock).unwrap();
    assert_eq!(report["isValid"], false);
    assert!(!report["errors"].as_array().unwrap().is_empty());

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
        &json!({"schemaVersion":3,"merges":[
            {"clusterIndices":[0],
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
    let error = findings::consolidate_result_with_manifest_and_context(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        None,
        None,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(&error, &["'g9-4'"]);
    assert_eq!(fs::read(&output).unwrap(), original);

    workspace.write(
        "plan.json",
        &json!({"schemaVersion":3,"merges":[
            {"clusterIndices":[0],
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
        let error = findings::consolidate_result_with_manifest_and_context(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &output,
            None,
            None,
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
    let error = findings::consolidate_result_with_manifest_and_context(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        None,
        None,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(&error, &["src/backoff.rs:8", "'g2-1'"]);
    assert_eq!(fs::read(&second_path).unwrap(), source_before);
    assert_eq!(fs::read(&output).unwrap(), original);
}

/// Complete adjudication supports connected and split positive merges.
#[test]
fn complete_merge_adjudication_carries_unmerged_findings() {
    let workspace = Workspace::new("complete-merges");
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
            "anchor":{"path":"src/shared.rs"}}),
    );
    workspace.write(
        "merged-b.json",
        &json!({"title":"Merged B","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"path":"src/shared.rs"}}),
    );
    workspace.write(
        "merged-c.json",
        &json!({"title":"Merged C","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"path":"src/shared.rs"}}),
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
        &json!({"schemaVersion":3,"merges":[
            {"clusterIndices":[0,1],
                "sourceFindingIds":["g1-1","g2-1","g1-2"],
                "findingPath":"merged-a.json"},
            {"clusterIndices":[2],
                "sourceFindingIds":["g1-3","g2-2"],
                "findingPath":"merged-b.json"},
            {"clusterIndices":[2],
                "sourceFindingIds":["g1-4","g2-3"],
                "findingPath":"merged-c.json"}
        ]}),
    );
    let output = workspace.path("consolidated.json");

    let result = findings::consolidate_result_with_manifest_and_context(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        None,
        None,
        &FixedClock,
    )
    .unwrap();

    assert_eq!(result.finding_count, 5);
    assert_eq!(result.merged_count, 3);
    assert_eq!(result.carried_over_count, 2);
    assert_eq!(result.candidate_cluster_count, 4);
}

/// An explicit empty merge plan carries every reviewer finding.
#[test]
fn empty_merge_plan_carries_all_findings() {
    let workspace = Workspace::new("empty-merges");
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
    let plan = workspace.write("plan.json", &json!({"schemaVersion":3,"merges":[]}));
    let output = workspace.path("consolidated.json");
    let result = findings::consolidate_result_with_manifest_and_context(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        None,
        None,
        &FixedClock,
    )
    .unwrap();
    assert_eq!(result.finding_count, 6);
    assert_eq!(result.merged_count, 0);
    assert_eq!(result.carried_over_count, 6);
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
            "anchor":{"path":"src/shared.rs"}}),
    );
    let output = workspace.path("consolidated.json");
    let original = b"existing output";
    fs::write(&output, original).unwrap();
    let merge = json!({"clusterIndices":[0],
        "sourceFindingIds":["g1-1","g2-1"],"findingPath":"merged.json"});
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
            json!({"schemaVersion":3,"merges":[
                {"clusterIndices":[9],"sourceFindingIds":["g1-1","g2-1"],
                    "findingPath":"merged.json"}
            ]}),
            "clusterIndex 9 is outside the candidate cluster count 2",
        ),
        (
            json!({"schemaVersion":3,"merges":[merge.clone(), merge]}),
            "overlap on finding IDs: g1-1, g2-1",
        ),
        (
            json!({"schemaVersion":3,"merges":[
                {"clusterIndices":[0],
                    "sourceFindingIds":["g1-1","g1-2"],"findingPath":"merged.json"},
            ]}),
            "Merge source 'g1-2' is not in claimed clusterIndices [0]",
        ),
        (
            json!({"schemaVersion":3,"merges":[
                {"clusterIndices":[0,1],
                    "sourceFindingIds":["g1-1","g2-1"],"findingPath":"merged.json"}
            ]}),
            "Candidate cluster [1] contributes 0 source findings",
        ),
    ];
    for (invalid, diagnostic) in invalid_plans {
        let plan = workspace.write("plan.json", &invalid);
        let error = findings::consolidate_result_with_manifest_and_context(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &output,
            None,
            None,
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
    let plan = workspace.write("plan.json", &json!({"schemaVersion":3,"merges":[]}));
    let error = findings::consolidate_result_with_manifest_and_context(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        None,
        None,
        &FixedClock,
    )
    .unwrap_err();
    assert_invalid(&error, &["cluster [0]", "missing"]);
    assert_eq!(fs::read(&output).unwrap(), original);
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
            "anchor":{"path":"src/shared.rs"}}),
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
            &json!({"schemaVersion":3,"merges":[{
                "clusterIndices":[0,1],
                "sourceFindingIds":sources,"findingPath":"merged.json"
            }]}),
        );
        let error = findings::consolidate_result_with_manifest_and_context(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &output,
            None,
            None,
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
        &json!({"schemaVersion":3,"merges":[{
            "clusterIndices":[0,1],
            "sourceFindingIds":["g-1","g-2","g-3"],"findingPath":"merged.json"
        }]}),
    );
    let error = findings::consolidate_result_with_manifest_and_context(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        None,
        None,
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
                "clusterIndices":[0,1],
                "sourceFindingIds":["g-1","g-2","g-3"],"findingPath":"merged.json"
            }]),
            2,
        ),
        (
            "split",
            json!([{"findingIds":["g-1","g-2","g-3","g-4"]}]),
            json!([
                {"clusterIndices":[0],
                    "sourceFindingIds":["g-1","g-2"],"findingPath":"merged.json"},
                {"clusterIndices":[0],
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
                    "anchor":{"path":"src/shared.rs"}}),
            );
        }
        let candidates = workspace.write(
            "candidates.json",
            &json!({"schemaVersion":1,"clusters":clusters}),
        );
        let plan = workspace.write("plan.json", &json!({"schemaVersion":3,"merges":outcomes}));
        let result = findings::consolidate_result_with_manifest_and_context(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &workspace.path("consolidated.json"),
            None,
            None,
            &FixedClock,
        )
        .unwrap();
        assert_eq!(result.finding_count, finding_count);
    }
}

/// Overlapping split-component merges fail with the exact conflicting IDs.
#[test]
fn overlapping_split_component_merges_name_exact_conflicts() {
    let workspace = Workspace::new("bridge-repair");
    let records = ["g-1", "g-2", "g-3", "g-4"]
        .map(|id| finding(id, json!({"kind":"file","path":"src/shared.rs"})));
    workspace.write("reviewers/g.json", &reviewer("g", json!(records)));
    workspace.write(
        "merged.json",
        &json!({"title":"Merged","description":"Details","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"path":"src/shared.rs"}}),
    );
    let candidates = workspace.write(
        "candidates.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g-1","g-2"]},
            {"findingIds":["g-3","g-4"]},
            {"findingIds":["g-2","g-3"]}
        ]}),
    );
    let plan = workspace.write(
        "plan.json",
        &json!({"schemaVersion":3,"merges":[
            {"clusterIndices":[0,2],
                "sourceFindingIds":["g-1","g-2","g-3"],"findingPath":"merged.json"},
            {"clusterIndices":[1,2],
                "sourceFindingIds":["g-2","g-3","g-4"],"findingPath":"merged.json"}
        ]}),
    );
    let output = workspace.path("consolidated.json");
    let error = findings::consolidate_result_with_manifest_and_context(
        &workspace.path("reviewers"),
        &candidates,
        &plan,
        &output,
        None,
        None,
        &FixedClock,
    )
    .unwrap_err();
    let diagnostic = format!("{error:?}");
    assert!(
        diagnostic
            .lines()
            .next()
            .unwrap_or_default()
            .ends_with("finding IDs: g-2, g-3"),
        "diagnostic did not name exactly the conflicts: {diagnostic}"
    );
}

/// Real split assignments reject conflicts and accept one bounded coordinator resolution.
#[test]
fn split_assignments_support_one_conflict_only_resolution() {
    let workspace = Workspace::new("split-assignment-resolution");
    let session = workspace.path("session");
    let source = workspace.path("source");
    let reviewers = workspace.path("real-reviewers");
    fs::create_dir_all(&session).unwrap();
    fs::create_dir_all(source.join("src")).unwrap();
    fs::create_dir_all(&reviewers).unwrap();
    fs::write(source.join("src/lib.rs"), "pub fn retry() {}\n").unwrap();
    let source_record = prepare_source(
        &PrepareSourceOptions {
            session_state: &session,
            worktree_root_override: None,
            kind: SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(&source),
            pinned_commit: None,
            base_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(&session),
        &FixedClock,
    )
    .unwrap();
    let scope = session.join("scope.md");
    fs::write(&scope, "# Scope\n\nReview the source.\n").unwrap();
    let records = [
        "g-0", "g-1", "g-2", "g-3", "g-4", "g-5", "g-6", "u-0", "u-1", "u-3", "u-4", "u-5",
    ]
    .map(|id| finding(id, json!({"kind":"file","path":"src/lib.rs"})));
    workspace.write(
        "real-reviewers/reviewer.json",
        &reviewer("reviewer-1", json!(records)),
    );
    let candidates = workspace.write(
        "candidates-split.json",
        &json!({"schemaVersion":1,"clusters":[
            {"findingIds":["g-0","g-1","u-0"]},
            {"findingIds":["g-1","g-2","u-1"]},
            {"findingIds":["g-2","g-3"]},
            {"findingIds":["g-3","g-4","u-3"]},
            {"findingIds":["g-4","g-5","u-4"]},
            {"findingIds":["g-5","g-6","u-5"]},
            {"findingIds":["g-6","u-0"]}
        ]}),
    );
    findings::build_index_result_with_manifest(
        &reviewers,
        &workspace.path("finding-index.json"),
        None,
        &FixedClock,
    )
    .unwrap();
    let prepared = prepare_adjudicator_assignments(
        &PrepareAdjudicatorAssignmentsOptions {
            candidates_path: &candidates,
            reviewer_directory: &reviewers,
            session_state: &session,
            scope_path: Some(&scope),
            output_directory: &session.join("adjudication"),
            skill_root: &skill_root(),
            executable: &std::env::current_exe().unwrap(),
            manifest_path: None,
            context_path: None,
            cluster_indices: &[],
            repository_instructions: Some(false),
            include_pre_existing: Some(false),
            max_bytes: 65536,
            expected_commit: None,
            expected_generation: Some(source_record.generation),
        },
        &FixedClock,
    )
    .unwrap();
    let assignments = prepared["prepared"].as_array().unwrap();
    assert_eq!(assignments.len(), 7);
    assert!(
        assignments
            .iter()
            .all(|assignment| assignment["oversizedComponent"] == true)
    );
    let draft_paths = assignments
        .iter()
        .map(|assignment| PathBuf::from(assignment["outcomeDraftPath"].as_str().unwrap()))
        .collect::<Vec<_>>();
    let first_merge = session.join("merged-first.json");
    let second_merge = session.join("merged-second.json");
    let third_merge = session.join("merged-third.json");
    let fourth_merge = session.join("merged-fourth.json");
    let first_resolution = session.join("merged-resolution-first.json");
    let second_resolution = session.join("merged-resolution-second.json");
    for path in [
        &first_merge,
        &second_merge,
        &third_merge,
        &fourth_merge,
        &first_resolution,
        &second_resolution,
    ] {
        fs::write(
            path,
            serde_json::to_vec(&json!({
                "title":"Merged",
                "description":"Details",
                "reasoning":"Why",
                "consequence":"Impact",
                "recommendedAction":"Fix",
                "anchor":{"path":"src/lib.rs"}
            }))
            .unwrap(),
        )
        .unwrap();
    }
    for (index, draft_path) in draft_paths.iter().enumerate() {
        let merges = match index {
            0 => json!([{
                "clusterIndices":[0],
                "sourceFindingIds":["g-0","g-1"],
                "findingPath":first_merge
            }]),
            1 => json!([{
                "clusterIndices":[1],
                "sourceFindingIds":["g-1","g-2"],
                "findingPath":second_merge
            }]),
            3 => json!([{
                "clusterIndices":[3],
                "sourceFindingIds":["g-3","g-4"],
                "findingPath":third_merge
            }]),
            4 => json!([{
                "clusterIndices":[4],
                "sourceFindingIds":["g-4","g-5"],
                "findingPath":fourth_merge
            }]),
            _ => json!([]),
        };
        fs::write(
            draft_path,
            serde_json::to_vec(&json!({"merges":merges})).unwrap(),
        )
        .unwrap();
    }
    let plan = workspace.write("split-plan.json", &json!({"schemaVersion":3,"merges":[]}));
    let error = findings::ingest_adjudicator_drafts(&candidates, &plan, &draft_paths, &FixedClock)
        .unwrap_err();
    let diagnostic = format!("{error:?}");
    assert!(
        diagnostic
            .lines()
            .next()
            .unwrap_or_default()
            .ends_with("finding IDs: g-1, g-4"),
        "diagnostic did not name exactly the conflicts: {diagnostic}"
    );

    let first_resolution_path = draft_paths
        .first()
        .unwrap()
        .parent()
        .unwrap()
        .join("resolution-first.json");
    let second_resolution_path = draft_paths
        .get(3)
        .unwrap()
        .parent()
        .unwrap()
        .join("resolution-second.json");
    fs::write(
        &first_resolution_path,
        serde_json::to_vec(&json!({"merges":[{
            "clusterIndices":[0,1],
            "sourceFindingIds":["g-0","g-1","g-2"],
            "findingPath":first_resolution
        }]}))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &second_resolution_path,
        serde_json::to_vec(&json!({"merges":[{
            "clusterIndices":[3,4],
            "sourceFindingIds":["g-3","g-4","g-5"],
            "findingPath":second_resolution
        }]}))
        .unwrap(),
    )
    .unwrap();
    let mut resolution_paths = draft_paths;
    resolution_paths.extend([first_resolution_path, second_resolution_path]);
    let result = findings::consolidate_result_from_adjudicator_drafts(
        &reviewers,
        &candidates,
        &plan,
        &resolution_paths,
        &workspace.path("split-consolidated.json"),
        None,
        None,
        &FixedClock,
    )
    .unwrap();
    assert_eq!(result.finding_count, 8);
    assert_eq!(result.merged_count, 2);
    assert_eq!(result.carried_over_count, 6);
}

/// Consolidation holds shared sibling locks on both input plans so an exclusive
/// writer on either plan cannot interleave a mixed-version read.
#[test]
fn consolidation_waits_for_exclusive_plan_locks_without_publishing() {
    let workspace = Workspace::new("plan-locks");
    let first = finding("g-1", json!({"kind":"file","path":"src/a.rs"}));
    workspace.write("reviewers/g.json", &reviewer("g", json!([first])));
    let candidates = workspace.write("candidates.json", &json!({"schemaVersion":1,"clusters":[]}));
    let plan = workspace.write("plan.json", &json!({"schemaVersion":3,"merges":[]}));
    let output = workspace.path("consolidated.json");
    let original = b"existing output";
    fs::write(&output, original).unwrap();

    for locked_path in [&candidates, &plan] {
        let _writer_lock =
            ResourceLock::open(locked_path, LockMode::Exclusive, &FixedClock).unwrap();
        let error = findings::consolidate_result_with_manifest_and_context(
            &workspace.path("reviewers"),
            &candidates,
            &plan,
            &output,
            None,
            None,
            &FixedClock,
        )
        .unwrap_err();
        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Contention);
        assert_eq!(fs::read(&output).unwrap(), original);
    }
}
