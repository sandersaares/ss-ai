//! Exercises batch and report publication against real workflow files.
#![expect(
    clippy::indexing_slicing,
    reason = "The tests read named fields and fixed rows from their own generated JSON."
)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::ffi::OsString;
use std::fs;
#[cfg(windows)]
use std::fs::File;
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt as _;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use same_file::Handle;
use serde::Deserialize;
use serde_json::{Value, from_slice, from_str, json, to_vec};
use sha2::{Digest, Sha256};
use ss_ai_runtime::{Clock, LockMode, Process, ProcessOutput, ResourceLock};
use ss_ai_test_audit::{
    advance, initialize, initialize_with_profile, next_batch, record_batch, report,
    review_candidates, search, submit,
};
use tempfile::{Builder, TempDir};

/// Keeps ordinary fixture commands independent of wall-clock time.
struct TestClock;

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Unexpected contention in an isolated audit fixture")
    }
}

/// Coordinates concurrent exports at an already held destination lock.
struct GatedClock {
    waiting: Sender<()>,
    release: Receiver<()>,
}

impl Clock for GatedClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        self.waiting.send(()).unwrap();
        self.release.recv().unwrap();
        Ok(())
    }
}

/// Mutates source exactly when report publication reaches a retained lock.
struct SourceChangingClock {
    publication: RefCell<Option<ResourceLock>>,
    source: PathBuf,
    replacement: &'static str,
}

/// Identifies the exact completed generation selected by the latest report pointer.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PublishedReportPointer {
    /// Identifies the committed-pointer grammar.
    schema_version: u32,
    /// Selects the immutable generation represented by the pointer.
    generation: u64,
    /// Names the selected generation directory.
    directory: String,
    /// Binds the pointer to the exact manifest bytes.
    manifest_sha256: String,
}

/// Describes the complete artifact set for a committed report generation.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PublishedReportManifest {
    /// Identifies the publication-record grammar.
    schema_version: u32,
    /// Selects the immutable generation represented by the manifest.
    generation: u64,
    /// States whether every required artifact passed publication validation.
    complete: bool,
    /// Binds each published artifact path to its exact bytes.
    artifacts: PublishedReportArtifacts,
}

/// Binds every fixed report artifact to its published digest.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PublishedReportArtifacts {
    /// Digest of the self-contained viewer.
    #[serde(rename = "index.html")]
    index_html: String,
    /// Digest of the machine-readable trace.
    #[serde(rename = "details.json")]
    details_json: String,
    /// Digest of the human-readable trace.
    #[serde(rename = "details.md")]
    details_markdown: String,
    /// Digest of the human-readable summary.
    #[serde(rename = "summary.md")]
    summary_markdown: String,
    /// Digest of the machine-readable summary.
    #[serde(rename = "summary.json")]
    summary_json: String,
}

impl Clock for SourceChangingClock {
    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        _ = self.publication.borrow_mut().take();
        fs::write(&self.source, self.replacement).unwrap();
        Ok(())
    }
}

/// Supplies a fixed Git identity for an isolated fixture repository.
struct FixtureGit<'a>(&'a Path);

impl Process for FixtureGit<'_> {
    fn execute(&self, _: &str, _: &[String], _: &[u8]) -> io::Result<ProcessOutput> {
        panic!("The auditor must not start a real Git process in this fixture")
    }

    fn isolated_git(&self, _: &Path, arguments: &[String]) -> io::Result<ProcessOutput> {
        let arguments = arguments.iter().map(String::as_str).collect::<Vec<_>>();
        let stdout = match arguments.as_slice() {
            ["rev-parse", "--show-toplevel"] => self.0.display().to_string(),
            ["rev-parse", "HEAD"] => "0123456789abcdef0123456789abcdef01234567".to_owned(),
            _ => panic!("Unexpected Git arguments: {arguments:?}"),
        };
        Ok(ProcessOutput::new(true, stdout.into_bytes(), Vec::new()))
    }
}

/// Isolates every source fixture and its audit state in an OS-managed temporary directory.
struct Audit {
    _root: TempDir,
    state: PathBuf,
    inventory: Value,
}

impl Audit {
    /// Initializes a named source-file scope for meaningful provenance assertions.
    fn new(source: &str) -> Self {
        Self::with_files(&[("lib.rs", source)], &["lib.rs"])
    }

    /// Initializes selected scope files while retaining repository-wide evidence.
    fn with_files(files: &[(&str, &str)], scopes: &[&str]) -> Self {
        let root = Builder::new()
            .prefix("ss-ai-test-audit-state-report-")
            .tempdir()
            .unwrap();
        let repository = root.path().join("repository");
        let state = root.path().join("state");
        fs::create_dir_all(repository.join(".git")).unwrap();
        for (path, source) in files {
            let path = repository.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, source).unwrap();
        }
        let scopes = scopes.iter().map(PathBuf::from).collect::<Vec<_>>();
        initialize(
            &repository,
            &scopes,
            &state,
            &FixtureGit(&repository),
            &TestClock,
        )
        .unwrap();
        let inventory = read_json(state.join("inventory.json"));
        Self {
            _root: root,
            state,
            inventory,
        }
    }

    /// Exports a page and returns the immutable generation's receipt.
    fn export(&self, name: &str, count: usize) -> Value {
        parse(next_batch(&self.state, &self.state.join(name), count, &TestClock).unwrap())
    }

    /// Writes a low-level classification input for the initialized snapshot.
    fn classification(&self, row: &Value) -> PathBuf {
        let state = read_json(self.state.join("audit-state.json"));
        let path = self.state.join("classify.json");
        write_json(
            &path,
            &json!({
                "schemaVersion": 4,
                "auditId": state["auditId"],
                "snapshotSha256": state["snapshotSha256"],
                "assertions": [row],
            }),
        );
        path
    }

    /// Returns exact journal bytes to check that rejected inputs change nothing.
    fn journal(&self) -> Vec<u8> {
        fs::read(self.state.join("classifications.json")).unwrap()
    }
}

/// Provides distinct sites so exports can share an ID despite different progress.
const TWO_ASSERTIONS: &str = "#[test]\nfn checks() { assert!(true); assert_eq!(1, 1); }\n";

