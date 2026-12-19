//! Exercises Batch 2 leaf assignments and authority-bound learning contracts.

#![expect(
    clippy::indexing_slicing,
    reason = "The integration fixtures inspect fixed controlled JSON and one-item records"
)]
#![expect(
    clippy::assertions_on_result_states,
    reason = "Contract rejection tests explicitly distinguish accepted and rejected inputs"
)]

use std::collections::BTreeSet;
use std::fs;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_review_workflow::focus_area_expansion::{self, ReferenceResult};
use ss_ai_review_workflow::focus_area_generation;
use ss_ai_review_workflow::focus_area_leaf::{
    self, CategorizationChapterSpec, ChapterCategorizationAssignment, FocusAreaLeafBatchDispatch,
    FocusAreaLeafBatchStage, PrepareCategorizationShardsOptions, PrepareFocusAreaLeafBatchOptions,
    PrepareReferenceExpansionOptions, PrepareVerificationFinalizerOptions,
    PrepareVerificationShardsOptions, ReferenceExpansionAssignment,
    ScopeVerificationFinalizerAssignment, ScopeVerificationShardAssignment, VerificationShardMode,
};
use ss_ai_review_workflow::focus_area_map::{self, MapOperation};
use ss_ai_review_workflow::focus_area_skeleton;
use ss_ai_review_workflow::focus_area_skeleton::KnownReferenceAlternative;
use ss_ai_review_workflow::focus_area_source::Span;
use ss_ai_review_workflow::focus_area_verify::{self, VerificationOperation, VerificationOptions};
use ss_ai_review_workflow::instruction_sources::{
    InstructionSourceOptions, snapshot_instruction_sources,
};
use ss_ai_review_workflow::learning::{
    self, ApprovedLearningChange, ApprovedLearningPlan, BuildLearningPlanOptions, LearningProposal,
    LearningProposals, LearningSourceKind,
};
use ss_ai_review_workflow::source_checkout::{
    ReviewSourceRecord, SourceCheckoutKind, SourceCheckoutState,
};
use ss_ai_runtime::{Clock, FileTransaction, LockMode, ResourceLock, SystemClock};
use tempfile::Builder;

struct Fixture {
    directory: tempfile::TempDir,
    state: PathBuf,
    generation_id: String,
    skill: PathBuf,
    executable: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = Builder::new().prefix("ss-ai-batch2-").tempdir().unwrap();
        Self::in_directory(directory, PathBuf::from("managed-session"))
    }

    #[cfg(unix)]
    fn new_with_long_paths() -> Self {
        let directory = Builder::new()
            .prefix("ss-ai-batch2-long-")
            .tempdir()
            .unwrap();
        let session = (0..14).fold(PathBuf::new(), |path, index| {
            path.join(format!("{index:02}-{}", "x".repeat(180)))
        });
        Self::in_directory(directory, session)
    }

    fn in_directory(directory: tempfile::TempDir, relative_session: PathBuf) -> Self {
        let session = directory.path().join(relative_session);
        let skill = directory.path().join("skill");
        fs::create_dir_all(session.join("instruction-set-source")).unwrap();
        fs::create_dir_all(skill.join("data-guides")).unwrap();
        fs::create_dir_all(skill.join("pwsh-calls")).unwrap();
        fs::create_dir_all(skill.join("schemas")).unwrap();
        fs::write(
            session.join("instruction-set-source/guide.md"),
            "# Guide\n\nKeep this.\n",
        )
        .unwrap();
        fs::write(skill.join("data-guides/focus-areas.md"), "# Focus areas\n").unwrap();
        fs::write(skill.join("focus-areas.md"), "# Focus areas\n").unwrap();
        for path in [
            "workflow-data.md",
            "error-recovery.md",
            "focus-area-format.md",
            "pwsh-calls/update-focus-area-expansion.md",
            "pwsh-calls/validate-focus-area-map.md",
            "pwsh-calls/inspect-focus-area-map.md",
            "pwsh-calls/update-focus-area-verification.md",
            "schemas/focus-area-map.schema.json",
        ] {
            fs::write(skill.join(path), b"fixture\n").unwrap();
        }
        let clock = SystemClock::default();
        let snapshot = snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: &session,
                skill_root: &skill,
                user_instructions_only: false,
                directory_list: None,
                base_directory: directory.path(),
                repository_sources: None,
            },
            &clock,
        )
        .unwrap();
        let identity = {
            let _lock = ResourceLock::open(
                &session.join("focus-area-cache-operation"),
                LockMode::Exclusive,
                &clock,
            )
            .unwrap();
            let identity = focus_area_generation::bind_restore_locked(
                &session,
                Path::new(&snapshot.source_directory),
                None,
                &clock,
            )
            .unwrap();
            focus_area_generation::record_confirmed_miss_locked(&session, &identity, &clock)
                .unwrap();
            identity
        };
        let generation = focus_area_generation::begin(&session, &identity, &clock).unwrap();
        let state = PathBuf::from(&generation.session_state);
        fs::create_dir_all(state.join("instruction-set-source")).unwrap();
        fs::create_dir_all(state.join("instruction-set-raw")).unwrap();
        fs::write(
            state.join("instruction-set-source/guide.md"),
            "# Guide\n\nKeep this.\n",
        )
        .unwrap();
        fs::write(
            state.join("instruction-set-raw/guide.md"),
            "# Guide\n\nKeep this.\n",
        )
        .unwrap();
        fs::create_dir_all(state.join("focus-area-parts")).unwrap();
        fs::write(
            state.join("focus-area-expansion-status.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": 2,
                "state": "Unknown",
                "references": [{
                    "id": "ref-1",
                    "uri": "file:///guide.md",
                    "referrers": [{
                        "parentId": null,
                        "source": {
                            "root": "instruction-set-source",
                            "path": "guide.md",
                            "startLine": 1,
                            "endLine": 1
                        },
                        "scope": "whole document",
                        "declarations": []
                    }],
                    "state": "Pending",
                    "outputs": [],
                    "error": null
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        Self {
            directory,
            state,
            generation_id: generation.generation_id,
            skill,
            executable: std::env::current_exe().unwrap(),
        }
    }

    fn write_map(&self, category_count: usize) {
        let source = (1..=category_count)
            .map(|line| format!("Rule {line}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(self.state.join("instruction-set-source/guide.md"), &source).unwrap();
        fs::write(self.state.join("instruction-set-raw/guide.md"), &source).unwrap();
        if category_count == 0 {
            write_json(
                &self.state.join("focus-area-expansion-status.json"),
                &json!({"schemaVersion":2,"state":"Complete","references":[]}),
            );
        }
        for root in ["instruction-set-source", "instruction-set-raw"] {
            if self.state.join(root).join("skill/focus-areas.md").exists() {
                fs::write(self.state.join(root).join("skill/focus-areas.md"), "").unwrap();
            }
        }
        let categories: Vec<_> = (0..category_count)
            .map(|index| json!({"id": format!("category-{index}"), "title": format!("Category {index}")}))
            .collect();
        let chapters: Vec<_> = (0..category_count)
            .map(|index| {
                let line = u64::try_from(index).unwrap().saturating_add(1);
                json!({
                    "id": format!("chapter-{index}"),
                    "categoryId": format!("category-{index}"),
                    "content": span(line, line),
                    "sources": [{
                        "root": "instruction-set-source",
                        "path": "guide.md",
                        "startLine": line,
                        "endLine": line
                    }],
                    "applicability": [{
                        "effectiveScope": "whole document",
                        "declarations": [],
                        "origins": [],
                        "uncertainties": []
                    }]
                })
            })
            .collect();
        fs::write(
            self.state.join("focus-area-map.json"),
            serde_json::to_vec(&json!({
                "schemaVersion":3,
                "categories": categories,
                "chapters": chapters
            }))
            .unwrap(),
        )
        .unwrap();
    }

    /// Returns the coordinator session that owns this active preparation.
    fn session(&self) -> PathBuf {
        self.state
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .to_path_buf()
    }
}

fn span(start: u64, end: u64) -> Value {
    json!({
        "root": "instruction-set-raw",
        "path": "guide.md",
        "startLine": start,
        "endLine": end
    })
}

fn write_json(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn complete_batch_dispatch(fixture: &Fixture, manifest: &Path, clock: &dyn Clock) {
    let page = focus_area_leaf::validate_focus_area_leaf_batch(
        &fixture.state,
        manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        NonZeroUsize::new(16).unwrap(),
        64 * 1024,
        clock,
    )
    .unwrap();
    assert_eq!(page["complete"], true);
    for item in page["items"].as_array().unwrap() {
        let item_id = item["itemId"].as_str().unwrap();
        let intent = focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            manifest,
            item_id,
            "intent",
            None,
            None,
            None,
            clock,
        )
        .unwrap();
        let token = intent["attemptToken"].as_str().unwrap();
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            manifest,
            item_id,
            "acknowledge",
            Some(token),
            Some("agent-test"),
            None,
            clock,
        )
        .unwrap();
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            manifest,
            item_id,
            "resolve",
            Some(token),
            Some("agent-test"),
            Some("completed"),
            clock,
        )
        .unwrap();
    }
}

/// Writes adjacent chapters and records one current-digest shard outcome.
fn write_repairable_map(fixture: &Fixture) -> PathBuf {
    let map_path = fixture.state.join("focus-area-map.json");
    let span = |line| json!({"root":"instruction-set-raw","path":"guide.md","startLine":line,"endLine":line});
    write_json(
        &map_path,
        &json!({
            "schemaVersion":3,
            "categories":[{"id":"category-0","title":"Category 0"},{"id":"category-1","title":"Category 1"},{"id":"category-2","title":"Category 2"}],
            "chapters":[
                {"id":"chapter-0","categoryId":"category-0","content":span(1),
                    "sources":[{"root":"instruction-set-source","path":"guide.md","startLine":1,"endLine":1}],
                    "applicability":[{"effectiveScope":"First","declarations":[],"origins":[],"uncertainties":[]}]},
                {"id":"chapter-1","categoryId":"category-1","content":span(3),
                    "sources":[{"root":"instruction-set-source","path":"guide.md","startLine":3,"endLine":3}],
                    "applicability":[{"effectiveScope":"Second","declarations":[],"origins":[],"uncertainties":[]}]},
                {"id":"chapter-2","categoryId":"category-2",
                    "content":{"root":"instruction-set-raw","path":"skill/focus-areas.md","startLine":1,"endLine":1},
                    "sources":[{"root":"instruction-set-source","path":"skill/focus-areas.md","startLine":1,"endLine":1}],
                    "applicability":[{"effectiveScope":"Skill guide","declarations":[],"origins":[],"uncertainties":[]}]}
            ]
        }),
    );
    write_json(
        &fixture.state.join("focus-area-expansion-status.json"),
        &json!({"schemaVersion":2,"state":"Complete","references":[]}),
    );
    map_path
}

/// Converts canonical Windows test paths to the ordinary absolute CLI form.
fn noncanonical_absolute_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let path = path.to_string_lossy();
        PathBuf::from(path.strip_prefix(r"\\?\").unwrap_or(&path))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// Records one current-map observation for every chapter.
fn record_map_observations(fixture: &Fixture, map_path: &Path, verdict: &str, clock: &dyn Clock) {
    _ = focus_area_map::assemble(&fixture.state, map_path, clock).unwrap();
    let digests = focus_area_verify::test_chapter_digests(&fixture.state, map_path, clock).unwrap();
    let map: Value = serde_json::from_slice(&fs::read(map_path).unwrap()).unwrap();
    let previous: Option<Value> = fs::read(fixture.state.join("scope-verification.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let observations: Vec<_> = map["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| {
            let chapter_id = chapter["id"].as_str().unwrap();
            let adjudication = {
                let incoming = if verdict == "clean" { "verified" } else { "defect" };
                let incoming_defects = if verdict == "clean" {
                    json!([])
                } else {
                    json!([{
                        "ruleId":"needs-repair",
                        "defectType":"erroneousInclusion",
                        "affectedField":"effectiveScope",
                        "concreteImpact":"The chapter applies to an unrelated change."
                    }])
                };
                {
                    previous.as_ref().and_then(|previous| {
                        previous["chapters"].as_array()?.iter().find_map(|record| {
                            if record["chapterId"] != chapter["id"]
                                || record["observedDigest"].as_str()
                                    != Some(digests[chapter_id].as_str())
                            {
                                return None;
                            }
                            let previous = record["observations"]
                                .as_array()
                                .and_then(|observations| observations.last())?;
                            let previous_verdict = previous["verdict"].as_str()?;
                            (previous_verdict != incoming || previous["defects"] != incoming_defects).then(|| {
                                    json!({
                                        "supersedesVerdict": previous_verdict,
                                        "reason":"The repaired scope introduced a demonstrable applicability defect."
                                    })
                                })
                        })
                    })
                }
            };
            json!({
                "chapterId":chapter_id,
                "verdict":if verdict == "clean" {"verified"} else {"defect"},
                "defects":if verdict == "clean" {json!([])} else {json!([{
                    "ruleId":"needs-repair",
                    "defectType":"erroneousInclusion",
                    "affectedField":"effectiveScope",
                    "concreteImpact":"The chapter applies to an unrelated change."
                }])},
                "adjudication": adjudication
            })
        })
        .collect();
    let attempts_path = fixture.state.join("scope-verification-attempts.json");
    let assignments: Vec<_> = if attempts_path.exists() {
        let attempts: Value = serde_json::from_slice(&fs::read(attempts_path).unwrap()).unwrap();
        attempts["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|attempt| attempt["roundId"] == attempts["activeRoundId"])
            .map(|attempt| {
                let assignment_path = PathBuf::from(attempt["assignmentPath"].as_str().unwrap());
                let draft_input_path = PathBuf::from(attempt["draftInputPath"].as_str().unwrap());
                let assignment: ScopeVerificationShardAssignment =
                    serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
                (
                    Some(assignment_path),
                    Some(draft_input_path),
                    assignment.category_ids,
                    assignment
                        .target_chapters
                        .into_iter()
                        .map(|target| target.chapter_id)
                        .collect::<BTreeSet<_>>(),
                )
            })
            .collect()
    } else {
        vec![(None, None, Vec::new(), BTreeSet::new())]
    };
    for (assignment_path, input_path, category_ids, target_chapter_ids) in assignments {
        let assigned_observations = map["chapters"]
            .as_array()
            .unwrap()
            .iter()
            .zip(observations.iter().cloned())
            .filter(|(chapter, _)| {
                assignment_path.is_none()
                    || (category_ids
                        .iter()
                        .any(|category_id| category_id == chapter["categoryId"].as_str().unwrap())
                        && target_chapter_ids.contains(chapter["id"].as_str().unwrap()))
            })
            .map(|(_, observation)| observation)
            .collect::<Vec<_>>();
        let mut payload = json!({
            "chapters":assigned_observations,
            "summary":"Controlled verification outcome.",
            "emptyMapConfirmed":false
        });
        if assignment_path.is_none() {
            payload["omissions"] = json!([]);
        }
        if assignment_path.is_none() || verdict != "clean" {
            payload["verdict"] = json!(verdict);
        }
        let bytes = serde_json::to_vec(&payload).unwrap();
        if let Some(input_path) = &input_path {
            fs::write(input_path, &bytes).unwrap();
        }
        focus_area_verify::update_verification(
            &fixture.state,
            VerificationOperation::Record(bytes),
            VerificationOptions {
                map_path,
                generation_id: Some(&fixture.generation_id),
                assignment_path: assignment_path.as_deref(),
                input_path: input_path.as_deref(),
                after: None,
                limit: NonZeroUsize::new(50).unwrap(),
            },
            clock,
        )
        .unwrap();
    }
}

/// Advances a controlled instant without using wall-clock time in batch tests.
struct TestClock(std::cell::Cell<Timestamp>);

impl Default for TestClock {
    fn default() -> Self {
        Self(std::cell::Cell::new(
            "2026-01-01T00:00:00Z".parse().unwrap(),
        ))
    }
}

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        let now = self.0.get();
        self.0
            .set(now.checked_add(jiff::Span::new().seconds(1)).unwrap());
        now
    }

    fn wait(&self, duration: Duration) -> Result<(), ohno::AppError> {
        let milliseconds = i64::try_from(duration.as_millis()).unwrap();
        self.0.set(
            self.0
                .get()
                .checked_add(jiff::Span::new().milliseconds(milliseconds))
                .unwrap(),
        );
        Ok(())
    }
}

/// Signals a retained-lock retry without allowing wall-clock time into tests.
struct BlockingClock {
    waiting: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Clock for BlockingClock {
    fn now(&self) -> Timestamp {
        "2026-01-01T00:00:00Z".parse().unwrap()
    }

    fn wait(&self, _duration: Duration) -> Result<(), ohno::AppError> {
        _ = self.waiting.send(());
        self.release.lock().unwrap().recv().unwrap();
        Ok(())
    }
}

fn chapter_assignment(
    fixture: &Fixture,
    worker_id: &str,
    chapter_id: &str,
) -> ChapterCategorizationAssignment {
    ChapterCategorizationAssignment {
        schema_version: 2,
        skill_root: fixture.skill.to_string_lossy().into_owned(),
        executable: fixture.executable.to_string_lossy().into_owned(),
        error_recovery_path: fixture
            .skill
            .join("error-recovery.md")
            .to_string_lossy()
            .into_owned(),
        generation_id: fixture.generation_id.clone(),
        preparation_state: fixture.state.to_string_lossy().into_owned(),
        worker_id: worker_id.to_owned(),
        output_part_path: fixture
            .state
            .join(format!("focus-area-parts/{worker_id}.json"))
            .to_string_lossy()
            .into_owned(),
        source_snapshot_path: fixture
            .state
            .join("instruction-source-snapshot.json")
            .to_string_lossy()
            .into_owned(),
        expansion_manifest_path: fixture
            .state
            .join("focus-area-expansion-status.json")
            .to_string_lossy()
            .into_owned(),
        format_guide_path: fixture
            .skill
            .join("focus-area-format.md")
            .to_string_lossy()
            .into_owned(),
        map_schema_path: fixture
            .skill
            .join("schemas/focus-area-map.schema.json")
            .to_string_lossy()
            .into_owned(),
        validate_map_recipe_path: fixture
            .skill
            .join("pwsh-calls/validate-focus-area-map.md")
            .to_string_lossy()
            .into_owned(),
        chapters: vec![chapter_spec(chapter_id, "guide.md", 1, 3, &["ref-1"])],
    }
}

fn chapter_spec(
    chapter_id: &str,
    path: &str,
    start_line: u64,
    end_line: u64,
    reference_ids: &[&str],
) -> CategorizationChapterSpec {
    let content_span = Span {
        root: "instruction-set-raw".to_owned(),
        path: path.to_owned(),
        start_line,
        end_line,
    };
    CategorizationChapterSpec {
        chapter_id: chapter_id.to_owned(),
        source_path: path.to_owned(),
        start_line: NonZeroU64::new(start_line).unwrap(),
        end_line: NonZeroU64::new(end_line).unwrap(),
        canonical_sources: Some(vec![Span {
            root: "instruction-set-source".to_owned(),
            ..content_span.clone()
        }]),
        content_span,
        requires_explicit_source_mapping: false,
        frontmatter_span: None,
        structural_preamble_span: None,
        extracted_apply_to_globs: Vec::new(),
        necessary_path_scope_candidate: None,
        known_reference_alternatives: reference_ids
            .iter()
            .map(|id| KnownReferenceAlternative {
                origins: vec![if *id == "ref-1" {
                    format!("file:///{path}")
                } else {
                    (*id).to_owned()
                }],
                declarations: Vec::new(),
                scope: "whole document".to_owned(),
            })
            .collect(),
        expanded_only: false,
    }
}

/// Runs Git in one fixture repository and returns its UTF-8 standard output.
fn git(repository: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn leaf_batch_validates_paging_dispatch_transitions_and_tampering() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let first = fixture
        .state
        .join("leaf-assignments/chapter-first.assignment.json");
    let second = fixture
        .state
        .join("leaf-assignments/chapter-second.assignment.json");
    fs::create_dir_all(first.parent().unwrap()).unwrap();
    fs::write(
        &first,
        serde_json::to_vec(&chapter_assignment(&fixture, "worker-1", "chapter-1")).unwrap(),
    )
    .unwrap();
    fs::write(
        &second,
        serde_json::to_vec(&chapter_assignment(&fixture, "worker-2", "chapter-2")).unwrap(),
    )
    .unwrap();
    let paths = fixture.state.join("batch-paths.json");
    fs::write(
        &paths,
        serde_json::to_vec(&vec![first.to_string_lossy(), second.to_string_lossy()]).unwrap(),
    )
    .unwrap();
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ChapterCategorization,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    let valid_manifest = fs::read(&manifest).unwrap();
    let mut incompatible_manifest: Value = serde_json::from_slice(&valid_manifest).unwrap();
    incompatible_manifest["schemaVersion"] = json!(1);
    fs::write(
        &manifest,
        serde_json::to_vec(&incompatible_manifest).unwrap(),
    )
    .unwrap();
    assert!(
        focus_area_leaf::validate_focus_area_leaf_batch(
            &fixture.state,
            &manifest,
            &fixture.skill,
            &fixture.executable,
            None,
            NonZeroUsize::MIN,
            16 * 1024,
            &clock,
        )
        .is_err()
    );
    fs::write(&manifest, &valid_manifest).unwrap();
    let page = focus_area_leaf::validate_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        NonZeroUsize::MIN,
        16 * 1024,
        &clock,
    )
    .unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["complete"], false);
    let next = focus_area_leaf::validate_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        page["nextAfter"].as_str(),
        NonZeroUsize::MIN,
        16 * 1024,
        &clock,
    )
    .unwrap();
    assert_eq!(next["complete"], true);
    let mut constrained_manifest: Value =
        serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    constrained_manifest["maxConcurrency"] = json!(1);
    fs::write(
        &manifest,
        serde_json::to_vec(&constrained_manifest).unwrap(),
    )
    .unwrap();

    let mut dispatch_attempt_token = None::<String>;
    for operation in ["intent", "acknowledge", "resolve"] {
        if operation == "acknowledge" {
            assert!(
                focus_area_leaf::record_focus_area_leaf_dispatch(
                    &fixture.state,
                    &manifest,
                    "worker-2",
                    "intent",
                    None,
                    None,
                    None,
                    &clock,
                )
                .is_err()
            );
        }
        let result = focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            "worker-1",
            operation,
            dispatch_attempt_token.as_deref(),
            (operation != "intent").then_some("agent-1"),
            (operation == "resolve").then_some("completed"),
            &clock,
        )
        .unwrap();
        if operation == "intent" {
            dispatch_attempt_token = Some(result["attemptToken"].as_str().unwrap().to_owned());
        }
        assert_eq!(result["itemId"], "worker-1");
    }
    assert!(
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            "worker-2",
            "acknowledge",
            None,
            Some("agent-2"),
            None,
            &clock,
        )
        .is_err()
    );

    let second_bytes = fs::read(&second).unwrap();
    fs::write(&second, b"tampered").unwrap();
    assert!(
        focus_area_leaf::validate_focus_area_leaf_batch(
            &fixture.state,
            &manifest,
            &fixture.skill,
            &fixture.executable,
            None,
            NonZeroUsize::MIN,
            16 * 1024,
            &clock,
        )
        .is_err()
    );
    fs::write(&second, second_bytes).unwrap();
}

