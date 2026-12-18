//! Exercises local workflow commands through the installed executable boundary.
#![allow(
    clippy::indexing_slicing,
    reason = "The CLI fixtures inspect fixed JSON responses from controlled commands"
)]

use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use ss_ai_review_workflow::{
    classification_shards,
    dispatch_ledger::{self, ClaimItem, DispatchBinding, DispatchPool, DispatchState},
    focus_area_expansion, focus_area_generation, focus_area_map, focus_area_verify,
    focus_cache::{self, CacheOptions, CacheResult},
    instruction_sources::{self, InstructionSourceOptions},
    review_filter, review_work, source_checkout, worker_input,
};
use ss_ai_runtime::{
    DEFAULT_OUTPUT_BUDGET_BYTES, LockMode, NativeProcess, ResourceLock, SystemClock,
};
use tempfile::{Builder, TempDir};

/// Keeps review initialization fixtures in an OS-managed temporary directory.
struct ReviewFixture(TempDir);

fn bind_filter_assignment(manifest_path: &Path, assignment: &Value) {
    dispatch_ledger::bind(
        DispatchPool::FilterGroups,
        manifest_path,
        assignment["claimBatchId"].as_str().unwrap(),
        assignment["receiptSha256"].as_str().unwrap(),
        &[DispatchBinding {
            attempt_key: assignment["attemptName"].as_str().unwrap().to_owned(),
            agent_id: format!("agent-{}", assignment["attemptName"].as_str().unwrap()),
            runtime_name: Some(assignment["attemptName"].as_str().unwrap().to_owned()),
        }],
        None,
        &SystemClock::default(),
    )
    .unwrap();
}

fn resolve_filter_assignment(manifest_path: &Path, assignment: &Value) {
    dispatch_ledger::resolve(
        DispatchPool::FilterGroups,
        manifest_path,
        assignment["attemptName"].as_str().unwrap(),
        DispatchState::Completed,
        Some(&format!(
            "agent-{}",
            assignment["attemptName"].as_str().unwrap()
        )),
        &SystemClock::default(),
    )
    .unwrap();
}

#[test]
fn dispatch_cli_primitives_round_trip_bound_attempt() {
    let directory = TempDir::new().unwrap();
    let manifest = directory.path().join("manifest.json");
    fs::write(&manifest, br#"{"schemaVersion":4,"kind":"reviewers"}"#).unwrap();
    dispatch_ledger::initialize(
        DispatchPool::Reviewers,
        &manifest,
        None,
        None,
        &SystemClock::default(),
    )
    .unwrap();
    let item = ClaimItem {
        attempt_key: "review-001-attempt-001".to_owned(),
        work_item_key: "review-001".to_owned(),
        assignment_path: manifest
            .parent()
            .unwrap()
            .join("assignment.json")
            .to_string_lossy()
            .into_owned(),
    };
    let batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        std::slice::from_ref(&item),
        &[],
        Some(1),
        &SystemClock::default(),
    )
    .unwrap();
    let bindings = directory.path().join("bindings.json");
    fs::write(
        &bindings,
        serde_json::to_vec(&json!({"bindings":[{
            "attemptKey": item.attempt_key,
            "agentId": "agent-001",
            "runtimeName": "review-001-attempt-001"
        }]}))
        .unwrap(),
    )
    .unwrap();
    let bound = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "bind-dispatch", "--pool", "reviewers"])
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--batch-id")
        .arg(&batch.claim_batch_id)
        .arg("--receipt-sha256")
        .arg(&batch.receipt_sha256)
        .arg("--bindings-path")
        .arg(&bindings)
        .output()
        .unwrap();
    assert!(
        bound.status.success(),
        "{}",
        String::from_utf8_lossy(&bound.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&bound.stdout).unwrap()["boundCount"],
        1
    );

    let resolved = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "resolve-dispatch", "--pool", "reviewers"])
        .arg("--manifest-path")
        .arg(&manifest)
        .args([
            "--attempt-key",
            "review-001-attempt-001",
            "--outcome",
            "completed",
            "--agent-id",
            "agent-001",
        ])
        .output()
        .unwrap();
    assert!(resolved.status.success());
    let validation = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "validate-dispatch-ledger",
            "--pool",
            "reviewers",
        ])
        .arg("--manifest-path")
        .arg(&manifest)
        .output()
        .unwrap();
    assert!(validation.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&validation.stdout).unwrap()["occupiedSlots"],
        0
    );
    let ledger = dispatch_ledger::open_reconciled(
        DispatchPool::Reviewers,
        &manifest,
        &[],
        &SystemClock::default(),
    )
    .unwrap();
    assert_eq!(ledger.attempts[0].state, DispatchState::Completed);
}

impl ReviewFixture {
    fn new() -> Self {
        let directory = Builder::new().prefix("review-init-cli-").tempdir().unwrap();
        prepare_test_source(directory.path());
        Self(directory)
    }
}

fn prepare_test_source(session: &Path) {
    source_checkout::prepare_source(
        &source_checkout::PrepareSourceOptions {
            worktree_root_override: None,
            session_state: session,
            kind: source_checkout::SourceCheckoutKind::DirectorySnapshot,
            origin_repository_root: None,
            source_root: Some(session),
            pinned_commit: None,
            head_commit: None,
            diff_capture_path: None,
            reuse_existing: false,
            refresh: false,
        },
        &NativeProcess::new(session),
        &SystemClock::default(),
    )
    .unwrap();
}

/// Binds a snapshot and writes the v2 record consumed by generation creation.
fn bind_snapshot(session: &Path, clock: &SystemClock) -> String {
    fs::create_dir_all(session.join("is/aaaaaaaa")).unwrap();
    focus_area_generation::bind_snapshot_locked(
        session,
        "aaaaaaaa",
        "is/aaaaaaaa",
        &[],
        None,
        clock,
        |identity| {
            Ok(serde_json::to_vec(&json!({
                "schemaVersion": 2,
                "snapshotIdentity": identity,
                "revisionId": "aaaaaaaa",
                "sourceRelativeDir": "is/aaaaaaaa",
                "sourceDirectory": fs::canonicalize(session.join("is/aaaaaaaa")).unwrap(),
                "mode": "UserInstructionsOnly",
                "roots": [],
                "externalFileCount": 0,
                "repositoryFileCount": 0
            }))?)
        },
    )
    .unwrap()
}

/// Preserves self-review rendering, including empty and policy-sensitive findings.
#[test]
#[cfg_attr(miri, ignore = "requires the native executable")]
fn self_review_renders_local_findings_and_preserves_policy_warnings() {
    for empty in [false, true] {
        let workspace = Builder::new().prefix("self-review-cli-").tempdir().unwrap();
        let finding = |id: &str, title: &str| {
            json!({
                "schemaVersion": 1,
                "id": id,
                "origin": "reviewer",
                "sourceFindingIds": [],
                "title": title,
                "description": "A problem",
                "reasoning": "Reason",
                "consequence": "Impact",
                "recommendedAction": "Fix",
                "references": [],
                "impactedLocations": [{"path":"src/example.rs"}],
                "anchor": {"kind":"file","path":"src/example.rs"}
            })
        };
        let findings = if empty {
            json!([])
        } else {
            json!([
                finding("F1", "Review finding 雪"),
                finding("F2", "Second finding")
            ])
        };
        let artifact = workspace.path().join("findings.json");
        fs::write(
            &artifact,
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "kind": "consolidated",
                "findings": findings
            }))
            .unwrap(),
        )
        .unwrap();
        let decisions = workspace.path().join("audit-decisions.json");
        fs::write(
            &decisions,
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "decisions": if empty {
                    json!([])
                } else {
                    json!([
                        {"findingId":"F1","decision":"auto-approved","recordedUtc":"2024-05-06T09:10:11Z"},
                        {"findingId":"F2","decision":"needs-audit","recordedUtc":"2024-05-06T09:10:11Z"}
                    ])
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let output_directory = workspace.path().join("rendered");
        let combined = workspace.path().join("self-review-findings.md");
        let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .args(["workflow", "prepare-markdown"])
            .arg("--path")
            .arg(&artifact)
            .arg("--policy-decisions-path")
            .arg(&decisions)
            .arg("--output-directory")
            .arg(&output_directory)
            .args(["--destination", "tracker"])
            .arg("--combined-path")
            .arg(&combined)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            Path::new(receipt["combinedPath"].as_str().unwrap()),
            combined
        );
        let rendered = fs::read_to_string(&combined).unwrap();
        let warning = "Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.";
        if empty {
            assert_eq!(receipt["findings"], json!([]));
            assert!(rendered.is_empty());
        } else {
            assert_eq!(receipt["findings"].as_array().unwrap().len(), 2);
            assert!(rendered.contains("Review finding 雪"));
            assert!(rendered.contains("Second finding"));
            let files = receipt["findings"].as_array().unwrap();
            let first = Path::new(files[0]["path"].as_str().unwrap());
            let second = Path::new(files[1]["path"].as_str().unwrap());
            assert!(!fs::read_to_string(first).unwrap().contains(warning));
            assert!(fs::read_to_string(second).unwrap().contains(warning));
            assert!(rendered.contains(warning));
        }
    }
}

/// Creates and publishes one complete generation for cache CLI scenarios.
fn prepare_published_focus_cache(
    session: &Path,
    input: &Path,
    skill: &Path,
    recipe: &Path,
    cache: &Path,
) -> CacheResult {
    fs::create_dir_all(session).unwrap();
    prepare_test_source(session);
    fs::create_dir_all(input.join("external/test")).unwrap();
    fs::write(input.join("external/test/rules.md"), "# Rule\nKeep it.\n").unwrap();
    fs::create_dir_all(session.join("is/aaaaaaaa/external/test")).unwrap();
    fs::copy(
        input.join("external/test/rules.md"),
        session.join("is/aaaaaaaa/external/test/rules.md"),
    )
    .unwrap();
    let clock = SystemClock::default();
    let snapshot_identity = {
        let _operation = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(session, &clock).unwrap();
        focus_area_generation::invalidate_snapshot_locked(session, &clock).unwrap();
        let root = instruction_sources::InstructionSourceRoot {
            path: input.join("external/test").display().to_string(),
            prefix: "external/test".to_owned(),
            file_count: 1,
        };
        focus_area_generation::bind_snapshot_locked(
            session,
            "aaaaaaaa",
            "is/aaaaaaaa",
            std::slice::from_ref(&root),
            None,
            &clock,
            |identity| {
                Ok(serde_json::to_vec(&json!({
                    "schemaVersion": 2,
                    "snapshotIdentity": identity,
                    "revisionId": "aaaaaaaa",
                    "sourceRelativeDir": "is/aaaaaaaa",
                    "sourceDirectory": fs::canonicalize(session.join("is/aaaaaaaa")).unwrap(),
                    "mode": "AllInstructions",
                    "roots": [root],
                    "externalFileCount": 1,
                    "repositoryFileCount": 0
                }))?)
            },
        )
        .unwrap()
    };
    let snapshot_source = session.join("is/aaaaaaaa");
    let options = CacheOptions {
        session,
        input_directory: &snapshot_source,
        skill_root: skill,
        recipe,
        cache_directory: cache,
        generator_profile: "test",
        freshness_days: 7,
    };
    let restored = focus_cache::restore(&options, false, &snapshot_identity, &clock).unwrap();
    assert_eq!(restored.status, "Miss");
    let generation = focus_area_generation::begin(
        session,
        restored.preparation_identity.as_deref().unwrap(),
        &clock,
    )
    .unwrap();
    let preparation = Path::new(&generation.session_state);
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Initialize,
        &clock,
    )
    .unwrap();
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Finalize,
        &clock,
    )
    .unwrap();
    let map = json!({
        "schemaVersion": 2,
        "categories": [{"id": "all", "title": "All"}],
        "chapters": [{
            "id": "rule",
            "categoryId": "all",
            "content": {
                "root": "instruction-set-raw",
                "path": "external/test/rules.md",
                "startLine": 1,
                "endLine": 2
            },
            "sources": [{
                "root": "instruction-set-source",
                "path": "external/test/rules.md",
                "startLine": 1,
                "endLine": 2
            }],
            "applicability": [{
                "effectiveScope": "No explicit restriction; interpret the guideline in context.",
                "declarations": [],
                "origins": [],
                "uncertainties": []
            }]
        }]
    });
    let map_path = preparation.join("focus-area-map.json");
    focus_area_map::update(
        preparation,
        &map_path,
        focus_area_map::MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &clock,
    )
    .unwrap();
    let assembled = focus_area_map::assemble(preparation, &map_path, &clock).unwrap();
    let inspection = focus_area_verify::inspect(
        preparation,
        focus_area_verify::InspectOptions {
            map_path: &map_path,
            mode: focus_area_verify::InspectMode::Chapters,
            category_id: None,
            chapter_id: None,
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
            include_text: false,
        },
        &clock,
    )
    .unwrap();
    focus_area_verify::update_verification(
        preparation,
        focus_area_verify::VerificationOperation::Record(
            serde_json::to_vec(&json!({
                "chapters": [{
                    "chapterId": "rule",
                    "observedDigest": inspection["chapters"][0]["chapterDigest"],
                    "verdict": "verified",
                    "defects": [],
                    "adjudication": null
                }],
                "verdict": "clean",
                "mapSha256": assembled["mapSha256"],
                "outputsSha256": assembled["outputsSha256"],
                "omissions": [],
                "summary": "Generated scope and provenance match the retained sources.",
                "emptyMapConfirmed": false
            }))
            .unwrap(),
        ),
        focus_area_verify::VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&generation.generation_id),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap();
    let publication = workflow_command()
        .args([
            "workflow",
            "publish-focus-area-generation",
            "--session-state",
        ])
        .arg(session)
        .output()
        .unwrap();
    assert!(publication.status.success());
    let publication: Value = serde_json::from_slice(&publication.stdout).unwrap();
    assert!(
        publication["revisionId"]
            .as_str()
            .unwrap()
            .starts_with("p-")
    );
    for field in [
        "focusAreaDirectory",
        "categoriesPath",
        "rawDirectory",
        "sourceDirectory",
    ] {
        assert!(
            Path::new(publication[field].as_str().unwrap()).exists(),
            "{field}"
        );
    }
    let stored = focus_cache::store(
        &options,
        restored.preparation_identity.as_deref().unwrap(),
        &clock,
    )
    .unwrap();
    assert_eq!(stored.status, "Stored");
    restored
}