#[test]
fn compact_submissions_cannot_replay_against_another_batch_with_the_same_ids() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let first = audit.export("first.json", 1);
    let first_batch = read_json(artifact(&first, "batchPath"));
    let first_id = &first_batch["assertions"][0]["id"];

    let second_id = &audit.inventory["assertions"][1]["id"];
    let classification = audit.classification(&incidental(second_id, "citations"));
    record_batch(&audit.state, &classification, &TestClock).unwrap();
    let later = audit.export("later.json", 1);
    let later_batch = read_json(artifact(&later, "batchPath"));
    assert_eq!(later_batch["assertions"][0]["id"], *first_id);
    assert_eq!(later["snapshotSha256"], first["snapshotSha256"]);
    assert_ne!(later["batchFingerprint"], first["batchFingerprint"]);

    let submission = audit.state.join("submission.json");
    let row = incidental(first_id, "citationHandles");
    let output = audit.state.join("next.json");
    let journal = audit.journal();
    write_json(&submission, &json!({"schemaVersion": 4, "rows": [row]}));
    let submit_first = || {
        submit(
            &audit.state,
            artifact(&first, "batchPath"),
            &submission,
            &output,
            1,
            &TestClock,
        )
    };
    assert!(submit_first().is_err(), "the fingerprint is mandatory");
    write_submission(&submission, &first, &row);
    let _error = submit(
        &audit.state,
        artifact(&later, "batchPath"),
        &submission,
        &output,
        1,
        &TestClock,
    )
    .unwrap_err();

    assert_eq!(audit.journal(), journal);
    assert_eq!(parse(submit_first().unwrap())["nextAction"], "report");
}

#[test]
fn overlapping_exports_keep_each_returned_pair_coherent() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let output = audit.state.join("reused.json");
    let lock = ResourceLock::open(&output, LockMode::Exclusive, &TestClock).unwrap();
    let state = &audit.state;
    let output = &output;

    let (first, second) = thread::scope(|scope| {
        let (waiting, first_waiting) = mpsc::channel();
        let (release_first, release) = mpsc::channel();
        let first = scope.spawn(move || {
            parse(next_batch(state, output, 1, &GatedClock { waiting, release }).unwrap())
        });
        first_waiting.recv().unwrap();

        let (waiting, second_waiting) = mpsc::channel();
        let (release_second, release) = mpsc::channel();
        let second = scope.spawn(move || {
            parse(next_batch(state, output, 2, &GatedClock { waiting, release }).unwrap())
        });
        second_waiting.recv().unwrap();

        // Both invocations have loaded distinct batch selections before either
        // can publish. Inspect both results only after both writes have finished.
        drop(lock);
        release_first.send(()).unwrap();
        let first = first.join().unwrap();
        release_second.send(()).unwrap();
        (first, second.join().unwrap())
    });

    let pairs = [(&first, &second, 1), (&second, &first, 2)];
    for (receipt, other, count) in pairs {
        let machine = read_json(artifact(receipt, "batchPath"));
        let display = fs::read_to_string(artifact(receipt, "displayPath")).unwrap();
        let crossed_display = fs::read_to_string(artifact(other, "displayPath")).unwrap();
        let assertions = machine["assertions"].as_array().unwrap();
        assert_eq!(assertions.len(), count);
        let matches = |display: &str| {
            assertions.iter().all(|row| {
                display.contains(row["id"].as_str().unwrap())
                    && display.contains(row["expression"].as_str().unwrap())
            })
        };
        assert!(matches(&display));
        if count == 2 {
            // The smaller page can share the first site's context but not the
            // second site's identity, so the complete page cannot use its display.
            assert!(!matches(&crossed_display));
        }
    }
}

#[test]
fn overlapping_candidate_exports_keep_only_the_winner() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let output = audit.state.join("candidates.json");
    let lock = ResourceLock::open(&output, LockMode::Exclusive, &TestClock).unwrap();
    let state = &audit.state;
    let output = &output;

    let (first, second) = thread::scope(|scope| {
        let (waiting, first_waiting) = mpsc::channel();
        let (release_first, release) = mpsc::channel();
        let first = scope.spawn(move || {
            review_candidates(state, output, 0, 25, &GatedClock { waiting, release })
        });
        first_waiting.recv().unwrap();

        let (waiting, second_waiting) = mpsc::channel();
        let (release_second, release) = mpsc::channel();
        let second = scope.spawn(move || {
            review_candidates(state, output, 0, 25, &GatedClock { waiting, release })
        });
        second_waiting.recv().unwrap();

        drop(lock);
        release_first.send(()).unwrap();
        let first = first.join().unwrap();
        release_second.send(()).unwrap();
        (first, second.join().unwrap())
    });

    let results: [_; 2] = (first, second).into();
    let winners = results
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .collect::<Vec<_>>();
    assert_eq!(winners.len(), 1);
    assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);
    assert_eq!(
        read_json(output.clone()),
        from_str::<Value>(winners[0]).unwrap()
    );
}

#[test]
fn batch_exports_cannot_target_the_report_publication_area() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let reports = audit.state.join("reports");
    let output = reports.join("generation-1").join("batch.json");
    let row = incidental(&audit.inventory["assertions"][0]["id"], "citations");
    let input = audit.classification(&row);
    let journal = audit.journal();
    for _error in [
        next_batch(&audit.state, &output, 1, &TestClock).unwrap_err(),
        advance(&audit.state, &input, &output, 1, &TestClock).unwrap_err(),
    ] {}
    assert_eq!(audit.journal(), journal);
    assert!(!reports.exists());
}