#[test]
fn dispatch_intent_rejects_assignment_digest_tampering_before_ownership() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let assignment = fixture.state.join("intent-digest.assignment.json");
    write_json(
        &assignment,
        &serde_json::to_value(chapter_assignment(&fixture, "worker-1", "chapter-1")).unwrap(),
    );
    let paths = fixture.state.join("intent-digest-paths.json");
    write_json(&paths, &json!([assignment]));
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ChapterCategorization,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    fs::write(&assignment, b"{\"schemaVersion\":1,\"tampered\":true}").unwrap();
    assert!(
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            "worker-1",
            "intent",
            None,
            None,
            None,
            &clock,
        )
        .is_err()
    );
    let dispatch = fs::read(
        manifest.with_file_name(
            manifest
                .file_name()
                .unwrap()
                .to_string_lossy()
                .replace(".manifest.json", ".dispatch.json"),
        ),
    )
    .unwrap();
    let dispatch: Value = serde_json::from_slice(&dispatch).unwrap();
    assert_eq!(dispatch["items"][0]["state"], "pending");
}

#[test]
fn leaf_batch_pagination_uses_manifest_order_after_page_one_is_claimed() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let first = fixture.state.join("stable-first.assignment.json");
    let second = fixture.state.join("stable-second.assignment.json");
    write_json(
        &first,
        &serde_json::to_value(chapter_assignment(&fixture, "worker-1", "chapter-1")).unwrap(),
    );
    write_json(
        &second,
        &serde_json::to_value(chapter_assignment(&fixture, "worker-2", "chapter-2")).unwrap(),
    );
    let paths = fixture.state.join("stable-batch-paths.json");
    write_json(
        &paths,
        &json!([first.to_string_lossy(), second.to_string_lossy()]),
    );
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ChapterCategorization,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    let first_page = focus_area_leaf::validate_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        NonZeroUsize::MIN,
        16 * 1024,
        &clock,
    )
    .unwrap();
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "worker-1",
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap();
    let second_page = focus_area_leaf::validate_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        first_page["nextAfter"].as_str(),
        NonZeroUsize::MIN,
        16 * 1024,
        &clock,
    )
    .unwrap();
    assert_eq!(second_page["items"][0]["itemId"], "worker-2");
    assert_eq!(second_page["complete"], true);
}

#[test]
fn leaf_batch_preparation_reuses_exact_work_and_rejects_active_overlap() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let first = fixture.state.join("duplicate-first.assignment.json");
    write_json(
        &first,
        &serde_json::to_value(chapter_assignment(&fixture, "worker-1", "chapter-1")).unwrap(),
    );
    let paths = fixture.state.join("duplicate-batch-paths.json");
    write_json(&paths, &json!([first.to_string_lossy()]));
    let options = PrepareFocusAreaLeafBatchOptions {
        preparation_state: &fixture.state,
        stage: FocusAreaLeafBatchStage::ChapterCategorization,
        skill_root: &fixture.skill,
        executable: &fixture.executable,
        assignment_paths_file: Some(&paths),
        map_path: None,
        selection_path: None,
    };

    let first_batch = focus_area_leaf::prepare_focus_area_leaf_batch(&options, &clock).unwrap();
    let repeated = focus_area_leaf::prepare_focus_area_leaf_batch(&options, &clock).unwrap();
    assert_eq!(first_batch, repeated);

    let overlap = fixture.state.join("duplicate-overlap.assignment.json");
    write_json(
        &overlap,
        &serde_json::to_value(chapter_assignment(&fixture, "worker-2", "chapter-1")).unwrap(),
    );
    write_json(&paths, &json!([overlap.to_string_lossy()]));
    assert!(focus_area_leaf::prepare_focus_area_leaf_batch(&options, &clock).is_err());
}

#[test]
fn leaf_dispatch_capacity_is_generation_wide() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let mut manifests = Vec::new();
    for index in 0..=16 {
        let worker_id = format!("worker-{index:02}");
        let assignment = fixture
            .state
            .join(format!("capacity-{index:02}.assignment.json"));
        write_json(
            &assignment,
            &serde_json::to_value(chapter_assignment(
                &fixture,
                &worker_id,
                &format!("chapter-{index:02}"),
            ))
            .unwrap(),
        );
        let paths = fixture
            .state
            .join(format!("capacity-{index:02}-paths.json"));
        write_json(&paths, &json!([assignment]));
        let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
            &PrepareFocusAreaLeafBatchOptions {
                preparation_state: &fixture.state,
                stage: FocusAreaLeafBatchStage::ChapterCategorization,
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                assignment_paths_file: Some(&paths),
                map_path: None,
                selection_path: None,
            },
            &clock,
        )
        .unwrap();
        manifests.push((
            worker_id,
            PathBuf::from(prepared["batchManifestPath"].as_str().unwrap()),
        ));
    }
    for (worker_id, manifest) in manifests.iter().take(16) {
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            manifest,
            worker_id,
            "intent",
            None,
            None,
            None,
            &clock,
        )
        .unwrap();
    }
    let (worker_id, manifest) = manifests.last().unwrap();
    let error = focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        manifest,
        worker_id,
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("Generation-wide"));
}

#[test]
fn leaf_batch_ready_pages_validate_only_selected_assignment_bytes() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let first = fixture.state.join("paged-first.assignment.json");
    let second = fixture.state.join("paged-second.assignment.json");
    write_json(
        &first,
        &serde_json::to_value(chapter_assignment(&fixture, "worker-1", "chapter-1")).unwrap(),
    );
    write_json(
        &second,
        &serde_json::to_value(chapter_assignment(&fixture, "worker-2", "chapter-2")).unwrap(),
    );
    let paths = fixture.state.join("paged-batch-paths.json");
    write_json(
        &paths,
        &json!([first.to_string_lossy(), second.to_string_lossy()]),
    );
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ChapterCategorization,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = Path::new(prepared["batchManifestPath"].as_str().unwrap());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(manifest).unwrap()).unwrap()["schemaVersion"],
        3
    );
    let handback_path = fixture.state.join("leaf-batches/test.handback.json");
    let handback = focus_area_leaf::prepare_focus_area_leaf_handback(
        &focus_area_leaf::PrepareFocusAreaLeafHandbackOptions {
            preparation_state: &fixture.state,
            batch_manifest_path: manifest,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            continuation_gate: None,
            blocker: "Native nested dispatch was unavailable",
            output_path: &handback_path,
        },
        &clock,
    )
    .unwrap();
    assert!(handback.get("model").is_none());
    assert!(
        serde_json::from_slice::<Value>(&fs::read(&handback_path).unwrap())
            .unwrap()
            .get("model")
            .is_none()
    );
    assert_eq!(
        focus_area_leaf::validate_focus_area_leaf_batch_from_handback(
            &fixture.state,
            &handback_path,
            None,
            &fixture.skill,
            &fixture.executable,
            None,
            None,
            NonZeroUsize::MIN,
            16 * 1024,
            &clock,
        )
        .unwrap()["batchId"],
        prepared["batchId"]
    );
    fs::write(&second, b"tampered").unwrap();

    let first_page = focus_area_leaf::validate_focus_area_leaf_batch(
        &fixture.state,
        manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        NonZeroUsize::MIN,
        16 * 1024,
        &clock,
    )
    .unwrap();
    assert_eq!(first_page["items"][0]["itemId"], "worker-1");
    assert_eq!(first_page["agentType"], "ss-review-prep");
    assert!(first_page.get("model").is_none());
    assert_eq!(first_page["reasoningEffort"], "medium");
    assert!(first_page["contextTier"].is_null());
    assert_eq!(
        first_page["manifestSha256"].as_str().unwrap(),
        bytes_hash(&fs::read(manifest).unwrap())
    );
    assert!(
        focus_area_leaf::validate_focus_area_leaf_batch(
            &fixture.state,
            manifest,
            &fixture.skill,
            &fixture.executable,
            first_page["nextAfter"].as_str(),
            NonZeroUsize::MIN,
            16 * 1024,
            &clock,
        )
        .is_err()
    );
}

#[test]
fn leaf_batch_rejects_delayed_resolution_from_prior_attempt() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let assignment = fixture.state.join("ownership.assignment.json");
    write_json(
        &assignment,
        &serde_json::to_value(chapter_assignment(&fixture, "worker-1", "chapter-1")).unwrap(),
    );
    let paths = fixture.state.join("ownership-batch-paths.json");
    write_json(&paths, &json!([assignment.to_string_lossy()]));
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ChapterCategorization,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    let mut first_attempt_token = None::<String>;
    for operation in ["intent", "acknowledge"] {
        let result = focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            "worker-1",
            operation,
            first_attempt_token.as_deref(),
            (operation == "acknowledge").then_some("agent-1"),
            None,
            &clock,
        )
        .unwrap();
        if operation == "intent" {
            first_attempt_token = Some(result["attemptToken"].as_str().unwrap().to_owned());
        }
    }
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "worker-1",
        "resolve",
        first_attempt_token.as_deref(),
        Some("agent-1"),
        Some("failed"),
        &clock,
    )
    .unwrap();
    let mut second_attempt_token = None::<String>;
    for operation in ["intent", "acknowledge"] {
        let result = focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            "worker-1",
            operation,
            second_attempt_token.as_deref(),
            (operation == "acknowledge").then_some("agent-2"),
            None,
            &clock,
        )
        .unwrap();
        if operation == "intent" {
            second_attempt_token = Some(result["attemptToken"].as_str().unwrap().to_owned());
        }
    }
    assert!(
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            "worker-1",
            "resolve",
            first_attempt_token.as_deref(),
            Some("agent-1"),
            Some("completed"),
            &clock,
        )
        .is_err()
    );
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "worker-1",
        "resolve",
        second_attempt_token.as_deref(),
        Some("agent-2"),
        Some("completed"),
        &clock,
    )
    .unwrap();
    let dispatch_path = manifest.with_file_name(
        manifest
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace(".manifest.json", ".dispatch.json"),
    );
    let dispatch: Value = serde_json::from_slice(&fs::read(dispatch_path).unwrap()).unwrap();
    let attempts = dispatch["items"][0]["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(attempts[0]["completedAtUtc"].is_string());
    assert!(attempts[1]["completedAtUtc"].is_string());
}

#[test]
fn leaf_batch_rejects_late_acknowledgement_from_replaced_intent() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let assignment = fixture.state.join("late-ack.assignment.json");
    write_json(
        &assignment,
        &serde_json::to_value(chapter_assignment(&fixture, "worker-1", "chapter-1")).unwrap(),
    );
    let paths = fixture.state.join("late-ack-paths.json");
    write_json(&paths, &json!([assignment.to_string_lossy()]));
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ChapterCategorization,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = Path::new(prepared["batchManifestPath"].as_str().unwrap());
    let first = focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        manifest,
        "worker-1",
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap();
    let first_token = first["attemptToken"].as_str().unwrap();
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        manifest,
        "worker-1",
        "uncertain",
        Some(first_token),
        None,
        None,
        &clock,
    )
    .unwrap();
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        manifest,
        "worker-1",
        "resolve",
        Some(first_token),
        None,
        Some("failed"),
        &clock,
    )
    .unwrap();
    let second = focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        manifest,
        "worker-1",
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap();
    let second_token = second["attemptToken"].as_str().unwrap();

    assert!(
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            manifest,
            "worker-1",
            "acknowledge",
            Some(first_token),
            Some("agent-late"),
            None,
            &clock,
        )
        .is_err()
    );
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        manifest,
        "worker-1",
        "acknowledge",
        Some(second_token),
        Some("agent-current"),
        None,
        &clock,
    )
    .unwrap();
}

