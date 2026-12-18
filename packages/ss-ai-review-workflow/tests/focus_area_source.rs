//! Exercises source identity and coverage against real filesystem paths.

use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
#[cfg(unix)]
use serde_json::json;
#[cfg(unix)]
use ss_ai_review_workflow::focus_area_expansion::{Operation, update};
#[cfg(unix)]
use ss_ai_review_workflow::focus_area_map::{MapOperation, assemble, update as update_map};
use ss_ai_review_workflow::focus_area_source::{SourceSnapshot, Span};
use ss_ai_runtime::Clock;
use tempfile::{Builder, TempDir};

/// Unexpected contention fails immediately in an isolated fixture.
struct TestClock;

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp::MIN
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Unexpected contention in an isolated fixture")
    }
}

/// Keeps each source tree in an OS-managed temporary directory outside the checkout.
struct Fixture(
    PathBuf,
    #[expect(
        dead_code,
        reason = "The temporary directory is retained only for its drop cleanup"
    )]
    TempDir,
);

impl Fixture {
    fn new() -> Self {
        let directory = Builder::new()
            .prefix("ss-ai-focus-source-")
            .tempdir()
            .unwrap();
        let path = directory.path().to_owned();
        for root in ["instruction-set-source", "instruction-set-raw"] {
            fs::create_dir_all(path.join(root)).unwrap();
            fs::write(path.join(root).join("guide.md"), "# Rule\nKeep it.\n").unwrap();
        }
        Self(path, directory)
    }
}

/// Builds an already published, complete map for failure-preservation checks.
#[cfg(unix)]
fn assemble_fixture(fixture: &Fixture) -> (PathBuf, PathBuf) {
    let session = &fixture.0;
    update(session, Operation::Initialize, &TestClock).unwrap();
    update(session, Operation::Finalize, &TestClock).unwrap();
    let span = |root| json!({"root":root,"path":"guide.md","startLine":1,"endLine":2});
    let map = json!({"schemaVersion":2,"categories":[{"id":"rules","title":"Rules"}],
        "chapters":[{"id":"rule","categoryId":"rules","content":span("instruction-set-raw"),
            "sources":[span("instruction-set-source")],"applicability":[{
                "effectiveScope":"Unrestricted","declarations":[],"origins":[],"uncertainties":[]}]}]});
    let path = session.join("map.json");
    update_map(
        session,
        &path,
        MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &TestClock,
    )
    .unwrap();
    assemble(session, &path, &TestClock).unwrap();
    let current: serde_json::Value =
        serde_json::from_slice(&fs::read(session.join("assembly-current.json")).unwrap()).unwrap();
    let assembly = session.join(
        current
            .get("assemblyRelativeDir")
            .and_then(serde_json::Value::as_str)
            .unwrap(),
    );
    (path, assembly)
}

#[cfg(unix)]
#[test]
fn colliding_files_are_rejected_before_publication() {
    for root in ["instruction-set-source", "instruction-set-raw"] {
        let fixture = Fixture::new();
        let (map, assembly) = assemble_fixture(&fixture);
        let output = assembly.join("focus-areas/focus-rules.md");
        let catalog = assembly.join("instruction-set-categories.md");
        let original_output = fs::read(&output).unwrap();
        let original_catalog = fs::read(&catalog).unwrap();
        let tree = fixture.0.join(root);
        fs::create_dir_all(tree.join("nested")).unwrap();
        let nested = tree.join("nested/rule.md");
        let literal = tree.join("nested\\rule.md");
        fs::write(&nested, "Nested source\n").unwrap();
        fs::write(&literal, "Different source\n").unwrap();

        let error = SourceSnapshot::read(&fixture.0, &TestClock).unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
        assemble(&fixture.0, &map, &TestClock).unwrap_err();
        assert_eq!(fs::read(output).unwrap(), original_output);
        assert_eq!(fs::read(catalog).unwrap(), original_catalog);
        fs::remove_file(literal).unwrap();
        if root == "instruction-set-raw" {
            let error = assemble(&fixture.0, &map, &TestClock).unwrap_err();
            assert_eq!(
                ss_ai_runtime::classification(&error),
                ss_ai_runtime::ErrorKind::InvalidInput
            );
        }
        fs::remove_file(nested).unwrap();
        assemble(&fixture.0, &map, &TestClock).unwrap();
    }
}

#[test]
fn separate_roots_and_separator_aliases_preserve_sources() {
    let fixture = Fixture::new();
    for root in ["instruction-set-source", "instruction-set-raw"] {
        let tree = fixture.0.join(root);
        fs::create_dir_all(tree.join("nested")).unwrap();
        fs::write(tree.join("nested/rule.md"), root).unwrap();
    }
    let snapshot = SourceSnapshot::read(&fixture.0, &TestClock).unwrap();
    for root in ["instruction-set-source", "instruction-set-raw"] {
        for path in ["nested/rule.md", "nested\\rule.md"] {
            let span = Span {
                root: root.into(),
                path: path.into(),
                start_line: 1,
                end_line: 1,
            };
            assert_eq!(snapshot.span(&span).unwrap(), [root]);
        }
    }
    assert_eq!(snapshot.files().count(), 4);
}

#[test]
fn split_roots_keep_logical_source_names_independent_of_directories() {
    let fixture = Fixture::new();
    let source = fixture.0.join("is/a1b2c3d4");
    let raw = fixture.0.join("published/instruction-set-raw");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&raw).unwrap();
    fs::write(source.join("guide.md"), "Direct\n").unwrap();
    fs::write(raw.join("guide.md"), "Rendered\n").unwrap();

    let snapshot = SourceSnapshot::read_split(&source, &raw, &TestClock).unwrap();

    assert_eq!(
        snapshot
            .span(&Span {
                root: "instruction-set-source".to_owned(),
                path: "guide.md".to_owned(),
                start_line: 1,
                end_line: 1,
            })
            .unwrap(),
        ["Direct"]
    );
    assert_eq!(snapshot.raw_output("guide.md").unwrap(), ["Rendered"]);
}

#[cfg(unix)]
#[test]
fn lone_literal_backslash_is_still_addressable() {
    let fixture = Fixture::new();
    fs::write(
        fixture.0.join("instruction-set-raw/nested\\rule.md"),
        "Literal name",
    )
    .unwrap();
    let snapshot = SourceSnapshot::read(&fixture.0, &TestClock).unwrap();
    assert_eq!(
        snapshot.raw_output("nested/rule.md").unwrap(),
        ["Literal name"]
    );
}

#[test]
fn distinct_case_is_preserved_when_the_filesystem_supports_it() {
    let fixture = Fixture::new();
    let tree = fixture.0.join("instruction-set-raw");
    fs::write(tree.join("Case.md"), "Upper").unwrap();
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tree.join("case.md"))
    {
        Ok(_) => fs::write(tree.join("case.md"), "Lower").unwrap(),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return,
        Err(error) => panic!("Cannot probe filename case behavior: {error}"),
    }
    let snapshot = SourceSnapshot::read(&fixture.0, &TestClock).unwrap();
    assert_eq!(snapshot.raw_output("Case.md").unwrap(), ["Upper"]);
    assert_eq!(snapshot.raw_output("case.md").unwrap(), ["Lower"]);
}
