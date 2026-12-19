//! Batched focus-area examination, read-only evidence delivery, and completion.
//!
//! Core synthesis pauses after binding applicable user-scoped focus areas. The
//! assessment accepts validated batches in queue order so a strong violation can
//! terminate the remaining queue immediately.

use std::collections::HashSet;
use std::num::NonZeroUsize;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::assessment::{DISCUSSION_SEPARATOR, check_response, hash};
use crate::error::{self, AssessmentError};
use crate::{Assessment, Content, Disposition, Judgment, SelfAuthoredExemption, SourceSide};

/// Confirmed Phase 2 bound for the number of areas in one shared-evidence worker.
pub const FOCUS_AREA_BATCH_SIZE: usize = 4;

/// Identifies one immutable focus-area document bound to an assessment.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusAreaRef {
    /// Stable identifier derived from the focus-area file.
    pub focus_area_id: String,
    /// Human-readable title used for worker assignment.
    pub title: String,
    /// Path relative to the prepared focus-area session.
    pub file_path: String,
    /// Digest of the complete focus-area file, including its applicability header.
    pub file_sha256: String,
    /// Stable chapter identifiers native verdict overrides may cite.
    pub chapter_ids: Vec<String>,
}

/// Binds prepared source identity and the applicable sequential focus-area queue.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusAreaBinding {
    /// Digest of the verified user-instruction source snapshot.
    pub source_digest: String,
    /// Applicable focus areas, sorted by stable identifier.
    pub focus_areas: Vec<FocusAreaRef>,
    /// Prepared focus areas excluded from this comparison, sorted by identifier.
    pub excluded_focus_area_ids: Vec<String>,
}

/// Identifies one mandatory guideline violation found in a change.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusAreaViolation {
    /// Chapter that contains the violated guideline.
    pub chapter_id: String,
    /// Concise description of the mandatory guideline.
    pub guideline_summary: String,
    /// Native inventory change implicated by the violation.
    pub change_id: String,
}

/// Captures one worker's semantic focus-area verdict before native binding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusAreaVerdictInput {
    /// Focus area whose examination produced this verdict.
    pub focus_area_id: String,
    /// Focus-area outcome with the same fail-closed precedence as core judgments.
    pub disposition: Disposition,
    /// Explanation of the guideline result or uncertainty.
    pub rationale: String,
    /// Strong violations found by this examination.
    #[serde(default)]
    pub violations: Vec<FocusAreaViolation>,
    /// Exact evidence references supporting the verdict.
    #[serde(default)]
    pub evidence: Vec<String>,
    /// Auditable explicit exceptions supported by qualifying self-authored requests.
    #[serde(default)]
    pub self_authored_exemptions: Vec<SelfAuthoredExemption>,
}

/// Records one focus area's complete examination of the captured comparison.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusAreaVerdict {
    /// Assessment snapshot that the worker examined.
    pub snapshot_digest: String,
    /// Focus area whose examination produced this verdict.
    pub focus_area_id: String,
    /// Complete-file digest matching the bound focus-area reference.
    pub focus_area_digest: String,
    /// Focus-area outcome with the same fail-closed precedence as core judgments.
    pub disposition: Disposition,
    /// Explanation of the guideline result or uncertainty.
    pub rationale: String,
    /// Strong violations found by this examination.
    #[serde(default)]
    pub violations: Vec<FocusAreaViolation>,
    /// Exact evidence references supporting the verdict.
    #[serde(default)]
    pub evidence: Vec<String>,
    /// Auditable explicit exceptions supported by qualifying self-authored requests.
    #[serde(default)]
    pub self_authored_exemptions: Vec<SelfAuthoredExemption>,
}

/// Captures worker verdicts for one bounded focus-area assignment.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusAreaBatchVerdictInput {
    /// Verdicts in the same stable order as the immutable batch assignment.
    pub verdicts: Vec<FocusAreaVerdictInput>,
}

/// Preserves worker output for one bounded focus-area batch until queue-order acceptance.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusAreaBatchVerdict {
    /// Verdicts in the same stable order as the immutable batch assignment.
    pub verdicts: Vec<FocusAreaVerdict>,
}

