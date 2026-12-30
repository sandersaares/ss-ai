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
use std::sync::{Arc, Barrier};
use std::thread;

use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_review_workflow::proactor::{
    ConsumePendingQuestionOptions, LoopMode, PreparePendingQuestionOptions,
    PrepareProactorHandoffOptions, PrepareRepositoryScheduleOptions, RetirePendingQuestionOptions,
    SelectionMode, consume_pending_question, prepare_pending_question, prepare_proactor_handoff,
    prepare_repository_schedule, retire_pending_question,
};
use ss_ai_runtime::{SystemClock, classification};
use tempfile::tempdir;

/// Creates the confirmed journal and unrelated directories used by handoff tests.
fn setup_cycle(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let checkout = root.join("checkout");
    let review_state = root.join("review-state");
    fs::create_dir_all(&checkout).unwrap();
    fs::create_dir_all(&review_state).unwrap();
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
fn resumed_cycle_rejects_a_mismatched_target_without_advancing_or_releasing_it() {
    let root = tempdir().unwrap();
    let (handoff_path, review_state) = prepare_handoff(root.path());
    let handoff: Value = serde_json::from_slice(&fs::read(&handoff_path).unwrap()).unwrap();
    let journal_path = Path::new(handoff["journalPath"].as_str().unwrap());
    let original_journal = fs::read(journal_path).unwrap();
    let mut observed_journal: Value = serde_json::from_slice(&original_journal).unwrap();
    observed_journal["target"]["webUrl"] = json!("https://github.com/owner/repo/pull/8");
    fs::write(journal_path, serde_json::to_vec(&observed_journal).unwrap()).unwrap();
    let presentation = review_state.join("question.md");
    fs::write(&presentation, "Question").unwrap();

    let error = prepare_pending_question(
        &PreparePendingQuestionOptions {
            handoff_path: &handoff_path,
            presentation_path: &presentation,
        },
        &SystemClock::default(),
    )
    .unwrap_err();

    assert_eq!(
        classification(&error),
        ss_ai_runtime::ErrorKind::InvalidState
    );
    assert_eq!(
        fs::read(journal_path).unwrap(),
        serde_json::to_vec(&observed_journal).unwrap()
    );
    assert!(!review_state.join("pending-question.json").exists());
}

#[test]
fn pending_question_is_single_use_and_bound_to_request_cycle_and_presentation() {
    let root = tempdir().unwrap();
    let (handoff, review_state) = prepare_handoff(root.path());
    let presentation = review_state.join("question.md");
    fs::write(&presentation, "# Decision\n\nApprove?").unwrap();
    let clock = SystemClock::default();
    let pending = prepare_pending_question(
        &PreparePendingQuestionOptions {
            handoff_path: &handoff,
            presentation_path: &presentation,
        },
        &clock,
    )
    .unwrap();
    let pending_path = Path::new(&pending.pending_question_path);
    let record: Value = serde_json::from_slice(&fs::read(pending_path).unwrap()).unwrap();
    assert_eq!(record["requestId"], pending.request_id);
    assert_eq!(record["cycleId"], "cycle-1");
    assert_eq!(record.as_object().unwrap().len(), 4);

    let consumed = consume_pending_question(
        &ConsumePendingQuestionOptions {
            pending_question_path: pending_path,
            request_id: &pending.request_id,
            cycle_id: &pending.cycle_id,
            presentation_sha256: &pending.presentation_sha256,
            answer: "  Approve  ",
        },
        &clock,
    )
    .unwrap();
    assert_eq!(consumed.answer, "  Approve  ");
    assert!(!pending_path.exists());
    assert!(
        consume_pending_question(
            &ConsumePendingQuestionOptions {
                pending_question_path: pending_path,
                request_id: &pending.request_id,
                cycle_id: &pending.cycle_id,
                presentation_sha256: &pending.presentation_sha256,
                answer: "Approve",
            },
            &clock,
        )
        .is_err()
    );
}

#[test]
fn resumed_cycle_preserves_an_unresolved_pending_question() {
    let root = tempdir().unwrap();
    let (handoff, review_state) = prepare_handoff(root.path());
    let presentation = review_state.join("question.md");
    fs::write(&presentation, "Question").unwrap();
    let clock = SystemClock::default();
    let pending = prepare_pending_question(
        &PreparePendingQuestionOptions {
            handoff_path: &handoff,
            presentation_path: &presentation,
        },
        &clock,
    )
    .unwrap();
    let pending_path = Path::new(&pending.pending_question_path);
    let original = fs::read(pending_path).unwrap();

    assert!(
        prepare_pending_question(
            &PreparePendingQuestionOptions {
                handoff_path: &handoff,
                presentation_path: &presentation,
            },
            &clock,
        )
        .is_err()
    );
    assert_eq!(fs::read(pending_path).unwrap(), original);
}

#[test]
fn pending_question_mismatch_retires_before_fresh_request() {
    let root = tempdir().unwrap();
    let (handoff, review_state) = prepare_handoff(root.path());
    let presentation = review_state.join("question.md");
    fs::write(&presentation, "Question").unwrap();
    let clock = SystemClock::default();
    let first = prepare_pending_question(
        &PreparePendingQuestionOptions {
            handoff_path: &handoff,
            presentation_path: &presentation,
        },
        &clock,
    )
    .unwrap();
    assert!(
        consume_pending_question(
            &ConsumePendingQuestionOptions {
                pending_question_path: Path::new(&first.pending_question_path),
                request_id: &first.request_id,
                cycle_id: &first.cycle_id,
                presentation_sha256: "stale-presentation",
                answer: "Yes",
            },
            &clock,
        )
        .is_err()
    );
    assert!(!Path::new(&first.pending_question_path).exists());

    let second = prepare_pending_question(
        &PreparePendingQuestionOptions {
            handoff_path: &handoff,
            presentation_path: &presentation,
        },
        &clock,
    )
    .unwrap();
    assert_ne!(first.request_id, second.request_id);
    retire_pending_question(
        &RetirePendingQuestionOptions {
            pending_question_path: Path::new(&second.pending_question_path),
            request_id: &second.request_id,
            cycle_id: &second.cycle_id,
            presentation_sha256: &second.presentation_sha256,
        },
        &clock,
    )
    .unwrap();
    assert!(!Path::new(&second.pending_question_path).exists());
}

#[test]
fn concurrent_consumption_has_exactly_one_winner() {
    let root = tempdir().unwrap();
    let (handoff, review_state) = prepare_handoff(root.path());
    let presentation = review_state.join("question.md");
    fs::write(&presentation, "Question").unwrap();
    let clock = SystemClock::default();
    let pending = prepare_pending_question(
        &PreparePendingQuestionOptions {
            handoff_path: &handoff,
            presentation_path: &presentation,
        },
        &clock,
    )
    .unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let spawn = || {
        let barrier = Arc::clone(&barrier);
        let path = pending.pending_question_path.clone();
        let request_id = pending.request_id.clone();
        let cycle_id = pending.cycle_id.clone();
        let presentation_sha256 = pending.presentation_sha256.clone();
        thread::spawn(move || {
            barrier.wait();
            consume_pending_question(
                &ConsumePendingQuestionOptions {
                    pending_question_path: Path::new(&path),
                    request_id: &request_id,
                    cycle_id: &cycle_id,
                    presentation_sha256: &presentation_sha256,
                    answer: "Yes",
                },
                &SystemClock::default(),
            )
        })
    };
    let first = spawn();
    let second = spawn();
    let results = [first.join().unwrap(), second.join().unwrap()];
    let successes = results.into_iter().flatten().count();
    assert_eq!(successes, 1);
}

#[test]
fn stale_replay_does_not_retire_a_newer_question() {
    let root = tempdir().unwrap();
    let (handoff, review_state) = prepare_handoff(root.path());
    let presentation = review_state.join("question.md");
    fs::write(&presentation, "Question").unwrap();
    let clock = SystemClock::default();
    let first = prepare_pending_question(
        &PreparePendingQuestionOptions {
            handoff_path: &handoff,
            presentation_path: &presentation,
        },
        &clock,
    )
    .unwrap();
    retire_pending_question(
        &RetirePendingQuestionOptions {
            pending_question_path: Path::new(&first.pending_question_path),
            request_id: &first.request_id,
            cycle_id: &first.cycle_id,
            presentation_sha256: &first.presentation_sha256,
        },
        &clock,
    )
    .unwrap();
    let second = prepare_pending_question(
        &PreparePendingQuestionOptions {
            handoff_path: &handoff,
            presentation_path: &presentation,
        },
        &clock,
    )
    .unwrap();

    assert!(
        consume_pending_question(
            &ConsumePendingQuestionOptions {
                pending_question_path: Path::new(&second.pending_question_path),
                request_id: &first.request_id,
                cycle_id: &first.cycle_id,
                presentation_sha256: &first.presentation_sha256,
                answer: "No",
            },
            &clock,
        )
        .is_err()
    );
    assert!(Path::new(&second.pending_question_path).exists());
}

#[test]
fn retirement_rejects_an_arbitrary_regular_file_without_deleting_it() {
    let root = tempdir().unwrap();
    let path = root.path().join("pending-question.json");
    fs::write(&path, b"not a pending question").unwrap();

    assert!(
        retire_pending_question(
            &RetirePendingQuestionOptions {
                pending_question_path: &path,
                request_id: "request",
                cycle_id: "cycle",
                presentation_sha256: "digest",
            },
            &SystemClock::default(),
        )
        .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), b"not a pending question");
}