#[cfg(unix)]
#[test]
fn batch_exports_reject_an_alias_into_report_publication() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let generation = audit.state.join("reports").join("generation-1");
    fs::create_dir_all(&generation).unwrap();
    let alias = audit.state.join("alias");
    symlink(&generation, &alias).unwrap();
    let error = next_batch(&audit.state, &alias.join("batch.json"), 1, &TestClock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    assert_eq!(fs::read_dir(generation).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn non_utf8_output_paths_fail_before_any_publication_or_classification() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let row = incidental(&audit.inventory["assertions"][0]["id"], "citations");
    let input = audit.classification(&row);
    let journal = audit.journal();
    let name = OsString::from_vec(b"invalid-\xFF".to_vec());
    let output = audit.state.join("not-created").join(&name);
    let alias = audit._root.path().join(&name);
    symlink(&audit.state, &alias).unwrap();
    let uninitialized = audit._root.path().join("not-created").join(&name);
    let repository = audit._root.path().join("repository");
    for error in [
        initialize(
            &repository,
            &[],
            &uninitialized,
            &FixtureGit(&repository),
            &TestClock,
        )
        .unwrap_err(),
        next_batch(&audit.state, &output, 1, &TestClock).unwrap_err(),
        advance(&audit.state, &input, &output, 1, &TestClock).unwrap_err(),
        record_batch(&alias, &input, &TestClock).unwrap_err(),
    ] {
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }
    assert_eq!(audit.journal(), journal);
    assert!(!output.parent().unwrap().exists());
    assert!(!uninitialized.parent().unwrap().exists());

    // An empty audit can reach the report output boundary without recording.
    let empty = Audit::new("pub fn untouched() {}");
    let alias = empty._root.path().join(name);
    symlink(&empty.state, &alias).unwrap();
    let error = report(&alias, &TestClock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    assert!(!empty.state.join("reports").exists());
}

#[test]
fn a_large_single_assertion_can_be_exported_and_submitted() {
    // Multibyte repetition puts the complete assertion above the 1 MiB export
    // ceiling while keeping the source below the 4 MiB scanner cap. The test
    // therefore exercises bounded export of one still-eligible source site.
    let large_literal = "é".repeat(600_000);
    let audit = Audit::new(&format!(
        "#[test]\nfn checks() {{ assert!(true, \"{large_literal}\"); }}\n"
    ));
    let receipt = audit.export("large.json", 25);
    let batch = read_json(artifact(&receipt, "batchPath"));
    let id = &batch["assertions"][0]["id"];
    assert_eq!(receipt["batchCount"], 1);
    assert_eq!(id, &audit.inventory["assertions"][0]["id"]);
    let submission = audit.state.join("submission.json");
    write_submission(&submission, &receipt, &incidental(id, "citationHandles"));
    let result = submit(
        &audit.state,
        artifact(&receipt, "batchPath"),
        &submission,
        &audit.state.join("next.json"),
        25,
        &TestClock,
    )
    .unwrap();
    assert_eq!(parse(result)["nextAction"], "report");
}

#[test]
fn next_output_cannot_alias_either_input_before_the_journal_is_written() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let batch = audit.export("current.json", 1);
    let batch_path = artifact(&batch, "batchPath");
    let batch_bytes = fs::read(batch_path).unwrap();
    let batch_record = read_json(batch_path);
    let id = &batch_record["assertions"][0]["id"];
    let submission = audit.state.join("submission.json");
    write_submission(&submission, &batch, &incidental(id, "citationHandles"));
    let submission_bytes = fs::read(&submission).unwrap();
    let journal = audit.journal();
    let other_path = audit.state.join("alias.json");
    fs::hard_link(batch_path, &other_path).unwrap();
    let companion_output = audit.state.join("companion.json");
    fs::hard_link(&submission, audit.state.join("companion.json.txt")).unwrap();

    for output in [batch_path, &submission, &other_path, &companion_output] {
        let _error =
            submit(&audit.state, batch_path, &submission, output, 1, &TestClock).unwrap_err();
    }
    let classification_path = audit.classification(&incidental(id, "citations"));
    let _error = advance(
        &audit.state,
        &classification_path,
        &classification_path,
        1,
        &TestClock,
    )
    .unwrap_err();

    assert_eq!(fs::read(batch_path).unwrap(), batch_bytes);
    assert_eq!(fs::read(submission).unwrap(), submission_bytes);
    assert_eq!(audit.journal(), journal);
}

#[test]
fn bounded_inputs_reject_nonregular_files_and_valid_json_over_the_limit() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let journal = audit.journal();
    let _error = record_batch(&audit.state, &audit.state, &TestClock).unwrap_err();

    let path = audit.classification(&incidental(
        &audit.inventory["assertions"][0]["id"],
        "citations",
    ));
    let mut bytes = fs::read(&path).unwrap();
    bytes.resize(1024 * 1024, b' ');
    bytes.push(b' ');
    fs::write(&path, &bytes).unwrap();
    let _error = record_batch(&audit.state, &path, &TestClock).unwrap_err();

    assert_eq!(audit.journal(), journal);
    bytes.pop().unwrap();
    fs::write(&path, &bytes).unwrap();
    assert_eq!(
        parse(record_batch(&audit.state, &path, &TestClock).unwrap())["completed"],
        1
    );
}

#[test]
fn record_transitions_require_nonblank_reasons_and_never_allow_a_final_response() {
    let audit = Audit::new(
        "#[cfg(test)]\nfn unlinked() { assert!(true); }\n#[test]\nfn linked() { assert!(true); }\n",
    );
    let unlinked_id = &audit.inventory["assertions"][0]["id"];
    let mut row = incidental(unlinked_id, "citations");
    row["labels"][0]["incidentalReason"] = json!(" \t\n");
    let journal = audit.journal();
    let _error = record_batch(&audit.state, &audit.classification(&row), &TestClock).unwrap_err();

    row["labels"][0]["incidentalReason"] = json!("The helper checks its own input.");
    row["unlinkedReason"] = json!(" \t\n");
    let _error = record_batch(&audit.state, &audit.classification(&row), &TestClock).unwrap_err();

    assert_eq!(audit.journal(), journal);

    row["unlinkedReason"] = json!("No inventoried test calls the helper.");
    let progress =
        parse(record_batch(&audit.state, &audit.classification(&row), &TestClock).unwrap());
    assert_eq!(progress["nextAction"], "continue");
    assert_eq!(progress["finalResponseAllowed"], false);
    let linked_id = &audit.inventory["assertions"][1]["id"];
    let mut linked = incidental(linked_id, "citations");
    linked["unlinkedReason"] = json!("This linked site has no caller.");
    let _error =
        record_batch(&audit.state, &audit.classification(&linked), &TestClock).unwrap_err();

    linked.as_object_mut().unwrap().remove("unlinkedReason");
    linked["unresolvedCallerReason"] =
        json!("A callback registration may add a second indirect caller.");
    linked["reviewReason"] = json!(" \t");
    let _error =
        record_batch(&audit.state, &audit.classification(&linked), &TestClock).unwrap_err();

    linked["reviewReason"] = json!(
        "Documentation clarification: Clarify whether the public contract applies to the callback."
    );
    let path = audit.classification(&linked);
    let terminal = parse(record_batch(&audit.state, &path, &TestClock).unwrap());
    assert_eq!(terminal["nextAction"], "report");
    assert_eq!(terminal["finalResponseAllowed"], false);
    let completed = parse(report(&audit.state, &TestClock).unwrap());
    let details: Value =
        from_slice(&fs::read(artifact(&completed, "detailsJsonPath")).unwrap()).unwrap();
    assert!(
        details["consistencyDiagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| {
                diagnostic["kind"] == "manualClarificationReview"
                    && diagnostic["assertionIds"][0] == *linked_id
            })
    );
}

