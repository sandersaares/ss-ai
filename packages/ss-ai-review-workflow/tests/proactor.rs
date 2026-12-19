//! Exercises native proactor envelope materialization and decision correlation.
#![allow(
    clippy::indexing_slicing,
    reason = "Tests index fixed, explicitly constructed JSON fixtures"
)]
#![allow(
    clippy::assertions_on_result_states,
    reason = "Negative command-contract checks only require rejection"
)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_review_workflow::proactor::{
    LoopMode, PrepareProactorHandoffOptions, PrepareProactorPromptOptions,
    PrepareRepositoryScheduleOptions, RecordProactorResponseOptions, SelectionMode,
    prepare_proactor_handoff, prepare_proactor_prompt, prepare_repository_schedule,
    record_proactor_response,
};
use ss_ai_runtime::{SystemClock, classification};
use tempfile::tempdir;

/// Creates the confirmed journal and unrelated directories used by handoff tests.
fn setup_cycle(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let checkout = root.join("checkout");
    let review_state = root.join("review-state");
    let decisions = review_state.join("proactor-decisions");
    fs::create_dir_all(&checkout).unwrap();
    fs::create_dir_all(&decisions).unwrap();
    let journal = root.join("selection-journal.json");
    write_journal(&journal, 4, "confirmed");
    let claim = root.join("claim-message.md");
    fs::write(&claim, "Reserve this pull request.").unwrap();
    (journal, checkout, review_state, claim)
}

/// Persists the typed subset of a confirmed v4 selection journal.
fn write_journal(path: &Path, schema_version: u32, status: &str) {
    fs::write(
        path,
        serde_json::to_vec_pretty(&json!({
            "schemaVersion": schema_version,
            "sessionId": "session-1",
            "repositoryUrl": "https://github.com/owner/repo",
            "status": status,
            "tenant": null,
            "target": {"webUrl": "https://github.com/owner/repo/pull/7"},
            "claim": {"id": "claim-1"},
            "statePath": path
        }))
        .unwrap(),
    )
    .unwrap();
}

/// Produces one handoff for decision tests.
fn prepare_handoff(root: &Path) -> (PathBuf, PathBuf) {
    let (journal, checkout, review_state, claim) = setup_cycle(root);
    let handoff = root.join("handoff.json");
    prepare_proactor_handoff(
        &PrepareProactorHandoffOptions {
            journal_path: &journal,
            checkout_path: &checkout,
            review_state_path: &review_state,
            cycle_id: "cycle-1",
            claim_message_path: &claim,
            selection_mode: SelectionMode::Fifo,
            loop_mode: LoopMode::OneShot,
            loop_instruction_path: None,
            output_path: &handoff,
        },
        &SystemClock::default(),
    )
    .unwrap();
    (handoff, review_state)
}

#[test]
fn prepare_repository_schedule_persists_ordered_github_and_ado_entries() {
    let root = tempdir().unwrap();
    let output = root.path().join("schedule.json");
    let policy = root.path().join("policy.md");
    fs::write(&policy, "Policy").unwrap();
    let repositories = vec![
        "https://github.com/owner/repo".to_owned(),
        "https://dev.azure.com/org/project/_git/repo".to_owned(),
    ];
    let overrides = vec![(repositories[1].clone(), "repository-tenant".to_owned())];
    let result = prepare_repository_schedule(
        &PrepareRepositoryScheduleOptions {
            output_path: &output,
            repositories: &repositories,
            tenant: Some("shared-tenant"),
            repository_tenants: &overrides,
            dry_run: true,
            policy_path: Some(&policy),
        },
        &SystemClock::default(),
    )
    .unwrap();
    let bytes = fs::read(&output).unwrap();
    let schedule: Value = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(result.sha256, bytes_hash(&bytes));
    assert_eq!(result.repository_count, 2);
    assert_eq!(schedule["dryRun"], true);
    assert_eq!(
        schedule["repositories"][0]["repositoryUrl"],
        repositories[0]
    );
    assert_eq!(schedule["repositories"][0]["tenant"], Value::Null);
    assert_eq!(schedule["repositories"][1]["tenant"], "repository-tenant");
}

