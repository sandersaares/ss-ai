//! Bounded instruction-batch subtask tracking, read-only evidence delivery, and join.
//!
//! When an assessment binds a partitioned user-scoped instruction snapshot and the
//! primary worker reports modified public APIs (without an early significant refusal),
//! `synthesize` pauses in `awaitingInstructionChecks`. Independent subtasks evaluate
//! each bounded instruction batch using read-only change/source evidence and record
//! their verdicts here before `join_instructions` atomically computes the final verdict.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Debug, Formatter};
use std::num::NonZeroUsize;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::assessment::{DISCUSSION_SEPARATOR, check_response, hash};
use crate::error::{self, AssessmentError};
use crate::{Assessment, Content, Disposition, Judgment, SourceSide};

/// Immutable instruction snapshot identity and partitioned batch list bound together.
///
/// Pairing both fields in one record prevents an assessment from storing batch
/// descriptors without a snapshot digest or vice versa.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InstructionBinding {
    /// SHA-256 digest binding the ordered batch partition.
    pub(crate) snapshot_digest: String,
    /// Ordered bounded batch descriptors bound to this assessment.
    pub(crate) batches: Vec<InstructionBatchRef>,
}

impl Debug for InstructionBinding {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstructionBinding")
            .field("snapshot_digest", &self.snapshot_digest)
            .field("batch_count", &self.batches.len())
            .finish()
    }
}

/// Immutable reference to one bounded instruction batch bound into an assessment.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstructionBatchRef {
    /// Stable batch identifier (`b1`, `b2`, ...) from `batches.json`.
    pub batch_id: String,
    /// SHA-256 digest binding the batch's exact instruction slices.
    pub content_digest: String,
}

/// Semantic verdict recorded by one bounded instruction-guideline subtask.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstructionBatchVerdict {
    /// Batch identifier matching an entry in the assessment's bound batches.
    pub batch_id: String,
    /// Content digest matching the bound batch to prevent cross-snapshot mixups.
    pub content_digest: String,
    /// Batch-level significance outcome (`insignificant`, `significant`, or `uncertain`).
    pub disposition: Disposition,
    /// Concise explanation of any guideline violation, uncertainty, or compliance finding.
    pub rationale: String,
    /// Native change references implicated by this batch's verdict, if any.
    #[serde(default)]
    pub changes: Vec<String>,
    /// Specific user-scoped guideline titles or paths cited by this verdict, if any.
    #[serde(default)]
    pub guidelines: Vec<String>,
}

impl Debug for InstructionBatchVerdict {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstructionBatchVerdict")
            .field("batch_id", &self.batch_id)
            .field("disposition", &self.disposition)
            .field("rationale_bytes", &self.rationale.len())
            .field("change_count", &self.changes.len())
            .field("guideline_count", &self.guidelines.len())
            .finish_non_exhaustive()
    }
}

/// Core synthesis retained while parallel instruction-guideline subtasks execute.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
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
    /// Exact additional evidence references cited by the primary worker.
    #[serde(default)]
    pub(crate) evidence: Vec<String>,
    /// Exact change IDs whose cumulative edits touch public APIs.
    pub(crate) public_api_changes: Vec<String>,
}

impl Debug for PendingSynthesis {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingSynthesis")
            .field("disposition", &self.disposition)
            .field("rationale_bytes", &self.rationale.len())
            .field("discussion_bytes", &self.discussion.len())
            .field("unresolved_concern_count", &self.unresolved_concerns.len())
            .field("evidence_count", &self.evidence.len())
            .field("public_api_change_count", &self.public_api_changes.len())
            .finish()
    }
}

impl Assessment {
    /// Binds an immutable partitioned instruction snapshot to an unstarted assessment.
    ///
    /// An exact repeat of an existing binding is idempotent; attempting to replace an
    /// existing binding with a different digest or batch list is rejected.
    pub fn bind_instructions(
        &mut self,
        snapshot_digest: String,
        batches: Vec<InstructionBatchRef>,
    ) -> Result<(), AssessmentError> {
        if self.complete
            || self.pending_synthesis.is_some()
            || !self.instruction_verdicts.is_empty()
        {
            return Err(error::ImmutableAssessment::classified());
        }
        if snapshot_digest.trim().is_empty() {
            return Err(error::InvalidInstructionBatch::classified());
        }
        let mut seen = HashSet::with_capacity(batches.len());
        for batch in &batches {
            if batch.batch_id.trim().is_empty()
                || batch.content_digest.trim().is_empty()
                || !seen.insert(batch.batch_id.clone())
            {
                return Err(error::InvalidInstructionBatch::classified());
            }
        }
        let candidate = InstructionBinding {
            snapshot_digest,
            batches,
        };
        if let Some(existing) = &self.instruction_binding {
            if *existing == candidate {
                return Ok(());
            }
            return Err(error::ImmutableAssessment::classified());
        }
        self.instruction_binding = Some(candidate);
        Ok(())
    }

