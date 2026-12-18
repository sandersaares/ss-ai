//! Exercises the closed Phase 2B dispatch-ledger state machine.
#![allow(
    clippy::assertions_on_result_states,
    clippy::indexing_slicing,
    reason = "Tests explicitly assert command rejection behavior"
)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use ohno::AppError;
use serde_json::{Value, json};
use ss_ai_review_context::bytes_hash;
use ss_ai_review_workflow::dispatch_ledger::{
    self, ClaimItem, DispatchBinding, DispatchPool, DispatchState, DurableClaim,
};
use ss_ai_runtime::{Clock, ErrorKind, LockMode, ResourceLock, classification};
use tempfile::TempDir;

struct TestClock;

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        "2026-12-16T19:00:00Z".parse().unwrap()
    }

    fn wait(&self, _duration: Duration) -> Result<(), AppError> {
        Ok(())
    }
}

fn authority(directory: &Path) -> std::path::PathBuf {
    let path = directory.join("manifest.json");
    fs::write(&path, br#"{"schemaVersion":4,"authority":"reviewers"}"#).unwrap();
    path
}

fn item(index: usize) -> ClaimItem {
    ClaimItem {
        attempt_key: format!("review-{index:03}-attempt-001"),
        work_item_key: format!("review-{index:03}"),
        assignment_path: format!("C:\\review\\{index:03}\\assignment.json"),
    }
}

#[test]
fn initialize_rejects_zero_concurrency_without_creating_a_ledger() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    let ledger_path = dispatch_ledger::ledger_path_for_pool(DispatchPool::Writeups, &manifest);

    let error =
        dispatch_ledger::initialize(DispatchPool::Writeups, &manifest, None, Some(0), &TestClock)
            .unwrap_err();

    assert_eq!(classification(&error), ErrorKind::InvalidInput);
    assert!(error.to_string().contains("greater than zero"));
    assert!(!ledger_path.exists());
}

#[test]
fn phase_two_external_pools_enforce_capacity_and_reconcile_bindings() {
    for pool in [DispatchPool::FilterGroups, DispatchPool::Writeups] {
        let temporary = TempDir::new().unwrap();
        let manifest = authority(temporary.path());
        dispatch_ledger::initialize(pool, &manifest, None, Some(1), &TestClock).unwrap();
        let first = item(1);
        let second = item(2);
        let batch = dispatch_ledger::commit_claim_batch(
            pool,
            &manifest,
            std::slice::from_ref(&first),
            &[],
            Some(1),
            &TestClock,
        )
        .unwrap();
        dispatch_ledger::bind(
            pool,
            &manifest,
            &batch.claim_batch_id,
            &batch.receipt_sha256,
            &[DispatchBinding {
                attempt_key: first.attempt_key.clone(),
                agent_id: "agent-001".to_owned(),
                runtime_name: Some(first.attempt_key.clone()),
            }],
            None,
            &TestClock,
        )
        .unwrap();
        let error = dispatch_ledger::commit_claim_batch(
            pool,
            &manifest,
            &[second],
            &[durable(&first)],
            Some(1),
            &TestClock,
        )
        .err()
        .unwrap();
        assert_eq!(classification(&error), ErrorKind::InvalidInput);
        let completed = HashSet::from([first.work_item_key.clone()]);
        dispatch_ledger::reconcile(
            pool,
            &manifest,
            &completed,
            &HashMap::new(),
            &[durable(&first)],
            None,
            None,
            true,
            &TestClock,
        )
        .unwrap();
        let validation = dispatch_ledger::validate(pool, &manifest, &TestClock).unwrap();
        assert_eq!(validation["occupiedSlots"], 0);
        let action = dispatch_ledger::plan_external_pool(
            pool,
            &dispatch_ledger::open_reconciled(pool, &manifest, &[durable(&first)], &TestClock)
                .unwrap(),
            &json!({"allComplete":true,"counts":{}}),
            None,
        )
        .unwrap();
        assert!(matches!(
            action,
            dispatch_ledger::NextAction::PhaseComplete { .. }
        ));
    }
}

fn durable(item: &ClaimItem) -> DurableClaim {
    DurableClaim {
        attempt_key: item.attempt_key.clone(),
        work_item_key: item.work_item_key.clone(),
        assignment_path: item.assignment_path.clone(),
        claimed_at_utc: "2026-12-16T19:00:00Z".to_owned(),
    }
}

fn classification_pass(directory: &Path, pass_id: &str) -> std::path::PathBuf {
    let pass = directory.join(pass_id);
    fs::create_dir_all(&pass).unwrap();
    let manifest = pass.join("manifest.json");
    let bytes = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "passId": pass_id,
        "kind": "classification-shards"
    }))
    .unwrap();
    fs::write(&manifest, &bytes).unwrap();
    fs::write(
        directory.join("active-pass.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "passNumber": 1,
            "passId": pass_id,
            "manifestPath": manifest,
            "manifestSha256": bytes_hash(&bytes),
            "decisionsPath": directory.join("audit-decisions.json")
        }))
        .unwrap(),
    )
    .unwrap();
    manifest
}

