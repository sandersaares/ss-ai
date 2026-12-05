//! Exercises bounded reference registration, inheritance, and finalization.
#![no_main]
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "The generated operations and reference sets have fixed small bounds"
)]

use std::fs;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use jiff::Timestamp;
use libfuzzer_sys::fuzz_target;
use ohno::AppError;
use serde_json::{Value, from_slice, from_value, json};
use ss_ai_review_workflow::focus_area_expansion::{
    Operation, OutputSpan, ReferenceInput, ReferenceOutput, ReferenceResult, update,
};
use ss_ai_runtime::Clock;

// Bound both execution time and the number of registered referring contexts.
const MAX_OPERATIONS: usize = 32;
const PARENT_SCOPES: u8 = 4;
const CHILD_SCOPES: u8 = 3;

/// Detects unexpected wall-clock access or contention in isolated fixtures.
struct FakeClock;

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        Timestamp::MIN
    }

    fn wait(&self, _: Duration) -> Result<(), AppError> {
        panic!("Each fuzz input owns its fixtures without contention");
    }
}

/// Keeps each replay's source snapshot and manifest in a separate directory.
struct Fixture {
    root: PathBuf,
    manifest: PathBuf,
}

impl Fixture {
    #[expect(
        clippy::create_dir,
        reason = "Fixtures must never reuse another execution's files"
    )]
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // The counter only assigns unique fixture names, not shared data.
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!(".focus-expansion-fuzz-{}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        for directory in ["instruction-set-source", "instruction-set-raw"] {
            fs::create_dir(root.join(directory)).unwrap();
        }
        fs::write(root.join("instruction-set-source/source.md"), "Direct\n").unwrap();
        // Multiline parent lets fragment claims cover or miss the child link on line 2.
        fs::write(
            root.join("instruction-set-raw/parent.md"),
            "Header\nChild link\nFooter\n",
        )
        .unwrap();
        for name in ["child.md", "extra.md"] {
            fs::write(root.join("instruction-set-raw").join(name), "Reference\n").unwrap();
        }
        Self {
            manifest: root.join("focus-area-expansion-status.json"),
            root,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

/// Tracks expected reference outcomes independently of the stored manifest.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Pending,
    Complete,
    Failed,
}

/// Output shapes generated for the optional `extra` reference.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtraOutput {
    /// Whole-file claim on `extra.md` (does not cover `parent.md:2`).
    WholeExtra,
    /// Fragment on `parent.md` line 1 (misses the child link on line 2).
    ParentMiss,
    /// Fragment on `parent.md` lines 2..=3 (covers the child link on line 2).
    ParentCover,
    /// Whole-file claim on `parent.md` (covers line 2 and shares the range with `parent`).
    ParentWhole,
}

impl ExtraOutput {
    fn covers_child_link(self) -> bool {
        matches!(self, Self::ParentCover | Self::ParentWhole)
    }

    fn to_output(self) -> ReferenceOutput {
        match self {
            Self::WholeExtra => ReferenceOutput::File("extra.md".to_owned()),
            Self::ParentMiss => ReferenceOutput::Span(OutputSpan {
                path: "parent.md".to_owned(),
                start_line: NonZeroU64::new(1).unwrap(),
                end_line: NonZeroU64::new(1).unwrap(),
            }),
            Self::ParentCover => ReferenceOutput::Span(OutputSpan {
                path: "parent.md".to_owned(),
                start_line: NonZeroU64::new(2).unwrap(),
                end_line: NonZeroU64::new(3).unwrap(),
            }),
            Self::ParentWhole => ReferenceOutput::File("parent.md".to_owned()),
        }
    }

    fn to_json(self) -> Value {
        serde_json::to_value(self.to_output()).unwrap()
    }
}

