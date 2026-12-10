//! Persistent assessment limits exclude completed-worker observation delays.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Clock, error::fail};
use ohno::AppError;

/// The per-PR target includes the separately bounded provider freshness phase.
const TOTAL_MILLISECONDS: i64 = 9 * 60 * 1_000;
/// Bound freshness and publication without charging completed-worker idle time.
const PUBLICATION_RESERVE_MILLISECONDS: i64 = 60 * 1_000;
/// Batching permits the incident-shaped comparison with substantial retry headroom.
const WORK_COMMAND_LIMIT: usize = 256;
/// Allowance covers reservation, evidence reads, verdict recording, and one retry.
const WORK_COMMANDS_PER_FOCUS_AREA: usize = 16;
/// Limit primary assessment worker reservations, including stale recovery and replacement.
const WORKER_LIMIT: usize = 3;
/// Maximum subtask dispatch reservations per focus area and primary attempt.
const SUBTASK_RESERVATIONS_PER_FOCUS_AREA: usize = 2;

/// A durable limit applies across interruption and stale-evidence recovery.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AssessmentBudget {
    started_at_milliseconds: i64,
    last_observed_milliseconds: i64,
    #[serde(deserialize_with = "crate::json::required_optional")]
    completed_at_milliseconds: Option<i64>,
    #[serde(deserialize_with = "crate::json::required_optional")]
    paused_at_milliseconds: Option<i64>,
    excluded_idle_milliseconds: i64,
    work_commands: usize,
    worker_reservations: usize,
    focus_area_count: usize,
    /// Captured transport-page estimate scales command allowance with diff size.
    focus_area_evidence_pages: usize,
    focus_area_worker_reservations: usize,
    /// Per-attempt, per-focus-area subtask reservation counts keyed by identifier.
    focus_area_reservations: BTreeMap<String, usize>,
    evidence_pages: usize,
    delivered_text_bytes: usize,
    read_batches: usize,
    judgment_batches: usize,
    exhaustion: Option<ExhaustionReason>,
}

/// Persist the cause so an interrupted run retains an actionable diagnostic.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum ExhaustionReason {
    TimeLimit,
    CommandLimit,
    WorkerLimit,
    ClockMovedBackwards,
}

/// Distinguishes an exhausted budget from a clock that cannot establish elapsed time.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BudgetStatus {
    Available,
    Exhausted,
    ClockMovedBackwards,
}

/// Snapshot of the deadline used immediately before a new publication intent.
#[derive(Clone, Copy)]
pub(crate) struct EffectDeadline {
    started_at_milliseconds: i64,
}

impl EffectDeadline {
    /// Preflight may consume the reserved time, so recheck before saving intent.
    pub(crate) fn check(self, clock: &dyn Clock) -> Result<(), AppError> {
        let now = clock.now().as_millisecond();
        if now
            .checked_sub(self.started_at_milliseconds)
            .is_none_or(|elapsed| !(0..PUBLICATION_RESERVE_MILLISECONDS).contains(&elapsed))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::PublicationTimeout,
                "Publication freshness window expired or its clock moved backwards; no new effect was attempted",
            ));
        }
        Ok(())
    }
}

impl AssessmentBudget {
    /// Starts when source examination begins, after focus-area preparation.
    pub(crate) fn new(now_milliseconds: i64) -> Self {
        Self {
            started_at_milliseconds: now_milliseconds,
            last_observed_milliseconds: now_milliseconds,
            completed_at_milliseconds: None,
            paused_at_milliseconds: None,
            excluded_idle_milliseconds: 0,
            work_commands: 0,
            worker_reservations: 0,
            focus_area_count: 0,
            focus_area_evidence_pages: 0,
            focus_area_worker_reservations: 0,
            focus_area_reservations: BTreeMap::new(),
            evidence_pages: 0,
            delivered_text_bytes: 0,
            read_batches: 0,
            judgment_batches: 0,
            exhaustion: None,
        }
    }