#[test]
fn classification_ledger_preserves_occupancy_across_multiple_passes() {
    let temporary = TempDir::new().unwrap();
    let pass1 = classification_pass(temporary.path(), "pass-001");
    dispatch_ledger::initialize(
        DispatchPool::ClassificationShards,
        &pass1,
        Some("pass-001"),
        Some(2),
        &TestClock,
    )
    .unwrap();
    let first = ClaimItem {
        attempt_key: "shard-001-attempt-001".to_owned(),
        work_item_key: "pass-001:shard-001".to_owned(),
        assignment_path: temporary
            .path()
            .join("pass1-assignment.json")
            .to_string_lossy()
            .into_owned(),
    };
    let first_batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::ClassificationShards,
        &pass1,
        std::slice::from_ref(&first),
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::bind(
        DispatchPool::ClassificationShards,
        &pass1,
        &first_batch.claim_batch_id,
        &first_batch.receipt_sha256,
        &[DispatchBinding {
            attempt_key: first.attempt_key.clone(),
            agent_id: "agent-pass1".to_owned(),
            runtime_name: Some(first.attempt_key.clone()),
        }],
        None,
        &TestClock,
    )
    .unwrap();

    let pass2 = classification_pass(temporary.path(), "pass-002");
    dispatch_ledger::activate_classification_pass(&pass2, "pass-002", None, &TestClock).unwrap();
    let stale = dispatch_ledger::bind(
        DispatchPool::ClassificationShards,
        &pass2,
        &first_batch.claim_batch_id,
        &first_batch.receipt_sha256,
        &[DispatchBinding {
            attempt_key: first.attempt_key,
            agent_id: "agent-pass1".to_owned(),
            runtime_name: None,
        }],
        None,
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(classification(&stale), ErrorKind::StaleState);
    let second = ClaimItem {
        attempt_key: "shard-001-attempt-002".to_owned(),
        work_item_key: "pass-002:shard-001".to_owned(),
        assignment_path: temporary
            .path()
            .join("pass2-assignment.json")
            .to_string_lossy()
            .into_owned(),
    };
    dispatch_ledger::commit_claim_batch(
        DispatchPool::ClassificationShards,
        &pass2,
        &[second],
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();

    let pass3 = classification_pass(temporary.path(), "pass-003");
    dispatch_ledger::activate_classification_pass(&pass3, "pass-003", None, &TestClock).unwrap();
    let ledger = dispatch_ledger::open_reconciled(
        DispatchPool::ClassificationShards,
        &pass3,
        &[],
        &TestClock,
    )
    .unwrap();
    assert_eq!(ledger.batches.len(), 2);
    assert_eq!(
        ledger
            .attempts
            .iter()
            .filter(|attempt| attempt.state.occupies_slot())
            .count(),
        2
    );
    assert_eq!(dispatch_ledger::capacity(&ledger)["availableSlots"], 0);
    assert!(
        dispatch_ledger::validate_claim_authorization(
            DispatchPool::ClassificationShards,
            &pass3,
            &[],
            Some(1),
            &TestClock,
        )
        .is_err()
    );
}

#[test]
fn zero_shard_classification_completes_only_without_cumulative_occupancy() {
    let temporary = TempDir::new().unwrap();
    let manifest = classification_pass(temporary.path(), "pass-001");
    let ledger = dispatch_ledger::initialize(
        DispatchPool::ClassificationShards,
        &manifest,
        Some("pass-001"),
        None,
        &TestClock,
    )
    .unwrap();
    let complete = json!({
        "passId": "pass-001",
        "shardCount": 0,
        "isComplete": true,
        "remainingCount": 0,
        "auditFindingIds": []
    });
    assert_eq!(
        serde_json::to_value(
            dispatch_ledger::plan_classification(&ledger, &complete, None).unwrap()
        )
        .unwrap()["nextAction"],
        "PhaseComplete"
    );

    let item = ClaimItem {
        attempt_key: "retired-attempt".to_owned(),
        work_item_key: "pass-001:shard-001".to_owned(),
        assignment_path: temporary
            .path()
            .join("retired-assignment.json")
            .to_string_lossy()
            .into_owned(),
    };
    dispatch_ledger::commit_claim_batch(
        DispatchPool::ClassificationShards,
        &manifest,
        &[item],
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();
    let occupied = dispatch_ledger::open_reconciled(
        DispatchPool::ClassificationShards,
        &manifest,
        &[],
        &TestClock,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(
            dispatch_ledger::plan_classification(&occupied, &complete, None).unwrap()
        )
        .unwrap()["nextAction"],
        "NeedReconciliation"
    );
}

#[test]
fn freshly_claimed_classification_batch_returns_run_tasks() {
    let temporary = TempDir::new().unwrap();
    let manifest = classification_pass(temporary.path(), "pass-001");
    dispatch_ledger::initialize(
        DispatchPool::ClassificationShards,
        &manifest,
        Some("pass-001"),
        None,
        &TestClock,
    )
    .unwrap();
    let item = ClaimItem {
        attempt_key: "pass-001-shard-001-attempt-001".to_owned(),
        work_item_key: "pass-001:shard-001".to_owned(),
        assignment_path: temporary
            .path()
            .join("assignment.json")
            .to_string_lossy()
            .into_owned(),
    };
    let batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::ClassificationShards,
        &manifest,
        std::slice::from_ref(&item),
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();
    let ledger = dispatch_ledger::open_reconciled(
        DispatchPool::ClassificationShards,
        &manifest,
        &[],
        &TestClock,
    )
    .unwrap();
    let prepared = json!({
        "claimBatchId": batch.claim_batch_id,
        "receiptSha256": batch.receipt_sha256,
        "maxConcurrency": batch.max_concurrency,
        "occupiedSlots": batch.occupied_slots,
        "availableSlots": batch.available_slots,
        "items": [{"attemptName": item.attempt_key, "shardId": "shard-001"}]
    });
    let status = json!({
        "passId": "pass-001",
        "isComplete": false,
        "remainingCount": 0,
        "manifestPath": manifest
    });

    let action = dispatch_ledger::plan_classification(&ledger, &status, Some(&prepared)).unwrap();

    assert_eq!(
        serde_json::to_value(action).unwrap()["nextAction"],
        "RunTasks"
    );
}

#[test]
fn recovers_first_claim_after_empty_ledger_initialization() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    let ledger =
        dispatch_ledger::initialize(DispatchPool::Reviewers, &manifest, None, None, &TestClock)
            .unwrap();
    assert!(ledger.batches.is_empty());
    assert!(ledger.attempts.is_empty());

    let claim = durable(&item(1));
    let recovered = dispatch_ledger::open_reconciled(
        DispatchPool::Reviewers,
        &manifest,
        std::slice::from_ref(&claim),
        &TestClock,
    )
    .unwrap();
    assert_eq!(recovered.attempts.len(), 1);
    assert_eq!(recovered.attempts[0].state, DispatchState::Claimed);
    assert_eq!(
        recovered.attempts[0].terminal_reason.as_deref(),
        Some("Recovered authoritative queue claim")
    );

    let replay =
        dispatch_ledger::open_reconciled(DispatchPool::Reviewers, &manifest, &[claim], &TestClock)
            .unwrap();
    assert_eq!(replay.attempts.len(), 1);
    assert_eq!(replay.batches.len(), 1);
}

#[test]
fn claim_replaces_an_uncommitted_orphan_receipt() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(DispatchPool::Reviewers, &manifest, None, None, &TestClock)
        .unwrap();
    let receipts = temporary.path().join("dispatch-receipts");
    fs::create_dir_all(&receipts).unwrap();
    fs::write(
        receipts.join("batch-0001.json"),
        b"orphaned before ledger commit",
    )
    .unwrap();
    let claim = item(1);
    let batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        std::slice::from_ref(&claim),
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();
    assert!(batch.receipt_path.is_file());
    let receipt: Value = serde_json::from_slice(&fs::read(batch.receipt_path).unwrap()).unwrap();
    assert_eq!(receipt["claimBatchId"], "batch-0001");
}

#[test]
fn durable_claim_recovery_replaces_a_differing_unreferenced_receipt() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(DispatchPool::Writeups, &manifest, None, None, &TestClock).unwrap();
    let first = item(1);
    let second = item(2);
    let ledger_path = dispatch_ledger::ledger_path_for_pool(DispatchPool::Writeups, &manifest);
    let receipts = ledger_path.parent().unwrap().join("dispatch-receipts");
    fs::create_dir_all(&receipts).unwrap();
    fs::write(
        receipts.join("batch-0001.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "poolKind": "writeups",
            "authoritySha256": "stale",
            "passId": null,
            "claimBatchId": "batch-0001",
            "items": [
                {
                    "attemptKey": second.attempt_key,
                    "workItemKey": second.work_item_key,
                    "assignmentPath": second.assignment_path
                },
                {
                    "attemptKey": first.attempt_key,
                    "workItemKey": first.work_item_key,
                    "assignmentPath": first.assignment_path
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let recovered = dispatch_ledger::open_reconciled(
        DispatchPool::Writeups,
        &manifest,
        &[durable(&first), durable(&second)],
        &TestClock,
    )
    .unwrap();
    let batch = &recovered.batches[0];
    let receipt_bytes = fs::read(&batch.receipt_path).unwrap();
    assert_eq!(bytes_hash(&receipt_bytes), batch.receipt_sha256);
    let receipt: Value = serde_json::from_slice(&receipt_bytes).unwrap();
    assert_eq!(receipt["items"][0]["attemptKey"], first.attempt_key);
    assert_eq!(receipt["items"][1]["attemptKey"], second.attempt_key);

    dispatch_ledger::bind(
        DispatchPool::Writeups,
        &manifest,
        &batch.claim_batch_id,
        &batch.receipt_sha256,
        &[
            DispatchBinding {
                attempt_key: first.attempt_key.clone(),
                agent_id: "agent-001".to_owned(),
                runtime_name: Some(first.attempt_key),
            },
            DispatchBinding {
                attempt_key: second.attempt_key,
                agent_id: "agent-002".to_owned(),
                runtime_name: None,
            },
        ],
        None,
        &TestClock,
    )
    .unwrap();
}

#[test]
fn durable_claim_recovery_rejects_retained_batch_identity_collisions() {
    for collision in ["claim_batch_id", "receipt_path"] {
        let temporary = TempDir::new().unwrap();
        let manifest = authority(temporary.path());
        dispatch_ledger::initialize(DispatchPool::Writeups, &manifest, None, Some(2), &TestClock)
            .unwrap();
        let retained = item(1);
        let retained_batch = dispatch_ledger::commit_claim_batch(
            DispatchPool::Writeups,
            &manifest,
            std::slice::from_ref(&retained),
            &[],
            Some(1),
            &TestClock,
        )
        .unwrap();
        let receipt_bytes = fs::read(&retained_batch.receipt_path).unwrap();
        let ledger_path = dispatch_ledger::ledger_path_for_pool(DispatchPool::Writeups, &manifest);
        let mut ledger: Value = serde_json::from_slice(&fs::read(&ledger_path).unwrap()).unwrap();
        ledger["nextBatchSeq"] = json!(1);
        if collision == "receipt_path" {
            ledger["batches"][0]["claimBatchId"] = json!("batch-9999");
            ledger["attempts"][0]["claimBatchId"] = json!("batch-9999");
            ledger["batches"][0]["receiptPath"] = json!(
                retained_batch
                    .receipt_path
                    .parent()
                    .unwrap()
                    .join(".")
                    .join(retained_batch.receipt_path.file_name().unwrap())
            );
        }
        fs::write(&ledger_path, serde_json::to_vec_pretty(&ledger).unwrap()).unwrap();
        let ledger_bytes = fs::read(&ledger_path).unwrap();

        let recovered = item(2);
        let error = dispatch_ledger::open_reconciled(
            DispatchPool::Writeups,
            &manifest,
            &[durable(&retained), durable(&recovered)],
            &TestClock,
        )
        .unwrap_err();

        assert_eq!(
            classification(&error),
            ErrorKind::InvalidState,
            "{collision}"
        );
        assert_eq!(
            fs::read(&retained_batch.receipt_path).unwrap(),
            receipt_bytes,
            "{collision}"
        );
        assert_eq!(fs::read(&ledger_path).unwrap(), ledger_bytes, "{collision}");
    }
}

#[test]
fn claim_preview_rejects_work_items_owned_by_an_active_attempt_without_mutation() {
    for outcome in [DispatchState::Bound, DispatchState::Uncertain] {
        let temporary = TempDir::new().unwrap();
        let manifest = authority(temporary.path());
        dispatch_ledger::initialize(DispatchPool::Writeups, &manifest, None, Some(2), &TestClock)
            .unwrap();
        let first = item(1);
        let batch = dispatch_ledger::commit_claim_batch(
            DispatchPool::Writeups,
            &manifest,
            std::slice::from_ref(&first),
            &[],
            Some(1),
            &TestClock,
        )
        .unwrap();
        dispatch_ledger::bind(
            DispatchPool::Writeups,
            &manifest,
            &batch.claim_batch_id,
            &batch.receipt_sha256,
            &[DispatchBinding {
                attempt_key: first.attempt_key.clone(),
                agent_id: "agent-001".to_owned(),
                runtime_name: Some(first.attempt_key.clone()),
            }],
            None,
            &TestClock,
        )
        .unwrap();
        if outcome == DispatchState::Uncertain {
            dispatch_ledger::resolve(
                DispatchPool::Writeups,
                &manifest,
                &first.attempt_key,
                DispatchState::Uncertain,
                Some("agent-001"),
                &TestClock,
            )
            .unwrap();
        }
        let ledger_path = dispatch_ledger::ledger_path_for_pool(DispatchPool::Writeups, &manifest);
        let ledger_before = fs::read(&ledger_path).unwrap();
        let durable_first = durable(&first);
        let duplicate = ClaimItem {
            attempt_key: "review-001-attempt-002".to_owned(),
            ..first
        };

        let error = dispatch_ledger::preview_claim_batch(
            DispatchPool::Writeups,
            &manifest,
            &[duplicate],
            std::slice::from_ref(&durable_first),
            Some(1),
            &TestClock,
        )
        .unwrap_err();

        assert_eq!(classification(&error), ErrorKind::InvalidState);
        assert!(
            error
                .to_string()
                .contains("Work item already has an active dispatch attempt")
        );
        assert_eq!(fs::read(&ledger_path).unwrap(), ledger_before);
    }
}

#[test]
fn external_replacement_rejects_claimed_bound_and_uncertain_attempts() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(DispatchPool::Writeups, &manifest, None, Some(2), &TestClock)
        .unwrap();
    let first = item(1);
    let batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::Writeups,
        &manifest,
        std::slice::from_ref(&first),
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();
    let claims = [durable(&first)];

    assert!(
        dispatch_ledger::validate_external_replacement(
            DispatchPool::Writeups,
            &manifest,
            &claims,
            &first.work_item_key,
            &TestClock,
        )
        .is_err()
    );
    dispatch_ledger::bind(
        DispatchPool::Writeups,
        &manifest,
        &batch.claim_batch_id,
        &batch.receipt_sha256,
        &[DispatchBinding {
            attempt_key: first.attempt_key.clone(),
            agent_id: "agent-001".to_owned(),
            runtime_name: Some(first.attempt_key.clone()),
        }],
        None,
        &TestClock,
    )
    .unwrap();
    assert!(
        dispatch_ledger::validate_external_replacement(
            DispatchPool::Writeups,
            &manifest,
            &claims,
            &first.work_item_key,
            &TestClock,
        )
        .is_err()
    );
    dispatch_ledger::resolve(
        DispatchPool::Writeups,
        &manifest,
        &first.attempt_key,
        DispatchState::Uncertain,
        Some("agent-001"),
        &TestClock,
    )
    .unwrap();
    assert!(
        dispatch_ledger::validate_external_replacement(
            DispatchPool::Writeups,
            &manifest,
            &claims,
            &first.work_item_key,
            &TestClock,
        )
        .is_err()
    );
}

#[test]
fn replacement_batch_counts_every_new_reservation_and_recovery_enforces_capacity() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(DispatchPool::Writeups, &manifest, None, Some(1), &TestClock)
        .unwrap();
    let first = item(1);
    dispatch_ledger::commit_claim_batch(
        DispatchPool::Writeups,
        &manifest,
        std::slice::from_ref(&first),
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::resolve(
        DispatchPool::Writeups,
        &manifest,
        &first.attempt_key,
        DispatchState::Failed,
        None,
        &TestClock,
    )
    .unwrap();
    let replacement = ClaimItem {
        attempt_key: "review-001-attempt-002".to_owned(),
        ..item(1)
    };
    let new_item = item(2);
    let error = dispatch_ledger::preview_claim_batch(
        DispatchPool::Writeups,
        &manifest,
        &[replacement, new_item.clone()],
        &[durable(&first)],
        Some(2),
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(classification(&error), ErrorKind::InvalidInput);

    let recovery_directory = TempDir::new().unwrap();
    let recovery_manifest = authority(recovery_directory.path());
    dispatch_ledger::initialize(
        DispatchPool::Writeups,
        &recovery_manifest,
        None,
        Some(1),
        &TestClock,
    )
    .unwrap();
    let error = dispatch_ledger::open_reconciled(
        DispatchPool::Writeups,
        &recovery_manifest,
        &[durable(&first), durable(&new_item)],
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(classification(&error), ErrorKind::InvalidState);
    let ledger = dispatch_ledger::open_reconciled(
        DispatchPool::Writeups,
        &recovery_manifest,
        &[],
        &TestClock,
    )
    .unwrap();
    assert!(ledger.attempts.is_empty());
}

#[test]
fn attempt_identity_cannot_be_reused_from_another_directory() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(DispatchPool::Writeups, &manifest, None, Some(2), &TestClock)
        .unwrap();
    let first = item(1);
    dispatch_ledger::commit_claim_batch(
        DispatchPool::Writeups,
        &manifest,
        std::slice::from_ref(&first),
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::resolve(
        DispatchPool::Writeups,
        &manifest,
        &first.attempt_key,
        DispatchState::Failed,
        None,
        &TestClock,
    )
    .unwrap();
    let collision = ClaimItem {
        attempt_key: first.attempt_key.clone(),
        assignment_path: "C:\\different-parent\\assignment.json".to_owned(),
        ..item(2)
    };
    let error = dispatch_ledger::preview_claim_batch(
        DispatchPool::Writeups,
        &manifest,
        &[collision],
        &[durable(&first)],
        Some(1),
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(classification(&error), ErrorKind::InvalidState);
}

#[test]
fn writeup_claims_require_schema_and_manifest_binding() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    let claims_path = manifest.with_file_name("writeup-dispatch-claims.json");
    fs::write(
        &claims_path,
        serde_json::to_vec(&json!({
            "schemaVersion": 99,
            "manifestPath": manifest,
            "claims": []
        }))
        .unwrap(),
    )
    .unwrap();
    let error = dispatch_ledger::writeup_claims_for_manifest(&manifest, &TestClock).unwrap_err();
    assert_eq!(classification(&error), ErrorKind::InvalidState);
}

#[test]
fn routine_claim_rejects_incompatible_ledger_without_mutation() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(
        DispatchPool::Reviewers,
        &manifest,
        None,
        Some(1),
        &TestClock,
    )
    .unwrap();
    let ledger_path = dispatch_ledger::ledger_path_for_pool(DispatchPool::Reviewers, &manifest);
    let mut ledger: Value = serde_json::from_slice(&fs::read(&ledger_path).unwrap()).unwrap();
    ledger["schemaVersion"] = json!(3);
    let incompatible = serde_json::to_vec_pretty(&ledger).unwrap();
    fs::write(&ledger_path, &incompatible).unwrap();

    let error = dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &[item(1)],
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap_err();

    assert_eq!(classification(&error), ErrorKind::InvalidInput);
    assert_eq!(fs::read(&ledger_path).unwrap(), incompatible);
}

#[test]
fn rejects_missing_ledger_over_nonempty_durable_claims() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    let claim = durable(&item(1));
    let error =
        dispatch_ledger::open_reconciled(DispatchPool::Reviewers, &manifest, &[claim], &TestClock)
            .unwrap_err();
    assert_eq!(classification(&error), ErrorKind::InvalidState);
}

#[test]
fn missing_classification_ledger_is_rejected_without_recreation() {
    let temporary = TempDir::new().unwrap();
    let manifest = classification_pass(temporary.path(), "pass-001");
    let ledger_path =
        dispatch_ledger::ledger_path_for_pool(DispatchPool::ClassificationShards, &manifest);

    let inspection = dispatch_ledger::reconcile(
        DispatchPool::ClassificationShards,
        &manifest,
        &HashSet::new(),
        &HashMap::new(),
        &[],
        None,
        None,
        false,
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(classification(&inspection), ErrorKind::InvalidState);
    assert!(!ledger_path.exists());

    let preparation = dispatch_ledger::commit_claim_batch(
        DispatchPool::ClassificationShards,
        &manifest,
        &[ClaimItem {
            attempt_key: "pass-001-shard-001-attempt-001".to_owned(),
            work_item_key: "pass-001:shard-001".to_owned(),
            assignment_path: temporary
                .path()
                .join("assignment.json")
                .to_string_lossy()
                .into_owned(),
        }],
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(classification(&preparation), ErrorKind::InvalidState);
    assert!(!ledger_path.exists());
}

#[test]
fn barrier_has_recovery_uncertain_and_abandoned_exits() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(DispatchPool::Reviewers, &manifest, None, None, &TestClock)
        .unwrap();
    let first = item(1);
    let claims = [durable(&first)];
    let batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &[first],
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();
    assert!(
        dispatch_ledger::validate_claim_authorization(
            DispatchPool::Reviewers,
            &manifest,
            &claims,
            Some(1),
            &TestClock
        )
        .is_err()
    );
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest,
        &claims[0].attempt_key,
        DispatchState::Completed,
        None,
        &TestClock,
    )
    .unwrap();
    let ledger =
        dispatch_ledger::open_reconciled(DispatchPool::Reviewers, &manifest, &claims, &TestClock)
            .unwrap();
    assert_eq!(ledger.attempts[0].state, DispatchState::RecoveredCompleted);

    let uncertain = item(2);
    let uncertain_claim = durable(&uncertain);
    dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &[uncertain],
        &claims,
        Some(1),
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest,
        &uncertain_claim.attempt_key,
        DispatchState::Uncertain,
        None,
        &TestClock,
    )
    .unwrap();
    let diagnostic =
        dispatch_ledger::validate(DispatchPool::Reviewers, &manifest, &TestClock).unwrap();
    assert_eq!(diagnostic["uncertainCount"], 1);
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest,
        &uncertain_claim.attempt_key,
        DispatchState::Failed,
        None,
        &TestClock,
    )
    .unwrap();

    let abandoned = item(3);
    let abandoned_claim = durable(&abandoned);
    dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &[abandoned],
        &[claims[0].clone(), uncertain_claim],
        Some(1),
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest,
        &abandoned_claim.attempt_key,
        DispatchState::Abandoned,
        None,
        &TestClock,
    )
    .unwrap();
    assert!(!batch.receipt_sha256.is_empty());
}

