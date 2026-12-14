//! Exercises authored provenance refusals through the native command boundary.

#![allow(
    clippy::indexing_slicing,
    reason = "The test uses fixed JSON fixtures and checks their documented fields"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::{Builder, TempDir};

/// Keeps the independent native command fixture in an OS-managed temporary directory.
struct Workspace(TempDir);

impl Workspace {
    fn new() -> Self {
        Self(
            Builder::new()
                .prefix("finding-provenance-")
                .tempdir()
                .unwrap(),
        )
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

/// Invokes the public workflow command without shell interpolation.
fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .arg("workflow")
        .args(args)
        .output()
        .unwrap()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// Tool-owned fields cannot override operation-assigned finding provenance.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
#[cfg_attr(mutants, ignore = "mutated native subprocesses may block")]
fn authored_finding_provenance_fields_identify_source_and_preserve_artifact() {
    let workspace = Workspace::new();
    let artifact = workspace.write(
        "reviewer.json",
        &json!({"schemaVersion":3,"kind":"reviewer","reviewerId":"g1",
            "focusArea":"correctness","findings":[],
            "writeupReceipts":[]}),
    );
    let original = fs::read(&artifact).unwrap();
    let queue = workspace.write(
        "queue.json",
        &json!({
            "schemaVersion":6,"kind":"fileGroups","detectionStatus":"complete",
            "assignedGroupIds":["group"],"items":[],"inProgress":null,
            "completedGroupIds":["group"],"assessments":[],"snapshot":null,
            "failure":null,"batchReceipts":[],"repairWriteupIds":["g1-W1"],
            "pendingWriteups":[{
                "writeupId":"g1-W1","groupId":"group","assessment":"Fixture",
                "status":"pending","findingId":null,
                "originalAssessmentSha256":"A".repeat(64)
            }]
        }),
    );
    let authored = json!({
        "title":"Problem","description":"Details","reasoning":"Why",
        "consequence":"Impact","recommendedAction":"Fix",
        "anchor":{"kind":"file","path":"src/lib.rs"}
    });
    for (field, value) in [
        ("id", json!("manual")),
        ("origin", json!("reviewer")),
        ("schemaVersion", json!(1)),
        ("sourceFindingIds", json!(["source-1"])),
    ] {
        for value in [value, Value::Null] {
            let mut input = authored.clone();
            input[field] = value;
            let path = workspace.write("finding.json", &input);
            let output = run(&[
                "add-finding",
                "--artifact-path",
                text(&artifact),
                "--finding-path",
                text(&path),
                "--origin",
                "synthesis",
                "--source-id",
                "source-1",
                "--queue-path",
                text(&queue),
                "--writeup-id",
                "g1-W1",
            ]);
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{field}: {error}");
            assert!(output.stdout.is_empty());
            assert!(error.starts_with("invalidInput: "), "{error}");
            assert_eq!(fs::read(&artifact).unwrap(), original);
        }
    }

    let input = workspace.write("finding.json", &authored);
    let output = run(&[
        "add-finding",
        "--artifact-path",
        text(&artifact),
        "--finding-path",
        text(&input),
        "--origin",
        "synthesis",
        "--source-id",
        "source-1",
        "--queue-path",
        text(&queue),
        "--writeup-id",
        "g1-W1",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["findingId"], "g1-1");
    let document: Value = serde_json::from_slice(&fs::read(&artifact).unwrap()).unwrap();
    assert_eq!(document["findings"][0]["id"], "g1-1");
    assert_eq!(document["findings"][0]["schemaVersion"], 1);
    assert_eq!(document["findings"][0]["origin"], "synthesis");
    assert_eq!(
        document["findings"][0]["sourceFindingIds"],
        json!(["source-1"])
    );
}