#[test]
fn prepare_repository_schedule_rejects_invalid_duplicate_and_unlisted_tenant_inputs() {
    let root = tempdir().unwrap();
    let output = root.path().join("schedule.json");
    let clock = SystemClock::default();
    let duplicate = vec![
        "https://github.com/Owner/Repo".to_owned(),
        "https://GITHUB.COM/owner/repo/".to_owned(),
    ];
    assert_eq!(
        classification(
            &prepare_repository_schedule(
                &PrepareRepositoryScheduleOptions {
                    output_path: &output,
                    repositories: &duplicate,
                    tenant: None,
                    repository_tenants: &[],
                    dry_run: false,
                    policy_path: None,
                },
                &clock,
            )
            .unwrap_err()
        ),
        ss_ai_runtime::ErrorKind::InvalidInput
    );
    assert!(
        prepare_repository_schedule(
            &PrepareRepositoryScheduleOptions {
                output_path: &output,
                repositories: &["http://github.com/owner/repo".to_owned()],
                tenant: None,
                repository_tenants: &[],
                dry_run: false,
                policy_path: None,
            },
            &clock,
        )
        .is_err()
    );
    assert!(
        prepare_repository_schedule(
            &PrepareRepositoryScheduleOptions {
                output_path: &output,
                repositories: &["https://github.com/owner/repo".to_owned()],
                tenant: None,
                repository_tenants: &[(
                    "https://dev.azure.com/org/project/_git/repo".to_owned(),
                    "tenant".to_owned(),
                )],
                dry_run: false,
                policy_path: None,
            },
            &clock,
        )
        .is_err()
    );
    assert!(
        prepare_repository_schedule(
            &PrepareRepositoryScheduleOptions {
                output_path: &output,
                repositories: &["https://github.com/owner/repo".to_owned()],
                tenant: None,
                repository_tenants: &[],
                dry_run: false,
                policy_path: Some(&root.path().join("missing.md")),
            },
            &clock,
        )
        .is_err()
    );
}

#[test]
fn prepare_proactor_handoff_derives_confirmed_journal_identity() {
    let root = tempdir().unwrap();
    let (handoff_path, _) = prepare_handoff(root.path());
    let handoff: Value = serde_json::from_slice(&fs::read(&handoff_path).unwrap()).unwrap();

    assert_eq!(handoff["schemaVersion"], 1);
    assert_eq!(handoff["repositoryUrl"], "https://github.com/owner/repo");
    assert_eq!(
        handoff["targetWebUrl"],
        "https://github.com/owner/repo/pull/7"
    );
    assert_eq!(handoff["sessionId"], "session-1");
    assert_eq!(handoff["selectionMode"], "fifo");
    assert_eq!(handoff["loopMode"], "oneShot");
}

#[test]
fn prepare_proactor_handoff_rejects_incompatible_unconfirmed_and_stale_journals() {
    let root = tempdir().unwrap();
    let (journal, checkout, review_state, claim) = setup_cycle(root.path());
    let output = root.path().join("handoff.json");
    let clock = SystemClock::default();
    for (version, status) in [(3, "confirmed"), (4, "claimed")] {
        write_journal(&journal, version, status);
        assert!(
            prepare_proactor_handoff(
                &PrepareProactorHandoffOptions {
                    journal_path: &journal,
                    checkout_path: &checkout,
                    review_state_path: &review_state,
                    cycle_id: "cycle-1",
                    claim_message_path: &claim,
                    selection_mode: SelectionMode::Fifo,
                    loop_mode: LoopMode::OneShot,
                    loop_instruction_path: None,
                    output_path: &output,
                },
                &clock,
            )
            .is_err()
        );
    }
    write_journal(&journal, 4, "confirmed");
    let mut stale: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    stale["statePath"] = json!(root.path().join("other.json"));
    fs::write(&journal, serde_json::to_vec(&stale).unwrap()).unwrap();
    assert!(
        prepare_proactor_handoff(
            &PrepareProactorHandoffOptions {
                journal_path: &journal,
                checkout_path: &checkout,
                review_state_path: &review_state,
                cycle_id: "cycle-1",
                claim_message_path: &claim,
                selection_mode: SelectionMode::Fifo,
                loop_mode: LoopMode::OneShot,
                loop_instruction_path: None,
                output_path: &output,
            },
            &clock,
        )
        .is_err()
    );
}