#[test]
fn reservation_cap_gates_batches_and_replacements() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(
        DispatchPool::Reviewers,
        &manifest,
        None,
        Some(1),
        &TestClock,
    )
    .unwrap();
    let explicit_over_cap = dispatch_ledger::validate_claim_authorization(
        DispatchPool::Reviewers,
        &manifest,
        &[],
        Some(2),
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(classification(&explicit_over_cap), ErrorKind::InvalidInput);

    let first = item(1);
    let claim = durable(&first);
    dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &[first],
        &[],
        None,
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest,
        &claim.attempt_key,
        DispatchState::Failed,
        None,
        &TestClock,
    )
    .unwrap();

    let second = item(2);
    let second_claim = durable(&second);
    let second_batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &[second],
        std::slice::from_ref(&claim),
        Some(1),
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::bind(
        DispatchPool::Reviewers,
        &manifest,
        &second_batch.claim_batch_id,
        &second_batch.receipt_sha256,
        &[DispatchBinding {
            attempt_key: second_claim.attempt_key.clone(),
            agent_id: "agent-second".to_owned(),
            runtime_name: Some(second_claim.attempt_key.clone()),
        }],
        None,
        &TestClock,
    )
    .unwrap();
    let replacement_over_cap = dispatch_ledger::validate_reviewer_replacement(
        &manifest,
        &[claim, second_claim],
        "review-001",
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(
        classification(&replacement_over_cap),
        ErrorKind::InvalidInput
    );
}