/// Batch 2 CLI commands consume only file-backed typed inputs.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
#[expect(
    clippy::cognitive_complexity,
    reason = "This end-to-end CLI round trip deliberately exercises the complete Batch 2 handoff"
)]
fn batch2_learning_and_verification_commands_round_trip() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path().join("session");
    let skill = fixture.0.path().join("skill");
    let repository = fixture.0.path().join("repository");
    fs::create_dir_all(session.join("is/aaaaaaaa")).unwrap();
    fs::create_dir_all(skill.join("data-guides")).unwrap();
    fs::create_dir_all(skill.join("pwsh-calls")).unwrap();
    fs::create_dir_all(skill.join("schemas")).unwrap();
    fs::create_dir_all(repository.join(".git")).unwrap();
    fs::write(repository.join("AGENTS.md"), "Keep guidance precise.\n").unwrap();
    fs::write(session.join("is/aaaaaaaa/guide.md"), "# Guide\n").unwrap();
    for path in [
        "error-recovery.md",
        "workflow-data.md",
        "focus-area-format.md",
        "data-guides/focus-areas.md",
        "schemas/focus-area-map.schema.json",
        "pwsh-calls/update-focus-area-expansion.md",
        "pwsh-calls/validate-focus-area-map.md",
        "pwsh-calls/inspect-focus-area-map.md",
        "pwsh-calls/update-focus-area-verification.md",
    ] {
        fs::write(skill.join(path), "# Fixture\n").unwrap();
    }
    let clock = SystemClock::default();
    let identity = {
        let _operation = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        bind_snapshot(&session, &clock);
        let identity = focus_area_generation::bind_restore_locked(
            &session,
            &session.join("is/aaaaaaaa"),
            None,
            &clock,
        )
        .unwrap();
        focus_area_generation::record_confirmed_miss_locked(&session, &identity, &clock).unwrap();
        identity
    };
    let generation = focus_area_generation::begin(&session, &identity, &clock).unwrap();
    let preparation = PathBuf::from(&generation.session_state);
    let guide = (1..=16)
        .map(|line| format!("Rule {line}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    for root in ["instruction-set-source", "instruction-set-raw"] {
        fs::write(preparation.join(root).join("guide.md"), &guide).unwrap();
    }
    fs::write(
        preparation.join("focus-area-expansion-status.json"),
        br#"{"schemaVersion":2,"state":"Complete","references":[]}"#,
    )
    .unwrap();
    fs::create_dir_all(preparation.join("focus-area-parts")).unwrap();
    fs::write(
        preparation.join("focus-area-expansion-status.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "state": "Unknown",
            "references": []
        }))
        .unwrap(),
    )
    .unwrap();
    for root in ["instruction-set-source", "instruction-set-raw"] {
        fs::write(preparation.join(root).join("guide.md"), "# One\n# Two\n").unwrap();
    }
    let assignment_path = preparation.join("chapter.assignment.json");
    fs::write(
        &assignment_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "skillRoot": skill,
            "executable": env!("CARGO_BIN_EXE_ss-ai"),
            "errorRecoveryPath": skill.join("error-recovery.md"),
            "generationId": generation.generation_id,
            "preparationState": preparation,
            "workerId": "worker-1",
            "outputPartPath": preparation.join("focus-area-parts/part.json"),
            "sourceSnapshotPath": preparation.join("instruction-source-snapshot.json"),
            "expansionManifestPath": preparation.join("focus-area-expansion-status.json"),
            "formatGuidePath": skill.join("focus-area-format.md"),
            "mapSchemaPath": skill.join("schemas/focus-area-map.schema.json"),
            "validateMapRecipePath": skill.join("pwsh-calls/validate-focus-area-map.md"),
            "chapters": [{
                "chapterId": "chapter-0",
                "sourcePath": "guide.md",
                "startLine": 1,
                "endLine": 1,
                "contentSpan": {
                    "root": "instruction-set-raw",
                    "path": "guide.md",
                    "startLine": 1,
                    "endLine": 1
                },
                "canonicalSources": [{
                    "root": "instruction-set-source",
                    "path": "guide.md",
                    "startLine": 1,
                    "endLine": 1
                }],
                "requiresExplicitSourceMapping": false,
                "frontmatterSpan": null,
                "structuralPreambleSpan": null,
                "extractedApplyToGlobs": [],
                "necessaryPathScopeCandidate": null,
                "knownReferenceAlternatives": [],
                "expandedOnly": false
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let categorization_output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "validate-focus-area-leaf",
            "--stage",
            "chapter-categorization",
            "--session-state",
        ])
        .arg(&preparation)
        .arg("--assignment-path")
        .arg(&assignment_path)
        .arg("--skill-root")
        .arg(&skill)
        .output()
        .unwrap();
    assert!(
        categorization_output.status.success(),
        "{}",
        String::from_utf8_lossy(&categorization_output.stderr)
    );
    let categorization: Value = serde_json::from_slice(&categorization_output.stdout).unwrap();
    assert_eq!(categorization["chapterCount"], 1);
    let batch_paths = preparation.join("batch-assignment-paths.json");
    fs::write(
        &batch_paths,
        serde_json::to_vec(&vec![assignment_path.to_string_lossy()]).unwrap(),
    )
    .unwrap();
    let batch_output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "prepare-focus-area-leaf-batch",
            "--stage",
            "chapter-categorization",
            "--session-state",
        ])
        .arg(&preparation)
        .arg("--skill-root")
        .arg(&skill)
        .arg("--assignment-paths-file")
        .arg(&batch_paths)
        .output()
        .unwrap();
    assert!(
        batch_output.status.success(),
        "{}",
        String::from_utf8_lossy(&batch_output.stderr)
    );
    let batch: Value = serde_json::from_slice(&batch_output.stdout).unwrap();
    assert_eq!(batch["itemCount"], 1);
    let batch_manifest_path = batch["batchManifestPath"].as_str().unwrap();
    let validate_batch = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "validate-focus-area-leaf-batch",
            "--session-state",
        ])
        .arg(&preparation)
        .arg("--batch-manifest-path")
        .arg(batch_manifest_path)
        .arg("--skill-root")
        .arg(&skill)
        .arg("--expected-manifest-sha256")
        .arg(batch["batchManifestSha256"].as_str().unwrap())
        .arg("--limit")
        .arg("1")
        .output()
        .unwrap();
    assert!(
        validate_batch.status.success(),
        "{}",
        String::from_utf8_lossy(&validate_batch.stderr)
    );
    let ready: Value = serde_json::from_slice(&validate_batch.stdout).unwrap();
    assert_eq!(ready["valid"], true);
    assert_eq!(ready["items"].as_array().unwrap().len(), 1);
    assert_eq!(ready["manifestSha256"], batch["batchManifestSha256"]);
    assert_manifest_digest_mismatch(&preparation, &skill, batch_manifest_path);
    let intent = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "record-focus-area-leaf-dispatch",
            "--session-state",
        ])
        .arg(&preparation)
        .arg("--batch-manifest-path")
        .arg(batch_manifest_path)
        .args(["--item-id", "worker-1", "--operation", "intent"])
        .output()
        .unwrap();
    assert!(
        intent.status.success(),
        "{}",
        String::from_utf8_lossy(&intent.stderr)
    );
    let intent: Value = serde_json::from_slice(&intent.stdout).unwrap();
    let token = intent["attemptToken"].as_str().unwrap();
    let missing_token = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "record-focus-area-leaf-dispatch",
            "--session-state",
        ])
        .arg(&preparation)
        .arg("--batch-manifest-path")
        .arg(batch_manifest_path)
        .args([
            "--item-id",
            "worker-1",
            "--operation",
            "acknowledge",
            "--agent-id",
            "agent-cli",
        ])
        .output()
        .unwrap();
    assert!(!missing_token.status.success());
    let acknowledge = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "record-focus-area-leaf-dispatch",
            "--session-state",
        ])
        .arg(&preparation)
        .arg("--batch-manifest-path")
        .arg(batch_manifest_path)
        .args([
            "--item-id",
            "worker-1",
            "--operation",
            "acknowledge",
            "--dispatch-attempt-token",
            token,
            "--agent-id",
            "agent-cli",
        ])
        .output()
        .unwrap();
    assert!(
        acknowledge.status.success(),
        "{}",
        String::from_utf8_lossy(&acknowledge.stderr)
    );

    let category = |index: usize| {
        json!({
            "id": format!("category-{index}"),
            "title": format!("Category {index}")
        })
    };
    let span = |root: &str, index: usize| {
        json!({
            "root": root,
            "path": "guide.md",
            "startLine": index.saturating_add(1),
            "endLine": index.saturating_add(1)
        })
    };
    let chapter = |index: usize| {
        json!({
            "id": format!("chapter-{index}"),
            "categoryId": format!("category-{index}"),
            "content": span("instruction-set-raw", index),
            "sources": [span("instruction-set-source", index)],
            "applicability": [{
                "effectiveScope": "whole document",
                "declarations": [],
                "origins": [],
                "uncertainties": []
            }]
        })
    };
    let map_path = preparation.join("focus-area-map.json");
    fs::write(
        &map_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "categories": [category(0), category(1)],
            "chapters": [chapter(0), chapter(1)]
        }))
        .unwrap(),
    )
    .unwrap();
    let shard_output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "prepare-verification-shards", "--session-state"])
        .arg(&preparation)
        .arg("--map-path")
        .arg(&map_path)
        .arg("--skill-root")
        .arg(&skill)
        .output()
        .unwrap();
    assert!(
        shard_output.status.success(),
        "{}",
        String::from_utf8_lossy(&shard_output.stderr)
    );
    let shards: Value = serde_json::from_slice(&shard_output.stdout).unwrap();
    assert_eq!(shards["items"].as_array().unwrap().len(), 2);

    fs::write(
        preparation.join("focus-area-expansion-status.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "state": "Complete",
            "references": []
        }))
        .unwrap(),
    )
    .unwrap();
    fs::remove_dir_all(preparation.join("instruction-set-raw")).unwrap();
    fs::create_dir_all(preparation.join("instruction-set-raw")).unwrap();
    fs::write(
        &map_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "categories": [],
            "chapters": []
        }))
        .unwrap(),
    )
    .unwrap();
    focus_area_map::assemble(&preparation, &map_path, &SystemClock::default()).unwrap();
    let verification_options = focus_area_verify::VerificationOptions {
        map_path: &map_path,
        generation_id: Some(&generation.generation_id),
        after: None,
        limit: NonZeroUsize::MIN,
    };
    let verification_status = focus_area_verify::update_verification(
        &preparation,
        focus_area_verify::VerificationOperation::Status,
        verification_options,
        &SystemClock::default(),
    )
    .unwrap();
    focus_area_verify::update_verification(
        &preparation,
        focus_area_verify::VerificationOperation::Record(
            serde_json::to_vec(&json!({
                "chapters": [],
                "mapSha256": verification_status["mapSha256"],
                "outputsSha256": verification_status["outputsSha256"],
                "verdict": "clean",
                "omissions": [],
                "summary": "The intentionally empty map has been verified.",
                "emptyMapConfirmed": true
            }))
            .unwrap(),
        ),
        verification_options,
        &SystemClock::default(),
    )
    .unwrap();
    let finalizer_output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "prepare-verification-finalizer",
            "--session-state",
        ])
        .arg(&preparation)
        .arg("--map-path")
        .arg(&map_path)
        .arg("--skill-root")
        .arg(&skill)
        .output()
        .unwrap();
    assert!(
        finalizer_output.status.success(),
        "{}",
        String::from_utf8_lossy(&finalizer_output.stderr)
    );
    let finalizer: Value = serde_json::from_slice(&finalizer_output.stdout).unwrap();
    assert_eq!(
        finalizer["attemptName"],
        "scope-verification-finalizer-attempt-001"
    );

    let snapshot = instruction_sources::snapshot_instruction_sources(
        &InstructionSourceOptions {
            session_state: &session,
            skill_root: &skill,
            user_instructions_only: true,
            directory_list: repository.to_str(),
            base_directory: fixture.0.path(),
            repository_sources: None,
        },
        &clock,
    )
    .unwrap();
    let snapshot_path = session.join(instruction_sources::SNAPSHOT_RECORD_FILE);
    let proposals_path = session.join("learning-proposals.json");
    fs::write(
        &proposals_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "sessionState": session,
            "sourceSnapshotPath": snapshot_path,
            "snapshotIdentity": snapshot.snapshot_identity,
            "reviewedRepositoryPath": repository,
            "skillRepositoryPath": null,
            "proposals": [{
                "proposalId": "proposal-1",
                "targetRepository": repository,
                "targetFilePath": repository.join("AGENTS.md"),
                "sourceKind": "reviewedRepo",
                "causalRationale": "The review identified a missing repository rule.",
                "minimalEdit": "Record the rule."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let proposal_output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "validate-learning-proposals", "--path"])
        .arg(&proposals_path)
        .output()
        .unwrap();
    assert!(
        proposal_output.status.success(),
        "{}",
        String::from_utf8_lossy(&proposal_output.stderr)
    );
    let proposals: Value = serde_json::from_slice(&proposal_output.stdout).unwrap();
    assert_eq!(proposals["valid"], true);
    assert_eq!(proposals["proposalDigests"].as_array().unwrap().len(), 1);

    let large_proposals = (0..200)
        .map(|index| {
            json!({
                "proposalId": format!("proposal-{index:03}"),
                "targetRepository": repository,
                "targetFilePath": repository.join("AGENTS.md"),
                "sourceKind": "reviewedRepo",
                "causalRationale": format!("The review identified repository rule {index}."),
                "minimalEdit": format!("Record rule {index}.")
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        &proposals_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "sessionState": session,
            "sourceSnapshotPath": snapshot_path,
            "snapshotIdentity": snapshot.snapshot_identity,
            "reviewedRepositoryPath": repository,
            "skillRepositoryPath": null,
            "proposals": large_proposals
        }))
        .unwrap(),
    )
    .unwrap();
    let proposal_output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "validate-learning-proposals", "--path"])
        .arg(&proposals_path)
        .output()
        .unwrap();
    assert!(
        proposal_output.status.success(),
        "{}",
        String::from_utf8_lossy(&proposal_output.stderr)
    );
    assert!(proposal_output.stdout.len() <= DEFAULT_OUTPUT_BUDGET_BYTES);
    let descriptor: Value = serde_json::from_slice(&proposal_output.stdout).unwrap();
    assert_eq!(descriptor["delivery"], "file");
    let full: Value =
        serde_json::from_slice(&fs::read(descriptor["path"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(full["proposalDigests"].as_array().unwrap().len(), 200);
}

fn assert_manifest_digest_mismatch(preparation: &Path, skill: &Path, batch_manifest_path: &str) {
    let mismatch = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "validate-focus-area-leaf-batch",
            "--session-state",
        ])
        .arg(preparation)
        .arg("--batch-manifest-path")
        .arg(batch_manifest_path)
        .arg("--skill-root")
        .arg(skill)
        .arg("--expected-manifest-sha256")
        .arg("0000000000000000000000000000000000000000000000000000000000000000")
        .output()
        .unwrap();
    assert!(!mismatch.status.success());
    assert!(
        String::from_utf8_lossy(&mismatch.stderr).contains("expected digest"),
        "{}",
        String::from_utf8_lossy(&mismatch.stderr)
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn prepare_verification_shards_cli_spills_large_page() {
    let fixture = ReviewFixture::new();
    let mut session = fixture.0.path().to_owned();
    for index in 0..8 {
        // Long repeated path metadata makes the complete shard page exceed the
        // CLI delivery budget without exceeding either filesystem NAME_MAX.
        session.push(format!("{index:02}-{}", "p".repeat(64)));
    }
    fs::create_dir_all(session.join("is/aaaaaaaa")).unwrap();
    let clock = SystemClock::default();
    let identity = {
        let _operation = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        bind_snapshot(&session, &clock);
        let identity = focus_area_generation::bind_restore_locked(
            &session,
            &session.join("is/aaaaaaaa"),
            None,
            &clock,
        )
        .unwrap();
        focus_area_generation::record_confirmed_miss_locked(&session, &identity, &clock).unwrap();
        identity
    };
    let generation = focus_area_generation::begin(&session, &identity, &clock).unwrap();
    let preparation = PathBuf::from(&generation.session_state);
    let guide = (1..=16)
        .map(|line| format!("Rule {line}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    for root in ["instruction-set-source", "instruction-set-raw"] {
        fs::write(preparation.join(root).join("guide.md"), &guide).unwrap();
    }
    fs::write(
        preparation.join("focus-area-expansion-status.json"),
        br#"{"schemaVersion":2,"state":"Complete","references":[]}"#,
    )
    .unwrap();
    let categories: Vec<_> = (0..16)
        .map(|index| {
            json!({
                "id": format!("category-{index:02}"),
                "title": format!("Category {index:02}")
            })
        })
        .collect();
    let chapters: Vec<_> = (0_usize..16)
        .map(|index| {
            let line = index.saturating_add(1);
            let raw = json!({
                "root": "instruction-set-raw",
                "path": "guide.md",
                "startLine": line,
                "endLine": line
            });
            json!({
                "id": format!("chapter-{index:02}"),
                "categoryId": format!("category-{index:02}"),
                "content": raw,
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
    let map_path = preparation.join("focus-area-map.json");
    fs::write(
        &map_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "categories": categories,
            "chapters": chapters
        }))
        .unwrap(),
    )
    .unwrap();

    let output = workflow_command()
        .args(["workflow", "prepare-verification-shards", "--session-state"])
        .arg(&preparation)
        .arg("--map-path")
        .arg(&map_path)
        .arg("--skill-root")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review"))
        .args(["--limit", "16", "--max-bytes", "65536"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.len() <= DEFAULT_OUTPUT_BUDGET_BYTES);
    let descriptor: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(descriptor["delivery"], "file");
    let spilled: Value =
        serde_json::from_slice(&fs::read(descriptor["path"].as_str().unwrap()).unwrap()).unwrap();
    assert!(serde_json::to_vec(&spilled).unwrap().len() > DEFAULT_OUTPUT_BUDGET_BYTES);
    assert_eq!(spilled["items"].as_array().unwrap().len(), 16);
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn workflow_cli_bulk_plan_and_bounded_poll_are_complete_json() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path();
    let draft = session.join("draft.json");
    let plan = session.join("plan.json");
    fs::write(
        &draft,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "decisions":[{"findingId":"F-1","decision":"needs-audit","reason":"Review required"}]
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "plan-write", "--kind", "decisions", "--path"])
        .arg(&plan)
        .arg("--draft-path")
        .arg(&draft)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let written: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(written["status"], "Written");
    assert!(plan.is_file());

    let finding = |id: String| {
        json!({
            "schemaVersion":1,
            "id":id,
            "sourceFindingIds":[],
            "origin":"reviewer",
            "title":"Title",
            "description":"Description",
            "reasoning":"Reasoning",
            "consequence":"Consequence",
            "recommendedAction":"Action",
            "references":[],
            "impactedLocations":[],
            "anchor":{"kind":"file","path":"src/lib.rs"}
        })
    };
    let findings: Vec<_> = (0..2_000)
        .map(|index| finding(format!("F-{index:04}")))
        .collect();
    let artifact = session.join("findings.json");
    let decisions = session.join("audit-decisions.json");
    fs::write(
        &artifact,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "kind":"consolidated",
            "findings":findings,
            "removed":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "audit-poll-classification", "--artifact-path"])
        .arg(&artifact)
        .arg("--decisions-path")
        .arg(&decisions)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let spilled: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(spilled["delivery"], "file");
    assert!(spilled["totalBytes"].as_u64().unwrap() > DEFAULT_OUTPUT_BUDGET_BYTES as u64);
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["read-spill", "--path"])
        .arg(spilled["path"].as_str().unwrap())
        .args(["--offset", "0", "--max-bytes", "4096"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let page: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!page["content"].as_str().unwrap().is_empty());
}

/// CLI callers must supply the caller-held identity and receive private focus snapshots.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn review_initialization_cli_binds_the_preparation_identity() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path();
    let clock = SystemClock::default();
    let source = session.join("is/aaaaaaaa");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    let identity = {
        let _operation = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(session, &clock).unwrap();
        focus_area_generation::invalidate_snapshot_locked(session, &clock).unwrap();
        bind_snapshot(session, &clock);
        let identity =
            focus_area_generation::bind_restore_locked(session, &source, None, &clock).unwrap();
        focus_area_generation::record_confirmed_miss_locked(session, &identity, &clock).unwrap();
        identity
    };
    let generation = focus_area_generation::begin(session, &identity, &clock).unwrap();
    let preparation = Path::new(&generation.session_state);
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Initialize,
        &clock,
    )
    .unwrap();
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Finalize,
        &clock,
    )
    .unwrap();
    let span = |root| json!({"root":root,"path":"guide.md","startLine":1,"endLine":2});
    let map = json!({"schemaVersion":2,"categories":[{"id":"rules","title":"Rules"}],
        "chapters":[{"id":"rule","categoryId":"rules","content":span("instruction-set-raw"),
            "sources":[span("instruction-set-source")],"applicability":[{
                "effectiveScope":"No explicit restriction; interpret the guideline in context.",
                "declarations":[],"origins":[],"uncertainties":[]}]}]});
    let map_path = preparation.join("focus-area-map.json");
    focus_area_map::update(
        preparation,
        &map_path,
        focus_area_map::MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &clock,
    )
    .unwrap();
    let assembled = focus_area_map::assemble(preparation, &map_path, &clock).unwrap();
    let inspection = focus_area_verify::inspect(
        preparation,
        focus_area_verify::InspectOptions {
            map_path: &map_path,
            mode: focus_area_verify::InspectMode::Chapters,
            category_id: None,
            chapter_id: None,
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
            include_text: false,
        },
        &clock,
    )
    .unwrap();
    let chapters: Vec<_> = inspection["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| {
            json!({
                "chapterId": chapter["id"],
                "observedDigest": chapter["chapterDigest"],
                "verdict": "verified",
                "defects": [],
                "adjudication": null
            })
        })
        .collect();
    focus_area_verify::update_verification(
        preparation,
        focus_area_verify::VerificationOperation::Record(
            serde_json::to_vec(&json!({
                "chapters": chapters,
                "verdict": "clean",
                "mapSha256": assembled["mapSha256"],
                "outputsSha256": assembled["outputsSha256"],
                "omissions": [],
                "summary": "Generated scope and provenance match the retained sources.",
                "emptyMapConfirmed": false
            }))
            .unwrap(),
        ),
        focus_area_verify::VerificationOptions {
            map_path: &map_path,
            generation_id: Some(&generation.generation_id),
            after: None,
            limit: NonZeroUsize::new(50).unwrap(),
        },
        &clock,
    )
    .unwrap();
    focus_area_generation::publish(session, &generation.generation_id, &clock).unwrap();

    let files = json!([{"path":session.join("file.rs"),"sizeBytes":1,"change":"modified"}]);
    let inventory = session.join("inventory.json");
    let groups = session.join("groups.json");
    fs::write(&inventory, serde_json::to_vec(&files).unwrap()).unwrap();
    fs::write(
        &groups,
        serde_json::to_vec(&json!([{"groupId":"group-1","files":files}])).unwrap(),
    )
    .unwrap();
    fs::write(
        session.join("scope.md"),
        "# Scope\n\nReview the repository.\n",
    )
    .unwrap();
    fs::write(
        session.join("content-overview.md"),
        "# Overview\n\nOne changed source file.\n",
    )
    .unwrap();
    let filter_output = session.join("review-filter");
    let output = session.join("work");
    let run = |session_arg: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
        command
            .args(["workflow", "create-review-filter", "--scope-path"])
            .arg(session.join("scope.md"))
            .arg("--overview-path")
            .arg(session.join("content-overview.md"))
            .arg("--inventory-path")
            .arg(&inventory)
            .arg("--file-groups-path")
            .arg(&groups)
            .arg("--repository-root")
            .arg(session)
            .arg("--output-directory")
            .arg(&filter_output);
        if session_arg {
            command.arg("--session-state").arg(session);
        }

        // Exercises the three focus-preparation commands in an isolated subprocess fixture.
        #[expect(
            clippy::items_after_statements,
            reason = "This subprocess fixture is local to the one review initialization scenario that invokes it"
        )]
        fn focus_preparation_cli_round_trips_new_reliability_commands() {
            let fixture = ReviewFixture::new();
            let session = fixture.0.path();
            let clock = SystemClock::default();
            let source = session.join("is/aaaaaaaa");
            fs::create_dir_all(&source).unwrap();
            fs::write(source.join("guide.md"), "x".repeat(20_000)).unwrap();
            let identity = {
                let _operation = ResourceLock::open(
                    &session.join("focus-area-cache-operation"),
                    LockMode::Exclusive,
                    &clock,
                )
                .unwrap();
                focus_area_generation::invalidate_locked(session, &clock).unwrap();
                focus_area_generation::invalidate_snapshot_locked(session, &clock).unwrap();
                bind_snapshot(session, &clock);
                let identity =
                    focus_area_generation::bind_restore_locked(session, &source, None, &clock)
                        .unwrap();
                focus_area_generation::record_confirmed_miss_locked(session, &identity, &clock)
                    .unwrap();
                identity
            };
            let generation = focus_area_generation::begin(session, &identity, &clock).unwrap();
            let preparation = Path::new(&generation.session_state);
            focus_area_expansion::update(
                preparation,
                focus_area_expansion::Operation::Initialize,
                &clock,
            )
            .unwrap();
            focus_area_expansion::update(
                preparation,
                focus_area_expansion::Operation::Finalize,
                &clock,
            )
            .unwrap();
            let span = |root| {
                json!({
                    "root": root,
                    "path": "guide.md",
                    "startLine": 1,
                    "endLine": 1
                })
            };
            let map = json!({
                "schemaVersion": 2,
                "categories": [{"id": "rules", "title": "Rules"}],
                "chapters": [{
                    "id": "rule",
                    "categoryId": "rules",
                    "content": span("instruction-set-raw"),
                    "sources": [span("instruction-set-source")],
                    "applicability": [{
                        "effectiveScope": "No explicit restriction; interpret the guideline in context.",
                        "declarations": [],
                        "origins": [],
                        "uncertainties": []
                    }]
                }]
            });
            let map_path = preparation.join("focus-area-map.json");
            focus_area_map::update(
                preparation,
                &map_path,
                focus_area_map::MapOperation::Append(serde_json::to_vec(&map).unwrap()),
                &clock,
            )
            .unwrap();
            let assembled = focus_area_map::assemble(preparation, &map_path, &clock).unwrap();

            let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
                .args(["workflow", "inspect-focus-area-map", "--session-state"])
                .arg(preparation)
                .arg("--map-path")
                .arg(&map_path)
                .args(["--mode", "chapters", "--include-text"])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let inspection_envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(inspection_envelope["delivery"], "file");
            let inspection: Value = serde_json::from_slice(
                &fs::read(inspection_envelope["path"].as_str().unwrap()).unwrap(),
            )
            .unwrap();

            let draft = preparation.join("verification-draft.json");
            fs::write(
                &draft,
                serde_json::to_vec(&json!({
                    "chapters": [{
                        "chapterId": "rule",
                        "observedDigest": inspection["chapters"][0]["chapterDigest"],
                        "verdict": "verified",
                        "defects": [],
                        "adjudication": null
                    }],
                    "verdict": "clean",
                    "mapSha256": assembled["mapSha256"],
                    "outputsSha256": assembled["outputsSha256"],
                    "omissions": [],
                    "summary": "The chapter matches its retained source.",
                    "emptyMapConfirmed": false
                }))
                .unwrap(),
            )
            .unwrap();
            let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
                .args([
                    "workflow",
                    "update-focus-area-verification",
                    "--session-state",
                ])
                .arg(preparation)
                .arg("--map-path")
                .arg(&map_path)
                .args(["--operation", "record", "--generation-id"])
                .arg(&generation.generation_id)
                .arg("--input-path")
                .arg(&draft)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let status: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(status["verdict"], "clean");
            assert_eq!(status["complete"], true);

            let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
                .args(["workflow", "reopen-focus-area-expansion", "--session-state"])
                .arg(session)
                .arg("--generation-id")
                .arg(&generation.generation_id)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let reopened: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(reopened["state"], "Unknown");
            let verification: Value = serde_json::from_slice(
                &fs::read(preparation.join("scope-verification.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(verification["verdict"], "inProgress");
            assert_eq!(verification["chapters"].as_array().unwrap().len(), 1);
        }

        focus_preparation_cli_round_trips_new_reliability_commands();
        command.output().unwrap()
    };
    let result = run(false);
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(!filter_output.exists());
    let result = run(true);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let result: Value = serde_json::from_slice(&result.stdout).unwrap();
    let filter_manifest = PathBuf::from(result["manifestPath"].as_str().unwrap());
    let queue = PathBuf::from(result["queuePath"].as_str().unwrap());
    let next = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "next-review-item", "--queue-path"])
        .arg(&queue)
        .output()
        .unwrap();
    assert!(next.status.success());
    let group: Value = serde_json::from_slice(&next.stdout).unwrap();
    let group = &group["item"];
    let decision_path = PathBuf::from(group["decisionPath"].as_str().unwrap());
    fs::write(
        &decision_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "groupId": group["groupId"],
            "inspectedFileContents": false,
            "decisions": [{
                "focusAreaId": "focus-001",
                "relevant": true,
                "reason": "The group plausibly belongs to the sole review focus."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let recorded = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "record-filter-decision", "--manifest-path"])
        .arg(&filter_manifest)
        .arg("--decision-path")
        .arg(&decision_path)
        .args(["--replace", "--group-id"])
        .arg(group["groupId"].as_str().unwrap())
        .output()
        .unwrap();
    assert!(
        recorded.status.success(),
        "{}",
        String::from_utf8_lossy(&recorded.stderr)
    );
    let sealed = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "validate-review-filter", "--manifest-path"])
        .arg(&filter_manifest)
        .arg("--seal")
        .output()
        .unwrap();
    assert!(
        sealed.status.success(),
        "{}",
        String::from_utf8_lossy(&sealed.stderr)
    );
    let review = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "create-review-work", "--filter-manifest-path"])
        .arg(&filter_manifest)
        .arg("--artifact-directory")
        .arg(session.join("artifacts"))
        .arg("--output-directory")
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        review.status.success(),
        "{}",
        String::from_utf8_lossy(&review.stderr)
    );
    let result: Value = serde_json::from_slice(&review.stdout).unwrap();
    assert_eq!(result["fileCount"], 1);
    let manifest: Value = serde_json::from_slice(
        &fs::read(result.get("manifestPath").unwrap().as_str().unwrap()).unwrap(),
    )
    .unwrap();
    let snapshot = Path::new(
        manifest
            .get("reviewers")
            .unwrap()
            .get(0)
            .unwrap()
            .get("focusArea")
            .unwrap()
            .as_str()
            .unwrap(),
    );
    assert!(snapshot.starts_with(filter_output));
    assert_eq!(
        fs::read(snapshot).unwrap(),
        fs::read(
            focus_area_generation::active_focus_area_directory(session, &clock)
                .unwrap()
                .join("focus-rules.md")
        )
        .unwrap()
    );
}

