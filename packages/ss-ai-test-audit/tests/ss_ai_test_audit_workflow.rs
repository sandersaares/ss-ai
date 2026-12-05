//! Exercises one complete local audit from source inventory through final reports.
#![expect(
    clippy::indexing_slicing,
    reason = "The test selects fixed fields from its own generated records."
)]

use std::collections::BTreeSet;
use std::env::{temp_dir, var_os};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, from_slice, from_str, json, to_vec_pretty};
use ss_ai_runtime::{Clock, NativeProcess, Process, ProcessOutput};
use ss_ai_test_audit::{
    advance, compare, initialize, initialize_from_diff, initialize_from_diff_comparison,
    initialize_from_refs, initialize_with_corrections, initialize_with_profile, inspect_evidence,
    next_batch, record_batch, reinitialize, report, report_with_review, review_candidates, search,
    search_many, submit,
};
use tempfile::{Builder, TempDir};

/// Supplies a deterministic initialization time.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        "2026-11-25T01:02:03Z".parse().unwrap()
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Audit workflow tests must not wait")
    }
}

/// Pauses corrected initialization after it owns the destination state lease.
struct GatedNowClock {
    entered: Sender<()>,
    release: Receiver<()>,
}

impl Clock for GatedNowClock {
    fn now(&self) -> Timestamp {
        self.entered.send(()).unwrap();
        self.release.recv().unwrap();
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("The controlled reinitialization must not encounter contention")
    }
}

/// Rejects process use for a deliberately unversioned fixture.
struct NoProcess;

impl Process for NoProcess {
    fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
        panic!("Unversioned test fixtures must not launch processes")
    }
}

/// Supplies deterministic Git identity for a nested-repository-path contract.
struct GitProcess {
    root: String,
}

impl Process for GitProcess {
    fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
        panic!("The test audit must use the isolated Git boundary")
    }

    fn isolated_git(&self, _: &Path, arguments: &[String]) -> io::Result<ProcessOutput> {
        let stdout = if arguments.first().map(String::as_str) == Some("rev-parse")
            && arguments.get(1).map(String::as_str) == Some("--show-toplevel")
        {
            format!("{}\n", self.root).into_bytes()
        } else if arguments.first().map(String::as_str) == Some("rev-parse")
            && arguments.get(1).map(String::as_str) == Some("HEAD")
        {
            b"0123456789abcdef0123456789abcdef01234567\n".to_vec()
        } else {
            panic!("Unexpected Git arguments")
        };
        Ok(ProcessOutput::new(true, stdout, Vec::new()))
    }
}

/// Keeps ordinary fixture roots in an OS-managed temporary directory.
fn fixture_root() -> TempDir {
    Builder::new()
        .prefix("ss-ai-test-audit-workflow-")
        .tempdir()
        .unwrap()
}

/// Uses caller-selected storage only after checking the no-Git precondition.
fn unversioned_fixture_root() -> TempDir {
    let path = var_os("SS_AI_TEST_UNVERSIONED_FIXTURE_ROOT").map_or_else(temp_dir, PathBuf::from);
    let path = fs::canonicalize(path).expect("The unversioned audit fixture root must exist");
    if let Some(marker) = git_ancestor(&path) {
        panic!(
            "Git marker {}; set SS_AI_TEST_UNVERSIONED_FIXTURE_ROOT outside any Git checkout",
            marker.display()
        );
    }
    TempDir::new_in(path).unwrap()
}

/// Detects the Git marker format used by both repositories and worktrees.
fn git_ancestor(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .map(|directory| directory.join(".git"))
        .find(|marker| match fs::symlink_metadata(marker) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => panic!(
                "Cannot inspect Git ancestry at {}: {error}",
                marker.display()
            ),
        })
}

/// Supplies local Git identity for scenarios that do not exercise discovery.
fn initialize_fixture(repository: &Path, state: &Path) -> String {
    fs::create_dir_all(repository.join(".git")).unwrap();
    let process = GitProcess {
        root: repository.to_str().unwrap().to_owned(),
    };
    initialize(repository, &[], state, &process, &FixedClock).unwrap()
}

/// Supplies retained counterexample review for comparison fixtures.
fn retain_semantic_review(state: &Path) {
    let receipt: Value = from_str(&report(state, &FixedClock).unwrap()).unwrap();
    if receipt["nextAction"] == "complete" {
        return;
    }
    let details: Value =
        from_slice(&fs::read(receipt["detailsJsonPath"].as_str().unwrap()).unwrap()).unwrap();
    let assertion_ids = details["consistencyDiagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|diagnostic| diagnostic["kind"] == "counterexampleReviewSample")
        .unwrap()["assertionIds"]
        .as_array()
        .unwrap()
        .clone();
    let state_record: Value =
        from_slice(&fs::read(state.join("audit-state.json")).unwrap()).unwrap();
    let review_path = state.join("semantic-review-input.json");
    fs::write(
        &review_path,
        to_vec_pretty(&json!({
            "schemaVersion": 1,
            "auditId": state_record["auditId"],
            "snapshotSha256": state_record["snapshotSha256"],
            "journalSha256": receipt["judgmentJournalSha256"],
            "reviews": assertion_ids.into_iter().map(|assertion_id| json!({
                "assertionId": assertion_id,
                "counterexample": "A conforming implementation can use different private mechanics.",
                "disposition": "retained"
            })).collect::<Vec<_>>()
        }))
        .unwrap(),
    )
    .unwrap();
    let completed: Value =
        from_str(&report_with_review(state, Some(&review_path), &FixedClock).unwrap()).unwrap();
    assert_eq!(completed["nextAction"], "complete");
}

/// Writes one explicit policy for profile-backed workflow scenarios.
fn contract_profile(root: &Path, name: &str) -> PathBuf {
    let path = root.join(format!("{name}.json"));
    fs::write(
        &path,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": name,
            "interface": "CLI",
            "audience": "command-line users",
            "entryPoints": ["cli"],
            "internalSurfaces": ["src/"],
            "subjectScopes": [{"id": "repository", "pathPrefix": "."}],
            "authorities": [
                {
                    "id": "publicDesign",
                    "pathPrefix": "docs/design.md",
                    "interface": "CLI",
                    "purpose": "behavioralDesign",
                    "documentationScope": "external", "subjectScopeIds": ["repository"],
                    "sourceRoles": ["markdownDocumentation"],
                    "admissible": true,
                    "authority": "maintainer policy for public command behavior",
                    "scope": "CLI observations"
                },
                {
                    "id": "privateSource",
                    "pathPrefix": "src/",
                    "interface": "CLI",
                    "purpose": "behavioralDesign",
                    "documentationScope": "internal", "subjectScopeIds": ["repository"],
                    "sourceRoles": [],
                    "admissible": false,
                    "authority": "private implementation context",
                    "scope": "mechanics only"
                }
            ],
            "unresolved": ["Trait contracts outside the repository require an explicit source."]
        }))
        .unwrap(),
    )
    .unwrap();
    path
}

/// Populates caller-subject records for profile-backed test fixtures.
fn populate_test_perspectives(rows: &mut Value, batch: &Value, perspective: &str) {
    let assertions = batch["assertions"].as_array().unwrap();
    for row in rows.as_array_mut().unwrap() {
        let assertion_id = row["assertionId"].as_str().unwrap();
        let assertion = assertions
            .iter()
            .find(|assertion| assertion["id"] == assertion_id)
            .unwrap();
        let mut caller_ids = assertion["callingTestIds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        if let Some(test_id) = assertion["containingTestId"].as_str() {
            caller_ids.insert(test_id.to_owned());
        }
        caller_ids.extend(
            row["callingTestIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        row["testPerspectives"] = json!(
            caller_ids
                .into_iter()
                .map(|test_id| json!({
                    "testId": test_id,
                    "subjectScopeId": "repository",
                    "perspective": perspective
                }))
                .collect::<Vec<_>>()
        );
    }
}

/// Exports a batch and loads the exact machine and assertion records.
fn export_batch_records(state: &Path, count: usize) -> (Value, Value) {
    let receipt: Value =
        from_str(&next_batch(state, &state.join("batch.json"), count, &FixedClock).unwrap())
            .unwrap();
    let batch: Value =
        from_slice(&fs::read(receipt["batchPath"].as_str().unwrap()).unwrap()).unwrap();
    (receipt, batch)
}

/// Writes compact rows bound to one exact exported batch receipt.
fn write_receipt_submission(state: &Path, receipt: &Value, rows: &Value) -> PathBuf {
    let submission = state.join("submission.json");
    fs::write(
        &submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": receipt["batchFingerprint"],
            "rows": rows
        }))
        .unwrap(),
    )
    .unwrap();
    submission
}

