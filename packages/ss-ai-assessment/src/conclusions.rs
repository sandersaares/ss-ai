//! Concise worker inputs expand into exact native evidence and coverage records.

use std::collections::HashSet;
use std::iter::once;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::SelfAuthoredExemption;
use crate::assessment::{
    DISCUSSION_SEPARATOR, RESPONSE_BYTES, check_response, compact_batch_page, document_digest,
    hash,
};
use crate::error::{self, AssessmentError};
use crate::focus_areas::PendingSynthesis;
use crate::{Assessment, BatchJudgmentItem, BatchJudgmentRequest, Disposition, Judgment};

/// One explanation can cover changes with the same substantive conclusion.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConclusionGroup {
    /// Native short change references from this snapshot's inventory.
    pub changes: Vec<String>,
    /// Semantic outcome shared by these changes.
    pub disposition: Disposition,
    /// Concise explanation of the group's behavior and significance.
    pub rationale: String,
    /// Additional exact evidence beyond natively bound patches and context.
    #[serde(default)]
    pub evidence: Vec<String>,
    /// Auditable self-authored requests that change the ordinary significance result.
    #[serde(default)]
    pub self_authored_exemptions: Vec<SelfAuthoredExemption>,
}

/// A conditional grouped transaction never partially installs its conclusions.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GroupedConclusions {
    /// Binds all short references and replacements to the current native state.
    pub state_token: String,
    /// Distinct changes grouped by their substantive conclusion.
    pub groups: Vec<ConclusionGroup>,
}

/// The final independent reasoning covers outcome, discussion, and open concerns.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FinalSynthesis {
    /// Binds the synthesis to the final set of change conclusions.
    pub state_token: String,
    /// Independently reasoned cumulative outcome.
    pub disposition: Disposition,
    /// Combined behavior and significance, not a mechanical reduction of labels.
    pub rationale: String,
    /// Material discussion and its disposition; concise when nothing is material.
    pub discussion: String,
    /// Any remaining substantive concern prevents renewal.
    #[serde(default)]
    pub unresolved_concerns: Vec<String>,
    /// Specific additional evidence supporting combined effects or discussion.
    #[serde(default)]
    pub evidence: Vec<String>,
    /// Auditable self-authored request exceptions accepted by final synthesis.
    #[serde(default)]
    pub self_authored_exemptions: Vec<SelfAuthoredExemption>,
}

impl Assessment {
    /// Short references are inventory positions within the exact snapshot and state.
    pub(crate) fn short_change(&self, id: &str) -> Result<String, AssessmentError> {
        self.inventory
            .changes
            .iter()
            .position(|change| change.id == id)
            .map(|index| format!("c{}", index.saturating_add(1)))
            .ok_or_else(error::UnknownChange::classified)
    }

    /// Resolve only native-issued references, never path guesses or abbreviated hashes.
    pub(crate) fn exact_change(&self, reference: &str) -> Result<String, AssessmentError> {
        if let Some(number) = reference
            .strip_prefix('c')
            .and_then(|value| value.parse::<usize>().ok())
        {
            if reference != format!("c{number}") {
                return Err(error::UnknownChange::classified());
            }
            return number
                .checked_sub(1)
                .and_then(|index| self.inventory.changes.get(index))
                .map(|change| change.id.clone())
                .ok_or_else(error::UnknownChange::classified);
        }
        // Exact identifiers remain usable by internal evidence readers and retained bindings.
        self.inventory
            .changes
            .iter()
            .find(|change| change.id == reference)
            .map(|change| change.id.clone())
            .ok_or_else(error::UnknownChange::classified)
    }

    /// Evidence suffixes retain their meaning after resolving the native change reference.
    pub(crate) fn exact_reference(&self, reference: &str) -> Result<String, AssessmentError> {
        if let Some((id, side)) = reference.split_once(':')
            && id.starts_with('c')
            && id
                .get(1..)
                .is_some_and(|suffix| suffix.chars().all(|c| c.is_ascii_digit()))
        {
            return Ok(format!("{}:{side}", self.exact_change(id)?));
        }
        Ok(reference.to_owned())
    }