impl From<&FocusAreaVerdict> for FocusAreaVerdictInput {
    /// Adapts a persisted verdict for native revalidation without trusting its digests.
    fn from(verdict: &FocusAreaVerdict) -> Self {
        Self {
            focus_area_id: verdict.focus_area_id.clone(),
            disposition: verdict.disposition,
            rationale: verdict.rationale.clone(),
            violations: verdict.violations.clone(),
            evidence: verdict.evidence.clone(),
            self_authored_exemptions: verdict.self_authored_exemptions.clone(),
        }
    }
}

impl From<FocusAreaVerdict> for FocusAreaVerdictInput {
    /// Adapts an owned persisted verdict for native revalidation.
    fn from(verdict: FocusAreaVerdict) -> Self {
        Self::from(&verdict)
    }
}

/// Preserves core synthesis while sequential focus-area workers examine the diff.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PendingSynthesis {
    /// Core disposition covering behavior, regressions, and review comments.
    pub(crate) disposition: Disposition,
    /// Core combined-change rationale from the primary assessment worker.
    pub(crate) rationale: String,
    /// Material discussion assessment preserved separately from refusal reasons.
    pub(crate) discussion: String,
    /// Unresolved concerns from the primary worker.
    #[serde(default)]
    pub(crate) unresolved_concerns: Vec<String>,
    /// Exact additional evidence cited by the primary worker.
    #[serde(default)]
    pub(crate) evidence: Vec<String>,
    /// Core exceptions carried into final cumulative metadata.
    #[serde(default)]
    pub(crate) self_authored_exemptions: Vec<SelfAuthoredExemption>,
}

impl Assessment {
    /// Binds the verified applicable focus-area queue to an unstarted assessment.
    ///
    /// An exact repeat is idempotent; replacement is rejected because workers may
    /// already be scheduled from the original binding.
    pub fn bind_focus_areas(&mut self, binding: FocusAreaBinding) -> Result<(), AssessmentError> {
        if self.complete || self.pending_synthesis.is_some() || !self.focus_area_verdicts.is_empty()
        {
            return Err(error::ImmutableAssessment::classified());
        }
        validate_focus_area_binding(&binding)?;
        if let Some(existing) = &self.focus_area_binding {
            if *existing == binding {
                return Ok(());
            }
            return Err(error::ImmutableAssessment::classified());
        }
        self.focus_area_binding = Some(binding);
        Ok(())
    }

    /// Records one verdict in queue order and completes the assessment when possible.
    pub fn record_focus_area(
        &mut self,
        verdict: impl Into<FocusAreaVerdictInput>,
        policy: &str,
        discussion: &str,
    ) -> Result<Value, AssessmentError> {
        if self.complete {
            return Err(error::ImmutableAssessment::classified());
        }
        if self.pending_synthesis.is_none() {
            return Err(error::FocusAreaCheckNotPending::classified());
        }
        let verdict = self.validated_focus_area_verdict(verdict.into(), policy, discussion)?;
        let rollback = self.snapshot_mutable();
        let total = self.bound_focus_areas().len();
        self.focus_area_verdicts.push(verdict);
        let checked = self.focus_area_verdicts.len();
        let short_circuited = self
            .focus_area_verdicts
            .last()
            .is_some_and(|recorded| recorded.disposition == Disposition::Significant);

        if !short_circuited && checked < total {
            return Ok(json!({
                "status": "awaitingFocusAreaChecks",
                "nextFocusAreaId": self.next_pending_focus_area_id(),
                "checkedFocusAreas": checked,
                "totalFocusAreas": total,
                "remainingFocusAreas": total.saturating_sub(checked)
            }));
        }

        let result = (|| -> Result<(), AssessmentError> {
            let pending = self
                .pending_synthesis
                .clone()
                .ok_or_else(error::FocusAreaCheckNotPending::classified)?;
            self.complete_reads(policy, discussion)?;
            let final_disposition =
                combine_pending_and_verdicts(&pending, &self.focus_area_verdicts);
            let judgment = self.build_focus_area_judgment(&pending, final_disposition);
            let previous = self.cumulative.as_ref().map(hash).transpose()?;
            self.record(
                "cumulative",
                judgment,
                previous.as_deref(),
                policy,
                discussion,
            )?;
            self.finish(policy, discussion)
        })();
        if let Err(err) = result {
            self.restore_mutable(rollback);
            return Err(err);
        }

        Ok(json!({
            "status": "complete",
            "disposition": self.disposition(),
            "shortCircuited": short_circuited,
            "checkedFocusAreas": checked,
            "totalFocusAreas": total,
            "remainingFocusAreas": total.saturating_sub(checked)
        }))
    }