    /// Rejects records that cannot represent a real sequence of budget observations.
    pub(crate) fn valid(&self, assessment_complete: bool) -> bool {
        (self.completed_at_milliseconds.is_none() || self.paused_at_milliseconds.is_none())
            && self.started_at_milliseconds <= self.last_observed_milliseconds
            && self
                .last_observed_milliseconds
                .checked_sub(self.started_at_milliseconds)
                .is_some_and(|elapsed| {
                    self.excluded_idle_milliseconds >= 0
                        && self.excluded_idle_milliseconds <= elapsed
                })
            && self.completed_at_milliseconds.is_none_or(|completed| {
                assessment_complete
                    && completed == self.last_observed_milliseconds
                    && self.elapsed(completed).is_some_and(|elapsed| {
                        elapsed < TOTAL_MILLISECONDS - PUBLICATION_RESERVE_MILLISECONDS
                    })
            })
            && self.paused_at_milliseconds.is_none_or(|paused| {
                !assessment_complete
                    && paused == self.last_observed_milliseconds
                    && self.elapsed(paused).is_some_and(|elapsed| {
                        elapsed < TOTAL_MILLISECONDS - PUBLICATION_RESERVE_MILLISECONDS
                    })
            })
            && self.work_commands <= self.work_command_limit()
            && self.worker_reservations <= WORKER_LIMIT
            && self.focus_area_worker_reservations <= self.focus_area_worker_limit()
            && self
                .focus_area_reservations
                .values()
                .all(|count| *count <= SUBTASK_RESERVATIONS_PER_FOCUS_AREA)
            && self
                .focus_area_reservations
                .values()
                .try_fold(0_usize, |sum, count| sum.checked_add(*count))
                == Some(self.focus_area_worker_reservations)
    }

    /// Scales command allowance with focus-area count and captured evidence.
    fn work_command_limit(&self) -> usize {
        let per_focus_area = WORK_COMMANDS_PER_FOCUS_AREA.saturating_add(
            self.focus_area_evidence_pages
                .saturating_mul(SUBTASK_RESERVATIONS_PER_FOCUS_AREA),
        );
        WORK_COMMAND_LIMIT.saturating_add(self.focus_area_count.saturating_mul(per_focus_area))
    }

    /// Scales focus-area reservations across primary attempts and retries.
    fn focus_area_worker_limit(&self) -> usize {
        self.focus_area_count
            .saturating_mul(WORKER_LIMIT)
            .saturating_mul(SUBTASK_RESERVATIONS_PER_FOCUS_AREA)
    }

    /// Records bound focus-area and evidence estimates once preparation binds them,
    /// retaining the high-water mark across stale
    /// refreshes so a smaller refreshed comparison never shrinks limits below
    /// already-consumed counts.
    pub(crate) fn set_focus_area_workload(
        &mut self,
        focus_area_count: usize,
        evidence_pages: usize,
    ) {
        self.focus_area_count = self.focus_area_count.max(focus_area_count);
        self.focus_area_evidence_pages = self.focus_area_evidence_pages.max(evidence_pages);
    }

    /// Exhaustion remains incomplete even if an earlier judgment exists.
    pub(crate) fn exhausted(&self) -> bool {
        self.exhaustion.is_some()
    }

    /// Reports only measurements obtained by the native command boundary.
    pub(crate) fn diagnostics(&self) -> Value {
        json!({
            "startedAtMilliseconds": self.started_at_milliseconds,
            "lastObservedMilliseconds": self.last_observed_milliseconds,
            "observedElapsedMilliseconds": self.elapsed(self.last_observed_milliseconds),
            "completedAtMilliseconds": self.completed_at_milliseconds,
            "pausedAtMilliseconds": self.paused_at_milliseconds,
            "excludedIdleMilliseconds": self.excluded_idle_milliseconds,
            "workCommands": self.work_commands,
            "workCommandLimit": self.work_command_limit(),
            "totalMilliseconds": TOTAL_MILLISECONDS,
            "publicationReserveMilliseconds": PUBLICATION_RESERVE_MILLISECONDS,
            "exhausted": self.exhausted(),
            "diagnostic": self.exhaustion,
            "modelRequests": null,
            "workerReservations": self.worker_reservations,
            "workerLimit": WORKER_LIMIT,
            "focusAreaWorkerReservations": self.focus_area_worker_reservations,
            "focusAreaWorkerLimit": self.focus_area_worker_limit(),
            "evidencePagesProduced": self.evidence_pages,
            "deliveredTextBytesProduced": self.delivered_text_bytes,
            "readBatches": self.read_batches,
            "judgmentBatches": self.judgment_batches,
            "uniqueEvidenceBytes": null,
            "repeatedEvidenceBytes": null,
            "workerCount": null
        })
    }