#[test]
fn leaf_batch_rejects_overlapping_chapters_and_enforces_attempt_cap() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let first = fixture.state.join("batch-first.assignment.json");
    let second = fixture.state.join("batch-second.assignment.json");
    fs::write(
        &first,
        serde_json::to_vec(&chapter_assignment(&fixture, "worker-1", "chapter-1")).unwrap(),
    )
    .unwrap();
    fs::write(
        &second,
        serde_json::to_vec(&chapter_assignment(&fixture, "worker-2", "chapter-1")).unwrap(),
    )
    .unwrap();
    let paths = fixture.state.join("batch-paths.json");
    fs::write(
        &paths,
        serde_json::to_vec(&vec![first.to_string_lossy(), second.to_string_lossy()]).unwrap(),
    )
    .unwrap();
    assert!(
        focus_area_leaf::prepare_focus_area_leaf_batch(
            &PrepareFocusAreaLeafBatchOptions {
                preparation_state: &fixture.state,
                stage: FocusAreaLeafBatchStage::ChapterCategorization,
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                assignment_paths_file: Some(&paths),
                map_path: None,
                selection_path: None,
            },
            &clock,
        )
        .is_err()
    );

    let second_assignment = chapter_assignment(&fixture, "worker-2", "chapter-2");
    fs::write(&second, serde_json::to_vec(&second_assignment).unwrap()).unwrap();
    fs::write(
        &paths,
        serde_json::to_vec(&vec![first.to_string_lossy()]).unwrap(),
    )
    .unwrap();
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ChapterCategorization,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    for attempt in 1..=3 {
        let intent = focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            "worker-1",
            "intent",
            None,
            None,
            None,
            &clock,
        )
        .unwrap();
        let token = intent["attemptToken"].as_str().unwrap();
        assert!(
            focus_area_leaf::record_focus_area_leaf_dispatch(
                &fixture.state,
                &manifest,
                "worker-1",
                "intent",
                None,
                None,
                None,
                &clock,
            )
            .is_err()
        );
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            "worker-1",
            "uncertain",
            Some(token),
            None,
            None,
            &clock,
        )
        .unwrap();
        assert!(
            focus_area_leaf::record_focus_area_leaf_dispatch(
                &fixture.state,
                &manifest,
                "worker-1",
                "resolve",
                Some(token),
                Some("unbound-agent"),
                Some("failed"),
                &clock,
            )
            .is_err()
        );
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            "worker-1",
            "resolve",
            Some(token),
            None,
            Some("failed"),
            &clock,
        )
        .unwrap();
        assert!(attempt > 0);
    }

    assert!(
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            "worker-1",
            "intent",
            None,
            None,
            None,
            &clock,
        )
        .is_err()
    );
}
#[test]
fn leaf_batch_reconcile_enforces_drain_and_emits_v2_continuation() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let output = fixture.state.join("reference-result.json");
    let assignment = focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &fixture.state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &output,
        },
        &clock,
    )
    .unwrap();
    let assignment_path = PathBuf::from(assignment["assignmentPath"].as_str().unwrap());
    let paths = fixture.state.join("reference-batch-paths.json");
    fs::write(
        &paths,
        serde_json::to_vec(&vec![assignment_path.to_string_lossy()]).unwrap(),
    )
    .unwrap();
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ReferenceExpansion,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    let intent = focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "ref-1",
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap();
    let token = intent["attemptToken"].as_str().unwrap();
    let continuation_path = fixture.state.join("owner-continuation.json");
    let live = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        Some(&continuation_path),
        &clock,
    )
    .unwrap();
    assert_eq!(live["drainComplete"], false);
    assert!(!continuation_path.exists());

    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "ref-1",
        "acknowledge",
        Some(token),
        Some("agent-1"),
        None,
        &clock,
    )
    .unwrap();
    fs::write(
        &output,
        serde_json::to_vec(&json!({
            "referenceId": "ref-1",
            "outputs": ["guide.md"],
            "error": null
        }))
        .unwrap(),
    )
    .unwrap();
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "ref-1",
        "resolve",
        Some(token),
        Some("agent-1"),
        Some("completed"),
        &clock,
    )
    .unwrap();
    let drained = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        Some(&continuation_path),
        &clock,
    )
    .unwrap();
    assert_eq!(drained["batchComplete"], true);
    assert_eq!(drained["dispatchTelemetry"]["completedCount"], 1);
    assert!(
        drained["dispatchTelemetry"]["medianClaimToDispatchMs"]
            .as_u64()
            .is_some()
    );
    let existing_bytes = fs::read(&continuation_path).unwrap();
    assert!(
        focus_area_leaf::reconcile_focus_area_leaf_batch(
            &fixture.state,
            &manifest,
            &fixture.skill,
            &fixture.executable,
            Some(&continuation_path),
            &clock,
        )
        .is_err()
    );
    assert_eq!(fs::read(&continuation_path).unwrap(), existing_bytes);
    let manifest_bytes = fs::read(&manifest).unwrap();
    assert!(
        focus_area_leaf::reconcile_focus_area_leaf_batch(
            &fixture.state,
            &manifest,
            &fixture.skill,
            &fixture.executable,
            Some(&manifest),
            &clock,
        )
        .is_err()
    );
    assert_eq!(fs::read(&manifest).unwrap(), manifest_bytes);
    let continuation: Value =
        serde_json::from_slice(&fs::read(&continuation_path).unwrap()).unwrap();
    assert_eq!(continuation["schemaVersion"], 2);
    assert_eq!(continuation["validatedOutcome"]["kind"], "leafBatch");
    assert_eq!(continuation["validatedOutcome"]["completedCount"], 1);
}

#[test]
fn leaf_batch_reconciliation_rejects_unacceptable_reference_outcomes() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let output = fixture.state.join("invalid-reference-result.json");
    let assignment = focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &fixture.state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &output,
        },
        &clock,
    )
    .unwrap();
    let paths = fixture.state.join("invalid-reference-paths.json");
    write_json(&paths, &json!([assignment["assignmentPath"]]));
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ReferenceExpansion,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = Path::new(prepared["batchManifestPath"].as_str().unwrap());
    complete_batch_dispatch(&fixture, manifest, &clock);
    write_json(
        &output,
        &json!({
            "referenceId": "ref-1",
            "outputs": [],
            "error": null
        }),
    );
    let continuation = fixture.state.join("invalid-reference-continuation.json");

    let reconciled = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        manifest,
        &fixture.skill,
        &fixture.executable,
        Some(&continuation),
        &clock,
    )
    .unwrap();

    assert_eq!(reconciled["batchComplete"], true);
    assert_eq!(reconciled["needsRepairItemIds"], json!(["ref-1"]));
    let value: Value = serde_json::from_slice(&fs::read(continuation).unwrap()).unwrap();
    assert_eq!(value["validatedOutcome"]["outcome"], "needsRepair");
}

/// A completed receipt becomes retryable when durable output disappears.
#[test]
fn leaf_batch_reconciliation_clears_stale_receipt_when_reopening() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let output = fixture.state.join("reference-result-reopened.json");
    let assignment = focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &fixture.state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &output,
        },
        &clock,
    )
    .unwrap();
    let paths = fixture.state.join("reference-reopened-paths.json");
    write_json(&paths, &json!([assignment["assignmentPath"]]));
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ReferenceExpansion,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    write_json(
        &output,
        &json!({"referenceId":"ref-1","outputs":["guide.md"],"error":null}),
    );
    complete_batch_dispatch(&fixture, &manifest, &clock);
    assert_eq!(
        focus_area_leaf::reconcile_focus_area_leaf_batch(
            &fixture.state,
            &manifest,
            &fixture.skill,
            &fixture.executable,
            None,
            &clock,
        )
        .unwrap()["batchComplete"],
        true
    );

    fs::remove_file(&output).unwrap();
    let reopened = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(reopened["batchComplete"], false);

    let dispatch_path = manifest.with_file_name(
        manifest
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace(".manifest.json", ".dispatch.json"),
    );
    let dispatch: Value = serde_json::from_slice(&fs::read(&dispatch_path).unwrap()).unwrap();
    assert!(dispatch["reconciled"].is_null());
    assert_eq!(dispatch["items"][0]["state"], "failed");
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "ref-1",
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap();
}

#[test]
fn leaf_batch_reconcile_rechecks_ownership_after_waiting_for_dispatch_lock() {
    let fixture = Fixture::new();
    let clock = TestClock::default();
    let output = fixture.state.join("locked-reference-result.json");
    let assignment = focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &fixture.state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &output,
        },
        &clock,
    )
    .unwrap();
    let paths = fixture.state.join("locked-batch-paths.json");
    write_json(
        &paths,
        &json!([assignment["assignmentPath"].as_str().unwrap()]),
    );
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ReferenceExpansion,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    let intent = focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "ref-1",
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap();
    let token = intent["attemptToken"].as_str().unwrap();
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "ref-1",
        "acknowledge",
        Some(token),
        Some("agent-locked"),
        None,
        &clock,
    )
    .unwrap();
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "ref-1",
        "resolve",
        Some(token),
        Some("agent-locked"),
        Some("completed"),
        &clock,
    )
    .unwrap();

    let dispatch_path = manifest.with_file_name(
        manifest
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace(".manifest.json", ".dispatch.json"),
    );
    let retained = FileTransaction::open_existing_parent(&dispatch_path, &clock).unwrap();
    let (waiting, waited) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let blocking_clock = Arc::new(BlockingClock {
        waiting,
        release: Mutex::new(released),
    });
    let continuation = fixture.state.join("locked-continuation.json");
    let thread_state = fixture.state.clone();
    let thread_manifest = manifest;
    let thread_skill = fixture.skill.clone();
    let thread_executable = fixture.executable;
    let thread_continuation = continuation.clone();
    let handle = std::thread::spawn(move || {
        focus_area_leaf::reconcile_focus_area_leaf_batch(
            &thread_state,
            &thread_manifest,
            &thread_skill,
            &thread_executable,
            Some(&thread_continuation),
            blocking_clock.as_ref(),
        )
        .unwrap()
    });
    waited.recv().unwrap();
    let mut dispatch: Value =
        serde_json::from_slice(&retained.read_bytes().unwrap().unwrap()).unwrap();
    dispatch["items"][0]["state"] = json!("active");
    dispatch["items"][0]["agentId"] = json!("agent-locked");
    retained
        .write_bytes(&serde_json::to_vec(&dispatch).unwrap())
        .unwrap();
    drop(retained);
    release.send(()).unwrap();
    let result = handle.join().unwrap();
    assert_eq!(result["drainComplete"], false);
    assert!(!continuation.exists());
}

fn complete_empty_verification(
    state: &Path,
    generation_id: &str,
    map_path: &Path,
    clock: &SystemClock,
) {
    let expansion_path = state.join("focus-area-expansion-status.json");
    let mut expansion: Value = serde_json::from_slice(&fs::read(&expansion_path).unwrap()).unwrap();
    expansion["state"] = json!("Complete");
    expansion["references"] = json!([]);
    fs::write(&expansion_path, serde_json::to_vec(&expansion).unwrap()).unwrap();
    fs::remove_dir_all(state.join("instruction-set-raw")).unwrap();
    fs::create_dir_all(state.join("instruction-set-raw")).unwrap();
    focus_area_map::assemble(state, map_path, clock).unwrap();
    let options = VerificationOptions {
        map_path,
        generation_id: Some(generation_id),
        assignment_path: None,
        input_path: None,
        after: None,
        limit: NonZeroUsize::MIN,
    };
    _ = focus_area_verify::update_verification(
        state,
        VerificationOperation::Status,
        options,
        clock,
    )
    .unwrap();
    let input = serde_json::to_vec(&json!({
        "chapters": [],
        "verdict": "clean",
        "omissions": [],
        "summary": "The intentionally empty map has been verified.",
        "emptyMapConfirmed": true
    }))
    .unwrap();
    let attempts_path = state.join("scope-verification-attempts.json");
    let (assignment_path, input_path) = if attempts_path.exists() {
        let attempts: Value = serde_json::from_slice(&fs::read(attempts_path).unwrap()).unwrap();
        let attempt = attempts["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|attempt| attempt["roundId"] == attempts["activeRoundId"])
            .unwrap();
        let shard_path = PathBuf::from(attempt["assignmentPath"].as_str().unwrap());
        let shard: ScopeVerificationShardAssignment =
            serde_json::from_slice(&fs::read(&shard_path).unwrap()).unwrap();
        let assignment_path = state
            .join("leaf-assignments")
            .join("test-scope-verification-finalizer.assignment.json");
        let input_path = state
            .join("leaf-assignments")
            .join("test-scope-verification-finalizer.input.json");
        let assignment = ScopeVerificationFinalizerAssignment {
            schema_version: shard.schema_version,
            skill_root: shard.skill_root,
            executable: shard.executable,
            error_recovery_path: shard.error_recovery_path,
            format_guide_path: shard.format_guide_path,
            focus_areas_guide_path: shard.focus_areas_guide_path,
            inspect_map_recipe_path: shard.inspect_map_recipe_path,
            update_verification_recipe_path: shard.update_verification_recipe_path,
            generation_id: shard.generation_id,
            preparation_state: shard.preparation_state,
            map_path: shard.map_path,
            map_sha256: shard.map_sha256,
            attempt_name: "test-scope-verification-finalizer".to_owned(),
            draft_input_path: input_path.to_string_lossy().into_owned(),
        };
        fs::write(&assignment_path, serde_json::to_vec(&assignment).unwrap()).unwrap();
        fs::write(&input_path, &input).unwrap();
        (Some(assignment_path), Some(input_path))
    } else {
        (None, None)
    };
    let recorded = focus_area_verify::update_verification(
        state,
        VerificationOperation::Record(input),
        VerificationOptions {
            assignment_path: assignment_path.as_deref(),
            input_path: input_path.as_deref(),
            ..options
        },
        clock,
    )
    .unwrap();
    assert_eq!(
        recorded["mapSha256"],
        bytes_hash(&fs::read(map_path).unwrap()).to_ascii_lowercase()
    );
    assert_eq!(recorded["remainingCount"], 0);
    assert_eq!(recorded["defectCount"], 0);
    assert_eq!(recorded["staleCount"], 0);
}

#[test]
fn finalizer_batch_prepares_validates_and_reconciles() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = fixture.state.join("focus-area-map.json");
    fixture.write_map(0);
    complete_empty_verification(&fixture.state, &fixture.generation_id, &map_path, &clock);
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationFinalizer,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = Path::new(prepared["batchManifestPath"].as_str().unwrap());

    complete_batch_dispatch(&fixture, manifest, &clock);
    let reconciled = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();

    assert_eq!(reconciled["batchComplete"], true);
    assert_eq!(reconciled["needsRepairItemIds"], json!([]));
}

#[test]
fn finalizer_batch_retries_missing_stale_and_nonterminal_verdicts() {
    for defect in ["missing", "stale", "inProgress"] {
        let fixture = Fixture::new();
        let clock = SystemClock::default();
        let map_path = fixture.state.join("focus-area-map.json");
        fixture.write_map(0);
        complete_empty_verification(&fixture.state, &fixture.generation_id, &map_path, &clock);
        let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
            &PrepareFocusAreaLeafBatchOptions {
                preparation_state: &fixture.state,
                stage: FocusAreaLeafBatchStage::ScopeVerificationFinalizer,
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                assignment_paths_file: None,
                map_path: Some(&map_path),
                selection_path: None,
            },
            &clock,
        )
        .unwrap();
        let manifest = Path::new(prepared["batchManifestPath"].as_str().unwrap());
        complete_batch_dispatch(&fixture, manifest, &clock);
        let verification_path = fixture.state.join("scope-verification.json");
        match defect {
            "missing" => fs::remove_file(&verification_path).unwrap(),
            "stale" => {
                let mut verification: Value =
                    serde_json::from_slice(&fs::read(&verification_path).unwrap()).unwrap();
                verification["mapSha256"] = json!("0".repeat(64));
                write_json(&verification_path, &verification);
            }
            "inProgress" => {
                let mut verification: Value =
                    serde_json::from_slice(&fs::read(&verification_path).unwrap()).unwrap();
                verification["verdict"] = json!("inProgress");
                write_json(&verification_path, &verification);
            }
            _ => unreachable!(),
        }

        let reconciled = focus_area_leaf::reconcile_focus_area_leaf_batch(
            &fixture.state,
            manifest,
            &fixture.skill,
            &fixture.executable,
            None,
            &clock,
        )
        .unwrap();
        assert_eq!(reconciled["batchComplete"], false, "{defect}");
        assert_eq!(reconciled["needsRepairItemIds"], json!([]), "{defect}");
        assert_eq!(reconciled["incompleteItemIds"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn empty_map_shard_requires_durable_confirmation() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = fixture.state.join("focus-area-map.json");
    fixture.write_map(0);
    complete_empty_verification(&fixture.state, &fixture.generation_id, &map_path, &clock);
    fs::remove_file(fixture.state.join("scope-verification.json")).unwrap();
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = Path::new(prepared["batchManifestPath"].as_str().unwrap());
    complete_batch_dispatch(&fixture, manifest, &clock);

    let reconciled = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();

    assert_eq!(reconciled["batchComplete"], false);
    assert_eq!(reconciled["needsRepairItemIds"], json!([]));
    assert_eq!(reconciled["incompleteItemIds"].as_array().unwrap().len(), 1);
}

#[test]
fn shard_reconciliation_collects_verification_status_past_fifty_chapters() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let line_count = 51;
    let source_lines = (1..=line_count)
        .map(|line| format!("line-{line}"))
        .collect::<Vec<_>>();
    let source_text = format!("{}\n", source_lines.join("\n"));
    fs::write(
        fixture.state.join("instruction-set-raw/guide.md"),
        &source_text,
    )
    .unwrap();
    fs::write(
        fixture.state.join("instruction-set-source/guide.md"),
        &source_text,
    )
    .unwrap();
    let extra_raw = fixture.state.join("instruction-set-raw/skill");
    if extra_raw.exists() {
        fs::remove_dir_all(extra_raw).unwrap();
    }
    write_json(
        &fixture.state.join("focus-area-expansion-status.json"),
        &json!({
            "schemaVersion": 2,
            "state": "Complete",
            "references": []
        }),
    );
    let categories: Vec<_> = (0..line_count)
        .map(|index| json!({"id": format!("category-{index}"), "title": format!("Category {index}")}))
        .collect();
    let chapters: Vec<_> = (0..line_count)
        .map(|index| {
            let line = u64::try_from(index).unwrap() + 1;
            json!({
                "id": format!("chapter-{index}"),
                "categoryId": format!("category-{index}"),
                "content": span(line, line),
                "sources": [{
                    "root": "instruction-set-source",
                    "path": "guide.md",
                    "startLine": line,
                    "endLine": line
                }],
                "applicability": [{
                    "effectiveScope": "whole document",
                    "declarations": [],
                    "origins": [],
                    "uncertainties": []
                }]
            })
        })
        .collect();
    let map_path = fixture.state.join("focus-area-map.json");
    write_json(
        &map_path,
        &json!({
            "schemaVersion":3,
            "categories": categories,
            "chapters": chapters
        }),
    );
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = Path::new(prepared["batchManifestPath"].as_str().unwrap());
    complete_batch_dispatch(&fixture, manifest, &clock);
    let incomplete = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(incomplete["batchComplete"], false);
    assert_eq!(
        incomplete["incompleteItemIds"].as_array().unwrap().len(),
        usize::try_from(prepared["itemCount"].as_u64().unwrap()).unwrap()
    );
    record_map_observations(&fixture, &map_path, "clean", &clock);
    complete_batch_dispatch(&fixture, manifest, &clock);

    let reconciled = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();

    assert_eq!(reconciled["batchComplete"], true);
    assert_eq!(reconciled["incompleteItemIds"], json!([]));
}

#[test]
fn reference_leaf_binds_registered_reference_and_rejects_unknown_ids() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let options = PrepareReferenceExpansionOptions {
        preparation_state: &fixture.state,
        reference_id: "ref-1",
        skill_root: &fixture.skill,
        executable: &fixture.executable,
        output_path: &fixture.state.join("reference-result.json"),
    };
    let prepared = focus_area_leaf::prepare_reference_expansion(&options, &clock).unwrap();
    let path = Path::new(prepared["assignmentPath"].as_str().unwrap());
    let assignment: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(assignment["referenceId"], "ref-1");
    assert_eq!(assignment["generationId"], fixture.generation_id);
    assert!(assignment["sourceRoot"].is_null());
    assert!(assignment["pinnedCommit"].is_null());
    assert!(assignment["sourceGeneration"].is_null());
    assert!(
        !prepared["dispatchPrompt"]
            .as_str()
            .unwrap()
            .contains("SOURCE_ROOT")
    );
    let mut unknown = assignment;
    unknown["unexpected"] = json!(true);
    assert!(serde_json::from_value::<ReferenceExpansionAssignment>(unknown).is_err());

    let unknown = PrepareReferenceExpansionOptions {
        reference_id: "missing",
        ..options
    };
    assert!(focus_area_leaf::prepare_reference_expansion(&unknown, &clock).is_err());
}