#[test]
fn binding_is_immutable_receipt_bound_and_runtime_correlated() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(DispatchPool::Reviewers, &manifest, None, None, &TestClock)
        .unwrap();
    let first = item(1);
    let second = item(2);
    let batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &[first.clone(), second.clone()],
        &[],
        Some(2),
        &TestClock,
    )
    .unwrap();
    let swapped = dispatch_ledger::bind(
        DispatchPool::Reviewers,
        &manifest,
        &batch.claim_batch_id,
        &batch.receipt_sha256,
        &[DispatchBinding {
            attempt_key: first.attempt_key.clone(),
            agent_id: "agent-second".to_owned(),
            runtime_name: Some(second.attempt_key.clone()),
        }],
        None,
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(classification(&swapped), ErrorKind::InvalidState);

    dispatch_ledger::bind(
        DispatchPool::Reviewers,
        &manifest,
        &batch.claim_batch_id,
        &batch.receipt_sha256,
        &[
            DispatchBinding {
                attempt_key: first.attempt_key.clone(),
                agent_id: "agent-first".to_owned(),
                runtime_name: Some(first.attempt_key.clone()),
            },
            DispatchBinding {
                attempt_key: second.attempt_key,
                agent_id: "agent-second".to_owned(),
                runtime_name: None,
            },
        ],
        None,
        &TestClock,
    )
    .unwrap();
    let overwrite = dispatch_ledger::bind(
        DispatchPool::Reviewers,
        &manifest,
        &batch.claim_batch_id,
        &batch.receipt_sha256,
        &[DispatchBinding {
            attempt_key: first.attempt_key.clone(),
            agent_id: "different-agent".to_owned(),
            runtime_name: Some(first.attempt_key.clone()),
        }],
        None,
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(classification(&overwrite), ErrorKind::InvalidState);
    let duplicate = dispatch_ledger::bind(
        DispatchPool::Reviewers,
        &manifest,
        &batch.claim_batch_id,
        &batch.receipt_sha256,
        &[DispatchBinding {
            attempt_key: first.attempt_key,
            agent_id: "agent-second".to_owned(),
            runtime_name: None,
        }],
        None,
        &TestClock,
    )
    .unwrap_err();
    assert_eq!(classification(&duplicate), ErrorKind::InvalidState);
    assert!(
        dispatch_ledger::validate(DispatchPool::Reviewers, &manifest, &TestClock)
            .unwrap()["unverifiedBindingCount"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(
        dispatch_ledger::bind(
            DispatchPool::Reviewers,
            &manifest,
            "batch-9999",
            &batch.receipt_sha256,
            &[],
            None,
            &TestClock,
        )
        .is_err()
    );
    assert!(
        dispatch_ledger::bind(
            DispatchPool::Reviewers,
            &manifest,
            &batch.claim_batch_id,
            "0".repeat(64).as_str(),
            &[],
            None,
            &TestClock,
        )
        .is_err()
    );
}

#[test]
fn reconciliation_is_inspectable_and_applies_recovered_completion() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(
        DispatchPool::Reviewers,
        &manifest,
        None,
        Some(2),
        &TestClock,
    )
    .unwrap();
    let claim_item = item(1);
    let claim = durable(&claim_item);
    dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &[claim_item],
        &[],
        None,
        &TestClock,
    )
    .unwrap();
    let completed = HashSet::from([claim.work_item_key.clone()]);
    let inspection = dispatch_ledger::reconcile(
        DispatchPool::Reviewers,
        &manifest,
        &completed,
        &HashMap::new(),
        std::slice::from_ref(&claim),
        None,
        None,
        false,
        &TestClock,
    )
    .unwrap();
    assert_eq!(inspection.completed_count, 1);
    assert_eq!(
        dispatch_ledger::validate(DispatchPool::Reviewers, &manifest, &TestClock).unwrap()["occupiedSlots"],
        1
    );
    dispatch_ledger::reconcile(
        DispatchPool::Reviewers,
        &manifest,
        &completed,
        &HashMap::new(),
        &[claim],
        None,
        None,
        true,
        &TestClock,
    )
    .unwrap();
    assert_eq!(
        dispatch_ledger::validate(DispatchPool::Reviewers, &manifest, &TestClock).unwrap()["occupiedSlots"],
        0
    );
}

#[test]
fn planner_transitions_run_wait_reconciliation_and_complete() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    let mut ledger =
        dispatch_ledger::initialize(DispatchPool::Reviewers, &manifest, None, None, &TestClock)
            .unwrap();
    let pending = json!({
        "allComplete": false,
        "counts": {"queued": 1},
        "failedReviewers": []
    });
    assert_eq!(
        serde_json::to_value(dispatch_ledger::plan_reviewers(&ledger, &pending, None).unwrap())
            .unwrap()["nextAction"],
        "WaitForTasks"
    );
    let claim_item = item(1);
    let prepared = json!({
        "items": [{"attemptName": claim_item.attempt_key}],
        "claimBatchId": "batch-0001",
        "receiptSha256": "0".repeat(64),
        "maxConcurrency": 16,
        "occupiedSlots": 1,
        "availableSlots": 15
    });
    let action = dispatch_ledger::plan_reviewers(&ledger, &pending, Some(&prepared)).unwrap();
    assert_eq!(
        serde_json::to_value(action).unwrap()["nextAction"],
        "RunTasks"
    );
    let durable_claim = durable(&claim_item);
    ledger = dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &[claim_item],
        &[],
        Some(1),
        &TestClock,
    )
    .and_then(|_| {
        dispatch_ledger::open_reconciled(
            DispatchPool::Reviewers,
            &manifest,
            std::slice::from_ref(&durable_claim),
            &TestClock,
        )
    })
    .unwrap();
    assert_eq!(
        serde_json::to_value(dispatch_ledger::plan_reviewers(&ledger, &pending, None).unwrap())
            .unwrap()["nextAction"],
        "NeedReconciliation"
    );
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest,
        "review-001-attempt-001",
        DispatchState::Completed,
        None,
        &TestClock,
    )
    .unwrap();
    ledger = dispatch_ledger::open_reconciled(
        DispatchPool::Reviewers,
        &manifest,
        &[durable_claim],
        &TestClock,
    )
    .unwrap();
    let complete = json!({"allComplete":true,"counts":{"completed":1},"failedReviewers":[]});
    assert_eq!(
        serde_json::to_value(dispatch_ledger::plan_reviewers(&ledger, &complete, None).unwrap())
            .unwrap()["nextAction"],
        "PhaseComplete"
    );
}