#[test]
fn uncommitted_generations_do_not_claim_report_completion() {
    let audit = Audit::new("");
    let reports = audit.state.join("reports");
    let before_publication = directory_identities(&audit.state);
    let completed = parse(report(&audit.state, &TestClock).unwrap());
    assert_directory_identities_preserved(&audit.state, &before_publication);
    let summary = artifact(&completed, "summaryJsonPath");
    let summary_bytes = fs::read(summary).unwrap();
    let orphan = reports.join("generation-2");
    fs::create_dir_all(&orphan).unwrap();
    fs::write(orphan.join("summary.json"), b"{}").unwrap();
    fs::write(orphan.join("summary.md"), "orphan").unwrap();

    assert_eq!(published_summaries(&reports).len(), 2);
    assert_eq!(fs::read(summary).unwrap(), summary_bytes);
    assert!(artifact(&completed, "detailsPath").is_file());
}

/// Incompatible committed records fail before allocating another generation.
#[test]
fn incompatible_latest_schema_preserves_publication_state() {
    let audit = Audit::new("");
    let reports = audit.state.join("reports");
    _ = parse(report(&audit.state, &TestClock).unwrap());
    let latest_path = reports.join("latest.json");
    let mut latest: Value = from_slice(&fs::read(&latest_path).unwrap()).unwrap();
    latest["schemaVersion"] = json!(2);
    let incompatible_latest = serde_json::to_vec_pretty(&latest).unwrap();
    fs::write(&latest_path, &incompatible_latest).unwrap();
    let before_publication = directory_identities(&reports);

    let error = report(&audit.state, &TestClock).unwrap_err();

    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    assert_eq!(fs::read(&latest_path).unwrap(), incompatible_latest);
    assert_eq!(
        generation_directories(&reports),
        [reports.join("generation-1")]
    );
    assert_directory_identities_preserved(&reports, &before_publication);
}

/// A source change at the final validation leaves only an inert generation.
#[test]
fn final_source_validation_failure_preserves_latest_and_advances_on_retry() {
    let audit = Audit::new("");
    let reports = audit.state.join("reports");
    let first = parse(report(&audit.state, &TestClock).unwrap());
    let first_latest = fs::read(reports.join("latest.json")).unwrap();
    let source = audit._root.path().join("repository/lib.rs");
    let publication = ResourceLock::open(
        &reports.join("publication"),
        LockMode::Exclusive,
        &TestClock,
    )
    .unwrap();
    let before_failure = directory_identities(&reports);
    let clock = SourceChangingClock {
        publication: RefCell::new(Some(publication)),
        source: source.clone(),
        replacement: "pub fn changed() {}",
    };

    report(&audit.state, &clock).unwrap_err();
    assert_directory_identities_preserved(&reports, &before_failure);
    assert_eq!(fs::read(reports.join("latest.json")).unwrap(), first_latest);
    assert!(reports.join("generation-2").is_dir());
    assert!(!reports.join("generation-2/manifest.json").exists());
    assert_eq!(published_summaries(&reports).len(), 2);

    fs::write(&source, "").unwrap();
    let before_retry = directory_identities(&reports);
    let retry = parse(report(&audit.state, &TestClock).unwrap());
    assert_directory_identities_preserved(&reports, &before_retry);
    assert_eq!(
        artifact(&retry, "summaryJsonPath").parent().unwrap(),
        fs::canonicalize(reports.join("generation-3")).unwrap()
    );
    assert!(reports.join("generation-2").is_dir());
    assert_ne!(
        artifact(&retry, "summaryJsonPath"),
        artifact(&first, "summaryJsonPath")
    );
}

/// Windows directory consumers must not be disrupted by publication or retry.
#[cfg(windows)]
#[test]
fn report_generations_tolerate_deny_delete_and_watcher_directory_handles() {
    for share_delete in [false, true] {
        let audit = Audit::new("");
        let reports = audit.state.join("reports");
        _ = parse(report(&audit.state, &TestClock).unwrap());
        let prior_generation = reports.join("generation-1");
        let reports_handle = open_directory_handle(&reports, share_delete);
        let generation_handle = open_directory_handle(&prior_generation, share_delete);
        let first_latest = fs::read(reports.join("latest.json")).unwrap();
        let source = audit._root.path().join("repository/lib.rs");
        let publication = ResourceLock::open(
            &reports.join("publication"),
            LockMode::Exclusive,
            &TestClock,
        )
        .unwrap();
        let clock = SourceChangingClock {
            publication: RefCell::new(Some(publication)),
            source: source.clone(),
            replacement: "pub fn changed() {}",
        };

        report(&audit.state, &clock).unwrap_err();
        assert_eq!(fs::read(reports.join("latest.json")).unwrap(), first_latest);
        fs::write(&source, "").unwrap();
        let retry = parse(report(&audit.state, &TestClock).unwrap());
        assert_eq!(
            artifact(&retry, "summaryJsonPath").parent().unwrap(),
            fs::canonicalize(reports.join("generation-3")).unwrap()
        );
        assert_report_manifest(&reports.join("generation-3"), 3);
        drop(generation_handle);
        drop(reports_handle);
    }
}