    /// Records one bounded instruction-batch verdict, accepting identical retries idempotently.
    ///
    /// Rejects conflicting verdict submissions for an already-recorded batch.
    pub fn record_instruction_batch(
        &mut self,
        mut verdict: InstructionBatchVerdict,
    ) -> Result<Value, AssessmentError> {
        if self.complete {
            return Err(error::ImmutableAssessment::classified());
        }
        if self.pending_synthesis.is_none() {
            return Err(error::InstructionCheckNotPending::classified());
        }
        if verdict.rationale.trim().is_empty() {
            return Err(error::MissingJudgmentEvidence::classified());
        }
        let expected = self
            .bound_instruction_batches()
            .iter()
            .find(|batch| batch.batch_id == verdict.batch_id)
            .ok_or_else(error::UnknownInstructionBatch::classified)?;
        if expected.content_digest != verdict.content_digest {
            return Err(error::InstructionBatchDigestMismatch::classified());
        }
        let mut resolved_changes = Vec::with_capacity(verdict.changes.len());
        for reference in &verdict.changes {
            resolved_changes.push(self.exact_change(reference)?);
        }
        resolved_changes.sort();
        resolved_changes.dedup();
        verdict.changes = resolved_changes;

        let batch_id = verdict.batch_id.clone();
        let disposition = verdict.disposition;
        if let Some(existing) = self.instruction_verdicts.get(&batch_id) {
            // Identical retries are idempotent; conflicting verdicts must not silently overwrite.
            if *existing != verdict {
                return Err(error::ConflictingInstructionVerdict::classified());
            }
        } else {
            self.instruction_verdicts.insert(batch_id.clone(), verdict);
        }

        let total_batches = self.bound_instruction_batches().len();
        let pending_count = total_batches.saturating_sub(self.instruction_verdicts.len());
        Ok(json!({
            "batchId": batch_id,
            "disposition": disposition,
            "recordedBatches": self.instruction_verdicts.len(),
            "totalBatches": total_batches,
            "pendingBatchCount": pending_count,
            "readyToJoin": pending_count == 0
        }))
    }

    /// Joins core synthesis with all instruction-batch verdicts and completes atomically.
    pub fn join_instructions(
        &mut self,
        policy: &str,
        discussion: &str,
    ) -> Result<Value, AssessmentError> {
        if self.complete {
            return Err(error::ImmutableAssessment::classified());
        }
        let pending = self
            .pending_synthesis
            .clone()
            .ok_or_else(error::InstructionCheckNotPending::classified)?;
        let (final_disposition, verdicts) = self.compute_joined_disposition(&pending)?;

        let rollback = self.snapshot_mutable();
        let result = (|| -> Result<(), AssessmentError> {
            self.complete_reads(policy, discussion)?;

            let decision_rationale = build_joined_rationale(&pending, &verdicts, final_disposition);
            let mut full_rationale = format!(
                "{decision_rationale}{DISCUSSION_SEPARATOR}{}",
                pending.discussion
            );
            if !pending.unresolved_concerns.is_empty() {
                full_rationale.push_str("\n\nUnresolved concerns: ");
                full_rationale.push_str(&pending.unresolved_concerns.join("; "));
            }

            let mut evidence = vec!["policy".to_owned(), "discussion".to_owned()];
            evidence.extend(pending.evidence.iter().cloned());
            evidence.sort();
            evidence.dedup();

            let previous = self.cumulative.as_ref().map(hash).transpose()?;
            self.record(
                "cumulative",
                Judgment {
                    disposition: final_disposition,
                    rationale: full_rationale,
                    evidence,
                    concerns: pending.unresolved_concerns.clone(),
                    interactions: Vec::new(),
                },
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
            "snapshotDigest": self.snapshot_digest,
            "complete": self.complete,
            "disposition": self.disposition(),
            "assessmentDigest": self.digest,
            "recordedBatches": self.instruction_verdicts.len(),
            "totalBatches": self.bound_instruction_batches().len()
        }))
    }