#[test]
fn explicit_filesystem_lock_serializes_without_timing() {
    let temporary = TempDir::new().unwrap();
    let path = temporary.path().join("dispatch-ledger.json");
    let owner = ResourceLock::open(&path, LockMode::Exclusive, &TestClock).unwrap();
    assert!(
        ResourceLock::try_open(&path, LockMode::Exclusive)
            .unwrap()
            .is_none()
    );
    drop(owner);
    assert!(
        ResourceLock::try_open(&path, LockMode::Exclusive)
            .unwrap()
            .is_some()
    );
}

#[test]
fn reconciliation_paginates_after_every_attempt_without_skipping_boundary() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(
        DispatchPool::Reviewers,
        &manifest,
        None,
        Some(101),
        &TestClock,
    )
    .unwrap();
    let items: Vec<_> = (0..101).map(item).collect();
    let claims: Vec<_> = items.iter().map(durable).collect();
    dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &items,
        &[],
        Some(items.len()),
        &TestClock,
    )
    .unwrap();

    let first = dispatch_ledger::reconcile(
        DispatchPool::Reviewers,
        &manifest,
        &HashSet::new(),
        &HashMap::new(),
        &claims,
        None,
        None,
        false,
        &TestClock,
    )
    .unwrap();
    assert_eq!(first.diagnostics.len(), 100);
    assert_eq!(first.diagnostics[99]["attemptKey"], items[99].attempt_key);
    let second = dispatch_ledger::reconcile(
        DispatchPool::Reviewers,
        &manifest,
        &HashSet::new(),
        &HashMap::new(),
        &claims,
        None,
        first.next_after.as_deref(),
        false,
        &TestClock,
    )
    .unwrap();
    assert_eq!(second.diagnostics.len(), 1);
    assert_eq!(second.diagnostics[0]["attemptKey"], items[100].attempt_key);
    assert!(second.next_after.is_none());
    let all = dispatch_ledger::reconcile_all(
        DispatchPool::Reviewers,
        &manifest,
        &HashSet::new(),
        &HashMap::new(),
        &claims,
        None,
        false,
        &TestClock,
    )
    .unwrap();
    assert_eq!(all.pages, 2);
}