#[test]
fn prepare_prompt_and_record_response_consume_and_replay_exact_decision() {
    let root = tempdir().unwrap();
    let (handoff, review_state) = prepare_handoff(root.path());
    let decisions = review_state.join("proactor-decisions");
    let presentation = decisions.join("decision-1.presentation.md");
    fs::write(&presentation, "# Decision\n\nApprove?").unwrap();
    let clock = SystemClock::default();
    let prompt = prepare_proactor_prompt(
        &PrepareProactorPromptOptions {
            handoff_path: &handoff,
            decision_id: "decision-1",
            stage: "publication",
            presentation_path: &presentation,
            question: "Approve?",
            choices: &["Approve".to_owned(), "Reject".to_owned()],
            allow_freeform: false,
            output_path: None,
        },
        &clock,
    )
    .unwrap();
    let state: Value =
        serde_json::from_slice(&fs::read(decisions.join("state.json")).unwrap()).unwrap();
    assert_eq!(state["pending"]["decisionId"], "decision-1");
    let repeated = prepare_proactor_prompt(
        &PrepareProactorPromptOptions {
            handoff_path: &handoff,
            decision_id: "decision-1",
            stage: "publication",
            presentation_path: &presentation,
            question: "Approve?",
            choices: &["Approve".to_owned(), "Reject".to_owned()],
            allow_freeform: false,
            output_path: None,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(repeated.prompt_sha256, prompt.prompt_sha256);

    let response = record_proactor_response(
        &RecordProactorResponseOptions {
            prompt_path: Path::new(&prompt.prompt_path),
            answer: " Approve ",
            output_path: None,
        },
        &clock,
    )
    .unwrap();
    let consumed: Value =
        serde_json::from_slice(&fs::read(decisions.join("state.json")).unwrap()).unwrap();
    assert_eq!(consumed["pending"], Value::Null);
    assert_eq!(consumed["lastConsumed"]["decisionId"], "decision-1");
    assert_eq!(response.decision_id, "decision-1");
    let replay = record_proactor_response(
        &RecordProactorResponseOptions {
            prompt_path: Path::new(&prompt.prompt_path),
            answer: "Approve",
            output_path: None,
        },
        &clock,
    )
    .unwrap();
    assert_eq!(replay.response_sha256, response.response_sha256);
    assert!(
        record_proactor_response(
            &RecordProactorResponseOptions {
                prompt_path: Path::new(&prompt.prompt_path),
                answer: "Reject",
                output_path: None,
            },
            &clock,
        )
        .is_err()
    );
}

#[test]
fn prepare_prompt_rejects_pending_conflict_and_invalid_layout() {
    let root = tempdir().unwrap();
    let (handoff, review_state) = prepare_handoff(root.path());
    let decisions = review_state.join("proactor-decisions");
    let first = decisions.join("decision-1.presentation.md");
    fs::write(&first, "Question").unwrap();
    let clock = SystemClock::default();
    prepare_proactor_prompt(
        &PrepareProactorPromptOptions {
            handoff_path: &handoff,
            decision_id: "decision-1",
            stage: "publication",
            presentation_path: &first,
            question: "Question?",
            choices: &["Yes".to_owned()],
            allow_freeform: false,
            output_path: None,
        },
        &clock,
    )
    .unwrap();
    let second = decisions.join("decision-2.presentation.md");
    fs::write(&second, "Question").unwrap();
    assert!(
        prepare_proactor_prompt(
            &PrepareProactorPromptOptions {
                handoff_path: &handoff,
                decision_id: "decision-2",
                stage: "publication",
                presentation_path: &second,
                question: "Question?",
                choices: &["Yes".to_owned()],
                allow_freeform: false,
                output_path: None,
            },
            &clock,
        )
        .is_err()
    );
    assert!(
        prepare_proactor_prompt(
            &PrepareProactorPromptOptions {
                handoff_path: &handoff,
                decision_id: "../escape",
                stage: "publication",
                presentation_path: &first,
                question: "Question?",
                choices: &["Yes".to_owned()],
                allow_freeform: false,
                output_path: None,
            },
            &clock,
        )
        .is_err()
    );
    assert!(
        prepare_proactor_prompt(
            &PrepareProactorPromptOptions {
                handoff_path: &handoff,
                decision_id: "decision-3",
                stage: "publication",
                presentation_path: &root.path().join("wrong.md"),
                question: "Question?",
                choices: &[],
                allow_freeform: false,
                output_path: None,
            },
            &clock,
        )
        .is_err()
    );
}

#[test]
fn consumed_prompt_identifiers_cannot_reopen_older_decisions() {
    let root = tempdir().unwrap();
    let (handoff, review_state) = prepare_handoff(root.path());
    let decisions = review_state.join("proactor-decisions");
    let first_presentation = decisions.join("decision-1.presentation.md");
    let second_presentation = decisions.join("decision-2.presentation.md");
    fs::write(&first_presentation, "First question").unwrap();
    fs::write(&second_presentation, "Second question").unwrap();
    let clock = SystemClock::default();
    let first = prepare_proactor_prompt(
        &PrepareProactorPromptOptions {
            handoff_path: &handoff,
            decision_id: "decision-1",
            stage: "publication",
            presentation_path: &first_presentation,
            question: "First?",
            choices: &["Yes".to_owned()],
            allow_freeform: false,
            output_path: None,
        },
        &clock,
    )
    .unwrap();
    record_proactor_response(
        &RecordProactorResponseOptions {
            prompt_path: Path::new(&first.prompt_path),
            answer: "Yes",
            output_path: None,
        },
        &clock,
    )
    .unwrap();
    let second = prepare_proactor_prompt(
        &PrepareProactorPromptOptions {
            handoff_path: &handoff,
            decision_id: "decision-2",
            stage: "publication",
            presentation_path: &second_presentation,
            question: "Second?",
            choices: &["Yes".to_owned()],
            allow_freeform: false,
            output_path: None,
        },
        &clock,
    )
    .unwrap();
    record_proactor_response(
        &RecordProactorResponseOptions {
            prompt_path: Path::new(&second.prompt_path),
            answer: "Yes",
            output_path: None,
        },
        &clock,
    )
    .unwrap();

    assert!(
        prepare_proactor_prompt(
            &PrepareProactorPromptOptions {
                handoff_path: &handoff,
                decision_id: "decision-1",
                stage: "publication",
                presentation_path: &first_presentation,
                question: "First?",
                choices: &["Yes".to_owned()],
                allow_freeform: false,
                output_path: None,
            },
            &clock,
        )
        .is_err()
    );
    assert!(
        record_proactor_response(
            &RecordProactorResponseOptions {
                prompt_path: Path::new(&first.prompt_path),
                answer: "Yes",
                output_path: None,
            },
            &clock,
        )
        .is_err()
    );
    let state: Value =
        serde_json::from_slice(&fs::read(decisions.join("state.json")).unwrap()).unwrap();
    assert_eq!(state["schemaVersion"], 2);
    assert_eq!(
        state["consumedPromptIds"],
        json!(["decision-1", "decision-2"])
    );
}

#[test]
fn record_response_enforces_external_answer_and_immutable_presentation() {
    let root = tempdir().unwrap();
    let (handoff, review_state) = prepare_handoff(root.path());
    let decisions = review_state.join("proactor-decisions");
    let presentation = decisions.join("decision-1.presentation.md");
    fs::write(&presentation, "Question").unwrap();
    let clock = SystemClock::default();
    let prompt = prepare_proactor_prompt(
        &PrepareProactorPromptOptions {
            handoff_path: &handoff,
            decision_id: "decision-1",
            stage: "publication",
            presentation_path: &presentation,
            question: "Question?",
            choices: &["Yes".to_owned()],
            allow_freeform: false,
            output_path: None,
        },
        &clock,
    )
    .unwrap();
    for answer in ["", "[Skipped by user]", "No"] {
        assert!(
            record_proactor_response(
                &RecordProactorResponseOptions {
                    prompt_path: Path::new(&prompt.prompt_path),
                    answer,
                    output_path: None,
                },
                &clock,
            )
            .is_err()
        );
    }
    fs::write(&presentation, "Changed").unwrap();
    assert!(
        record_proactor_response(
            &RecordProactorResponseOptions {
                prompt_path: Path::new(&prompt.prompt_path),
                answer: "Yes",
                output_path: None,
            },
            &clock,
        )
        .is_err()
    );
}

#[test]
fn record_response_accepts_freeform_answer_when_enabled() {
    let root = tempdir().unwrap();
    let (handoff, review_state) = prepare_handoff(root.path());
    let presentation = review_state
        .join("proactor-decisions")
        .join("decision-freeform.presentation.md");
    fs::write(&presentation, "Describe the chosen action.").unwrap();
    let clock = SystemClock::default();
    let prompt = prepare_proactor_prompt(
        &PrepareProactorPromptOptions {
            handoff_path: &handoff,
            decision_id: "decision-freeform",
            stage: "publication",
            presentation_path: &presentation,
            question: "Describe the chosen action.",
            choices: &[],
            allow_freeform: true,
            output_path: None,
        },
        &clock,
    )
    .unwrap();
    let response = record_proactor_response(
        &RecordProactorResponseOptions {
            prompt_path: Path::new(&prompt.prompt_path),
            answer: "  Wait for the user to reopen the review.  ",
            output_path: None,
        },
        &clock,
    )
    .unwrap();

    assert_eq!(response.decision_id, "decision-freeform");
    let persisted: Value =
        serde_json::from_slice(&fs::read(response.response_path).unwrap()).unwrap();
    assert_eq!(
        persisted["answer"],
        "  Wait for the user to reopen the review.  "
    );
}