    /// Validates worker verdicts for a bound batch without requiring it to be next.
    ///
    /// Parallel workers can therefore submit an arbitrary batch while the durable
    /// coordinator retains the result until every earlier batch has completed.
    pub fn validate_focus_area_batch(
        &self,
        batch: &FocusAreaBatchVerdictInput,
        policy: &str,
        discussion: &str,
    ) -> Result<FocusAreaBatchVerdict, AssessmentError> {
        if batch.verdicts.is_empty() || batch.verdicts.len() > FOCUS_AREA_BATCH_SIZE {
            return Err(error::InvalidFocusAreaVerdict::classified());
        }
        let mut first_index = None;
        let mut validated = Vec::with_capacity(batch.verdicts.len());
        for verdict in &batch.verdicts {
            let index = self
                .bound_focus_areas()
                .iter()
                .position(|focus_area| focus_area.focus_area_id == verdict.focus_area_id)
                .ok_or_else(error::UnknownFocusArea::classified)?;
            if first_index
                .is_some_and(|first: usize| first.saturating_add(validated.len()) != index)
            {
                return Err(error::OutOfOrderFocusArea::classified());
            }
            first_index.get_or_insert(index);
            validated.push(
                self.validated_focus_area_verdict_for(
                    verdict.clone(),
                    self.bound_focus_areas()
                        .get(index)
                        .ok_or_else(error::UnknownFocusArea::classified)?,
                    policy,
                    discussion,
                )?,
            );
        }
        Ok(FocusAreaBatchVerdict {
            verdicts: validated,
        })
    }

    /// Accepts a validated batch at the next queue position.
    ///
    /// A significant verdict stops acceptance within the batch; the coordinator
    /// records later areas and attempts as short-circuited instead of inspected.
    pub fn record_focus_area_batch(
        &mut self,
        batch: &FocusAreaBatchVerdict,
        policy: &str,
        discussion: &str,
    ) -> Result<Value, AssessmentError> {
        if batch.verdicts.is_empty() || batch.verdicts.len() > FOCUS_AREA_BATCH_SIZE {
            return Err(error::InvalidFocusAreaVerdict::classified());
        }
        let input = FocusAreaBatchVerdictInput {
            verdicts: batch
                .verdicts
                .iter()
                .map(FocusAreaVerdictInput::from)
                .collect(),
        };
        let validated = self.validate_focus_area_batch(&input, policy, discussion)?;
        let mut result = None;
        for verdict in validated.verdicts {
            result = Some(self.record_focus_area(
                FocusAreaVerdictInput::from(&verdict),
                policy,
                discussion,
            )?);
            if self.complete {
                break;
            }
        }
        result.ok_or_else(error::InvalidFocusAreaVerdict::classified)
    }

    fn build_focus_area_judgment(
        &self,
        pending: &PendingSynthesis,
        disposition: Disposition,
    ) -> Judgment {
        let decision_rationale =
            build_focus_area_rationale(pending, &self.focus_area_verdicts, disposition);
        let mut rationale = format!(
            "{decision_rationale}{DISCUSSION_SEPARATOR}{}",
            pending.discussion
        );
        if !pending.unresolved_concerns.is_empty() {
            rationale.push_str("\n\nUnresolved concerns: ");
            rationale.push_str(&pending.unresolved_concerns.join("; "));
        }

        let mut evidence = vec!["policy".to_owned(), "discussion".to_owned()];
        evidence.extend(pending.evidence.iter().cloned());
        for verdict in &self.focus_area_verdicts {
            evidence.extend(verdict.evidence.iter().cloned());
        }
        evidence.sort();
        evidence.dedup();

        Judgment {
            disposition,
            rationale,
            evidence,
            concerns: pending.unresolved_concerns.clone(),
            interactions: Vec::new(),
            self_authored_exemptions: pending
                .self_authored_exemptions
                .iter()
                .chain(
                    self.focus_area_verdicts
                        .iter()
                        .flat_map(|verdict| &verdict.self_authored_exemptions),
                )
                .cloned()
                .collect(),
        }
    }