    /// Consumes a native assessment command without relying on model-call estimates.
    pub(crate) fn begin_work(&mut self, now_milliseconds: i64) -> BudgetStatus {
        let status = self.observe(now_milliseconds);
        if status != BudgetStatus::Available {
            return status;
        }
        if self.work_commands >= self.work_command_limit() {
            self.exhaustion = Some(ExhaustionReason::CommandLimit);
            return BudgetStatus::Exhausted;
        }
        self.work_commands = self.work_commands.saturating_add(1);
        BudgetStatus::Available
    }

    /// Accounts for time spent inside a command before its result becomes usable.
    pub(crate) fn finish_work(&mut self, now_milliseconds: i64) -> BudgetStatus {
        self.observe(now_milliseconds)
    }

    /// Freeze only after native semantic completion and its final time check succeed.
    pub(crate) fn complete(&mut self) {
        if !self.exhausted() {
            self.completed_at_milliseconds = Some(self.last_observed_milliseconds);
            self.paused_at_milliseconds = None;
        }
    }

    /// Pauses a retained budget while stale evidence and focus areas are rebuilt.
    pub(crate) fn pause(&mut self, now_milliseconds: i64) -> BudgetStatus {
        if self.exhausted() {
            return BudgetStatus::Exhausted;
        }
        if let Some(freeze) = self
            .completed_at_milliseconds
            .take()
            .or_else(|| self.paused_at_milliseconds.take())
        {
            if !self.exclude_idle(freeze, now_milliseconds) {
                return BudgetStatus::ClockMovedBackwards;
            }
        } else {
            let status = self.observe(now_milliseconds);
            if status != BudgetStatus::Available {
                return status;
            }
        }
        self.paused_at_milliseconds = Some(now_milliseconds);
        BudgetStatus::Available
    }

    /// Resumes active examination without charging time spent preparing focus areas.
    pub(crate) fn resume(&mut self, now_milliseconds: i64) -> BudgetStatus {
        if self.exhausted() {
            return BudgetStatus::Exhausted;
        }
        if let Some(freeze) = self
            .paused_at_milliseconds
            .take()
            .or_else(|| self.completed_at_milliseconds.take())
            && !self.exclude_idle(freeze, now_milliseconds)
        {
            return BudgetStatus::ClockMovedBackwards;
        }
        self.begin_work(now_milliseconds)
    }

    /// Folds an uninterrupted idle span out of active elapsed time.
    fn exclude_idle(&mut self, freeze: i64, now_milliseconds: i64) -> bool {
        let Some(idle) = now_milliseconds
            .checked_sub(freeze)
            .filter(|idle| *idle >= 0)
        else {
            self.exhaustion = Some(ExhaustionReason::ClockMovedBackwards);
            return false;
        };
        let Some(excluded) = self.excluded_idle_milliseconds.checked_add(idle) else {
            self.exhaustion = Some(ExhaustionReason::ClockMovedBackwards);
            return false;
        };
        self.excluded_idle_milliseconds = excluded;
        self.last_observed_milliseconds = now_milliseconds;
        true
    }

    /// Reserve before dispatch so a crash cannot reset the worker limit.
    pub(crate) fn reserve_worker(&mut self) -> BudgetStatus {
        if self.exhausted() {
            return BudgetStatus::Exhausted;
        }
        if self.worker_reservations >= WORKER_LIMIT {
            self.exhaustion = Some(ExhaustionReason::WorkerLimit);
            return BudgetStatus::Exhausted;
        }
        self.worker_reservations = self.worker_reservations.saturating_add(1);
        BudgetStatus::Available
    }