#[test]
fn reports_preserve_caller_attribution_and_test_gaps_in_both_views() {
    let audit = Audit::new(
        "
#[cfg(test)]
fn helper() { assert_eq!(1, 1); }
#[test]
fn native_caller() { helper(); }
#[test]
fn agent_caller() { let check = helper; check(); }
#[test]
fn smoke_without_assertions() {}
",
    );
    let assertion = &audit.inventory["assertions"][0];
    let id = &assertion["id"];
    let test_id = |name| {
        audit.inventory["tests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|test| test["name"] == name)
            .unwrap()["id"]
            .as_str()
            .unwrap()
    };
    let native = test_id("native_caller");
    let agent = test_id("agent_caller");
    assert_eq!(assertion["callingTestIds"], json!([native]));
    let mut row = incidental(id, "citations");
    row["callingTestIds"] = json!([agent]);
    record_batch(&audit.state, &audit.classification(&row), &TestClock).unwrap();

    let result = parse(report(&audit.state, &TestClock).unwrap());
    let details = read_json(artifact(&result, "detailsJsonPath"));
    assert!(result.get("tracePath").is_none());
    assert!(result.get("testInventoryPath").is_none());
    let generation = artifact(&result, "detailsJsonPath").parent().unwrap();
    let artifact_names = fs::read_dir(generation)
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.unwrap();
            (entry
                .path()
                .extension()
                .is_none_or(|extension| extension != "lock"))
            .then(|| entry.file_name())
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        artifact_names,
        [
            "details.json",
            "details.md",
            "index.html",
            "manifest.json",
            "summary.json",
            "summary.md"
        ]
        .map(Into::into)
        .into_iter()
        .collect::<BTreeSet<_>>()
    );
    assert_report_manifest(generation, 1);
    assert_eq!(
        artifact(&result, "viewerPath"),
        generation.join("index.html")
    );
    assert_eq!(details["repositoryRoot"], audit.inventory["repositoryRoot"]);
    assert_eq!(details["scopePaths"], json!(["lib.rs"]));
    let callers = [agent, native].into_iter().collect::<BTreeSet<_>>();
    for caller in &callers {
        let tests = details["testInventory"].as_array().unwrap();
        let test = tests.iter().find(|test| test["id"] == *caller).unwrap();
        assert_eq!(test["sharedAssertionIds"], json!([id]));
        assert_eq!(test["assertionCount"], 1);
        assert_eq!(test["incidentalOnly"], true);
    }
    let tests = details["testInventory"].as_array().unwrap();
    let smoke = tests
        .iter()
        .find(|test| test["name"] == "smoke_without_assertions")
        .unwrap();
    assert_eq!(smoke["assertionCount"], 0);
    assert_eq!(smoke["incidentalOnly"], false);
    let summary = read_json(artifact(&result, "summaryJsonPath"));
    assert_eq!(summary["incidentalOnlyCount"], 2);
    assert_eq!(summary["noCountedAssertionCount"], 1);
    let text = fs::read_to_string(artifact(&result, "summaryPath")).unwrap();
    assert!(text.contains("per-assertion caller-subject records, not distinct tests"));
    assert!(text.contains("Test perspective records"));
    assert!(
        text.contains("`smoke_without_assertions`") && text.contains("has no counted assertion")
    );
    assert!(text.contains("`agent_caller`") && text.contains("has only incidental checks"));
    let markdown = fs::read_to_string(artifact(&result, "detailsPath")).unwrap();
    assert!(
        markdown
            .lines()
            .any(|line| callers.iter().all(|id| line.contains(id)))
    );
    assert!(
        markdown
            .lines()
            .any(|line| line.contains("agent_caller") && line.contains(id.as_str().unwrap()))
    );
}

#[test]
fn viewer_embeds_only_scoped_source_and_inert_exact_evidence() {
    let dangerous = r#"</script><img src=x onerror="window.auditViewerExecuted = true">"#;
    let audit = Audit::with_files(
        &[
            (
                "src/lib.rs",
                &format!(
                    r#"// {dangerous}
#[test]
fn same_line() {{ assert!(true); assert_eq!("safe", "safe"); }}
#[test]
fn smoke_without_assertions() {{}}
"#
                ),
            ),
            (
                "docs/public.md",
                "# Public behavior\n\nThe operation returns the documented value.\n",
            ),
        ],
        &["src/lib.rs"],
    );
    let evidence: Value = parse(
        search(
            &audit.state,
            "operation documented value",
            Some("documentation"),
            20,
            &TestClock,
        )
        .unwrap(),
    );
    let citation = evidence["results"][0]["matches"][0].clone();
    let documented_id = &audit.inventory["assertions"][0]["id"];
    let incidental_id = &audit.inventory["assertions"][1]["id"];
    let mut documented = incidental(documented_id, "citations");
    documented["actualOutcome"] = json!("The predicate observes the documented public behavior.");
    documented["labels"] = json!([{
        "classification": "Documented",
        "evidenceStatus": "Confirmed",
        "observedFact": "The predicate observes the documented public behavior.",
        "rationale": format!(
            "Recorded prose remains inert: {dangerous} and **is not rendered as Markdown**."
        ),
        "decisiveClause": "The operation returns the documented value.",
        "observationStrength": "exact",
        "citations": [{
            "path": citation["path"],
            "line": citation["line"],
            "endLine": citation["endLine"],
            "owner": citation["owner"],
            "sourceRole": citation["sourceRole"],
            "excerpt": citation["excerpt"]
        }],
        "incidentalReason": null,
        "passingCounterexample": null
    }]);
    record_batch(&audit.state, &audit.classification(&documented), &TestClock).unwrap();
    record_batch(
        &audit.state,
        &audit.classification(&incidental(incidental_id, "citations")),
        &TestClock,
    )
    .unwrap();

    let receipt = parse(report(&audit.state, &TestClock).unwrap());
    let html = fs::read_to_string(artifact(&receipt, "viewerPath")).unwrap();
    assert!(html.contains("summary.testPerspectiveCounts"));
    assert!(html.contains("per-assertion caller-subject records, not distinct tests"));
    assert!(!html.contains(dangerous));
    let viewer = embedded_viewer_data(&html);
    assert_eq!(viewer["schemaVersion"], 1);
    assert_eq!(viewer["files"].as_array().unwrap().len(), 1);
    assert_eq!(viewer["files"][0]["path"], "src/lib.rs");
    assert!(
        viewer["files"][0]["source"]
            .as_str()
            .unwrap()
            .contains(dangerous)
    );
    assert!(
        viewer["details"]["assertionTrace"][0]["classification"]["labels"][0]["rationale"]
            .as_str()
            .unwrap()
            .contains(dangerous)
    );
    let assertion_rows = viewer["details"]["assertionTrace"].as_array().unwrap();
    assert_eq!(assertion_rows.len(), 2);
    assert_eq!(
        assertion_rows[0]["assertion"]["line"],
        assertion_rows[1]["assertion"]["line"]
    );
    let smoke = viewer["details"]["testInventory"]
        .as_array()
        .unwrap()
        .iter()
        .find(|test| test["name"] == "smoke_without_assertions")
        .unwrap();
    assert_eq!(smoke["assertionCount"], 0);
    let citation = &assertion_rows[0]["classification"]["labels"][0]["citations"][0];
    assert_eq!(citation["path"], "docs/public.md");
    assert!(
        viewer["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|file| file["path"] != "docs/public.md")
    );
}

#[test]
fn viewer_embeds_source_for_explicit_and_normalized_root_scopes() {
    for scope in [".", ""] {
        let audit = Audit::with_files(
            &[("src/lib.rs", "pub fn source() -> bool { true }\n")],
            &[scope],
        );
        let receipt = parse(report(&audit.state, &TestClock).unwrap());
        let viewer =
            embedded_viewer_data(&fs::read_to_string(artifact(&receipt, "viewerPath")).unwrap());
        assert_eq!(viewer["files"].as_array().unwrap().len(), 1, "{scope:?}");
        assert_eq!(viewer["files"][0]["path"], "src/lib.rs", "{scope:?}");
    }
}

#[test]
fn classifications_require_distinct_observed_facts_for_multiple_labels() {
    let audit = Audit::new("#[test]\nfn checks() { assert!(true); }\n");
    let id = &audit.inventory["assertions"][0]["id"];
    let mut row = incidental(id, "citations");
    let second = row["labels"][0].clone();
    row["labels"].as_array_mut().unwrap().push(second);
    let _error = record_batch(&audit.state, &audit.classification(&row), &TestClock).unwrap_err();

    row["labels"][1]["classification"] = json!("Implicit");
    row["labels"][1]["evidenceStatus"] = json!("Ambiguous");
    row["labels"][1]
        .as_object_mut()
        .unwrap()
        .remove("incidentalReason");
    row["reviewReason"] =
        json!("Documentation clarification: Clarify whether this implicit fact is promised.");
    let _error = record_batch(&audit.state, &audit.classification(&row), &TestClock).unwrap_err();
}

#[test]
fn clarification_groups_require_a_stable_meaning_across_batches() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let first_id = &audit.inventory["assertions"][0]["id"];
    let second_id = &audit.inventory["assertions"][1]["id"];
    let mut first = incidental(first_id, "citations");
    first["reviewReason"] = json!("Documentation clarification: Are unreadable sockets errors?");
    first["clarificationGroup"] = json!({
        "id": "unreadable-socket-policy",
        "question": "Do unreadable sockets fail as errors?",
        "rationale": "The socket transport defines one governing failure policy."
    });
    record_batch(&audit.state, &audit.classification(&first), &TestClock).unwrap();

    let mut conflicting = incidental(second_id, "citations");
    conflicting["reviewReason"] =
        json!("Documentation clarification: Do socket read failures become errors?");
    conflicting["clarificationGroup"] = json!({
        "id": "unreadable-socket-policy",
        "question": "Do unreadable socket resources fail as errors?",
        "rationale": "One answer governs socket read failures."
    });
    let journal = audit.journal();
    let _error = record_batch(
        &audit.state,
        &audit.classification(&conflicting),
        &TestClock,
    )
    .unwrap_err();

    assert_eq!(audit.journal(), journal);

    conflicting["clarificationGroup"] = json!({
        "id": "unreadable-image-policy",
        "question": "Do unreadable images fail as errors?",
        "rationale": "The image decoder defines a separate failure policy."
    });
    conflicting["reviewReason"] =
        json!("Documentation clarification: Do unrelated image reads become errors?");
    record_batch(
        &audit.state,
        &audit.classification(&conflicting),
        &TestClock,
    )
    .unwrap();
}