/// Populates a selected root with matching repository and state directories.
fn fixture(root: TempDir) -> (TempDir, PathBuf, PathBuf) {
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        r#"//! Example crate.

/// Returns whether the operation is ready.
///
/// ```
/// assert!(ready());
/// ```
pub fn ready() -> bool {
    true
}

#[cfg(test)]
fn shared(value: usize) {
    assert_eq!(value, 2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documented() {
        assert!(ready());
    }

    #[test]
    fn shared_check() {
        shared(2);
    }

    #[test]
    #[should_panic]
    fn panic_expected() {
        panic!("expected");
    }

    #[test]
    fn smoke() {
        let _ = Some(1).unwrap();
        let _ = ready();
    }
}
"#,
    )
    .unwrap();
    (root, repository, state)
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn base_inference_uses_custom_refspecs_and_ignores_same_name_mirror_ancestors() {
    let (root, repository) = local_branch_fixture();
    let process = NativeProcess::new(&repository);
    git(&repository, &["remote", "add", "origin", "."]);
    git(
        &repository,
        &[
            "config",
            "--replace-all",
            "remote.origin.fetch",
            "+refs/heads/*:refs/custom/*",
        ],
    );
    git(&repository, &["update-ref", "refs/custom/main", "main"]);
    git(
        &repository,
        &["update-ref", "refs/remotes/origin/feature", "main"],
    );
    let mirror_state = root.path().join("mirror-state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        None,
        "feature",
        "merge-base",
        &mirror_state,
        &process,
        &FixedClock,
    )
    .unwrap();
    let mirror: Value =
        from_slice(&fs::read(mirror_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(mirror["selection"]["baseRef"], "refs/heads/main");

    git(&repository, &["config", "branch.feature.remote", "origin"]);
    git(
        &repository,
        &["update-ref", "refs/custom/feature", "feature"],
    );
    git(
        &repository,
        &["config", "branch.feature.merge", "refs/heads/feature"],
    );
    let configured_mirror_state = root.path().join("configured-mirror-state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        None,
        "feature",
        "merge-base",
        &configured_mirror_state,
        &process,
        &FixedClock,
    )
    .unwrap();
    let configured_mirror: Value =
        from_slice(&fs::read(configured_mirror_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(configured_mirror["selection"]["baseRef"], "refs/heads/main");

    git(
        &repository,
        &["config", "branch.feature.merge", "refs/heads/main"],
    );
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        None,
        "feature",
        "merge-base",
        &state,
        &process,
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["selection"]["baseRef"], "refs/custom/main");
}

/// Creates two exact Git trees for pinned-diff behavior tests.
fn git_fixture(
    old_files: &[(&str, &str)],
    head_files: &[(&str, &str)],
) -> (TempDir, PathBuf, String, String) {
    let root = fixture_root();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "--quiet"]);
    git(&repository, &["branch", "-M", "main"]);
    git(&repository, &["config", "user.name", "Fixture"]);
    git(
        &repository,
        &["config", "user.email", "fixture@example.invalid"],
    );
    write_fixture_files(&repository, old_files);
    git(&repository, &["add", "--all"]);
    git(&repository, &["commit", "--quiet", "-m", "old"]);
    let old = git_output(&repository, &["rev-parse", "HEAD"]);
    for (path, _) in old_files {
        if !head_files.iter().any(|(head_path, _)| head_path == path) {
            fs::remove_file(repository.join(path)).unwrap();
        }
    }
    write_fixture_files(&repository, head_files);
    git(&repository, &["add", "--all"]);
    git(&repository, &["commit", "--quiet", "-m", "head"]);
    let head = git_output(&repository, &["rev-parse", "HEAD"]);
    (root, repository, old, head)
}

/// Creates an integration branch and a feature branch in a repository without remotes.
fn local_branch_fixture() -> (TempDir, PathBuf) {
    let root = fixture_root();
    let repository = root.path().join("repository");
    fs::create_dir_all(&repository).unwrap();
    git(&repository, &["init", "--quiet"]);
    git(&repository, &["branch", "-M", "main"]);
    git(&repository, &["config", "user.name", "Fixture"]);
    git(
        &repository,
        &["config", "user.email", "fixture@example.invalid"],
    );
    write_fixture_files(
        &repository,
        &[(
            "tests/cases.rs",
            "#[test]\nfn changed() {\n    assert!(true);\n}\n",
        )],
    );
    git(&repository, &["add", "--all"]);
    git(&repository, &["commit", "--quiet", "-m", "base"]);
    git(&repository, &["checkout", "--quiet", "-b", "feature"]);
    fs::write(
        repository.join("tests/cases.rs"),
        "#[test]\nfn changed() {\n    let prepared = true;\n    assert!(prepared);\n}\n",
    )
    .unwrap();
    git(&repository, &["add", "--all"]);
    git(&repository, &["commit", "--quiet", "-m", "feature"]);
    git(&repository, &["checkout", "--quiet", "main"]);
    (root, repository)
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn local_branch_without_remote_infers_its_only_ancestor_base() {
    let (root, repository) = local_branch_fixture();
    assert_eq!(
        git_output(&repository, &["remote"]).trim(),
        "",
        "the fixture must prove that local refs need no remote"
    );
    let state = root.path().join("state");
    let receipt: Value = from_str(
        &initialize_from_refs(
            &repository,
            &[],
            None,
            None,
            None,
            "feature",
            "merge-base",
            &state,
            &NativeProcess::new(&repository),
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(receipt["selection"]["headRef"], "feature");
    assert_eq!(
        receipt["selection"]["baseRef"], "refs/heads/main",
        "the sole ancestor branch is reliable integration context"
    );
    assert_eq!(receipt["selection"]["comparison"], "merge-base");
    assert_eq!(receipt["testCount"], 1);
    assert_eq!(receipt["assertionCount"], 1);
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn explicit_ref_comparison_supports_direct_and_merge_base_ranges() {
    let (root, repository) = local_branch_fixture();
    git(&repository, &["branch", "neighbor-base", "feature^"]);
    git(&repository, &["checkout", "--quiet", "main"]);
    fs::write(
        repository.join("tests/neighbor.rs"),
        "#[test]\nfn neighbor() { assert!(true); }\n",
    )
    .unwrap();
    git(&repository, &["add", "--all"]);
    git(&repository, &["commit", "--quiet", "-m", "advance main"]);

    let exact_without_base = initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        None,
        "feature",
        "exact",
        &root.path().join("exact-without-base"),
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        exact_without_base
            .to_string()
            .contains("requires an explicit --base-ref")
    );

    for (name, comparison, expected) in [("direct", "exact", 2), ("merged", "merge-base", 1)] {
        let state = root.path().join(name);
        initialize_from_refs(
            &repository,
            &[],
            None,
            None,
            Some("main"),
            "feature",
            comparison,
            &state,
            &NativeProcess::new(&repository),
            &FixedClock,
        )
        .unwrap();
        let inventory: Value =
            from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
        assert_eq!(inventory["selection"]["comparison"], comparison);
        assert_eq!(
            inventory["selection"]["deletedTests"]
                .as_array()
                .unwrap()
                .len()
                + inventory["tests"].as_array().unwrap().len(),
            expected,
            "exact compares current base content while merge-base excludes unrelated base advancement"
        );
    }

    let exact_commit_state = root.path().join("exact-commits");
    initialize_from_diff_comparison(
        &repository,
        &[],
        None,
        None,
        &git_output(&repository, &["rev-parse", "main"]),
        &git_output(&repository, &["rev-parse", "feature"]),
        "merge-base",
        &exact_commit_state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let exact_commit_inventory: Value =
        from_slice(&fs::read(exact_commit_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(
        exact_commit_inventory["selection"]["comparison"],
        "merge-base"
    );
    assert_eq!(exact_commit_inventory["tests"].as_array().unwrap().len(), 1);
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn stacked_branch_inference_requires_an_explicit_base_but_accepts_configured_base() {
    let (root, repository) = local_branch_fixture();
    git(
        &repository,
        &["checkout", "--quiet", "-b", "stacked", "feature"],
    );
    fs::write(
        repository.join("tests/stacked.rs"),
        "#[test]\nfn stacked() { assert!(true); }\n",
    )
    .unwrap();
    git(&repository, &["add", "--all"]);
    git(&repository, &["commit", "--quiet", "-m", "stack"]);
    git(
        &repository,
        &["update-ref", "refs/remotes/origin/stacked", "stacked"],
    );
    let process = NativeProcess::new(&repository);
    let ambiguous = initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        None,
        "stacked",
        "merge-base",
        &root.path().join("ambiguous"),
        &process,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        ambiguous
            .to_string()
            .contains("Supply --base-ref explicitly")
    );
    assert!(ambiguous.to_string().contains("refs/heads/main"));
    assert!(ambiguous.to_string().contains("refs/heads/feature"));
    assert!(ambiguous.to_string().contains("same-name remote-tracking"));

    git(&repository, &["config", "branch.stacked.remote", "."]);
    git(
        &repository,
        &["config", "branch.stacked.merge", "refs/heads/feature"],
    );
    let state = root.path().join("configured");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        None,
        "stacked",
        "merge-base",
        &state,
        &process,
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["selection"]["baseRef"], "refs/heads/feature");
}

/// Runs a real Git setup command in one isolated fixture.
fn git(repository: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Returns trimmed successful Git command output for exact revision assertions.
fn git_output(repository: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn pinned_scopes_normalize_roots_and_preserve_exclusion_parity() {
    let old_target = "#[test]\nfn excluded() {\n    assert!(true);\n    assert_eq!(1, 1);\n}\n";
    let head_target = "#[test]\nfn excluded() {\n    assert!(true);\n}\n";
    let old_bin = "#[test]\nfn bin_source() {\n    assert!(true);\n}\n";
    let head_bin =
        "#[test]\nfn bin_source() {\n    let prepared = true;\n    assert!(prepared);\n}\n";
    let (root, repository, base, head) = git_fixture(
        &[
            ("target/cases.rs", old_target),
            ("src/bin/cases.rs", old_bin),
            ("src/Fixture.csproj", "<Project />\n"),
            (
                "Cargo.toml",
                "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
            ),
        ],
        &[
            ("target/cases.rs", head_target),
            ("src/bin/cases.rs", head_bin),
            ("src/Fixture.csproj", "<Project />\n"),
            (
                "Cargo.toml",
                "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
            ),
        ],
    );
    let process = NativeProcess::new(&repository);
    let root_state = root.path().join("root-state");
    initialize_from_refs(
        &repository,
        std::slice::from_ref(&repository),
        None,
        None,
        Some(&base),
        &head,
        "exact",
        &root_state,
        &process,
        &FixedClock,
    )
    .unwrap();
    let inventory: Value =
        from_slice(&fs::read(root_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["scopePaths"], json!(["."]));
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["tests"][0]["name"], "bin_source");
    assert!(
        !inventory["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file["path"] == "target/cases.rs"),
        "normal root traversal must not override the target exclusion"
    );
    assert!(
        !inventory["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["path"]
                .as_str()
                .is_some_and(|path| path.starts_with("target/")))
    );

    let dot_state = root.path().join("dot-state");
    initialize_from_refs(
        &repository,
        &[PathBuf::from(".")],
        None,
        None,
        Some(&base),
        &head,
        "exact",
        &dot_state,
        &process,
        &FixedClock,
    )
    .unwrap();
    let dot: Value = from_slice(&fs::read(dot_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(dot["scopePaths"], inventory["scopePaths"]);
    assert_eq!(dot["contentSha256"], inventory["contentSha256"]);

    let selected_state = root.path().join("selected-state");
    initialize_from_refs(
        &repository,
        &[PathBuf::from("target")],
        None,
        None,
        Some(&base),
        &head,
        "exact",
        &selected_state,
        &process,
        &FixedClock,
    )
    .unwrap();
    let selected: Value =
        from_slice(&fs::read(selected_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(selected["tests"].as_array().unwrap().len(), 1);
    assert_eq!(selected["tests"][0]["name"], "excluded");
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn heuristic_owners_include_marker_attributes_and_multiline_python_decorators() {
    let old_files = [
        (
            "tests/Checks.cs",
            "[Fact]\n[Trait(\"mode\", \"old\")]\npublic void Checks_value() { Assert.True(true); }\n",
        ),
        (
            "tests/Checks.java",
            "@Test\n@DisplayName(\"old\")\nvoid checksValue() { assertTrue(true); }\n",
        ),
        (
            "tests/Checks.kt",
            "@Test\n@Tag(\"old\")\nfun checksValue() { assertTrue(true) }\n",
        ),
        (
            "tests/test_checks.py",
            "@pytest.mark.parametrize(\n    \"value\",\n    [\"(\"], # ignored (\n)\ndef test_value(value):\n    assert value\n\ndef test_neighbor():\n    assert True\n",
        ),
    ];
    let head_files = [
        (
            "tests/Checks.cs",
            "[Fact]\n[Trait(\"mode\", \"new\")]\npublic void Checks_value() { Assert.True(true); }\n",
        ),
        (
            "tests/Checks.java",
            "@Test\n@DisplayName(\"new\")\nvoid checksValue() { assertTrue(true); }\n",
        ),
        (
            "tests/Checks.kt",
            "@Test\n@Tag(\"new\")\nfun checksValue() { assertTrue(true) }\n",
        ),
        (
            "tests/test_checks.py",
            "@pytest.mark.parametrize(\n    \"value\",\n    [\"[\"], # ignored (\n)\ndef test_value(value):\n    assert value\n\ndef test_neighbor():\n    assert True\n",
        ),
    ];
    let (root, repository, base, head) = git_fixture(&old_files, &head_files);
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        Some(&base),
        &head,
        "exact",
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(
        inventory["tests"].as_array().unwrap().len(),
        4,
        "{inventory:#}"
    );
    assert_eq!(
        inventory["assertions"].as_array().unwrap().len(),
        4,
        "{inventory:#}"
    );
    assert!(
        inventory["tests"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|test| test["path"] == "tests/test_checks.py")
            .all(|test| test["line"] == 1 && test["endLine"] == 7)
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn inline_java_and_kotlin_tests_include_metadata_before_the_marker() {
    let old_files = [
        (
            "tests/Inline.java",
            "@DisplayName(\"old\")\n@Test void inline() { assertTrue(true); }\n",
        ),
        (
            "tests/Inline.kt",
            "@Tag(\"old\")\n@Test fun inline() { assertTrue(true) }\n",
        ),
    ];
    let head_files = [
        (
            "tests/Inline.java",
            "@DisplayName(\"new\")\n@Test void inline() { assertTrue(true); }\n",
        ),
        (
            "tests/Inline.kt",
            "@Tag(\"new\")\n@Test fun inline() { assertTrue(true) }\n",
        ),
    ];
    let (root, repository, base, head) = git_fixture(&old_files, &head_files);
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        Some(&base),
        &head,
        "exact",
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 2);
    assert!(
        inventory["tests"]
            .as_array()
            .unwrap()
            .iter()
            .all(|test| test["line"] == 1 && test["name"] == "inline")
    );
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 2);
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn inline_java_and_kotlin_markers_are_consumed_before_following_methods() {
    let old = "@DisplayName(\"first\")\n@Test void first() { assertTrue(true); }\nvoid ordinary() { assertTrue(false); }\n@DisplayName(\"second\")\n@Test void second() { assertTrue(true); }\n";
    let head = "@DisplayName(\"first changed\")\n@Test void first() { assertTrue(true); }\nvoid ordinary() { assertTrue(false); }\n@DisplayName(\"second\")\n@Test void second() { assertTrue(true); }\n";
    let (root, repository, base, revision) = git_fixture(
        &[("tests/Inline.java", old)],
        &[("tests/Inline.java", head)],
    );
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        Some(&base),
        &revision,
        "exact",
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["tests"][0]["name"], "first");
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 1);
    assert!(
        inventory["assertions"][0]["expression"]
            .as_str()
            .unwrap()
            .contains("assertTrue(true)")
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn deletion_matching_distinguishes_same_named_tests_by_structure() {
    let old = "mod first {\n    #[test]\n    fn repeated() {\n        assert!(true);\n        assert_eq!(1, 1);\n    }\n}\n\nmod second {\n    #[test]\n    fn repeated() {\n        assert!(false);\n    }\n}\n";
    let head = "mod first {\n    #[test]\n    fn repeated() {\n        assert!(true);\n    }\n}\n\nmod second {\n    #[test]\n    fn repeated() {\n        assert!(false);\n    }\n}\n";
    let (root, repository, base, revision) =
        git_fixture(&[("src/lib.rs", old)], &[("src/lib.rs", head)]);
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        Some(&base),
        &revision,
        "exact",
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["selection"]["selectedTests"][0]["line"], 2);
    assert_eq!(inventory["assertions"][0]["expression"], "assert!(true)");
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn complete_deletion_of_one_same_named_test_and_helper_selects_neither_twin() {
    let old = "mod first {\n    #[cfg(test)]\n    fn shared() { assert!(true); }\n\n    #[test]\n    fn repeated() { shared(); }\n}\n\nmod second {\n    #[cfg(test)]\n    fn shared() { assert!(true); }\n\n    #[test]\n    fn repeated() { shared(); }\n}\n";
    let head = "mod second {\n    #[cfg(test)]\n    fn shared() { assert!(true); }\n\n    #[test]\n    fn repeated() { shared(); }\n}\n";
    let (root, repository, base, revision) =
        git_fixture(&[("src/lib.rs", old)], &[("src/lib.rs", head)]);
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        Some(&base),
        &revision,
        "exact",
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert!(inventory["tests"].as_array().unwrap().is_empty());
    assert!(inventory["assertions"].as_array().unwrap().is_empty());
    assert_eq!(
        inventory["selection"]["deletedTests"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        inventory["selection"]["deletedTests"][0]["name"],
        "repeated"
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn python_triple_quoted_decorator_selects_only_its_complete_test() {
    let old = "@pytest.mark.parametrize(\n    \"value\",\n    [\"\"\"old \\\"quoted\\\" text\"\"\"],\n)\ndef test_decorated(value):\n    assert value\n\n\ndef test_neighbor():\n    assert True\n";
    let head = "@pytest.mark.parametrize(\n    \"value\",\n    [\"\"\"new \\\"quoted\\\" text\"\"\"],\n)\ndef test_decorated(value):\n    assert value\n\n\ndef test_neighbor():\n    assert True\n";
    let (root, repository, base, revision) = git_fixture(
        &[("tests/test_values.py", old)],
        &[("tests/test_values.py", head)],
    );
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        Some(&base),
        &revision,
        "exact",
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["tests"][0]["name"], "test_decorated");
    assert_eq!(inventory["tests"][0]["line"], 1);
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 1);
    assert!(
        inventory["tests"]
            .as_array()
            .unwrap()
            .iter()
            .all(|test| test["name"] != "test_neighbor")
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn file_level_diagnostics_and_zero_assertion_corrections_survive_empty_and_test_scopes() {
    let old = "#[test]\nfn empty() {\n    let holder = callback_fixture;\n    holder.expect(\"fixture\");\n}\n";
    let head = "#[test]\nfn empty() {\n    let prepared = true;\n    let holder = callback_fixture;\n    holder.expect(\"fixture\");\n}\n";
    let (root, repository, base, revision) = git_fixture(
        &[
            ("src/lib.rs", old),
            ("native/source.c", "int old_value = 1;\n"),
        ],
        &[
            ("src/lib.rs", head),
            ("native/source.c", "int new_value = 2;\n"),
        ],
    );
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        Some(&base),
        &revision,
        "exact",
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    let assertion = &inventory["assertions"][0];
    let correction = root.path().join("fixture-correction.json");
    fs::write(
        &correction,
        to_vec_pretty(&json!({
            "schemaVersion": 1,
            "repositoryRevision": revision,
            "corrections": [{
                "path": assertion["path"],
                "line": assertion["line"],
                "endLine": assertion["endLine"],
                "expression": assertion["expression"],
                "candidateRole": "fixtureSetup",
                "candidateDisposition": "excluded",
                "reason": "The candidate extracts callback-local fixture state."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let corrected_state = root.path().join("corrected-state");
    reinitialize(
        &state,
        &correction,
        &corrected_state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value =
        from_slice(&fs::read(corrected_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 1);
    assert!(inventory["assertions"].as_array().unwrap().is_empty());
    assert_eq!(inventory["corrections"].as_array().unwrap().len(), 1);
    assert!(
        inventory["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["path"] == "native/source.c"
                && diagnostic["kind"] == "unsupportedTestLanguage")
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn diff_selection_retains_cross_file_helper_callers_without_counting_them() {
    let lib_old = "mod helpers;\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn checks_value() {\n        crate::helpers::shared(Ok(2));\n    }\n}\n";
    let lib_head = "mod helpers;\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn checks_value() {\n        let prepared = Ok(2);\n        crate::helpers::shared(prepared);\n    }\n}\n";
    let helper = "#[cfg(test)]\npub(crate) fn shared(value: Result<usize, ()>) {\n    value.expect(\"API result\");\n    Err::<usize, ()>(()).unwrap_err();\n    Err::<usize, ()>(()).expect_err(\"expected\");\n    assert_panics(|| panic!(\"expected\"));\n    bindings.expect_constrained()\n        .withf(|groups| groups.len() == 1)\n        .times(1)\n        .return_const(());\n}\n";
    let (root, repository, base, head) = git_fixture(
        &[("src/lib.rs", lib_old), ("src/helpers.rs", helper)],
        &[("src/lib.rs", lib_head), ("src/helpers.rs", helper)],
    );
    let process = NativeProcess::new(&repository);
    let caller_state = root.path().join("caller-state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        Some(&base),
        &head,
        "exact",
        &caller_state,
        &process,
        &FixedClock,
    )
    .unwrap();
    let caller: Value =
        from_slice(&fs::read(caller_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(caller["tests"].as_array().unwrap().len(), 1);
    assert_eq!(caller["assertions"].as_array().unwrap().len(), 6);
    assert!(
        caller["assertions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|assertion| assertion["path"] == "src/helpers.rs"
                && assertion["callingTestIds"].as_array().unwrap().len() == 1)
    );

    let helper_head = helper.replace(
        "fn shared(value: Result<usize, ()>) {",
        "fn shared(value: Result<usize, ()>) { let prepared = value;",
    );
    let (helper_root, helper_repository, helper_base, helper_revision) = git_fixture(
        &[("src/lib.rs", lib_old), ("src/helpers.rs", helper)],
        &[("src/lib.rs", lib_old), ("src/helpers.rs", &helper_head)],
    );
    let helper_state = helper_root.path().join("helper-state");
    initialize_from_refs(
        &helper_repository,
        &[],
        None,
        None,
        Some(&helper_base),
        &helper_revision,
        "exact",
        &helper_state,
        &NativeProcess::new(&helper_repository),
        &FixedClock,
    )
    .unwrap();
    let helper_inventory: Value =
        from_slice(&fs::read(helper_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(helper_inventory["tests"].as_array().unwrap().len(), 1);
    assert!(
        helper_inventory["selection"]["selectedTests"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(helper_inventory["assertions"].as_array().unwrap().len(), 6);
    assert!(
        helper_inventory["assertions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|assertion| assertion["callingTestIds"].as_array().unwrap().len() == 1)
    );
    let state_record: Value =
        from_slice(&fs::read(helper_state.join("audit-state.json")).unwrap()).unwrap();
    let classifications = helper_inventory["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|assertion| {
            json!({
                "assertionId": assertion["id"],
                "actualOutcome": "The helper assertion is incidental to the selected source edit.",
                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Incidental",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The helper constrains a test implementation detail.",
                    "rationale": "No public contract governs the helper.",
                    "citations": [],
                    "incidentalReason": "The assertion is helper-local.",
                    "observationStrength": "exact"
                }],
                "callingTestIds": assertion["callingTestIds"],
                "testPerspectives": []
            })
        })
        .collect::<Vec<_>>();
    let classification = helper_state.join("classifications-input.json");
    fs::write(
        &classification,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "auditId": state_record["auditId"],
            "snapshotSha256": state_record["snapshotSha256"],
            "assertions": classifications
        }))
        .unwrap(),
    )
    .unwrap();
    record_batch(&helper_state, &classification, &FixedClock).unwrap();
    let helper_report: Value = from_str(&report(&helper_state, &FixedClock).unwrap()).unwrap();
    assert_eq!(helper_report["testCount"], 0);
    assert_eq!(helper_report["noCountedAssertionCount"], 0);
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn deletion_only_helper_edits_match_old_owners_without_admitting_production_assertions() {
    let lib = "mod helpers;\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn checks_helper() { crate::helpers::shared(); }\n}\n";
    let helper_old = "#[cfg(test)]\npub(crate) fn shared() {\n    let setup = ();\n    bindings.expect_value()\n        .withf(|value| *value == 2)\n        .return_const(());\n}\n";
    let helper_head = "#[cfg(test)]\npub(crate) fn shared() {\n    bindings.expect_value()\n        .withf(|value| *value == 2)\n        .return_const(());\n}\n";
    let (root, repository, base, revision) = git_fixture(
        &[("src/lib.rs", lib), ("src/helpers.rs", helper_old)],
        &[("src/lib.rs", lib), ("src/helpers.rs", helper_head)],
    );
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        Some(&base),
        &revision,
        "exact",
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 1);
    assert!(
        inventory["selection"]["selectedTests"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["assertions"][0]["kind"], "mockArgumentCheck");

    let production_old = "pub fn production(value: usize) -> usize { value }\n";
    let production_head = "pub fn production(value: usize) -> usize { assert!(value > 0); value }\n\n#[test]\nfn neighbor() { assert_eq!(production(1), 1); }\n";
    let (production_root, production_repository, production_base, production_revision) =
        git_fixture(
            &[("src/lib.rs", production_old)],
            &[("src/lib.rs", production_head)],
        );
    let production_state = production_root.path().join("state");
    initialize_from_refs(
        &production_repository,
        &[],
        None,
        None,
        Some(&production_base),
        &production_revision,
        "exact",
        &production_state,
        &NativeProcess::new(&production_repository),
        &FixedClock,
    )
    .unwrap();
    let production: Value =
        from_slice(&fs::read(production_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(production["tests"].as_array().unwrap().len(), 1);
    assert_eq!(production["tests"][0]["name"], "neighbor");
    assert_eq!(production["assertions"].as_array().unwrap().len(), 1);
    assert!(
        production["assertions"][0]["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("production(1)"))
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn out_of_line_rust_mod_does_not_capture_the_following_test_owner() {
    let old = "#[test]\nfn checks() {\n    assert!(true);\n    assert_eq!(1, 1);\n}\n";
    let head = "mod helpers;\n\n#[test]\nfn checks() {\n    assert!(true);\n}\n";
    let (root, repository, base, revision) = git_fixture(
        &[("src/lib.rs", old), ("src/helpers.rs", "")],
        &[("src/lib.rs", head), ("src/helpers.rs", "")],
    );
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[],
        None,
        None,
        Some(&base),
        &revision,
        "exact",
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["tests"][0]["name"], "checks");
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 1);
    assert!(
        inventory["selection"]["deletedTests"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

/// Writes one complete named fixture file set.
fn write_fixture_files(repository: &Path, files: &[(&str, &str)]) {
    for (path, source) in files {
        let path = repository.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn diff_initialization_selects_whole_touched_tests_from_exact_edits() {
    let old = "pub fn production() -> usize { 1 }

#[test]
fn first() {
    let prepared = 1;
    assert_eq!(production(), prepared);
    assert!(production() < 3);
}

#[test]
fn neighbor() {
    assert_eq!(production() + 1, 2);
}
";
    let setup_only = "pub fn production() -> usize { 1 }

#[test]
fn first() {
    let prepared = production();
    assert_eq!(production(), prepared);
    assert!(production() < 3);
}

#[test]
fn neighbor() {
    assert_eq!(production() + 1, 2);
}
";
    let contract = "# Contract\n\nThe operation retains one unchanged contract sentence.\n";
    let (root, repository, base, head) = git_fixture(
        &[("src/lib.rs", old), ("docs/design.md", contract)],
        &[("src/lib.rs", setup_only), ("docs/design.md", contract)],
    );
    let state = root.path().join("state");
    initialize_from_diff(
        &repository,
        &[],
        None,
        None,
        &base,
        &head,
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["tests"][0]["name"], "first");
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 2);
    assert_eq!(inventory["selection"]["selectedTests"][0]["name"], "first");
    assert_eq!(
        inventory["selection"]["changedFiles"][0]["newChangedLines"],
        json!([5])
    );
    let evidence: Value = from_str(
        &search(
            &state,
            "unchanged contract",
            Some("documentation"),
            20,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        evidence["results"][0]["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "docs/design.md")
    );
    fs::write(
        repository.join("src/lib.rs"),
        "pub fn checkout_changed_after_initialization() {}\n",
    )
    .unwrap();
    let batch_path = state.join("batch.json");
    let batch_receipt: Value =
        from_str(&next_batch(&state, &batch_path, 25, &FixedClock).unwrap()).unwrap();
    assert_eq!(batch_receipt["batchCount"], 2);
    let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
    let rows = batch["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|assertion| {
            json!({
                "assertionId": assertion["id"],
                "actualOutcome": "The selected test observes its own setup and production result.",

                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Incidental",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The selected predicate observes this fixture-local outcome",
                    "rationale": "The fixture supplies no public contract wording for this detail.",
                    "citationHandles": [],
                    "incidentalReason": "Only the touched test and its own predicates entered the denominator.",
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [],
            })
        })
        .collect::<Vec<_>>();
    let submission = state.join("submission.json");
    fs::write(
        &submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": batch_receipt["batchFingerprint"],
            "rows": rows
        }))
        .unwrap(),
    )
    .unwrap();
    submit(
        &state,
        &batch_path,
        &submission,
        &state.join("next.json"),
        25,
        &FixedClock,
    )
    .unwrap();
    let report: Value = from_str(&report(&state, &FixedClock).unwrap()).unwrap();
    assert_eq!(report["testCount"], 1);
    assert_eq!(report["assertionCount"], 2);
    let summary = fs::read_to_string(report["summaryPath"].as_str().unwrap()).unwrap();
    assert!(!summary.contains("<unresolved>"));
    assert!(summary.contains(&head));
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn production_only_edits_and_pure_renames_keep_an_empty_selection() {
    let production_old = "pub fn production() -> usize { 1 }

#[test]
fn existing() { assert_eq!(production(), 1); }
";
    let production_head = "pub fn production() -> usize { 2 }

#[test]
fn existing() { assert_eq!(production(), 1); }
";
    for (old_files, head_files) in [
        (
            vec![("src/lib.rs", production_old)],
            vec![("src/lib.rs", production_head)],
        ),
        (
            vec![("tests/original.rs", production_old)],
            vec![("tests/renamed.rs", production_old)],
        ),
    ] {
        let (root, repository, base, head) = git_fixture(&old_files, &head_files);
        git(&repository, &["config", "diff.renames", "false"]);
        let state = root.path().join("state");
        initialize_from_diff(
            &repository,
            &[],
            None,
            None,
            &base,
            &head,
            &state,
            &NativeProcess::new(&repository),
            &FixedClock,
        )
        .unwrap();
        let inventory: Value =
            from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
        assert!(inventory["tests"].as_array().unwrap().is_empty());
        assert!(
            inventory["selection"]["selectedTests"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(inventory["assertions"].as_array().unwrap().is_empty());
        assert!(
            inventory["selection"]["selectedTests"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let report: Value = from_str(&report(&state, &FixedClock).unwrap()).unwrap();
        assert_eq!(report["testCount"], 0);
        assert_eq!(report["assertionCount"], 0);
        assert_eq!(report["nextAction"], "complete");
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn deletion_only_edits_select_survivors_and_separate_deleted_tests() {
    let old = "#[test]
fn survivor() {
    assert!(true);
    assert_eq!(1, 1);
}

#[test]
fn removed() {
    assert!(false);
}
";
    let head = "#[test]
fn survivor() {
    assert!(true);
}
";
    let (root, repository, base, revision) =
        git_fixture(&[("tests/cases.rs", old)], &[("tests/cases.rs", head)]);
    let state = root.path().join("state");
    initialize_from_diff(
        &repository,
        &[],
        None,
        None,
        &base,
        &revision,
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["tests"][0]["name"], "survivor");
    assert_eq!(
        inventory["assertions"].as_array().unwrap().len(),
        1,
        "{inventory:#}"
    );
    assert_eq!(inventory["selection"]["deletedTests"][0]["name"], "removed");
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn deletion_only_rename_uses_previous_path_for_owner_selection() {
    let old = "#[test]\nfn renamed() {\n    assert!(true);\n    assert_eq!(1, 1);\n}\n";
    let head = "#[test]\nfn renamed() {\n    assert!(true);\n}\n";
    let (root, repository, base, revision) = git_fixture(
        &[("tests/old_name.rs", old)],
        &[("tests/new_name.rs", head)],
    );
    let state = root.path().join("state");
    initialize_from_refs(
        &repository,
        &[PathBuf::from("tests/new_name.rs")],
        None,
        None,
        Some(&base),
        &revision,
        "exact",
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["tests"][0]["path"], "tests/new_name.rs");
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 1);
    assert!(
        inventory["selection"]["deletedTests"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn changed_test_attributes_and_helpers_stay_authoritative_without_caller_expansion() {
    let attribute_old = "#[ignore]
#[test]
fn gated() {
    assert!(true);
}
";
    let attribute_head = "#[test]
fn gated() {
    assert!(true);
}
";
    let (attribute_root, repository, base, head) = git_fixture(
        &[("tests/attribute.rs", attribute_old)],
        &[("tests/attribute.rs", attribute_head)],
    );
    let state = attribute_root.path().join("state");
    let scopes = [repository.join("tests")];
    initialize_from_diff(
        &repository,
        &scopes,
        None,
        None,
        &base,
        &head,
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"][0]["name"], "gated", "{inventory:#}");
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 1);

    let helper_old = "#[cfg(test)]
fn shared(value: usize) {
    assert_eq!(value, 2);
}

#[test]
fn first() { shared(2); }

#[test]
fn second() { shared(2); }
";
    let helper_head = helper_old.replace(
        "fn shared(value: usize) {\n    assert_eq!",
        "fn shared(value: usize) {\n    let prepared = value;\n    assert_eq!",
    );
    let (helper_root, repository, base, head) = git_fixture(
        &[("src/lib.rs", helper_old)],
        &[("src/lib.rs", &helper_head)],
    );
    let state = helper_root.path().join("state");
    initialize_from_diff(
        &repository,
        &[],
        None,
        None,
        &base,
        &head,
        &state,
        &NativeProcess::new(&repository),
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 2);
    assert!(
        inventory["selection"]["selectedTests"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["assertions"][0]["helperName"], "shared");
}

#[test]
#[cfg_attr(miri, ignore = "requires native Git subprocesses")]
fn reinitialization_replays_pinned_selection_without_widening_the_denominator() {
    let old = r#"pub fn resolve() -> Result<usize, ()> { Ok(2) }

#[test]
fn checks_result() {
    let value = resolve().expect("available");
    assert_eq!(value, 2);
}
"#;
    let head = old.replace(
        "fn checks_result() {\n",
        "fn checks_result() {\n    let prepared = true;\n",
    );
    let (root, repository, base, revision) =
        git_fixture(&[("src/lib.rs", old)], &[("src/lib.rs", &head)]);
    let process = NativeProcess::new(&repository);
    let source_state = root.path().join("source-state");
    initialize_from_diff(
        &repository,
        &[],
        None,
        None,
        &base,
        &revision,
        &source_state,
        &process,
        &FixedClock,
    )
    .unwrap();
    let inventory: Value =
        from_slice(&fs::read(source_state.join("inventory.json")).unwrap()).unwrap();
    let candidate = inventory["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|assertion| assertion["kind"] == "fallibleValueCheck")
        .expect("the selected test should contain one review candidate");
    let correction = root.path().join("corrections.json");
    fs::write(
        &correction,
        to_vec_pretty(&json!({
            "schemaVersion": 1,
            "repositoryRevision": revision,
            "corrections": [{
                "path": candidate["path"],
                "line": candidate["line"],
                "endLine": candidate["endLine"],
                "expression": candidate["expression"],
                "candidateRole": "fixtureSetup",
                "candidateDisposition": "excluded",
                "reason": "The selected fixture extraction does not observe the public API."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let corrected_state = root.path().join("corrected-state");
    reinitialize(
        &source_state,
        &correction,
        &corrected_state,
        &process,
        &FixedClock,
    )
    .unwrap();
    let corrected: Value =
        from_slice(&fs::read(corrected_state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(
        corrected["selection"], inventory["selection"],
        "reinitialization must replay exact diff provenance"
    );
    assert_eq!(corrected["tests"].as_array().unwrap().len(), 1);
    assert_eq!(corrected["assertions"].as_array().unwrap().len(), 1);
    assert!(
        corrected["assertions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|assertion| assertion["kind"] != "fallibleValueCheck")
    );
}

#[test]
#[expect(
    clippy::cognitive_complexity,
    reason = "The end-to-end test intentionally follows one complete audit contract"
)]
fn audits_parser_sites_with_resumable_evidence_batches() {
    let (_root, repository, state) = fixture(unversioned_fixture_root());
    let summary = initialize(&repository, &[], &state, &NoProcess, &FixedClock).unwrap();
    let summary: Value = from_str(&summary).unwrap();
    assert_eq!(summary["testCount"], 4);
    assert_eq!(summary["assertionCount"], 3);
    assert_eq!(summary["revisionKind"], "unversioned");

    let evidence = search(&state, "ready operation", None, 20, &FixedClock).unwrap();
    let evidence: Value = from_str(&evidence).unwrap();
    let ready_evidence = evidence["results"][0]["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["excerpt"] == "/// Returns whether the operation is ready.")
        .unwrap()
        .clone();
    assert!(ready_evidence["sourceRole"] == "rustPublicItemDoc" && ready_evidence["endLine"] == 3);
    let example = search(
        &state,
        "assert ready",
        Some("documentation"),
        20,
        &FixedClock,
    )
    .unwrap();
    let example: Value = from_str(&example).unwrap();
    assert!(
        example["results"][0]["matches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["sourceRole"] == "rustPublicExample")
    );
    let batch_path = state.join("batches/one.json");
    let batch_summary = next_batch(&state, &batch_path, 25, &FixedClock).unwrap();
    let batch_summary: Value = from_str(&batch_summary).unwrap();
    assert_eq!(batch_summary["batchCount"], 3);
    let display = fs::read_to_string(batch_summary["displayPath"].as_str().unwrap()).unwrap();
    let batch: Value = from_slice(&fs::read(batch_path).unwrap()).unwrap();
    let assertions = batch["assertions"].as_array().unwrap();
    for row in assertions {
        assert!(display.contains(row["id"].as_str().unwrap()));
        assert!(display.contains(row["expression"].as_str().unwrap()));
        if row["kind"] == "fallibleValueCheck" {
            assert_eq!(row["candidateDisposition"], "includeForReview");
            assert!(
                row["candidateWitness"]
                    .as_str()
                    .unwrap()
                    .contains("No recognized fixture")
            );
        }
    }
    assert_eq!(
        assertions
            .iter()
            .filter(|assertion| assertion["kind"] == "panicExpectation")
            .count(),
        1
    );
    assert!(
        assertions
            .iter()
            .find(|assertion| assertion["helperName"] == "shared")
            .unwrap()["callingTestIds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| !id.as_str().unwrap().is_empty())
    );

    let audit_id = batch["auditId"].clone();
    let snapshot = batch["snapshotSha256"].clone();
    let records = assertions
        .iter()
        .map(|assertion| {
            let is_documented = assertion["expression"]
                .as_str()
                .unwrap()
                .contains("assert!(ready())");
            if is_documented {
                json!({
                    "assertionId": assertion["id"],
                    "actualOutcome": "The call reports readiness through the public function.",

                    "judgmentBasis": "predicateEvidence",
                    "labels": [{
                        "classification": "Documented",
                        "evidenceStatus": "Confirmed",
                        "observedFact": "The public operation reports readiness",
                        "rationale": "The public API and documentation promise the checked outcome.",
                        "decisiveClause": "/// Returns whether the operation is ready.",
                        "observationStrength": "exact",
                        "citations": [{
                            "path": "src/lib.rs",
                            "line": 3,
                            "endLine": ready_evidence["endLine"],
                            "owner": ready_evidence["owner"],
                            "sourceRole": ready_evidence["sourceRole"],
                            "excerpt": ready_evidence["excerpt"]
                        }],
                        "incidentalReason": null,
                        "passingCounterexample": null
                    }],
                    "callingTestIds": [],
                    "testPerspectives": [],
                })
            } else {
                json!({
                    "assertionId": assertion["id"],
                    "actualOutcome": "The predicate verifies test-local behavior.",

                    "judgmentBasis": "predicateEvidence",
                    "labels": [{
                        "classification": "Incidental",
                        "evidenceStatus": "Confirmed",
                        "observedFact": "The predicate verifies test-local behavior",
                        "rationale": "No public contract promises this internal detail or test setup.",
                        "citations": [],
                        "inspectedAuthorityRuleIds": ["publicDesign"],
                        "missingPremise": "The inspected public clause does not promise this private setup detail.",
                        "incidentalReason": "The exact helper input or induced panic is not a public promise.",
                        "decisiveClause": null,
                        "observationStrength": "exact",
                        "passingCounterexample": null
                    }],
                    "callingTestIds": [],
                    "testPerspectives": [],
                })
            }
        })
        .collect::<Vec<_>>();
    let classification_path = state.join("batches/classified.json");
    fs::create_dir_all(classification_path.parent().unwrap()).unwrap();
    fs::write(
        &classification_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "auditId": audit_id,
            "snapshotSha256": snapshot,
            "assertions": records
        }))
        .unwrap(),
    )
    .unwrap();

    let recorded = record_batch(&state, &classification_path, &FixedClock).unwrap();
    let recorded: Value = from_str(&recorded).unwrap();
    assert_eq!(recorded["completed"], 3);
    assert_eq!(recorded["remaining"], 0);
    let replay = record_batch(&state, &classification_path, &FixedClock).unwrap();
    let replay: Value = from_str(&replay).unwrap();
    assert_eq!(replay["unchanged"].as_array().unwrap().len(), 3);

    let summary = report(&state, &FixedClock).unwrap();
    let summary: Value = from_str(&summary).unwrap();
    assert_eq!(summary["status"], "complete");
    assert_eq!(summary["testCount"], 4);
    assert_eq!(summary["assertionCount"], 3);
    assert_eq!(summary["classificationCounts"]["Documented"], 1);
    assert_eq!(summary["classificationCounts"]["Incidental"], 2);
    assert_eq!(summary["noCountedAssertionCount"], 1);
    assert_eq!(summary["noCountedAssertionTests"][0]["name"], "smoke");
    assert_eq!(summary["noCountedAssertionTestsTruncated"], false);
    assert!(summary["incidentalOnlyCount"].as_u64().unwrap() > 0);
    assert_eq!(summary["unlinkedAssertionCount"], 0);
    assert_eq!(summary["fallibleValueCheckCount"], 0);
    assert_eq!(summary["conditionalAssertionCount"], 0);
    assert!(summary["diagnosticCount"].as_u64().is_some());
    assert!(summary.get("tracePath").is_none());
    assert!(summary.get("testInventoryPath").is_none());
    let report_text = fs::read_to_string(summary["summaryPath"].as_str().unwrap()).unwrap();
    let summary_json: Value =
        from_slice(&fs::read(summary["summaryJsonPath"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(summary_json["schemaVersion"], 10);
    assert_eq!(summary_json["auditId"], summary["auditId"]);
    assert_eq!(summary_json["testCount"], summary["testCount"]);
    assert_eq!(summary_json["status"], "complete");
    assert_eq!(summary_json["nextAction"], "complete");
    assert_eq!(summary_json["finalResponseAllowed"], true);
    assert!(summary["classificationCounts"].is_object());
    assert!(summary.get("noCountedAssertionTestsTruncated").is_some());
    assert_eq!(summary_json["sourceLanguages"]["rust"], 1);
    assert_eq!(
        Path::new(summary_json["repositoryRoot"].as_str().unwrap()),
        fs::canonicalize(&repository).unwrap()
    );
    assert_eq!(summary_json["scopePaths"], json!([".".to_owned()]));
    let details_json: Value =
        from_slice(&fs::read(summary["detailsJsonPath"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(details_json["assertionTrace"].as_array().unwrap().len(), 3);
    assert_eq!(details_json["testInventory"].as_array().unwrap().len(), 4);
    assert!(
        details_json["consistencyDiagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["kind"] == "sharedRationaleDifferentPredicates")
    );
    let details_text = fs::read_to_string(summary["detailsPath"].as_str().unwrap()).unwrap();
    assert!(details_text.contains("assert!(ready())"));
    assert!(details_text.contains("smoke"));
    assert!(report_text.contains("No explicitly documented promise counts"));
    assert!(report_text.contains("No applicable contract check counts"));
    assert!(report_text.contains("2/3 (66.7%)"));
    let report_lines = report_text.lines().collect::<Vec<_>>();
    assert!(
        report_lines
            .iter()
            .any(|line| line.starts_with("| Total | 3 |"))
    );
    assert!(
        report_lines
            .iter()
            .any(|line| line.starts_with("| src | 3 |"))
    );
    assert!(report_text.contains("- Documented: 1/3"));
    assert!(report_text.contains("smoke"));
    assert!(report_text.contains("has only incidental checks"));
}

#[test]
fn unversioned_fixture_validation_detects_an_ancestor_worktree_marker() {
    let root = fixture_root();
    let marker = root.path().join(".git");
    fs::write(&marker, "gitdir: ../other").unwrap();
    let nested = root.path().join("nested");
    fs::create_dir_all(&nested).unwrap();
    assert_eq!(git_ancestor(&nested), Some(marker));
}

#[test]
fn continues_through_more_than_four_submit_transitions() {
    let root = fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    let mut source = String::from("pub fn value() -> i32 { 1 }\n\n");
    for index in 0..126 {
        _ = writeln!(
            source,
            "#[test]\nfn generated_{index:03}() {{ assert_eq!(value(), 1); }}"
        );
    }
    fs::write(repository.join("src/lib.rs"), source).unwrap();
    initialize_fixture(&repository, &state);

    let mut batch_path = state.join("batch-00.json");
    let receipt = next_batch(&state, &batch_path, 25, &FixedClock).unwrap();
    let mut receipt: Value = from_str(&receipt).unwrap();
    assert_eq!(receipt["nextAction"], "continue");
    assert_eq!(receipt["finalResponseAllowed"], false);
    assert!(
        receipt["directive"]
            .as_str()
            .unwrap()
            .starts_with("INTERIM:")
    );

    let expected_remaining = [101, 76, 51, 26, 1, 0];
    for batch_number in 1_usize..=6 {
        let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
        let records = batch["assertions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|assertion| {
                json!({
                    "assertionId": assertion["id"],
                    "actualOutcome": "The generated test checks a direct source-level value.",

                    "judgmentBasis": "predicateEvidence",
                    "labels": [{
                        "classification": "Incidental",
                        "evidenceStatus": "Confirmed",
                        "observedFact": "The generated predicate checks a direct source-level value",
                        "rationale": "No public contract promises this generated test detail.",
                        "citationHandles": [],
                        "incidentalReason": "The check exists only in the continuation fixture.",
                        "observationStrength": "exact"
                    }],
                    "callingTestIds": [],
                    "testPerspectives": [],
                })
            })
            .collect::<Vec<_>>();
        let submission_path = state.join(format!("submission-{batch_number:02}.json"));
        fs::write(
            &submission_path,
            to_vec_pretty(&json!({
                "schemaVersion": 4,
                "batchFingerprint": receipt["batchFingerprint"],
                "rows": records
            }))
            .unwrap(),
        )
        .unwrap();
        let next_path = state.join(format!("batch-{batch_number:02}.json"));
        let transition = submit(
            &state,
            &batch_path,
            &submission_path,
            &next_path,
            25,
            &FixedClock,
        )
        .unwrap();
        let transition: Value = from_str(&transition).unwrap();
        let remaining = expected_remaining[batch_number.saturating_sub(1)];
        assert_eq!(transition["record"]["remaining"], remaining);
        assert_eq!(transition["finalResponseAllowed"], false);
        if remaining == 0 {
            assert_eq!(transition["nextAction"], "report");
            assert_eq!(transition["nextBatch"]["batchCount"], 0);
            assert!(
                transition["directive"]
                    .as_str()
                    .unwrap()
                    .contains("final report now")
            );
        } else {
            assert_eq!(transition["nextAction"], "continue");
            assert_eq!(transition["nextBatch"]["batchCount"], 25.min(remaining));
            assert!(
                transition["directive"]
                    .as_str()
                    .unwrap()
                    .contains("nextBatch.displayPath")
            );
        }
        batch_path = next_path;
        receipt = transition["nextBatch"].clone();
    }

    let complete = report(&state, &FixedClock).unwrap();
    let complete: Value = from_str(&complete).unwrap();
    assert_eq!(complete["nextAction"], "complete");
    assert_eq!(complete["finalResponseAllowed"], true);
    assert_eq!(complete["assertionCount"], 126);
}

#[test]
fn rejects_stale_sources_before_accepting_more_judgments() {
    let (_root, repository, state) = fixture(fixture_root());
    initialize_fixture(&repository, &state);
    let batch_path = state.join("batch.json");
    next_batch(&state, &batch_path, 25, &FixedClock).unwrap();
    fs::write(repository.join("src/lib.rs"), "// changed").unwrap();
    let read_only = next_batch(&state, &batch_path, 25, &FixedClock).unwrap();
    assert_eq!(from_str::<Value>(&read_only).unwrap()["batchCount"], 3);
    search(&state, "ready", None, 20, &FixedClock).unwrap();
    let classification_path = state.join("stale-classification.json");
    fs::write(&classification_path, b"{}").unwrap();
    let error = record_batch(&state, &classification_path, &FixedClock).unwrap_err();
    assert!(error.to_string().contains("changed after initialization"));
}

#[test]
fn searches_multiple_queries_from_one_snapshot_load() {
    let (_root, repository, state) = fixture(fixture_root());
    initialize_fixture(&repository, &state);
    let evidence = search_many(
        &state,
        &["ready".to_owned(), "shared".to_owned()],
        None,
        20,
        &FixedClock,
    )
    .unwrap();
    let evidence: Value = from_str(&evidence).unwrap();
    assert_eq!(evidence["queryCount"], 2);
    assert_eq!(evidence["results"].as_array().unwrap().len(), 2);
}

#[test]
fn advance_records_and_exports_the_next_batch_from_one_state_load() {
    let (_root, repository, state) = fixture(fixture_root());
    initialize_fixture(&repository, &state);
    let batch_path = state.join("batch-one.json");
    next_batch(&state, &batch_path, 1, &FixedClock).unwrap();
    let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
    let assertion = &batch["assertions"][0];
    let classification_path = state.join("classification-one.json");
    fs::write(
        &classification_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "auditId": batch["auditId"],
            "snapshotSha256": batch["snapshotSha256"],
            "assertions": [{
                "assertionId": assertion["id"],
                "actualOutcome": "The test checks a source-level detail.",

                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Incidental",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The test checks a source-level detail",
                    "rationale": "No public wording promises this exact check.",
                    "citations": [],
                    "incidentalReason": "The check is internal test behavior.",
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [],
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let next_path = state.join("batch-two.json");
    let result = advance(&state, &classification_path, &next_path, 1, &FixedClock).unwrap();
    let result: Value = from_str(&result).unwrap();
    assert_eq!(result["record"]["completed"], 1);
    assert_eq!(result["record"]["remaining"], 2);
    assert_eq!(result["nextBatch"]["batchCount"], 1);
    assert_eq!(result["nextBatch"]["completed"], 1);
    assert_eq!(result["nextBatch"]["remaining"], 2);
    let next: Value = from_slice(&fs::read(next_path).unwrap()).unwrap();
    assert_ne!(next["assertions"][0]["id"], assertion["id"]);

    let classification_path = state.join("classification-two.json");
    let records = next["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|assertion| {
            json!({
                "assertionId": assertion["id"],
                "actualOutcome": "The test checks a source-level detail.",

                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Incidental",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The test checks a source-level detail",
                    "rationale": "No public wording promises this exact check.",
                    "citations": [],
                    "incidentalReason": "The check is internal test behavior.",
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [],
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        &classification_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "auditId": next["auditId"],
            "snapshotSha256": next["snapshotSha256"],
            "assertions": records
        }))
        .unwrap(),
    )
    .unwrap();
    let batch_three_path = state.join("batch-three.json");
    let batch_three = advance(
        &state,
        &classification_path,
        &batch_three_path,
        25,
        &FixedClock,
    )
    .unwrap();
    let batch_three: Value = from_str(&batch_three).unwrap();
    assert_eq!(batch_three["record"]["remaining"], 1);
    let batch_three: Value = from_slice(&fs::read(batch_three_path).unwrap()).unwrap();
    assert_eq!(batch_three["assertions"].as_array().unwrap().len(), 1);

    let classification_path = state.join("classification-three.json");
    let records = batch_three["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|assertion| {
            json!({
                "assertionId": assertion["id"],
                "actualOutcome": "The test checks a source-level detail.",

                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Incidental",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The test checks a source-level detail",
                    "rationale": "No public wording promises this exact check.",
                    "citations": [],
                    "incidentalReason": "The check is internal test behavior.",
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [],
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        &classification_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "auditId": batch_three["auditId"],
            "snapshotSha256": batch_three["snapshotSha256"],
            "assertions": records
        }))
        .unwrap(),
    )
    .unwrap();
    let terminal_path = state.join("terminal-batch.json");
    let terminal = advance(
        &state,
        &classification_path,
        &terminal_path,
        25,
        &FixedClock,
    )
    .unwrap();
    let terminal: Value = from_str(&terminal).unwrap();
    assert_eq!(terminal["record"]["remaining"], 0);
    assert_eq!(terminal["nextBatch"]["batchCount"], 0);
    assert_eq!(terminal["nextAction"], "report");
    assert_eq!(terminal["finalResponseAllowed"], false);
    let report = report(&state, &FixedClock).unwrap();
    let report: Value = from_str(&report).unwrap();
    assert_eq!(report["status"], "complete");
    assert_eq!(report["nextAction"], "complete");
    assert_eq!(report["finalResponseAllowed"], true);
}

#[test]
fn submit_resolves_multiple_handles_and_explicit_reuse() {
    let (_root, repository, state) = fixture(fixture_root());
    initialize_fixture(&repository, &state);
    let first_batch_path = state.join("compact-batch-one.json");
    let first_receipt: Value =
        from_str(&next_batch(&state, &first_batch_path, 1, &FixedClock).unwrap()).unwrap();
    let first_batch: Value = from_slice(&fs::read(&first_batch_path).unwrap()).unwrap();
    let searches = search_many(
        &state,
        &["ready operation".to_owned(), "shared".to_owned()],
        None,
        20,
        &FixedClock,
    )
    .unwrap();
    let searches: Value = from_str(&searches).unwrap();
    let handles = [
        searches["results"][0]["matches"][0]["evidenceHandle"]
            .as_str()
            .unwrap()
            .to_owned(),
        searches["results"][1]["matches"][0]["evidenceHandle"]
            .as_str()
            .unwrap()
            .to_owned(),
    ];
    let first_id = first_batch["assertions"][0]["id"].clone();
    let first_submission_path = state.join("compact-submission-one.json");
    fs::write(
        &first_submission_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": first_receipt["batchFingerprint"],
            "rows": [{
                "assertionId": first_id,
                "actualOutcome": "The predicate checks one exact source-level detail.",

                "judgmentBasis": "predicateEvidence",
                "labels": [
                    {
                        "classification": "Incidental",
                        "evidenceStatus": "Confirmed",
                        "observedFact": "The predicate checks one exact source-level detail",
                        "rationale": "The public contract does not promise this exact detail.",
                        "citationHandles": [handles[0]],
                        "citationDecisiveClauses": [
                            searches["results"][0]["matches"][0]["excerpt"]
                        ],
                        "incidentalReason": "The check is private test mechanics.",
                        "observationStrength": "exact"
                    },
                    {
                        "classification": "Incidental",
                        "evidenceStatus": "Confirmed",
                        "observedFact": "The predicate separately constrains the private setup value",
                        "rationale": "The same predicate also fixes a test-owned setup fact.",
                        "citationHandles": [handles[1]],
                        "citationDecisiveClauses": [
                            searches["results"][1]["matches"][0]["excerpt"]
                        ],
                        "incidentalReason": "The setup value is private test context.",
                        "observationStrength": "exact"
                    }
                ],
                "reviewReason": "Documentation clarification: Should equivalent helper checks share one governing policy?",
                "clarificationGroup": {
                    "id": "helper-policy",
                    "question": "Should equivalent helper checks share one governing policy?",
                    "rationale": "The reused source predicates exercise the same public operation."
                },
                "callingTestIds": [],
                "testPerspectives": [],
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let second_batch_path = state.join("compact-batch-two.json");
    let second = submit(
        &state,
        &first_batch_path,
        &first_submission_path,
        &second_batch_path,
        1,
        &FixedClock,
    )
    .unwrap();
    let second: Value = from_str(&second).unwrap();
    assert_eq!(second["record"]["completed"], 1);
    let second_batch: Value = from_slice(&fs::read(&second_batch_path).unwrap()).unwrap();
    let second_receipt = second["nextBatch"].clone();
    let second_id = second_batch["assertions"][0]["id"].clone();
    let second_submission_path = state.join("compact-submission-two.json");
    let reuse_payload = |citation_handles: Value, clauses: Option<Value>| {
        let mut payload = json!({
            "schemaVersion": 4,
            "batchFingerprint": second_receipt["batchFingerprint"],
            "rows": [{
                "assertionId": second_id,
                "reuseFrom": first_id,
                "judgmentBasis": "predicateEvidence",
                "equivalenceConfirmed": true,
                "labels": [
                    {
                        "classification": "Incidental",
                        "observedFact": "The predicate checks one exact source-level detail",
                        "citationHandles": citation_handles
                    },
                    {
                        "classification": "Incidental",
                        "observedFact": "The predicate separately constrains the private setup value",
                        "citationHandles": citation_handles
                    }
                ],
                "callingTestIds": [],
                "testPerspectives": [],
            }]
        });
        if let Some(clauses) = clauses {
            for label in payload["rows"][0]["labels"].as_array_mut().unwrap() {
                label["citationDecisiveClauses"] = clauses.clone();
            }
        }
        to_vec_pretty(&payload).unwrap()
    };
    fs::write(
        &second_submission_path,
        reuse_payload(json!("Einvalid-reference-000001"), None),
    )
    .unwrap();
    let third_batch_path = state.join("compact-batch-three.json");
    let error = submit(
        &state,
        &second_batch_path,
        &second_submission_path,
        &third_batch_path,
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("citationHandles"));
    assert!(error.to_string().contains("Expected an array"));
    assert!(error.to_string().contains(second_id.as_str().unwrap()));

    fs::write(
        &second_submission_path,
        reuse_payload(json!(["Einvalid-reference-000001"]), None),
    )
    .unwrap();
    let error = submit(
        &state,
        &second_batch_path,
        &second_submission_path,
        &third_batch_path,
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("citationHandles[0]"));
    assert!(
        error
            .to_string()
            .contains("not bound to this audit snapshot")
    );
    assert!(error.to_string().contains("Einvalid-reference-000001"));
    assert!(error.to_string().contains(second_id.as_str().unwrap()));

    let reuse_handle = searches["results"][0]["matches"][0]["evidenceHandle"]
        .as_str()
        .unwrap();
    fs::write(
        &second_submission_path,
        reuse_payload(json!([reuse_handle]), None),
    )
    .unwrap();
    let error = submit(
        &state,
        &second_batch_path,
        &second_submission_path,
        &third_batch_path,
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("citationDecisiveClauses"));

    fs::write(
        &second_submission_path,
        reuse_payload(
            json!([reuse_handle]),
            Some(json!([searches["results"][0]["matches"][0]["excerpt"]])),
        ),
    )
    .unwrap();
    _ = submit(
        &state,
        &second_batch_path,
        &second_submission_path,
        &third_batch_path,
        25,
        &FixedClock,
    )
    .unwrap();
    let third_batch: Value = from_slice(&fs::read(third_batch_path).unwrap()).unwrap();
    assert_eq!(third_batch["assertions"].as_array().unwrap().len(), 1);
    let journal: Value =
        from_slice(&fs::read(state.join("classifications.json")).unwrap()).unwrap();
    assert_eq!(
        journal["classifications"][1]["clarificationGroup"]["id"],
        "helper-policy"
    );
    assert_eq!(
        journal["classifications"][1]["reviewReason"],
        "Documentation clarification: Should equivalent helper checks share one governing policy?"
    );
}

#[test]
fn compact_submission_uses_native_owner_and_rejects_unrelated_direct_callers() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "#[test]\nfn owner() { assert!(true); }\n#[test]\nfn foreign() { assert!(false); }\n",
    )
    .unwrap();
    initialize(&repository, &[], &state, &NoProcess, &FixedClock).unwrap();
    let batch_path = state.join("direct-owner-batch.json");
    let receipt: Value =
        from_str(&next_batch(&state, &batch_path, 1, &FixedClock).unwrap()).unwrap();
    let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    let assertion = batch["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|site| site["containingTestId"].is_string())
        .unwrap();
    let owner = assertion["containingTestId"].as_str().unwrap();
    let foreign = inventory["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|test| test["id"].as_str().unwrap() != owner)
        .unwrap()["id"]
        .clone();
    let base = json!({
        "assertionId": assertion["id"],
        "actualOutcome": "The direct predicate observes test-owned behavior.",

        "judgmentBasis": "predicateEvidence",
        "labels": [{
            "classification": "Incidental",
            "evidenceStatus": "Confirmed",
            "observedFact": "The direct predicate observes test-owned behavior",
            "rationale": "The public contract does not promise this test-owned detail.",
            "citationHandles": [],
            "incidentalReason": "The predicate is scoped to the enclosing test implementation.",
            "observationStrength": "exact"
        }],
        "testPerspectives": []
    });
    let submission_path = state.join("direct-owner-submission.json");
    let mut invalid = base.clone();
    invalid["callingTestIds"] = json!([foreign]);
    fs::write(
        &submission_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": receipt["batchFingerprint"],
            "rows": [invalid]
        }))
        .unwrap(),
    )
    .unwrap();
    let error = submit(
        &state,
        &batch_path,
        &submission_path,
        &state.join("rejected-next.json"),
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Directly owned assertion rejects"),
        "{error}"
    );
    assert!(error.to_string().contains("omit callingTestIds"), "{error}");

    fs::write(
        &submission_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": receipt["batchFingerprint"],
            "rows": [base]
        }))
        .unwrap(),
    )
    .unwrap();
    submit(
        &state,
        &batch_path,
        &submission_path,
        &state.join("accepted-next.json"),
        1,
        &FixedClock,
    )
    .unwrap();
    let journal: Value =
        from_slice(&fs::read(state.join("classifications.json")).unwrap()).unwrap();
    assert_eq!(
        journal["classifications"][0]["assertionId"],
        assertion["id"]
    );
    assert!(
        journal["classifications"][0]["callingTestIds"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn trait_callback_candidates_require_explicit_disposition() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::create_dir_all(repository.join("docs")).unwrap();
    fs::write(
        repository.join("docs/design.md"),
        "# Public contract\n\nThe callback test observes recovery.\n",
    )
    .unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        r#"
#[test]
fn callback() {
    #[derive(Debug)]
    struct Fault;
    impl Clone for Fault {
        fn clone(&self) -> Self {
            assert!(false, "injected failure");
            Fault
        }
    }
}
"#,
    )
    .unwrap();
    let profile = contract_profile(root.path(), "callback-policy");
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let batch_path = state.join("callback-batch.json");
    let receipt: Value =
        from_str(&next_batch(&state, &batch_path, 1, &FixedClock).unwrap()).unwrap();
    let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
    let assertion = &batch["assertions"][0];
    assert_eq!(assertion["testTraitCallback"], true, "{batch:#}");
    assert_eq!(assertion["candidateRole"], "unresolved");
    assert_eq!(assertion["candidateDisposition"], "includeForReview");
    let base = json!({
        "assertionId": assertion["id"],
        "actualOutcome": "The test-owned Clone callback injects a first-attempt failure.",

        "judgmentBasis": "predicateEvidence",
        "labels": [{
            "classification": "Incidental",
            "evidenceStatus": "Confirmed",
            "observedFact": "The callback injects a first-attempt failure",
            "rationale": "The callback assertion drives an observed unwind rather than checking a public operation.",
            "citationHandles": [],
            "inspectedAuthorityRuleIds": ["publicDesign"],
            "missingPremise": "The public authority does not promise this failure-injection callback.",
            "incidentalReason": "The assertion is failure injection consumed by the test.",
            "observationStrength": "controlFlow"
        }],
        "testPerspectives": [{
            "testId": assertion["containingTestId"],
            "subjectScopeId": "repository",
            "perspective": "internal"
        }]
    });
    let submission_path = state.join("callback-submission.json");
    fs::write(
        &submission_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": receipt["batchFingerprint"],
            "rows": [base]
        }))
        .unwrap(),
    )
    .unwrap();
    let error = submit(
        &state,
        &batch_path,
        &submission_path,
        &state.join("rejected.json"),
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("trait-callback candidate"));
}

#[test]
fn reinitialize_replays_source_identical_rows_after_candidate_review() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let source_state = root.path().join("source-state");
    let corrected_state = root.path().join("corrected-state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        r#"
#[test]
fn recovery() {
    struct Fault;
    impl Clone for Fault {
        fn clone(&self) -> Self {
            assert!(false, "inject failure");
            Fault
        }
    }
    let result = std::panic::catch_unwind(|| Fault.clone());
    result.unwrap_err();
}
"#,
    )
    .unwrap();
    let initialized: Value =
        from_str(&initialize(&repository, &[], &source_state, &NoProcess, &FixedClock).unwrap())
            .unwrap();
    assert_eq!(initialized["candidateCount"], 1);
    assert_eq!(initialized["nextAction"], "review-candidates");
    assert_eq!(initialized["finalResponseAllowed"], false);
    let candidates_path = root.path().join("candidate-review.json");
    let candidates: Value =
        from_str(&review_candidates(&source_state, &candidates_path, 0, 25, &FixedClock).unwrap())
            .unwrap();
    assert_eq!(candidates["schemaVersion"], 2);
    assert_eq!(candidates["offset"], 0);
    assert_eq!(candidates["pageCount"], 1);
    assert_eq!(candidates["remaining"], 0);
    assert!(candidates["nextOffset"].is_null());
    assert_eq!(candidates["nextAction"], "next-batch");
    assert_eq!(candidates["finalResponseAllowed"], false);
    let candidate = candidates["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| {
            candidate["expression"]
                .as_str()
                .unwrap()
                .contains("inject failure")
        })
        .unwrap()
        .clone();
    assert_eq!(
        candidate["suggestedDisposition"]["candidateRole"],
        "faultInjection"
    );

    let inventory: Value =
        from_slice(&fs::read(source_state.join("inventory.json")).unwrap()).unwrap();
    let observation = inventory["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|assertion| assertion["kind"] == "fallibleErrorCheck")
        .unwrap();
    let state_record: Value =
        from_slice(&fs::read(source_state.join("audit-state.json")).unwrap()).unwrap();
    let classification = source_state.join("accepted.json");
    fs::write(
        &classification,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "auditId": state_record["auditId"],
            "snapshotSha256": state_record["snapshotSha256"],
            "assertions": [
                {
                    "assertionId": observation["id"],
                    "actualOutcome": "The caught result contains the injected panic.",

                    "judgmentBasis": "predicateEvidence",
                    "labels": [{
                        "classification": "Incidental",
                        "evidenceStatus": "Confirmed",
                        "observedFact": "The result contains the injected panic",
                        "rationale": "The observation verifies test-local unwind recovery, not public behavior.",
                        "citations": [],
                        "incidentalReason": "The panic is deliberately injected by the test.",
                        "observationStrength": "controlFlow"
                    }],
                    "callingTestIds": [],
                    "testPerspectives": [],
                },
                {
                    "assertionId": candidate["assertionId"],
                    "actualOutcome": "The callback assertion injects the first clone failure.",

                    "judgmentBasis": "predicateEvidence",
                    "labels": [{
                        "classification": "Incidental",
                        "evidenceStatus": "Confirmed",
                        "observedFact": "The callback injects the first clone failure",
                        "rationale": "The reviewer initially treated the test stimulus as an active observation.",
                        "citations": [],
                        "incidentalReason": "The callback failure is consumed by the unwind test.",
                        "observationStrength": "controlFlow"
                    }],
                    "callingTestIds": [],
                    "testPerspectives": [],
                    "candidateRole": "observation",
                    "candidateDisposition": "included"
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    record_batch(&source_state, &classification, &FixedClock).unwrap();

    let correction = root.path().join("correction.json");
    fs::write(
        &correction,
        to_vec_pretty(&json!({
            "schemaVersion": 1,
            "repositoryRevision": state_record["repositoryRevision"],
            "corrections": [{
                "path": candidate["path"],
                "line": candidate["line"],
                "endLine": candidate["endLine"],
                "expression": candidate["expression"],
                "candidateRole": "faultInjection",
                "candidateDisposition": "excluded",
                "reason": "The assertion injects the first clone failure consumed by the later unwind observation."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let replay = thread::scope(|scope| {
        let (entered, waiting) = mpsc::channel();
        let (release, wait_for_release) = mpsc::channel();
        let operation = scope.spawn({
            let source_state = &source_state;
            let correction = &correction;
            let corrected_state = &corrected_state;
            move || {
                reinitialize(
                    source_state,
                    correction,
                    corrected_state,
                    &NoProcess,
                    &GatedNowClock {
                        entered,
                        release: wait_for_release,
                    },
                )
            }
        });
        waiting.recv().unwrap();
        let premature = next_batch(
            &corrected_state,
            &root.path().join("premature-batch.json"),
            1,
            &FixedClock,
        )
        .unwrap_err();
        assert!(premature.to_string().contains("Required audit file"));
        release.send(()).unwrap();
        from_str::<Value>(&operation.join().unwrap().unwrap()).unwrap()
    });
    assert_eq!(replay["replay"]["replayedCount"], 1);
    assert_eq!(replay["replay"]["remaining"], 0);
    assert_eq!(replay["replay"]["nextAction"], "report");
    assert_eq!(replay["nextAction"], "report");
    assert_eq!(replay["finalResponseAllowed"], false);
    assert!(replay["reinitialized"].get("nextAction").is_none());
    assert!(
        replay["reinitialized"]
            .get("finalResponseAllowed")
            .is_none()
    );
    assert!(replay["reinitialized"].get("directive").is_none());
    assert_eq!(
        replay["replay"]["excludedByCorrection"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let corrected_inventory: Value =
        from_slice(&fs::read(corrected_state.join("inventory.json")).unwrap()).unwrap();
    let corrected_journal: Value =
        from_slice(&fs::read(corrected_state.join("classifications.json")).unwrap()).unwrap();
    assert_eq!(
        corrected_inventory["assertions"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        corrected_journal["classifications"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        corrected_journal["classifications"][0]["assertionId"],
        corrected_inventory["assertions"][0]["id"]
    );
}

#[test]
fn intentional_incidental_requires_exact_test_comment_and_counts_as_a_label() {
    let root = unversioned_fixture_root();
    for (name, comment, expects_intentional) in [
        ("plain", "", false),
        (
            "documented",
            "// This white-box test intentionally depends on the private callback slot.\n",
            true,
        ),
    ] {
        let repository = root.path().join(format!("{name}-repository"));
        let state = root.path().join(format!("{name}-state"));
        fs::create_dir_all(repository.join("src")).unwrap();
        fs::write(
            repository.join("src/lib.rs"),
            format!("#[test]\nfn white_box() {{\n{comment}    assert!(private_slot());\n}}\n"),
        )
        .unwrap();
        initialize(&repository, &[], &state, &NoProcess, &FixedClock).unwrap();
        let batch_path = state.join("batch.json");
        let receipt: Value =
            from_str(&next_batch(&state, &batch_path, 1, &FixedClock).unwrap()).unwrap();
        let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
        let assertion = &batch["assertions"][0];
        let mut row = json!({
            "assertionId": assertion["id"],
            "actualOutcome": "The predicate observes a private callback slot.",

            "judgmentBasis": "predicateEvidence",
            "labels": [{
                "classification": "Incidental",
                "evidenceStatus": "Confirmed",
                "observedFact": "The predicate observes a private callback slot",
                "rationale": "No public contract promises the private slot.",
                "citationHandles": [],
                "incidentalReason": "The slot is private implementation mechanics.",
                "observationStrength": "presence"
            }],
            "callingTestIds": [],
            "testPerspectives": [],
        });
        if expects_intentional {
            let evidence: Value =
                from_str(&search(&state, "intentionally depends", None, 20, &FixedClock).unwrap())
                    .unwrap();
            row["labels"][0]["classification"] = json!("IntentionalIncidental");
            row["labels"][0]["citationHandles"] =
                json!([evidence["results"][0]["matches"][0]["evidenceHandle"]]);
        }
        let submission = state.join("submission.json");
        if expects_intentional {
            let mut missing_comment = row.clone();
            missing_comment["labels"][0]["citationHandles"] = json!([]);
            fs::write(
                &submission,
                to_vec_pretty(&json!({
                    "schemaVersion": 4,
                    "batchFingerprint": receipt["batchFingerprint"],
                    "rows": [missing_comment]
                }))
                .unwrap(),
            )
            .unwrap();
            let error = submit(
                &state,
                &batch_path,
                &submission,
                &state.join("missing-comment-next.json"),
                1,
                &FixedClock,
            )
            .unwrap_err();
            assert!(error.to_string().contains("IntentionalIncidental"));
        }
        fs::write(
            &submission,
            to_vec_pretty(&json!({
                "schemaVersion": 4,
                "batchFingerprint": receipt["batchFingerprint"],
                "rows": [row]
            }))
            .unwrap(),
        )
        .unwrap();
        let terminal = submit(
            &state,
            &batch_path,
            &submission,
            &state.join("next.json"),
            1,
            &FixedClock,
        )
        .unwrap();
        assert_eq!(
            from_str::<Value>(&terminal).unwrap()["nextAction"],
            "report"
        );
        let terminal = from_str::<Value>(&report(&state, &FixedClock).unwrap()).unwrap();
        assert_eq!(
            terminal["classificationCounts"]["IntentionalIncidental"]
                .as_u64()
                .unwrap_or_default(),
            u64::from(expects_intentional)
        );
        let details: Value =
            from_slice(&fs::read(terminal["detailsJsonPath"].as_str().unwrap()).unwrap()).unwrap();
        assert_eq!(
            details["assertionTrace"][0]["classification"]["labels"][0]["classification"],
            if expects_intentional {
                json!("IntentionalIncidental")
            } else {
                json!("Incidental")
            }
        );
    }
}

#[test]
fn intentional_incidental_requires_a_real_comment_span() {
    let root = unversioned_fixture_root();
    for (name, source, query, succeeds) in [
        (
            "bare-star",
            "#[test]\nfn white_box() {\n    *slot = status;\n    assert!(private_slot());\n}\n",
            "*slot",
            false,
        ),
        (
            "trailing-comment",
            "#[test]\nfn white_box() {\n    assert!(private_slot()); // intentionally depends on the private slot\n}\n",
            "intentionally depends",
            true,
        ),
    ] {
        let repository = root.path().join(format!("{name}-repository"));
        let state = root.path().join(format!("{name}-state"));
        fs::create_dir_all(repository.join("src")).unwrap();
        fs::write(repository.join("src/lib.rs"), source).unwrap();
        initialize(&repository, &[], &state, &NoProcess, &FixedClock).unwrap();
        let batch_path = state.join("batch.json");
        let receipt: Value =
            from_str(&next_batch(&state, &batch_path, 1, &FixedClock).unwrap()).unwrap();
        let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
        let evidence: Value =
            from_str(&search(&state, query, None, 20, &FixedClock).unwrap()).unwrap();
        let submission = state.join("submission.json");
        fs::write(
            &submission,
            to_vec_pretty(&json!({
                "schemaVersion": 4,
                "batchFingerprint": receipt["batchFingerprint"],
                "rows": [{
                    "assertionId": batch["assertions"][0]["id"],
                    "actualOutcome": "The predicate observes the private slot.",

                    "judgmentBasis": "predicateEvidence",
                    "labels": [{
                        "classification": "IntentionalIncidental",
                        "evidenceStatus": "Confirmed",
                        "observedFact": "The predicate observes the private slot",
                        "rationale": "A nearby test comment deliberately declares the private dependency.",
                        "citationHandles": [
                            evidence["results"][0]["matches"][0]["evidenceHandle"]
                        ],
                        "incidentalReason": "The slot is private implementation mechanics.",
                        "observationStrength": "presence"
                    }],
                    "callingTestIds": [],
                    "testPerspectives": [],
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let result = submit(
            &state,
            &batch_path,
            &submission,
            &state.join("next.json"),
            1,
            &FixedClock,
        );
        assert_eq!(result.is_ok(), succeeds, "{name}: {result:?}");
        if !succeeds {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("IntentionalIncidental")
            );
        }
    }
}

#[test]
fn compact_submission_reports_empty_citation_replacement() {
    let (_root, repository, state) = fixture(fixture_root());
    initialize_fixture(&repository, &state);
    let first_batch_path = state.join("first-batch.json");
    let first_receipt: Value =
        from_str(&next_batch(&state, &first_batch_path, 1, &FixedClock).unwrap()).unwrap();
    let first_batch: Value = from_slice(&fs::read(first_batch_path.clone()).unwrap()).unwrap();
    let first_id = first_batch["assertions"][0]["id"].clone();
    let handle =
        from_str::<Value>(&search(&state, "ready operation", None, 20, &FixedClock).unwrap())
            .unwrap()["results"][0]["matches"][0]["evidenceHandle"]
            .clone();
    let first_submission_path = state.join("first-submission.json");
    fs::write(
        &first_submission_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": first_receipt["batchFingerprint"],
            "rows": [{
                "assertionId": first_id,
                "actualOutcome": "The source check has a public promise.",

                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Documented",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The source check has a public promise",
                    "rationale": "The cited wording promises this behavior.",
                    "citationHandles": [handle],
                    "decisiveClause": "Returns whether the operation is ready.",
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [],
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let second_batch_path = state.join("second-batch.json");
    let second_receipt = submit(
        &state,
        &first_batch_path,
        &first_submission_path,
        &second_batch_path,
        1,
        &FixedClock,
    )
    .unwrap();
    let second_receipt: Value = from_str(&second_receipt).unwrap();
    let second_batch: Value = from_slice(&fs::read(second_batch_path.clone()).unwrap()).unwrap();
    let submission_path = state.join("empty-replacement.json");
    fs::write(
        &submission_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": second_receipt["nextBatch"]["batchFingerprint"],
            "rows": [{
                "assertionId": second_batch["assertions"][0]["id"],
                "reuseFrom": first_id,
                "judgmentBasis": "predicateEvidence",
                "equivalenceConfirmed": true,
                "labels": [{
                    "classification": "Documented",
                    "observedFact": "The source check has a public promise",
                    "citationHandles": []
                }],
                "callingTestIds": [],
                "testPerspectives": [],
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let error = submit(
        &state,
        &second_batch_path,
        &submission_path,
        &state.join("unwritten.json"),
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("Citation replacement"));
    assert!(error.to_string().contains("reuse from"));
    assert!(error.to_string().contains("citationHandles"));
}

#[test]
fn compare_reports_transition_and_caller_drift_without_selecting_a_winner() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let left = root.path().join("left");
    let right = root.path().join("right");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "#[cfg(test)]\nfn helper() { assert!(true); }\n#[test]\nfn checks() { let callback = helper; callback(); }\n",
    )
    .unwrap();
    fs::create_dir_all(repository.join("docs")).unwrap();
    fs::write(
        repository.join("docs/design.md"),
        "# CLI contract\n\nThe helper check is a public command behavior.\n",
    )
    .unwrap();
    let left_profile = contract_profile(root.path(), "left-policy");
    let right_profile = contract_profile(root.path(), "right-policy");
    let mut right_policy: Value = from_slice(&fs::read(&right_profile).unwrap()).unwrap();
    right_policy["authorities"][1]["admissible"] = json!(true);
    right_policy["authorities"][0]["purpose"] = json!("implementation");
    right_policy["authorities"][0]["documentationScope"] = json!("internal");
    fs::write(&right_profile, to_vec_pretty(&right_policy).unwrap()).unwrap();
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&left_profile),
        &left,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&right_profile),
        &right,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let inventory: Value = from_slice(&fs::read(left.join("inventory.json")).unwrap()).unwrap();
    let assertion_id = &inventory["assertions"][0]["id"];
    let test_id = &inventory["tests"][0]["id"];
    for (state, classification, status, reason) in [
        (
            &left,
            "Incidental",
            "Confirmed",
            Some("This checks only fixture state."),
        ),
        (&right, "Implicit", "Ambiguous", None),
    ] {
        let state_record: Value =
            from_slice(&fs::read(state.join("audit-state.json")).unwrap()).unwrap();
        let mut label = json!({
            "classification": classification,
            "evidenceStatus": status,
            "observedFact": "The predicate observes a boolean",
            "rationale": "This run's explanation is intentionally different.",
            "citations": [],
            "inspectedAuthorityRuleIds": ["publicDesign"],
            "missingPremise": "The inspected public clause does not explicitly promise this exact fact.",
            "observationStrength": "presence",
            "decisiveClause": null,
            "passingCounterexample": null,
            "incidentalReason": null
        });
        if let Some(reason) = reason {
            label["incidentalReason"] = json!(reason);
        }
        let mut labels = vec![label];
        if classification == "Implicit" {
            labels.push(json!({
                "classification": "Incidental",
                "evidenceStatus": "Confirmed",
                "observedFact": "The exact source predicate also constrains a private setup detail",
                "rationale": "The private setup detail is not promised by the public operation.",
                "citations": [],
                "inspectedAuthorityRuleIds": ["publicDesign"],
                "missingPremise": "The inspected public clause does not promise this setup detail.",
                "incidentalReason": "The setup detail is private test context.",
                "observationStrength": "exact",
                "decisiveClause": null,
                "passingCounterexample": null
            }));
        }
        let mut row = json!({
            "assertionId": assertion_id,
            "actualOutcome": "The predicate observes a boolean.",
            "judgmentBasis": "predicateEvidence",
            "labels": labels,
            "callingTestIds": [test_id],
            "testPerspectives": [{
                "testId": test_id,
                "subjectScopeId": "repository",
                "perspective": "external"
            }],
        });
        if classification == "Implicit" {
            row["reviewReason"] = json!(
                "Documentation clarification: Clarify whether the inspected public clause promises this boolean."
            );
        }
        let path = state.join("classification.json");
        fs::write(
            &path,
            to_vec_pretty(&json!({
                "schemaVersion": 4,
                "auditId": state_record["auditId"],
                "snapshotSha256": state_record["snapshotSha256"],
                "assertions": [row]
            }))
            .unwrap(),
        )
        .unwrap();
        record_batch(state, &path, &FixedClock).unwrap();
    }
    let incomplete = compare(&left, &right, &FixedClock).unwrap_err();
    assert!(
        incomplete
            .to_string()
            .contains("awaiting counterexample review")
    );
    retain_semantic_review(&left);
    retain_semantic_review(&right);
    let comparison: Value = from_str(&compare(&left, &right, &FixedClock).unwrap()).unwrap();
    assert_eq!(comparison["schemaVersion"], 7);
    assert_eq!(comparison["comparableContent"], true);
    assert_eq!(comparison["sameContractProfile"], false);
    assert_eq!(comparison["authorityPolicyDifferenceCount"], 3);
    assert!(
        comparison["authorityPolicyDifferences"]
            .as_array()
            .unwrap()
            .iter()
            .any(|difference| difference["pathPrefix"] == "src/")
    );
    assert!(
        comparison["authorityPolicyDifferences"]
            .as_array()
            .unwrap()
            .iter()
            .any(|difference| {
                difference["left"]
                    .as_object()
                    .is_some_and(|left| left.get("purpose") == Some(&json!("behavioralDesign")))
            })
    );
    assert!(
        comparison["authorityPolicyDifferences"]
            .as_array()
            .unwrap()
            .iter()
            .any(|difference| {
                difference["right"]
                    .as_object()
                    .is_some_and(|right| right.get("purpose") == Some(&json!("implementation")))
            })
    );
    assert_eq!(comparison["matchedAssertionCount"], 1);
    assert_eq!(comparison["exactLabelAgreementRate"], 0.0);
    // Right transitioned to Implicit and therefore carries a required reviewReason.
    assert_eq!(comparison["changedReviewReasonCount"], 1);
    assert!(
        comparison["noCountedAssertionTests"]["both"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(comparison["transitionMatrix"].as_array().unwrap().len(), 1);
    assert_eq!(
        comparison["transitionMatrix"][0],
        json!({"left":"Incidental","right":"Implicit+Incidental","count":1})
    );
    assert!(
        comparison["reviewQueue"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| {
                item["kind"] == "contractProfileMismatch" && item["priority"] == "high"
            })
    );
}

#[test]
fn profile_initialization_rejects_unknown_or_unmatched_source_roles() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "/// A documented operation.\npub fn operation() {}\n",
    )
    .unwrap();
    let profile = root.path().join("profile.json");
    fs::write(
        &profile,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "library",
            "interface": "Rust API",
            "audience": "Rust callers",
            "entryPoints": ["operation"],
            "internalSurfaces": [],
            "subjectScopes": [{"id": "repository", "pathPrefix": "."}],
            "authorities": [{
                "id": "unsupportedRole",
                "pathPrefix": "src/",
                "interface": "Rust API",
                "purpose": "behavioralDesign",
                    "documentationScope": "external", "subjectScopeIds": ["repository"],
                "sourceRoles": ["publicApiDocumentation"],
                "admissible": true,
                "authority": "Public behavior",
                "scope": "Operation docs"
            }],
            "unresolved": []
        }))
        .unwrap(),
    )
    .unwrap();
    let error = initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &root.path().join("unsupported"),
        &NoProcess,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("unsupported source role"));

    fs::write(
        &profile,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "library",
            "interface": "Rust API",
            "audience": "Rust callers",
            "entryPoints": ["operation"],
            "internalSurfaces": [],
            "subjectScopes": [{"id": "repository", "pathPrefix": "."}],
            "authorities": [{
                "id": "unmatchedRole",
                "pathPrefix": "src/",
                "interface": "Rust API",
                "purpose": "behavioralDesign",
                    "documentationScope": "external", "subjectScopeIds": ["repository"],
                "sourceRoles": ["rustModuleDoc"],
                "admissible": true,
                "authority": "Public behavior",
                "scope": "Operation docs"
            }],
            "unresolved": []
        }))
        .unwrap(),
    )
    .unwrap();
    let error = initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &root.path().join("unmatched"),
        &NoProcess,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("does not match any indexed source")
    );
    assert!(
        error
            .to_string()
            .contains("roles available under that path: rustPublicItemDoc, sourceLine")
    );
}

#[test]
fn profile_without_authorities_accepts_explicit_missing_premise() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("tests")).unwrap();
    fs::write(
        repository.join("tests/check.rs"),
        "#[test]\nfn checks() { assert!(true); }\n",
    )
    .unwrap();
    let profile = root.path().join("profile.json");
    fs::write(
        &profile,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "undocumented",
            "interface": "test command",
            "audience": "command users",
            "entryPoints": ["command"],
            "internalSurfaces": ["tests/"],
            "subjectScopes": [{"id": "repository", "pathPrefix": "."}],
            "authorities": [],
            "unresolved": ["No admissible behavioral authority is available."]
        }))
        .unwrap(),
    )
    .unwrap();
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let batch_receipt: Value =
        from_str(&next_batch(&state, &state.join("batch.json"), 1, &FixedClock).unwrap()).unwrap();
    let batch: Value =
        from_slice(&fs::read(batch_receipt["batchPath"].as_str().unwrap()).unwrap()).unwrap();
    let submission = state.join("submission.json");
    fs::write(
        &submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": batch_receipt["batchFingerprint"],
            "rows": [{
                "assertionId": batch["assertions"][0]["id"],
                "actualOutcome": "The predicate observes a test-local constant.",
                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Incidental",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The predicate observes a test-local constant",
                    "rationale": "No profile authority can supply a public premise for this fact.",
                    "citationHandles": [],
                    "inspectedAuthorityRuleIds": [],
                    "missingPremise": "No public clause promises the test-local constant.",
                    "incidentalReason": "The observed constant is not governed by a public interface.",
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [{
                    "testId": batch["assertions"][0]["containingTestId"],
                    "subjectScopeId": "repository",
                    "perspective": "internal"
                }],
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    submit(
        &state,
        Path::new(batch_receipt["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("next.json"),
        1,
        &FixedClock,
    )
    .unwrap();
}

#[test]
fn evidence_eligibility_follows_caller_subject_perspective() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    fs::create_dir_all(repository.join("docs")).unwrap();
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::create_dir_all(repository.join("child/src")).unwrap();
    fs::write(
        repository.join("docs/public.md"),
        "# Public contract\n\nThe operation returns the documented value.\n",
    )
    .unwrap();
    fs::write(
        repository.join("docs/internal.md"),
        "# Internal contract\n\nInternal callers require the private value.\n",
    )
    .unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "\nfn internal_only() {\n    assert!(value());\n}\n\nfn shared() {\n    assert!(value());\n}\n\n#[test]\nfn internal_test() {\n    internal_only();\n    shared();\n}\n\n#[test]\nfn external_test() {\n    shared();\n}\n",
    )
    .unwrap();
    fs::write(
        repository.join("child/src/lib.rs"),
        "#[test]\nfn child_contract() { assert!(true); }\n#[test]\nfn child_uncertain() { assert!(false); }\n",
    )
    .unwrap();
    let profile_path = root.path().join("profile.json");
    fs::write(
        &profile_path,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "hierarchical",
            "interface": "library",
            "audience": "library callers",
            "entryPoints": ["public API"],
            "internalSurfaces": ["src/"],
            "subjectScopes": [
                {"id": "repository", "pathPrefix": "."},
                {"id": "child", "pathPrefix": "child/"}
            ],
            "authorities": [
                {
                    "id": "publicRoot",
                    "pathPrefix": "docs/public.md",
                    "interface": "library",
                    "purpose": "behavioralDesign",
                    "documentationScope": "external",
                    "subjectScopeIds": ["repository"],
                    "sourceRoles": ["markdownDocumentation"],
                    "admissible": true,
                    "authority": "public root contract",
                    "scope": "all descendant projects"
                },
                {
                    "id": "internalChild",
                    "pathPrefix": "docs/internal.md",
                    "interface": "library",
                    "purpose": "behavioralDesign",
                    "documentationScope": "internal",
                    "subjectScopeIds": ["repository"],
                    "sourceRoles": ["markdownDocumentation"],
                    "admissible": true,
                    "authority": "private child implementation contract",
                    "scope": "child internals"
                }

            ],
            "unresolved": []
        }))
        .unwrap(),
    )
    .unwrap();
    let state = root.path().join("state");
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile_path),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let public_search: Value = from_str(
        &search(
            &state,
            "documented value",
            Some("documentation"),
            10,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let internal_search: Value = from_str(
        &search(
            &state,
            "private value",
            Some("documentation"),
            10,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let public_handle = public_search["results"][0]["matches"][0]["evidenceHandle"].clone();
    let internal_handle = internal_search["results"][0]["matches"][0]["evidenceHandle"].clone();

    let (next, batch) = export_batch_records(&state, 4);
    let assertions = batch["assertions"].as_array().unwrap();
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    let test_id_by_name = |name: &str| {
        inventory["tests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|test| test["name"] == name)
            .unwrap()["id"]
            .as_str()
            .unwrap()
    };
    let internal_test_id = test_id_by_name("internal_test");
    let external_test_id = test_id_by_name("external_test");
    let child_contract_id = test_id_by_name("child_contract");
    let child_uncertain_id = test_id_by_name("child_uncertain");
    let assertion = |path: &str, expression: &str, expected_callers: &[&str]| {
        assertions
            .iter()
            .find(|assertion| {
                let callers = assertion["callingTestIds"].as_array().unwrap();
                assertion["path"] == path
                    && assertion["expression"]
                        .as_str()
                        .is_some_and(|actual| actual.contains(expression))
                    && callers.len() == expected_callers.len()
                    && expected_callers
                        .iter()
                        .all(|expected| callers.iter().any(|actual| actual == expected))
            })
            .unwrap()
    };
    let internal = assertion("src/lib.rs", "assert!(value())", &[internal_test_id]);
    let mixed = assertion(
        "src/lib.rs",
        "assert!(value())",
        &[internal_test_id, external_test_id],
    );
    let child = assertion("child/src/lib.rs", "assert!(true)", &[]);
    let ambiguous = assertion("child/src/lib.rs", "assert!(false)", &[]);
    assert_eq!(child["containingTestId"], child_contract_id);
    assert_eq!(ambiguous["containingTestId"], child_uncertain_id);
    let internal_row = json!({
        "assertionId": internal["id"],
        "actualOutcome": "Internal callers observe the private value.",
        "judgmentBasis": "predicateEvidence",
        "labels": [{
            "classification": "Documented",
            "evidenceStatus": "Confirmed",
            "observedFact": "The internal predicate observes the private value",
            "rationale": "The internal implementation contract governs this observation.",
            "citationHandles": [internal_handle],
            "decisiveClause": "Internal callers require the private value.",
            "observationStrength": "exact"
        }],
        "callingTestIds": [],
        "testPerspectives": [{
            "testId": internal_test_id,
            "subjectScopeId": "repository",
            "perspective": "internal"
        }]
    });
    let mut mixed_row = json!({
        "assertionId": mixed["id"],
        "actualOutcome": "Both callers observe the shared value.",
        "judgmentBasis": "predicateEvidence",
        "labels": [{
            "classification": "Documented",
            "evidenceStatus": "Confirmed",
            "observedFact": "Both callers observe the shared value",
            "rationale": "The cited contract governs the shared observation.",
            "citationHandles": [internal_handle],
            "decisiveClause": "Internal callers require the private value.",
            "observationStrength": "exact"
        }],
        "callingTestIds": [],
        "testPerspectives": [
            {
                "testId": internal_test_id,
                "subjectScopeId": "repository",
                "perspective": "internal"
            },
            {
                "testId": external_test_id,
                "subjectScopeId": "repository",
                "perspective": "external"
            }
        ]
    });
    let child_row = json!({
        "assertionId": child["id"],
        "actualOutcome": "The child project observes its documented result.",
        "judgmentBasis": "predicateEvidence",
        "labels": [{
            "classification": "Documented",
            "evidenceStatus": "Confirmed",
            "observedFact": "The child project observes the documented result",
            "rationale": "The repository-level external authority applies hierarchically to the child subject.",
            "citationHandles": [public_handle],
            "decisiveClause": "The operation returns the documented value.",
            "observationStrength": "exact"
        }],
        "callingTestIds": [],
        "testPerspectives": [{
                "testId": child["containingTestId"],
                "subjectScopeId": "child",
                "perspective": "external"
        }]
    });
    let ambiguous_row = json!({
        "assertionId": ambiguous["id"],
        "actualOutcome": "The child predicate observes an unresolved test boundary.",
        "judgmentBasis": "predicateEvidence",
        "labels": [{
            "classification": "Implicit",
            "evidenceStatus": "Ambiguous",
            "observedFact": "The boundary between internal and external child behavior is unresolved",
            "rationale": "Available platform and repository context do not establish the tested subject perspective.",
            "citationHandles": [],
            "inspectedAuthorityRuleIds": ["publicRoot", "internalChild"],
            "missingPremise": "No applicable clause resolves the child test's perspective.",
            "observationStrength": "exact"
        }],
        "callingTestIds": [],
        "testPerspectives": [{
                "testId": ambiguous["containingTestId"],
                "subjectScopeId": "child",
                "perspective": "unresolved"
        }],
        "reviewReason": "Documentation clarification: Clarify whether this child test exercises an internal or external boundary."
    });
    let submission = write_receipt_submission(
        &state,
        &next,
        &json!([internal_row, mixed_row.clone(), child_row, ambiguous_row]),
    );
    let error = submit(
        &state,
        Path::new(next["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("rejected.json"),
        4,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("admissible authority citation")
            || error
                .to_string()
                .contains("authoritative normative citation")
            || error.to_string().contains("no decisive eligible citation"),
        "{error}"
    );

    mixed_row["labels"][0]["citationHandles"] = json!([internal_handle, public_handle]);
    mixed_row["labels"][0]["decisiveClause"] = json!("The operation returns the documented value.");
    mixed_row["labels"][0]["citationDecisiveClauses"] = json!([
        "Internal callers require the private value.",
        "The operation returns the documented value."
    ]);
    mixed_row["labels"][0]["citationDecisiveClauses"][0] =
        json!("The operation returns the documented value.");
    write_receipt_submission(
        &state,
        &next,
        &json!([
            internal_row,
            mixed_row.clone(),
            child_row,
            ambiguous_row
        ]),
    );
    let error = submit(
        &state,
        Path::new(next["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("misbound.json"),
        4,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("citationDecisiveClauses[0]"),
        "{error}"
    );
    mixed_row["labels"][0]["citationDecisiveClauses"][0] =
        json!("Internal callers require the private value.");
    write_receipt_submission(
        &state,
        &next,
        &json!([internal_row, mixed_row, child_row, ambiguous_row]),
    );
    submit(
        &state,
        Path::new(next["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("after.json"),
        4,
        &FixedClock,
    )
    .unwrap();

    let replay_path = state.join("replay.json");
    let replay = fs::read(&submission).unwrap();
    fs::write(&replay_path, replay).unwrap();
    let _ = submit(
        &state,
        Path::new(next["batchPath"].as_str().unwrap()),
        &replay_path,
        &state.join("replay-next.json"),
        4,
        &FixedClock,
    )
    .unwrap();
}

#[test]
fn schemas_are_normative_only_through_explicit_schema_authorities() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("tests")).unwrap();
    fs::create_dir_all(repository.join("schemas")).unwrap();
    fs::write(
        repository.join("tests/check.rs"),
        "#[test]\nfn external_check() { assert!(true); }\n#[test]\nfn internal_check() { assert!(false); }\n",
    )
    .unwrap();
    fs::write(
        repository.join("schemas/public.schema.json"),
        "{\n  \"required\": [\"public\"]\n}\n",
    )
    .unwrap();
    fs::write(
        repository.join("schemas/internal.schema.json"),
        "{\n  \"required\": [\"internal\"]\n}\n",
    )
    .unwrap();
    let profile = root.path().join("schema-profile.json");
    fs::write(
        &profile,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "schemas",
            "interface": "format",
            "audience": "format consumers",
            "entryPoints": ["schemas"],
            "internalSurfaces": [],
            "subjectScopes": [{"id": "format", "pathPrefix": "."}],
            "authorities": [
                {
                    "id": "publicSchema",
                    "pathPrefix": "schemas/public.schema.json",
                    "interface": "format",
                    "purpose": "schema",
                    "documentationScope": "external",
                    "subjectScopeIds": ["format"],
                    "sourceRoles": ["sourceLine"],
                    "admissible": true,
                    "authority": "external format schema",
                    "scope": "external documents"
                },
                {
                    "id": "internalSchema",
                    "pathPrefix": "schemas/internal.schema.json",
                    "interface": "format",
                    "purpose": "schema",
                    "documentationScope": "internal",
                    "subjectScopeIds": ["format"],
                    "sourceRoles": ["sourceLine"],
                    "admissible": true,
                    "authority": "internal format schema",
                    "scope": "internal documents"
                },
                {
                    "id": "ordinarySource",
                    "pathPrefix": "tests/check.rs",
                    "interface": "format",
                    "purpose": "schema",
                    "documentationScope": "internal",
                    "subjectScopeIds": ["format"],
                    "sourceRoles": ["sourceLine"],
                    "admissible": true,
                    "authority": "ordinary Rust source is not a schema",
                    "scope": "negative control"
                }
            ],
            "unresolved": []
        }))
        .unwrap(),
    )
    .unwrap();
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let public_search: Value =
        from_str(&search(&state, "required", None, 10, &FixedClock).unwrap()).unwrap();
    let public_handle = public_search["results"][0]["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == "schemas/public.schema.json")
        .unwrap()["evidenceHandle"]
        .clone();
    let internal_handle = public_search["results"][0]["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == "schemas/internal.schema.json")
        .unwrap()["evidenceHandle"]
        .clone();
    let (next, batch) = export_batch_records(&state, 2);
    let rows = batch["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|assertion| {
            let internal = assertion["expression"]
                .as_str()
                .is_some_and(|expression| expression.contains("false"));
            json!({
                "assertionId": assertion["id"],
                "actualOutcome": "The test observes the declared format value.",
                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Documented",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The predicate observes the format's required value",
                    "rationale": "An explicitly admitted format schema governs this declaration.",
                    "citationHandles": [if internal { internal_handle.clone() } else { public_handle.clone() }],
                    "decisiveClause": if internal { "\"required\": [\"internal\"]" } else { "\"required\": [\"public\"]" },
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [{
                    "testId": assertion["containingTestId"],
                    "subjectScopeId": "format",
                    "perspective": if internal { "internal" } else { "external" }
                }]
            })
        })
        .collect::<Vec<_>>();
    let submission = write_receipt_submission(&state, &next, &json!(rows));
    submit(
        &state,
        Path::new(next["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("next.json"),
        2,
        &FixedClock,
    )
    .unwrap();

    let invalid_state = root.path().join("invalid-state");
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &invalid_state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let ordinary_search: Value =
        from_str(&search(&invalid_state, "external_check", None, 10, &FixedClock).unwrap())
            .unwrap();
    let ordinary_handle = ordinary_search["results"][0]["matches"][0]["evidenceHandle"].clone();
    let next: Value = from_str(
        &next_batch(
            &invalid_state,
            &invalid_state.join("batch.json"),
            1,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let batch: Value = from_slice(&fs::read(next["batchPath"].as_str().unwrap()).unwrap()).unwrap();
    let assertion = &batch["assertions"][0];
    fs::write(
        &submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": next["batchFingerprint"],
            "rows": [{
                "assertionId": assertion["id"],
                "actualOutcome": "The test observes ordinary implementation syntax.",
                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Documented",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The Rust test declaration governs itself",
                    "rationale": "This negative control attempts to treat ordinary source as schema.",
                    "citationHandles": [ordinary_handle],
                    "decisiveClause": "external_check",
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [{
                    "testId": assertion["containingTestId"],
                    "subjectScopeId": "format",
                    "perspective": "internal"
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let error = submit(
        &invalid_state,
        Path::new(next["batchPath"].as_str().unwrap()),
        &submission,
        &invalid_state.join("rejected.json"),
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("admissible authority citation")
            || error
                .to_string()
                .contains("examples alone are illustrative")
            || error.to_string().contains("no decisive eligible citation"),
        "{error}"
    );

    let non_schema_state = root.path().join("non-schema-state");
    let non_schema_profile = root.path().join("non-schema-profile.json");
    let mut profile_value: Value = from_slice(&fs::read(&profile).unwrap()).unwrap();
    let public_rule = profile_value["authorities"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|rule| rule["id"] == "publicSchema")
        .unwrap();
    public_rule["purpose"] = json!("behavioralDesign");
    fs::write(&non_schema_profile, to_vec_pretty(&profile_value).unwrap()).unwrap();
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&non_schema_profile),
        &non_schema_state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let non_schema_search: Value = from_str(
        &search(
            &non_schema_state,
            "\"required\": [\"public\"]",
            None,
            10,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let non_schema_handle = non_schema_search["results"][0]["matches"][0]["evidenceHandle"].clone();
    let (non_schema_receipt, non_schema_batch) = export_batch_records(&non_schema_state, 1);
    let non_schema_assertion = &non_schema_batch["assertions"][0];
    let non_schema_submission = write_receipt_submission(
        &non_schema_state,
        &non_schema_receipt,
        &json!([{
            "assertionId": non_schema_assertion["id"],
            "actualOutcome": "The test observes a required JSON value.",
            "judgmentBasis": "predicateEvidence",
            "labels": [{
                "classification": "Documented",
                "evidenceStatus": "Confirmed",
                "observedFact": "The predicate observes a required JSON value",
                "rationale": "The negative control uses JSON syntax through a non-schema rule.",
                "citationHandles": [non_schema_handle],
                "decisiveClause": "\"required\": [\"public\"]",
                "observationStrength": "exact"
            }],
            "callingTestIds": [],
            "testPerspectives": [{
                "testId": non_schema_assertion["containingTestId"],
                "subjectScopeId": "format",
                "perspective": "external"
            }]
        }]),
    );
    let error = submit(
        &non_schema_state,
        Path::new(non_schema_receipt["batchPath"].as_str().unwrap()),
        &non_schema_submission,
        &non_schema_state.join("rejected.json"),
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("admissible authority citation")
            || error
                .to_string()
                .contains("authoritative normative citation")
            || error
                .to_string()
                .contains("examples alone are illustrative")
            || error.to_string().contains("no decisive eligible citation"),
        "{error}"
    );
}

#[test]
fn rustdoc_private_prose_requires_internal_perspective() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "/// Public contract.\npub fn public() {}\n\n/// Private implementation contract.\nfn private() {}\n\n#[test]\nfn checks_private() { assert!(private()); }\n",
    )
    .unwrap();
    let profile = root.path().join("profile.json");
    fs::write(
        &profile,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "rust visibility",
            "interface": "Rust API",
            "audience": "Rust callers",
            "entryPoints": ["public"],
            "internalSurfaces": ["src/"],
            "subjectScopes": [{"id": "library", "pathPrefix": "."}],
            "authorities": [
                {
                    "id": "publicDocs",
                    "pathPrefix": "src/",
                    "interface": "Rust API",
                    "purpose": "behavioralDesign",
                    "documentationScope": "internal",
                    "subjectScopeIds": ["library"],
                    "sourceRoles": ["rustItemDoc"],
                    "admissible": true,
                    "authority": "Internal Rust behavioral prose",
                    "scope": "private source"
                }
            ],
            "unresolved": []
        }))
        .unwrap(),
    )
    .unwrap();
    let valid_profile: Value = from_slice(&fs::read(&profile).unwrap()).unwrap();
    let mut invalid_profile = valid_profile.clone();
    invalid_profile["authorities"][0]["documentationScope"] = json!("external");
    fs::write(&profile, to_vec_pretty(&invalid_profile).unwrap()).unwrap();
    let error = initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("private Rustdoc roles"));

    invalid_profile["authorities"][0]["documentationScope"] = json!("internal");
    invalid_profile["authorities"][0]["purpose"] = json!("implementation");
    invalid_profile["authorities"][0]["documentationScope"] = json!("external");
    invalid_profile["authorities"][0]["sourceRoles"] = json!(["markdownDocumentation"]);
    fs::write(&profile, to_vec_pretty(&invalid_profile).unwrap()).unwrap();
    let error = initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("implementation purpose"));

    let mut accepted_profile = valid_profile;
    accepted_profile["authorities"][0]["purpose"] = json!("implementation");
    fs::write(&profile, to_vec_pretty(&accepted_profile).unwrap()).unwrap();
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let search_result: Value = from_str(
        &search(
            &state,
            "Private implementation contract",
            Some("documentation"),
            10,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let citation = search_result["results"][0]["matches"][0]["evidenceHandle"].clone();
    let next: Value =
        from_str(&next_batch(&state, &state.join("batch.json"), 1, &FixedClock).unwrap()).unwrap();
    let batch: Value = from_slice(&fs::read(next["batchPath"].as_str().unwrap()).unwrap()).unwrap();
    let assertion = &batch["assertions"][0];
    let mut row = json!({
        "assertionId": assertion["id"],
        "actualOutcome": "The test observes the private contract.",
        "judgmentBasis": "predicateEvidence",
        "labels": [{
            "classification": "Documented",
            "evidenceStatus": "Confirmed",
            "observedFact": "The test observes private implementation behavior",
            "rationale": "The cited private prose governs the checked behavior.",
            "citationHandles": [citation],
            "decisiveClause": "Private implementation contract.",
            "observationStrength": "exact"
        }],
        "callingTestIds": [],
        "testPerspectives": [{
            "testId": assertion["containingTestId"],
            "subjectScopeId": "library",
            "perspective": "external"
        }]
    });
    let submission = state.join("submission.json");
    let write_submission = |row: &Value| {
        fs::write(
            &submission,
            to_vec_pretty(&json!({
                "schemaVersion": 4,
                "batchFingerprint": next["batchFingerprint"],
                "rows": [row]
            }))
            .unwrap(),
        )
        .unwrap();
    };
    write_submission(&row);
    let error = submit(
        &state,
        Path::new(next["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("rejected.json"),
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("no decisive eligible citation"),
        "{error}"
    );
    row["labels"][0]["decisiveClause"] = json!("Absent primary clause.");
    write_submission(&row);
    let error = submit(
        &state,
        Path::new(next["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("uncited.json"),
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("decisiveClause"));
    row["labels"][0]["decisiveClause"] = json!("Private implementation contract.");
    row["testPerspectives"][0]["perspective"] = json!("internal");
    write_submission(&row);
    submit(
        &state,
        Path::new(next["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("accepted.json"),
        1,
        &FixedClock,
    )
    .unwrap();
}

#[test]
fn private_inline_module_docs_are_internal_normative_evidence() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "mod hidden {\n    //! Internal hidden-module contract.\n}\n\n#[test]\nfn checks_hidden() { assert!(true); }\n",
    )
    .unwrap();
    let profile = root.path().join("profile.json");
    fs::write(
        &profile,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "private module",
            "interface": "internal module",
            "audience": "maintainers",
            "entryPoints": ["hidden"],
            "internalSurfaces": ["src/"],
            "subjectScopes": [{"id": "library", "pathPrefix": "."}],
            "authorities": [{
                "id": "internalDesign",
                "pathPrefix": "src/",
                "interface": "internal module",
                "purpose": "behavioralDesign",
                "documentationScope": "internal",
                "subjectScopeIds": ["library"],
                "sourceRoles": ["rustPrivateModuleDoc"],
                "admissible": true,
                "authority": "private module behavior",
                "scope": "maintainer behavior"
            }],
            "unresolved": []
        }))
        .unwrap(),
    )
    .unwrap();
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let evidence: Value = from_str(
        &search(
            &state,
            "Internal hidden-module contract",
            Some("documentation"),
            10,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let handle = evidence["results"][0]["matches"][0]["evidenceHandle"].clone();
    let next: Value =
        from_str(&next_batch(&state, &state.join("batch.json"), 1, &FixedClock).unwrap()).unwrap();
    let batch: Value = from_slice(&fs::read(next["batchPath"].as_str().unwrap()).unwrap()).unwrap();
    let assertion = &batch["assertions"][0];
    let submission = state.join("submission.json");
    fs::write(
        &submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": next["batchFingerprint"],
            "rows": [{
                "assertionId": assertion["id"],
                "actualOutcome": "The internal test observes the hidden-module behavior.",
                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Documented",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The test observes the private module contract",
                    "rationale": "The explicitly internal authority governs this private module.",
                    "citationHandles": [handle],
                    "decisiveClause": "Internal hidden-module contract.",
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [{
                    "testId": assertion["containingTestId"],
                    "subjectScopeId": "library",
                    "perspective": "internal"
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    submit(
        &state,
        Path::new(next["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("next.json"),
        1,
        &FixedClock,
    )
    .unwrap();
}

#[test]
fn profiles_enforce_authority_observation_strength_and_candidate_roles() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::create_dir_all(repository.join("docs")).unwrap();
    fs::write(
        repository.join("docs/design.md"),
        "# CLI output\n\nThe CLI header must contain the literal ID label. The session ID must occupy the first output column.\n",
    )
    .unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        r#"pub fn render() -> String { "ID\t4".to_owned() }
pub fn api_value() -> Option<u32> { Some(4) }

#[test]
fn weak_heading() { assert!(render().contains("ID")); }

#[test]
fn mixed_layout() { assert_eq!(render(), "ID\t4"); }

#[test]
fn candidate_value() { api_value().expect("present"); }
"#,
    )
    .unwrap();
    let profile = contract_profile(root.path(), "dure-cli");
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let batch_path = state.join("batch-01.json");
    let batch_receipt: Value =
        from_str(&next_batch(&state, &batch_path, 3, &FixedClock).unwrap()).unwrap();
    let batch: Value =
        from_slice(&fs::read(batch_receipt["batchPath"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(batch["contractProfile"]["name"], "dure-cli");
    let display = fs::read_to_string(batch_receipt["displayPath"].as_str().unwrap()).unwrap();
    assert!(display.contains("entry points: cli"));
    assert!(display.contains("internal surfaces: src/"));
    let assertions = batch["assertions"].as_array().unwrap();
    let assertion_id = |text: &str| {
        assertions
            .iter()
            .find(|row| row["expression"].as_str().unwrap().contains(text))
            .unwrap()["id"]
            .clone()
    };
    let public_search: Value = from_str(
        &search_many(
            &state,
            &["literal ID label".to_owned()],
            None,
            10,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let private_search: Value = from_str(
        &search_many(&state, &["pub fn render".to_owned()], None, 10, &FixedClock).unwrap(),
    )
    .unwrap();
    let public_handle = public_search["results"][0]["matches"][0]["evidenceHandle"].clone();
    let private_handle = private_search["results"][0]["matches"][0]["evidenceHandle"].clone();
    let mut rows = json!([
        {
            "assertionId": assertion_id("contains(\"ID\")"),
            "actualOutcome": "The rendered output contains the ID label.",

            "judgmentBasis": "predicateEvidence",
            "labels": [{
                "classification": "Documented",
                "evidenceStatus": "Confirmed",
                "observedFact": "The output contains the documented ID label",
                "rationale": "The public CLI contract requires the header label, but the substring observation does not prove its position.",
                "citationHandles": [public_handle],
                "decisiveClause": "The CLI header must contain the literal ID label.",
                "observationStrength": "substring",
                "passingCounterexample": "A diagnostic line outside the header contains ID while the header remains wrong."
            }],
            "callingTestIds": [],
            "testPerspectives": [],
        },
        {
            "assertionId": assertion_id("assert_eq!(render()"),
            "actualOutcome": "The exact rendered string contains the required first-column ID and a specific separator.",

            "judgmentBasis": "predicateEvidence",
            "labels": [
                {
                    "classification": "Documented",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The rendered value places the required session ID in the first output column",
                    "rationale": "The public CLI contract requires the first-column session ID.",
                    "citationHandles": [public_handle],
                    "decisiveClause": "The session ID must occupy the first output column.",
                    "observationStrength": "exact"
                },
                {
                    "classification": "Incidental",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The exact rendered value uses a tab separator",
                    "rationale": "The exact tab separator is an implementation choice.",
                    "citationHandles": [],
                    "inspectedAuthorityRuleIds": ["publicDesign"],
                    "missingPremise": "The public contract does not require a tab separator.",
                    "incidentalReason": "The exact tab-separated layout is an undocumented detail.",
                    "observationStrength": "exact"
                }
            ],
            "callingTestIds": [],
            "testPerspectives": [],
        },
        {
            "assertionId": assertion_id("api_value().expect"),
            "actualOutcome": "The returned optional value is present.",

            "judgmentBasis": "predicateEvidence",
            "labels": [{
                "classification": "Incidental",
                "evidenceStatus": "Confirmed",
                "observedFact": "The private helper result is present",
                "rationale": "This helper result demonstrates availability in the test setup, not a separate documented CLI promise.",
                "citationHandles": [],
                "inspectedAuthorityRuleIds": ["publicDesign"],
                "missingPremise": "The public contract does not promise this private helper result.",
                "incidentalReason": "Presence of the private helper result is fixture context.",
                "observationStrength": "presence"
            }],
            "callingTestIds": [],
            "testPerspectives": [],
            "candidateRole": "observation",
            "candidateDisposition": "included"
        }
    ]);
    populate_test_perspectives(&mut rows, &batch, "internal");
    let submission = state.join("submission.json");
    let write_submission = |rows: &Value| {
        fs::write(
            &submission,
            to_vec_pretty(&json!({
                "schemaVersion": 4,
                "batchFingerprint": batch_receipt["batchFingerprint"],
                "rows": rows
            }))
            .unwrap(),
        )
        .unwrap();
    };
    rows[0]["labels"][0]["passingCounterexample"] = Value::Null;
    write_submission(&rows);
    let error = submit(
        &state,
        Path::new(batch_receipt["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("invalid-counterexample.json"),
        3,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("passingCounterexample"));

    rows[0]["labels"][0]["passingCounterexample"] =
        json!("A non-header line contains ID while the header remains wrong.");
    rows[0]["labels"][0]["citationHandles"] = json!([private_handle]);
    rows[0]["labels"][0]["decisiveClause"] = json!("pub fn render() -> String");
    rows[0]["labels"][0]["observationStrength"] = json!("exact");
    write_submission(&rows);
    let error = submit(
        &state,
        Path::new(batch_receipt["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("invalid-authority.json"),
        3,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("admissible authority")
            || error.to_string().contains("authoritative normative clause")
            || error
                .to_string()
                .contains("authoritative normative citation")
            || error.to_string().contains("no decisive eligible citation"),
        "{error}"
    );

    rows[0]["labels"][0]["citationHandles"] = json!([public_handle]);
    rows[0]["labels"][0]["decisiveClause"] =
        json!("The CLI header must contain the literal ID label.");
    rows[0]["labels"][0]["observationStrength"] = json!("substring");
    write_submission(&rows);
    submit(
        &state,
        Path::new(batch_receipt["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("batch-02.json"),
        3,
        &FixedClock,
    )
    .unwrap();
    let review_receipt: Value = from_str(&report(&state, &FixedClock).unwrap()).unwrap();
    assert_eq!(review_receipt["nextAction"], "reviewCounterexamples");
    assert!(!review_receipt["finalResponseAllowed"].as_bool().unwrap());
    let review_details: Value =
        from_slice(&fs::read(review_receipt["detailsJsonPath"].as_str().unwrap()).unwrap())
            .unwrap();
    let sample = review_details["consistencyDiagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|diagnostic| diagnostic["kind"] == "counterexampleReviewSample")
        .unwrap();
    let semantic_review = state.join("semantic-review-input.json");
    let state_record: Value =
        from_slice(&fs::read(state.join("audit-state.json")).unwrap()).unwrap();
    fs::write(
        &semantic_review,
        to_vec_pretty(&json!({
            "schemaVersion": 1,
            "auditId": review_receipt["auditId"],
            "snapshotSha256": state_record["snapshotSha256"],
            "journalSha256": review_receipt["judgmentJournalSha256"],
            "reviews": sample["assertionIds"].as_array().unwrap().iter().map(|id| json!({
                "assertionId": id,
                "counterexample": "The public operation can produce the documented result using a different private representation.",
                "disposition": "retained"
            })).collect::<Vec<_>>()
        }))
        .unwrap(),
    )
    .unwrap();
    let receipt: Value =
        from_str(&report_with_review(&state, Some(&semantic_review), &FixedClock).unwrap())
            .unwrap();
    assert_eq!(receipt["nextAction"], "complete");
    fs::remove_file(&semantic_review).unwrap();
    assert_eq!(receipt["assertionCount"], 3);
    assert_eq!(receipt["classificationCounts"]["Documented"], 2);
    assert_eq!(receipt["classificationCounts"]["Incidental"], 2);
    assert_eq!(receipt["contractProfileSha256"].as_str().unwrap().len(), 64);
    let retained_receipt: Value = from_str(&report(&state, &FixedClock).unwrap()).unwrap();
    assert_eq!(retained_receipt["nextAction"], "complete");
    let details: Value =
        from_slice(&fs::read(receipt["detailsJsonPath"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(details["contractProfile"]["interface"], "CLI");
    assert_eq!(
        details["semanticReview"]["journalSha256"],
        receipt["judgmentJournalSha256"]
    );
    let retained_review_path = state.join("semantic-review.json");
    let retained_review = fs::read(&retained_review_path).unwrap();
    let mut stale_review: Value = from_slice(&retained_review).unwrap();
    stale_review["journalSha256"] = json!("0".repeat(64));
    fs::write(&retained_review_path, to_vec_pretty(&stale_review).unwrap()).unwrap();
    let error = report(&state, &FixedClock).unwrap_err();
    assert!(error.to_string().contains("accepted judgment journal"));
    fs::write(&retained_review_path, retained_review).unwrap();
    assert_eq!(
        details["assertionTrace"][0]["classification"]["labels"][0]["observationStrength"],
        "substring"
    );
    assert_eq!(
        details["assertionTrace"][1]["classification"]["labels"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn cli_help_authority_covers_help_text_but_not_runtime_parser_behavior() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("tests/a")).unwrap();
    fs::create_dir_all(repository.join("tests/b")).unwrap();
    fs::create_dir_all(repository.join("help")).unwrap();
    fs::write(
        repository.join("help/initialize.txt"),
        "Usage: tool initialize [--ready]\n\nOptions:\n  --ready  Mark the initialization ready.\n",
    )
    .unwrap();
    fs::write(
        repository.join("help/unrelated.txt"),
        "Internal helper: --ready is an implementation flag.\n",
    )
    .unwrap();
    fs::write(
        repository.join("tests/a/help.rs"),
        "#[test]\nfn help_lists_ready() { assert!(help().contains(\"--ready\")); }\n",
    )
    .unwrap();
    fs::write(
        repository.join("tests/b/help.rs"),
        "#[test]\nfn same_help_fact() { assert!(help().contains(\"--ready\")); }\n\
#[test]\nfn private_layout() { assert_eq!(help(), \"--ready\\tstate\"); }\n",
    )
    .unwrap();
    fs::write(
        repository.join("tests/runtime.rs"),
        "#[test]\nfn parser_accepts_ready() { assert!(parse(\"--ready\")); }\n",
    )
    .unwrap();
    let profile = root.path().join("profile.json");
    fs::write(
        &profile,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "initialize-cli",
            "interface": "tool initialize",
            "audience": "command-line users",
            "entryPoints": ["tool initialize"],
            "internalSurfaces": ["tests/"],
            "subjectScopes": [{"id": "repository", "pathPrefix": "."}],
            "authorities": [{
                "id": "initializeHelp",
                "pathPrefix": "help/",
                "interface": "tool initialize",
                "purpose": "cliHelp",
                    "documentationScope": "external", "subjectScopeIds": ["repository"],
                "sourceRoles": ["sourceLine"],
                "admissible": true,
                "authority": "captured command help",
                "scope": "initialization help surface"
            }],
            "cliHelp": {
                "evidencePath": "help/initialize.txt",
                "command": "tool initialize --help",
                "buildProvenance": "checked in for the audited source revision",
                "capture": "checkedInDeclaration",
                "limitations": ["The declaration does not prove parser acceptance or runtime side effects."]
            },
            "unresolved": ["Runtime parser behavior requires separate behavioral authority."]
        }))
        .unwrap(),
    )
    .unwrap();
    initialize_with_profile(
        &repository,
        &["tests/".into()],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let batch_receipt: Value =
        from_str(&next_batch(&state, &state.join("batch.json"), 4, &FixedClock).unwrap()).unwrap();
    let batch: Value =
        from_slice(&fs::read(batch_receipt["batchPath"].as_str().unwrap()).unwrap()).unwrap();
    let batch_display = fs::read_to_string(batch_receipt["displayPath"].as_str().unwrap()).unwrap();
    assert!(batch_display.contains("purpose=cliHelp"));
    assert!(batch_display.contains("command=tool initialize --help"));
    assert!(batch_display.contains("build provenance=checked in"));
    assert!(batch_display.contains("limitations=The declaration"));
    let assertions = batch["assertions"].as_array().unwrap();
    let help_handle = search(&state, "--ready", Some("source"), 10, &FixedClock).unwrap();
    let help_handle: Value = from_str(&help_handle).unwrap();
    let help_matches = help_handle["results"][0]["matches"].as_array().unwrap();
    let help_handle = help_matches
        .iter()
        .find(|entry| entry["path"] == "help/initialize.txt")
        .unwrap()["evidenceHandle"]
        .clone();
    let unrelated_handle = help_matches
        .iter()
        .find(|entry| entry["path"] == "help/unrelated.txt")
        .unwrap()["evidenceHandle"]
        .clone();
    let id_for = |text: &str| {
        assertions
            .iter()
            .find(|assertion| assertion["expression"].as_str().unwrap().contains(text))
            .unwrap()["id"]
            .clone()
    };
    let documented = |id: Value, observed: &str| {
        let test_id = assertions
            .iter()
            .find(|assertion| assertion["id"] == id)
            .and_then(|assertion| assertion["containingTestId"].as_str())
            .unwrap();
        json!({
            "assertionId": id,
            "actualOutcome": "The help text names the ready flag.",
            "judgmentBasis": "predicateEvidence",
            "labels": [{
                "classification": "Documented",
                "evidenceStatus": "Confirmed",
                "observedFact": observed,
                "rationale": "The predicate checks the exact flag promised by the command help.",
                "citationHandles": [help_handle.clone()],
                "decisiveClause": "--ready",
                "observationStrength": "presence",
                "passingCounterexample": "The help declaration can expose the flag in a different surrounding sentence.",
                "claimScope": "helpSurface"
            }],
            "callingTestIds": [],
            "testPerspectives": [{
                "testId": test_id,
                "subjectScopeId": "repository",
                "perspective": "external"
            }],
        })
    };
    let runtime_id = id_for("parse(\"--ready\")");
    let mut runtime = documented(runtime_id, "The parser accepts the ready flag");
    runtime["labels"][0]["claimScope"] = json!("runtimeBehavior");
    let mut private = documented(
        id_for("assert_eq!(help()"),
        "The exact private layout contains the public ready flag",
    );
    private["labels"].as_array_mut().unwrap().push(json!({
        "classification": "Incidental",
        "evidenceStatus": "Confirmed",
        "observedFact": "The private help layout uses a tab before state",
        "rationale": "The captured CLI help does not promise the test's exact separator.",
        "citationHandles": [],
        "inspectedAuthorityRuleIds": ["initializeHelp"],
        "missingPremise": "The CLI contract does not require a tab-separated private rendering.",
        "incidentalReason": "The separator is an implementation choice.",
        "observationStrength": "exact"
    }));
    let rows = vec![
        documented(
            id_for("contains(\"--ready\")"),
            "The help names the ready flag in the first directory",
        ),
        documented(
            assertions
                .iter()
                .filter(|assertion| {
                    assertion["expression"]
                        .as_str()
                        .unwrap()
                        .contains("contains(\"--ready\")")
                })
                .nth(1)
                .unwrap()["id"]
                .clone(),
            "The help names the ready flag in the second directory",
        ),
        private.clone(),
        runtime.clone(),
    ];
    let submission = state.join("submission.json");
    fs::write(
        &submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": batch_receipt["batchFingerprint"],
            "rows": rows
        }))
        .unwrap(),
    )
    .unwrap();
    let error = submit(
        &state,
        &PathBuf::from(batch_receipt["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("next.json"),
        4,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("admissible authority")
            || error
                .to_string()
                .contains("examples alone are illustrative")
            || error.to_string().contains("authoritative normative clause")
            || error.to_string().contains("no decisive eligible citation")
    );

    runtime["labels"][0]["classification"] = json!("Implicit");
    runtime["labels"][0]["evidenceStatus"] = json!("Ambiguous");
    runtime["labels"][0]["rationale"] =
        json!("The help names the flag, but it does not state parser acceptance semantics.");
    runtime["labels"][0]
        .as_object_mut()
        .unwrap()
        .remove("decisiveClause");
    runtime["labels"][0]
        .as_object_mut()
        .unwrap()
        .remove("passingCounterexample");
    runtime["labels"][0]
        .as_object_mut()
        .unwrap()
        .remove("claimScope");
    runtime["labels"][0]["observationStrength"] = json!("other");
    runtime["labels"][0]["inspectedAuthorityRuleIds"] = json!(["initializeHelp"]);
    runtime["labels"][0]["missingPremise"] =
        json!("No behavioral clause promises that the parser accepts the displayed flag.");
    runtime["reviewReason"] = json!(
        "Documentation clarification: Clarify whether the CLI runtime parser is contractually required to accept --ready."
    );

    let unrelated_id = id_for("contains(\"--ready\")");
    let mut unrelated_runtime = documented(
        unrelated_id.clone(),
        "Unrelated helper text claims the ready flag",
    );
    unrelated_runtime["labels"][0]["citationHandles"] = json!([unrelated_handle]);
    let unrelated_rows = vec![
        unrelated_runtime,
        documented(
            assertions
                .iter()
                .filter(|assertion| {
                    assertion["expression"]
                        .as_str()
                        .unwrap()
                        .contains("contains(\"--ready\")")
                })
                .nth(1)
                .unwrap()["id"]
                .clone(),
            "The help names the ready flag in the second directory",
        ),
        private.clone(),
        runtime.clone(),
    ];
    let unrelated_submission = state.join("unrelated-submission.json");
    fs::write(
        &unrelated_submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": batch_receipt["batchFingerprint"],
            "rows": unrelated_rows
        }))
        .unwrap(),
    )
    .unwrap();
    let error = submit(
        &state,
        &PathBuf::from(batch_receipt["batchPath"].as_str().unwrap()),
        &unrelated_submission,
        &state.join("unrelated-next.json"),
        4,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("admissible authority"));
    assert!(error.to_string().contains(unrelated_id.as_str().unwrap()));

    let rows = vec![
        documented(
            id_for("contains(\"--ready\")"),
            "The help names the ready flag in the first directory",
        ),
        documented(
            assertions
                .iter()
                .filter(|assertion| {
                    assertion["expression"]
                        .as_str()
                        .unwrap()
                        .contains("contains(\"--ready\")")
                })
                .nth(1)
                .unwrap()["id"]
                .clone(),
            "The help names the ready flag in the second directory",
        ),
        private,
        runtime,
    ];
    fs::write(
        &submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": batch_receipt["batchFingerprint"],
            "rows": rows
        }))
        .unwrap(),
    )
    .unwrap();
    submit(
        &state,
        &PathBuf::from(batch_receipt["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("next.json"),
        4,
        &FixedClock,
    )
    .unwrap();
    let receipt: Value = from_str(&report(&state, &FixedClock).unwrap()).unwrap();
    assert_eq!(receipt["nextAction"], "reviewCounterexamples");
    assert!(
        receipt["snapshotSha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64)
    );
    assert_eq!(receipt["classificationCounts"]["Documented"], 3);
    assert_eq!(receipt["classificationCounts"]["Implicit"], 1);
    assert_eq!(receipt["classificationCounts"]["Incidental"], 1);
    let details: Value =
        from_slice(&fs::read(receipt["detailsJsonPath"].as_str().unwrap()).unwrap()).unwrap();
    let sample = details["consistencyDiagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|diagnostic| diagnostic["kind"] == "counterexampleReviewSample")
        .unwrap();
    let sampled_paths = sample["assertionIds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| {
            details["assertionTrace"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["assertion"]["id"] == *id)
                .unwrap()["assertion"]["path"]
                .as_str()
                .unwrap()
        })
        .collect::<BTreeSet<_>>();
    assert!(sampled_paths.contains("tests/a/help.rs"));
    assert!(sampled_paths.contains("tests/b/help.rs"));
    let mut invalid_profile: Value = from_slice(&fs::read(&profile).unwrap()).unwrap();
    invalid_profile["cliHelp"]["limitations"] = json!([]);
    fs::write(&profile, to_vec_pretty(&invalid_profile).unwrap()).unwrap();
    let error = initialize_with_profile(
        &repository,
        &["tests/".into()],
        None,
        Some(&profile),
        &root.path().join("invalid-help-state"),
        &NoProcess,
        &FixedClock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("explicit execution limitation"));

    // Shadowing cliHelp.evidencePath with a more specific implementation rule
    // must fail initialization instead of silently making the capture unusable.
    let mut shadowed_profile = invalid_profile;
    shadowed_profile["cliHelp"]["limitations"] = json!(["Captured from source declaration only."]);
    shadowed_profile["authorities"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "shadowImpl",
            "pathPrefix": "help/initialize.txt",
            "interface": "tool initialize",
            "purpose": "implementation",
                    "documentationScope": "internal", "subjectScopeIds": ["repository"],
            "sourceRoles": ["sourceLine"],
            "admissible": true,
            "authority": "implementation note",
            "scope": "help/initialize.txt"
        }));
    fs::write(&profile, to_vec_pretty(&shadowed_profile).unwrap()).unwrap();
    let error = initialize_with_profile(
        &repository,
        &["tests/".into()],
        None,
        Some(&profile),
        &root.path().join("shadowed-help-state"),
        &NoProcess,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("does not resolve to an admissible cliHelp authority rule")
    );
}

#[test]
fn cli_help_can_supply_runtime_context_when_behavioral_authority_decides() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("help")).unwrap();
    fs::create_dir_all(repository.join("docs")).unwrap();
    fs::create_dir_all(repository.join("tests")).unwrap();
    fs::write(repository.join("help/command.txt"), "--ready\n").unwrap();
    fs::write(
        repository.join("docs/design.md"),
        "# Runtime\n\nThe parser accepts the --ready option.\n",
    )
    .unwrap();
    fs::write(
        repository.join("tests/runtime.rs"),
        "#[test]\nfn accepts_ready() { assert!(parse(\"--ready\")); }\n",
    )
    .unwrap();
    let profile = root.path().join("profile.json");
    fs::write(
        &profile,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "runtime-with-help-context",
            "interface": "command",
            "audience": "command users",
            "entryPoints": ["command"],
            "internalSurfaces": ["tests/"],
            "subjectScopes": [{"id": "repository", "pathPrefix": "."}],
            "authorities": [
                {
                    "id": "behavior",
                    "pathPrefix": "docs/",
                    "interface": "command",
                    "purpose": "behavioralDesign",
                    "documentationScope": "external", "subjectScopeIds": ["repository"],
                    "sourceRoles": ["markdownDocumentation"],
                    "admissible": true,
                    "authority": "public runtime behavior",
                    "scope": "parser options"
                },
                {
                    "id": "help",
                    "pathPrefix": "help/",
                    "interface": "command",
                    "purpose": "cliHelp",
                    "documentationScope": "external", "subjectScopeIds": ["repository"],
                    "sourceRoles": ["sourceLine"],
                    "admissible": true,
                    "authority": "captured help",
                    "scope": "help surface"
                }
            ],
            "cliHelp": {
                "evidencePath": "help/command.txt",
                "command": "command --help",
                "buildProvenance": "checked in for the audited revision",
                "capture": "checkedInDeclaration",
                "limitations": ["Help does not by itself establish parser behavior."]
            },
            "unresolved": []
        }))
        .unwrap(),
    )
    .unwrap();
    initialize_with_profile(
        &repository,
        &["tests/".into()],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let batch_receipt: Value =
        from_str(&next_batch(&state, &state.join("batch.json"), 1, &FixedClock).unwrap()).unwrap();
    let batch: Value =
        from_slice(&fs::read(batch_receipt["batchPath"].as_str().unwrap()).unwrap()).unwrap();
    let behavior: Value = from_str(
        &search(
            &state,
            "parser accepts",
            Some("documentation"),
            10,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let help: Value =
        from_str(&search(&state, "--ready", Some("source"), 10, &FixedClock).unwrap()).unwrap();
    let submission = state.join("submission.json");
    fs::write(
        &submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": batch_receipt["batchFingerprint"],
            "rows": [{
                "assertionId": batch["assertions"][0]["id"],
                "actualOutcome": "The parser accepts --ready.",
                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Documented",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The parser accepts the ready option",
                    "rationale": "Behavioral authority promises parser acceptance, while the help capture supplies context.",
                    "citationHandles": [
                        behavior["results"][0]["matches"][0]["evidenceHandle"],
                        help["results"][0]["matches"][0]["evidenceHandle"]
                    ],
                    "decisiveClause": "The parser accepts the --ready option.",
                    "observationStrength": "exact",
                    "claimScope": "runtimeBehavior"
                }],
                "callingTestIds": [],
                "testPerspectives": [{
                    "testId": batch["assertions"][0]["containingTestId"],
                    "subjectScopeId": "repository",
                    "perspective": "external"
                }],
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    submit(
        &state,
        Path::new(batch_receipt["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("next.json"),
        1,
        &FixedClock,
    )
    .unwrap();
}

#[test]
fn suspicious_submission_provenance_prevents_semantic_completion() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("docs")).unwrap();
    fs::create_dir_all(repository.join("tests")).unwrap();
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("docs/design.md"),
        "# Contract\n\nThe operation succeeds when ready.\n",
    )
    .unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "pub fn ready() -> bool { true }\n",
    )
    .unwrap();
    fs::write(
        repository.join("tests/check.rs"),
        "#[test]\nfn checks() { assert!(ready()); }\n",
    )
    .unwrap();
    let profile = contract_profile(root.path(), "shortcut");
    initialize_with_profile(
        &repository,
        &["tests/".into()],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let batch: Value =
        from_str(&next_batch(&state, &state.join("batch.json"), 1, &FixedClock).unwrap()).unwrap();
    let batch_document: Value =
        from_slice(&fs::read(batch["batchPath"].as_str().unwrap()).unwrap()).unwrap();
    let submission = state.join("submission.json");
    fs::write(
        &submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": batch["batchFingerprint"],
            "rows": [{
                "assertionId": batch_document["assertions"][0]["id"],
                "actualOutcome": "The path suggests this is a private test.",
                "judgmentBasis": "pathPrediction",
                "labels": [{
                    "classification": "Incidental",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The test path predicts a private implementation check",
                    "rationale": "The source path is under tests.",
                    "citationHandles": [],
                    "inspectedAuthorityRuleIds": ["publicDesign"],
                    "missingPremise": "No public clause governs the path-predicted fact.",
                    "incidentalReason": "The assertion location is not a public promise.",
                    "observationStrength": "other"
                }],
                "callingTestIds": [],
                "testPerspectives": [{
                    "testId": batch_document["assertions"][0]["containingTestId"],
                    "subjectScopeId": "repository",
                    "perspective": "external"
                }],
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    submit(
        &state,
        Path::new(batch["batchPath"].as_str().unwrap()),
        &submission,
        &state.join("next.json"),
        1,
        &FixedClock,
    )
    .unwrap();
    let receipt: Value = from_str(&report(&state, &FixedClock).unwrap()).unwrap();
    assert_eq!(receipt["nextAction"], "reinitialize");
    assert_eq!(receipt["status"], "reviewRequired");
    assert!(!receipt["finalResponseAllowed"].as_bool().unwrap());
    let details: Value =
        from_slice(&fs::read(receipt["detailsJsonPath"].as_str().unwrap()).unwrap()).unwrap();
    assert!(
        details["consistencyDiagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["kind"] == "pathPredictedJudgment")
    );

    let template_state = root.path().join("template-state");
    initialize_with_profile(
        &repository,
        &["tests/".into()],
        None,
        Some(&profile),
        &template_state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let template_batch: Value = from_str(
        &next_batch(
            &template_state,
            &template_state.join("batch.json"),
            1,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let mut template_submission: Value = from_slice(&fs::read(&submission).unwrap()).unwrap();
    template_submission["batchFingerprint"] = template_batch["batchFingerprint"].clone();
    template_submission["rows"][0]["judgmentBasis"] = json!("template");
    template_submission["rows"][0]["actualOutcome"] =
        json!("The row received a templated private-test outcome.");
    let template_submission_path = template_state.join("submission.json");
    fs::write(
        &template_submission_path,
        to_vec_pretty(&template_submission).unwrap(),
    )
    .unwrap();
    submit(
        &template_state,
        Path::new(template_batch["batchPath"].as_str().unwrap()),
        &template_submission_path,
        &template_state.join("next.json"),
        1,
        &FixedClock,
    )
    .unwrap();
    let template_receipt: Value = from_str(&report(&template_state, &FixedClock).unwrap()).unwrap();
    assert_eq!(template_receipt["nextAction"], "reinitialize");
    let template_details: Value =
        from_slice(&fs::read(template_receipt["detailsJsonPath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert!(
        template_details["consistencyDiagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["kind"] == "templatedJudgment")
    );

    // Reinitializing from a shortcut-tainted audit must exclude shortcut rows
    // rather than replaying their pathPrediction or template provenance.
    fs::write(
        repository.join("tests/fixture.rs"),
        "#[test]\nfn setup() { assert!(true); }\n",
    )
    .unwrap();
    let corrections = root.path().join("reinit-corrections.json");
    fs::write(
        &corrections,
        to_vec_pretty(&json!({
            "schemaVersion": 1,
            "repositoryRevision": "unversioned",
            "corrections": [{
                "path": "tests/fixture.rs",
                "line": 2,
                "endLine": 2,
                "expression": "assert!(true)",
                "candidateRole": "fixtureSetup",
                "candidateDisposition": "excluded",
                "reason": "Exclude the fixture assertion to trigger corrected reinitialization."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let reinitialized: Value = from_str(
        &reinitialize(
            &state,
            &corrections,
            &root.path().join("reinitialized-state"),
            &NoProcess,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(reinitialized["replay"]["replayedCount"], 0);
    assert_eq!(reinitialized["replay"]["nextAction"], "next-batch");
    assert_eq!(reinitialized["nextAction"], "next-batch");
    assert_eq!(reinitialized["finalResponseAllowed"], false);
    assert_eq!(
        reinitialized["replay"]["excludedByCorrection"][0]["disposition"],
        "excludedShortcutProvenance"
    );
}

#[test]
fn documented_labels_reject_example_only_decisive_clauses() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        r#"
/// Renders one value.
///
/// # Examples
///
/// ```
/// assert_eq!(render(), "ID");
/// ```
pub fn render() -> String { "ID".to_owned() }

#[test]
fn exact_output() { assert_eq!(render(), "ID"); }
"#,
    )
    .unwrap();
    let profile = root.path().join("profile.json");
    fs::write(
        &profile,
        to_vec_pretty(&json!({
            "schemaVersion": 3,
            "name": "example-only",
            "interface": "render",
            "audience": "Rust callers",
            "entryPoints": ["render"],
            "internalSurfaces": [],
            "subjectScopes": [{"id": "repository", "pathPrefix": "."}],
            "authorities": [{
                "id": "publicExample",
                "pathPrefix": "src/lib.rs",
                "interface": "render",
                "purpose": "behavioralDesign",
                    "documentationScope": "external", "subjectScopeIds": ["repository"],
                "sourceRoles": ["rustPublicExample"],
                "admissible": true,
                "authority": "public Rust example",
                "scope": "render invocation"
            }],
            "unresolved": []
        }))
        .unwrap(),
    )
    .unwrap();
    initialize_with_profile(
        &repository,
        &[],
        None,
        Some(&profile),
        &state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let batch_path = state.join("batch.json");
    let receipt: Value =
        from_str(&next_batch(&state, &batch_path, 1, &FixedClock).unwrap()).unwrap();
    let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
    let assertion = &batch["assertions"][0];
    let evidence: Value = from_str(
        &search(
            &state,
            "assert_eq render ID",
            Some("documentation"),
            20,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let handle = evidence["results"][0]["matches"][0]["evidenceHandle"].clone();
    let submission = state.join("submission.json");
    fs::write(
        &submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": receipt["batchFingerprint"],
            "rows": [{
                "assertionId": assertion["id"],
                "actualOutcome": "render returns ID.",

                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Documented",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "render returns the exact illustrated value",
                    "rationale": "The public example illustrates the exact output.",
                    "citationHandles": [handle],
                    "decisiveClause": "assert_eq!(render(), \"ID\");",
                    "observationStrength": "exact"
                }],
                "callingTestIds": [],
                "testPerspectives": [{
                    "testId": assertion["containingTestId"],
                    "subjectScopeId": "repository",
                    "perspective": "external"
                }],
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let error = submit(
        &state,
        &batch_path,
        &submission,
        &state.join("next.json"),
        1,
        &FixedClock,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("examples alone are illustrative")
            || error.to_string().contains("authoritative normative clause")
            || error
                .to_string()
                .contains("authoritative normative citation")
            || error.to_string().contains("no decisive eligible citation"),
        "{error}"
    );
}

#[test]
fn initialize_emits_pre_batch_next_action_for_empty_and_clean_scopes() {
    let root = unversioned_fixture_root();

    // Empty scope: initialize directs straight to report with finalResponseAllowed: false.
    let empty_repo = root.path().join("empty-repo");
    let empty_state = root.path().join("empty-state");
    fs::create_dir_all(empty_repo.join("src")).unwrap();
    fs::write(
        empty_repo.join("src/lib.rs"),
        "pub fn value() -> i32 { 1 }\n",
    )
    .unwrap();
    let empty_init: Value =
        from_str(&initialize(&empty_repo, &[], &empty_state, &NoProcess, &FixedClock).unwrap())
            .unwrap();
    assert_eq!(empty_init["candidateCount"], 0);
    assert_eq!(empty_init["assertionCount"], 0);
    assert_eq!(empty_init["nextAction"], "report");
    assert_eq!(empty_init["finalResponseAllowed"], false);
    let empty_page: Value = from_str(
        &review_candidates(
            &empty_state,
            &root.path().join("empty-candidates.json"),
            0,
            25,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(empty_page["candidateCount"], 0);
    assert_eq!(empty_page["pageCount"], 0);
    assert_eq!(empty_page["remaining"], 0);
    assert!(empty_page["nextOffset"].is_null());
    assert_eq!(empty_page["nextAction"], "report");
    assert_eq!(empty_page["finalResponseAllowed"], false);

    // Assertions without candidates: initialize directs straight to next-batch.
    let clean_repo = root.path().join("clean-repo");
    let clean_state = root.path().join("clean-state");
    fs::create_dir_all(clean_repo.join("src")).unwrap();
    fs::write(
        clean_repo.join("src/lib.rs"),
        "#[test]\nfn checks_plain() { assert_eq!(1, 1); }\n",
    )
    .unwrap();
    let clean_init: Value =
        from_str(&initialize(&clean_repo, &[], &clean_state, &NoProcess, &FixedClock).unwrap())
            .unwrap();
    assert_eq!(clean_init["candidateCount"], 0);
    assert_eq!(clean_init["assertionCount"], 1);
    assert_eq!(clean_init["nextAction"], "next-batch");
    assert_eq!(clean_init["finalResponseAllowed"], false);
}

#[test]
fn review_candidates_paginates_bounded_pages_and_validates_bounds() {
    let root = unversioned_fixture_root();

    // 30 fallible-value candidates paginate into 25 + 5 with explicit nextOffset and transitions.
    let paged_repo = root.path().join("paged-repo");
    let paged_state = root.path().join("paged-state");
    fs::create_dir_all(paged_repo.join("src")).unwrap();
    let mut source = String::from("#[test]\nfn many_candidates() {\n");
    for index in 0..30 {
        std::fmt::Write::write_fmt(
            &mut source,
            format_args!("    api_call({index}).expect(\"value {index}\");\n"),
        )
        .unwrap();
    }
    source.push_str("}\n");
    fs::write(paged_repo.join("src/lib.rs"), source).unwrap();

    let paged_init: Value =
        from_str(&initialize(&paged_repo, &[], &paged_state, &NoProcess, &FixedClock).unwrap())
            .unwrap();
    assert_eq!(paged_init["candidateCount"], 30);
    assert_eq!(paged_init["nextAction"], "review-candidates");
    assert_eq!(paged_init["finalResponseAllowed"], false);

    let page_one: Value = from_str(
        &review_candidates(
            &paged_state,
            &root.path().join("candidates-page-1.json"),
            0,
            25,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(page_one["schemaVersion"], 2);
    assert_eq!(page_one["candidateCount"], 30);
    assert_eq!(page_one["offset"], 0);
    assert_eq!(page_one["pageCount"], 25);
    assert_eq!(page_one["remaining"], 5);
    assert_eq!(page_one["nextOffset"], 25);
    assert_eq!(page_one["nextAction"], "review-candidates");
    assert_eq!(page_one["finalResponseAllowed"], false);
    assert_eq!(page_one["candidates"].as_array().unwrap().len(), 25);

    let page_two: Value = from_str(
        &review_candidates(
            &paged_state,
            &root.path().join("candidates-page-2.json"),
            25,
            25,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(page_two["candidateCount"], 30);
    assert_eq!(page_two["offset"], 25);
    assert_eq!(page_two["pageCount"], 5);
    assert_eq!(page_two["remaining"], 0);
    assert!(page_two["nextOffset"].is_null());
    assert_eq!(page_two["nextAction"], "next-batch");
    assert_eq!(page_two["finalResponseAllowed"], false);
    assert_eq!(page_two["candidates"].as_array().unwrap().len(), 5);

    // Bounds validation rejects zero/oversized page counts and out-of-range offsets.
    review_candidates(
        &paged_state,
        &root.path().join("bad-zero.json"),
        0,
        0,
        &FixedClock,
    )
    .unwrap_err();
    review_candidates(
        &paged_state,
        &root.path().join("bad-oversized.json"),
        0,
        26,
        &FixedClock,
    )
    .unwrap_err();
    review_candidates(
        &paged_state,
        &root.path().join("bad-offset.json"),
        30,
        25,
        &FixedClock,
    )
    .unwrap_err();
}

#[test]
fn review_candidates_trims_page_to_byte_budget_and_advances_by_exported_rows() {
    let root = unversioned_fixture_root();
    let repo = root.path().join("byte-budget-repo");
    let state = root.path().join("byte-budget-state");
    fs::create_dir_all(repo.join("src")).unwrap();

    // Four ~25 KiB candidate expressions exceed the 64 KiB page budget together, so page 1 must trim below count=4 and advance nextOffset by exported rows only.
    let padding = "x".repeat(25 * 1024);
    let mut source = String::from("#[test]\nfn large_candidates() {\n");
    for index in 0..4 {
        std::fmt::Write::write_fmt(
            &mut source,
            format_args!("    api_call({index}).expect(\"{padding}\");\n"),
        )
        .unwrap();
    }
    source.push_str("}\n");
    fs::write(repo.join("src/lib.rs"), source).unwrap();

    initialize(&repo, &[], &state, &NoProcess, &FixedClock).unwrap();
    let page_one_path = root.path().join("budget-page-1.json");
    let page_one: Value =
        from_str(&review_candidates(&state, &page_one_path, 0, 4, &FixedClock).unwrap()).unwrap();
    let exported = usize::try_from(page_one["pageCount"].as_u64().unwrap()).unwrap();
    assert!((1..4).contains(&exported));
    assert_eq!(page_one["nextOffset"], exported);
    assert_eq!(
        page_one["remaining"],
        4_usize.checked_sub(exported).unwrap()
    );
    assert_eq!(page_one["nextAction"], "review-candidates");
    assert!(fs::read(&page_one_path).unwrap().len() <= 64 * 1024);

    let page_two: Value = from_str(
        &review_candidates(
            &state,
            &root.path().join("budget-page-2.json"),
            exported,
            4,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(page_two["offset"], exported);
    assert!(page_two["pageCount"].as_u64().unwrap() >= 1);
}

#[test]
fn compare_reports_fault_injection_as_denominator_drift() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let left = root.path().join("left");
    let right = root.path().join("right");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "#[test]\nfn injects() { panic!(\"injected fault\"); }\n",
    )
    .unwrap();
    initialize(&repository, &[], &left, &NoProcess, &FixedClock).unwrap();
    let left_inventory: Value =
        from_slice(&fs::read(left.join("inventory.json")).unwrap()).unwrap();
    let left_state: Value = from_slice(&fs::read(left.join("audit-state.json")).unwrap()).unwrap();
    let left_batch = left.join("classification.json");
    fs::write(
        &left_batch,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "auditId": left_state["auditId"],
            "snapshotSha256": left_state["snapshotSha256"],
            "assertions": [{
                "assertionId": left_inventory["assertions"][0]["id"],
                "actualOutcome": "The test deliberately injects a panic.",

                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": "Incidental",
                    "evidenceStatus": "Confirmed",
                    "observedFact": "The test deliberately injects a panic",
                    "rationale": "This source site supplies a fault consumed by the surrounding test rather than checking a public operation.",
                    "citations": [],
                    "incidentalReason": "The panic is a test stimulus.",
                    "observationStrength": "controlFlow"
                }],
                "callingTestIds": [],
                "testPerspectives": [],
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    record_batch(&left, &left_batch, &FixedClock).unwrap();

    let correction = root.path().join("correction.json");
    fs::write(
        &correction,
        to_vec_pretty(&json!({
            "schemaVersion": 1,
            "repositoryRevision": "unversioned",
            "corrections": [{
                "path": "src/lib.rs",
                "line": 2,
                "endLine": 2,
                "expression": "panic!(\"injected fault\")",
                "candidateRole": "faultInjection",
                "candidateDisposition": "excluded",
                "reason": "The source site injects a consumed fault rather than observing a promise."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    initialize_with_corrections(
        &repository,
        &[],
        Some(&correction),
        &right,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();

    retain_semantic_review(&left);
    retain_semantic_review(&right);
    let comparison: Value = from_str(&compare(&left, &right, &FixedClock).unwrap()).unwrap();
    assert_eq!(comparison["comparableContent"], true);
    assert_eq!(comparison["commonActiveAssertionCount"], 0);
    assert_eq!(comparison["denominatorDifferenceCount"], 1);
    assert_eq!(
        comparison["denominatorDifferences"][0]["left"]["membership"],
        "active"
    );
    assert_eq!(
        comparison["denominatorDifferences"][0]["right"]["candidateRole"],
        "faultInjection"
    );
    assert!(
        comparison["reviewQueue"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["kind"] == "denominatorDifference" && item["priority"] == "high" })
    );
}

#[test]
fn corrected_restart_replays_source_identical_work_after_an_accepted_batch() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let original_state = root.path().join("original-state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "#[test]\nfn genuine() { api_value().expect(\"API result\"); }\n#[cfg(test)]\nfn fixture(value: FixtureResult) {\n    value.expect(\"fixture placeholder\");\n}\n",
    )
    .unwrap();
    initialize(&repository, &[], &original_state, &NoProcess, &FixedClock).unwrap();
    let original_batch_path = original_state.join("batch-01.json");
    let original_batch: Value =
        from_str(&next_batch(&original_state, &original_batch_path, 1, &FixedClock).unwrap())
            .unwrap();
    let original_machine: Value =
        from_slice(&fs::read(Path::new(original_batch["batchPath"].as_str().unwrap())).unwrap())
            .unwrap();
    assert_eq!(
        original_machine["assertions"][0]["candidateDisposition"],
        "includeForReview"
    );
    let original_record = json!({
        "assertionId": "A000001",
        "actualOutcome": "The helper exposes a result value.",

        "judgmentBasis": "predicateEvidence",
        "labels": [{
            "classification": "Incidental",
            "evidenceStatus": "Confirmed",
            "observedFact": "The helper exposes a result value",
            "rationale": "No public contract is declared in this fixture.",
            "citationHandles": [],
            "incidentalReason": "The fixture stands in for audited API behavior.",
            "observationStrength": "exact"
        }],
        "callingTestIds": [],
        "testPerspectives": [],
    });
    let original_submission = original_state.join("submission-01.json");
    fs::write(
        &original_submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": original_batch["batchFingerprint"],
            "rows": [original_record]
        }))
        .unwrap(),
    )
    .unwrap();
    let transition: Value = from_str(
        &submit(
            &original_state,
            Path::new(original_batch["batchPath"].as_str().unwrap()),
            &original_submission,
            &original_state.join("batch-02.json"),
            1,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(transition["nextAction"], "continue");
    let preserved_journal = fs::read(original_state.join("classifications.json")).unwrap();

    let correction = root.path().join("corrections.json");
    fs::write(
        &correction,
        to_vec_pretty(&json!({
            "schemaVersion": 1,
            "repositoryRevision": "unversioned",
            "corrections": [{
                "path": "src/lib.rs",
                "line": 5,
                "endLine": 5,
                "expression": "value.expect(\"fixture placeholder\")",
                "candidateRole": "fixtureSetup",
                "candidateDisposition": "excluded",
                "reason": "The callback-local fixture result does not come from the audited API."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let corrected_state = root.path().join("corrected-state");
    initialize_with_corrections(
        &repository,
        &[],
        Some(&correction),
        &corrected_state,
        &NoProcess,
        &FixedClock,
    )
    .unwrap();
    let corrected_batch_path = corrected_state.join("batch-01.json");
    let corrected_batch: Value =
        from_str(&next_batch(&corrected_state, &corrected_batch_path, 25, &FixedClock).unwrap())
            .unwrap();
    let corrected_submission = corrected_state.join("submission-01.json");
    fs::write(
        &corrected_submission,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "batchFingerprint": corrected_batch["batchFingerprint"],
            "rows": [original_record]
        }))
        .unwrap(),
    )
    .unwrap();
    let transition: Value = from_str(
        &submit(
            &corrected_state,
            Path::new(corrected_batch["batchPath"].as_str().unwrap()),
            &corrected_submission,
            &corrected_state.join("batch-02.json"),
            25,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(transition["nextAction"], "report");
    let completed: Value = from_str(&report(&corrected_state, &FixedClock).unwrap()).unwrap();
    assert_eq!(completed["assertionCount"], 1);
    assert_eq!(completed["correctionCount"], 1);
    assert_eq!(completed["nextAction"], "complete");
    assert_eq!(
        fs::read(original_state.join("classifications.json")).unwrap(),
        preserved_journal
    );
}

#[test]
fn search_preserves_qualified_ranges_and_rejects_marker_only_evidence() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "/// The operation does\n/// not discard an unobserved item.\npub fn retains() {}\n\n///\nfn private_marker() {}\n",
    )
    .unwrap();
    fs::create_dir_all(repository.join("docs")).unwrap();
    fs::write(
        repository.join("docs/example.md"),
        "# Example\n\n```rust\nlet retained = value();\n\nassert!(retained);\n```\n",
    )
    .unwrap();
    initialize(&repository, &[], &state, &NoProcess, &FixedClock).unwrap();
    let result = search_many(
        &state,
        &[
            "not discard".to_owned(),
            "///".to_owned(),
            "assert retained".to_owned(),
        ],
        None,
        20,
        &FixedClock,
    )
    .unwrap();
    let result: Value = from_str(&result).unwrap();
    let qualified = &result["results"][0]["matches"][0];
    assert_eq!(qualified["line"], 1);
    assert_eq!(qualified["endLine"], 2);
    assert_eq!(qualified["owner"], "pub fn retains()");
    assert_eq!(qualified["sourceRole"], "rustPublicItemDoc");
    assert!(
        qualified["excerpt"]
            .as_str()
            .unwrap()
            .contains("not discard")
    );
    assert!(
        result["results"][1]["matches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["owner"] != "fn private_marker()")
    );
    let example = &result["results"][2]["matches"][0];
    assert_eq!(example["sourceRole"], "markdownExample");
    assert!(example["excerpt"].as_str().unwrap().contains("\n\n"));
    assert!(example["excerpt"].as_str().unwrap().contains("```"));
}

#[test]
fn public_trait_method_examples_retain_public_source_role() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "pub trait PublicValue {
    /// Returns a public trait value.
    ///
    /// ```rust
    /// value.public_trait_example();
    /// ```
    fn public_trait_example(&self);
}

trait PrivateValue {
    /// Returns a private trait value.
    ///
    /// ```rust
    /// value.private_trait_example();
    /// ```
    fn private_trait_example(&self);
}
",
    )
    .unwrap();
    initialize(&repository, &[], &state, &NoProcess, &FixedClock).unwrap();
    let matches: Value = from_str(
        &search(
            &state,
            "trait_example",
            Some("documentation"),
            20,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let matches = matches["results"][0]["matches"].as_array().unwrap();
    assert!(
        matches.iter().any(|entry| {
            entry["excerpt"]
                .as_str()
                .unwrap()
                .contains("public_trait_example")
                && entry["sourceRole"] == "rustPublicExample"
        }),
        "{matches:#?}"
    );
    assert!(
        matches.iter().any(|entry| {
            entry["excerpt"]
                .as_str()
                .unwrap()
                .contains("private_trait_example")
                && entry["sourceRole"] == "rustExample"
        }),
        "{matches:#?}"
    );
}

#[test]
fn search_matches_full_text_and_exposes_truncated_previews() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    let source = format!(
        "/// {} unique-tail-promise\npub fn value() {{}}\n",
        "padding ".repeat(400)
    );
    fs::write(repository.join("src/lib.rs"), &source).unwrap();
    initialize(&repository, &[], &state, &NoProcess, &FixedClock).unwrap();
    let result: Value =
        from_str(&search(&state, "unique-tail-promise", None, 20, &FixedClock).unwrap()).unwrap();
    let matched = &result["results"][0]["matches"][0];
    assert_eq!(matched["previewTruncated"], true);
    let evidence: Value = from_str(
        &inspect_evidence(
            &state,
            matched["evidenceHandle"].as_str().unwrap(),
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(evidence["previewTruncated"], true);
    assert!(
        evidence["text"]
            .as_str()
            .unwrap()
            .contains("unique-tail-promise")
    );
    assert!(
        !evidence["preview"]
            .as_str()
            .unwrap()
            .contains("unique-tail-promise")
    );
}

#[test]
fn reports_broad_and_conflicting_citation_reuse_as_warnings() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "/// Ready values are available.\npub fn ready() -> bool { true }\n#[test]\nfn first() { assert!(ready()); }\n#[test]\nfn second() { assert!(!ready() == false); }\n#[test]\nfn third() { assert!(matches!(ready(), true)); }\n",
    )
    .unwrap();
    initialize(&repository, &[], &state, &NoProcess, &FixedClock).unwrap();
    let search: Value = from_str(
        &search(
            &state,
            "Ready values",
            Some("documentation"),
            20,
            &FixedClock,
        )
        .unwrap(),
    )
    .unwrap();
    let evidence = &search["results"][0]["matches"][0];
    let batch_path = state.join("batch.json");
    let batch: Value =
        from_str(&next_batch(&state, &batch_path, 25, &FixedClock).unwrap()).unwrap();
    let batch: Value =
        from_slice(&fs::read(batch["batchPath"].as_str().unwrap()).unwrap()).unwrap();
    let rows = batch["assertions"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(position, assertion)| {
            let documented = position < 2;
            json!({
                "assertionId": assertion["id"],
                "actualOutcome": "The test observes readiness.",

                "judgmentBasis": "predicateEvidence",
                "labels": [{
                    "classification": if documented { "Documented" } else { "Implicit" },
                    "evidenceStatus": if documented { "Confirmed" } else { "Ambiguous" },
                    "observedFact": "The readiness operation is observed",
                    "rationale": "The same cited sentence explains each readiness observation.",
                    "decisiveClause": if documented { Some("Ready values are available.") } else { None },
                    "observationStrength": if documented { "exact" } else { "other" },
                    "citations": [{
                        "path": evidence["path"],
                        "line": evidence["line"],
                        "endLine": evidence["endLine"],
                        "owner": evidence["owner"],
                        "sourceRole": evidence["sourceRole"],
                        "excerpt": evidence["excerpt"]
                    }]
                }],
                "callingTestIds": [],
                "testPerspectives": [],
                "reviewReason": if documented {
                    Value::Null
                } else {
                    json!("Documentation clarification: Clarify whether readiness implies this implicit guarantee.")
                }
            })
        })
        .collect::<Vec<_>>();
    let state_record: Value =
        from_slice(&fs::read(state.join("audit-state.json")).unwrap()).unwrap();
    let classification_path = state.join("classification.json");
    fs::write(
        &classification_path,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "auditId": state_record["auditId"],
            "snapshotSha256": state_record["snapshotSha256"],
            "assertions": rows
        }))
        .unwrap(),
    )
    .unwrap();
    record_batch(&state, &classification_path, &FixedClock).unwrap();
    let report: Value = from_str(&report(&state, &FixedClock).unwrap()).unwrap();
    let details: Value =
        from_slice(&fs::read(report["detailsJsonPath"].as_str().unwrap()).unwrap()).unwrap();
    let kinds = details["consistencyDiagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|diagnostic| diagnostic["kind"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert!(kinds.contains("broadCitationReuse"));
    assert!(kinds.contains("citationSupportsConflictingClassifications"));
    assert!(kinds.contains("sharedRationaleDifferentPredicates"));
}

#[test]
fn repeated_labels_on_one_assertion_do_not_trigger_cross_site_rationale_warning() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "#[test]\nfn checks() { assert!(private_slot()); }\n",
    )
    .unwrap();
    initialize(&repository, &[], &state, &NoProcess, &FixedClock).unwrap();
    let batch_path = state.join("batch.json");
    next_batch(&state, &batch_path, 1, &FixedClock).unwrap();
    let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
    let state_record: Value =
        from_slice(&fs::read(state.join("audit-state.json")).unwrap()).unwrap();
    let labels = (0..5)
        .map(|position| {
            json!({
                "classification": "Incidental",
                "evidenceStatus": "Confirmed",
                "observedFact": format!("The predicate independently observes private fact {position}."),
                "rationale": "No public promise applies to these test-local facts.",
                "citations": [],
                "incidentalReason": "The facts are private test mechanics.",
                "observationStrength": "presence"
            })
        })
        .collect::<Vec<_>>();
    let classification = state.join("classification.json");
    fs::write(
        &classification,
        to_vec_pretty(&json!({
            "schemaVersion": 4,
            "auditId": state_record["auditId"],
            "snapshotSha256": state_record["snapshotSha256"],
            "assertions": [{
                "assertionId": batch["assertions"][0]["id"],
                "actualOutcome": "The predicate observes private facts.",

                "judgmentBasis": "predicateEvidence",
                "labels": labels,
                "callingTestIds": [],
                "testPerspectives": [],
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    record_batch(&state, &classification, &FixedClock).unwrap();
    let report: Value = from_str(&report(&state, &FixedClock).unwrap()).unwrap();
    let details: Value =
        from_slice(&fs::read(report["detailsJsonPath"].as_str().unwrap()).unwrap()).unwrap();
    assert!(
        details["consistencyDiagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .all(|diagnostic| diagnostic["kind"] != "repeatedShortRationale")
    );
}

#[test]
fn rejects_batch_output_that_aliases_an_audited_file() {
    let (_root, repository, state) = fixture(fixture_root());
    initialize_fixture(&repository, &state);
    let source = repository.join("src/lib.rs");
    let original = fs::read(&source).unwrap();
    let error = next_batch(&state, &source, 25, &FixedClock).unwrap_err();
    assert!(error.to_string().contains("aliases audited source"));
    assert_eq!(fs::read(source).unwrap(), original);
    let inventory = state.join("inventory.json");
    let original_inventory = fs::read(&inventory).unwrap();
    let error = next_batch(&state, &inventory, 25, &FixedClock).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot replace audit state file")
    );
    assert_eq!(fs::read(inventory).unwrap(), original_inventory);
}

#[test]
fn batch_names_rejection_extraction_before_the_later_error_predicate() {
    let root = unversioned_fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        "
fn reject() -> Result<(), Error> { Err(Error) }
struct Error;

#[test]
fn observes_subtype() {
    let error = reject().unwrap_err();
    assert!(error.is::<Error>());
    let setup = true;
    assert!(setup);
    let error = reject().unwrap_err();
    assert!(error.is::<Error>());
}
",
    )
    .unwrap();
    initialize(&repository, &[], &state, &NoProcess, &FixedClock).unwrap();
    let batch_path = state.join("batch.json");
    let receipt: Value =
        from_str(&next_batch(&state, &batch_path, 25, &FixedClock).unwrap()).unwrap();
    let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
    let assertions = batch["assertions"].as_array().unwrap();
    let assertion = assertions.iter().find(|row| row["line"] == 8).unwrap();
    assert_eq!(
        assertion["precedingRejectionObservations"][0]["path"],
        "src/lib.rs"
    );
    assert!(
        assertion["precedingRejectionObservations"][0]["excerpt"]
            .as_str()
            .unwrap()
            .contains("unwrap_err()")
    );
    assert_eq!(
        assertions.iter().find(|row| row["line"] == 10).unwrap()["precedingRejectionObservations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let latest = assertions.iter().find(|row| row["line"] == 12).unwrap();
    assert_eq!(latest["precedingRejectionObservations"][0]["line"], 11);
    assert_eq!(
        latest["precedingRejectionObservations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let display = fs::read_to_string(receipt["displayPath"].as_str().unwrap()).unwrap();
    assert!(display.contains("preceding rejection observation"));
    assert!(display.contains("establishes rejection before this site"));
}

#[test]
fn rejects_state_created_before_doctest_exclusion_contract() {
    let (_root, repository, state) = fixture(fixture_root());
    initialize_fixture(&repository, &state);
    let path = state.join("audit-state.json");
    let mut record: Value = from_slice(&fs::read(&path).unwrap()).unwrap();
    record["schemaVersion"] = json!(11);
    fs::write(&path, to_vec_pretty(&record).unwrap()).unwrap();

    let error = next_batch(&state, &state.join("batch.json"), 25, &FixedClock).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Unsupported audit state schema version 11")
    );
}

#[test]
fn rejects_state_from_another_tool_or_rubric_version() {
    let (_root, repository, state) = fixture(fixture_root());
    initialize_fixture(&repository, &state);
    let path = state.join("audit-state.json");
    let original = fs::read(&path).unwrap();
    let mut record: Value = from_slice(&original).unwrap();
    record["toolVersion"] = json!("different-tool");
    fs::write(&path, to_vec_pretty(&record).unwrap()).unwrap();
    let error = search(&state, "ready", None, 20, &FixedClock).unwrap_err();
    assert!(error.to_string().contains("tool version"));

    fs::write(&path, &original).unwrap();
    let mut record: Value = from_slice(&original).unwrap();
    record["rubricVersion"] = json!("different-rubric");
    fs::write(&path, to_vec_pretty(&record).unwrap()).unwrap();
    let error = search(&state, "ready", None, 20, &FixedClock).unwrap_err();
    assert!(error.to_string().contains("rubric version"));
}

#[test]
fn rejects_unbound_citations_and_partial_reports_without_mutation() {
    let (_root, repository, state) = fixture(fixture_root());
    initialize_fixture(&repository, &state);
    let batch_path = state.join("batch.json");
    next_batch(&state, &batch_path, 25, &FixedClock).unwrap();
    let batch: Value = from_slice(&fs::read(&batch_path).unwrap()).unwrap();
    let first = &batch["assertions"][0];
    let classification = json!({
        "schemaVersion": 4,
        "auditId": batch["auditId"],
        "snapshotSha256": batch["snapshotSha256"],
        "assertions": [{
            "assertionId": first["id"],
            "actualOutcome": "A readiness value is checked.",

            "judgmentBasis": "predicateEvidence",
            "labels": [{
                "classification": "Documented",
                "evidenceStatus": "Confirmed",
                "observedFact": "The readiness value is checked",
                "rationale": "The public documentation states this behavior.",
                "decisiveClause": "/// Reports readiness.",
                "observationStrength": "exact",
                "citations": [{
                    "path": "src/lib.rs",
                    "line": 3,
                    "endLine": 3,
                    "owner": "pub fn ready() -> bool",
                    "sourceRole": "rustPublicItemDoc",
                    "excerpt": "not the source line"
                }]
            }],
            "callingTestIds": [],
            "testPerspectives": [],
        }]
    });
    let classification_path = state.join("classification.json");
    fs::write(
        &classification_path,
        to_vec_pretty(&classification).unwrap(),
    )
    .unwrap();
    let error = record_batch(&state, &classification_path, &FixedClock).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("does not match the indexed source line")
    );
    assert!(error.to_string().contains("citations[0].excerpt"));
    let journal: Value =
        from_slice(&fs::read(state.join("classifications.json")).unwrap()).unwrap();
    assert_eq!(journal["classifications"].as_array().unwrap().len(), 0);
    let error = report(&state, &FixedClock).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("before classification is complete")
    );
}

#[test]
fn inventories_narrow_common_language_profiles() {
    let root = fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(&repository).unwrap();
    fs::write(
        repository.join("checks.py"),
        "def test_value():\n    assert 2 == 2\n",
    )
    .unwrap();
    fs::write(
        repository.join("checks.test.js"),
        "test('value', () => {\n  expect(2).toBe(2);\n});\n",
    )
    .unwrap();
    fs::write(
        repository.join("Checks.cs"),
        "class Checks {\n[Fact]\npublic void Value() {\nAssert.Equal(2, 2);\n}\n}\n",
    )
    .unwrap();
    initialize_fixture(&repository, &state);
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    assert_eq!(inventory["tests"].as_array().unwrap().len(), 3);
    assert_eq!(inventory["assertions"].as_array().unwrap().len(), 3);
    assert!(
        inventory["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["kind"] == "heuristicLanguage")
    );
}

#[test]
fn excludes_production_invariants_and_links_only_bare_test_helpers() {
    let root = fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        r#"pub fn poll() {
    assert!(false, "production invariant");
    panic!("production failure");
}

fn main() {
    unreachable!("example failure");
}

#[cfg(debug_assertions)]
fn debug_helper() {
    assert_eq!(3, 3);
}

#[cfg(test)]
fn checker() {
    assert_eq!(2, 2);
}

fn exploding() {
    panic!("expected production panic");
}

struct Other;

impl Other {
    fn checker(&self) {}
}

#[cfg(test)]
struct Trigger;

#[cfg(test)]
impl Drop for Trigger {
    fn drop(&mut self) {
        assert!(std::thread::panicking());
        panic!("deliberately triggered");
    }
}

#[test]
fn calls_real_helper() {
    debug_helper();
    checker();
    assert_panics(|| panic!("expected"));
    assert_panics(|| exploding());
}

#[test]
fn calls_same_named_method_only() {
    let other = Other;
    other.checker();
    let trigger = Trigger;
    drop(trigger);
}
"#,
    )
    .unwrap();
    let summary = initialize_fixture(&repository, &state);
    let summary: Value = from_str(&summary).unwrap();
    assert_eq!(summary["testCount"], 2);
    assert_eq!(summary["assertionCount"], 5);

    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    let assertions = inventory["assertions"].as_array().unwrap();
    assert!(!assertions.iter().any(|assertion| {
        assertion["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("production"))
    }));
    let shared = assertions
        .iter()
        .find(|assertion| assertion["helperName"] == "checker")
        .unwrap();
    assert_eq!(shared["callingTestIds"].as_array().unwrap().len(), 1);
    let debug_helper = assertions
        .iter()
        .find(|assertion| assertion["helperName"] == "debug_helper")
        .unwrap();
    assert_eq!(debug_helper["callingTestIds"].as_array().unwrap().len(), 1);
    let destructor = assertions
        .iter()
        .find(|assertion| assertion["helperName"] == "drop")
        .unwrap();
    assert!(destructor["callingTestIds"].as_array().unwrap().is_empty());
    assert!(
        assertions
            .iter()
            .any(|assertion| assertion["kind"] == "panicExpectation")
    );
    assert!(
        !assertions
            .iter()
            .any(|assertion| assertion["helperName"] == "exploding")
    );
}

#[test]
fn inventories_size_checks_compile_constraints_and_ambiguous_expect_calls() {
    let root = fixture_root();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::write(
        repository.join("src/lib.rs"),
        r#"struct Small(u8);

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::Small;
    use static_assertions::assert_eq_size;

    #[cfg(debug_assertions)]
    assert_eq_size!(Small, (u8,));
    #[cfg(not(debug_assertions))]
    assert_eq_size!(Small, u8);

    fn _assert_send<F: Future + Send>(_: F) {}

    fn compile_only_send_check() {
        _assert_send(async {});
    }

    fn ordinary_generic<T: Clone>(value: T) -> T {
        value
    }

    #[test]
    fn checks_presence_but_not_fixture_access() {
        let _value = Some(42).expect("value exists");
        let _pointer = unsafe { Some(42).as_ref() }.expect("pointer fixture");
        let mutex = Mutex::new(Some(42));
        let _guard = mutex.lock().expect("test mutex");
        let _copied = ordinary_generic(42);
    }
}
"#,
    )
    .unwrap();
    initialize_fixture(&repository, &state);
    let inventory: Value = from_slice(&fs::read(state.join("inventory.json")).unwrap()).unwrap();
    let assertions = inventory["assertions"].as_array().unwrap();
    assert_eq!(
        assertions
            .iter()
            .filter(|assertion| assertion["expression"]
                .as_str()
                .is_some_and(|expression| expression.contains("assert_eq_size!")))
            .count(),
        2
    );
    assert!(assertions.iter().any(|assertion| {
        assertion["kind"] == "compileTimeAssertion"
            && assertion["expression"]
                .as_str()
                .is_some_and(|expression| expression.contains("_assert_send(async"))
    }));
    assert!(assertions.iter().any(|assertion| {
        assertion["kind"] == "fallibleValueCheck"
            && assertion["expression"]
                .as_str()
                .is_some_and(|expression| expression.contains("value exists"))
    }));
    assert!(!assertions.iter().any(|assertion| {
        assertion["expression"].as_str().is_some_and(|expression| {
            expression.contains("test mutex") || expression.contains("pointer fixture")
        })
    }));
    assert!(!assertions.iter().any(|assertion| {
        assertion["expression"]
            .as_str()
            .is_some_and(|expression| expression.contains("ordinary_generic"))
    }));
    let diagnostics = inventory["diagnostics"].as_array().unwrap();
    assert_eq!(
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic["kind"] == "conditionalAssertion")
            .count(),
        2
    );
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("#[cfg(debug_assertions)]"))
    }));
}

#[test]
fn accepts_a_path_inside_a_git_working_tree() {
    let root = fixture_root();
    let repository = root.path().join("repository");
    let nested = repository.join("packages/example");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join(".git")).unwrap();
    fs::create_dir_all(nested.join("src")).unwrap();
    fs::write(nested.join("src/lib.rs"), "pub fn value() -> usize { 1 }\n").unwrap();
    let process = GitProcess {
        root: repository.to_str().unwrap().to_owned(),
    };
    let summary = initialize(&nested, &[".".into()], &state, &process, &FixedClock).unwrap();
    let summary: Value = from_str(&summary).unwrap();
    assert_eq!(summary["revisionKind"], "git");
    assert_eq!(
        summary["repositoryRevision"],
        "0123456789abcdef0123456789abcdef01234567"
    );
}