    fn validated_focus_area_verdict(
        &self,
        verdict: FocusAreaVerdictInput,
        policy: &str,
        discussion: &str,
    ) -> Result<FocusAreaVerdict, AssessmentError> {
        let expected = self
            .next_pending_focus_area()
            .ok_or_else(error::OutOfOrderFocusArea::classified)?;
        if verdict.focus_area_id != expected.focus_area_id {
            if !self
                .bound_focus_areas()
                .iter()
                .any(|focus_area| focus_area.focus_area_id == verdict.focus_area_id)
            {
                return Err(error::UnknownFocusArea::classified());
            }
            return Err(error::OutOfOrderFocusArea::classified());
        }
        self.validated_focus_area_verdict_for(verdict, expected, policy, discussion)
    }

    fn validated_focus_area_verdict_for(
        &self,
        input: FocusAreaVerdictInput,
        expected: &FocusAreaRef,
        policy: &str,
        discussion: &str,
    ) -> Result<FocusAreaVerdict, AssessmentError> {
        if input.focus_area_id != expected.focus_area_id {
            return Err(error::OutOfOrderFocusArea::classified());
        }
        let mut verdict = FocusAreaVerdict {
            snapshot_digest: self.snapshot_digest.clone(),
            focus_area_id: input.focus_area_id,
            focus_area_digest: expected.file_sha256.clone(),
            disposition: input.disposition,
            rationale: input.rationale,
            violations: input.violations,
            evidence: input.evidence,
            self_authored_exemptions: input.self_authored_exemptions,
        };
        validate_focus_area_verdict_fields(&verdict)?;
        self.normalize_self_authored_exemptions(
            &mut verdict.self_authored_exemptions,
            Some(&verdict.focus_area_id),
        )?;

        let mut violations = Vec::with_capacity(verdict.violations.len());
        for violation in verdict.violations {
            if violation.chapter_id.trim().is_empty()
                || violation.guideline_summary.trim().is_empty()
                || !expected
                    .chapter_ids
                    .iter()
                    .any(|chapter_id| chapter_id == &violation.chapter_id)
            {
                return Err(error::InvalidFocusAreaVerdict::classified());
            }
            let change_id = self.exact_change(&violation.change_id)?;
            violations.push(FocusAreaViolation {
                change_id,
                ..violation
            });
        }
        verdict.violations = violations;
        verdict.evidence = verdict
            .evidence
            .iter()
            .map(|reference| self.exact_reference(reference))
            .collect::<Result<Vec<_>, _>>()?;
        for reference in &verdict.evidence {
            self.validate_reference(reference)?;
            if !Self::cumulative_semantic_dependency("cumulative", reference) {
                self.require_read(reference, &self.content(reference, policy, discussion)?)?;
            }
        }

        Ok(verdict)
    }