    /// Expand grouped semantics into exact, individually validated coverage natively.
    pub fn conclude(
        &mut self,
        request: GroupedConclusions,
        policy: &str,
        discussion: &str,
    ) -> Result<Value, AssessmentError> {
        if request.state_token != self.state_token()? {
            return Err(error::StaleAssessment::classified());
        }
        if request.groups.is_empty() {
            return Err(error::EmptyBatch::classified());
        }
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        for mut group in request.groups {
            if group.changes.is_empty() {
                return Err(error::EmptyBatch::classified());
            }
            self.normalize_self_authored_exemptions(&mut group.self_authored_exemptions, None)?;
            let additional = group
                .evidence
                .iter()
                .map(|reference| self.exact_reference(reference))
                .collect::<Result<Vec<_>, _>>()?;
            for reference in group.changes {
                let id = self.exact_change(&reference)?;
                if !seen.insert(id.clone()) {
                    return Err(error::DuplicateBatchItem::classified());
                }
                let mut evidence = vec![format!("{id}:patch")];
                evidence.extend(additional.iter().cloned());
                evidence.sort();
                evidence.dedup();
                items.push(BatchJudgmentItem {
                    previous_digest: self.decisions.get(&id).map(hash).transpose()?,
                    id: id.clone(),
                    judgment: Judgment {
                        disposition: group.disposition,
                        rationale: group.rationale.clone(),
                        evidence,
                        concerns: Vec::new(),
                        interactions: Vec::new(),
                        self_authored_exemptions: group
                            .self_authored_exemptions
                            .iter()
                            .filter(|exemption| exemption.change_id == id)
                            .cloned()
                            .collect(),
                    },
                });
            }
        }
        self.record_batch_response(
            BatchJudgmentRequest {
                state_token: request.state_token,
                items,
            },
            policy,
            discussion,
            true,
        )
    }

    /// Atomically bind final reasoning and complete only fully examined comparisons.
    pub fn synthesize(
        &mut self,
        synthesis: FinalSynthesis,
        policy: &str,
        discussion: &str,
    ) -> Result<Value, AssessmentError> {
        self.validate_focus_areas()?;
        if self.complete {
            return Err(error::ImmutableAssessment::classified());
        }
        if self.pending_synthesis.is_some() {
            // Once focus checks begin, only the sequential verdict path may finalize.
            return Err(error::IncompleteFocusAreaChecks::classified());
        }
        if synthesis.state_token != self.state_token()? {
            return Err(error::StaleAssessment::classified());
        }
        if synthesis.rationale.trim().is_empty()
            || synthesis.discussion.trim().is_empty()
            || synthesis
                .unresolved_concerns
                .iter()
                .any(|text| text.trim().is_empty())
        {
            return Err(error::MissingJudgmentEvidence::classified());
        }
        self.validate_self_authored_exemptions(&synthesis.self_authored_exemptions, None)?;
        let rollback = self.snapshot_mutable();
        let result = (|| -> Result<Value, AssessmentError> {
            // Missing delivery is incomplete work, not a synthesized semantic refusal.
            self.complete_reads(policy, discussion)?;
            let mut resolved_evidence = Vec::with_capacity(synthesis.evidence.len());
            for reference in &synthesis.evidence {
                resolved_evidence.push(self.exact_reference(reference)?);
            }
            // A favorable label cannot erase an explicitly unresolved concern.
            let disposition = if !synthesis.unresolved_concerns.is_empty()
                && synthesis.disposition == Disposition::Insignificant
            {
                Disposition::Uncertain
            } else {
                synthesis.disposition
            };
            let any_change_significant = self
                .decisions
                .values()
                .any(|judgment| judgment.disposition == Disposition::Significant);

            let mut evidence = vec!["policy".to_owned(), "discussion".to_owned()];
            evidence.extend(resolved_evidence.iter().cloned());
            evidence.sort();
            evidence.dedup();
            let mut rationale = format!(
                "{}{DISCUSSION_SEPARATOR}{}",
                synthesis.rationale, synthesis.discussion
            );
            if !synthesis.unresolved_concerns.is_empty() {
                rationale.push_str("\n\nUnresolved concerns: ");
                rationale.push_str(&synthesis.unresolved_concerns.join("; "));
            }
            let core_judgment = Judgment {
                disposition,
                rationale,
                evidence,
                concerns: synthesis.unresolved_concerns,
                interactions: Vec::new(),
                self_authored_exemptions: synthesis.self_authored_exemptions,
            };

            // Every applicable user-scoped focus area examines the full diff after
            // core synthesis unless core evidence already establishes a refusal.
            if self.has_bound_focus_areas()
                && disposition != Disposition::Significant
                && !any_change_significant
            {
                // Validate core coverage, checkpoints, and cited evidence before pausing
                // so primary-worker errors fail immediately instead of after dispatch.
                self.validate_pending_core_synthesis(&core_judgment, policy, discussion)?;
                self.pending_synthesis = Some(PendingSynthesis {
                    disposition,
                    rationale: synthesis.rationale,
                    discussion: synthesis.discussion,
                    unresolved_concerns: core_judgment.concerns,
                    evidence: resolved_evidence,
                    self_authored_exemptions: core_judgment.self_authored_exemptions,
                });
                self.focus_area_verdicts.clear();
                return Ok(json!({
                    "status": "awaitingFocusAreaChecks",
                    "nextFocusAreaId": self.next_pending_focus_area_id(),
                    "snapshotDigest": self.snapshot_digest,
                    "totalFocusAreas": self.focus_area_count()
                }));
            }

            let previous = self.cumulative.as_ref().map(hash).transpose()?;
            self.record(
                "cumulative",
                core_judgment,
                previous.as_deref(),
                policy,
                discussion,
            )?;
            self.finish(policy, discussion)?;
            Ok(json!({
                "status": "complete",
                "disposition": self.disposition(),
                "snapshotDigest": self.snapshot_digest,
                "totalFocusAreas": self.focus_area_count()
            }))
        })();
        if result.is_err() {
            self.restore_mutable(rollback);
        }
        result
    }