#[test]
fn reference_leaf_rejects_omitted_nullable_source_fields() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let prepared = focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &fixture.state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &fixture.state.join("reference-result.json"),
        },
        &clock,
    )
    .unwrap();
    let assignment: Value = serde_json::from_slice(
        &fs::read(Path::new(prepared["assignmentPath"].as_str().unwrap())).unwrap(),
    )
    .unwrap();

    for field in ["sourceRoot", "pinnedCommit", "sourceGeneration"] {
        let mut omitted = assignment.clone();
        omitted.as_object_mut().unwrap().remove(field);

        assert!(serde_json::from_value::<ReferenceExpansionAssignment>(omitted).is_err());
    }
}

#[test]
fn reference_leaf_rejects_the_generation_directory_as_output_path() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();

    let result = focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &fixture.state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &fixture.state,
        },
        &clock,
    );

    assert!(result.is_err());
}

#[test]
fn reference_leaf_binds_and_validates_verified_source_identity() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let source_root = fixture.directory.path().join("verified-source");
    fs::create_dir_all(&source_root).unwrap();
    git(&source_root, &["init", "--quiet"]);
    git(
        &source_root,
        &["config", "user.email", "tests@example.invalid"],
    );
    git(&source_root, &["config", "user.name", "Tests"]);
    fs::write(source_root.join("tracked.txt"), "source\n").unwrap();
    git(&source_root, &["add", "tracked.txt"]);
    git(&source_root, &["commit", "--quiet", "-m", "source"]);
    let commit = git(&source_root, &["rev-parse", "HEAD"]);
    let source_root = fs::canonicalize(source_root).unwrap();
    let record = ReviewSourceRecord {
        schema_version: 2,
        kind: SourceCheckoutKind::PinnedCommit,
        source_root: source_root.to_string_lossy().into_owned(),
        origin_repository_root: Some(source_root.to_string_lossy().into_owned()),
        pinned_commit: Some(commit),
        pending_commit: None,
        head_commit: None,
        diff_capture_path: None,
        managed_worktree: false,
        worktree_id: None,
        worktree_root: None,
        owner_session_state: None,
        generation: 7,
        state: SourceCheckoutState::Ready,
        cleaned_up: false,
    };
    fs::write(
        fixture.session().join("review-source.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let prepared = focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &fixture.state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &fixture.state.join("reference-result.json"),
        },
        &clock,
    )
    .unwrap();
    let assignment_path = PathBuf::from(prepared["assignmentPath"].as_str().unwrap());
    let assignment: Value = serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
    assert_eq!(assignment["sourceRoot"], record.source_root);
    assert_eq!(
        assignment["pinnedCommit"].as_str(),
        record.pinned_commit.as_deref()
    );
    assert_eq!(assignment["sourceGeneration"], 7);
    let dispatch = prepared["dispatchPrompt"].as_str().unwrap();
    assert!(dispatch.contains(prepared["assignmentPath"].as_str().unwrap()));
    assert!(!dispatch.contains("SOURCE_ROOT:"));
    assert!(!dispatch.contains("PINNED_COMMIT:"));
    focus_area_leaf::validate_reference_expansion(
        &fixture.state,
        &assignment_path,
        &fixture.skill,
        &fixture.executable,
        &clock,
    )
    .unwrap();

    let mut tampered = assignment.clone();
    tampered["sourceGeneration"] = json!(8);
    write_json(
        &fixture.state.join("tampered-reference.assignment.json"),
        &tampered,
    );
    assert!(
        focus_area_leaf::validate_reference_expansion(
            &fixture.state,
            &fixture.state.join("tampered-reference.assignment.json"),
            &fixture.skill,
            &fixture.executable,
            &clock,
        )
        .is_err()
    );
    tampered["sourceRoot"] = Value::Null;
    tampered["sourceGeneration"] = assignment["sourceGeneration"].clone();
    write_json(
        &fixture.state.join("tampered-reference.assignment.json"),
        &tampered,
    );
    assert!(
        focus_area_leaf::validate_reference_expansion(
            &fixture.state,
            &fixture.state.join("tampered-reference.assignment.json"),
            &fixture.skill,
            &fixture.executable,
            &clock,
        )
        .is_err()
    );

    let mut stale_record = record;
    stale_record.generation = 8;
    fs::write(
        fixture.session().join("review-source.json"),
        serde_json::to_vec(&stale_record).unwrap(),
    )
    .unwrap();
    assert!(
        focus_area_leaf::validate_reference_expansion(
            &fixture.state,
            &assignment_path,
            &fixture.skill,
            &fixture.executable,
            &clock,
        )
        .is_err()
    );
}

#[test]
fn reference_leaf_rejects_source_binding_without_authority() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let prepared = focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &fixture.state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &fixture.state.join("reference-result.json"),
        },
        &clock,
    )
    .unwrap();
    let assignment_path = PathBuf::from(prepared["assignmentPath"].as_str().unwrap());
    let mut assignment: Value =
        serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
    assignment["sourceRoot"] = json!(fixture.directory.path().join("unbound-source"));
    assignment["sourceGeneration"] = json!(1);
    write_json(
        &fixture.state.join("unbound-reference.assignment.json"),
        &assignment,
    );

    assert!(
        focus_area_leaf::validate_reference_expansion(
            &fixture.state,
            &fixture.state.join("unbound-reference.assignment.json"),
            &fixture.skill,
            &fixture.executable,
            &clock,
        )
        .is_err()
    );
}

#[test]
fn reference_leaf_allocates_immutable_assignment_attempts() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let first_output = fixture.state.join("reference-result-first.json");
    let first = focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &fixture.state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &first_output,
        },
        &clock,
    )
    .unwrap();
    let first_path = PathBuf::from(first["assignmentPath"].as_str().unwrap());
    let first_bytes = fs::read(&first_path).unwrap();

    let second_output = fixture.state.join("reference-result-second.json");
    let second = focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &fixture.state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &second_output,
        },
        &clock,
    )
    .unwrap();
    let second_path = PathBuf::from(second["assignmentPath"].as_str().unwrap());

    assert_ne!(first_path, second_path);
    assert!(
        first_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("attempt-001.assignment.json")
    );
    assert!(
        second_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("attempt-002.assignment.json")
    );
    assert_eq!(fs::read(first_path).unwrap(), first_bytes);
}

#[test]
fn chapter_validator_rejects_bounds_duplicates_unknown_references_and_escape() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let assignment_path = fixture.state.join("chapter.assignment.json");
    let valid = ChapterCategorizationAssignment {
        schema_version: 2,
        skill_root: fixture.skill.to_string_lossy().into_owned(),
        executable: fixture.executable.to_string_lossy().into_owned(),
        error_recovery_path: fixture
            .skill
            .join("error-recovery.md")
            .to_string_lossy()
            .into_owned(),
        generation_id: fixture.generation_id.clone(),
        preparation_state: fixture.state.to_string_lossy().into_owned(),
        worker_id: "worker-1".to_owned(),
        output_part_path: fixture
            .state
            .join("focus-area-parts/part.json")
            .to_string_lossy()
            .into_owned(),
        source_snapshot_path: fixture
            .state
            .join("instruction-source-snapshot.json")
            .to_string_lossy()
            .into_owned(),
        expansion_manifest_path: fixture
            .state
            .join("focus-area-expansion-status.json")
            .to_string_lossy()
            .into_owned(),
        format_guide_path: fixture
            .skill
            .join("focus-area-format.md")
            .to_string_lossy()
            .into_owned(),
        map_schema_path: fixture
            .skill
            .join("schemas/focus-area-map.schema.json")
            .to_string_lossy()
            .into_owned(),
        validate_map_recipe_path: fixture
            .skill
            .join("pwsh-calls/validate-focus-area-map.md")
            .to_string_lossy()
            .into_owned(),
        chapters: vec![chapter_spec("chapter-1", "guide.md", 1, 3, &["ref-1"])],
    };
    fs::write(&assignment_path, serde_json::to_vec(&valid).unwrap()).unwrap();
    let result = focus_area_leaf::validate_chapter_categorization(
        &fixture.state,
        &assignment_path,
        &fixture.skill,
        &fixture.executable,
        &clock,
    )
    .unwrap();
    assert_eq!(result["chapterCount"], 1);

    let mut wrong_guide: ChapterCategorizationAssignment =
        serde_json::from_value(serde_json::to_value(&valid).unwrap()).unwrap();
    wrong_guide.format_guide_path = fixture
        .skill
        .join("data-guides/focus-areas.md")
        .to_string_lossy()
        .into_owned();
    fs::write(&assignment_path, serde_json::to_vec(&wrong_guide).unwrap()).unwrap();
    assert!(
        focus_area_leaf::validate_chapter_categorization(
            &fixture.state,
            &assignment_path,
            &fixture.skill,
            &fixture.executable,
            &clock,
        )
        .is_err()
    );

    for mutation in 0..4 {
        let mut invalid = serde_json::from_value::<ChapterCategorizationAssignment>(
            serde_json::to_value(&valid).unwrap(),
        )
        .unwrap();
        match mutation {
            0 => invalid.chapters[0].end_line = NonZeroU64::new(4).unwrap(),
            1 => invalid
                .chapters
                .push(chapter_spec("chapter-1", "guide.md", 1, 1, &[])),
            2 => {
                invalid.chapters[0].known_reference_alternatives[0].origins =
                    vec!["missing".to_owned()];
            }

            3 => {
                invalid.output_part_path = fixture
                    .directory
                    .path()
                    .join("escape.json")
                    .to_string_lossy()
                    .into_owned();
            }

            _ => unreachable!(),
        }
        fs::write(&assignment_path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(
            focus_area_leaf::validate_chapter_categorization(
                &fixture.state,
                &assignment_path,
                &fixture.skill,
                &fixture.executable,
                &clock,
            )
            .is_err()
        );
    }
}

#[test]
fn partially_verified_round_reuses_assignments_but_rejects_stale_expected_digest() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let page = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    let assignment_path = PathBuf::from(page["items"][0]["assignmentPath"].as_str().unwrap());
    let assignment: ScopeVerificationShardAssignment =
        serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
    let target = &assignment.target_chapters[0];
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let input_path = PathBuf::from(&assignment.draft_input_path);
    let input = serde_json::to_vec(&json!({
        "chapters":[{
            "chapterId":target.chapter_id,
            "verdict":"verified",
            "defects":[],
            "adjudication":null
        }]
    }))
    .unwrap();
    fs::write(&input_path, &input).unwrap();
    focus_area_verify::update_verification(
        &fixture.state,
        VerificationOperation::Record(input),
        VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&fixture.generation_id),
            assignment_path: Some(&assignment_path),
            input_path: Some(&input_path),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap();

    let reused = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(
        reused["items"][0]["assignmentPath"],
        page["items"][0]["assignmentPath"]
    );

    let paths_file = fixture.state.join("assignment-paths.json");
    fs::write(
        &paths_file,
        serde_json::to_vec(&vec![assignment_path.clone()]).unwrap(),
    )
    .unwrap();
    focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths_file),
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();

    let mut stale = assignment;
    stale.target_chapters[0].expected_digest = "0".repeat(64);
    fs::write(&assignment_path, serde_json::to_vec(&stale).unwrap()).unwrap();
    assert!(
        focus_area_leaf::prepare_focus_area_leaf_batch(
            &PrepareFocusAreaLeafBatchOptions {
                preparation_state: &fixture.state,
                stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                assignment_paths_file: Some(&paths_file),
                map_path: Some(&map_path),
                selection_path: None,
            },
            &clock,
        )
        .is_err()
    );
}

#[test]
fn stale_shard_cannot_record_after_chapter_repair() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    complete_batch_dispatch(&fixture, &manifest, &clock);
    record_map_observations(&fixture, &map_path, "clean", &clock);
    focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();
    let attempts: Value = serde_json::from_slice(
        &fs::read(fixture.state.join("scope-verification-attempts.json")).unwrap(),
    )
    .unwrap();
    let old_assignment_path =
        PathBuf::from(attempts["attempts"][0]["assignmentPath"].as_str().unwrap());
    let old_assignment: ScopeVerificationShardAssignment =
        serde_json::from_slice(&fs::read(&old_assignment_path).unwrap()).unwrap();
    let stale_target = old_assignment.target_chapters[0].clone();

    let mut repaired: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    let chapter = repaired["chapters"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|chapter| chapter["id"] == stale_target.chapter_id)
        .unwrap();
    chapter["applicability"][0]["effectiveScope"] = json!("Repaired after assignment");
    focus_area_map::update(
        &fixture.state,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&repaired).unwrap(),
            remove_chapter_ids: Vec::new(),
        },
        &clock,
    )
    .unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let current_digests =
        focus_area_verify::test_chapter_digests(&fixture.state, &map_path, &clock).unwrap();
    assert_ne!(
        current_digests[&stale_target.chapter_id],
        stale_target.expected_digest
    );

    let selection_path = fixture.state.join("stale-shard-selection.json");
    write_json(
        &selection_path,
        &json!({
            "schemaVersion": 2,
            "mapSha256": bytes_hash(&fs::read(&map_path).unwrap()),
            "categoryIds": [stale_target.category_id]
        }),
    );
    let replacement = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: Some(&selection_path),
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    let replacement_assignment: ScopeVerificationShardAssignment = serde_json::from_slice(
        &fs::read(replacement["items"][0]["assignmentPath"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        replacement_assignment.target_chapters[0].chapter_id,
        stale_target.chapter_id
    );
    assert_eq!(
        replacement_assignment.target_chapters[0].expected_digest,
        current_digests[&stale_target.chapter_id]
    );

    let input_path = PathBuf::from(&old_assignment.draft_input_path);
    let input = serde_json::to_vec(&json!({
        "chapters":[{
            "chapterId": stale_target.chapter_id,
            "verdict": "defect",
            "defects": [{
                "ruleId":"stale-shard",
                "defectType":"erroneousInclusion",
                "affectedField":"effectiveScope",
                "concreteImpact":"The stale observation must not be recorded."
            }],
            "adjudication":null
        }]
    }))
    .unwrap();
    fs::write(&input_path, &input).unwrap();
    let error = focus_area_verify::update_verification(
        &fixture.state,
        VerificationOperation::Record(input),
        VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&fixture.generation_id),
            assignment_path: Some(&old_assignment_path),
            input_path: Some(&input_path),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
    let verification: Value =
        serde_json::from_slice(&fs::read(fixture.state.join("scope-verification.json")).unwrap())
            .unwrap();
    assert_ne!(
        verification["chapters"][0]["observedDigest"],
        current_digests[&stale_target.chapter_id]
    );
}

#[test]
fn stale_shard_auto_resolves_from_draft_input_path() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let page = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    let assignment: ScopeVerificationShardAssignment = serde_json::from_slice(
        &fs::read(page["items"][0]["assignmentPath"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    let input_path = PathBuf::from(&assignment.draft_input_path);
    let input = serde_json::to_vec(&json!({
        "chapters":[{
            "chapterId":assignment.target_chapters[0].chapter_id,
            "verdict":"verified",
            "defects":[],
            "adjudication":null
        }]
    }))
    .unwrap();
    fs::write(&input_path, &input).unwrap();

    let mut repaired: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    repaired["chapters"][0]["applicability"][0]["effectiveScope"] = json!("Changed");
    fs::write(&map_path, serde_json::to_vec(&repaired).unwrap()).unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let error = focus_area_verify::update_verification(
        &fixture.state,
        VerificationOperation::Record(input),
        VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&fixture.generation_id),
            assignment_path: None,
            input_path: Some(&input_path),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
}

#[test]
fn stale_finalizer_cannot_replace_map_wide_verdict() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(0);
    let map_path = fixture.state.join("focus-area-map.json");
    complete_empty_verification(&fixture.state, &fixture.generation_id, &map_path, &clock);
    let finalizer = focus_area_leaf::prepare_verification_finalizer(
        &PrepareVerificationFinalizerOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
        },
        &clock,
    )
    .unwrap();
    let assignment_path = PathBuf::from(finalizer["assignmentPath"].as_str().unwrap());
    let assignment: ScopeVerificationFinalizerAssignment =
        serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
    let input_path = PathBuf::from(&assignment.draft_input_path);
    let input = serde_json::to_vec(&json!({
        "chapters":[],
        "verdict":"clean",
        "omissions":[],
        "summary":"Stale clean verdict.",
        "emptyMapConfirmed":true
    }))
    .unwrap();
    fs::write(&input_path, &input).unwrap();
    let previous = fs::read(fixture.state.join("scope-verification.json")).unwrap();

    let mut changed: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    changed["categories"] = json!([]);
    fs::write(&map_path, serde_json::to_vec_pretty(&changed).unwrap()).unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let error = focus_area_verify::update_verification(
        &fixture.state,
        VerificationOperation::Record(input),
        VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&fixture.generation_id),
            assignment_path: Some(&assignment_path),
            input_path: Some(&input_path),
            after: None,
            limit: NonZeroUsize::MIN,
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::StaleGeneration
    );
    assert_eq!(
        fs::read(fixture.state.join("scope-verification.json")).unwrap(),
        previous
    );
}