#[test]
fn runtime_matching_never_resurrects_non_claimed_attempts() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(
        DispatchPool::Reviewers,
        &manifest,
        None,
        Some(5),
        &TestClock,
    )
    .unwrap();
    let items: Vec<_> = (0..5).map(item).collect();
    let claims: Vec<_> = items.iter().map(durable).collect();
    let batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &items,
        &[],
        Some(items.len()),
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::bind(
        DispatchPool::Reviewers,
        &manifest,
        &batch.claim_batch_id,
        &batch.receipt_sha256,
        &[DispatchBinding {
            attempt_key: items[1].attempt_key.clone(),
            agent_id: "agent-original".to_owned(),
            runtime_name: Some(items[1].attempt_key.clone()),
        }],
        None,
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::reconcile(
        DispatchPool::Reviewers,
        &manifest,
        &HashSet::from([items[0].work_item_key.clone()]),
        &HashMap::new(),
        &claims,
        None,
        None,
        true,
        &TestClock,
    )
    .unwrap();
    for (index, outcome) in [
        (1, DispatchState::Completed),
        (2, DispatchState::Failed),
        (3, DispatchState::Abandoned),
        (4, DispatchState::Uncertain),
    ] {
        dispatch_ledger::resolve(
            DispatchPool::Reviewers,
            &manifest,
            &items[index].attempt_key,
            outcome,
            None,
            &TestClock,
        )
        .unwrap();
    }
    let runtime = temporary.path().join("runtime.json");
    let agents: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(index, item)| json!({"agentId": format!("agent-{index}"), "name": item.attempt_key}))
        .collect();
    fs::write(
        &runtime,
        serde_json::to_vec(&json!({"agents": agents})).unwrap(),
    )
    .unwrap();
    dispatch_ledger::reconcile(
        DispatchPool::Reviewers,
        &manifest,
        &HashSet::new(),
        &HashMap::new(),
        &claims,
        Some(&runtime),
        None,
        true,
        &TestClock,
    )
    .unwrap();
    let ledger =
        dispatch_ledger::open_reconciled(DispatchPool::Reviewers, &manifest, &claims, &TestClock)
            .unwrap();
    assert_eq!(ledger.attempts[0].state, DispatchState::RecoveredCompleted);
    assert_eq!(ledger.attempts[1].state, DispatchState::Completed);
    assert_eq!(ledger.attempts[2].state, DispatchState::Failed);
    assert_eq!(ledger.attempts[3].state, DispatchState::Abandoned);
    assert_eq!(ledger.attempts[4].state, DispatchState::Uncertain);
    assert!(ledger.attempts[0].agent_id.is_none());
    assert_eq!(
        ledger.attempts[1].agent_id.as_deref(),
        Some("agent-original")
    );
    assert!(
        ledger
            .attempts
            .iter()
            .skip(2)
            .all(|attempt| attempt.agent_id.is_none())
    );
}