#[test]
fn clarification_group_ids_require_an_alphanumeric_first_character() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let id = &audit.inventory["assertions"][0]["id"];
    let mut row = incidental(id, "citations");
    row["reviewReason"] = json!("Documentation clarification: Which policy applies?");
    row["clarificationGroup"] = json!({
        "id": "-shared-policy",
        "question": "Which policy applies?",
        "rationale": "One answer governs both requests."
    });

    let _error = record_batch(&audit.state, &audit.classification(&row), &TestClock).unwrap_err();
}

#[test]
fn multiple_label_records_can_share_one_classification_kind() {
    let duplicate_audit = Audit::new("#[test]\nfn checks() { assert!(true); }\n");
    let mut duplicate_kind = incidental(
        &duplicate_audit.inventory["assertions"][0]["id"],
        "citations",
    );
    duplicate_kind["labels"] = json!([
        duplicate_kind["labels"][0].clone(),
        {
            "classification": "Incidental",
            "evidenceStatus": "Confirmed",
            "observedFact": "A second incidental fact",
            "rationale": "A separate private predicate fact is observed.",
            "citations": [],
            "incidentalReason": "The second fact is private implementation detail.",
            "observationStrength": "exact"
        }
    ]);
    record_batch(
        &duplicate_audit.state,
        &duplicate_audit.classification(&duplicate_kind),
        &TestClock,
    )
    .unwrap();
}

#[test]
fn implicit_labels_require_structured_review_reason_and_reject_unstructured_reasons() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let first_id = &audit.inventory["assertions"][0]["id"];
    let second_id = &audit.inventory["assertions"][1]["id"];
    let journal = audit.journal();

    let mut implicit = json!({
        "assertionId": first_id,
        "actualOutcome": "The predicate observes a plausible public guarantee.",
        "judgmentBasis": "predicateEvidence",
        "labels": [{
            "classification": "Implicit",
            "evidenceStatus": "Ambiguous",
            "observedFact": "The public shape suggests a stable guarantee",
            "rationale": "The name implies a guarantee without explicit wording.",
            "citations": [],
            "observationStrength": "exact"
        }],
        "callingTestIds": [],
        "testPerspectives": [],
    });

    // Implicit labels without reviewReason must be rejected without mutating the journal.
    let _error =
        record_batch(&audit.state, &audit.classification(&implicit), &TestClock).unwrap_err();

    assert_eq!(audit.journal(), journal);

    // Unstructured reviewReason text and prefix-only blank detail must be rejected.
    implicit["reviewReason"] = json!("Please check whether this behavior is promised.");
    let _error =
        record_batch(&audit.state, &audit.classification(&implicit), &TestClock).unwrap_err();

    assert_eq!(audit.journal(), journal);

    implicit["reviewReason"] = json!("Documentation clarification:   \t ");
    let _error =
        record_batch(&audit.state, &audit.classification(&implicit), &TestClock).unwrap_err();

    assert_eq!(audit.journal(), journal);

    // Documentation alignment: is reserved for resolved non-Implicit rows, not Implicit rows.
    implicit["reviewReason"] =
        json!("Documentation alignment: Align wording with maintainer intent.");
    let _error =
        record_batch(&audit.state, &audit.classification(&implicit), &TestClock).unwrap_err();

    assert_eq!(audit.journal(), journal);

    // Structured prefixes with nonblank detail are accepted for Implicit and Incidental rows.
    implicit["reviewReason"] =
        json!("Documentation clarification: Clarify whether this implicit behavior is promised.");
    record_batch(&audit.state, &audit.classification(&implicit), &TestClock).unwrap();

    let mut undecidable = incidental(second_id, "citations");
    undecidable["reviewReason"] =
        json!("Undecidable with available evidence: Bounded sources do not resolve applicability.");
    record_batch(
        &audit.state,
        &audit.classification(&undecidable),
        &TestClock,
    )
    .unwrap();

    let receipt = parse(report(&audit.state, &TestClock).unwrap());
    assert_eq!(receipt["clarificationRequestCount"], 2);
    assert_eq!(receipt["clarificationGroupCount"], 0);
    assert_eq!(receipt["undecidableReviewCount"], 1);
}

