//! Exercises Batch 2 leaf assignments and authority-bound learning contracts.

#![expect(
    clippy::indexing_slicing,
    reason = "The integration fixtures inspect fixed controlled JSON and one-item records"
)]
#![expect(
    clippy::assertions_on_result_states,
    reason = "Contract rejection tests explicitly distinguish accepted and rejected inputs"
)]

use std::fs;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_review_workflow::focus_area_leaf::{
    self, CategorizationChapterSpec, ChapterCategorizationAssignment,
    PrepareReferenceExpansionOptions, PrepareVerificationFinalizerOptions,
    PrepareVerificationShardsOptions, ReferenceExpansionAssignment, VerificationShardMode,
};
use ss_ai_review_workflow::learning::{
    self, ApprovedLearningChange, ApprovedLearningPlan, LearningProposal, LearningProposals,
    LearningSourceKind,
};
use ss_ai_runtime::SystemClock;
use tempfile::Builder;

struct Fixture {
    directory: tempfile::TempDir,
    state: PathBuf,
    skill: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = Builder::new().prefix("ss-ai-batch2-").tempdir().unwrap();
        let state = directory.path().join("generation-test");
        let skill = directory.path().join("skill");
        fs::create_dir_all(state.join("instruction-set-source")).unwrap();
        fs::create_dir_all(state.join("instruction-set-raw")).unwrap();
        fs::create_dir_all(state.join("leaf-assignments")).unwrap();
        fs::create_dir_all(state.join("focus-area-parts")).unwrap();
        fs::create_dir_all(skill.join("data-guides")).unwrap();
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
        fs::write(skill.join("data-guides/focus-areas.md"), "# Focus areas\n").unwrap();
        fs::write(
            state.join("instruction-source-snapshot.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "sourceDirectory": state.join("instruction-set-source"),
                "roots": [],
                "externalFileCount": 0,
                "skillFileCount": 0,
                "repositoryFileCount": 0,
                "userInstructionsOnly": true,
                "snapshotIdentity": "snapshot"
            }))
            .unwrap(),
        )
        .unwrap();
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
            skill,
        }
    }

    fn write_map(&self, category_count: usize) {
        let categories: Vec<_> = (0..category_count)
            .map(|index| json!({"id": format!("category-{index}"), "title": format!("Category {index}")}))
            .collect();
        let chapters: Vec<_> = (0..category_count)
            .map(|index| {
                json!({
                    "id": format!("chapter-{index}"),
                    "categoryId": format!("category-{index}"),
                    "content": span(1, 1),
                    "sources": [span(1, 1)],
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
                "schemaVersion": 1,
                "categories": categories,
                "chapters": chapters
            }))
            .unwrap(),
        )
        .unwrap();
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

#[test]
fn reference_leaf_binds_registered_reference_and_rejects_unknown_ids() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let options = PrepareReferenceExpansionOptions {
        preparation_state: &fixture.state,
        reference_id: "ref-1",
        skill_root: &fixture.skill,
        output_path: &fixture.state.join("reference-result.json"),
    };
    let prepared = focus_area_leaf::prepare_reference_expansion(&options, &clock).unwrap();
    let path = Path::new(prepared["assignmentPath"].as_str().unwrap());
    let assignment: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(assignment["referenceId"], "ref-1");
    assert_eq!(assignment["generationId"], "generation-test");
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
fn chapter_validator_rejects_bounds_duplicates_unknown_references_and_escape() {
    let fixture = Fixture::new();
    let clock = SystemClock::default();
    let assignment_path = fixture.state.join("chapter.assignment.json");
    let valid = ChapterCategorizationAssignment {
        schema_version: 1,
        generation_id: "generation-test".to_owned(),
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
            .join("data-guides/focus-areas.md")
            .to_string_lossy()
            .into_owned(),
        chapters: vec![CategorizationChapterSpec {
            chapter_id: "chapter-1".to_owned(),
            source_path: "guide.md".to_owned(),
            start_line: NonZeroU64::new(1).unwrap(),
            end_line: NonZeroU64::new(3).unwrap(),
            frontmatter: None,
            enclosing_scope_declarations: Vec::new(),
            reference_ids: vec!["ref-1".to_owned()],
        }],
    };
    fs::write(&assignment_path, serde_json::to_vec(&valid).unwrap()).unwrap();
    let result = focus_area_leaf::validate_chapter_categorization(
        &fixture.state,
        &assignment_path,
        &fixture.skill,
        &clock,
    )
    .unwrap();
    assert_eq!(result["chapterCount"], 1);

    for mutation in 0..4 {
        let mut invalid = serde_json::from_value::<ChapterCategorizationAssignment>(
            serde_json::to_value(&valid).unwrap(),
        )
        .unwrap();
        match mutation {
            0 => invalid.chapters[0].end_line = NonZeroU64::new(4).unwrap(),
            1 => invalid.chapters.push(CategorizationChapterSpec {
                chapter_id: "chapter-1".to_owned(),
                source_path: "guide.md".to_owned(),
                start_line: NonZeroU64::MIN,
                end_line: NonZeroU64::MIN,
                frontmatter: None,
                enclosing_scope_declarations: Vec::new(),
                reference_ids: Vec::new(),
            }),
            2 => invalid.chapters[0].reference_ids = vec!["missing".to_owned()],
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
                &clock,
            )
            .is_err()
        );
    }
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
                selection_path: None,
                offset: 0,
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
            "schemaVersion": 1,
            "mapSha256": digest,
            "categoryIds": ["category-1", "category-3"]
        }),
    );
    let result = focus_area_leaf::prepare_verification_shards(
        &PrepareVerificationShardsOptions {
            preparation_state: &fixture.state,
            map_path: &fixture.state.join("focus-area-map.json"),
            skill_root: &fixture.skill,
            selection_path: Some(&selection),
            offset: 0,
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
            selection_path: Some(&selection),
            offset: 0,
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
            selection_path: Some(&selection),
            offset: 1,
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
            "schemaVersion": 1,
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
                selection_path: Some(&selection),
                offset: 0,
                limit: NonZeroUsize::new(16).unwrap(),
                max_bytes: 65_536,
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
            "schemaVersion": 1,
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
            "schemaVersion": 1,
            "generationId": "generation-test",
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

fn learning_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let directory = Builder::new().prefix("ss-ai-learning-").tempdir().unwrap();
    let session = directory.path().join("session");
    let source = session.join("instruction-set-source");
    let repository = directory.path().join("repository");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(repository.join(".git")).unwrap();
    fs::write(
        repository.join("AGENTS.md"),
        "Keep review findings actionable.\n",
    )
    .unwrap();
    let snapshot = session.join("instruction-source-snapshot.json");
    fs::write(
        &snapshot,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "sourceDirectory": source,
            "roots": [{
                "path": repository,
                "prefix": "configured",
                "fileCount": 1
            }],
            "externalFileCount": 1,
            "skillFileCount": 0,
            "repositoryFileCount": 0,
            "userInstructionsOnly": false,
            "snapshotIdentity": "learning-snapshot"
        }))
        .unwrap(),
    )
    .unwrap();
    let proposals = LearningProposals {
        schema_version: 1,
        session_state: session.to_string_lossy().into_owned(),
        source_snapshot_path: snapshot.to_string_lossy().into_owned(),
        snapshot_identity: "learning-snapshot".to_owned(),
        reviewed_repository_path: Some(repository.to_string_lossy().into_owned()),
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