    /// Reserves one focus-area slot without consuming a primary worker slot.
    pub(crate) fn reserve_focus_area_worker(&mut self, focus_area_id: &str) -> BudgetStatus {
        if self.exhausted() {
            return BudgetStatus::Exhausted;
        }
        if self.focus_area_worker_reservations >= self.focus_area_worker_limit() {
            self.exhaustion = Some(ExhaustionReason::WorkerLimit);
            return BudgetStatus::Exhausted;
        }
        let key = format!("{}:{focus_area_id}", self.worker_reservations);
        let used = self.focus_area_reservations.get(&key).copied().unwrap_or(0);
        if used >= SUBTASK_RESERVATIONS_PER_FOCUS_AREA {
            self.exhaustion = Some(ExhaustionReason::WorkerLimit);
            return BudgetStatus::Exhausted;
        }
        self.focus_area_reservations
            .insert(key, used.saturating_add(1));
        self.focus_area_worker_reservations = self.focus_area_worker_reservations.saturating_add(1);
        BudgetStatus::Available
    }

    /// A finalizer cannot turn a timely completed assessment into a slow worker.
    pub(crate) fn before_publication(&mut self, now_milliseconds: i64) -> BudgetStatus {
        self.observe(now_milliseconds)
    }

    /// Bound fresh provider checks independently of time spent awaiting the parent.
    pub(crate) fn effect_deadline(
        &self,
        now_milliseconds: i64,
    ) -> Result<EffectDeadline, AppError> {
        // Moving the start forward would extend the finalizer's actual time allowance.
        if now_milliseconds < self.last_observed_milliseconds {
            return Err(fail(
                ss_ai_runtime::ErrorKind::PublicationTimeout,
                "Publication clock precedes the retained assessment observation; no new effect was attempted",
            ));
        }
        Ok(EffectDeadline {
            started_at_milliseconds: now_milliseconds,
        })
    }

    /// Count native-produced text pages, including replays, rather than model comprehension.
    pub(crate) fn record_evidence(
        &mut self,
        response: &Value,
        batch: bool,
    ) -> Result<(), AppError> {
        let pages = if batch {
            self.read_batches = self.read_batches.saturating_add(1);
            response
                .get("items")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::InvalidState,
                        "Evidence batch omitted its pages",
                    )
                })?
                .iter()
                .collect::<Vec<_>>()
        } else {
            vec![response]
        };
        for page in pages {
            let text = page.get("text").and_then(Value::as_str).ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "Evidence page omitted its text",
                )
            })?;
            self.evidence_pages = self.evidence_pages.saturating_add(1);
            self.delivered_text_bytes = self.delivered_text_bytes.saturating_add(text.len());
        }
        Ok(())
    }

    /// Count successful atomic judgment batches, not individual model turns.
    pub(crate) fn record_judgment_batch(&mut self) {
        self.judgment_batches = self.judgment_batches.saturating_add(1);
    }

    fn observe(&mut self, now_milliseconds: i64) -> BudgetStatus {
        if self.exhausted() {
            return BudgetStatus::Exhausted;
        }
        // Completion is persisted by the worker, not inferred when the parent returns.
        if self.completed_at_milliseconds.is_some() {
            return BudgetStatus::Available;
        }
        if now_milliseconds < self.last_observed_milliseconds {
            self.exhaustion = Some(ExhaustionReason::ClockMovedBackwards);
            return BudgetStatus::ClockMovedBackwards;
        }
        self.last_observed_milliseconds = now_milliseconds;
        let Some(elapsed) = self.elapsed(now_milliseconds) else {
            self.exhaustion = Some(ExhaustionReason::ClockMovedBackwards);
            return BudgetStatus::ClockMovedBackwards;
        };
        let limit = TOTAL_MILLISECONDS - PUBLICATION_RESERVE_MILLISECONDS;
        if elapsed >= limit {
            self.exhaustion = Some(ExhaustionReason::TimeLimit);
            BudgetStatus::Exhausted
        } else {
            BudgetStatus::Available
        }
    }

    /// Measure active assessment spans across completed snapshots and stale recovery.
    fn elapsed(&self, now_milliseconds: i64) -> Option<i64> {
        now_milliseconds
            .checked_sub(self.started_at_milliseconds)?
            .checked_sub(self.excluded_idle_milliseconds)
    }
}