/// CLI preparation spills the real committed reviewer batch through the output boundary.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn prepare_next_reviewers_cli_spills_every_committed_reviewer() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path();
    let clock = SystemClock::default();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let focus_directory = session.join("focus-areas");
    fs::create_dir_all(&focus_directory).unwrap();
    fs::write(
        focus_directory.join("focus-contracts.md"),
        "# Review contracts\n\nReview documented contracts.\n",
    )
    .unwrap();
    fs::write(session.join("scope.md"), "# Scope\n\nReview all groups.\n").unwrap();
    fs::write(
        session.join("content-overview.md"),
        "# Overview\n\nA bounded multi-group review.\n",
    )
    .unwrap();
    fs::write(session.join("references.md"), "# References\n").unwrap();
    let files: Vec<_> = (0..20)
        .map(|index| {
            json!({
                "path": session.join(format!("source-{index:02}.rs")),
                "sizeBytes": 1,
                "change": "modified"
            })
        })
        .collect();
    let groups: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            json!({
                "groupId": format!("group-{index:03}"),
                "files": [file]
            })
        })
        .collect();
    let inventory_path = session.join("inventory.json");
    let groups_path = session.join("groups.json");
    fs::write(&inventory_path, serde_json::to_vec(&files).unwrap()).unwrap();
    fs::write(&groups_path, serde_json::to_vec(&groups).unwrap()).unwrap();
    let filter_output = session.join("review-filter");
    let created = review_filter::create(
        &review_filter::CreateOptions {
            session_state: session,
            scope_path: &session.join("scope.md"),
            overview_path: &session.join("content-overview.md"),
            inventory_path: &inventory_path,
            file_groups_path: &groups_path,
            focus_area_directory: &focus_directory,
            repository_root: session,
            output_directory: &filter_output,
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &clock,
    )
    .unwrap();
    let filter_manifest_path = PathBuf::from(created["manifestPath"].as_str().unwrap());
    let filter_queue_path = PathBuf::from(created["queuePath"].as_str().unwrap());
    let filter_manifest: Value =
        serde_json::from_slice(&fs::read(&filter_manifest_path).unwrap()).unwrap();
    let executable = env::current_exe().unwrap();
    for _ in filter_manifest["groups"].as_array().unwrap() {
        let claimed = review_work::next(&filter_queue_path, &clock).unwrap();
        let group_id = claimed["item"]["groupId"].as_str().unwrap();
        let attempt = session.join("filter-attempts").join(group_id);
        let assignment = worker_input::create_assignment(
            &worker_input::AssignmentOptions {
                shard_manifest_path: None,
                shard_id: None,
                phase: "filter",
                session_state: session,
                scope_path: Some(Path::new(filter_manifest["scopePath"].as_str().unwrap())),
                output_directory: &attempt,
                skill_root: &skill,
                executable: &executable,
                manifest_path: None,
                reviewer_id: None,
                writeup_id: None,
                filter_manifest_path: Some(&filter_manifest_path),
                group_id: Some(group_id),
                candidates_path: None,
                cluster_index: None,
                reviewer_directory: None,
                context_path: None,
                continuation_path: None,
                resume: false,
                repository_instructions: false,
                include_pre_existing: false,
            },
            &clock,
        )
        .unwrap();
        bind_filter_assignment(&filter_manifest_path, &assignment);
        let decision_path = session.join(format!("{group_id}-decision.json"));
        fs::write(
            &decision_path,
            serde_json::to_vec(&json!({
                "schemaVersion": 2,
                "groupId": group_id,
                "inspectedFileContents": false,
                "decisions": [{
                    "focusAreaId": "focus-001",
                    "relevant": true,
                    "reason": "The group belongs to the review focus."
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        review_filter::record_decision(
            &filter_manifest_path,
            &decision_path,
            Some(Path::new(assignment["assignmentPath"].as_str().unwrap())),
            false,
            None,
            &clock,
        )
        .unwrap();
        resolve_filter_assignment(&filter_manifest_path, &assignment);
    }
    review_filter::validate(&filter_manifest_path, true, &clock).unwrap();
    let work = review_work::create_from_filter(
        &filter_manifest_path,
        &session.join("artifacts"),
        &session.join("review-work"),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    // The nested descriptive path keeps the serialized batch above the inline
    // budget on hosts whose temporary-directory prefix is short.
    let attempts = session
        .join("review-attempts")
        .join("spill-boundary-verification-directory-padding-segment-01")
        .join("spill-boundary-verification-directory-padding-segment-02");
    let result = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "prepare-next-reviewers", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--session-state")
        .arg(session)
        .arg("--output-directory")
        .arg(&attempts)
        .arg("--skill-root")
        .arg(&skill)
        .args(["--max-bytes", "65536"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stdout.len() <= DEFAULT_OUTPUT_BUDGET_BYTES);
    let descriptor: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(descriptor["delivery"], "file");
    let spill_path = Path::new(descriptor["path"].as_str().unwrap());
    let spilled: Value = serde_json::from_slice(&fs::read(spill_path).unwrap()).unwrap();
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let queue_path = Path::new(manifest["focusAreaQueuePath"].as_str().unwrap());
    let queue: Value = serde_json::from_slice(&fs::read(queue_path).unwrap()).unwrap();
    let committed: BTreeSet<_> = queue["claimed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|claim| claim["reviewerId"].as_str().unwrap())
        .collect();
    let spilled_ids: BTreeSet<_> = spilled["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["reviewerId"].as_str().unwrap())
        .collect();
    assert!(!committed.is_empty());
    assert!(committed.is_subset(&spilled_ids));
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn advance_filter_groups_cli_claims_a_bounded_batch() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path();
    let clock = SystemClock::default();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let focus_directory = session.join("focus-areas");
    fs::create_dir_all(&focus_directory).unwrap();
    fs::write(
        focus_directory.join("focus-contracts.md"),
        "# Review contracts\n\nReview documented contracts.\n",
    )
    .unwrap();
    fs::write(session.join("scope.md"), "# Scope\n\nReview one group.\n").unwrap();
    fs::write(
        session.join("content-overview.md"),
        "# Overview\n\nA bounded review.\n",
    )
    .unwrap();
    let source = session.join("source.rs");
    fs::write(&source, "fn main() {}\n").unwrap();
    let file = json!({"path":source,"sizeBytes":13,"change":"modified"});
    let inventory_path = session.join("inventory.json");
    let groups_path = session.join("groups.json");
    fs::write(&inventory_path, serde_json::to_vec(&json!([file])).unwrap()).unwrap();
    fs::write(
        &groups_path,
        serde_json::to_vec(&json!([{
            "groupId": "group-001",
            "files": [file]
        }]))
        .unwrap(),
    )
    .unwrap();
    let filter = review_filter::create(
        &review_filter::CreateOptions {
            session_state: session,
            scope_path: &session.join("scope.md"),
            overview_path: &session.join("content-overview.md"),
            inventory_path: &inventory_path,
            file_groups_path: &groups_path,
            focus_area_directory: &focus_directory,
            repository_root: session,
            output_directory: &session.join("review-filter"),
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &clock,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "advance-review",
            "--pool",
            "filter-groups",
            "--manifest-path",
        ])
        .arg(filter["manifestPath"].as_str().unwrap())
        .arg("--session-state")
        .arg(session)
        .arg("--skill-root")
        .arg(&skill)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let action: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(action["nextAction"], "RunTasks");
    assert_eq!(action["tasks"].as_array().unwrap().len(), 1);
    assert!(action["claimBatchId"].as_str().is_some());
    assert!(action["receiptSha256"].as_str().is_some());
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn advance_classification_cli_completes_a_zero_shard_pass() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path();
    let clock = SystemClock::default();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let focus_directory = session.join("focus-areas");
    fs::create_dir_all(&focus_directory).unwrap();
    fs::write(
        focus_directory.join("focus-contracts.md"),
        "# Review contracts\n\nReview documented contracts.\n",
    )
    .unwrap();
    fs::write(session.join("scope.md"), "# Scope\n\nReview one group.\n").unwrap();
    fs::write(
        session.join("content-overview.md"),
        "# Overview\n\nA bounded review.\n",
    )
    .unwrap();
    fs::write(session.join("references.md"), "# References\n").unwrap();
    let source = session.join("source.rs");
    fs::write(&source, "fn main() {}\n").unwrap();
    let file = json!({"path":source,"sizeBytes":13,"change":"modified"});
    let inventory_path = session.join("inventory.json");
    let groups_path = session.join("groups.json");
    fs::write(&inventory_path, serde_json::to_vec(&json!([file])).unwrap()).unwrap();
    fs::write(
        &groups_path,
        serde_json::to_vec(&json!([{
            "groupId": "group-001",
            "files": [file]
        }]))
        .unwrap(),
    )
    .unwrap();
    let filter = review_filter::create(
        &review_filter::CreateOptions {
            session_state: session,
            scope_path: &session.join("scope.md"),
            overview_path: &session.join("content-overview.md"),
            inventory_path: &inventory_path,
            file_groups_path: &groups_path,
            focus_area_directory: &focus_directory,
            repository_root: session,
            output_directory: &session.join("review-filter"),
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &clock,
    )
    .unwrap();
    let filter_manifest_path = PathBuf::from(filter["manifestPath"].as_str().unwrap());
    let filter_manifest: Value =
        serde_json::from_slice(&fs::read(&filter_manifest_path).unwrap()).unwrap();
    let filter_scope = PathBuf::from(filter_manifest["scopePath"].as_str().unwrap());
    let filter_queue_path = Path::new(filter["queuePath"].as_str().unwrap());
    review_work::next(filter_queue_path, &clock).unwrap();
    let filter_assignment = worker_input::create_assignment(
        &worker_input::AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "filter",
            session_state: session,
            scope_path: Some(&filter_scope),
            output_directory: &session.join("classification-filter-attempt"),
            skill_root: &skill,
            executable: &env::current_exe().unwrap(),
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: Some(&filter_manifest_path),
            group_id: Some("group-001"),
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &clock,
    )
    .unwrap();
    bind_filter_assignment(&filter_manifest_path, &filter_assignment);
    let decision_path = session.join("filter-decision.json");
    fs::write(
        &decision_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "groupId": "group-001",
            "inspectedFileContents": false,
            "decisions": [{
                "focusAreaId": "focus-001",
                "relevant": true,
                "reason": "The source belongs to the focus."
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    review_filter::record_decision(
        &filter_manifest_path,
        &decision_path,
        Some(Path::new(
            filter_assignment["assignmentPath"].as_str().unwrap(),
        )),
        false,
        None,
        &clock,
    )
    .unwrap();
    resolve_filter_assignment(&filter_manifest_path, &filter_assignment);
    review_filter::validate(&filter_manifest_path, true, &clock).unwrap();
    let work = review_work::create_from_filter(
        &filter_manifest_path,
        &session.join("artifacts"),
        &session.join("review-work"),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let review_manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());
    let findings_path = session.join("empty-findings.json");
    let decisions_path = session.join("audit-decisions.json");
    fs::write(
        &findings_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [],
            "removed": []
        }))
        .unwrap(),
    )
    .unwrap();
    let classification_output = session.join("classification-shards");
    fs::create_dir_all(&classification_output).unwrap();
    classification_shards::prepare(
        session,
        &findings_path,
        &decisions_path,
        &review_manifest_path,
        &session.join("scope.md"),
        None,
        &classification_output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap();
    let shard_manifest_path = classification_output.join("pass-001/manifest.json");

    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "advance-review",
            "--pool",
            "classification-shards",
            "--manifest-path",
        ])
        .arg(&shard_manifest_path)
        .arg("--session-state")
        .arg(session)
        .arg("--skill-root")
        .arg(&skill)
        .arg("--apply-reconcile")
        .args(["--expected-generation", "1"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let action: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(action["nextAction"], "PhaseComplete");
    assert_eq!(action["summary"]["isComplete"], true);

    let prepared = workflow_command()
        .args([
            "workflow",
            "prepare-next-classification-shards",
            "--manifest-path",
        ])
        .arg(&shard_manifest_path)
        .arg("--session-state")
        .arg(session)
        .arg("--output-directory")
        .arg(session.join("classification-attempts"))
        .arg("--skill-root")
        .arg(&skill)
        .args(["--expected-generation", "1"])
        .output()
        .unwrap();
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&prepared.stdout).unwrap()["claimedCount"],
        0
    );

    let validation = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "validate-dispatch-ledger",
            "--pool",
            "classification-shards",
            "--manifest-path",
        ])
        .arg(&shard_manifest_path)
        .output()
        .unwrap();
    assert!(
        validation.status.success(),
        "{}",
        String::from_utf8_lossy(&validation.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&validation.stdout).unwrap()["isClean"],
        true
    );

    fs::write(
        &findings_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [{
                "schemaVersion": 1,
                "id": "F-1",
                "sourceFindingIds": [],
                "origin": "reviewer",
                "title": "Policy finding",
                "description": "A classification target.",
                "reasoning": "Policy requires classification.",
                "consequence": "The finding remains undecided.",
                "recommendedAction": "Classify it.",
                "references": [],
                "impactedLocations": [],
                "anchor": {"kind": "file", "path": "source.rs"}
            }],
            "removed": []
        }))
        .unwrap(),
    )
    .unwrap();
    let next_pass = classification_shards::prepare(
        session,
        &findings_path,
        &decisions_path,
        &review_manifest_path,
        &session.join("scope.md"),
        None,
        &classification_output,
        NonZeroUsize::new(20).unwrap(),
        NonZeroUsize::new(65_536).unwrap(),
        &clock,
    )
    .unwrap();
    let next_manifest = classification_output
        .join(next_pass["passId"].as_str().unwrap())
        .join("manifest.json");
    let advance = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "advance-review",
            "--pool",
            "classification-shards",
            "--manifest-path",
        ])
        .arg(&next_manifest)
        .arg("--session-state")
        .arg(session)
        .arg("--skill-root")
        .arg(&skill)
        .args(["--expected-generation", "1"])
        .output()
        .unwrap();
    assert!(
        advance.status.success(),
        "{}",
        String::from_utf8_lossy(&advance.stderr)
    );
    let claimed: Value = serde_json::from_slice(&advance.stdout).unwrap();
    assert_eq!(claimed["nextAction"], "RunTasks");
    assert_eq!(claimed["tasks"].as_array().unwrap().len(), 1);
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn list_used_focus_areas_cli_spills_large_page() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path();
    let clock = SystemClock::default();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let focus_directory = session.join("focus-areas");
    fs::create_dir_all(&focus_directory).unwrap();
    for index in 0..96 {
        // A bounded set of long, valid filenames makes the manifest result
        // exceed the CLI delivery budget while each record remains under the
        // workflow page budget.
        let file_name = format!("focus-{index:03}-{}.md", "x".repeat(160));
        fs::write(
            focus_directory.join(file_name),
            format!("# Focus {index:03}\n\nReview focus {index:03}.\n"),
        )
        .unwrap();
    }
    fs::write(session.join("scope.md"), "# Scope\n\nReview all groups.\n").unwrap();
    fs::write(
        session.join("content-overview.md"),
        "# Overview\n\nA bounded review.\n",
    )
    .unwrap();
    fs::write(session.join("references.md"), "# References\n").unwrap();
    let file = json!({
        "path": session.join("source.rs"),
        "sizeBytes": 1,
        "change": "modified"
    });
    let inventory_path = session.join("inventory.json");
    let groups_path = session.join("groups.json");
    fs::write(&inventory_path, serde_json::to_vec(&json!([file])).unwrap()).unwrap();
    fs::write(
        &groups_path,
        serde_json::to_vec(&json!([{
            "groupId": "group-001",
            "files": [file]
        }]))
        .unwrap(),
    )
    .unwrap();
    let filter_output = session.join("review-filter");
    let created = review_filter::create(
        &review_filter::CreateOptions {
            session_state: session,
            scope_path: &session.join("scope.md"),
            overview_path: &session.join("content-overview.md"),
            inventory_path: &inventory_path,
            file_groups_path: &groups_path,
            focus_area_directory: &focus_directory,
            repository_root: session,
            output_directory: &filter_output,
            include_pre_existing: false,
            repository_instructions: false,
            preparation: None,
            context_path: None,
        },
        &clock,
    )
    .unwrap();
    let filter_manifest_path = PathBuf::from(created["manifestPath"].as_str().unwrap());
    let filter_queue_path = PathBuf::from(created["queuePath"].as_str().unwrap());
    let filter_manifest: Value =
        serde_json::from_slice(&fs::read(&filter_manifest_path).unwrap()).unwrap();
    let decisions: Vec<_> = filter_manifest["focusAreas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|focus| {
            json!({
                "focusAreaId": focus["focusAreaId"],
                "relevant": true,
                "reason": "The group belongs to the review focus."
            })
        })
        .collect();
    let claimed = review_work::next(&filter_queue_path, &clock).unwrap();
    let group_id = claimed["item"]["groupId"].as_str().unwrap();
    let assignment = worker_input::create_assignment(
        &worker_input::AssignmentOptions {
            shard_manifest_path: None,
            shard_id: None,
            phase: "filter",
            session_state: session,
            scope_path: Some(Path::new(filter_manifest["scopePath"].as_str().unwrap())),
            output_directory: &session.join("filter-attempt"),
            skill_root: &skill,
            executable: &env::current_exe().unwrap(),
            manifest_path: None,
            reviewer_id: None,
            writeup_id: None,
            filter_manifest_path: Some(&filter_manifest_path),
            group_id: Some(group_id),
            candidates_path: None,
            cluster_index: None,
            reviewer_directory: None,
            context_path: None,
            continuation_path: None,
            resume: false,
            repository_instructions: false,
            include_pre_existing: false,
        },
        &clock,
    )
    .unwrap();
    bind_filter_assignment(&filter_manifest_path, &assignment);
    let decision_path = session.join("decision.json");
    fs::write(
        &decision_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "groupId": group_id,
            "inspectedFileContents": false,
            "decisions": decisions
        }))
        .unwrap(),
    )
    .unwrap();
    review_filter::record_decision(
        &filter_manifest_path,
        &decision_path,
        Some(Path::new(assignment["assignmentPath"].as_str().unwrap())),
        false,
        None,
        &clock,
    )
    .unwrap();
    resolve_filter_assignment(&filter_manifest_path, &assignment);
    review_filter::validate(&filter_manifest_path, true, &clock).unwrap();
    let work = review_work::create_from_filter(
        &filter_manifest_path,
        &session.join("artifacts"),
        &session.join("review-work"),
        NonZeroUsize::MIN,
        &clock,
    )
    .unwrap();
    let manifest_path = PathBuf::from(work["manifestPath"].as_str().unwrap());

    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "list-used-focus-areas", "--manifest-path"])
        .arg(&manifest_path)
        .args(["--limit", "100", "--max-bytes", "65536"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.len() <= DEFAULT_OUTPUT_BUDGET_BYTES);
    let descriptor: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(descriptor["delivery"], "file");
    let spilled: Value =
        serde_json::from_slice(&fs::read(descriptor["path"].as_str().unwrap()).unwrap()).unwrap();
    assert!(serde_json::to_vec(&spilled).unwrap().len() > DEFAULT_OUTPUT_BUDGET_BYTES);
    assert_eq!(spilled["items"].as_array().unwrap().len(), 96);
}