#[test]
fn assignment_backed_record_rejects_bypass_inputs() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let page = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let first_path = PathBuf::from(page["items"][0]["assignmentPath"].as_str().unwrap());
    let second_path = PathBuf::from(page["items"][1]["assignmentPath"].as_str().unwrap());
    let first: ScopeVerificationShardAssignment =
        serde_json::from_slice(&fs::read(&first_path).unwrap()).unwrap();
    let second: ScopeVerificationShardAssignment =
        serde_json::from_slice(&fs::read(&second_path).unwrap()).unwrap();
    let first_input = PathBuf::from(&first.draft_input_path);
    let unrelated_input = fixture.state.join("unrelated.json");
    let valid = serde_json::to_vec(&json!({
        "chapters":[{
            "chapterId": first.target_chapters[0].chapter_id,
            "verdict":"verified",
            "defects":[],
            "adjudication":null
        }]
    }))
    .unwrap();
    fs::write(&first_input, &valid).unwrap();
    fs::write(&unrelated_input, &valid).unwrap();

    let record = |assignment_path: Option<&Path>, input_path: Option<&Path>, bytes: &[u8]| {
        focus_area_verify::update_verification(
            &fixture.state,
            VerificationOperation::Record(bytes.to_vec()),
            VerificationOptions {
                map_path: &map_path,
                generation_id: Some(&fixture.generation_id),
                assignment_path,
                input_path,
                after: None,
                limit: NonZeroUsize::new(50).unwrap(),
            },
            &clock,
        )
    };
    for error in [
        record(None, Some(&unrelated_input), &valid).unwrap_err(),
        record(None, None, &valid).unwrap_err(),
        record(
            Some(&first_path),
            Some(&PathBuf::from(&second.draft_input_path)),
            &valid,
        )
        .unwrap_err(),
    ] {
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }

    let outside = serde_json::to_vec(&json!({
        "chapters":[{
            "chapterId": second.target_chapters[0].chapter_id,
            "verdict":"verified",
            "defects":[],
            "adjudication":null
        }]
    }))
    .unwrap();
    fs::write(&first_input, &outside).unwrap();
    let error = record(Some(&first_path), Some(&first_input), &outside).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn category_shard_rejects_chapters_outside_its_targets() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let mut map: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    let mut extra = map["chapters"][0].clone();
    extra["id"] = json!("chapter-extra");
    extra["content"]["path"] = json!("skill/focus-areas.md");
    extra["sources"][0]["path"] = json!("skill/focus-areas.md");
    map["chapters"].as_array_mut().unwrap().pop();
    map["chapters"].as_array_mut().unwrap().push(extra);
    map["categories"]
        .as_array_mut()
        .unwrap()
        .retain(|category| category["id"] != "category-2");
    write_json(&map_path, &map);
    let page = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let assignment_path = PathBuf::from(page["items"][0]["assignmentPath"].as_str().unwrap());
    let mut assignment: ScopeVerificationShardAssignment =
        serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
    assert_eq!(assignment.mode, VerificationShardMode::CategoryShard);
    let category = assignment.category_ids[0].clone();
    assignment
        .target_chapters
        .retain(|target| target.category_id != category || target.chapter_id == "chapter-0");
    fs::write(&assignment_path, serde_json::to_vec(&assignment).unwrap()).unwrap();
    let input_path = PathBuf::from(&assignment.draft_input_path);
    let input = serde_json::to_vec(&json!({
        "chapters":[{
            "chapterId":"chapter-extra",
            "verdict":"verified",
            "defects":[],
            "adjudication":null
        }]
    }))
    .unwrap();
    fs::write(&input_path, &input).unwrap();

    let error = focus_area_verify::update_verification(
        &fixture.state,
        VerificationOperation::Record(input),
        VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&fixture.generation_id),
            assignment_path: Some(&assignment_path),
            input_path: Some(&input_path),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
}

#[test]
fn category_shard_rejects_replacement_omissions_and_clean_finalization() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let page = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let assignment_path = PathBuf::from(page["items"][0]["assignmentPath"].as_str().unwrap());
    let assignment: ScopeVerificationShardAssignment =
        serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
    assert_eq!(assignment.mode, VerificationShardMode::CategoryShard);
    let input_path = PathBuf::from(&assignment.draft_input_path);

    for input in [
        json!({"omissions": []}),
        json!({"verdict": "clean", "summary": "Complete verification."}),
    ] {
        let input = serde_json::to_vec(&input).unwrap();
        fs::write(&input_path, &input).unwrap();
        let error = focus_area_verify::update_verification(
            &fixture.state,
            VerificationOperation::Record(input),
            VerificationOptions {
                map_path: &map_path,
                generation_id: Some(&fixture.generation_id),
                assignment_path: Some(&assignment_path),
                input_path: Some(&input_path),
                after: None,
                limit: NonZeroUsize::new(50).unwrap(),
            },
            &clock,
        )
        .unwrap_err();
        assert_eq!(
            ss_ai_runtime::classification(&error),
            ss_ai_runtime::ErrorKind::InvalidInput
        );
    }
}

#[test]
fn single_category_shard_records_clean_verification_and_omissions() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(1);
    let map_path = fixture.state.join("focus-area-map.json");
    write_json(
        &fixture.state.join("focus-area-expansion-status.json"),
        &json!({"schemaVersion":2,"state":"Complete","references":[]}),
    );
    let page = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let assignment_path = PathBuf::from(page["items"][0]["assignmentPath"].as_str().unwrap());
    let assignment: ScopeVerificationShardAssignment =
        serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
    assert_eq!(
        assignment.mode,
        VerificationShardMode::SingleCategoryVerifyAndFinalize
    );
    let input_path = PathBuf::from(&assignment.draft_input_path);
    let input = serde_json::to_vec(&json!({
        "chapters": [{
            "chapterId": assignment.target_chapters[0].chapter_id,
            "verdict": "verified",
            "defects": [],
            "adjudication": null
        }],
        "verdict": "clean",
        "omissions": [],
        "summary": "The only category is fully verified.",
        "emptyMapConfirmed": false
    }))
    .unwrap();
    fs::write(&input_path, &input).unwrap();

    let status = focus_area_verify::update_verification(
        &fixture.state,
        VerificationOperation::Record(input),
        VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&fixture.generation_id),
            assignment_path: Some(&assignment_path),
            input_path: Some(&input_path),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap();

    assert_eq!(status["verdict"], "clean");
    assert_eq!(status["remainingCount"], 0);
    let verification: Value =
        serde_json::from_slice(&fs::read(fixture.state.join("scope-verification.json")).unwrap())
            .unwrap();
    assert_eq!(verification["verdict"], "clean");
    assert_eq!(verification["omissions"], json!([]));
}

#[test]
fn empty_map_shard_records_clean_confirmation_and_omissions() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(0);
    let map_path = fixture.state.join("focus-area-map.json");
    let page = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let assignment_path = PathBuf::from(page["items"][0]["assignmentPath"].as_str().unwrap());
    let assignment: ScopeVerificationShardAssignment =
        serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();
    assert_eq!(assignment.mode, VerificationShardMode::EmptyMapConfirm);
    let input_path = PathBuf::from(&assignment.draft_input_path);
    let input = serde_json::to_vec(&json!({
        "chapters": [],
        "verdict": "clean",
        "omissions": [],
        "summary": "The empty map is intentional.",
        "emptyMapConfirmed": true
    }))
    .unwrap();
    fs::write(&input_path, &input).unwrap();

    let status = focus_area_verify::update_verification(
        &fixture.state,
        VerificationOperation::Record(input),
        VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&fixture.generation_id),
            assignment_path: Some(&assignment_path),
            input_path: Some(&input_path),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap();

    assert_eq!(status["verdict"], "clean");
    assert_eq!(status["emptyMapConfirmed"], true);
    let verification: Value =
        serde_json::from_slice(&fs::read(fixture.state.join("scope-verification.json")).unwrap())
            .unwrap();
    assert_eq!(verification["verdict"], "clean");
    assert_eq!(verification["chapters"], json!([]));
    assert_eq!(verification["emptyMapConfirmed"], true);
}

#[test]
fn verification_retry_rebinds_assignments_when_expansion_changes_chapter_digests() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let mut map: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    for chapter in &mut map["chapters"].as_array_mut().unwrap()[..2] {
        let mut referral = chapter["applicability"][0].clone();
        referral["origins"] = json!(["file:///guide.md"]);
        chapter["applicability"]
            .as_array_mut()
            .unwrap()
            .push(referral);
    }
    write_json(&map_path, &map);
    let expansion = json!({
        "schemaVersion":2,
        "state":"Complete",
        "references":[{
            "id":"ref-1",
            "uri":"file:///guide.md",
            "referrers":[{
                "parentId":null,
                "source":{
                    "root":"instruction-set-source",
                    "path":"guide.md",
                    "startLine":1,
                    "endLine":1
                },
                "scope":"Initial scope",
                "declarations":[]
            }],
            "state":"Complete",
            "outputs":["guide.md"],
            "error":null
        }]
    });
    write_json(
        &fixture.state.join("focus-area-expansion-status.json"),
        &expansion,
    );
    let options = PrepareVerificationShardsOptions {
        preparation_state: &fixture.state,
        map_path: &map_path,
        skill_root: &fixture.skill,
        executable: &fixture.executable,
        selection_path: None,
        after: None,
        limit: NonZeroUsize::new(16).unwrap(),
        max_bytes: 64 * 1024,
    };
    let first = focus_area_leaf::prepare_verification_shards(&options, &clock).unwrap();
    let first_assignment: ScopeVerificationShardAssignment = serde_json::from_slice(
        &fs::read(first["items"][0]["assignmentPath"].as_str().unwrap()).unwrap(),
    )
    .unwrap();

    let mut changed_expansion = expansion;
    changed_expansion["references"][0]["referrers"][0]["scope"] = json!("Expanded scope changed");
    write_json(
        &fixture.state.join("focus-area-expansion-status.json"),
        &changed_expansion,
    );
    let second = focus_area_leaf::prepare_verification_shards(&options, &clock).unwrap();
    let second_assignment: ScopeVerificationShardAssignment = serde_json::from_slice(
        &fs::read(second["items"][0]["assignmentPath"].as_str().unwrap()).unwrap(),
    )
    .unwrap();

    assert_ne!(
        first["items"][0]["assignmentPath"],
        second["items"][0]["assignmentPath"]
    );
    assert_ne!(
        first_assignment.target_chapters[0].expected_digest,
        second_assignment.target_chapters[0].expected_digest
    );
    let attempts: Value = serde_json::from_slice(
        &fs::read(fixture.state.join("scope-verification-attempts.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(attempts["activeRoundId"], "scope-verification-round-002");
}

#[test]
fn skeleton_and_categorization_shards_are_content_bound_and_reused() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    focus_area_expansion::update(
        &fixture.state,
        focus_area_expansion::Operation::Complete(ReferenceResult {
            reference_id: "ref-1".to_owned(),
            outputs: vec!["guide.md".into()],
            error: None,
        }),
        &clock,
    )
    .unwrap();
    focus_area_expansion::update(
        &fixture.state,
        focus_area_expansion::Operation::Finalize,
        &clock,
    )
    .unwrap();
    let first = focus_area_skeleton::generate(&fixture.state, &clock).unwrap();
    let second = focus_area_skeleton::generate(&fixture.state, &clock).unwrap();
    assert_eq!(first["skeletonPath"], second["skeletonPath"]);
    assert_eq!(first["skeletonSha256"], second["skeletonSha256"]);
    let authority: Value = serde_json::from_slice(
        &fs::read(
            fixture
                .state
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("focus-area-generation.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(authority["skeletonSha256"], first["skeletonSha256"]);
    let first_page = focus_area_leaf::prepare_categorization_shards(
        &PrepareCategorizationShardsOptions {
            preparation_state: &fixture.state,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 65_536,
        },
        &clock,
    )
    .unwrap();
    let manifest_path = fixture
        .state
        .join("categorization-shards")
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let manifest_before = fs::read(&manifest_path).unwrap();
    let second_page = focus_area_leaf::prepare_categorization_shards(
        &PrepareCategorizationShardsOptions {
            preparation_state: &fixture.state,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 65_536,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(first_page, second_page);
    assert_eq!(fs::read(manifest_path).unwrap(), manifest_before);
}

#[test]
fn chapter_validator_rejects_oversized_assignment_before_deserialization() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let assignment_path = fixture.state.join("chapter.assignment.json");
    fs::write(&assignment_path, vec![b'x'; 65_537]).unwrap();

    let error = focus_area_leaf::validate_chapter_categorization(
        &fixture.state,
        &assignment_path,
        &fixture.skill,
        &fixture.executable,
        &clock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("bounded file contract"));
}

#[test]
fn verification_preparer_preserves_fast_paths_partitioning_and_selection() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    for (count, mode, expected_shards) in [
        (0, VerificationShardMode::EmptyMapConfirm, 1),
        (1, VerificationShardMode::SingleCategoryVerifyAndFinalize, 1),
        (5, VerificationShardMode::CategoryShard, 5),
        (24, VerificationShardMode::CategoryShard, 16),
    ] {
        fixture.write_map(count);
        let result = focus_area_leaf::prepare_verification_shards(
            &PrepareVerificationShardsOptions {
                preparation_state: &fixture.state,
                map_path: &fixture.state.join("focus-area-map.json"),
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                selection_path: None,
                after: None,
                limit: NonZeroUsize::new(16).unwrap(),
                max_bytes: 65_536,
            },
            &clock,
        )
        .unwrap();
        assert_eq!(result["items"].as_array().unwrap().len(), expected_shards);
        assert_eq!(
            serde_json::from_value::<VerificationShardMode>(result["items"][0]["mode"].clone())
                .unwrap(),
            mode
        );
    }

    fixture.write_map(5);
    let digest = bytes_hash(&fs::read(fixture.state.join("focus-area-map.json")).unwrap());
    let selection = fixture.state.join("selection.json");
    write_json(
        &selection,
        &json!({
            "schemaVersion": 2,
            "mapSha256": digest,
            "categoryIds": ["category-1", "category-3"]
        }),
    );
    let result = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &fixture.state.join("focus-area-map.json"),
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: Some(&selection),
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 65_536,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(result["items"].as_array().unwrap().len(), 2);
    let first_page = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &fixture.state.join("focus-area-map.json"),
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: Some(&selection),
            after: None,
            limit: NonZeroUsize::MIN,
            max_bytes: 4_096,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(first_page["items"].as_array().unwrap().len(), 1);
    assert_eq!(first_page["complete"], false);
    let second_page = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &fixture.state.join("focus-area-map.json"),
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: Some(&selection),
            after: first_page["nextAfter"].as_str(),
            limit: NonZeroUsize::MIN,
            max_bytes: 4_096,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(second_page["items"].as_array().unwrap().len(), 1);
    assert_eq!(second_page["complete"], true);
    write_json(
        &selection,
        &json!({
            "schemaVersion": 2,
            "mapSha256": "00",
            "categoryIds": ["category-1"]
        }),
    );
    assert!(
        focus_area_leaf::prepare_verification_shards(
            &PrepareVerificationShardsOptions {
                preparation_state: &fixture.state,
                map_path: &fixture.state.join("focus-area-map.json"),
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                selection_path: Some(&selection),
                after: None,
                limit: NonZeroUsize::new(16).unwrap(),
                max_bytes: 65_536,
            },
            &clock,
        )
        .is_err()
    );
}

#[test]
fn verification_paging_rejects_stale_assignment_schema_and_generation() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(2);
    let options = PrepareVerificationShardsOptions {
        preparation_state: &fixture.state,
        map_path: &fixture.state.join("focus-area-map.json"),
        skill_root: &fixture.skill,
        executable: &fixture.executable,
        selection_path: None,
        after: None,
        limit: NonZeroUsize::MIN,
        max_bytes: 4_096,
    };
    let initial = focus_area_leaf::prepare_verification_shards(&options, &clock).unwrap();
    let assignment_path = PathBuf::from(initial["items"][0]["assignmentPath"].as_str().unwrap());
    let valid: Value = serde_json::from_slice(&fs::read(&assignment_path).unwrap()).unwrap();

    for (field, value) in [
        ("schemaVersion", json!(1)),
        ("generationId", json!("generation-stale")),
    ] {
        let mut invalid = valid.clone();
        invalid[field] = value;
        write_json(&assignment_path, &invalid);

        let paged = PrepareVerificationShardsOptions {
            after: initial["nextAfter"].as_str(),
            ..options
        };
        assert!(
            focus_area_leaf::prepare_verification_shards(&paged, &clock).is_err(),
            "mismatched {field} must reject the paged assignment"
        );

        write_json(&assignment_path, &valid);
    }
}

#[test]
fn verification_replacement_preserves_prior_assignments_drafts_and_attempt_metadata() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(3);
    let map_path = fixture.state.join("focus-area-map.json");
    let initial = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 65_536,
        },
        &clock,
    )
    .unwrap();
    let attempts_path = fixture.state.join("scope-verification-attempts.json");
    let mut attempts: Value = serde_json::from_slice(&fs::read(&attempts_path).unwrap()).unwrap();
    attempts["attempts"][0]["agentId"] = json!("agent-original");
    write_json(&attempts_path, &attempts);

    let old_paths: Vec<_> = initial["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let assignment_path =
                PathBuf::from(item["assignmentPath"].as_str().unwrap().to_owned());
            let draft_path = PathBuf::from(item["draftInputPath"].as_str().unwrap().to_owned());
            let assignment_bytes = fs::read(&assignment_path).unwrap();
            let draft_bytes = format!("immutable draft for {}", item["attemptName"]).into_bytes();
            fs::write(&draft_path, &draft_bytes).unwrap();
            (assignment_path, assignment_bytes, draft_path, draft_bytes)
        })
        .collect();

    let selection_path = fixture.state.join("repair-selection.json");
    write_json(
        &selection_path,
        &json!({
            "schemaVersion": 2,
            "mapSha256": bytes_hash(&fs::read(&map_path).unwrap()),
            "categoryIds": ["category-0", "category-2"]
        }),
    );
    let replacement = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: Some(&selection_path),
            after: None,
            limit: NonZeroUsize::MIN,
            max_bytes: 4_096,
        },
        &clock,
    )
    .unwrap();

    for (assignment_path, assignment_bytes, draft_path, draft_bytes) in old_paths {
        assert_eq!(fs::read(assignment_path).unwrap(), assignment_bytes);
        assert_eq!(fs::read(draft_path).unwrap(), draft_bytes);
    }

    let attempts: Value = serde_json::from_slice(&fs::read(&attempts_path).unwrap()).unwrap();
    let records = attempts["attempts"].as_array().unwrap();
    assert_eq!(records.len(), 5);
    assert_eq!(records[0]["agentId"], "agent-original");
    assert_ne!(records[0]["roundId"], records[3]["roundId"]);
    assert_ne!(records[0]["assignmentPath"], records[3]["assignmentPath"]);
    assert_ne!(records[0]["draftInputPath"], records[3]["draftInputPath"]);
    assert_ne!(records[0]["attemptName"], records[3]["attemptName"]);
    assert_eq!(replacement["items"].as_array().unwrap().len(), 1);
    let rounds = attempts["rounds"].as_array().unwrap();
    assert_eq!(rounds.len(), 2);
    assert_eq!(rounds[0]["roundId"], "scope-verification-round-001");
    assert_eq!(rounds[1]["roundId"], attempts["activeRoundId"]);
    assert_eq!(rounds[1]["mapSha256"], attempts["mapSha256"]);
    assert_eq!(rounds[1]["selectionMode"], attempts["selectionMode"]);
    assert_eq!(rounds[1]["selectionSha256"], attempts["selectionSha256"]);

    let paged = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: Some(&selection_path),
            after: replacement["nextAfter"].as_str(),
            limit: NonZeroUsize::MIN,
            max_bytes: 4_096,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(
        paged["items"][0]["assignmentPath"],
        records[4]["assignmentPath"]
    );
    assert_eq!(paged["items"][0]["attemptName"], records[4]["attemptName"]);
    assert_eq!(paged["complete"], true);
}