#[test]
fn batch_display_lists_registered_clarification_groups_and_reports_group_counts() {
    let audit = Audit::new(TWO_ASSERTIONS);
    let first_export = audit.export("batch-1.json", 1);
    let first_batch = read_json(artifact(&first_export, "batchPath"));
    let first_id = &first_batch["assertions"][0]["id"];

    // Before any group is registered, the display does not list registered groups.
    let first_display = fs::read_to_string(artifact(&first_export, "displayPath")).unwrap();
    assert!(!first_display.contains("registered clarification groups:"));

    let mut first_row = incidental(first_id, "citationHandles");
    first_row["reviewReason"] =
        json!("Documentation clarification: Are unreadable sockets errors?");
    first_row["clarificationGroup"] = json!({
        "id": "unreadable-socket-policy",
        "question": "Do unreadable sockets fail?\nOr return | rationale=ignored?",
        "rationale": "The socket transport defines one governing failure policy."
    });
    let first_submission = audit.state.join("sub-1.json");
    write_submission(&first_submission, &first_export, &first_row);
    let next_path = audit.state.join("batch-2.json");
    let second_export = parse(
        submit(
            &audit.state,
            artifact(&first_export, "batchPath"),
            &first_submission,
            &next_path,
            1,
            &TestClock,
        )
        .unwrap(),
    );

    // Subsequent batch displays surface the exact JSON-encoded registered group for cross-batch reuse.
    let second_next = &second_export["nextBatch"];
    let second_display = fs::read_to_string(artifact(second_next, "displayPath")).unwrap();
    assert!(second_display.contains("registered clarification groups:"));
    assert!(second_display.contains(
        r#"  group unreadable-socket-policy: question="Do unreadable sockets fail?\nOr return | rationale=ignored?" | rationale="The socket transport defines one governing failure policy.""#
    ));

    let second_batch = read_json(artifact(second_next, "batchPath"));
    let second_id = &second_batch["assertions"][0]["id"];
    let mut second_row = incidental(second_id, "citationHandles");
    second_row["reviewReason"] =
        json!("Documentation clarification: Do socket read failures return errors?");
    second_row["clarificationGroup"] = first_row["clarificationGroup"].clone();
    let second_submission = audit.state.join("sub-2.json");
    write_submission(&second_submission, second_next, &second_row);
    let final_next = audit.state.join("batch-3.json");
    submit(
        &audit.state,
        artifact(second_next, "batchPath"),
        &second_submission,
        &final_next,
        1,
        &TestClock,
    )
    .unwrap();

    let receipt = parse(report(&audit.state, &TestClock).unwrap());
    let summary_json = read_json(artifact(&receipt, "summaryJsonPath"));
    let summary_md = fs::read_to_string(artifact(&receipt, "summaryPath")).unwrap();
    assert_eq!(receipt["clarificationRequestCount"], 2);
    assert_eq!(receipt["clarificationGroupCount"], 1);
    assert_eq!(receipt["undecidableReviewCount"], 0);
    assert_eq!(summary_json["clarificationRequestCount"], 2);
    assert_eq!(summary_json["clarificationGroupCount"], 1);
    assert_eq!(summary_json["undecidableReviewCount"], 0);
    assert!(summary_md.contains("- Clarification requests: 2"));
    assert!(summary_md.contains("- Clarification groups: 1"));
    assert!(summary_md.contains("- Undecidable review sites: 0"));
}

#[test]
fn reports_emit_high_priority_missing_clarification_requests_diagnostic() {
    // Non-empty contractProfile.unresolved with 0 open clarification requests emits missingClarificationRequests.
    let root = Builder::new()
        .prefix("ss-ai-test-audit-unresolved-profile-")
        .tempdir()
        .unwrap();
    let repository = root.path().join("repository");
    let state = root.path().join("state");
    fs::create_dir_all(repository.join(".git")).unwrap();
    fs::write(
        repository.join("lib.rs"),
        "#[test]\nfn checks() { assert!(true); }\n",
    )
    .unwrap();
    let profile_path = root.path().join("contract-profile.json");
    write_json(
        &profile_path,
        &json!({
            "schemaVersion": 3,
            "name": "unresolved-policy",
            "interface": "Rust library",
            "audience": "downstream callers",
            "entryPoints": ["lib.rs"],
            "internalSurfaces": [],
            "subjectScopes": [{"id": "repository", "pathPrefix": "."}],
            "authorities": [],
            "unresolved": ["Clarify whether panic message wording is part of the public contract."]
        }),
    );
    initialize_with_profile(
        &repository,
        &[PathBuf::from("lib.rs")],
        None,
        Some(&profile_path),
        &state,
        &FixtureGit(&repository),
        &TestClock,
    )
    .unwrap();
    let inventory = read_json(state.join("inventory.json"));
    let state_record = read_json(state.join("audit-state.json"));
    let mut row = incidental(&inventory["assertions"][0]["id"], "citations");
    row["testPerspectives"] = json!([{
        "testId": inventory["tests"][0]["id"],
        "subjectScopeId": "repository",
        "perspective": "internal"
    }]);
    row["labels"][0]["inspectedAuthorityRuleIds"] = json!([]);
    row["labels"][0]["missingPremise"] =
        json!("No public wording promises this internal predicate.");
    let classification_path = state.join("classify.json");
    write_json(
        &classification_path,
        &json!({
            "schemaVersion": 4,
            "auditId": state_record["auditId"],
            "snapshotSha256": state_record["snapshotSha256"],
            "assertions": [row]
        }),
    );
    record_batch(&state, &classification_path, &TestClock).unwrap();
    let receipt = parse(report(&state, &TestClock).unwrap());
    assert_eq!(receipt["clarificationRequestCount"], 0);
    let details = read_json(artifact(&receipt, "detailsJsonPath"));
    let missing = details["consistencyDiagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "missingClarificationRequests")
        .expect("Non-empty contractProfile.unresolved with 0 open clarification requests must emit missingClarificationRequests");
    assert_eq!(missing["priority"], "high");
}

/// Locates summaries only through a fully validated committed report pointer.
fn published_summaries(directory: &Path) -> Vec<PathBuf> {
    let latest_path = directory.join("latest.json");
    if !latest_path.exists() {
        return Vec::new();
    }
    let latest_bytes = fs::read(latest_path).unwrap();
    let latest: PublishedReportPointer = from_slice(&latest_bytes).unwrap();
    assert_eq!(latest.schema_version, 1);
    assert_eq!(
        latest.directory,
        format!("generation-{}", latest.generation)
    );

    let generation = directory.join(&latest.directory);
    let manifest_bytes = fs::read(generation.join("manifest.json")).unwrap();
    let manifest: PublishedReportManifest = from_slice(&manifest_bytes).unwrap();
    assert_eq!(manifest.schema_version, 1);
    assert_eq!(manifest.generation, latest.generation);
    assert!(manifest.complete);
    assert_eq!(
        latest.manifest_sha256,
        format!("{:x}", Sha256::digest(&manifest_bytes))
    );

    let summary_json = generation.join("summary.json");
    let summary_markdown = generation.join("summary.md");
    for (path, expected) in [
        (
            &generation.join("index.html"),
            &manifest.artifacts.index_html,
        ),
        (
            &generation.join("details.json"),
            &manifest.artifacts.details_json,
        ),
        (
            &generation.join("details.md"),
            &manifest.artifacts.details_markdown,
        ),
        (&summary_markdown, &manifest.artifacts.summary_markdown),
        (&summary_json, &manifest.artifacts.summary_json),
    ] {
        assert_eq!(
            format!("{:x}", Sha256::digest(fs::read(path).unwrap())),
            *expected
        );
    }

    vec![summary_json, summary_markdown]
}

/// Captures every existing directory's stable filesystem identity by relative path.
fn directory_identities(root: &Path) -> BTreeMap<PathBuf, Handle> {
    fn visit(root: &Path, directory: &Path, identities: &mut BTreeMap<PathBuf, Handle>) {
        let relative = directory.strip_prefix(root).unwrap().to_owned();
        identities.insert(relative, Handle::from_path(directory).unwrap());
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                visit(root, &entry.path(), identities);
            }
        }
    }

    let root = fs::canonicalize(root).unwrap();
    let mut identities = BTreeMap::new();
    visit(&root, &root, &mut identities);
    identities
}