#[cfg(test)]
mod tests {
    use crate::assessment_budget::{
        AssessmentBudget, BudgetStatus, PUBLICATION_RESERVE_MILLISECONDS, TOTAL_MILLISECONDS,
        WORK_COMMAND_LIMIT, WORKER_LIMIT,
    };
    use crate::{Clock, classification};
    use jiff::Timestamp;
    use ohno::AppError;
    use serde_json::json;
    use std::time::Duration;

    struct TestClock(i64);

    impl Clock for TestClock {
        fn now(&self) -> Timestamp {
            Timestamp::from_millisecond(self.0).unwrap()
        }

        fn wait(&self, _: Duration) -> Result<(), AppError> {
            panic!("This test does not wait");
        }
    }

    #[test]
    fn work_reserves_publication_time_and_exhaustion_is_durable() {
        let mut budget = AssessmentBudget::new(0);
        assert_eq!(
            budget.begin_work(TOTAL_MILLISECONDS - PUBLICATION_RESERVE_MILLISECONDS - 1),
            BudgetStatus::Available
        );
        assert_eq!(
            budget.begin_work(TOTAL_MILLISECONDS - PUBLICATION_RESERVE_MILLISECONDS),
            BudgetStatus::Exhausted
        );
        let mut restored: AssessmentBudget =
            serde_json::from_slice(&serde_json::to_vec(&budget).unwrap()).unwrap();
        restored.complete();
        assert_eq!(restored.begin_work(0), BudgetStatus::Exhausted);
        assert_eq!(restored.resume(TOTAL_MILLISECONDS), BudgetStatus::Exhausted);
        assert_eq!(restored.before_publication(0), BudgetStatus::Exhausted);
    }

    #[test]
    fn command_limit_and_clock_regression_cannot_reset_the_budget() {
        let mut budget = AssessmentBudget::new(10);
        for _ in 0..WORK_COMMAND_LIMIT {
            assert_eq!(budget.begin_work(10), BudgetStatus::Available);
        }
        assert_eq!(budget.begin_work(10), BudgetStatus::Exhausted);

        let mut budget = AssessmentBudget::new(10);
        assert_eq!(budget.begin_work(11), BudgetStatus::Available);
        assert_eq!(budget.begin_work(10), BudgetStatus::ClockMovedBackwards);
        assert_eq!(budget.begin_work(11), BudgetStatus::Exhausted);
    }

    #[test]
    fn completed_work_excludes_delayed_observation_and_resumes_only_active_time() {
        let mut budget = AssessmentBudget::new(0);
        assert_eq!(budget.finish_work(100), BudgetStatus::Available);
        budget.complete();
        let mut budget: AssessmentBudget =
            serde_json::from_slice(&serde_json::to_vec(&budget).unwrap()).unwrap();
        let before = budget.diagnostics();
        assert_eq!(
            budget.before_publication(TOTAL_MILLISECONDS),
            BudgetStatus::Available
        );
        assert_eq!(budget.diagnostics(), before);
        assert!(budget.valid(true));
        assert!(!budget.valid(false));
        assert_eq!(budget.resume(TOTAL_MILLISECONDS), BudgetStatus::Available);
        assert_eq!(
            budget.diagnostics().get("observedElapsedMilliseconds"),
            Some(&json!(100))
        );
        assert_eq!(
            budget.finish_work(
                TOTAL_MILLISECONDS + TOTAL_MILLISECONDS - PUBLICATION_RESERVE_MILLISECONDS - 100
            ),
            BudgetStatus::Exhausted
        );
    }