    /// Delivers immutable patch and captured-context text without recording a read.
    ///
    /// Omitted change identifiers during focus checks select the complete captured
    /// comparison. An empty comparison therefore produces a valid empty page.
    pub fn read_change_evidence(
        &self,
        changes: &[String],
        offset: usize,
        limit: usize,
    ) -> Result<Value, AssessmentError> {
        if limit == 0 {
            return Err(error::ZeroReadLimit::classified());
        }
        let resolved: Vec<String> = if changes.is_empty() {
            if self.pending_synthesis.is_none() {
                return Err(error::EmptyBatch::classified());
            }
            self.inventory
                .changes
                .iter()
                .map(|change| change.id.clone())
                .collect()
        } else {
            let mut list = Vec::with_capacity(changes.len());
            let mut seen = HashSet::with_capacity(changes.len());
            for reference in changes {
                let id = self.exact_change(reference)?;
                if !seen.insert(id.clone()) {
                    return Err(error::DuplicateBatchItem::classified());
                }
                list.push(id);
            }
            list
        };

        let mut combined = String::new();
        for id in &resolved {
            let short = self.short_change(id)?;
            let source = self
                .source_evidence
                .get(id)
                .ok_or_else(error::UnknownEvidenceChange::classified)?;
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str("=== ");
            combined.push_str(&short);
            combined.push_str(":patch ===\n");
            combined.push_str(&source.document()?);
            for (reference, context) in &self.contexts {
                if context.request.change_id == *id {
                    let side = match context.request.side {
                        SourceSide::Old => "old",
                        SourceSide::New => "new",
                    };
                    combined.push_str("\n=== ");
                    combined.push_str(reference);
                    combined.push_str(" (side=");
                    combined.push_str(side);
                    combined.push_str(", startLine=");
                    combined.push_str(&context.request.start_line.to_string());
                    combined.push_str(", lineCount=");
                    combined.push_str(&context.request.line_count.to_string());
                    combined.push_str(") ===\n");
                    combined.push_str(context.content(&self.inventory)?);
                }
            }
        }

        slice_read_only_page(&self.snapshot_digest, &combined, offset, limit)
    }

    /// Delivers a bounded line slice from one captured source side.
    pub fn read_source_range(
        &self,
        change: &str,
        side: SourceSide,
        start_line: NonZeroUsize,
        line_count: NonZeroUsize,
        offset: usize,
        limit: NonZeroUsize,
    ) -> Result<Value, AssessmentError> {
        let id = self.exact_change(change)?;
        let entry = self
            .inventory
            .changes
            .iter()
            .find(|item| item.id == id)
            .ok_or_else(error::UnknownChange::classified)?;
        let side_entry = match side {
            SourceSide::Old => entry.old.as_ref(),
            SourceSide::New => entry.new.as_ref(),
        }
        .ok_or_else(error::UnreadableEvidence::classified)?;
        let Content::Text { text } = &side_entry.content else {
            return Err(error::UnreadableEvidence::classified());
        };
        let start_index = start_line.get().saturating_sub(1);
        let mut snippet = String::new();
        let mut emitted = 0_usize;
        // Limit work to the requested line window even if the captured file is very large.
        for (index, line) in text
            .split_inclusive('\n')
            .skip(start_index)
            .take(line_count.get())
            .enumerate()
        {
            let line_number = start_line.get().saturating_add(index);
            snippet.push_str(&line_number.to_string());
            snippet.push_str(": ");
            snippet.push_str(line);
            emitted = emitted.saturating_add(1);
        }
        if emitted == 0 {
            return Err(error::InvalidContextRange::classified());
        }
        slice_read_only_page(&self.snapshot_digest, &snippet, offset, limit.get())
    }

    /// Returns the next focus area in the immutable sequential queue.
    #[must_use]
    pub fn next_focus_area(&self) -> Option<&FocusAreaRef> {
        self.next_pending_focus_area()
    }

    /// Returns the identifier of the next focus area in the immutable queue.
    #[must_use]
    pub fn next_pending_focus_area_id(&self) -> Option<&str> {
        self.next_pending_focus_area()
            .map(|focus_area| focus_area.focus_area_id.as_str())
    }

    /// Returns the number of applicable focus areas bound to this assessment.
    #[must_use]
    pub fn focus_area_count(&self) -> usize {
        self.bound_focus_areas().len()
    }

    /// Returns the committed queue-prefix length, excluding staged parallel results.
    #[must_use]
    pub fn recorded_focus_area_count(&self) -> usize {
        self.focus_area_verdicts.len()
    }

    /// Returns whether the assessment bound at least one applicable focus area.
    #[must_use]
    pub(crate) fn has_bound_focus_areas(&self) -> bool {
        !self.bound_focus_areas().is_empty()
    }

    /// Returns the immutable applicable focus-area queue.
    #[must_use]
    pub(crate) fn bound_focus_areas(&self) -> &[FocusAreaRef] {
        self.focus_area_binding
            .as_ref()
            .map_or(&[], |binding| binding.focus_areas.as_slice())
    }