#[test]
fn verification_replacement_persists_prior_batch_reconciliation_receipt() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let map_sha256 = bytes_hash(&fs::read(&map_path).unwrap()).to_ascii_lowercase();
    let first = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let first_manifest = PathBuf::from(first["batchManifestPath"].as_str().unwrap());
    complete_batch_dispatch(&fixture, &first_manifest, &clock);
    record_map_observations(&fixture, &map_path, "clean", &clock);
    let first_dispatch_path = first_manifest.with_file_name(
        first_manifest
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace(".manifest.json", ".dispatch.json"),
    );
    let dispatch: FocusAreaLeafBatchDispatch =
        serde_json::from_slice(&fs::read(&first_dispatch_path).unwrap()).unwrap();
    assert!(dispatch.reconciled.is_none());

    let selection_path = fixture.state.join("second-round-selection.json");
    write_json(
        &selection_path,
        &json!({
            "schemaVersion": 2,
            "mapSha256": map_sha256,
            "categoryIds": ["category-1"]
        }),
    );
    let second = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: Some(&selection_path),
        },
        &clock,
    )
    .unwrap();
    assert!(second["batchManifestPath"].is_string());
    let attempts: Value = serde_json::from_slice(
        &fs::read(fixture.state.join("scope-verification-attempts.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(attempts["activeRoundId"], "scope-verification-round-002");

    let retired: FocusAreaLeafBatchDispatch =
        serde_json::from_slice(&fs::read(&first_dispatch_path).unwrap()).unwrap();
    let receipt = retired.reconciled.unwrap();
    assert_eq!(receipt.map_sha256.as_deref(), Some(map_sha256.as_str()));
    assert_eq!(receipt.completed_count, 3);
    assert_eq!(receipt.needs_repair_count, 0);
}

#[test]
fn verification_rounds_survive_map_repair_and_reverify_replacement_digest() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let first = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let first_manifest = PathBuf::from(first["batchManifestPath"].as_str().unwrap());
    complete_batch_dispatch(&fixture, &first_manifest, &clock);
    record_map_observations(&fixture, &map_path, "needsRepair", &clock);
    let first_reconciled = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        &first_manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(first_reconciled["batchComplete"], true);
    assert_eq!(
        first_reconciled["needsRepairItemIds"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let first_dispatch_path = first_manifest.with_file_name(
        first_manifest
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace(".manifest.json", ".dispatch.json"),
    );
    let first_dispatch: Value =
        serde_json::from_slice(&fs::read(&first_dispatch_path).unwrap()).unwrap();
    assert_eq!(first_dispatch["reconciled"]["outcome"], "needsRepair");
    assert_eq!(first_dispatch["reconciled"]["completedCount"], 0);
    assert_eq!(first_dispatch["reconciled"]["needsRepairCount"], 3);

    let first_digest = bytes_hash(&fs::read(&map_path).unwrap());
    let replacement = json!({
        "schemaVersion":3,
        "categories":[{"id":"category-0","title":"Category 0"}],
        "chapters":[{
            "id":"chapter-0","categoryId":"category-0",
            "content":{"root":"instruction-set-raw","path":"guide.md","startLine":1,"endLine":3},
            "sources":[{"root":"instruction-set-source","path":"guide.md","startLine":1,"endLine":3}],
            "applicability":[{"effectiveScope":"Merged","declarations":[],"origins":[],"uncertainties":[]}]
        }]
    });
    focus_area_map::update(
        &fixture.state,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&replacement).unwrap(),
            remove_chapter_ids: vec!["chapter-1".to_owned()],
        },
        &clock,
    )
    .unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let second_digest = bytes_hash(&fs::read(&map_path).unwrap());
    assert_ne!(first_digest, second_digest);
    let selection_path = fixture.state.join("repair-selection.json");
    write_json(
        &selection_path,
        &json!({
            "schemaVersion":2,
            "mapSha256":second_digest,
            "categoryIds":["category-0","category-2"]
        }),
    );
    let second = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: Some(&selection_path),
        },
        &clock,
    )
    .unwrap();
    let second_manifest = PathBuf::from(second["batchManifestPath"].as_str().unwrap());
    complete_batch_dispatch(&fixture, &second_manifest, &clock);
    record_map_observations(&fixture, &map_path, "clean", &clock);
    let second_reconciled = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        &second_manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(second_reconciled["batchComplete"], true);
    let attempts: Value = serde_json::from_slice(
        &fs::read(fixture.state.join("scope-verification-attempts.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(attempts["schemaVersion"], 5);
    assert_eq!(attempts["rounds"].as_array().unwrap().len(), 2);
    assert_eq!(attempts["attempts"].as_array().unwrap().len(), 5);
    assert!(
        focus_area_leaf::validate_focus_area_leaf_batch(
            &fixture.state,
            &first_manifest,
            &fixture.skill,
            &fixture.executable,
            None,
            NonZeroUsize::new(16).unwrap(),
            64 * 1024,
            &clock,
        )
        .is_err()
    );
    let first_manifest_value: Value =
        serde_json::from_slice(&fs::read(&first_manifest).unwrap()).unwrap();
    assert!(
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &first_manifest,
            first_manifest_value["items"][0]["itemId"].as_str().unwrap(),
            "intent",
            None,
            None,
            None,
            &clock,
        )
        .is_err()
    );
    assert!(
        focus_area_leaf::reconcile_focus_area_leaf_batch(
            &fixture.state,
            &first_manifest,
            &fixture.skill,
            &fixture.executable,
            None,
            &clock,
        )
        .is_err()
    );

    let mut third_map: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    third_map["chapters"][0]["applicability"][0]["effectiveScope"] = json!("Final repair");
    focus_area_map::update(
        &fixture.state,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&third_map).unwrap(),
            remove_chapter_ids: Vec::new(),
        },
        &clock,
    )
    .unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let third_digest = bytes_hash(&fs::read(&map_path).unwrap());
    let third_selection_path = fixture.state.join("third-selection.json");
    write_json(
        &third_selection_path,
        &json!({
            "schemaVersion":2,
            "mapSha256":third_digest,
            "categoryIds":["category-0","category-2"]
        }),
    );
    let third = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: Some(&third_selection_path),
        },
        &clock,
    )
    .unwrap();
    let third_manifest = PathBuf::from(third["batchManifestPath"].as_str().unwrap());
    complete_batch_dispatch(&fixture, &third_manifest, &clock);
    record_map_observations(&fixture, &map_path, "clean", &clock);
    let third_reconciled = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        &third_manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(third_reconciled["batchComplete"], true);
    let attempts: Value = serde_json::from_slice(
        &fs::read(fixture.state.join("scope-verification-attempts.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(attempts["rounds"].as_array().unwrap().len(), 3);
    assert_eq!(attempts["attempts"].as_array().unwrap().len(), 7);

    let finalizer = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationFinalizer,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let finalizer_manifest = PathBuf::from(finalizer["batchManifestPath"].as_str().unwrap());
    complete_batch_dispatch(&fixture, &finalizer_manifest, &clock);
    let finalizer_manifest_value: Value =
        serde_json::from_slice(&fs::read(&finalizer_manifest).unwrap()).unwrap();
    let finalizer_assignment_path = PathBuf::from(
        finalizer_manifest_value["items"][0]["assignmentPath"]
            .as_str()
            .unwrap(),
    );
    let finalizer_assignment: ScopeVerificationFinalizerAssignment =
        serde_json::from_slice(&fs::read(&finalizer_assignment_path).unwrap()).unwrap();
    let finalizer_input_path = PathBuf::from(&finalizer_assignment.draft_input_path);
    let finalizer_input = serde_json::to_vec(&json!({
        "chapters": [],
        "verdict": "clean",
        "omissions": [],
        "summary": "The repaired map has been verified.",
        "emptyMapConfirmed": false
    }))
    .unwrap();
    fs::write(&finalizer_input_path, &finalizer_input).unwrap();
    focus_area_verify::update_verification(
        &fixture.state,
        VerificationOperation::Record(finalizer_input),
        VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&fixture.generation_id),
            assignment_path: Some(&finalizer_assignment_path),
            input_path: Some(&finalizer_input_path),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap();
    let finalized = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        &finalizer_manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(finalized["batchComplete"], true);
}

#[test]
fn repaired_map_rejects_inflight_and_unreconciled_active_rounds() {
    for complete_dispatch in [false, true] {
        let fixture = Fixture::new();
        let clock = SystemClock::default();
        let map_path = write_repairable_map(&fixture);
        let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
            &PrepareFocusAreaLeafBatchOptions {
                preparation_state: &fixture.state,
                stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                assignment_paths_file: None,
                map_path: Some(&map_path),
                selection_path: None,
            },
            &clock,
        )
        .unwrap();
        let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
        let page = focus_area_leaf::validate_focus_area_leaf_batch(
            &fixture.state,
            &manifest,
            &fixture.skill,
            &fixture.executable,
            None,
            NonZeroUsize::new(16).unwrap(),
            64 * 1024,
            &clock,
        )
        .unwrap();
        let first_item = page["items"][0]["itemId"].as_str().unwrap();
        focus_area_leaf::record_focus_area_leaf_dispatch(
            &fixture.state,
            &manifest,
            first_item,
            "intent",
            None,
            None,
            None,
            &clock,
        )
        .unwrap();
        if complete_dispatch {
            for item in page["items"].as_array().unwrap() {
                let item_id = item["itemId"].as_str().unwrap();
                if item_id == first_item {
                    continue;
                }
                let intent = focus_area_leaf::record_focus_area_leaf_dispatch(
                    &fixture.state,
                    &manifest,
                    item_id,
                    "intent",
                    None,
                    None,
                    None,
                    &clock,
                )
                .unwrap();
                let token = intent["attemptToken"].as_str().unwrap().to_owned();
                focus_area_leaf::record_focus_area_leaf_dispatch(
                    &fixture.state,
                    &manifest,
                    item_id,
                    "acknowledge",
                    Some(&token),
                    Some("agent-test"),
                    None,
                    &clock,
                )
                .unwrap();
                focus_area_leaf::record_focus_area_leaf_dispatch(
                    &fixture.state,
                    &manifest,
                    item_id,
                    "resolve",
                    Some(&token),
                    Some("agent-test"),
                    Some("completed"),
                    &clock,
                )
                .unwrap();
            }
            let dispatch_path = manifest.with_file_name(
                manifest
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .replace(".manifest.json", ".dispatch.json"),
            );
            let mut dispatch: Value =
                serde_json::from_slice(&fs::read(&dispatch_path).unwrap()).unwrap();
            dispatch["items"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .for_each(|item| {
                    if item["itemId"] == first_item {
                        item["state"] = json!("completed");
                        item["attemptCount"] = json!(1);
                    }
                });
            write_json(&dispatch_path, &dispatch);
        }
        let before = fs::read(fixture.state.join("scope-verification-attempts.json")).unwrap();
        let mut map: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
        map["chapters"][0]["applicability"][0]["effectiveScope"] = json!("Repaired");
        fs::write(&map_path, serde_json::to_vec(&map).unwrap()).unwrap();

        let error = focus_area_leaf::prepare_verification_shards(
            &PrepareVerificationShardsOptions {
                preparation_state: &fixture.state,
                map_path: &map_path,
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                selection_path: None,
                after: None,
                limit: NonZeroUsize::new(16).unwrap(),
                max_bytes: 64 * 1024,
            },
            &clock,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("must drain and reconcile before map repair and replacement"),
            "{error}"
        );
        assert_eq!(
            fs::read(fixture.state.join("scope-verification-attempts.json")).unwrap(),
            before
        );
    }
}

#[test]
fn map_repair_waits_for_pending_verification_batch_reconciliation() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    let original = fs::read(&map_path).unwrap();
    let mut repaired: Value = serde_json::from_slice(&original).unwrap();
    repaired["chapters"][0]["applicability"][0]["effectiveScope"] = json!("Repaired");

    let error = focus_area_map::update(
        &fixture.state,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&repaired).unwrap(),
            remove_chapter_ids: Vec::new(),
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("outstanding or unreconciled"));
    assert_eq!(fs::read(&map_path).unwrap(), original);

    complete_batch_dispatch(&fixture, &manifest, &clock);
    record_map_observations(&fixture, &map_path, "clean", &clock);
    let reconciled = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(reconciled["batchComplete"], true);

    focus_area_map::update(
        &fixture.state,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&repaired).unwrap(),
            remove_chapter_ids: Vec::new(),
        },
        &clock,
    )
    .unwrap();
    focus_area_map::assemble(&fixture.state, &map_path, &clock).unwrap();
    let next_round = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    assert_ne!(
        next_round["batchManifestPath"],
        prepared["batchManifestPath"]
    );
    let attempts: Value = serde_json::from_slice(
        &fs::read(fixture.state.join("scope-verification-attempts.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(attempts["activeRoundId"], "scope-verification-round-002");
}

#[test]
fn map_repair_accepts_noncanonical_absolute_path_after_reconciliation() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    complete_batch_dispatch(&fixture, &manifest, &clock);
    record_map_observations(&fixture, &map_path, "clean", &clock);
    let reconciled = focus_area_leaf::reconcile_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        &clock,
    )
    .unwrap();
    assert_eq!(reconciled["batchComplete"], true);

    let mut repaired: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    repaired["chapters"][0]["applicability"][0]["effectiveScope"] = json!("Repaired");
    let ordinary_map_path = noncanonical_absolute_path(&map_path);
    assert!(ordinary_map_path.is_absolute());

    focus_area_map::update(
        &fixture.state,
        &ordinary_map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&repaired).unwrap(),
            remove_chapter_ids: Vec::new(),
        },
        &clock,
    )
    .unwrap();
    let persisted: Value = serde_json::from_slice(&fs::read(&ordinary_map_path).unwrap()).unwrap();
    assert_eq!(
        persisted["chapters"][0]["applicability"][0]["effectiveScope"],
        "Repaired"
    );
}

#[test]
fn map_repair_rejects_verification_shard_without_attempts_record() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    assert!(
        PathBuf::from(prepared["batchManifestPath"].as_str().unwrap())
            .try_exists()
            .unwrap()
    );
    fs::remove_file(fixture.state.join("scope-verification-attempts.json")).unwrap();
    let original = fs::read(&map_path).unwrap();
    let mut repaired: Value = serde_json::from_slice(&original).unwrap();
    repaired["chapters"][0]["applicability"][0]["effectiveScope"] = json!("Repaired");

    let error = focus_area_map::update(
        &fixture.state,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&repaired).unwrap(),
            remove_chapter_ids: Vec::new(),
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains(
        "Verification attempts record is missing while a verification shard manifest exists"
    ));
    assert_eq!(fs::read(&map_path).unwrap(), original);
}

#[test]
fn map_repair_rejects_verification_attempts_from_another_generation() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    assert!(
        PathBuf::from(prepared["batchManifestPath"].as_str().unwrap())
            .try_exists()
            .unwrap()
    );
    let attempts_path = fixture.state.join("scope-verification-attempts.json");
    let mut attempts: Value = serde_json::from_slice(&fs::read(&attempts_path).unwrap()).unwrap();
    attempts["generationId"] = json!("generation-another");
    write_json(&attempts_path, &attempts);
    let original = fs::read(&map_path).unwrap();
    let mut repaired: Value = serde_json::from_slice(&original).unwrap();
    repaired["chapters"][0]["applicability"][0]["effectiveScope"] = json!("Repaired");

    let error = focus_area_map::update(
        &fixture.state,
        &map_path,
        MapOperation::Replace {
            bytes: serde_json::to_vec(&repaired).unwrap(),
            remove_chapter_ids: Vec::new(),
        },
        &clock,
    )
    .unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        error
            .to_string()
            .contains("Invalid verification attempts record")
    );
    assert_eq!(fs::read(&map_path).unwrap(), original);
}