    /// Deliver the next bounded evidence batch with native offsets and grouping.
    pub fn read_next(
        &mut self,
        read_token: &str,
        policy: &str,
        discussion: &str,
    ) -> Result<Value, AssessmentError> {
        self.read_next_page(read_token, &[], None, 0, policy, discussion)
    }

    /// Selects relevant changes while native code owns their evidence continuations.
    pub fn read_next_for(
        &mut self,
        read_token: &str,
        changes: &[String],
        policy: &str,
        discussion: &str,
    ) -> Result<Value, AssessmentError> {
        self.read_next_page(read_token, changes, None, 0, policy, discussion)
    }

    /// Delivers one bounded evidence page and a cursor for the next page.
    pub fn read_next_page(
        &mut self,
        read_token: &str,
        changes: &[String],
        continuation_reference: Option<&str>,
        offset: usize,
        policy: &str,
        discussion: &str,
    ) -> Result<Value, AssessmentError> {
        if read_token != self.read_token()? {
            return Err(error::StaleReadToken::classified());
        }
        let mut selected = Vec::new();
        let mut seen = HashSet::new();
        for reference in changes {
            let id = self.exact_change(reference)?;
            if !seen.insert(id.clone()) {
                return Err(error::DuplicateBatchItem::classified());
            }
            selected.push(id);
        }
        // Requested context supports active reasoning; patches can then receive
        // conclusions without waiting for the final complete discussion synthesis.
        let references = once("policy".to_owned())
            .chain(
                self.contexts
                    .iter()
                    .filter(|(_, context)| {
                        selected.is_empty() || seen.contains(&context.request.change_id)
                    })
                    .map(|(reference, _)| reference.clone()),
            )
            .chain(if selected.is_empty() {
                self.inventory
                    .changes
                    .iter()
                    .map(|change| format!("{}:patch", change.id))
                    .collect::<Vec<_>>()
            } else {
                selected.iter().map(|id| format!("{id}:patch")).collect()
            })
            .chain(selected.is_empty().then(|| "discussion".to_owned()))
            .collect::<Vec<_>>();
        let continuation_index = continuation_reference
            .map(|reference| {
                references
                    .iter()
                    .position(|candidate| candidate == reference)
                    .ok_or_else(error::InvalidReference::classified)
            })
            .transpose()?
            .unwrap_or(0);
        let mut items = Vec::new();
        for (index, reference) in references.iter().enumerate().skip(continuation_index) {
            let content = self.content(reference, policy, discussion)?;
            let current_offset = if index == continuation_index { offset } else { 0 };
            if content.is_empty() {
                // Empty documents are complete evidence, but retain an explicit
                // digest-bound item so the bundle cannot silently omit them.
                let item = json!({
                    "reference": reference,
                    "offset": current_offset,
                    "nextOffset": null,
                    "totalCharacters": 0,
                    "complete": true,
                    "text": "",
                    "contentDigest": document_digest(&content)
                });
                items.push(item);
            } else {
                let page = self.read_page(
                    reference,
                    current_offset,
                    RESPONSE_BYTES,
                    policy,
                    discussion,
                    false,
                )?;
                items.push(compact_batch_page(page)?);
            }
            let candidate = json!({
                "snapshotDigest": self.snapshot_digest,
                "readToken": read_token,
                "items": items.clone()
            });
            if check_response(&candidate).is_err() {
                items.pop();
                if items.is_empty() {
                    return Err(error::IncompleteEvidenceReads::classified());
                }
                break;
            }
            // A partial document owns the continuation cursor. Continuing to a later
            // document would let a short peer fit before the unread suffix is delivered.
            if items
                .last()
                .and_then(|item| item.get("nextOffset"))
                .is_some_and(|offset| !offset.is_null())
            {
                break;
            }
        }
        if items.is_empty() {
            return Err(error::IncompleteEvidenceReads::classified());
        }
        let last_item = items.last();
        let last_reference = last_item
            .and_then(|item| item.get("reference"))
            .and_then(Value::as_str);
        let next_reference = if last_item
            .and_then(|item| item.get("nextOffset"))
            .and_then(Value::as_u64)
            .is_some()
        {
            last_reference.map(str::to_owned)
        } else {
            let delivered =
                last_reference.ok_or_else(error::IncompleteEvidenceReads::classified)?;
            references
                .iter()
                .position(|reference| reference == delivered)
                .and_then(|position| references.get(position.saturating_add(1)))
                .cloned()
        };
        let next_offset = items
            .last()
            .and_then(|item| item.get("nextOffset"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let response = json!({
            "snapshotDigest": self.snapshot_digest,
            "readToken": read_token,
            "items": items,
            "nextReference": next_reference,
            "nextOffset": next_offset
        });
        check_response(&response)?;
        Ok(response)
    }

}