    /// Returns the verified focus-area binding for repeated-prepare checks.
    #[must_use]
    pub fn focus_area_binding(&self) -> Option<&FocusAreaBinding> {
        self.focus_area_binding.as_ref()
    }

    fn next_pending_focus_area(&self) -> Option<&FocusAreaRef> {
        self.bound_focus_areas().get(self.focus_area_verdicts.len())
    }

    /// Returns one bounded page of focus areas in stable queue order.
    pub fn focus_areas_page(
        &self,
        after: usize,
        limit: usize,
        pending_only: bool,
    ) -> Result<Value, AssessmentError> {
        if limit == 0 {
            return Err(error::ZeroReadLimit::classified());
        }
        let focus_areas = self.bound_focus_areas();
        let total = focus_areas.len();
        let slice = focus_areas.get(after..).unwrap_or(&[]);
        let mut take = slice.len().min(limit);
        let excluded_focus_area_ids = self
            .focus_area_binding
            .as_ref()
            .map(|binding| binding.excluded_focus_area_ids.clone())
            .unwrap_or_default();
        loop {
            let window = slice.get(..take).unwrap_or(&[]);
            let items = window
                .iter()
                .enumerate()
                .filter(|(index, _)| {
                    !pending_only || after.saturating_add(*index) >= self.focus_area_verdicts.len()
                })
                .map(|(index, focus_area)| {
                    let verdict = self.focus_area_verdicts.get(after.saturating_add(index));
                    json!({
                        "focusAreaId": focus_area.focus_area_id,
                        "title": focus_area.title,
                        "fileSha256": focus_area.file_sha256,
                        "status": if verdict.is_some() { "recorded" } else { "pending" },
                        "disposition": verdict.map(|recorded| recorded.disposition)
                    })
                })
                .collect::<Vec<_>>();
            let next_offset = if after.saturating_add(take) < total {
                Some(after.saturating_add(take))
            } else {
                None
            };
            let payload = json!({
                "snapshotDigest": self.snapshot_digest,
                "focusAreaSourceDigest": self.focus_area_binding.as_ref().map(|binding| binding.source_digest.as_str()),
                "excludedFocusAreaIds": excluded_focus_area_ids,
                "awaitingFocusAreaChecks": !self.complete && self.pending_synthesis.is_some(),
                "nextFocusAreaId": self.next_pending_focus_area_id(),
                "checkedFocusAreas": self.focus_area_verdicts.len(),
                "totalFocusAreas": total,
                "remainingFocusAreas": total.saturating_sub(self.focus_area_verdicts.len()),
                "items": items,
                "nextOffset": next_offset
            });
            if check_response(&payload).is_ok() {
                return Ok(payload);
            }
            if take <= 1 {
                return Err(error::OversizedResponse::classified());
            }
            take /= 2;
        }
    }

    /// Validates all persisted binding and verdict invariants.
    pub(crate) fn validate_focus_areas(&self) -> Result<(), AssessmentError> {
        let binding = self
            .focus_area_binding
            .as_ref()
            .ok_or_else(error::InvalidAssessmentBinding::classified)?;
        validate_focus_area_binding(binding)?;
        if binding.focus_areas.is_empty()
            && (!self.focus_area_verdicts.is_empty() || self.pending_synthesis.is_some())
        {
            return Err(error::InvalidAssessmentBinding::classified());
        }
        if self.focus_area_verdicts.len() > binding.focus_areas.len() {
            return Err(error::InvalidAssessmentBinding::classified());
        }
        for (index, verdict) in self.focus_area_verdicts.iter().enumerate() {
            let expected = binding
                .focus_areas
                .get(index)
                .ok_or_else(error::InvalidAssessmentBinding::classified)?;
            let verdict_after_significant = verdict.disposition == Disposition::Significant
                && index != self.focus_area_verdicts.len().saturating_sub(1);
            if verdict.snapshot_digest != self.snapshot_digest
                || verdict.focus_area_id != expected.focus_area_id
                || verdict_after_significant
                || verdict.focus_area_digest != expected.file_sha256
            {
                return Err(error::InvalidAssessmentBinding::classified());
            }
            if validate_focus_area_verdict_fields(verdict).is_err()
                || validate_focus_area_violation_changes(self, verdict).is_err()
                || verdict
                    .evidence
                    .iter()
                    .any(|reference| self.validate_reference(reference).is_err())
            {
                return Err(error::InvalidAssessmentBinding::classified());
            }
        }
        if !self.focus_area_verdicts.is_empty() && self.pending_synthesis.is_none() {
            return Err(error::InvalidAssessmentBinding::classified());
        }
        if let Some(pending) = &self.pending_synthesis
            && (binding.focus_areas.is_empty()
                || pending.rationale.trim().is_empty()
                || pending.discussion.trim().is_empty()
                || pending
                    .unresolved_concerns
                    .iter()
                    .any(|concern| concern.trim().is_empty()))
        {
            return Err(error::InvalidAssessmentBinding::classified());
        }
        Ok(())
    }