#[test]
fn verification_replacement_rejects_live_finalizer_before_attempt_mutation() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let map_path = write_repairable_map(&fixture);
    record_map_observations(&fixture, &map_path, "clean", &clock);
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationFinalizer,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    let page = focus_area_leaf::validate_focus_area_leaf_batch(
        &fixture.state,
        &manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        NonZeroUsize::new(16).unwrap(),
        64 * 1024,
        &clock,
    )
    .unwrap();
    let item_id = page["items"][0]["itemId"].as_str().unwrap();
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        item_id,
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap();
    let attempts_path = fixture.state.join("scope-verification-attempts.json");
    let before = attempts_path
        .try_exists()
        .unwrap()
        .then(|| fs::read(&attempts_path).unwrap());
    let mut map: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    map["chapters"][0]["applicability"][0]["effectiveScope"] = json!("Repaired");
    write_json(&map_path, &map);

    let error = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("finalizer"));
    assert_eq!(
        attempts_path
            .try_exists()
            .unwrap()
            .then(|| fs::read(&attempts_path).unwrap()),
        before
    );
}

#[test]
fn verification_attempts_schema_v3_is_rejected_without_mutation() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(1);
    let map_path = fixture.state.join("focus-area-map.json");
    focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    let attempts_path = fixture.state.join("scope-verification-attempts.json");
    let mut attempts: Value = serde_json::from_slice(&fs::read(&attempts_path).unwrap()).unwrap();
    attempts["schemaVersion"] = json!(3);
    attempts.as_object_mut().unwrap().remove("rounds");
    let incompatible = serde_json::to_vec(&attempts).unwrap();
    fs::write(&attempts_path, &incompatible).unwrap();

    assert!(
        focus_area_leaf::prepare_verification_shards(
            &PrepareVerificationShardsOptions {
                preparation_state: &fixture.state,
                map_path: &map_path,
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                selection_path: None,
                after: None,
                limit: NonZeroUsize::new(16).unwrap(),
                max_bytes: 64 * 1024,
            },
            &clock,
        )
        .is_err()
    );
    assert_eq!(fs::read(attempts_path).unwrap(), incompatible);
}

/// The active identity must be the latest retained canonical round.
#[test]
fn verification_attempts_reject_non_latest_active_round() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(1);
    let map_path = fixture.state.join("focus-area-map.json");
    focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::new(16).unwrap(),
            max_bytes: 64 * 1024,
        },
        &clock,
    )
    .unwrap();
    let attempts_path = fixture.state.join("scope-verification-attempts.json");
    let mut attempts: Value = serde_json::from_slice(&fs::read(&attempts_path).unwrap()).unwrap();
    let mut next = attempts["rounds"][0].clone();
    next["roundId"] = json!("scope-verification-round-002");
    attempts["rounds"].as_array_mut().unwrap().push(next);
    attempts["activeRoundId"] = json!("scope-verification-round-001");
    let rejected = serde_json::to_vec(&attempts).unwrap();
    fs::write(&attempts_path, &rejected).unwrap();

    assert!(
        focus_area_leaf::prepare_verification_shards(
            &PrepareVerificationShardsOptions {
                preparation_state: &fixture.state,
                map_path: &map_path,
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                selection_path: None,
                after: None,
                limit: NonZeroUsize::new(16).unwrap(),
                max_bytes: 64 * 1024,
            },
            &clock,
        )
        .is_err()
    );
    assert_eq!(fs::read(attempts_path).unwrap(), rejected);
}

/// Historical round metadata must satisfy the same contract as the active round.
#[test]
fn verification_attempts_reject_malformed_historical_rounds() {
    for (field, malformed) in [
        ("roundId", json!("scope-verification-round-1")),
        ("mapSha256", json!("z".repeat(64))),
        ("selectionMode", json!("categories")),
        ("selectionSha256", json!("z".repeat(64))),
    ] {
        let fixture = Fixture::new();
        let clock = SystemClock::default();
        fixture.write_map(1);
        let map_path = fixture.state.join("focus-area-map.json");
        focus_area_leaf::prepare_verification_shards(
            &PrepareVerificationShardsOptions {
                preparation_state: &fixture.state,
                map_path: &map_path,
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                selection_path: None,
                after: None,
                limit: NonZeroUsize::new(16).unwrap(),
                max_bytes: 64 * 1024,
            },
            &clock,
        )
        .unwrap();
        let attempts_path = fixture.state.join("scope-verification-attempts.json");
        let mut attempts: Value =
            serde_json::from_slice(&fs::read(&attempts_path).unwrap()).unwrap();
        let mut latest = attempts["rounds"][0].clone();
        latest["roundId"] = json!("scope-verification-round-002");
        attempts["rounds"].as_array_mut().unwrap().push(latest);
        attempts["activeRoundId"] = json!("scope-verification-round-002");
        attempts["rounds"][0][field] = malformed;
        let rejected = serde_json::to_vec(&attempts).unwrap();
        fs::write(&attempts_path, &rejected).unwrap();

        assert!(
            focus_area_leaf::prepare_verification_shards(
                &PrepareVerificationShardsOptions {
                    preparation_state: &fixture.state,
                    map_path: &map_path,
                    skill_root: &fixture.skill,
                    executable: &fixture.executable,
                    selection_path: None,
                    after: None,
                    limit: NonZeroUsize::new(16).unwrap(),
                    max_bytes: 64 * 1024,
                },
                &clock,
            )
            .is_err(),
            "{field}"
        );
        assert_eq!(fs::read(attempts_path).unwrap(), rejected);
    }
}

#[test]
fn verification_replacement_rejects_overlap_before_activating_new_round() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(2);
    let map_path = fixture.state.join("focus-area-map.json");
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "scope-verification-shard-1",
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap();
    let attempts_path = fixture.state.join("scope-verification-attempts.json");
    let before: Value = serde_json::from_slice(&fs::read(&attempts_path).unwrap()).unwrap();
    let selection_path = fixture.state.join("overlapping-selection.json");
    write_json(
        &selection_path,
        &json!({
            "schemaVersion": 2,
            "mapSha256": bytes_hash(&fs::read(&map_path).unwrap()),
            "categoryIds": ["category-0"]
        }),
    );
    let error = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: Some(&selection_path),
        },
        &clock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("overlapping"));
    let after: Value = serde_json::from_slice(&fs::read(attempts_path).unwrap()).unwrap();
    assert_eq!(after, before);
}

#[test]
fn verification_replacement_waits_for_disjoint_batch_reconciliation() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(2);
    let map_path = fixture.state.join("focus-area-map.json");
    let map_sha256 = bytes_hash(&fs::read(&map_path).unwrap());
    let first_selection = fixture.state.join("first-disjoint-selection.json");
    write_json(
        &first_selection,
        &json!({
            "schemaVersion": 2,
            "mapSha256": map_sha256,
            "categoryIds": ["category-0"]
        }),
    );
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: Some(&first_selection),
        },
        &clock,
    )
    .unwrap();
    let manifest = PathBuf::from(prepared["batchManifestPath"].as_str().unwrap());
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &fixture.state,
        &manifest,
        "scope-verification-shard-1",
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap();
    let attempts_path = fixture.state.join("scope-verification-attempts.json");
    let before = fs::read(&attempts_path).unwrap();
    let second_selection = fixture.state.join("second-disjoint-selection.json");
    write_json(
        &second_selection,
        &json!({
            "schemaVersion": 2,
            "mapSha256": map_sha256,
            "categoryIds": ["category-1"]
        }),
    );

    let error = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: Some(&second_selection),
        },
        &clock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("drain and reconcile"));
    assert_eq!(fs::read(attempts_path).unwrap(), before);
}

#[test]
fn leaf_batch_validation_rejects_manifest_digest_mismatch() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let assignment = fixture.state.join("digest.assignment.json");
    write_json(
        &assignment,
        &serde_json::to_value(chapter_assignment(&fixture, "worker-1", "chapter-1")).unwrap(),
    );
    let paths = fixture.state.join("digest-paths.json");
    write_json(&paths, &json!([assignment]));
    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ChapterCategorization,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: Some(&paths),
            map_path: None,
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest = Path::new(prepared["batchManifestPath"].as_str().unwrap());

    let error = focus_area_leaf::validate_focus_area_leaf_batch_with_manifest_sha256(
        &fixture.state,
        manifest,
        &fixture.skill,
        &fixture.executable,
        Some("0000000000000000000000000000000000000000000000000000000000000000"),
        None,
        NonZeroUsize::new(16).unwrap(),
        64 * 1024,
        &clock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("expected digest"));
}

#[test]
fn verification_paging_rejects_cursor_from_replaced_round() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(3);
    let map_path = fixture.state.join("focus-area-map.json");
    let first_round = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::MIN,
            max_bytes: 4_096,
        },
        &clock,
    )
    .unwrap();
    let stale_cursor = first_round["nextAfter"].as_str().unwrap();
    let selection_path = fixture.state.join("targeted-selection.json");
    write_json(
        &selection_path,
        &json!({
            "schemaVersion": 2,
            "mapSha256": bytes_hash(&fs::read(&map_path).unwrap()),
            "categoryIds": ["category-2"]
        }),
    );

    focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: Some(&selection_path),
            after: None,
            limit: NonZeroUsize::MIN,
            max_bytes: 4_096,
        },
        &clock,
    )
    .unwrap();

    let error = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: Some(&selection_path),
            after: Some(stale_cursor),
            limit: NonZeroUsize::MIN,
            max_bytes: 4_096,
        },
        &clock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("different round"));
}

#[test]
fn verification_paging_rejects_cursor_from_a_previous_generation() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(3);
    let map_path = fixture.state.join("focus-area-map.json");
    let first_generation_page = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::MIN,
            max_bytes: 4_096,
        },
        &clock,
    )
    .unwrap();
    let stale_cursor = first_generation_page["nextAfter"].as_str().unwrap();
    let session = fixture
        .state
        .parent()
        .unwrap()
        .parent()
        .expect("generation state belongs to a session");
    let source_directory = PathBuf::from(
        snapshot_instruction_sources(
            &InstructionSourceOptions {
                session_state: session,
                skill_root: &fixture.skill,
                user_instructions_only: false,
                directory_list: None,
                base_directory: fixture.directory.path(),
                repository_sources: None,
            },
            &clock,
        )
        .unwrap()
        .source_directory,
    );
    let identity = {
        let _lock = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(session, &clock).unwrap();
        let identity =
            focus_area_generation::bind_restore_locked(session, &source_directory, None, &clock)
                .unwrap();
        focus_area_generation::record_confirmed_miss_locked(session, &identity, &clock).unwrap();
        identity
    };
    let second_generation = focus_area_generation::begin(session, &identity, &clock).unwrap();
    assert_ne!(second_generation.generation_id, fixture.generation_id);
    let second_state = PathBuf::from(second_generation.session_state);
    fs::copy(&map_path, second_state.join("focus-area-map.json")).unwrap();
    fs::copy(
        fixture.state.join("focus-area-expansion-status.json"),
        second_state.join("focus-area-expansion-status.json"),
    )
    .unwrap();
    for root in ["instruction-set-source", "instruction-set-raw"] {
        fs::copy(
            fixture.state.join(root).join("guide.md"),
            second_state.join(root).join("guide.md"),
        )
        .unwrap();
        fs::copy(
            fixture.state.join(root).join("skill/focus-areas.md"),
            second_state.join(root).join("skill/focus-areas.md"),
        )
        .unwrap();
    }
    focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &second_state,
            map_path: &second_state.join("focus-area-map.json"),
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: None,
            limit: NonZeroUsize::MIN,
            max_bytes: 4_096,
        },
        &clock,
    )
    .unwrap();

    let error = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &second_state,
            map_path: &second_state.join("focus-area-map.json"),
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            selection_path: None,
            after: Some(stale_cursor),
            limit: NonZeroUsize::MIN,
            max_bytes: 4_096,
        },
        &clock,
    )
    .unwrap_err();

    assert!(error.to_string().contains("different generation"));
}

#[test]
fn leaf_stages_reject_unmanaged_generation_directories() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(1);
    let unmanaged = fixture.directory.path().join("generation-copy");
    fs::create_dir_all(unmanaged.join("instruction-set-source")).unwrap();
    fs::create_dir_all(unmanaged.join("instruction-set-raw")).unwrap();
    fs::copy(
        fixture.state.join("instruction-source-snapshot.json"),
        unmanaged.join("instruction-source-snapshot.json"),
    )
    .unwrap();
    fs::copy(
        fixture.state.join("instruction-set-source/guide.md"),
        unmanaged.join("instruction-set-source/guide.md"),
    )
    .unwrap();
    fs::copy(
        fixture.state.join("instruction-set-raw/guide.md"),
        unmanaged.join("instruction-set-raw/guide.md"),
    )
    .unwrap();
    fs::copy(
        fixture.state.join("focus-area-expansion-status.json"),
        unmanaged.join("focus-area-expansion-status.json"),
    )
    .unwrap();
    fs::copy(
        fixture.state.join("focus-area-map.json"),
        unmanaged.join("focus-area-map.json"),
    )
    .unwrap();

    assert!(
        focus_area_leaf::prepare_reference_expansion(
            &PrepareReferenceExpansionOptions {
                preparation_state: &unmanaged,
                reference_id: "ref-1",
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                output_path: &unmanaged.join("reference-result.json"),
            },
            &clock,
        )
        .is_err()
    );
    assert!(
        focus_area_leaf::validate_chapter_categorization(
            &unmanaged,
            &unmanaged.join("chapter.assignment.json"),
            &fixture.skill,
            &fixture.executable,
            &clock,
        )
        .is_err()
    );
    assert!(
        focus_area_leaf::prepare_verification_shards(
            &PrepareVerificationShardsOptions {
                preparation_state: &unmanaged,
                map_path: &unmanaged.join("focus-area-map.json"),
                skill_root: &fixture.skill,
                executable: &fixture.executable,
                selection_path: None,
                after: None,
                limit: NonZeroUsize::MIN,
                max_bytes: 4_096,
            },
            &clock,
        )
        .is_err()
    );
    assert!(
        focus_area_leaf::prepare_verification_finalizer(
            &PrepareVerificationFinalizerOptions {
                preparation_state: &unmanaged,
                map_path: &unmanaged.join("focus-area-map.json"),
                skill_root: &fixture.skill,
                executable: &fixture.executable,
            },
            &clock,
        )
        .is_err()
    );
}