/// Models the small acyclic graph and its ordered referring alternatives.
struct Model {
    parent_scopes: Vec<u8>,
    /// Ordered `(parent_id, scope_index)` registrations on `child`.
    child_edges: Vec<(&'static str, u8)>,
    child: Outcome,
    extra: Option<(Outcome, Option<ExtraOutput>)>,
    finalized: bool,
}

/// Builds one exact source span shared by the authored reference and oracle.
fn span(root: &str, path: &str, line: u64) -> Value {
    json!({"root": root, "path": path, "startLine": line, "endLine": line})
}

/// Constructs a direct or inherited edge with explicit declaration evidence.
fn referrer(parent: Option<&str>, scope: &str) -> Value {
    let source = if parent.is_some() {
        span("instruction-set-raw", "parent.md", 2)
    } else {
        span("instruction-set-source", "source.md", 1)
    };
    json!({"parentId": parent, "source": source, "scope": scope, "declarations": [source]})
}

/// Uses the public wire schema to build typed registration operations.
fn register(id: &str, uri: &str, parent: Option<&str>, scope: &str) -> Operation {
    let input: ReferenceInput = from_value(json!({
        "id": id, "uri": uri, "referrers": [referrer(parent, scope)]
    }))
    .unwrap();
    Operation::Register(input)
}

/// Constructs a successful result for a target's unique output.
fn complete(id: &str, output: &str) -> Operation {
    Operation::Complete(ReferenceResult {
        reference_id: id.to_owned(),
        outputs: vec![output.into()],
        error: None,
    })
}

/// Constructs a failed result without claiming an output.
fn fail(id: &str) -> Operation {
    Operation::Fail(ReferenceResult {
        reference_id: id.to_owned(),
        outputs: Vec::new(),
        error: Some("Unavailable".to_owned()),
    })
}

/// Applies the same operation to independent sessions and checks atomic rejection.
fn apply(fixtures: &[Fixture; 2], make: impl Fn() -> Operation, accepted: bool) {
    let mut previous_result = None;
    for fixture in fixtures {
        let before = fs::read(&fixture.manifest).ok();
        let result = update(&fixture.root, make(), &FakeClock);
        assert_eq!(result.is_ok(), accepted);
        if accepted {
            let result = result.unwrap();
            if let Some(previous) = &previous_result {
                assert_eq!(&result, previous);
            }
            previous_result = Some(result);
        } else {
            assert_eq!(fs::read(&fixture.manifest).ok(), before);
        }
    }
    assert_eq!(
        fs::read(&fixtures[0].manifest).ok(),
        fs::read(&fixtures[1].manifest).ok()
    );
}

/// Builds one expected stored record from the independent outcome model.
fn record(id: &str, referrers: &[Value], outcome: Outcome, outputs: Vec<Value>) -> Value {
    let (state, outputs, error) = match outcome {
        Outcome::Pending => ("Pending", Vec::new(), None),
        Outcome::Complete => ("Complete", outputs, None),
        Outcome::Failed => ("Failed", Vec::new(), Some("Unavailable")),
    };
    json!({
        "id": id, "uri": format!("https://example.invalid/{id}"),
        "referrers": referrers, "state": state, "outputs": outputs, "error": error
    })
}

/// Returns the expected context link for an authored edge.
fn link(id: &str, parent: Option<&str>, scope: &str) -> Value {
    let edge = referrer(parent, scope);
    json!({
        "referenceId": id, "uri": format!("https://example.invalid/{id}"),
        "source": edge["source"], "scope": scope, "declarations": edge["declarations"]
    })
}

/// Compares the complete persisted record and inherited chains with the model.
fn check(fixtures: &[Fixture; 2], model: &Model) {
    let parent_referrers: Vec<_> = model
        .parent_scopes
        .iter()
        .map(|scope| referrer(None, &format!("parent-{scope}")))
        .collect();
    let child_referrers: Vec<_> = model
        .child_edges
        .iter()
        .map(|&(parent, scope)| referrer(Some(parent), &format!("child-{scope}")))
        .collect();
    let mut references = vec![
        record(
            "parent",
            &parent_referrers,
            Outcome::Complete,
            vec![json!("parent.md")],
        ),
        record(
            "child",
            &child_referrers,
            model.child,
            vec![json!("child.md")],
        ),
    ];
    if let Some((outcome, output)) = model.extra {
        let outputs = output.map_or_else(Vec::new, |item| vec![item.to_json()]);
        references.push(record(
            "extra",
            &[referrer(None, "extra")],
            outcome,
            outputs,
        ));
    }
    let state = if !model.finalized {
        "Unknown"
    } else if model.child == Outcome::Failed || matches!(model.extra, Some((Outcome::Failed, _))) {
        "Degraded"
    } else {
        "Complete"
    };
    let expected = json!({"schemaVersion": 2, "state": state, "references": references});
    let mut contexts = Vec::new();
    for &(parent, child_scope) in &model.child_edges {
        if parent == "parent" {
            for parent_scope in &model.parent_scopes {
                contexts.push(json!({"chain": [
                    link("parent", None, &format!("parent-{parent_scope}")),
                    link("child", Some("parent"), &format!("child-{child_scope}"))
                ]}));
            }
        } else {
            contexts.push(json!({"chain": [
                link("extra", None, "extra"),
                link("child", Some("extra"), &format!("child-{child_scope}"))
            ]}));
        }
    }
    for fixture in fixtures {
        let before = fs::read(&fixture.manifest).unwrap();
        let actual: Value = from_slice(&before).unwrap();
        assert_eq!(actual, expected);
        let summary = update(
            &fixture.root,
            Operation::Read(Some("child".to_owned())),
            &FakeClock,
        )
        .unwrap();
        assert_eq!(summary["state"], state);
        assert_eq!(summary["referenceCount"], references.len());
        assert_eq!(summary["contexts"], json!(contexts));
        assert_eq!(fs::read(&fixture.manifest).unwrap(), before);
    }
}

/// Reports whether every child scope under one covering parent also exists under the other.
fn covering_parents_complete(model: &Model) -> bool {
    let extra_covers = matches!(
        model.extra,
        Some((Outcome::Complete, Some(output))) if output.covers_child_link()
    );
    if !extra_covers {
        return true;
    }
    model.child_edges.iter().all(|&(parent, scope)| {
        let other = if parent == "parent" {
            "extra"
        } else {
            "parent"
        };
        model.child_edges.contains(&(other, scope))
    })
}

/// Applies a generated operation and updates the independent model on success.
#[expect(
    clippy::integer_division,
    reason = "The quotient selects a bounded scope or output variant independently of the operation remainder"
)]
fn step(fixtures: &[Fixture; 2], model: &mut Model, byte: u8) {
    let selector = byte / 13;
    let parent_scope = selector % PARENT_SCOPES;
    let child_scope = selector % CHILD_SCOPES;
    let mutable = !model.finalized;
    let extra_has_child = model
        .child_edges
        .iter()
        .any(|&(parent, _)| parent == "extra");
    match byte % 13 {
        0 => {
            apply(
                fixtures,
                || {
                    register(
                        "parent",
                        "https://example.invalid/parent",
                        None,
                        &format!("parent-{parent_scope}"),
                    )
                },
                mutable,
            );
            if mutable && !model.parent_scopes.contains(&parent_scope) {
                model.parent_scopes.push(parent_scope);
            }
        }
        1 => {
            apply(
                fixtures,
                || {
                    register(
                        "child",
                        "https://example.invalid/child",
                        Some("parent"),
                        &format!("child-{child_scope}"),
                    )
                },
                mutable,
            );
            if mutable && !model.child_edges.contains(&("parent", child_scope)) {
                model.child_edges.push(("parent", child_scope));
            }
        }
        2 => {
            apply(fixtures, || complete("child", "child.md"), mutable);
            if mutable {
                model.child = Outcome::Complete;
            }
        }
        3 => {
            apply(fixtures, || fail("child"), mutable);
            if mutable {
                model.child = Outcome::Failed;
            }
        }
        4 => {
            apply(
                fixtures,
                || register("extra", "https://example.invalid/extra", None, "extra"),
                mutable,
            );
            if mutable && model.extra.is_none() {
                model.extra = Some((Outcome::Pending, None));
            }
        }
        5 => {
            let output = match selector % 4 {
                0 => ExtraOutput::WholeExtra,
                1 => ExtraOutput::ParentMiss,
                2 => ExtraOutput::ParentCover,
                _ => ExtraOutput::ParentWhole,
            };
            let accepted = mutable
                && model.extra.is_some()
                && (!extra_has_child || output.covers_child_link());
            apply(
                fixtures,
                || {
                    Operation::Complete(ReferenceResult {
                        reference_id: "extra".to_owned(),
                        outputs: vec![output.to_output()],
                        error: None,
                    })
                },
                accepted,
            );
            if accepted {
                model.extra = Some((Outcome::Complete, Some(output)));
            }
        }
        6 => {
            let accepted = mutable && model.extra.is_some() && !extra_has_child;
            apply(fixtures, || fail("extra"), accepted);
            if accepted {
                model.extra = Some((Outcome::Failed, None));
            }
        }
        7 => {
            let accepted = !matches!(model.extra, Some((Outcome::Pending, _)))
                && covering_parents_complete(model);
            apply(fixtures, || Operation::Finalize, accepted);
            if accepted {
                model.finalized = true;
            }
        }
        8 => {
            let extra_covers = matches!(
                model.extra,
                Some((Outcome::Complete, Some(output))) if output.covers_child_link()
            );
            let accepted = mutable && extra_covers;
            apply(
                fixtures,
                || {
                    register(
                        "child",
                        "https://example.invalid/child",
                        Some("extra"),
                        &format!("child-{child_scope}"),
                    )
                },
                accepted,
            );
            if accepted && !model.child_edges.contains(&("extra", child_scope)) {
                model.child_edges.push(("extra", child_scope));
            }
        }
        // These transactions are invalid regardless of finalization.
        9 => apply(
            fixtures,
            || {
                register(
                    "parent",
                    "https://example.invalid/parent",
                    Some("parent"),
                    "cycle",
                )
            },
            false,
        ),
        10 => apply(
            fixtures,
            || {
                register(
                    "parent",
                    "https://example.invalid/conflict",
                    None,
                    "conflict",
                )
            },
            false,
        ),
        11 => apply(
            fixtures,
            || {
                Operation::Complete(ReferenceResult {
                    reference_id: "child".to_owned(),
                    outputs: vec![
                        ReferenceOutput::Span(OutputSpan {
                            path: "parent.md".to_owned(),
                            start_line: NonZeroU64::new(1).unwrap(),
                            end_line: NonZeroU64::new(2).unwrap(),
                        }),
                        ReferenceOutput::Span(OutputSpan {
                            path: "parent.md".to_owned(),
                            start_line: NonZeroU64::new(2).unwrap(),
                            end_line: NonZeroU64::new(3).unwrap(),
                        }),
                    ],
                    error: None,
                })
            },
            false,
        ),
        _ => apply(fixtures, || fail("parent"), false),
    }
    check(fixtures, model);
}