#[test]
fn read_only_reconciliation_does_not_create_a_missing_ledger() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::reconcile(
        DispatchPool::Reviewers,
        &manifest,
        &HashSet::new(),
        &HashMap::new(),
        &[],
        None,
        None,
        false,
        &TestClock,
    )
    .unwrap();
    assert!(!dispatch_ledger::ledger_path_for_authority(&manifest).exists());
}

#[test]
fn stale_failure_only_targets_its_originating_attempt() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(DispatchPool::Reviewers, &manifest, None, None, &TestClock)
        .unwrap();
    let original = item(1);
    let original_claim = durable(&original);
    dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        std::slice::from_ref(&original),
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest,
        &original.attempt_key,
        DispatchState::Failed,
        None,
        &TestClock,
    )
    .unwrap();
    let replacement = ClaimItem {
        attempt_key: "review-001-retry".to_owned(),
        ..original.clone()
    };
    let replacement_claim = durable(&replacement);
    let batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        std::slice::from_ref(&replacement),
        std::slice::from_ref(&original_claim),
        Some(1),
        &TestClock,
    )
    .unwrap();
    let failures = HashMap::from([(replacement.work_item_key.clone(), original.attempt_key)]);
    dispatch_ledger::reconcile(
        DispatchPool::Reviewers,
        &manifest,
        &HashSet::new(),
        &failures,
        &[original_claim.clone(), replacement_claim.clone()],
        None,
        None,
        true,
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::bind(
        DispatchPool::Reviewers,
        &manifest,
        &batch.claim_batch_id,
        &batch.receipt_sha256,
        &[DispatchBinding {
            attempt_key: replacement.attempt_key.clone(),
            agent_id: "replacement-agent".to_owned(),
            runtime_name: Some(replacement.attempt_key.clone()),
        }],
        None,
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::reconcile(
        DispatchPool::Reviewers,
        &manifest,
        &HashSet::new(),
        &failures,
        &[original_claim, replacement_claim],
        None,
        None,
        true,
        &TestClock,
    )
    .unwrap();
    let ledger = dispatch_ledger::open_reconciled(
        DispatchPool::Reviewers,
        &manifest,
        &[durable(&replacement)],
        &TestClock,
    )
    .unwrap();
    assert_eq!(ledger.attempts[1].state, DispatchState::Bound);
}

#[test]
fn duplicate_intra_batch_bindings_are_rejected_before_mutation() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(DispatchPool::Reviewers, &manifest, None, None, &TestClock)
        .unwrap();
    let first = item(1);
    let second = item(2);
    let batch = dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        &[first.clone(), second.clone()],
        &[],
        Some(2),
        &TestClock,
    )
    .unwrap();
    let baseline = dispatch_ledger::open_reconciled(
        DispatchPool::Reviewers,
        &manifest,
        &[durable(&first), durable(&second)],
        &TestClock,
    )
    .unwrap();
    for bindings in [
        vec![
            DispatchBinding {
                attempt_key: first.attempt_key.clone(),
                agent_id: "agent-1".to_owned(),
                runtime_name: None,
            },
            DispatchBinding {
                attempt_key: first.attempt_key.clone(),
                agent_id: "agent-2".to_owned(),
                runtime_name: None,
            },
        ],
        vec![
            DispatchBinding {
                attempt_key: first.attempt_key.clone(),
                agent_id: "agent-shared".to_owned(),
                runtime_name: None,
            },
            DispatchBinding {
                attempt_key: second.attempt_key.clone(),
                agent_id: "agent-shared".to_owned(),
                runtime_name: None,
            },
        ],
    ] {
        let error = dispatch_ledger::bind(
            DispatchPool::Reviewers,
            &manifest,
            &batch.claim_batch_id,
            &batch.receipt_sha256,
            &bindings,
            None,
            &TestClock,
        )
        .unwrap_err();
        assert_eq!(classification(&error), ErrorKind::InvalidInput);
        assert_eq!(
            dispatch_ledger::open_reconciled(
                DispatchPool::Reviewers,
                &manifest,
                &[durable(&first), durable(&second)],
                &TestClock
            )
            .unwrap(),
            baseline
        );
    }
}