/// File-backed single-line titles accept the line ending added by text editors.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn regroup_title_path_accepts_a_trailing_line_ending() {
    let fixture = ReviewFixture::new();
    let session = fixture.0.path();
    let clock = SystemClock::default();
    let source = session.join("is/aaaaaaaa");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    let identity = {
        let _operation = ResourceLock::open(
            &session.join("focus-area-cache-operation"),
            LockMode::Exclusive,
            &clock,
        )
        .unwrap();
        focus_area_generation::invalidate_locked(session, &clock).unwrap();
        focus_area_generation::invalidate_snapshot_locked(session, &clock).unwrap();
        bind_snapshot(session, &clock);
        let identity =
            focus_area_generation::bind_restore_locked(session, &source, None, &clock).unwrap();
        focus_area_generation::record_confirmed_miss_locked(session, &identity, &clock).unwrap();
        identity
    };
    let generation = focus_area_generation::begin(session, &identity, &clock).unwrap();
    let preparation = Path::new(&generation.session_state);
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Initialize,
        &clock,
    )
    .unwrap();
    focus_area_expansion::update(
        preparation,
        focus_area_expansion::Operation::Finalize,
        &clock,
    )
    .unwrap();
    let span = |root| json!({"root":root,"path":"guide.md","startLine":1,"endLine":2});
    let map = json!({"schemaVersion":2,"categories":[{"id":"rules","title":"Rules"}],
        "chapters":[{"id":"rule","categoryId":"rules","content":span("instruction-set-raw"),
            "sources":[span("instruction-set-source")],"applicability":[{
                "effectiveScope":"No explicit restriction; interpret the guideline in context.",
                "declarations":[],"origins":[],"uncertainties":[]}]}]});
    let map_path = preparation.join("focus-area-map.json");
    focus_area_map::update(
        preparation,
        &map_path,
        focus_area_map::MapOperation::Append(serde_json::to_vec(&map).unwrap()),
        &clock,
    )
    .unwrap();
    let original = fs::read(&map_path).unwrap();
    let title_path = preparation.join("title.txt");

    for ending in ["\n", "\r\n"] {
        fs::write(&map_path, &original).unwrap();
        fs::write(&title_path, format!("Renamed{ending}")).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .args(["workflow", "update-focus-area-map"])
            .arg("--session-state")
            .arg(preparation)
            .arg("--path")
            .arg(&map_path)
            .args([
                "--operation",
                "regroup",
                "--category-id",
                "rules",
                "--new-category-id",
                "renamed",
                "--title-path",
            ])
            .arg(&title_path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let updated: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
        assert_eq!(updated.pointer("/categories/0/title").unwrap(), "Renamed");
    }
}

/// Consolidation requires both Phase 3 evidence documents at the CLI boundary.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn consolidation_cli_requires_candidates_and_plan_paths() {
    for omitted in ["--candidates-path", "--plan-path"] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
        command.args([
            "workflow",
            "consolidate-findings",
            "--reviewer-directory",
            "reviewers",
            "--output-path",
            "output.json",
        ]);
        if omitted != "--candidates-path" {
            command.args(["--candidates-path", "candidates.json"]);
        }
        if omitted != "--plan-path" {
            command.args(["--plan-path", "plan.json"]);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).starts_with("invalidInput: "));
    }
}

/// The consolidation CLI validates inherited follow-ups against the PR capture.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn consolidation_cli_rejects_inherited_follow_up_absent_from_context() {
    let directory = Builder::new()
        .prefix("consolidation-cli-context-")
        .tempdir()
        .unwrap();
    let reviewers = directory.path().join("reviewers");
    fs::create_dir_all(&reviewers).unwrap();
    let source_finding = |id: &str, path: &str| {
        json!({
            "schemaVersion":1,"id":id,"origin":"reviewer","sourceFindingIds":[id],
            "title":"Problem","description":"What fails","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":path},
            "followUp":{"threadId":"T1","commentId":"C1"}
        })
    };
    fs::write(
        reviewers.join("reviewer.json"),
        serde_json::to_vec(&json!({
            "schemaVersion":3,"kind":"reviewer","reviewerId":"reviewer",
            "focusArea":"correctness",
            "findings":[
                source_finding("reviewer-1","src/first.rs"),
                source_finding("reviewer-2","src/second.rs")
            ],
            "writeupReceipts":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let candidates = directory.path().join("candidates.json");
    fs::write(
        &candidates,
        br#"{"schemaVersion":1,"clusters":[{"findingIds":["reviewer-1","reviewer-2"]}]}"#,
    )
    .unwrap();
    let merged = directory.path().join("merged.json");
    fs::write(
        &merged,
        serde_json::to_vec(&json!({
            "title":"Problem","description":"What fails","reasoning":"Why",
            "consequence":"Impact","recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/first.rs"},
            "impactedLocations":[{"path":"src/second.rs"}]
        }))
        .unwrap(),
    )
    .unwrap();
    let plan = directory.path().join("plan.json");
    fs::write(
        &plan,
        serde_json::to_vec(&json!({
            "schemaVersion":2,"outcomes":[{
                "decision":"merge","clusterIndices":[0],
                "sourceFindingIds":["reviewer-1","reviewer-2"],"findingPath":"merged.json"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let context = directory.path().join("capture.json");
    fs::write(
        &context,
        serde_json::to_vec(&json!({
            "schemaVersion":4,"platform":"gitHub","repositoryUrl":"https://example.test/repo",
            "pullRequestUrl":"https://example.test/pr/1",
            "target":{"platform":"gitHub","pullRequestId":1},
            "pullRequest":{
                "title":"Title","description":"Body",
                "reviewedSourceCommit":"b".repeat(40),
                "reviewedMergeBaseCommit":"a".repeat(40)
            },
            "reviewers":[],"revisions":[],"threads":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let output = directory.path().join("consolidated.json");
    let result = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "consolidate-findings"])
        .arg("--reviewer-directory")
        .arg(&reviewers)
        .arg("--candidates-path")
        .arg(&candidates)
        .arg("--plan-path")
        .arg(&plan)
        .arg("--output-path")
        .arg(&output)
        .arg("--context-path")
        .arg(&context)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success(), "{stderr}");
    assert!(stderr.contains("absent from capture"), "{stderr}");
    assert!(!output.exists());
}

/// The overview command accepts BOM-marked Unicode and rejects Markdown substitutes.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn validate_overview_cli_preserves_unicode_and_structure_contract() {
    let directory = Builder::new()
        .prefix("overview-structure-cli-")
        .tempdir()
        .unwrap();
    let overview = directory.path().join("overview café 雪.md");
    let headings = [
        "Mission",
        "Substance",
        "Design changes",
        "Significant changes",
        "Structure",
        "Mechanism",
        "Completeness assessment",
        "Related history",
        "Related work",
    ];
    let mut complete = String::from("# Content overview\n\n");
    for heading in headings {
        writeln!(complete, "## {heading}\n\nContent café 雪.").unwrap();
    }
    let mut bom_marked = b"\xef\xbb\xbf".to_vec();
    bom_marked.extend_from_slice(complete.as_bytes());
    fs::write(&overview, bom_marked).unwrap();

    let validation = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "validate-overview", "--path"])
        .arg(&overview)
        .output()
        .unwrap();
    assert!(
        validation.status.success(),
        "{}",
        String::from_utf8_lossy(&validation.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&validation.stdout).unwrap()["isValid"],
        true
    );

    for invalid in [
        format!("{complete}\n## Mission\nextra"),
        complete.replace("## Mission", "```text\n## Mission\n```"),
        complete.replace("## Mission\n\nContent café 雪.", "## Mission"),
    ] {
        fs::write(&overview, invalid).unwrap();
        let validation = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .args(["workflow", "validate-overview", "--path"])
            .arg(&overview)
            .output()
            .unwrap();
        assert!(!validation.status.success());
        assert!(validation.stdout.is_empty());
        assert!(String::from_utf8_lossy(&validation.stderr).starts_with("invalidInput: "));
    }
}

/// Finding commands preserve authored text through creation, reads, and updates.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn finding_commands_preserve_exotic_content_and_validation_results() {
    let directory = Builder::new()
        .prefix("finding commands O'Brien ")
        .tempdir()
        .unwrap();
    let reviewers = directory.path().join("reviewers");
    let initialize = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "initialize-finding", "--output-directory"])
        .arg(&reviewers)
        .args(["--reviewer-id", "reviewer", "--focus-area", "correctness"])
        .output()
        .unwrap();
    assert!(
        initialize.status.success(),
        "{}",
        String::from_utf8_lossy(&initialize.stderr)
    );
    let artifact = reviewers.join("reviewer.json");
    let receipt: Value = serde_json::from_slice(&initialize.stdout).unwrap();
    assert_eq!(receipt["artifactPath"], artifact.to_str().unwrap());

    let exotic = "A \"quoted\" phrase, a `backtick`, an escape \\n, a path C:\\src\\lib.rs.\nA second line with 🚀 and 'apostrophes'.";
    let input = directory.path().join("finding input.json");
    let authored = json!({
        "title":"A \"quoted\" title with 🚀",
        "description":exotic,
        "reasoning":exotic,
        "consequence":exotic,
        "recommendedAction":exotic,
        "references":[{"text":exotic,"url":"https://example.invalid/a?b=c&d=e"}],
        "anchor":{"kind":"file","path":"src/lib.rs"}
    });
    fs::write(&input, serde_json::to_vec(&authored).unwrap()).unwrap();
    let queue = directory.path().join("queue.json");
    fs::write(
        &queue,
        serde_json::to_vec(&json!({
            "schemaVersion":7,
            "kind":"fileGroups",
            "detectionStatus":"complete",
            "assignedGroupIds":["group"],
            "items":[],
            "inProgress":null,
            "completedGroupIds":["group"],
            "assessments":[],
            "failure":null,
            "batchReceipts":[],
            "repairWriteupIds":["reviewer-W1"],
            "pendingWriteups":[{
                "writeupId":"reviewer-W1",
                "groupId":"group",
                "assessment":"Fixture writeup",
                "status":"pending",
                "findingId":null,
                "originalAssessmentSha256":"A".repeat(64)
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let added = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "add-finding", "--artifact-path"])
        .arg(&artifact)
        .arg("--finding-path")
        .arg(&input)
        .args(["--origin", "reviewer", "--queue-path"])
        .arg(&queue)
        .args(["--writeup-id", "reviewer-W1"])
        .output()
        .unwrap();
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    let added: Value = serde_json::from_slice(&added.stdout).unwrap();
    assert_eq!(added["findingId"], "reviewer-1");

    let read = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "read-cluster-findings", "--reviewer-directory"])
        .arg(&reviewers)
        .args(["--finding-id", "reviewer-1"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    let read: Value = serde_json::from_slice(&read.stdout).unwrap();
    let stored = &read["findings"][0]["finding"];
    assert_eq!(stored["title"], authored["title"]);
    for field in [
        "description",
        "reasoning",
        "consequence",
        "recommendedAction",
    ] {
        assert_eq!(stored[field], exotic, "{field}");
    }
    assert_eq!(stored["references"][0]["text"], exotic);

    let mut updated = authored;
    updated["title"] = json!("Updated title 🚀");
    fs::write(&input, serde_json::to_vec(&updated).unwrap()).unwrap();
    let update = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "update-finding", "--artifact-path"])
        .arg(&artifact)
        .args(["--finding-id", "reviewer-1", "--finding-path"])
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        update.status.success(),
        "{}",
        String::from_utf8_lossy(&update.stderr)
    );
    let update: Value = serde_json::from_slice(&update.stdout).unwrap();
    assert_eq!(
        update["artifactPath"],
        artifact.to_str().unwrap(),
        "the update receipt must name the persisted artifact"
    );
    assert_eq!(
        update["updated"],
        json!(["reviewer-1"]),
        "the update receipt must preserve the requested finding ID"
    );

    let read = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "read-cluster-findings", "--reviewer-directory"])
        .arg(&reviewers)
        .args(["--finding-id", "reviewer-1"])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    let read: Value = serde_json::from_slice(&read.stdout).unwrap();
    let stored = &read["findings"][0]["finding"];
    assert_eq!(stored["id"], "reviewer-1");
    assert_eq!(stored["title"], updated["title"]);
    for field in [
        "description",
        "reasoning",
        "consequence",
        "recommendedAction",
    ] {
        assert_eq!(stored[field], updated[field], "{field}");
    }

    let validation = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "validate-findings", "--path"])
        .arg(&reviewers)
        .args(["--reviewer-id", "reviewer"])
        .output()
        .unwrap();
    assert!(
        validation.status.success(),
        "{}",
        String::from_utf8_lossy(&validation.stderr)
    );
    let validation: Value = serde_json::from_slice(&validation.stdout).unwrap();
    assert_eq!(validation["isValid"], true);
    assert_eq!(validation["findingCount"], 1);
}

/// Builds the normal CLI invocation with a restricted Linux process stack.
///
/// The limit is below the ungrouped debug parser's frame and leaves room for
/// startup and command execution; other platforms exercise their native limit.
fn workflow_command() -> Command {
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "ulimit -c 0; ulimit -s 768; exec \"$@\"",
            "sh",
            env!("CARGO_BIN_EXE_ss-ai"),
        ]);
        command
    }

    #[cfg(not(target_os = "linux"))]
    {
        Command::new(env!("CARGO_BIN_EXE_ss-ai"))
    }
}

/// The learning command writes the complete summary and bounds stdout.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn learning_summary_cli_persists_full_output_and_returns_a_bounded_receipt() {
    let fixture = ReviewFixture::new();
    let output_path = fixture.0.path().join("learning-summary.json");
    let output = workflow_command()
        .args(["workflow", "learning-summary"])
        .arg("--session-state")
        .arg(fixture.0.path())
        .arg("--output-path")
        .arg(&output_path)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["schemaVersion"], 1);
    assert_eq!(receipt["hasLearningSignals"], false);
    assert_eq!(receipt["outputPath"], output_path.to_str().unwrap());
    let full: Value = serde_json::from_slice(&fs::read(&output_path).unwrap()).unwrap();
    assert_eq!(full["schemaVersion"], 1);
    assert_eq!(full["hasLearningSignals"], false);
}

/// Snapshot receipts expose the digest committed in the source identity.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn snapshot_instructions_cli_receipt_includes_source_digest() {
    let directory = Builder::new()
        .prefix("snapshot-instructions-cli-")
        .tempdir()
        .unwrap();
    let session = directory.path().join("session");
    let skill = directory.path().join("skill");
    fs::create_dir_all(&session).unwrap();
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("focus-areas.md"), "# Rules\n").unwrap();

    let output = workflow_command()
        .current_dir(directory.path())
        .env_remove("COPILOT_CUSTOM_INSTRUCTIONS_DIRS")
        .args(["workflow", "snapshot-instructions", "--session-state"])
        .arg(&session)
        .arg("--skill-root")
        .arg(&skill)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    let source_digest = receipt["sourceDigest"].as_str().unwrap();
    assert_eq!(source_digest.len(), 64);
    assert!(source_digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let identity: Value =
        serde_json::from_slice(&fs::read(session.join("focus-area-source-identity.json")).unwrap())
            .unwrap();
    assert_eq!(receipt["sourceDigest"], identity["sourceDigest"]);
}