fuzz_target!(|input: &[u8]| {
    let fixtures = [Fixture::new(), Fixture::new()];
    apply(&fixtures, || Operation::Initialize, true);
    apply(
        &fixtures,
        || register("parent", "https://example.invalid/parent", None, "parent-0"),
        true,
    );
    apply(&fixtures, || Operation::Finalize, false);
    apply(&fixtures, || complete("parent", "parent.md"), true);
    apply(
        &fixtures,
        || {
            register(
                "child",
                "https://example.invalid/child",
                Some("parent"),
                "child-0",
            )
        },
        true,
    );
    apply(&fixtures, || complete("child", "child.md"), true);
    let mut model = Model {
        parent_scopes: vec![0],
        child_edges: vec![("parent", 0)],
        child: Outcome::Complete,
        extra: None,
        finalized: false,
    };
    // A late parent referrer must immediately extend the child's chains.
    step(&fixtures, &mut model, 13);
    for byte in input.iter().take(MAX_OPERATIONS) {
        step(&fixtures, &mut model, *byte);
    }
    if matches!(model.extra, Some((Outcome::Pending, _))) {
        step(&fixtures, &mut model, 5);
    }
    if !model.finalized && !covering_parents_complete(&model) {
        for scope in 0..CHILD_SCOPES {
            if model.child_edges.contains(&("parent", scope))
                && !model.child_edges.contains(&("extra", scope))
            {
                step(&fixtures, &mut model, scope * 13 + 8);
            }
            if model.child_edges.contains(&("extra", scope))
                && !model.child_edges.contains(&("parent", scope))
            {
                step(&fixtures, &mut model, scope * 13 + 1);
            }
        }
    }
    step(&fixtures, &mut model, 7);
    // Finalized records reject further writes while remaining readable.
    step(&fixtures, &mut model, 0);
    step(&fixtures, &mut model, 7);
});