#[test]
fn finalizer_rejects_unresolved_chapters() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let expansion_path = fixture.state.join("focus-area-expansion-status.json");
    let mut expansion: Value = serde_json::from_slice(&fs::read(&expansion_path).unwrap()).unwrap();
    expansion["state"] = json!("Complete");
    expansion["references"][0]["state"] = json!("Complete");
    expansion["references"][0]["outputs"] = json!(["guide.md"]);
    fs::write(&expansion_path, serde_json::to_vec(&expansion).unwrap()).unwrap();
    let map_path = fixture.state.join("focus-area-map.json");
    fs::write(
        &map_path,
        serde_json::to_vec(&json!({
            "schemaVersion":3,
            "categories": [{"id": "category", "title": "Category"}],
            "chapters": [{
                "id": "chapter",
                "categoryId": "category",
                "content": span(1, 3),
                "sources": [span(1, 3)],
                "applicability": [{
                    "effectiveScope": "whole document",
                    "declarations": [],
                    "origins": [],
                    "uncertainties": []
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let map_sha256 = bytes_hash(&fs::read(&map_path).unwrap());
    fs::write(
        fixture.state.join("scope-verification.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "generationId": fixture.generation_id,
            "mapPath": map_path,
            "mapSha256": map_sha256,
            "outputsSha256": null,
            "verdict": "inProgress",
            "omissions": [],
            "summary": null,
            "emptyMapConfirmed": false,
            "chapters": []
        }))
        .unwrap(),
    )
    .unwrap();
    focus_area_leaf::prepare_verification_finalizer(
        &PrepareVerificationFinalizerOptions {
            preparation_state: &fixture.state,
            map_path: &map_path,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
        },
        &clock,
    )
    .unwrap_err();
    assert!(
        !fixture
            .state
            .join("leaf-assignments/scope-verification-finalizer.assignment.json")
            .exists()
    );
}

#[test]
fn finalizer_allocates_immutable_numbered_attempt_paths() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    fixture.write_map(0);
    let map_path = fixture.state.join("focus-area-map.json");
    complete_empty_verification(&fixture.state, &fixture.generation_id, &map_path, &clock);
    let options = PrepareVerificationFinalizerOptions {
        preparation_state: &fixture.state,
        map_path: &map_path,
        skill_root: &fixture.skill,
        executable: &fixture.executable,
    };

    let first = focus_area_leaf::prepare_verification_finalizer(&options, &clock).unwrap();
    let first_assignment = PathBuf::from(first["assignmentPath"].as_str().unwrap());
    let first_draft = PathBuf::from(first["draftInputPath"].as_str().unwrap());
    let first_assignment_bytes = fs::read(&first_assignment).unwrap();
    let first_draft_bytes = b"first finalizer draft";
    fs::write(&first_draft, first_draft_bytes).unwrap();

    let second = focus_area_leaf::prepare_verification_finalizer(&options, &clock).unwrap();

    assert_eq!(
        first["attemptName"],
        "scope-verification-finalizer-attempt-001"
    );
    assert_eq!(
        second["attemptName"],
        "scope-verification-finalizer-attempt-002"
    );
    assert_ne!(first["assignmentPath"], second["assignmentPath"]);
    assert_ne!(first["draftInputPath"], second["draftInputPath"]);
    assert_eq!(fs::read(first_assignment).unwrap(), first_assignment_bytes);
    assert_eq!(fs::read(first_draft).unwrap(), first_draft_bytes);
}

#[test]
fn active_generation_supports_all_focus_area_leaf_stages() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let session = fixture.directory.path().join("stage-managed-session");
    let snapshot = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &fixture.skill,
            user_instructions_only: false,
            directory_list: None,
            base_directory: fixture.directory.path(),
            repository_sources: None,
        },
        &clock,
    )
    .unwrap();
    let identity = {
        let _lock = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        let identity = focus_area_generation::bind_restore_locked(
            &session,
            Path::new(&snapshot.source_directory),
            None,
            &clock,
        )
        .unwrap();
        focus_area_generation::record_confirmed_miss_locked(&session, &identity, &clock).unwrap();
        identity
    };
    let generation = focus_area_generation::begin(&session, &identity, &clock).unwrap();
    let state = PathBuf::from(generation.session_state);
    fs::write(
        state.join("focus-area-expansion-status.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "state": "Unknown",
            "references": [{
                "id": "ref-1",
                "uri": "file:///skill/focus-areas.md",
                "referrers": [{
                    "parentId": null,
                    "source": {
                        "root": "instruction-set-source",
                        "path": "skill/focus-areas.md",
                        "startLine": 1,
                        "endLine": 1
                    },
                    "scope": "whole document",
                    "declarations": []
                }],
                "state": "Pending",
                "outputs": [],
                "error": null
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    focus_area_leaf::prepare_reference_expansion(
        &PrepareReferenceExpansionOptions {
            preparation_state: &state,
            reference_id: "ref-1",
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            output_path: &state.join("reference-result.json"),
        },
        &clock,
    )
    .unwrap();

    let assignment_path = state.join("chapter.assignment.json");
    let chapter = ChapterCategorizationAssignment {
        schema_version: 2,
        skill_root: fixture.skill.to_string_lossy().into_owned(),
        executable: fixture.executable.to_string_lossy().into_owned(),
        error_recovery_path: fixture
            .skill
            .join("error-recovery.md")
            .to_string_lossy()
            .into_owned(),
        generation_id: generation.generation_id.clone(),
        preparation_state: state.to_string_lossy().into_owned(),
        worker_id: "worker-1".to_owned(),
        output_part_path: state
            .join("focus-area-parts/part.json")
            .to_string_lossy()
            .into_owned(),
        source_snapshot_path: state
            .join("instruction-source-snapshot.json")
            .to_string_lossy()
            .into_owned(),
        expansion_manifest_path: state
            .join("focus-area-expansion-status.json")
            .to_string_lossy()
            .into_owned(),
        format_guide_path: fixture
            .skill
            .join("focus-area-format.md")
            .to_string_lossy()
            .into_owned(),
        map_schema_path: fixture
            .skill
            .join("schemas/focus-area-map.schema.json")
            .to_string_lossy()
            .into_owned(),
        validate_map_recipe_path: fixture
            .skill
            .join("pwsh-calls/validate-focus-area-map.md")
            .to_string_lossy()
            .into_owned(),
        chapters: vec![chapter_spec(
            "chapter-1",
            "skill/focus-areas.md",
            1,
            1,
            &["ref-1"],
        )],
    };
    fs::write(&assignment_path, serde_json::to_vec(&chapter).unwrap()).unwrap();
    focus_area_leaf::validate_chapter_categorization(
        &state,
        &assignment_path,
        &fixture.skill,
        &fixture.executable,
        &clock,
    )
    .unwrap();

    for root in ["instruction-set-source", "instruction-set-raw"] {
        for relative in ["guide.md", "skill/focus-areas.md"] {
            let path = state.join(root).join(relative);
            if path.exists() {
                fs::write(path, "").unwrap();
            }
        }
    }
    write_json(
        &state.join("focus-area-expansion-status.json"),
        &json!({"schemaVersion":2,"state":"Complete","references":[]}),
    );
    fs::write(
        state.join("focus-area-map.json"),
        serde_json::to_vec(&json!({
            "schemaVersion":3,
            "categories": [],
            "chapters": []
        }))
        .unwrap(),
    )
    .unwrap();
    let map_path = state.join("focus-area-map.json");
    let shard = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let shard_manifest = Path::new(shard["batchManifestPath"].as_str().unwrap());
    let shard_item = focus_area_leaf::validate_focus_area_leaf_batch(
        &state,
        shard_manifest,
        &fixture.skill,
        &fixture.executable,
        None,
        NonZeroUsize::MIN,
        16 * 1024,
        &clock,
    )
    .unwrap();
    let item_id = shard_item["items"][0]["itemId"].as_str().unwrap();
    let intent = focus_area_leaf::record_focus_area_leaf_dispatch(
        &state,
        shard_manifest,
        item_id,
        "intent",
        None,
        None,
        None,
        &clock,
    )
    .unwrap();
    let token = intent["attemptToken"].as_str().unwrap();
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &state,
        shard_manifest,
        item_id,
        "acknowledge",
        Some(token),
        Some("agent-1"),
        None,
        &clock,
    )
    .unwrap();
    focus_area_leaf::record_focus_area_leaf_dispatch(
        &state,
        shard_manifest,
        item_id,
        "resolve",
        Some(token),
        Some("agent-1"),
        Some("completed"),
        &clock,
    )
    .unwrap();
    complete_empty_verification(&state, &generation.generation_id, &map_path, &clock);
    focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationFinalizer,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn verification_batch_collects_long_path_round_across_byte_limited_pages() {
    let fixture = Fixture::new_with_long_paths();
    let clock = SystemClock::default();
    fixture.write_map(16);
    let map_path = fixture.state.join("focus-area-map.json");

    let prepared = focus_area_leaf::prepare_focus_area_leaf_batch(
        &PrepareFocusAreaLeafBatchOptions {
            preparation_state: &fixture.state,
            stage: FocusAreaLeafBatchStage::ScopeVerificationShard,
            skill_root: &fixture.skill,
            executable: &fixture.executable,
            assignment_paths_file: None,
            map_path: Some(&map_path),
            selection_path: None,
        },
        &clock,
    )
    .unwrap();
    let manifest: Value =
        serde_json::from_slice(&fs::read(prepared["batchManifestPath"].as_str().unwrap()).unwrap())
            .unwrap();

    assert_eq!(manifest["items"].as_array().unwrap().len(), 16);
}

fn learning_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let directory = Builder::new().prefix("ss-ai-learning-").tempdir().unwrap();
    let session = directory.path().join("session");
    let repository = directory.path().join("repository");
    let skill = directory.path().join("skill");
    fs::create_dir_all(&skill).unwrap();
    fs::create_dir_all(repository.join(".git")).unwrap();
    fs::write(skill.join("focus-areas.md"), b"fixture\n").unwrap();
    fs::write(
        repository.join("AGENTS.md"),
        "Keep review findings actionable.\n",
    )
    .unwrap();
    let snapshot = snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &skill,
            user_instructions_only: true,
            directory_list: Some(repository.to_str().unwrap()),
            base_directory: directory.path(),
            repository_sources: None,
        },
        &SystemClock::default(),
    )
    .unwrap();
    let snapshot_path = session.join("instruction-source-snapshot.json");
    let proposals = LearningProposals {
        schema_version: 1,
        session_state: session.to_string_lossy().into_owned(),
        source_snapshot_path: snapshot_path.to_string_lossy().into_owned(),
        snapshot_identity: snapshot.snapshot_identity,
        reviewed_repository_path: Some(repository.to_string_lossy().into_owned()),
        skill_repository_path: None,
        proposals: vec![LearningProposal {
            proposal_id: "proposal-1".to_owned(),
            target_repository: Some(repository.to_string_lossy().into_owned()),
            target_file_path: repository.join("AGENTS.md").to_string_lossy().into_owned(),
            source_kind: LearningSourceKind::UserInstructions,
            causal_rationale: "The review found repeated ambiguity in actionable guidance."
                .to_owned(),
            minimal_edit: "State the expected assertion precisely.".to_owned(),
        }],
    };
    let proposals_path = session.join("learning-proposals.json");
    fs::write(&proposals_path, serde_json::to_vec(&proposals).unwrap()).unwrap();
    (directory, proposals_path, repository)
}

#[test]
fn learning_plan_binds_exact_proposal_and_rejects_tamper_and_escape() {
    let (_directory, proposals_path, repository) = learning_fixture();
    let clock = SystemClock::default();
    let validated = learning::validate_learning_proposals(&proposals_path, &clock).unwrap();
    let plan_path = proposals_path
        .parent()
        .unwrap()
        .join("approved-learning-plan.json");
    let proposal = &validated.proposals.proposals[0];
    let plan = ApprovedLearningPlan {
        schema_version: 1,
        proposals_path: proposals_path.to_string_lossy().into_owned(),
        proposals_sha256: validated.proposals_sha256,
        approved: vec![ApprovedLearningChange {
            proposal_id: proposal.proposal_id.clone(),
            proposal_sha256: validated.proposal_sha256[0].1.clone(),
            target_repository: repository.to_string_lossy().into_owned(),
            target_file_path: repository.join("AGENTS.md").to_string_lossy().into_owned(),
            approved_edit: proposal.minimal_edit.clone(),
            user_adjusted: false,
            user_adjustment_summary: None,
        }],
    };
    fs::write(&plan_path, serde_json::to_vec(&plan).unwrap()).unwrap();
    assert!(learning::validate_learning_plan(&plan_path, &clock).is_ok());

    let mut tampered = plan.clone();
    tampered.approved[0].proposal_sha256 = "00".repeat(32);
    fs::write(&plan_path, serde_json::to_vec(&tampered).unwrap()).unwrap();
    assert!(learning::validate_learning_plan(&plan_path, &clock).is_err());

    let mut unauthorized = plan.clone();
    let unauthorized_repository = repository.parent().unwrap().join("unauthorized");
    fs::create_dir_all(unauthorized_repository.join(".git")).unwrap();
    fs::write(unauthorized_repository.join("AGENTS.md"), "Unrelated.\n").unwrap();
    unauthorized.approved[0].target_repository =
        unauthorized_repository.to_string_lossy().into_owned();
    unauthorized.approved[0].target_file_path = unauthorized_repository
        .join("AGENTS.md")
        .to_string_lossy()
        .into_owned();
    unauthorized.approved[0].user_adjusted = true;
    unauthorized.approved[0].user_adjustment_summary =
        Some("User substituted an unauthorized repository.".to_owned());
    fs::write(&plan_path, serde_json::to_vec(&unauthorized).unwrap()).unwrap();
    assert!(learning::validate_learning_plan(&plan_path, &clock).is_err());

    let mut escape = plan;
    escape.approved[0].target_file_path = repository
        .parent()
        .unwrap()
        .join("outside.md")
        .to_string_lossy()
        .into_owned();
    escape.approved[0].user_adjusted = true;
    escape.approved[0].user_adjustment_summary = Some("User selected another file.".to_owned());
    fs::write(&plan_path, serde_json::to_vec(&escape).unwrap()).unwrap();
    assert!(learning::validate_learning_plan(&plan_path, &clock).is_err());
}

#[test]
fn build_learning_plan_materializes_verbatim_and_adjusted_selections() {
    let (_directory, proposals_path, _repository) = learning_fixture();
    let clock = SystemClock::default();
    let plan_path = proposals_path
        .parent()
        .unwrap()
        .join("built-approved-learning-plan.json");
    let proposal_id = "proposal-1".to_owned();
    let receipt = learning::build_approved_learning_plan(
        &BuildLearningPlanOptions {
            proposals_path: &proposals_path,
            output_path: &plan_path,
            proposal_ids: std::slice::from_ref(&proposal_id),
            adjustments_path: None,
            replace: false,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(receipt["approvedCount"], 1);
    assert_eq!(
        learning::validate_learning_plan(&plan_path, &clock).unwrap()["valid"],
        true
    );

    let error = learning::build_approved_learning_plan(
        &BuildLearningPlanOptions {
            proposals_path: &proposals_path,
            output_path: &plan_path,
            proposal_ids: std::slice::from_ref(&proposal_id),
            adjustments_path: None,
            replace: false,
        },
        &clock,
    )
    .unwrap_err();
    assert!(error.to_string().contains("already exists"));
}

#[test]
fn learning_documents_reject_duplicate_json_properties() {
    let (_directory, proposals_path, repository) = learning_fixture();
    let clock = SystemClock::default();
    let proposals_bytes = fs::read(&proposals_path).unwrap();
    let proposals_text = String::from_utf8(proposals_bytes.clone()).unwrap();
    let duplicate_minimal_edit = proposals_text.replacen(
        "\"minimalEdit\":",
        "\"minimalEdit\":\"duplicate\",\"minimalEdit\":",
        1,
    );
    fs::write(&proposals_path, duplicate_minimal_edit).unwrap();
    assert!(
        learning::validate_learning_proposals(&proposals_path, &clock)
            .unwrap_err()
            .to_string()
            .contains("Duplicate or ambiguous JSON property")
    );

    fs::write(&proposals_path, proposals_bytes).unwrap();
    let validated = learning::validate_learning_proposals(&proposals_path, &clock).unwrap();
    let proposal = &validated.proposals.proposals[0];
    let plan = ApprovedLearningPlan {
        schema_version: 1,
        proposals_path: proposals_path.to_string_lossy().into_owned(),
        proposals_sha256: validated.proposals_sha256,
        approved: vec![ApprovedLearningChange {
            proposal_id: proposal.proposal_id.clone(),
            proposal_sha256: validated.proposal_sha256[0].1.clone(),
            target_repository: repository.to_string_lossy().into_owned(),
            target_file_path: repository.join("AGENTS.md").to_string_lossy().into_owned(),
            approved_edit: proposal.minimal_edit.clone(),
            user_adjusted: false,
            user_adjustment_summary: None,
        }],
    };
    let plan_text = serde_json::to_string(&plan).unwrap();
    let duplicate_target = plan_text.replacen(
        "\"targetRepository\":",
        "\"targetRepository\":\"duplicate\",\"targetRepository\":",
        1,
    );
    let plan_path = proposals_path
        .parent()
        .unwrap()
        .join("duplicate-approved-learning-plan.json");
    fs::write(&plan_path, duplicate_target).unwrap();
    assert!(
        learning::validate_learning_plan(&plan_path, &clock)
            .unwrap_err()
            .to_string()
            .contains("Duplicate or ambiguous JSON property")
    );
}

#[test]
fn learning_contracts_reject_unknown_fields_and_unflagged_edit_drift() {
    let (_directory, proposals_path, repository) = learning_fixture();
    let clock = SystemClock::default();
    let validated = learning::validate_learning_proposals(&proposals_path, &clock).unwrap();
    let proposal = &validated.proposals.proposals[0];
    let plan_path = proposals_path
        .parent()
        .unwrap()
        .join("approved-learning-plan.json");
    let mut plan = ApprovedLearningPlan {
        schema_version: 1,
        proposals_path: proposals_path.to_string_lossy().into_owned(),
        proposals_sha256: validated.proposals_sha256,
        approved: vec![ApprovedLearningChange {
            proposal_id: proposal.proposal_id.clone(),
            proposal_sha256: validated.proposal_sha256[0].1.clone(),
            target_repository: repository.to_string_lossy().into_owned(),
            target_file_path: proposal.target_file_path.clone(),
            approved_edit: "A different edit.".to_owned(),
            user_adjusted: false,
            user_adjustment_summary: None,
        }],
    };
    fs::write(&plan_path, serde_json::to_vec(&plan).unwrap()).unwrap();
    assert!(learning::validate_learning_plan(&plan_path, &clock).is_err());

    plan.approved[0].approved_edit = proposal.minimal_edit.clone();
    let mut with_unknown = serde_json::to_value(&plan).unwrap();
    with_unknown["unexpected"] = json!(true);
    fs::write(&plan_path, serde_json::to_vec(&with_unknown).unwrap()).unwrap();
    assert!(learning::validate_learning_plan(&plan_path, &clock).is_err());
}

#[test]
fn skill_learning_rejects_a_target_outside_the_declared_repository() {
    let (directory, proposals_path, repository) = learning_fixture();
    let clock = SystemClock::default();
    let mut proposals: Value = serde_json::from_slice(&fs::read(&proposals_path).unwrap()).unwrap();
    proposals["proposals"][0]["sourceKind"] = json!("skill");
    fs::write(&proposals_path, serde_json::to_vec(&proposals).unwrap()).unwrap();
    let missing_root = learning::validate_learning_proposals(&proposals_path, &clock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&missing_root),
        ss_ai_runtime::ErrorKind::InvalidInput
    );

    proposals["skillRepositoryPath"] = json!(repository);
    fs::write(&proposals_path, serde_json::to_vec(&proposals).unwrap()).unwrap();
    let validated = learning::validate_learning_proposals(&proposals_path, &clock).unwrap();
    let other_repository = directory.path().join("other-repository");
    fs::create_dir_all(other_repository.join(".git")).unwrap();
    fs::write(other_repository.join("AGENTS.md"), "Unrelated.\n").unwrap();
    let proposal = &validated.proposals.proposals[0];
    let plan_path = proposals_path
        .parent()
        .unwrap()
        .join("approved-learning-plan.json");
    let plan = ApprovedLearningPlan {
        schema_version: 1,
        proposals_path: proposals_path.to_string_lossy().into_owned(),
        proposals_sha256: validated.proposals_sha256,
        approved: vec![ApprovedLearningChange {
            proposal_id: proposal.proposal_id.clone(),
            proposal_sha256: validated.proposal_sha256[0].1.clone(),
            target_repository: other_repository.to_string_lossy().into_owned(),
            target_file_path: other_repository
                .join("AGENTS.md")
                .to_string_lossy()
                .into_owned(),
            approved_edit: proposal.minimal_edit.clone(),
            user_adjusted: true,
            user_adjustment_summary: Some(
                "The user selected another repository for the approved edit.".to_owned(),
            ),
        }],
    };
    fs::write(&plan_path, serde_json::to_vec(&plan).unwrap()).unwrap();

    let error = learning::validate_learning_plan(&plan_path, &clock).unwrap_err();
    assert_eq!(
        ss_ai_runtime::classification(&error),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(error.to_string().contains("not authorized by its source"));
}