/// Proves publication neither renamed nor deleted any directory it started with.
fn assert_directory_identities_preserved(root: &Path, before: &BTreeMap<PathBuf, Handle>) {
    let root = fs::canonicalize(root).unwrap();
    for (relative, identity) in before {
        let path = root.join(relative);
        assert!(
            path.is_dir(),
            "pre-existing directory disappeared or was renamed: {}",
            path.display()
        );
        let current = Handle::from_path(&path).unwrap();
        assert_eq!(
            &current,
            identity,
            "pre-existing directory changed identity: {}",
            path.display()
        );
    }
}

/// Lists committed and uncommitted generation paths without interpreting orphan payloads.
fn generation_directories(reports: &Path) -> Vec<PathBuf> {
    fs::read_dir(reports)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("generation-")
        })
        .collect()
}

/// Verifies the committed manifest and pointer against the exact artifact bytes.
fn assert_report_manifest(generation: &Path, expected_generation: u64) {
    let manifest_bytes = fs::read(generation.join("manifest.json")).unwrap();
    let manifest: Value = from_slice(&manifest_bytes).unwrap();
    assert_eq!(manifest["schemaVersion"], 1);
    assert_eq!(manifest["generation"], expected_generation);
    assert_eq!(manifest["complete"], true);
    assert_eq!(manifest["artifacts"].as_object().unwrap().len(), 5);
    for name in [
        "index.html",
        "details.json",
        "details.md",
        "summary.md",
        "summary.json",
    ] {
        assert_eq!(
            manifest["artifacts"][name],
            format!(
                "{:x}",
                Sha256::digest(fs::read(generation.join(name)).unwrap())
            )
        );
    }

    let reports = generation.parent().unwrap();
    let latest: Value = from_slice(&fs::read(reports.join("latest.json")).unwrap()).unwrap();
    assert_eq!(latest["schemaVersion"], 1);
    assert_eq!(latest["generation"], expected_generation);
    assert_eq!(
        latest["directory"],
        generation.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(
        latest["manifestSha256"],
        format!("{:x}", Sha256::digest(manifest_bytes))
    );
}

/// Opens a directory with share modes representative of Windows consumers.
#[cfg(windows)]
fn open_directory_handle(path: &Path, share_delete: bool) -> File {
    // FILE_FLAG_BACKUP_SEMANTICS permits CreateFileW-style access to directories.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    // FILE_SHARE_READ and FILE_SHARE_WRITE allow ordinary metadata and file access.
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    // FILE_SHARE_DELETE matches watcher-compatible consumers while remaining optional.
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;

    let share_mode = if share_delete {
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    } else {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    };
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .share_mode(share_mode)
        .open(path)
        .unwrap()
}

/// Builds an incidental row in either the compact or low-level format.
fn incidental(id: &Value, evidence_field: &str) -> Value {
    json!({
        "assertionId": id,
        "actualOutcome": "The fixture observes a local value.",

        "judgmentBasis": "predicateEvidence",
        "labels": [{
            "classification": "Incidental",
            "evidenceStatus": "Confirmed",
            "observedFact": "The predicate observes a test-local value",
            "rationale": "The value is local to the test.",
            (evidence_field): [],
            "incidentalReason": "No public contract specifies this value.",
            "observationStrength": "exact"
        }],
        "callingTestIds": [],
        "testPerspectives": [],
    })
}

/// Persists a compact submission explicitly bound to its exported batch.
fn write_submission(path: &Path, receipt: &Value, row: &Value) {
    write_json(
        path,
        &json!({
            "schemaVersion": 4,
            "batchFingerprint": receipt["batchFingerprint"],
            "rows": [row],
        }),
    );
}

/// Resolves an artifact using its returned path rather than guessing a generation.
fn artifact<'a>(receipt: &'a Value, key: &str) -> &'a Path {
    Path::new(receipt[key].as_str().unwrap())
}

/// Decodes a JSON command result.
fn parse(text: impl AsRef<str>) -> Value {
    from_str(text.as_ref()).unwrap()
}

/// Reads a generated JSON document from its workflow path.
fn read_json(path: impl AsRef<Path>) -> Value {
    from_slice(&fs::read(path).unwrap()).unwrap()
}

/// Extracts the inert JSON payload embedded in the self-contained report viewer.
fn embedded_viewer_data(html: &str) -> Value {
    let marker = r#"<script id="audit-data" type="application/json">"#;
    let (_, after_marker) = html.split_once(marker).unwrap();
    let (payload, _) = after_marker.split_once("</script>").unwrap();
    from_str(payload).unwrap()
}

/// Writes a JSON input fixture.
fn write_json(path: &Path, value: &Value) {
    fs::write(path, to_vec(value).unwrap()).unwrap();
}