    /// Validates that a completed assessment contains a legal focus-area sequence.
    pub(crate) fn validate_focus_area_completion(&self) -> Result<(), AssessmentError> {
        let focus_areas = self.bound_focus_areas();
        self.validate_focus_areas()?;
        if focus_areas.is_empty() {
            return Ok(());
        }

        let Some(pending) = &self.pending_synthesis else {
            // A core refusal needs no focus-area work, because core significance
            // is already sufficient to deny reapproval.
            if self.focus_area_verdicts.is_empty()
                && self.disposition() == Some(Disposition::Significant)
            {
                return Ok(());
            }
            return Err(error::IncompleteFocusAreaChecks::classified());
        };
        if self.focus_area_verdicts.is_empty() {
            return Err(error::IncompleteFocusAreaChecks::classified());
        }
        let last_is_significant = self
            .focus_area_verdicts
            .last()
            .is_some_and(|verdict| verdict.disposition == Disposition::Significant);
        if !last_is_significant && self.focus_area_verdicts.len() != focus_areas.len() {
            return Err(error::IncompleteFocusAreaChecks::classified());
        }
        let expected = combine_pending_and_verdicts(pending, &self.focus_area_verdicts);
        if self
            .cumulative
            .as_ref()
            .map(|judgment| judgment.disposition)
            != Some(expected)
        {
            return Err(error::IncompleteFocusAreaChecks::classified());
        }
        Ok(())
    }
}

fn validate_focus_area_binding(binding: &FocusAreaBinding) -> Result<(), AssessmentError> {
    if binding.source_digest.trim().is_empty() {
        return Err(error::InvalidFocusAreaBinding::classified());
    }
    let mut previous = None;
    let mut included = HashSet::with_capacity(binding.focus_areas.len());
    for focus_area in &binding.focus_areas {
        if focus_area.chapter_ids.is_empty()
            || focus_area.chapter_ids.iter().any(|id| id.trim().is_empty())
        {
            return Err(error::InvalidFocusAreaBinding::classified());
        }
        if focus_area.focus_area_id.trim().is_empty()
            || focus_area.title.trim().is_empty()
            || focus_area.file_path.trim().is_empty()
            || focus_area.file_sha256.trim().is_empty()
            || previous.is_some_and(|previous| previous >= focus_area.focus_area_id.as_str())
            || !included.insert(focus_area.focus_area_id.clone())
        {
            return Err(error::InvalidFocusAreaBinding::classified());
        }
        previous = Some(focus_area.focus_area_id.as_str());
    }
    let mut excluded = HashSet::with_capacity(binding.excluded_focus_area_ids.len());
    let mut previous = None;
    for focus_area_id in &binding.excluded_focus_area_ids {
        if focus_area_id.trim().is_empty()
            || included.contains(focus_area_id)
            || previous.is_some_and(|previous| previous >= focus_area_id.as_str())
            || !excluded.insert(focus_area_id.clone())
        {
            return Err(error::InvalidFocusAreaBinding::classified());
        }
        previous = Some(focus_area_id.as_str());
    }
    Ok(())
}