#[test]
fn abandoned_incomplete_claim_requires_agent_judgment() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    dispatch_ledger::initialize(DispatchPool::Reviewers, &manifest, None, None, &TestClock)
        .unwrap();
    let claim = item(1);
    dispatch_ledger::commit_claim_batch(
        DispatchPool::Reviewers,
        &manifest,
        std::slice::from_ref(&claim),
        &[],
        Some(1),
        &TestClock,
    )
    .unwrap();
    dispatch_ledger::resolve(
        DispatchPool::Reviewers,
        &manifest,
        &claim.attempt_key,
        DispatchState::Abandoned,
        None,
        &TestClock,
    )
    .unwrap();
    let ledger = dispatch_ledger::open_reconciled(
        DispatchPool::Reviewers,
        &manifest,
        &[durable(&claim)],
        &TestClock,
    )
    .unwrap();
    let status = json!({
        "allComplete": false,
        "counts": {"queued": 0, "incomplete": 1},
        "failedReviewers": [],
        "remainingIncompleteIds": ["review-001"],
        "incompleteReviewers": [{
            "reviewerId": "review-001",
            "journalPath": "review-journal.json"
        }]
    });
    let action =
        serde_json::to_value(dispatch_ledger::plan_reviewers(&ledger, &status, None).unwrap())
            .unwrap();
    assert_eq!(action["nextAction"], "NeedAgentJudgment");
    assert_eq!(action["artifactPath"], "review-journal.json");
}

#[test]
fn failure_judgment_diagnostics_are_bounded() {
    let temporary = TempDir::new().unwrap();
    let manifest = authority(temporary.path());
    let ledger =
        dispatch_ledger::initialize(DispatchPool::Reviewers, &manifest, None, None, &TestClock)
            .unwrap();
    let failures: Vec<_> = (0..32)
        .map(|index| {
            json!({
                "reviewerId": format!("review-{index:03}"),
                "attemptName": format!("review-{index:03}-attempt-001"),
                "error": "failure detail must not enter the coordinator response",
                "artifactPath": "authoritative-journal.json"
            })
        })
        .collect();
    let status = json!({
        "allComplete": false,
        "counts": {"queued": 0},
        "failedReviewers": failures,
        "incompleteReviewers": [],
        "remainingIncompleteIds": []
    });
    let action =
        serde_json::to_value(dispatch_ledger::plan_reviewers(&ledger, &status, None).unwrap())
            .unwrap();
    assert_eq!(action["nextAction"], "NeedAgentJudgment");
    assert_eq!(action["artifactPath"], "authoritative-journal.json");
    assert_eq!(action["summary"]["failedReviewerCount"], 32);
    assert_eq!(
        action["summary"]["failedReviewersSample"],
        json!(
            (0..8)
                .map(|index| json!({
                    "reviewerId": format!("review-{index:03}"),
                    "attemptKey": format!("review-{index:03}-attempt-001"),
                    "status": "failed"
                }))
                .collect::<Vec<_>>()
        )
    );
}