    /// Delivers immutable patch and context text without mutating read state.
    ///
    /// When `changes` is empty and `pending_synthesis` is present, defaults to the
    /// declared `public_api_changes` so instruction subtasks never need an unbounded
    /// list of change IDs passed inline.
    ///
    /// Note: each page bounds its serialized response size while assembling the
    /// selected change text in memory. Avoiding a persisted index keeps read-only
    /// delivery lock-free and simple; revisit if very large multi-thousand-change
    /// API diffs show material repeated-assembly latency.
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
            let pending = self
                .pending_synthesis
                .as_ref()
                .ok_or_else(error::EmptyBatch::classified)?;
            if pending.public_api_changes.is_empty() {
                return Err(error::EmptyBatch::classified());
            }
            pending.public_api_changes.clone()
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

    /// Delivers a bounded read-only line slice from a captured source side.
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
        // Stream only the requested window so small reads never index the entire file.
        for (idx, line) in text
            .split_inclusive('\n')
            .skip(start_index)
            .take(line_count.get())
            .enumerate()
        {
            let line_number = start_line.get().saturating_add(idx);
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

    /// Returns ordered identifiers of bound instruction batches still lacking a verdict.
    #[must_use]
    pub fn pending_instruction_batch_ids(&self) -> Vec<String> {
        self.bound_instruction_batches()
            .iter()
            .filter(|batch| !self.instruction_verdicts.contains_key(&batch.batch_id))
            .map(|batch| batch.batch_id.clone())
            .collect()
    }

    /// Returns the bound instruction batch count for budget scaling.
    #[must_use]
    pub fn instruction_batch_count(&self) -> usize {
        self.bound_instruction_batches().len()
    }

    /// Returns whether at least one instruction batch is bound to this assessment.
    #[must_use]
    pub(crate) fn has_bound_instruction_batches(&self) -> bool {
        !self.bound_instruction_batches().is_empty()
    }

    /// Returns the bound instruction batch slice, or an empty slice when unbound.
    #[must_use]
    pub(crate) fn bound_instruction_batches(&self) -> &[InstructionBatchRef] {
        self.instruction_binding
            .as_ref()
            .map_or(&[], |binding| binding.batches.as_slice())
    }

    /// Returns the bound instruction snapshot digest and batch list for repeated-prepare checks.
    #[must_use]
    pub fn instruction_binding(&self) -> Option<(&str, &[InstructionBatchRef])> {
        self.instruction_binding
            .as_ref()
            .map(|binding| (binding.snapshot_digest.as_str(), binding.batches.as_slice()))
    }

    /// Returns one bounded page of bound instruction batches in stable index order.
    ///
    /// Advancing `after` through the immutable bound-batch order ensures
    /// concurrent verdict recording never shifts pagination offsets or skips batches.
    pub fn instruction_batches_page(
        &self,
        after: usize,
        limit: usize,
        pending_only: bool,
    ) -> Result<Value, AssessmentError> {
        let batches = self.bound_instruction_batches();
        let total = batches.len();
        let slice = batches.get(after..).unwrap_or(&[]);
        let max_items = slice.len().min(limit);
        let mut take = max_items;
        let public_api_change_count = self
            .pending_synthesis
            .as_ref()
            .map_or(0, |pending| pending.public_api_changes.len());
        loop {
            let window = slice.get(..take).unwrap_or(&[]);
            let items: Vec<Value> = window
                .iter()
                .filter(|batch| {
                    !pending_only || !self.instruction_verdicts.contains_key(&batch.batch_id)
                })
                .map(|batch| {
                    let verdict = self.instruction_verdicts.get(&batch.batch_id);
                    json!({
                        "batchId": batch.batch_id,
                        "contentDigest": batch.content_digest,
                        "recorded": verdict.is_some(),
                        "disposition": verdict.map(|v| v.disposition)
                    })
                })
                .collect();
            let next_offset = if after.saturating_add(take) < total {
                Some(after.saturating_add(take))
            } else {
                None
            };
            let payload = json!({
                "snapshotDigest": self.snapshot_digest,
                "instructionSnapshotDigest": self.instruction_binding.as_ref().map(|b| b.snapshot_digest.as_str()),
                "awaitingInstructionChecks": !self.complete && self.pending_synthesis.is_some(),
                "total": total,
                "recordedBatches": self.instruction_verdicts.len(),
                "totalBatches": total,
                "publicApiChangeCount": public_api_change_count,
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

    /// Validates all bound batch verdicts and computes the joined cumulative disposition.
    fn compute_joined_disposition(
        &self,
        pending: &PendingSynthesis,
    ) -> Result<(Disposition, Vec<InstructionBatchVerdict>), AssessmentError> {
        let batches = self.bound_instruction_batches();
        let mut expected = if !pending.unresolved_concerns.is_empty()
            && pending.disposition == Disposition::Insignificant
        {
            Disposition::Uncertain
        } else {
            pending.disposition
        };
        let mut verdicts = Vec::with_capacity(batches.len());
        for batch in batches {
            let verdict = self
                .instruction_verdicts
                .get(&batch.batch_id)
                .ok_or_else(error::IncompleteInstructionChecks::classified)?;
            if verdict.content_digest != batch.content_digest {
                return Err(error::InstructionBatchDigestMismatch::classified());
            }
            expected = combine_disposition(expected, verdict.disposition);
            verdicts.push(verdict.clone());
        }
        Ok((expected, verdicts))
    }

    /// Enforces that full completion either bypassed via explicit no-API fast path,
    /// reached a significant refusal, or joined all bound instruction batch verdicts.
    pub(crate) fn validate_instruction_completion(&self) -> Result<(), AssessmentError> {
        if !self.has_bound_instruction_batches() {
            return Ok(());
        }
        if self.disposition() == Some(Disposition::Significant) {
            return Ok(());
        }
        if self.instruction_checks_bypassed {
            return Ok(());
        }
        let Some(pending) = &self.pending_synthesis else {
            return Err(error::IncompleteInstructionChecks::classified());
        };
        let (expected, _) = self.compute_joined_disposition(pending)?;
        // Compare against the joined cumulative judgment rather than overall self.disposition(),
        // which independently folds in per-change judgments and check resolutions.
        if self
            .cumulative
            .as_ref()
            .map(|judgment| judgment.disposition)
            != Some(expected)
        {
            return Err(error::IncompleteInstructionChecks::classified());
        }
        Ok(())
    }

    /// Validates bound instruction batch descriptors, verdicts, and pending synthesis.
    pub(crate) fn validate_instructions(&self) -> Result<(), AssessmentError> {
        let Some(binding) = &self.instruction_binding else {
            if !self.instruction_verdicts.is_empty()
                || self.pending_synthesis.is_some()
                || self.instruction_checks_bypassed
            {
                return Err(error::InvalidAssessmentBinding::classified());
            }
            return Ok(());
        };
        if binding.snapshot_digest.trim().is_empty() {
            return Err(error::InvalidAssessmentBinding::classified());
        }
        let mut by_id = HashMap::with_capacity(binding.batches.len());
        for batch in &binding.batches {
            if batch.batch_id.trim().is_empty()
                || batch.content_digest.trim().is_empty()
                || by_id
                    .insert(batch.batch_id.as_str(), batch.content_digest.as_str())
                    .is_some()
            {
                return Err(error::InvalidAssessmentBinding::classified());
            }
        }
        for (id, verdict) in &self.instruction_verdicts {
            if verdict.batch_id != *id
                || verdict.rationale.trim().is_empty()
                || by_id.get(id.as_str()) != Some(&verdict.content_digest.as_str())
            {
                return Err(error::InvalidAssessmentBinding::classified());
            }
        }
        if let Some(pending) = &self.pending_synthesis {
            if pending.rationale.trim().is_empty() || pending.discussion.trim().is_empty() {
                return Err(error::InvalidAssessmentBinding::classified());
            }
            for change_id in &pending.public_api_changes {
                if !self.inventory.changes.iter().any(|c| c.id == *change_id) {
                    return Err(error::InvalidAssessmentBinding::classified());
                }
            }
        }
        Ok(())
    }
}

/// Combines two dispositions with strict fail-closed precedence (`Significant > Uncertain > Insignificant`).
fn combine_disposition(left: Disposition, right: Disposition) -> Disposition {
    match (left, right) {
        (Disposition::Significant, _) | (_, Disposition::Significant) => Disposition::Significant,
        (Disposition::Uncertain, _) | (_, Disposition::Uncertain) => Disposition::Uncertain,
        (Disposition::Insignificant, Disposition::Insignificant) => Disposition::Insignificant,
    }
}

/// Builds the concise joined decision rationale without dropping blocking uncertainty reasons.
fn build_joined_rationale(
    pending: &PendingSynthesis,
    verdicts: &[InstructionBatchVerdict],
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
            reasons.push(verdict.rationale.clone());
        }
    }
    if reasons.is_empty() {
        pending.rationale.clone()
    } else {
        reasons.join("; ")
    }
}

/// Returns a bounded UTF-8 page from an immutable text buffer that fits within `RESPONSE_BYTES`.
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
            "nextOffset": next_offset,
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