/// Spilled cluster reads remain outside the reviewer artifact directory.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn read_cluster_spill_does_not_pollute_reviewer_artifacts() {
    let directory = Builder::new()
        .prefix("cluster-read-spill-")
        .tempdir()
        .unwrap();
    let reviewers = directory.path().join("reviewers");
    fs::create_dir_all(&reviewers).unwrap();
    let finding = |id: &str| {
        json!({
            "schemaVersion":1,
            "id":id,
            "origin":"reviewer",
            "sourceFindingIds":[id],
            "title":"Large finding",
            "description":"x".repeat(12_000),
            "reasoning":"Reason",
            "consequence":"Impact",
            "recommendedAction":"Fix",
            "anchor":{"kind":"file","path":"src/lib.rs"}
        })
    };
    fs::write(
        reviewers.join("arbitrary.json"),
        serde_json::to_vec(&json!({
            "schemaVersion":3,
            "kind":"reviewer",
            "reviewerId":"reviewer",
            "focusArea":"logical-focus",
            "findings":[finding("external-1"), finding("external-2"), finding("external-3")],
            "writeupReceipts":[]
        }))
        .unwrap(),
    )
    .unwrap();
    let candidates = reviewers.join("candidates.plan");
    fs::write(
        &candidates,
        serde_json::to_vec(&json!({
            "schemaVersion":1,
            "clusters":[
                {"findingIds":["external-1","external-2"]},
                {"findingIds":["external-2","external-3"]}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let expected_spill_parent = fs::canonicalize(directory.path()).unwrap();

    for _ in 0..2 {
        let output = workflow_command()
            .current_dir(directory.path())
            .args([
                "workflow",
                "read-cluster-findings",
                "--reviewer-directory",
                reviewers.to_str().unwrap(),
                "--finding-id",
                "external-1",
                "--finding-id",
                "external-2",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let descriptor: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(descriptor["delivery"], "file");
        let spill_path = Path::new(descriptor["path"].as_str().unwrap());
        assert_eq!(
            fs::canonicalize(spill_path.parent().unwrap()).unwrap(),
            expected_spill_parent
        );
    }

    let output = workflow_command()
        .current_dir(directory.path())
        .args([
            "workflow",
            "read-cluster-findings",
            "--reviewer-directory",
            reviewers.to_str().unwrap(),
            "--candidates-path",
            candidates.to_str().unwrap(),
            "--cluster-indices",
            "0,1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let descriptor: Value = serde_json::from_slice(&output.stdout).unwrap();
    let spill_path = Path::new(descriptor["path"].as_str().unwrap());
    assert_eq!(
        fs::canonicalize(spill_path.parent().unwrap()).unwrap(),
        expected_spill_parent
    );
    let full: Value = serde_json::from_slice(&fs::read(spill_path).unwrap()).unwrap();
    assert_eq!(full["clusterIndices"], json!([0, 1]));
    assert_eq!(full["findingCount"], 3);

    let entries: Vec<_> = fs::read_dir(&reviewers).unwrap().collect();
    let names: BTreeSet<_> = entries
        .iter()
        .map(|entry| entry.as_ref().unwrap().file_name())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["arbitrary.json".into(), "candidates.plan".into()])
    );
}

/// Title prose is read from UTF-8 files before report publication begins.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn report_cli_rejects_missing_or_non_utf8_title_without_output() {
    let directory = Builder::new().prefix("report-cli-").tempdir().unwrap();
    let title = directory.path().join("title.txt");
    let output_path = directory.path().join("report.html");
    for contents in [None, Some(&[0xff][..])] {
        if let Some(contents) = contents {
            fs::write(&title, contents).unwrap();
        }
        let output = workflow_command()
            .current_dir(directory.path())
            .args([
                "workflow",
                "render-review-html",
                "--path",
                "input.md",
                "--output-path",
            ])
            .arg(&output_path)
            .args([
                "--skill-root",
                "skill",
                "--tools-directory",
                "tools",
                "--title-path",
            ])
            .arg(&title)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).starts_with("invalidInput: "));
        assert!(!output_path.exists());
    }
}

/// Every command reaches its operation without exhausting the parser stack.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn all_workflow_commands_dispatch_with_a_bounded_stack() {
    let directory = Builder::new().prefix("workflow-stack-").tempdir().unwrap();
    let cases: &[(&[&str], bool)] = &[
        (
            &[
                "bind-dispatch",
                "--pool",
                "reviewers",
                "--manifest-path",
                "missing",
                "--batch-id",
                "batch-0001",
                "--receipt-sha256",
                "0",
                "--attempt-key",
                "missing",
                "--agent-id",
                "agent",
            ],
            false,
        ),
        (
            &[
                "resolve-dispatch",
                "--pool",
                "reviewers",
                "--manifest-path",
                "missing",
                "--attempt-key",
                "missing",
                "--outcome",
                "failed",
            ],
            false,
        ),
        (
            &[
                "reconcile-dispatch",
                "--pool",
                "reviewers",
                "--manifest-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "validate-dispatch-ledger",
                "--pool",
                "reviewers",
                "--manifest-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "advance-review",
                "--pool",
                "reviewers",
                "--manifest-path",
                "missing",
                "--session-state",
                "missing",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (
            &[
                "prepare-source",
                "--session-state",
                "missing",
                "--kind",
                "directorySnapshot",
                "--source-root",
                "missing",
            ],
            false,
        ),
        (&["verify-source", "--session-state", "missing"], false),
        (&["cleanup-source", "--session-state", "missing"], false),
        (&["prune-worktrees", "--worktree-root", "missing"], true),
        (
            &[
                "validate-workflow-input",
                "--kind",
                "repository-schedule-plan",
                "--path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "prepare-focus-area-leaf",
                "--stage",
                "reference-expansion",
                "--session-state",
                "missing",
                "--reference-id",
                "reference",
                "--skill-root",
                "missing",
                "--output-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "validate-focus-area-leaf",
                "--stage",
                "chapter-categorization",
                "--session-state",
                "missing",
                "--assignment-path",
                "missing",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (
            &[
                "prepare-focus-area-leaf-batch",
                "--stage",
                "chapter-categorization",
                "--session-state",
                "missing",
                "--skill-root",
                "missing",
                "--assignment-paths-file",
                "missing",
            ],
            false,
        ),
        (
            &[
                "validate-focus-area-leaf-batch",
                "--session-state",
                "missing",
                "--batch-manifest-path",
                "missing",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (
            &[
                "record-focus-area-leaf-dispatch",
                "--session-state",
                "missing",
                "--batch-manifest-path",
                "missing",
                "--item-id",
                "missing",
                "--operation",
                "intent",
            ],
            false,
        ),
        (
            &[
                "reconcile-focus-area-leaf-batch",
                "--session-state",
                "missing",
                "--batch-manifest-path",
                "missing",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (
            &[
                "generate-focus-area-skeleton",
                "--preparation-state",
                "missing",
            ],
            false,
        ),
        (
            &[
                "prepare-categorization-shards",
                "--session-state",
                "missing",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (
            &[
                "prepare-verification-shards",
                "--session-state",
                "missing",
                "--map-path",
                "missing",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (
            &[
                "prepare-verification-finalizer",
                "--session-state",
                "missing",
                "--map-path",
                "missing",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (&["validate-learning-proposals", "--path", "missing"], false),
        (&["validate-learning-plan", "--path", "missing"], false),
        (
            &[
                "restore-focus-area-cache",
                "--session-state",
                "missing",
                "--input-directory",
                "missing",
                "--skill-root",
                "missing",
                "--recipe-path",
                "missing",
                "--cache-directory",
                "missing",
                "--generator-profile",
                "profile",
                "--freshness-days",
                "1",
                "--now-utc",
                "2024-05-06T07:08:09Z",
                "--refresh",
            ],
            false,
        ),
        (
            &["begin-focus-area-generation", "--session-state", "missing"],
            false,
        ),
        (
            &[
                "publish-focus-area-generation",
                "--session-state",
                "missing",
            ],
            false,
        ),
        (
            &[
                "save-focus-area-cache",
                "--session-state",
                "missing",
                "--now-utc",
                "2024-05-06T07:08:09Z",
            ],
            false,
        ),
        (
            &[
                "validate-focus-area-artifacts",
                "--session-state",
                "missing",
            ],
            false,
        ),
        (
            &["reopen-focus-area-expansion", "--session-state", "missing"],
            false,
        ),
        (
            &[
                "update-focus-area-expansion",
                "--session-state",
                "missing",
                "--operation",
                "register",
                "--input-path",
                "missing",
                "--reference-id",
                "reference",
            ],
            false,
        ),
        (
            &[
                "update-focus-area-map",
                "--session-state",
                "missing",
                "--path",
                "missing",
                "--operation",
                "empty",
            ],
            false,
        ),
        (
            &[
                "update-focus-area-map",
                "--session-state",
                "missing",
                "--path",
                "missing",
                "--operation",
                "regroup",
                "--input-path",
                "missing",
                "--category-id",
                "old",
                "--new-category-id",
                "new",
                "--title",
                "Title",
            ],
            false,
        ),
        (
            &[
                "validate-focus-area-map",
                "--session-state",
                "missing",
                "--map-path",
                "missing",
                "--complete",
            ],
            false,
        ),
        (
            &[
                "assemble-focus-areas",
                "--session-state",
                "missing",
                "--map-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "inspect-focus-area-map",
                "--session-state",
                "missing",
                "--map-path",
                "missing",
                "--mode",
                "compare",
                "--limit",
                "1",
                "--include-text",
            ],
            false,
        ),
        (
            &[
                "update-focus-area-verification",
                "--session-state",
                "missing",
                "--map-path",
                "missing",
                "--operation",
                "status",
                "--limit",
                "1",
            ],
            false,
        ),
        (
            &[
                "snapshot-instructions",
                "--session-state",
                "missing",
                "--skill-root",
                "missing",
                "--repository-root",
                "missing",
                "--repository-instruction",
                "missing",
                "--user-instructions-only",
            ],
            false,
        ),
        (
            &[
                "set-review-input",
                "--kind",
                "inventory",
                "--input-path",
                "missing",
                "--path",
                "output",
            ],
            false,
        ),
        (
            &[
                "create-review-filter",
                "--scope-path",
                "missing",
                "--overview-path",
                "missing",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--focus-area-directory",
                "missing",
                "--repository-root",
                "missing",
                "--output-directory",
                "output",
            ],
            false,
        ),
        (
            &[
                "record-filter-decision",
                "--manifest-path",
                "missing",
                "--decision-path",
                "missing",
            ],
            false,
        ),
        (
            &["validate-review-filter", "--manifest-path", "missing"],
            false,
        ),
        (
            &[
                "review-status",
                "--phase",
                "filter",
                "--manifest-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "create-review-work",
                "--filter-manifest-path",
                "missing",
                "--output-directory",
                "output",
                "--artifact-directory",
                "artifacts",
            ],
            false,
        ),
        (
            &[
                "initialize-review-queue",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--queue-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "start-review",
                "--output-directory",
                "missing",
                "--reviewer-id",
                "reviewer",
                "--focus-area",
                "focus",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--queue-path",
                "missing",
            ],
            false,
        ),
        (&["next-review-item", "--queue-path", "missing"], false),
        (
            &[
                "complete-review-group",
                "--queue-path",
                "missing",
                "--group-id",
                "group",
            ],
            false,
        ),
        (
            &[
                "set-review-assessment",
                "--queue-path",
                "missing",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--assessment-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "complete-review-batch",
                "--queue-path",
                "missing",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--artifact-path",
                "missing",
                "--batch-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "fail-review-worker",
                "--queue-path",
                "missing",
                "--reason",
                "failure",
            ],
            false,
        ),
        (&["list-pending-writeups", "--queue-path", "missing"], false),
        (
            &[
                "get-pending-writeup",
                "--queue-path",
                "missing",
                "--writeup-id",
                "reviewer-W1",
            ],
            false,
        ),
        (
            &[
                "enqueue-writeup",
                "--queue-path",
                "missing",
                "--artifact-path",
                "missing",
                "--group-id",
                "group",
                "--assessment-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "validate-review-work",
                "--manifest-path",
                "missing",
                "--artifact-directory",
                "missing",
            ],
            false,
        ),
        (
            &["list-used-focus-areas", "--manifest-path", "missing"],
            false,
        ),
        (
            &[
                "prepare-next-reviewers",
                "--manifest-path",
                "missing",
                "--session-state",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
                "--count",
                "1",
            ],
            false,
        ),
        (
            &[
                "prepare-next-classification-shards",
                "--manifest-path",
                "missing",
                "--session-state",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
                "--count",
                "1",
            ],
            false,
        ),
        (
            &[
                "prepare-next-filter-groups",
                "--filter-manifest-path",
                "missing",
                "--session-state",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
                "--count",
                "1",
            ],
            false,
        ),
        (
            &[
                "prepare-next-writeups",
                "--manifest-path",
                "missing",
                "--session-state",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
                "--count",
                "1",
            ],
            false,
        ),
        (
            &[
                "prepare-writeup-assignments",
                "--manifest-path",
                "missing",
                "--session-state",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
                "--item",
                "reviewer:writeup",
            ],
            false,
        ),
        (
            &[
                "prepare-adjudicator-assignments",
                "--candidates-path",
                "missing",
                "--reviewer-directory",
                "missing",
                "--session-state",
                "missing",
                "--scope-path",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (&["learning-summary", "--session-state", "missing"], true),
        (
            &[
                "worker-assignment",
                "--phase",
                "review",
                "--session-state",
                "missing",
                "--scope-path",
                "missing",
                "--output-directory",
                "output",
                "--skill-root",
                "missing",
            ],
            false,
        ),
        (
            &[
                "worker-document",
                "--assignment-path",
                "missing",
                "--document-id",
                "document",
            ],
            false,
        ),
        (&["render", "--request-path", "missing"], false),
        (&["validate-overview", "--path", "missing"], false),
        (
            &[
                "prepare-markdown",
                "--path",
                "missing",
                "--output-directory",
                "output",
            ],
            false,
        ),
        (
            &["render-markdown-files", "--request-path", "missing"],
            false,
        ),
        (&["resolve-anchor", "--request-path", "missing"], false),
        (
            &[
                "render-review-html",
                "--path",
                "missing",
                "--output-path",
                "missing",
                "--skill-root",
                "missing",
                "--tools-directory",
                "missing",
                "--title-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "test-review-report-tools",
                "--skill-root",
                "missing",
                "--tools-directory",
                "missing",
            ],
            false,
        ),
        (
            &[
                "install-review-report-tools",
                "--skill-root",
                "missing",
                "--tools-directory",
                "missing",
            ],
            false,
        ),
        (
            &[
                "audit-add-decisions",
                "--path",
                "missing",
                "--plan-path",
                "missing",
                "--recorded-utc",
                "2024-05-06T07:08:09Z",
            ],
            false,
        ),
        (
            &[
                "audit-poll-classification",
                "--artifact-path",
                "missing",
                "--decisions-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "audit-prepare-classification-shards",
                "--session-state",
                "missing",
                "--artifact-path",
                "missing",
                "--decisions-path",
                "missing",
                "--manifest-path",
                "missing",
                "--scope-path",
                "missing",
                "--output-directory",
                "output",
            ],
            false,
        ),
        (
            &[
                "audit-add-feedback",
                "--path",
                "missing",
                "--findings-path",
                "missing",
                "--response-id",
                "response",
                "--finding-id",
                "finding",
                "--text-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "audit-get-feedback",
                "--path",
                "missing",
                "--finding-id",
                "finding",
            ],
            false,
        ),
        (
            &[
                "audit-test-merge-approval",
                "--path",
                "missing",
                "--pull-request-url",
                "https://example.com/p",
                "--source-commit",
                "abc",
            ],
            false,
        ),
        (
            &[
                "audit-set-merge-approval",
                "--path",
                "missing",
                "--context-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "audit-set-merge-approval-values",
                "--path",
                "missing",
                "--context-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "approved",
                "build",
                "--path",
                "missing",
                "--decisions-path",
                "missing",
                "--output-path",
                "output",
            ],
            false,
        ),
        (&["approved", "check", "--path", "missing"], false),
        (
            &["approved", "check-request", "--request-path", "missing"],
            false,
        ),
        (
            &[
                "plan-initialize",
                "--kind",
                "updates",
                "--path",
                "plan.json",
            ],
            true,
        ),
        (
            &[
                "plan-append",
                "--kind",
                "updates",
                "--path",
                "missing",
                "--item-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "plan-write",
                "--kind",
                "decisions",
                "--path",
                "plan.json",
                "--draft-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "initialize-finding",
                "--output-directory",
                ".",
                "--reviewer-id",
                "reviewer",
                "--focus-area",
                "correctness",
            ],
            true,
        ),
        (
            &[
                "add-finding",
                "--artifact-path",
                "missing",
                "--finding-path",
                "missing",
                "--origin",
                "reviewer",
            ],
            false,
        ),
        (
            &[
                "complete-review-detection",
                "--queue-path",
                "missing",
                "--inventory-path",
                "missing",
                "--file-groups-path",
                "missing",
                "--artifact-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "validate-candidates",
                "--path",
                "missing",
                "--index-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "read-cluster-findings",
                "--reviewer-directory",
                "missing",
                "--finding-id",
                "missing-id",
            ],
            false,
        ),
        (
            &[
                "validate-findings",
                "--path",
                "missing",
                "--reviewer-id",
                "reviewer",
            ],
            true,
        ),
        (
            &[
                "finding-index",
                "--reviewer-directory",
                "missing",
                "--output-path",
                "output",
            ],
            false,
        ),
        (
            &[
                "consolidate-findings",
                "--reviewer-directory",
                "missing",
                "--output-path",
                "output",
                "--candidates-path",
                "missing-candidates",
                "--plan-path",
                "missing-plan",
            ],
            false,
        ),
        (
            &[
                "ingest-adjudicator-drafts",
                "--candidates-path",
                "missing-candidates",
                "--plan-path",
                "missing-plan",
                "--pending-reconciliation-path",
                "pending",
                "--draft-path",
                "missing-draft",
            ],
            false,
        ),
        (
            &[
                "update-finding",
                "--artifact-path",
                "missing",
                "--plan-path",
                "missing",
            ],
            false,
        ),
        (
            &[
                "remove-finding",
                "--artifact-path",
                "missing",
                "--plan-path",
                "missing",
                "--now-utc",
                "2024-05-06T07:08:09Z",
            ],
            false,
        ),
        (
            &["list-removed-findings", "--artifact-path", "missing"],
            false,
        ),
    ];

    let help = workflow_command()
        .current_dir(directory.path())
        .args(["workflow", "--help"])
        .output()
        .unwrap();
    assert!(
        help.status.success(),
        "{}",
        String::from_utf8_lossy(&help.stderr)
    );
    let help = String::from_utf8(help.stdout).unwrap();
    let listed: BTreeSet<_> = help
        .lines()
        .skip_while(|line| *line != "Commands:")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| *name != "help")
        .collect();
    let covered: BTreeSet<_> = cases
        .iter()
        .map(|(arguments, _)| *arguments.first().unwrap())
        .collect();
    assert_eq!(covered, listed);

    for command in [
        "worker-document",
        "restore-focus-area-cache",
        "begin-focus-area-generation",
        "publish-focus-area-generation",
        "save-focus-area-cache",
        "validate-focus-area-artifacts",
        "update-focus-area-expansion",
        "reopen-focus-area-expansion",
        "update-focus-area-map",
        "validate-focus-area-map",
        "assemble-focus-areas",
        "inspect-focus-area-map",
        "update-focus-area-verification",
        "generate-focus-area-skeleton",
        "prepare-categorization-shards",
        "snapshot-instructions",
        "create-review-filter",
        "record-filter-decision",
        "validate-review-filter",
    ] {
        let invalid = workflow_command()
            .current_dir(directory.path())
            .args(["workflow", command])
            .output()
            .unwrap();
        assert_eq!(invalid.status.code(), Some(1));
        assert!(invalid.stdout.is_empty());
        let diagnostic = String::from_utf8_lossy(&invalid.stderr);
        assert!(diagnostic.starts_with("invalidInput: "), "{diagnostic}");
    }

    for (arguments, succeeds) in cases {
        let output = workflow_command()
            .current_dir(directory.path())
            .arg("workflow")
            .args(*arguments)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(if *succeeds { 0 } else { 1 }),
            "{arguments:?}: {stderr}"
        );
        if *succeeds {
            let result: Value = serde_json::from_slice(&output.stdout).unwrap();
            if arguments.first() == Some(&"validate-findings") {
                assert_eq!(result.get("isValid"), Some(&Value::Bool(false)));
            }
        } else {
            assert!(output.stdout.is_empty(), "{arguments:?}: unexpected stdout");
            assert!(!stderr.is_empty(), "{arguments:?}: missing diagnostic");
        }
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn focus_area_cli_rejects_positional_and_incomplete_arguments_without_output() {
    let directory = Builder::new().prefix("focus-area-argv-").tempdir().unwrap();
    for arguments in [
        vec!["validate-focus-area-map", "session", "map.json"],
        vec!["assemble-focus-areas", "--map-path", "map.json"],
    ] {
        let output = workflow_command()
            .current_dir(directory.path())
            .arg("workflow")
            .args(arguments)
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).starts_with("invalidInput: "),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn focus_area_cli_emits_one_json_document_for_valid_commands() {
    let directory = Builder::new().prefix("focus-area-json-").tempdir().unwrap();
    let session = directory.path();
    for root in ["instruction-set-source", "instruction-set-raw"] {
        fs::create_dir_all(session.join(root)).unwrap();
        fs::write(session.join(root).join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    }
    fs::write(
        session.join("focus-area-expansion-status.json"),
        br#"{"schemaVersion":2,"state":"Complete","references":[]}"#,
    )
    .unwrap();
    let map = json!({
        "schemaVersion": 2,
        "categories": [{"id": "rules", "title": "Rules"}],
        "chapters": [{
            "id": "rule",
            "categoryId": "rules",
            "content": {
                "root": "instruction-set-raw",
                "path": "guide.md",
                "startLine": 1,
                "endLine": 2
            },
            "sources": [{
                "root": "instruction-set-source",
                "path": "guide.md",
                "startLine": 1,
                "endLine": 2
            }],
            "applicability": [{
                "effectiveScope": "All code.",
                "declarations": [],
                "origins": [],
                "uncertainties": []
            }]
        }]
    });
    let map_path = session.join("focus-area-map.json");
    fs::write(&map_path, serde_json::to_vec(&map).unwrap()).unwrap();

    for (command, expected) in [
        ("validate-focus-area-map", "Valid"),
        ("assemble-focus-areas", "Assembled"),
    ] {
        let output = workflow_command()
            .arg("workflow")
            .arg(command)
            .arg("--session-state")
            .arg(session)
            .arg("--map-path")
            .arg(&map_path)
            .output()
            .unwrap();

        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["status"], expected);
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn focus_area_cache_cli_reports_corrupt_json_and_diagnostics() {
    let directory = Builder::new()
        .prefix("focus-area-cache-corrupt-cli-")
        .tempdir()
        .unwrap();
    let root = directory.path();
    let session = root.join("session");
    let input = root.join("input");
    let skill = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let recipe = skill.join("prepare-focus-areas.md");
    let cache = root.join("cache");
    let restored = prepare_published_focus_cache(&session, &input, &skill, &recipe, &cache);
    let hit = workflow_command()
        .arg("workflow")
        .arg("restore-focus-area-cache")
        .arg("--session-state")
        .arg(&session)
        .arg("--input-directory")
        .arg(session.join("is/aaaaaaaa"))
        .arg("--skill-root")
        .arg(&skill)
        .arg("--recipe-path")
        .arg(&recipe)
        .arg("--cache-directory")
        .arg(&cache)
        .args(["--generator-profile", "test", "--freshness-days", "7"])
        .output()
        .unwrap();
    assert!(hit.status.success());
    let hit: Value = serde_json::from_slice(&hit.stdout).unwrap();
    assert_eq!(hit["status"], "Hit");
    assert!(hit["revisionId"].as_str().unwrap().starts_with("c-"));
    for field in [
        "focusAreaDirectory",
        "categoriesPath",
        "rawDirectory",
        "sourceDirectory",
    ] {
        assert!(Path::new(hit[field].as_str().unwrap()).exists(), "{field}");
    }
    let manifest = cache
        .join(restored.key.as_deref().unwrap())
        .join("manifest.json");
    fs::write(&manifest, "{not-json").unwrap();

    let output = workflow_command()
        .arg("workflow")
        .arg("restore-focus-area-cache")
        .arg("--session-state")
        .arg(&session)
        .arg("--input-directory")
        .arg(session.join("is/aaaaaaaa"))
        .arg("--skill-root")
        .arg(&skill)
        .arg("--recipe-path")
        .arg(&recipe)
        .arg("--cache-directory")
        .arg(&cache)
        .args(["--generator-profile", "test", "--freshness-days", "7"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["status"], "Miss");
    assert_eq!(result["reason"], "InvalidEntry");
    let diagnostics: Value = serde_json::from_slice(
        &fs::read(session.join("focus-area-cache-diagnostics.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(diagnostics["cache"], "Miss");
    assert_eq!(diagnostics["reason"], "InvalidEntry");
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn focus_area_artifact_cli_rejects_empty_and_whitespace_files() {
    for (name, rejected) in [("empty", Vec::new()), ("whitespace", b" \t\r\n".to_vec())] {
        let directory = Builder::new()
            .prefix(&format!("focus-area-artifact-{name}-cli-"))
            .tempdir()
            .unwrap();
        let root = directory.path();
        let session = root.join("session");
        let input = root.join("input");
        let skill = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
        let recipe = skill.join("prepare-focus-areas.md");
        let cache = root.join("cache");
        prepare_published_focus_cache(&session, &input, &skill, &recipe, &cache);
        let valid = workflow_command()
            .args([
                "workflow",
                "validate-focus-area-artifacts",
                "--session-state",
            ])
            .arg(&session)
            .output()
            .unwrap();
        assert!(
            valid.status.success(),
            "{}",
            String::from_utf8_lossy(&valid.stderr)
        );
        assert!(valid.stderr.is_empty());
        let valid: Value = serde_json::from_slice(&valid.stdout).unwrap();
        assert_eq!(valid["status"], "Valid");
        assert_eq!(valid["focusAreaCount"], 1);
        for field in [
            "focusAreaDirectory",
            "categoriesPath",
            "rawDirectory",
            "sourceDirectory",
        ] {
            assert!(
                Path::new(valid[field].as_str().unwrap()).exists(),
                "{field}"
            );
        }
        assert!(valid["revisionId"].as_str().unwrap().starts_with("p-"));
        let artifact = fs::read_dir(valid["focusAreaDirectory"].as_str().unwrap())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::write(&artifact, &rejected).unwrap();
        let output = workflow_command()
            .args([
                "workflow",
                "validate-focus-area-artifacts",
                "--session-state",
            ])
            .arg(&session)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).starts_with("invalidInput: "),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read(&artifact).unwrap(), rejected);
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn focus_area_map_cli_appends_regroups_and_replaces() {
    let directory = Builder::new()
        .prefix("focus-area-map-transactions-cli-")
        .tempdir()
        .unwrap();
    let session = directory.path();
    for root in ["instruction-set-source", "instruction-set-raw"] {
        fs::create_dir_all(session.join(root)).unwrap();
        fs::write(session.join(root).join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    }
    fs::write(
        session.join("focus-area-expansion-status.json"),
        br#"{"schemaVersion":2,"state":"Complete","references":[]}"#,
    )
    .unwrap();
    let mut map = json!({
        "schemaVersion": 2,
        "categories": [{"id": "general", "title": "General"}],
        "chapters": [{
            "id": "rule",
            "categoryId": "general",
            "content": {
                "root": "instruction-set-raw",
                "path": "guide.md",
                "startLine": 1,
                "endLine": 2
            },
            "sources": [{
                "root": "instruction-set-source",
                "path": "guide.md",
                "startLine": 1,
                "endLine": 2
            }],
            "applicability": [{
                "effectiveScope": "No explicit restriction; interpret the guideline in context.",
                "declarations": [],
                "origins": [],
                "uncertainties": []
            }]
        }]
    });
    let input_path = session.join("input-map.json");
    fs::write(&input_path, serde_json::to_vec(&map).unwrap()).unwrap();
    let merged_path = session.join("merged-map.json");
    for _ in 0..2 {
        let output = workflow_command()
            .args(["workflow", "update-focus-area-map", "--session-state"])
            .arg(session)
            .arg("--path")
            .arg(&merged_path)
            .args(["--operation", "append", "--input-path"])
            .arg(&input_path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["chapterCount"], 1);
    }
    let regrouped = workflow_command()
        .args(["workflow", "update-focus-area-map", "--session-state"])
        .arg(session)
        .arg("--path")
        .arg(&merged_path)
        .args([
            "--operation",
            "regroup",
            "--category-id",
            "general",
            "--new-category-id",
            "scripts",
            "--title",
            "Script contracts",
        ])
        .output()
        .unwrap();
    assert!(
        regrouped.status.success(),
        "{}",
        String::from_utf8_lossy(&regrouped.stderr)
    );
    map["categories"] = json!([{"id": "scripts", "title": "Script contracts"}]);
    map["chapters"][0]["categoryId"] = json!("scripts");
    map["chapters"][0]["applicability"][0]["effectiveScope"] = json!("Corrected scope judgment.");
    fs::write(&input_path, serde_json::to_vec(&map).unwrap()).unwrap();
    let replaced = workflow_command()
        .args(["workflow", "update-focus-area-map", "--session-state"])
        .arg(session)
        .arg("--path")
        .arg(&merged_path)
        .args(["--operation", "replace", "--input-path"])
        .arg(&input_path)
        .output()
        .unwrap();
    assert!(
        replaced.status.success(),
        "{}",
        String::from_utf8_lossy(&replaced.stderr)
    );
    let combined: Value = serde_json::from_slice(&fs::read(&merged_path).unwrap()).unwrap();
    assert_eq!(combined["categories"].as_array().unwrap().len(), 1);
    assert_eq!(combined["chapters"].as_array().unwrap().len(), 1);
    assert_eq!(
        combined["chapters"][0]["applicability"][0]["effectiveScope"],
        "Corrected scope judgment."
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
fn focus_area_map_cli_removes_and_repairs_chapters() {
    let directory = Builder::new()
        .prefix("focus-area-map-removal-cli-")
        .tempdir()
        .unwrap();
    let session = directory.path();
    for root in ["instruction-set-source", "instruction-set-raw"] {
        fs::create_dir_all(session.join(root)).unwrap();
        fs::write(session.join(root).join("guide.md"), "# Rule\nKeep it.\n").unwrap();
    }
    fs::write(
        session.join("focus-area-expansion-status.json"),
        br#"{"schemaVersion":2,"state":"Complete","references":[]}"#,
    )
    .unwrap();
    let chapter = |id, category, start, end| {
        json!({
            "id": id,
            "categoryId": category,
            "content": {"root":"instruction-set-raw","path":"guide.md","startLine":start,"endLine":end},
            "sources": [{"root":"instruction-set-source","path":"guide.md","startLine":start,"endLine":end}],
            "applicability": [{
                "effectiveScope":"Scope","declarations":[],"origins":[],"uncertainties":[]
            }]
        })
    };
    let map_path = session.join("focus-area-map.json");
    let map = json!({
        "schemaVersion":2,
        "categories":[{"id":"rules","title":"Rules"},{"id":"other","title":"Other"}],
        "chapters":[chapter("ch-1","rules",1,1),chapter("ch-2","other",2,2)]
    });
    let input_path = session.join("input-map.json");
    fs::write(&input_path, serde_json::to_vec(&map).unwrap()).unwrap();
    let appended = workflow_command()
        .args(["workflow", "update-focus-area-map", "--session-state"])
        .arg(session)
        .arg("--path")
        .arg(&map_path)
        .args(["--operation", "append", "--input-path"])
        .arg(&input_path)
        .output()
        .unwrap();
    assert!(appended.status.success());

    let removed = workflow_command()
        .args(["workflow", "update-focus-area-map", "--session-state"])
        .arg(session)
        .arg("--path")
        .arg(&map_path)
        .args(["--operation", "remove", "--chapter-id", "ch-2"])
        .output()
        .unwrap();
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    let one: Value = serde_json::from_slice(&fs::read(&map_path).unwrap()).unwrap();
    assert_eq!(one["chapters"].as_array().unwrap().len(), 1);

    fs::write(&map_path, serde_json::to_vec(&map).unwrap()).unwrap();
    let replacement = json!({
        "schemaVersion":2,
        "categories":[{"id":"rules","title":"Rules"}],
        "chapters":[chapter("ch-1","rules",1,2)]
    });
    fs::write(&input_path, serde_json::to_vec(&replacement).unwrap()).unwrap();
    let repaired = workflow_command()
        .args(["workflow", "update-focus-area-map", "--session-state"])
        .arg(session)
        .arg("--path")
        .arg(&map_path)
        .args(["--operation", "replace", "--input-path"])
        .arg(&input_path)
        .args(["--remove-chapter-id", "ch-2"])
        .output()
        .unwrap();
    assert!(
        repaired.status.success(),
        "{}",
        String::from_utf8_lossy(&repaired.stderr)
    );

    let input = input_path.to_str().unwrap();
    for arguments in [
        vec!["--operation", "empty", "--input-path", input],
        vec!["--operation", "empty", "--category-id", "rules"],
        vec!["--operation", "empty", "--new-category-id", "scripts"],
        vec!["--operation", "empty", "--title", "Title"],
        vec!["--operation", "empty", "--title-path", input],
        vec!["--operation", "append", "--chapter-id", "ch-1"],
        vec!["--operation", "append", "--category-id", "rules"],
        vec!["--operation", "append", "--new-category-id", "scripts"],
        vec!["--operation", "append", "--title", "Title"],
        vec!["--operation", "append", "--title-path", input],
        vec!["--operation", "append", "--remove-chapter-id", "ch-1"],
        vec!["--operation", "replace", "--chapter-id", "ch-1"],
        vec!["--operation", "replace", "--category-id", "rules"],
        vec![
            "--operation",
            "replace",
            "--remove-chapter-id",
            "ch-2",
            "--new-category-id",
            "scripts",
        ],
        vec!["--operation", "replace", "--title", "Title"],
        vec!["--operation", "replace", "--title-path", input],
        vec!["--operation", "empty", "--chapter-id", "ch-1"],
        vec!["--operation", "empty", "--remove-chapter-id", "ch-1"],
        vec![
            "--operation",
            "regroup",
            "--category-id",
            "rules",
            "--new-category-id",
            "scripts",
            "--title",
            "Title",
            "--input-path",
            input,
        ],
        vec![
            "--operation",
            "regroup",
            "--category-id",
            "rules",
            "--new-category-id",
            "scripts",
            "--title",
            "Title",
            "--chapter-id",
            "ch-1",
        ],
        vec![
            "--operation",
            "regroup",
            "--category-id",
            "rules",
            "--new-category-id",
            "scripts",
            "--title",
            "Title",
            "--remove-chapter-id",
            "ch-1",
        ],
        vec![
            "--operation",
            "remove",
            "--chapter-id",
            "ch-1",
            "--remove-chapter-id",
            "ch-1",
        ],
        vec![
            "--operation",
            "remove",
            "--chapter-id",
            "ch-1",
            "--input-path",
            input,
        ],
        vec![
            "--operation",
            "remove",
            "--chapter-id",
            "ch-1",
            "--category-id",
            "rules",
        ],
        vec![
            "--operation",
            "remove",
            "--chapter-id",
            "ch-1",
            "--new-category-id",
            "scripts",
        ],
        vec![
            "--operation",
            "remove",
            "--chapter-id",
            "ch-1",
            "--title",
            "Title",
        ],
        vec![
            "--operation",
            "remove",
            "--chapter-id",
            "ch-1",
            "--title-path",
            input,
        ],
    ] {
        let before = fs::read(&map_path).unwrap();
        let mut command = workflow_command();
        command.args(["workflow", "update-focus-area-map", "--session-state"]);
        command.arg(session).arg("--path").arg(&map_path);
        command.args(&arguments);
        if arguments[0] == "--operation"
            && arguments
                .get(1)
                .is_some_and(|operation| *operation == "append" || *operation == "replace")
        {
            command.args(["--input-path", input_path.to_str().unwrap()]);
        }
        let invalid = command.output().unwrap();
        assert!(!invalid.status.success(), "{arguments:?}");
        assert_eq!(fs::read(&map_path).unwrap(), before, "{arguments:?}");
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn create_review_work_exposes_a_nonzero_group_cap() {
    let help = workflow_command()
        .args(["workflow", "create-review-work", "--help"])
        .output()
        .unwrap();
    assert!(
        help.status.success(),
        "{}",
        String::from_utf8_lossy(&help.stderr)
    );
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("--max-groups-per-reviewer"));
    assert!(help.contains("[default: 2]"));
    let invalid = workflow_command()
        .args([
            "workflow",
            "create-review-work",
            "--max-groups-per-reviewer",
            "0",
            "--filter-manifest-path",
            "missing",
            "--output-directory",
            "output",
            "--artifact-directory",
            "artifacts",
        ])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(1));
    assert!(invalid.stdout.is_empty());
    assert!(String::from_utf8_lossy(&invalid.stderr).starts_with("invalidInput: "));
}

/// Worker commands retain their file-based handoff at the executable boundary.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn worker_assignment_and_document_run_with_a_bounded_stack() {
    let directory = Builder::new().prefix("workflow-worker-").tempdir().unwrap();
    prepare_test_source(directory.path());
    let scope = directory.path().join("scope.md");
    fs::write(&scope, "Review scope\n").unwrap();
    let skill = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    let output = workflow_command()
        .args(["workflow", "worker-assignment", "--phase", "fileGroups"])
        .arg("--session-state")
        .arg(directory.path())
        .arg("--scope-path")
        .arg(&scope)
        .arg("--output-directory")
        .arg(directory.path().join("assignment"))
        .arg("--skill-root")
        .arg(&skill)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let assignment: Value = serde_json::from_slice(&output.stdout).unwrap();
    let path = assignment
        .get("assignmentPath")
        .and_then(Value::as_str)
        .unwrap();
    let output = workflow_command()
        .args([
            "workflow",
            "worker-document",
            "--assignment-path",
            path,
            "--document-id",
            "scope",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let page: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(page.get("content"), Some(&Value::from("Review scope\n")));
    assert_eq!(page.get("complete"), Some(&Value::Bool(true)));

    let missing_shard = workflow_command()
        .args(["workflow", "worker-assignment", "--phase", "autoApprove"])
        .arg("--session-state")
        .arg(directory.path())
        .arg("--scope-path")
        .arg(&scope)
        .arg("--manifest-path")
        .arg(directory.path().join("manifest.json"))
        .arg("--output-directory")
        .arg(directory.path().join("missing-shard"))
        .arg("--skill-root")
        .arg(&skill)
        .output()
        .unwrap();
    assert!(!missing_shard.status.success());

    let foreign_shard = workflow_command()
        .args(["workflow", "worker-assignment", "--phase", "fileGroups"])
        .arg("--session-state")
        .arg(directory.path())
        .arg("--scope-path")
        .arg(&scope)
        .arg("--shard-manifest-path")
        .arg(directory.path().join("shard-manifest.json"))
        .arg("--shard-id")
        .arg("shard-001")
        .arg("--output-directory")
        .arg(directory.path().join("foreign-shard"))
        .arg("--skill-root")
        .arg(&skill)
        .output()
        .unwrap();
    assert!(!foreign_shard.status.success());
}

/// Copies installed assets without retaining review script helpers.
fn copy_skill_assets(source: &Path, destination: &Path) {
    #[expect(
        clippy::create_dir,
        reason = "The copied fixture must not reuse existing state"
    )]
    fs::create_dir(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        assert!(!kind.is_symlink());
        if kind.is_dir() {
            if entry.file_name() != "scripts" {
                copy_skill_assets(&entry.path(), &destination.join(entry.file_name()));
            }
        } else {
            fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }
}

/// Restores permissions even when an assertion fails, allowing fixture cleanup.
struct ReadOnlyAssets(PathBuf);

impl ReadOnlyAssets {
    fn new(path: PathBuf) -> Self {
        let guard = Self(path);
        set_asset_permissions(&guard.0, true);
        guard
    }
}

impl Drop for ReadOnlyAssets {
    fn drop(&mut self) {
        set_asset_permissions(&self.0, false);
    }
}

/// Restricts copied assets while leaving the session output directory writable.
fn set_asset_permissions(path: &Path, readonly: bool) {
    let metadata = fs::metadata(path).unwrap();
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    permissions.set_mode(if readonly {
        if metadata.is_dir() { 0o555 } else { 0o444 }
    } else if metadata.is_dir() {
        0o700
    } else {
        0o600
    });
    #[cfg(not(unix))]
    permissions.set_readonly(readonly);
    // Restore directory access before descending, but revoke it only after
    // setting child permissions so the fixture works for unprivileged users.
    if !readonly || !metadata.is_dir() {
        fs::set_permissions(path, permissions.clone()).unwrap();
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            set_asset_permissions(&entry.unwrap().path(), readonly);
        }
        if readonly {
            fs::set_permissions(path, permissions).unwrap();
        }
    }
}

/// Dispatch pages remain executable against read-only, script-free assets.
#[test]
#[cfg_attr(miri, ignore = "requires native subprocesses")]
#[cfg_attr(
    mutants,
    ignore = "Mutated shell or native subprocesses can block without deterministic progress"
)]
fn installed_script_free_worker_dispatch_reads_required_guidance() {
    let directory = Builder::new()
        .prefix("native worker O'Brien ")
        .tempdir()
        .unwrap();
    prepare_test_source(directory.path());
    let skill = directory.path().join("installed skill");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/ss-review");
    copy_skill_assets(&source, &skill);
    let _readonly = ReadOnlyAssets::new(skill.clone());
    assert!(!skill.join("scripts").exists());
    let scope = directory.path().join("scope.md");
    fs::write(&scope, "Review scope\n").unwrap();
    let capture = directory.path().join("capture.json");
    fs::write(
        &capture,
        include_bytes!("../../../tests/fixtures/ss-review-query-capture.json"),
    )
    .unwrap();
    let output = workflow_command()
        .args(["workflow", "worker-assignment", "--phase", "fileGroups"])
        .arg("--session-state")
        .arg(directory.path())
        .arg("--scope-path")
        .arg(&scope)
        .arg("--context-path")
        .arg(&capture)
        .arg("--output-directory")
        .arg(directory.path().join("worker output"))
        .arg("--skill-root")
        .arg(&skill)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let assignment: Value = serde_json::from_slice(&output.stdout).unwrap();
    let dispatch = assignment
        .get("dispatchPrompt")
        .and_then(Value::as_str)
        .unwrap();
    let reader_command = dispatch
        .lines()
        .find(|line| line.contains(" workflow worker-document --assignment-path "))
        .unwrap();
    assert_eq!(dispatch.lines().count(), 3);
    #[cfg(windows)]
    assert!(reader_command.starts_with("& "));
    #[cfg(not(windows))]
    assert!(!reader_command.starts_with("& "));
    let executable = Path::new(env!("CARGO_BIN_EXE_ss-ai"));
    let path = env::join_paths(
        std::iter::once(executable.parent().unwrap().to_path_buf())
            .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();

    for (id, expected) in [
        ("scope", Some("Review scope\n".to_owned())),
        ("prompt", None),
        (
            "workflowData",
            Some(
                format!(
                    "{}\n\n{}",
                    fs::read_to_string(skill.join("workflow-data.md")).unwrap(),
                    fs::read_to_string(skill.join("data-guides/file-groups.md")).unwrap()
                )
                .replace("\r\n", "\n"),
            ),
        ),
        (
            "queryRecipe",
            Some(fs::read_to_string(skill.join("pwsh-calls/query-pr-context.md")).unwrap()),
        ),
    ] {
        let mut content = String::new();
        let mut offset = 0;
        let mut complete = false;
        // Every page advances, and this bound exceeds the copied guidance size.
        for _ in 0..100 {
            let script =
                reader_command.replace("--all", &format!("--document-id '{id}' --offset {offset}"));
            #[cfg(windows)]
            let mut command = Command::new("pwsh");
            #[cfg(windows)]
            command.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
            #[cfg(not(windows))]
            let mut command = Command::new("sh");
            #[cfg(not(windows))]
            command.args(["-c", &script]);
            let output = command.env("PATH", &path).output().unwrap();
            assert!(
                output.status.success(),
                "{id}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let page: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(
                page.get("contentOffset").and_then(Value::as_u64),
                Some(offset)
            );
            content.push_str(page.get("content").and_then(Value::as_str).unwrap());
            if page.get("complete").and_then(Value::as_bool).unwrap() {
                assert_eq!(page.get("nextOffset"), Some(&Value::Null));
                complete = true;
                break;
            }
            let next = page.get("nextOffset").and_then(Value::as_u64).unwrap();
            assert!(next > offset);
            offset = next;
        }
        assert!(complete, "{id} did not complete");
        if let Some(expected) = expected {
            assert_eq!(content, expected, "{id}");
        } else {
            assert!(
                content.contains("Review orchestration, publication, and human decision gates")
            );
            assert!(content.contains("# Stage 1: group the complete inventory"));
        }
    }
}

/// Local finding plans must not require provider authentication or executables.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn plan_creation_runs_without_provider_tools() {
    let directory = Builder::new().prefix("workflow-cli-").tempdir().unwrap();
    let path = directory.path().join("finding plan.json");
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "plan-initialize", "--kind", "updates", "--path"])
        .arg(&path)
        .env("PATH", "")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result.get("status"), Some(&Value::from("Created")));
    let plan: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(plan.get("updates"), Some(&serde_json::json!([])));
}

/// Decision plans use the same validated native authoring boundary.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn decision_plan_creation_and_append_use_native_writer() {
    let directory = Builder::new()
        .prefix("decision-plan-cli-")
        .tempdir()
        .unwrap();
    let path = directory.path().join("decisions.json");
    let item = directory.path().join("decision.json");
    fs::write(&item, r#"{"findingId":"F1","decision":"needs-audit"}"#).unwrap();
    for (command, extra) in [
        ("plan-initialize", None),
        ("plan-append", Some(item.as_path())),
    ] {
        let mut invocation = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
        invocation
            .args(["workflow", command, "--kind", "decisions", "--path"])
            .arg(&path);
        if let Some(item) = extra {
            invocation.arg("--item-path").arg(item);
        }
        let output = invocation.env("PATH", "").output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let plan: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        plan.get("decisions")
            .and_then(|decisions| decisions.get(0))
            .and_then(|decision| decision.get("decision")),
        Some(&Value::from("needs-audit"))
    );
}

/// Publication adapters validate complete snapshots through the workflow command.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn approved_snapshot_request_validates_at_cli_boundary() {
    let directory = Builder::new()
        .prefix("approved-check-cli-")
        .tempdir()
        .unwrap();
    let request = directory.path().join("request.json");
    let approved = serde_json::json!({
        "schemaVersion": 2, "target": null, "reviewedSourceCommit": null,
        "reviewedMergeBaseCommit": null, "reviewedContextHash": null, "findings": []
    });
    fs::write(
        &request,
        serde_json::to_vec(&serde_json::json!({"approved": approved, "context": null})).unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "approved", "check-request", "--request-path"])
        .arg(&request)
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result.get("status"), Some(&Value::from("Valid")));
}

/// Empty plans are valid authoring state but not valid mutation requests.
#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn empty_mutation_plans_fail_without_changing_the_artifact() {
    let directory = Builder::new()
        .prefix("workflow-cli-mutation-")
        .tempdir()
        .unwrap();
    let artifact = directory.path().join("reviewer.json");
    let finding = directory.path().join("finding.json");
    fs::write(&finding, r#"{"title":"Problem","description":"What fails","reasoning":"Why","consequence":"Impact","recommendedAction":"Fix","anchor":{"kind":"file","path":"src/lib.rs"}}"#).unwrap();
    let initialize = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "initialize-finding", "--output-directory"])
        .arg(directory.path())
        .args(["--reviewer-id", "reviewer", "--focus-area", "correctness"])
        .output()
        .unwrap();
    assert!(
        initialize.status.success(),
        "{}",
        String::from_utf8_lossy(&initialize.stderr)
    );
    let queue = directory.path().join("queue.json");
    fs::write(
        &queue,
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion":7,"kind":"fileGroups","detectionStatus":"complete",
            "assignedGroupIds":["group"],"items":[],"inProgress":null,
            "completedGroupIds":["group"],"assessments":[],
            "failure":null,"batchReceipts":[],"repairWriteupIds":["reviewer-W1"],
            "pendingWriteups":[{
                "writeupId":"reviewer-W1","groupId":"group","assessment":"Fixture",
                "status":"pending","findingId":null,
                "originalAssessmentSha256":"A".repeat(64)
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let add = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "add-finding", "--artifact-path"])
        .arg(&artifact)
        .arg("--finding-path")
        .arg(&finding)
        .args(["--origin", "reviewer", "--queue-path"])
        .arg(&queue)
        .args(["--writeup-id", "reviewer-W1"])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    let before = fs::read(&artifact).unwrap();
    for (kind, command) in [
        ("updates", "update-finding"),
        ("removals", "remove-finding"),
    ] {
        let plan = directory.path().join(format!("{kind}.json"));
        let initialized = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
            .args(["workflow", "plan-initialize", "--kind", kind, "--path"])
            .arg(&plan)
            .output()
            .unwrap();
        assert!(
            initialized.status.success(),
            "{}",
            String::from_utf8_lossy(&initialized.stderr)
        );
        let contents: Value = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
        assert_eq!(contents.get(kind), Some(&serde_json::json!([])));
        let mut invocation = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
        invocation
            .args(["workflow", command, "--artifact-path"])
            .arg(&artifact)
            .arg("--plan-path")
            .arg(&plan);
        if kind == "removals" {
            invocation.args(["--now-utc", "2024-05-06T07:08:09Z"]);
        }
        let output = invocation.output().unwrap();
        assert!(!output.status.success(), "{kind} accepted an empty plan");
        assert!(
            output.stdout.is_empty(),
            "{kind} emitted a successful result"
        );
        assert!(!output.stderr.is_empty(), "{kind} gave no diagnostic");
        assert_eq!(
            fs::read(&artifact).unwrap(),
            before,
            "{kind} changed the artifact"
        );
    }
}

/// Runs the public validator and returns its compact success receipt.
fn validate_workflow_fixture(kind: &str, path: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "validate-workflow-input",
            "--kind",
            kind,
            "--path",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Confirms strict schemas reject drift without relying on semantic references.
fn assert_strict_workflow_contract(kind: &str, path: &Path, valid: &Value) {
    let mut wrong_version = valid.clone();
    wrong_version["schemaVersion"] = json!(2);
    fs::write(path, serde_json::to_vec(&wrong_version).unwrap()).unwrap();
    assert_rejected_workflow_fixture(kind, path);

    let mut unknown_field = valid.clone();
    unknown_field["unexpected"] = json!(true);
    fs::write(path, serde_json::to_vec(&unknown_field).unwrap()).unwrap();
    assert_rejected_workflow_fixture(kind, path);

    fs::write(path, serde_json::to_vec(valid).unwrap()).unwrap();
}

/// Asserts that the CLI rejects one invalid P2 workflow input.
fn assert_rejected_workflow_fixture(kind: &str, path: &Path) {
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args([
            "workflow",
            "validate-workflow-input",
            "--kind",
            kind,
            "--path",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "{kind} unexpectedly accepted {}",
        path.display()
    );
    assert!(!output.stderr.is_empty());
}

/// Builds a capture fixture accepted by the effective authorship reader.
fn workflow_capture(authorship: &str) -> Value {
    json!({
        "schemaVersion": 4,
        "fetchedUtc": "2026-01-01T00:00:00Z",
        "platform": "gitHub",
        "repositoryUrl": "https://github.com/owner/repo",
        "pullRequestUrl": "https://github.com/owner/repo/pull/7",
        "target": {"platform": "gitHub", "pullRequestId": 7},
        "authenticatedIdentity": {"id": "user"},
        "pullRequest": {
            "id": 7,
            "title": "Title",
            "description": "Body",
            "author": null,
            "createdUtc": null,
            "sourceRef": null,
            "targetRef": null,
            "reviewedSourceCommit": "b".repeat(40),
            "reviewedMergeBaseCommit": "a".repeat(40),
            "isAuthoredBySelf": false,
            "isDraft": false
        },
        "reviewers": [],
        "revisions": [],
        "threads": [{
            "id": "thread-1",
            "url": null,
            "openingCommentId": "comment-1",
            "kind": "text",
            "resolution": "active",
            "isOutdated": false,
            "isAuthoredBySelf": false,
            "context": null,
            "decision": null,
            "eventUtc": null,
            "lastUpdatedUtc": null,
            "comments": [{
                "id": "comment-1",
                "url": null,
                "content": "Review text",
                "parentId": null,
                "author": null,
                "authorship": authorship,
                "authorshipEvidence": [],
                "isAuthoredBySelf": false,
                "publishedUtc": null,
                "lastEditedUtc": null
            }]
        }]
    })
}

/// Builds one complete stored finding for strict artifact validation.
fn workflow_finding(id: &str) -> Value {
    json!({
        "schemaVersion": 1,
        "id": id,
        "sourceFindingIds": [id],
        "origin": "reviewer",
        "title": "Finding",
        "description": "Problem",
        "reasoning": "Reason",
        "consequence": "Impact",
        "recommendedAction": "Fix",
        "anchor": {"kind": "file", "path": "src/lib.rs"}
    })
}

/// Binds a merge draft to the immutable v4 component assignment under test.
fn write_workflow_adjudication_assignment(
    fixture: &ReviewFixture,
    candidates_path: &Path,
    cluster_indices: &[usize],
) {
    let candidates: Value = serde_json::from_slice(&fs::read(candidates_path).unwrap()).unwrap();
    let finding_count = cluster_indices
        .iter()
        .flat_map(|index| {
            candidates["clusters"][*index]["findingIds"]
                .as_array()
                .unwrap()
        })
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>()
        .len();
    let documents = ["prompt", "scope", "workflowData"]
        .into_iter()
        .map(|id| {
            json!({
                "id": id,
                "path": fixture.0.path().join(format!("{id}.md")),
                "sha256": "F".repeat(64),
                "sizeBytes": 1,
                "lineCount": 1
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        fixture.0.path().join("assignment.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 4,
            "phase": "adjudicate",
            "resume": false,
            "sourceRoot": fixture.0.path(),
            "sourceGeneration": 1,
            "pinnedCommit": null,
            "diagnosticsPath": fixture.0.path().join("input-diagnostics.json"),
            "contextPath": null,
            "candidatesPath": candidates_path,
            "clusterIndices": cluster_indices,
            "componentId": "component-001",
            "grouped": cluster_indices.len() > 1,
            "oversizedComponent": false,
            "componentClusterCount": cluster_indices.len(),
            "componentFindingCount": finding_count,
            "requiresCoordinatorReconciliation": false,
            "documents": documents
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn workflow_input_validates_merge_cluster_outcomes_against_exact_candidates() {
    let fixture = ReviewFixture::new();
    let candidates_path = fixture.0.path().join("merge-candidates.json");
    let candidates = json!({
        "schemaVersion": 1,
        "clusters": [{"findingIds": ["F-1", "F-2", "F-3", "F-4"]}]
    });
    fs::write(&candidates_path, serde_json::to_vec(&candidates).unwrap()).unwrap();
    fs::write(
        fixture.0.path().join("finding-index.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "findings": (["F-1", "F-2", "F-3", "F-4"].iter().enumerate().map(|(index, id)| json!({
                "id": id,
                "reviewerId": "reviewer",
                "focusArea": "correctness",
                "title": format!("Finding {}", index + 1),
                "description": "Problem",
                "recommendedAction": "Fix",
                "anchorPath": "src/lib.rs",
                "impactedPaths": ["src/lib.rs"]
            })).collect::<Vec<_>>())
        }))
        .unwrap(),
    )
    .unwrap();
    write_workflow_adjudication_assignment(&fixture, &candidates_path, &[0]);
    let path = fixture.0.path().join("merge-cluster-outcome.json");
    let mut document = json!({
        "schemaVersion": 1,
        "mergeCandidatesPath": candidates_path,
        "mergeCandidatesSha256": ss_ai_review_context::bytes_hash(&fs::read(&candidates_path).unwrap()),
        "clusterIndices": [0],
        "outcomes": [
            {
                "decision": "merge",
                "clusterIndices": [0],
                "sourceFindingIds": ["F-1", "F-2"],
                "findingPath": "first-merge.json"
            },
            {
                "decision": "merge",
                "clusterIndices": [0],
                "sourceFindingIds": ["F-3", "F-4"],
                "findingPath": "second-merge.json"
            }
        ]
    });
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    let receipt = validate_workflow_fixture("merge-cluster-outcome", &path);
    assert_eq!(receipt["valid"], true);
    assert_eq!(receipt["outcomeCount"], 2);
    assert_strict_workflow_contract("merge-cluster-outcome", &path, &document);

    document["outcomes"] = json!([{
        "decision": "merge",
        "clusterIndices": [0],
        "sourceFindingIds": ["F-1", "F-2"],
        "findingPath": "subset-merge.json"
    }]);
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    assert_eq!(
        validate_workflow_fixture("merge-cluster-outcome", &path)["outcomeCount"],
        1
    );

    let invalid_outcomes = [
        json!([
            {"decision":"merge","clusterIndices":[0],"sourceFindingIds":["F-1","F-2"],"findingPath":"one.json"},
            {"decision":"merge","clusterIndices":[0],"sourceFindingIds":["F-2","F-3"],"findingPath":"two.json"}
        ]),
        json!([{
            "decision":"keep-separate",
            "clusterIndices":[0],
            "findingIds":["F-1","F-2"],
            "reason":"Subset is not the complete cluster"
        }]),
        json!([
            {"decision":"keep-separate","clusterIndices":[0],"findingIds":["F-1","F-2","F-3","F-4"],"reason":"Keep all separate"},
            {"decision":"merge","clusterIndices":[0],"sourceFindingIds":["F-1","F-2"],"findingPath":"merge.json"}
        ]),
        json!([{
            "decision":"merge",
            "clusterIndices":[0],
            "sourceFindingIds":["F-1","F-unknown"],
            "findingPath":"foreign.json"
        }]),
    ];
    for outcomes in invalid_outcomes {
        let mut invalid = document.clone();
        invalid["outcomes"] = outcomes;
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert_rejected_workflow_fixture("merge-cluster-outcome", &path);
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn validate_merge_cluster_cli_spills_large_finding_receipts() {
    let fixture = ReviewFixture::new();
    let candidates_path = fixture.0.path().join("large-merge-candidates.json");
    let finding_ids = (0..12)
        .map(|index| format!("finding-{index:02}-{}", "x".repeat(2_000)))
        .collect::<Vec<_>>();
    let candidates_bytes = serde_json::to_vec(&json!({
        "schemaVersion": 1,
        "clusters": [{"findingIds": finding_ids}]
    }))
    .unwrap();
    fs::write(&candidates_path, &candidates_bytes).unwrap();
    fs::write(
        fixture.0.path().join("finding-index.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "findings": finding_ids.iter().enumerate().map(|(index, id)| json!({
                "id": id,
                "reviewerId": format!("reviewer-{}", index % 2),
                "focusArea": "correctness",
                "title": id,
                "description": "Problem",
                "recommendedAction": "Fix",
                "anchorPath": "src/lib.rs",
                "impactedPaths": ["src/lib.rs"]
            })).collect::<Vec<_>>()
        }))
        .unwrap(),
    )
    .unwrap();
    write_workflow_adjudication_assignment(&fixture, &candidates_path, &[0]);
    let outcome_path = fixture.0.path().join("large-merge-outcome.json");
    fs::write(
        &outcome_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "mergeCandidatesPath": candidates_path,
            "mergeCandidatesSha256": ss_ai_review_context::bytes_hash(&candidates_bytes),
            "clusterIndices": [0],
            "outcomes": [{
                "decision": "merge",
                "clusterIndices": [0],
                "sourceFindingIds": finding_ids,
                "findingPath": "merged.json"
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let output = workflow_command()
        .args([
            "workflow",
            "validate-workflow-input",
            "--kind",
            "merge-cluster-outcome",
            "--path",
        ])
        .arg(&outcome_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.len() <= DEFAULT_OUTPUT_BUDGET_BYTES);
    let descriptor: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(descriptor["delivery"], "file");
    let full: Value =
        serde_json::from_slice(&fs::read(descriptor["path"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(full["findingIds"].as_array().unwrap().len(), 12);
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn plan_append_accepts_merge_cluster_outcome_file_atomically() {
    let fixture = ReviewFixture::new();
    let candidates_path = fixture.0.path().join("merge-candidates.json");
    let candidates = json!({
        "schemaVersion": 1,
        "clusters": [{"findingIds": ["A", "B", "C", "D"]}]
    });
    let candidates_bytes = serde_json::to_vec(&candidates).unwrap();
    fs::write(&candidates_path, &candidates_bytes).unwrap();
    fs::write(
        fixture.0.path().join("finding-index.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "findings": (["A", "B", "C", "D"].iter().map(|id| json!({
                "id": id,
                "reviewerId": "reviewer",
                "focusArea": "correctness",
                "title": id,
                "description": "Problem",
                "recommendedAction": "Fix",
                "anchorPath": "src/lib.rs",
                "impactedPaths": ["src/lib.rs"]
            })).collect::<Vec<_>>())
        }))
        .unwrap(),
    )
    .unwrap();
    write_workflow_adjudication_assignment(&fixture, &candidates_path, &[0]);
    let outcome_path = fixture.0.path().join("merge-cluster-outcome.json");
    fs::write(
        &outcome_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "mergeCandidatesPath": candidates_path,
            "mergeCandidatesSha256": ss_ai_review_context::bytes_hash(&candidates_bytes),
            "clusterIndices": [0],
            "outcomes": [
                {
                    "decision": "merge",
                    "clusterIndices": [0],
                    "sourceFindingIds": ["A", "B"],
                    "findingPath": "first.json"
                },
                {
                    "decision": "merge",
                    "clusterIndices": [0],
                    "sourceFindingIds": ["C", "D"],
                    "findingPath": "second.json"
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let plan_path = fixture.0.path().join("merge-plan.json");
    for (command, item_path) in [
        ("plan-initialize", None),
        ("plan-append", Some(&outcome_path)),
    ] {
        let mut invocation = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
        invocation
            .args(["workflow", command, "--kind", "mergePlan", "--path"])
            .arg(&plan_path);
        if let Some(item_path) = item_path {
            invocation.arg("--item-path").arg(item_path);
        }
        let output = invocation.env("PATH", "").output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let plan: Value = serde_json::from_slice(&fs::read(&plan_path).unwrap()).unwrap();
    assert_eq!(
        plan["outcomes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|outcome| outcome["sourceFindingIds"].clone())
            .collect::<Vec<_>>(),
        [json!(["A", "B"]), json!(["C", "D"])]
    );

    let conflict_plan = fixture.0.path().join("conflict-plan.json");
    let existing_path = fixture.0.path().join("existing.json");
    fs::write(
        &existing_path,
        serde_json::to_vec(&json!({
            "decision": "merge",
            "clusterIndices": [0],
            "sourceFindingIds": ["C", "D"],
            "findingPath": "existing-finding.json"
        }))
        .unwrap(),
    )
    .unwrap();
    for (command, item_path) in [
        ("plan-initialize", None),
        ("plan-append", Some(&existing_path)),
    ] {
        let mut invocation = Command::new(env!("CARGO_BIN_EXE_ss-ai"));
        invocation
            .args(["workflow", command, "--kind", "mergePlan", "--path"])
            .arg(&conflict_plan);
        if let Some(item_path) = item_path {
            invocation.arg("--item-path").arg(item_path);
        }
        let output = invocation.env("PATH", "").output().unwrap();
        assert!(output.status.success());
    }
    let before = fs::read(&conflict_plan).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ss-ai"))
        .args(["workflow", "plan-append", "--kind", "mergePlan", "--path"])
        .arg(&conflict_plan)
        .arg("--item-path")
        .arg(&outcome_path)
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(fs::read(&conflict_plan).unwrap(), before);
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn workflow_input_binds_comment_batches_to_effective_snapshot_identity() {
    let fixture = ReviewFixture::new();
    let context_path = fixture.0.path().join("context.json");
    fs::write(
        &context_path,
        serde_json::to_vec(&workflow_capture("indeterminate")).unwrap(),
    )
    .unwrap();
    let clock = SystemClock::default();
    let capture = ss_ai_review_context::read_capture(&context_path, &clock).unwrap();
    let snapshot_id = ss_ai_review_context::snapshot_id(&capture).unwrap();
    let path = fixture.0.path().join("comment-authorship-batch.json");
    let document = json!({
        "schemaVersion": 1,
        "contextPath": context_path,
        "snapshotId": snapshot_id,
        "batchId": "batch-1",
        "comments": [{"threadId": "thread-1", "commentId": "comment-1"}]
    });
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    assert_eq!(
        validate_workflow_fixture("comment-authorship-batch", &path)["commentCount"],
        1
    );
    assert_strict_workflow_contract("comment-authorship-batch", &path, &document);

    let mut stale = document.clone();
    stale["snapshotId"] = json!("stale");
    fs::write(&path, serde_json::to_vec(&stale).unwrap()).unwrap();
    assert_rejected_workflow_fixture("comment-authorship-batch", &path);

    let mut duplicate = document.clone();
    duplicate["comments"] = json!([
        {"threadId": "thread-1", "commentId": "comment-1"},
        {"threadId": "thread-1", "commentId": "comment-1"}
    ]);
    fs::write(&path, serde_json::to_vec(&duplicate).unwrap()).unwrap();
    assert_rejected_workflow_fixture("comment-authorship-batch", &path);

    fs::write(
        &context_path,
        serde_json::to_vec(&workflow_capture("human")).unwrap(),
    )
    .unwrap();
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    assert_rejected_workflow_fixture("comment-authorship-batch", &path);
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn workflow_input_validates_freshness_selection_ids_and_capture_reference() {
    let fixture = ReviewFixture::new();
    let context_path = fixture.0.path().join("context.json");
    let findings_path = fixture.0.path().join("findings.json");
    fs::write(
        &context_path,
        serde_json::to_vec(&workflow_capture("indeterminate")).unwrap(),
    )
    .unwrap();
    fs::write(
        &findings_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "kind": "consolidated",
            "findings": [workflow_finding("F-1")]
        }))
        .unwrap(),
    )
    .unwrap();
    let path = fixture.0.path().join("revalidation-selection.json");
    let document = json!({
        "schemaVersion": 1,
        "findingsPath": findings_path,
        "findingsSha256": ss_ai_review_context::bytes_hash(&fs::read(&findings_path).unwrap()),
        "contextPath": context_path,
        "selectionId": "selection-1",
        "findingIds": ["F-1"]
    });
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    assert_eq!(
        validate_workflow_fixture("revalidation-selection", &path)["findingCount"],
        1
    );
    assert_strict_workflow_contract("revalidation-selection", &path, &document);

    for ids in [json!(["F-unknown"]), json!(["F-1", "F-1"])] {
        let mut invalid = document.clone();
        invalid["findingIds"] = ids;
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert_rejected_workflow_fixture("revalidation-selection", &path);
    }

    let clock = SystemClock::default();
    let capture = ss_ai_review_context::read_capture(&context_path, &clock).unwrap();
    let approved_path = fixture.0.path().join("approved-findings.json");
    fs::write(
        &approved_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "target": capture["target"],
            "reviewedSourceCommit": capture["pullRequest"]["reviewedSourceCommit"],
            "reviewedMergeBaseCommit": capture["pullRequest"]["reviewedMergeBaseCommit"],
            "reviewedContextHash": ss_ai_review_context::evidence_hash(&capture).unwrap(),
            "findings": [workflow_finding("F-1")]
        }))
        .unwrap(),
    )
    .unwrap();
    let approved_selection = json!({
        "schemaVersion": 1,
        "findingsPath": approved_path,
        "findingsSha256": ss_ai_review_context::bytes_hash(&fs::read(&approved_path).unwrap()),
        "contextPath": context_path,
        "selectionId": "selection-2",
        "findingIds": ["F-1"]
    });
    fs::write(&path, serde_json::to_vec(&approved_selection).unwrap()).unwrap();
    assert_eq!(
        validate_workflow_fixture("revalidation-selection", &path)["selectionId"],
        "selection-2"
    );

    let mut refreshed = capture;
    refreshed["pullRequest"]["reviewedSourceCommit"] = json!("c".repeat(40));
    refreshed["pullRequest"]["reviewedMergeBaseCommit"] = json!("d".repeat(40));
    refreshed["threads"][0]["comments"][0]["content"] = json!("Refreshed review text");
    fs::write(&context_path, serde_json::to_vec(&refreshed).unwrap()).unwrap();
    assert_eq!(
        validate_workflow_fixture("revalidation-selection", &path)["selectionId"],
        "selection-2"
    );

    let mut wrong_target = refreshed.clone();
    wrong_target["target"]["pullRequestId"] = json!(8);
    fs::write(&context_path, serde_json::to_vec(&wrong_target).unwrap()).unwrap();
    assert_rejected_workflow_fixture("revalidation-selection", &path);

    fs::write(&context_path, serde_json::to_vec(&refreshed).unwrap()).unwrap();
    let mut invalid_approved: Value =
        serde_json::from_slice(&fs::read(&approved_path).unwrap()).unwrap();
    invalid_approved["schemaVersion"] = json!(3);
    fs::write(
        &approved_path,
        serde_json::to_vec(&invalid_approved).unwrap(),
    )
    .unwrap();
    let mut invalid_selection = approved_selection;
    invalid_selection["findingsSha256"] = json!(ss_ai_review_context::bytes_hash(
        &fs::read(&approved_path).unwrap()
    ));
    fs::write(&path, serde_json::to_vec(&invalid_selection).unwrap()).unwrap();
    assert_rejected_workflow_fixture("revalidation-selection", &path);
}

/// Creates a digest-bound proactor handoff fixture and its authorized journal.
fn proactor_handoff_fixture(directory: &Path) -> (PathBuf, Value) {
    let checkout = directory.join("checkout");
    let review_state = directory.join("review-state");
    fs::create_dir_all(&checkout).unwrap();
    fs::create_dir_all(&review_state).unwrap();
    let claim_message = directory.join("claim-message.md");
    fs::write(&claim_message, "Review claim").unwrap();
    let journal = directory.join("selection-journal.json");
    let journal_value = json!({
        "schemaVersion": 4,
        "sessionId": "session-1",
        "repositoryUrl": "https://github.com/owner/repo",
        "status": "confirmed",
        "tenant": null,
        "target": {"webUrl": "https://github.com/owner/repo/pull/7"},
        "statePath": journal
    });
    fs::write(&journal, serde_json::to_vec(&journal_value).unwrap()).unwrap();
    let handoff = directory.join("proactor-handoff.json");
    let document = json!({
        "schemaVersion": 1,
        "cycleId": "cycle-1",
        "journalPath": journal,
        "checkoutPath": checkout,
        "reviewStatePath": review_state,
        "repositoryUrl": "https://github.com/owner/repo",
        "targetWebUrl": "https://github.com/owner/repo/pull/7",
        "tenant": null,
        "sessionId": "session-1",
        "claimMessagePath": claim_message,
        "selectionMode": "fifo",
        "loopMode": "oneShot",
        "loopInstructionPath": null
    });
    fs::write(&handoff, serde_json::to_vec(&document).unwrap()).unwrap();
    (handoff, document)
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn workflow_input_validates_proactor_handoff_authority() {
    let fixture = ReviewFixture::new();
    let (path, document) = proactor_handoff_fixture(fixture.0.path());
    assert_eq!(
        validate_workflow_fixture("proactor-handoff", &path)["cycleId"],
        "cycle-1"
    );
    assert_strict_workflow_contract("proactor-handoff", &path, &document);

    let journal_path = PathBuf::from(document["journalPath"].as_str().unwrap());
    let mut journal: Value = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    journal["status"] = json!("abandoned");
    fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    assert_rejected_workflow_fixture("proactor-handoff", &path);
}

/// Creates valid prompt and response files for replay-protection assertions.
fn proactor_prompt_fixture(directory: &Path) -> (PathBuf, Value, PathBuf, Value) {
    let (handoff_path, handoff) = proactor_handoff_fixture(directory);
    let decisions =
        Path::new(handoff["reviewStatePath"].as_str().unwrap()).join("proactor-decisions");
    fs::create_dir_all(&decisions).unwrap();
    let presentation_path = decisions.join("decision-1.presentation.md");
    fs::write(&presentation_path, "## Decision\n\nApprove or reject.").unwrap();
    let handoff_bytes = fs::read(&handoff_path).unwrap();
    let presentation_bytes = fs::read(&presentation_path).unwrap();
    let prompt_path = decisions.join("decision-1.prompt.json");
    let prompt = json!({
        "schemaVersion": 1,
        "cycleId": "cycle-1",
        "decisionId": "decision-1",
        "handoffPath": handoff_path,
        "handoffSha256": ss_ai_review_context::bytes_hash(&handoff_bytes),
        "stage": "audit",
        "presentationPath": presentation_path,
        "presentationSha256": ss_ai_review_context::bytes_hash(&presentation_bytes),
        "question": "Approve the decision?",
        "choices": ["Approve", "Reject"],
        "allowFreeform": false
    });
    fs::write(&prompt_path, serde_json::to_vec(&prompt).unwrap()).unwrap();
    let response_path = decisions.join("decision-1.response.json");
    let response = json!({
        "schemaVersion": 1,
        "cycleId": "cycle-1",
        "decisionId": "decision-1",
        "promptPath": prompt_path,
        "promptSha256": ss_ai_review_context::bytes_hash(&fs::read(&prompt_path).unwrap()),
        "presentationSha256": prompt["presentationSha256"],
        "answer": "Approve"
    });
    fs::write(&response_path, serde_json::to_vec(&response).unwrap()).unwrap();
    (prompt_path, prompt, response_path, response)
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn workflow_input_rejects_proactor_prompt_and_response_replay() {
    let fixture = ReviewFixture::new();
    let (prompt_path, prompt, response_path, response) = proactor_prompt_fixture(fixture.0.path());
    assert_eq!(
        validate_workflow_fixture("proactor-user-prompt", &prompt_path)["decisionId"],
        "decision-1"
    );
    assert_strict_workflow_contract("proactor-user-prompt", &prompt_path, &prompt);
    assert_eq!(
        validate_workflow_fixture("proactor-user-response", &response_path)["decisionId"],
        "decision-1"
    );
    assert_strict_workflow_contract("proactor-user-response", &response_path, &response);

    for (field, value) in [
        ("cycleId", json!("cycle-stale")),
        ("decisionId", json!("decision-stale")),
        ("presentationSha256", json!("0".repeat(64))),
        ("promptSha256", json!("0".repeat(64))),
        ("answer", json!("Approve ")),
    ] {
        let mut replay = response.clone();
        replay[field] = value;
        fs::write(&response_path, serde_json::to_vec(&replay).unwrap()).unwrap();
        assert_rejected_workflow_fixture("proactor-user-response", &response_path);
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn workflow_input_tracks_proactor_decision_gates_and_replays() {
    let fixture = ReviewFixture::new();
    let (prompt_a_path, prompt_a, response_a_path, _response_a) =
        proactor_prompt_fixture(fixture.0.path());
    validate_workflow_fixture("proactor-user-prompt", &prompt_a_path);
    validate_workflow_fixture("proactor-user-response", &response_a_path);
    assert_eq!(
        validate_workflow_fixture("proactor-user-response", &response_a_path)["decisionId"],
        "decision-1"
    );

    let decisions = prompt_a_path.parent().unwrap();
    let presentation_b_path = decisions.join("decision-2.presentation.md");
    fs::write(
        &presentation_b_path,
        "## Next decision\n\nApprove the follow-up.",
    )
    .unwrap();
    let prompt_b_path = decisions.join("decision-2.prompt.json");
    let prompt_b = json!({
        "schemaVersion": 1,
        "cycleId": prompt_a["cycleId"],
        "decisionId": "decision-2",
        "handoffPath": prompt_a["handoffPath"],
        "handoffSha256": prompt_a["handoffSha256"],
        "stage": "publication",
        "presentationPath": presentation_b_path,
        "presentationSha256": ss_ai_review_context::bytes_hash(
            &fs::read(&presentation_b_path).unwrap()
        ),
        "question": "Approve the follow-up?",
        "choices": ["Approve", "Reject"],
        "allowFreeform": false
    });
    fs::write(&prompt_b_path, serde_json::to_vec(&prompt_b).unwrap()).unwrap();
    validate_workflow_fixture("proactor-user-prompt", &prompt_b_path);
    assert_rejected_workflow_fixture("proactor-user-response", &response_a_path);

    let response_b_path = decisions.join("decision-2.response.json");
    let response_b = json!({
        "schemaVersion": 1,
        "cycleId": "cycle-1",
        "decisionId": "decision-2",
        "promptPath": prompt_b_path,
        "promptSha256": ss_ai_review_context::bytes_hash(&fs::read(&prompt_b_path).unwrap()),
        "presentationSha256": prompt_b["presentationSha256"],
        "answer": "Approve"
    });
    fs::write(&response_b_path, serde_json::to_vec(&response_b).unwrap()).unwrap();
    validate_workflow_fixture("proactor-user-response", &response_b_path);
    assert_rejected_workflow_fixture("proactor-user-prompt", &prompt_a_path);
}

#[test]
#[cfg_attr(miri, ignore = "requires a native subprocess")]
fn workflow_input_preserves_repository_schedule_order_and_rejects_duplicates() {
    let fixture = ReviewFixture::new();
    let path = fixture.0.path().join("repository-schedule-plan.json");
    let document = json!({
        "schemaVersion": 1,
        "dryRun": true,
        "policyPath": null,
        "repositories": [
            {"repositoryUrl": "https://github.com/owner/first", "tenant": null},
            {"repositoryUrl": "https://dev.azure.com/owner/project/_git/second", "tenant": "tenant"}
        ]
    });
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    assert_eq!(
        validate_workflow_fixture("repository-schedule-plan", &path)["repositoryCount"],
        2
    );
    assert_strict_workflow_contract("repository-schedule-plan", &path, &document);

    let mut duplicate = document.clone();
    duplicate["repositories"] = json!([
        {"repositoryUrl": "https://github.com/owner/first", "tenant": null},
        {"repositoryUrl": "HTTPS://GITHUB.COM/OWNER/FIRST/", "tenant": null}
    ]);
    fs::write(&path, serde_json::to_vec(&duplicate).unwrap()).unwrap();
    assert_rejected_workflow_fixture("repository-schedule-plan", &path);

    let mut invalid = document;
    invalid["repositories"][0]["repositoryUrl"] = json!("https://github.com/owner/first/issues");
    fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert_rejected_workflow_fixture("repository-schedule-plan", &path);
}