    #[test]
    fn pause_preserves_active_time_for_completed_and_running_assessments() {
        for completed in [false, true] {
            let mut budget = AssessmentBudget::new(0);
            assert_eq!(budget.begin_work(100), BudgetStatus::Available);
            if completed {
                assert_eq!(budget.finish_work(200), BudgetStatus::Available);
                budget.complete();
            }
            assert_eq!(budget.pause(1_000), BudgetStatus::Available);
            assert!(budget.valid(false));
            let before = budget.diagnostics();
            assert_eq!(
                budget.resume(5_000),
                BudgetStatus::Available,
                "paused recovery must retain a valid active observation"
            );
            let resumed = budget.diagnostics();
            let expected = if completed { json!(200) } else { json!(1_000) };
            assert_eq!(resumed.get("observedElapsedMilliseconds"), Some(&expected));
            assert_eq!(
                resumed.get("focusAreaWorkerReservations"),
                before.get("focusAreaWorkerReservations")
            );
        }
    }

    #[test]
    fn paused_and_completed_timestamps_are_mutually_exclusive() {
        let mut budget = AssessmentBudget::new(0);
        budget.complete();
        budget.paused_at_milliseconds = Some(0);
        assert!(!budget.valid(true));
        assert!(!budget.valid(false));
    }

    #[test]
    fn worker_reservations_survive_resume_and_stop_new_work() {
        let mut budget = AssessmentBudget::new(0);
        for _ in 0..WORKER_LIMIT {
            assert_eq!(budget.reserve_worker(), BudgetStatus::Available);
        }
        let mut restored: AssessmentBudget =
            serde_json::from_slice(&serde_json::to_vec(&budget).unwrap()).unwrap();
        assert_eq!(restored.reserve_worker(), BudgetStatus::Exhausted);
        assert_eq!(restored.before_publication(0), BudgetStatus::Exhausted);
    }

    #[test]
    fn freshness_checks_cannot_consume_the_deadline_and_start_an_effect() {
        let mut budget = AssessmentBudget::new(0);
        assert_eq!(budget.finish_work(100), BudgetStatus::Available);
        budget.complete();
        // A delayed parent receives a fresh bounded finalization window, not a new assessment.
        let started = TOTAL_MILLISECONDS;
        let deadline = budget.effect_deadline(started).unwrap();
        deadline
            .check(&TestClock(started + PUBLICATION_RESERVE_MILLISECONDS - 1))
            .unwrap();
        assert_eq!(
            classification(
                &deadline
                    .check(&TestClock(started + PUBLICATION_RESERVE_MILLISECONDS))
                    .unwrap_err()
            ),
            ss_ai_runtime::ErrorKind::PublicationTimeout
        );
        assert!(!budget.exhausted());
        assert!(deadline.check(&TestClock(started - 1)).is_err());
    }

    #[test]
    fn regressed_publication_start_cannot_extend_the_finalization_window() {
        let mut budget = AssessmentBudget::new(0);
        let completed = 2 * PUBLICATION_RESERVE_MILLISECONDS;
        assert_eq!(budget.finish_work(completed), BudgetStatus::Available);
        budget.complete();
        let before = budget.diagnostics();

        // A start before completion is rejected even if the clock catches up before the effect.
        let error = budget
            .effect_deadline(PUBLICATION_RESERVE_MILLISECONDS)
            .err()
            .unwrap();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::PublicationTimeout
        );
        assert_eq!(budget.diagnostics(), before);

        let deadline = budget.effect_deadline(completed).unwrap();
        deadline.check(&TestClock(completed + 1)).unwrap();
        assert!(
            deadline
                .check(&TestClock(completed + PUBLICATION_RESERVE_MILLISECONDS))
                .is_err()
        );
    }

    #[test]
    fn a_command_that_finishes_late_cannot_freeze_a_timely_completion() {
        let mut budget = AssessmentBudget::new(0);
        assert_eq!(budget.begin_work(0), BudgetStatus::Available);
        assert_eq!(
            budget.finish_work(TOTAL_MILLISECONDS - PUBLICATION_RESERVE_MILLISECONDS),
            BudgetStatus::Exhausted
        );
        budget.complete();
        assert!(
            budget
                .diagnostics()
                .get("completedAtMilliseconds")
                .unwrap()
                .is_null()
        );
        assert_eq!(
            budget.before_publication(TOTAL_MILLISECONDS),
            BudgetStatus::Exhausted
        );
    }
}