fn validate_focus_area_verdict_fields(verdict: &FocusAreaVerdict) -> Result<(), AssessmentError> {
    if verdict.rationale.trim().is_empty()
        || verdict.violations.iter().any(|violation| {
            violation.chapter_id.trim().is_empty()
                || violation.guideline_summary.trim().is_empty()
                || violation.change_id.trim().is_empty()
        })
    {
        return Err(error::InvalidFocusAreaVerdict::classified());
    }
    match verdict.disposition {
        Disposition::Significant => {
            if verdict.violations.is_empty()
                || verdict
                    .evidence
                    .iter()
                    .any(|reference| reference.trim().is_empty())
                || verdict.evidence.is_empty()
            {
                return Err(error::MissingViolationEvidence::classified());
            }
        }
        Disposition::Insignificant if !verdict.violations.is_empty() => {
            return Err(error::InvalidFocusAreaVerdict::classified());
        }
        Disposition::Uncertain if verdict.rationale.trim().is_empty() => {
            return Err(error::MissingJudgmentEvidence::classified());
        }
        Disposition::Insignificant | Disposition::Uncertain => {}
    }
    Ok(())
}

fn validate_focus_area_violation_changes(
    assessment: &Assessment,
    verdict: &FocusAreaVerdict,
) -> Result<(), AssessmentError> {
    for violation in &verdict.violations {
        _ = assessment.exact_change(&violation.change_id)?;
    }
    Ok(())
}

fn combine_disposition(left: Disposition, right: Disposition) -> Disposition {
    match (left, right) {
        (Disposition::Significant, _) | (_, Disposition::Significant) => Disposition::Significant,
        (Disposition::Uncertain, _) | (_, Disposition::Uncertain) => Disposition::Uncertain,
        (Disposition::Insignificant, Disposition::Insignificant) => Disposition::Insignificant,
    }
}

fn combine_pending_and_verdicts(
    pending: &PendingSynthesis,
    verdicts: &[FocusAreaVerdict],
) -> Disposition {
    let initial = if !pending.unresolved_concerns.is_empty()
        && pending.disposition == Disposition::Insignificant
    {
        Disposition::Uncertain
    } else {
        pending.disposition
    };
    verdicts.iter().fold(initial, |disposition, verdict| {
        combine_disposition(disposition, verdict.disposition)
    })
}

fn build_focus_area_rationale(
    pending: &PendingSynthesis,
    verdicts: &[FocusAreaVerdict],
    final_disposition: Disposition,
) -> String {
    if final_disposition == Disposition::Insignificant {
        return pending.rationale.clone();
    }
    let mut reasons = Vec::new();
    if pending.disposition != Disposition::Insignificant {
        reasons.push(pending.rationale.clone());
    }
    for verdict in verdicts {
        if verdict.disposition != Disposition::Insignificant {
            let mut reason = format!(
                "Focus area {}: {}",
                verdict.focus_area_id, verdict.rationale
            );
            if !verdict.violations.is_empty() {
                let violations = verdict
                    .violations
                    .iter()
                    .map(|violation| {
                        format!("{} ({})", violation.guideline_summary, violation.change_id)
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                reason.push_str("; violations: ");
                reason.push_str(&violations);
            }
            reasons.push(reason);
        }
    }
    if reasons.is_empty() {
        pending.rationale.clone()
    } else {
        reasons.join("; ")
    }
}

fn slice_read_only_page(
    snapshot_digest: &str,
    document: &str,
    offset: usize,
    limit: usize,
) -> Result<Value, AssessmentError> {
    let total_characters = document.chars().count();
    if offset > total_characters {
        return Err(error::ReadBeyondEvidence::classified());
    }
    let remaining: String = document.chars().skip(offset).take(limit).collect();
    let mut take_chars = remaining.chars().count();
    loop {
        let slice: String = remaining.chars().take(take_chars).collect();
        let next_offset = offset.saturating_add(take_chars);
        let complete = next_offset >= total_characters;
        let payload = json!({
            "snapshotDigest": snapshot_digest,
            "offset": offset,
            "nextOffset": if complete { None } else { Some(next_offset) },
            "totalCharacters": total_characters,
            "complete": complete,
            "text": slice
        });
        if check_response(&payload).is_ok() {
            return Ok(payload);
        }
        if take_chars <= 1 {
            return Err(error::OversizedResponse::classified());
        }
        take_chars /= 2;
    }
}
