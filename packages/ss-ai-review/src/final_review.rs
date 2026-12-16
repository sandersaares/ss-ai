//! Composes the final review transaction with the provider-specific operations.
#![expect(
    clippy::indexing_slicing,
    reason = "The composition only indexes JSON values that its validated provider and journal records construct"
)]

use std::any::type_name;
use std::collections::{HashMap, HashSet};
use std::fmt::{Debug, Formatter, Result as StdFmtResult};
use std::path::Path;

use ohno::AppError;
use serde_json::{Value, from_value, json};
use sha2::{Digest, Sha256};
use ss_ai_runtime::FileTransaction;

use crate::error::fail;
use crate::final_review_transaction::{self, Effects};
use crate::identity::Identity;
use crate::target::{Platform, Target};
use crate::transport::Transport;
use crate::{
    Clock, Http, Process, PublicationPlanItem, ResolvedAnchor, ado_capture, final_review_ado,
    final_review_github, github_capture,
};

/// Validated local inputs for a final review publication.
#[expect(
    clippy::exhaustive_structs,
    reason = "This is an internal command composition interface"
)]
pub struct FinalReviewInput<'a> {
    /// Validated pull request coordinates.
    pub target: &'a Value,
    /// Ordered, rendered finding operations.
    pub plan: &'a [PublicationPlanItem],
    /// Summary rendered from the approved findings.
    pub summary_body: &'a str,
    /// Hash of the audited capture.
    pub expected_evidence_hash: &'a str,
    /// Threads from the audited capture, for reconciling journaled self-reopens.
    pub baseline_threads: Option<&'a [Value]>,
    /// Account whose authorship was established in the audited capture.
    pub expected_identity: &'a Value,
    /// Reviewed source object.
    pub source_commit: &'a str,
    /// Reviewed merge-base object.
    pub merge_base_commit: &'a str,
    /// Explicit authorization to remove an existing GitHub draft.
    pub discard_pending_review: bool,
    /// Resume only when the prior GitHub draft was durably confirmed discarded.
    pub resume_discarded_publication: bool,
    /// Reconcile an interrupted, potentially submitted GitHub publication.
    pub resume_pending_publication: bool,
    /// Explicit authorization to publish to a closed pull request.
    pub publish_closed: bool,
    /// Merge decision derived from a validated, commit-bound record.
    pub approve_merge: bool,
    /// Optional Azure OAuth tenant.
    pub tenant: Option<&'a str>,
}

impl Debug for FinalReviewInput<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> StdFmtResult {
        f.debug_struct(type_name::<Self>())
            .field("finding_count", &self.plan.len())
            .field("approve_merge", &self.approve_merge)
            .field("publish_closed", &self.publish_closed)
            .field("has_tenant", &self.tenant.is_some())
            .finish_non_exhaustive()
    }
}

/// Checks a prior result while retaining ownership of the publication lock.
///
/// # Errors
///
/// Rejects a prior result that requires reconciliation. The recovery option
/// accepts only a failed GitHub attempt whose pending draft was confirmed deleted
/// and whose journal contains no reply or possible submission.
pub fn final_review_check_prior(
    journal: &mut FileTransaction<'_>,
    target: &Value,
    resume_discarded: bool,
    resume_pending: bool,
) -> Result<(), AppError> {
    final_review_transaction::check_prior(journal, target, resume_discarded, resume_pending)
}

/// Runs provider preflight and the final review transaction under the retained lock.
///
/// The caller supplies already validated and rendered local inputs. The hash
/// callback applies the same canonical capture rules as the audited capture.
///
/// # Errors
///
/// Rejects stale evidence, provider refusals, and durable journal failures.
pub fn publish_final_review(
    journal: &mut FileTransaction<'_>,
    result_path: &Path,
    input: &FinalReviewInput<'_>,
    process: &dyn Process,
    http: &dyn Http,
    clock: &dyn Clock,
    capture_hash: impl Fn(&Value) -> Result<String, AppError>,
) -> Result<Value, AppError> {
    if input.resume_discarded_publication && input.discard_pending_review {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot combine resume_discarded_publication with discard_pending_review",
        ));
    }
    if input.resume_pending_publication
        && (input.resume_discarded_publication || input.discard_pending_review)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Cannot combine resume_pending_publication with discard or discarded-draft resume",
        ));
    }
    final_review_transaction::check_prior(
        journal,
        input.target,
        input.resume_discarded_publication,
        input.resume_pending_publication,
    )?;
    let target: Target = from_value(input.target.clone())?;
    let expected_identity: Identity = from_value(input.expected_identity.clone())?;
    expected_identity.validate()?;
    if expected_identity.platform != target.platform
        || (expected_identity.id.is_none()
            && expected_identity.descriptor.is_none()
            && expected_identity.unique_name.is_none())
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Audited identity cannot identify this provider account",
        ));
    }
    let publication_intent = publication_intent_digest(
        input.target,
        input.source_commit,
        input.merge_base_commit,
        input.approve_merge,
        input.summary_body,
        input.expected_identity,
        input.expected_evidence_hash,
        input.plan,
    )?;
    if input.resume_pending_publication || input.resume_discarded_publication {
        final_review_transaction::check_publication_intent(journal, &publication_intent)?;
    }
    let mut transport = Transport::new(&target, input.tenant, process, http, clock);
    let state = match target.platform {
        Platform::GitHub => final_review_github::state(&mut transport, &target),
        Platform::AzureDevOps => final_review_ado::state(&mut transport, &target),
    }?;
    let active = state
        .get("isActive")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Publication state has no active status",
            )
        })?;
    if !active && !input.publish_closed {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Pull request is closed; explicit authorization is required",
        ));
    }
    // Completing a PR can move its merge base while the reviewed diff remains
    // immutable; the source commit must still match for every publication.
    if !state
        .get("sourceCommit")
        .and_then(Value::as_str)
        .is_some_and(|value| value.eq_ignore_ascii_case(input.source_commit))
        || active
            && !state
                .get("mergeBaseCommit")
                .and_then(Value::as_str)
                .is_some_and(|value| value.eq_ignore_ascii_case(input.merge_base_commit))
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Pull request revisions changed before publication",
        ));
    }

    let paths = input
        .plan
        .iter()
        .filter_map(|operation| {
            operation
                .anchor
                .as_ref()
                .map(|anchor| anchor.path().to_owned())
        })
        .collect::<Vec<_>>();
    let identities = match target.platform {
        Platform::GitHub => final_review_github::file_identity(&transport, &target, &state, &paths),
        Platform::AzureDevOps => {
            final_review_ado::file_identity(&mut transport, &target, &state, &paths)
        }
    }?;
    let mut plan = input.plan.to_vec();
    for operation in &mut plan {
        if let Some(path) = operation.anchor.as_ref().map(ResolvedAnchor::path)
            && let Some(identity) = identities.get(path)
        {
            operation.change_tracking_id = identity
                .as_u64()
                .and_then(|identity| (identity > 0).then_some(identity));
        }
    }
    final_review_transaction::preflight(input.target, &state, &plan)?;
    let mut effects = ProviderEffects {
        transport,
        target,
        state: state.clone(),
        review: None,
        approval: None,
        publish_closed: input.publish_closed,
    };
    let own_contributions =
        if input.resume_pending_publication || input.resume_discarded_publication {
            Some(final_review_transaction::reconcile_resumed_batches(
                journal,
                &mut effects,
                input.target,
                &state,
                &plan,
                input.summary_body,
                input.approve_merge,
                &publication_intent,
            )?)
        } else {
            None
        };

    let mut live = match effects.target.platform {
        Platform::GitHub => github_capture::collect(&mut effects.transport, &effects.target),
        Platform::AzureDevOps => ado_capture::collect(&mut effects.transport, &effects.target),
    }?;
    if let Some(contributions) = own_contributions {
        filter_recovered_github_contributions(&mut live, &contributions, input.baseline_threads)?;
    }
    if !active && input.publish_closed {
        // Closed PRs may move their target merge base without changing the
        // immutable reviewed source diff, matching the preflight authority rule.
        live["pullRequest"]["reviewedMergeBaseCommit"] = json!(input.merge_base_commit);
    }
    if capture_hash(&live)? != input.expected_evidence_hash {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Pull request evidence changed before publication",
        ));
    }
    let actual_identity: Identity =
        from_value(live.get("authenticatedIdentity").cloned().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Capture identity is missing",
            )
        })?)?;
    if !expected_identity.same_account(&actual_identity) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Authentication,
            "Publication account differs from the audited capture",
        ));
    }
    let state_identity = state
        .get("identity")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    if let Some(state_identity) = state_identity {
        if actual_identity
            .unique_name
            .as_deref()
            .is_none_or(|value| !state_identity.eq_ignore_ascii_case(value))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Authentication,
                "Publication identity changed during capture",
            ));
        }
    } else if effects.target.platform == Platform::GitHub {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub publication identity is missing",
        ));
    }

    if let Some(draft) = state
        .get("pendingReviewId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        if !input.discard_pending_review {
            if input.resume_pending_publication {
                // The retained draft belongs to the interrupted batch and is reconciled below.
            } else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "An existing draft requires explicit discard authorization",
                ));
            }
        } else if input.resume_pending_publication {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Pending publication recovery cannot discard its retained draft",
            ));
        } else {
            final_review_github::discard(
                &effects.transport,
                &effects.target,
                &json!({"reviewId": draft}),
            )?;
        }
    }
    let mut publication_state = state.clone();
    publication_state["reviewedSourceCommit"] = json!(input.source_commit);
    publication_state["reviewedMergeBaseCommit"] = json!(input.merge_base_commit);
    let result = final_review_transaction::execute(
        journal,
        result_path,
        &mut effects,
        input.target,
        &publication_state,
        &plan,
        input.summary_body,
        input.approve_merge,
        input.resume_discarded_publication,
        input.resume_pending_publication,
        &publication_intent,
        clock,
    )?;
    Ok(result)
}

/// Binds recovery to the exact authority and rendered publication intent.
#[expect(
    clippy::too_many_arguments,
    reason = "The digest deliberately names every independent publication-intent input"
)]
fn publication_intent_digest(
    target: &Value,
    reviewed_source_commit: &str,
    reviewed_merge_base_commit: &str,
    approve_merge: bool,
    summary_body: &str,
    identity: &Value,
    expected_evidence_hash: &str,
    plan: &[PublicationPlanItem],
) -> Result<String, AppError> {
    let operations = plan
        .iter()
        .map(|entry| {
            Ok(json!({
                "findingId": entry.finding_id,
                "operation": entry.operation.as_str(),
                "anchor": entry.anchor,
                "threadId": entry.thread_id,
                "body": entry.body,
                "requiresReopen": entry.requires_reopen,
                "wasDowngraded": entry.was_downgraded
            }))
        })
        .collect::<Result<Vec<_>, serde_json::Error>>()?;
    let canonical_target = json!({
        "platform": target["platform"],
        "organization": target["organization"],
        "project": target["project"],
        "repository": target["repository"],
        "pullRequestId": target["pullRequestId"],
        "collectionUrl": target["collectionUrl"]
    });
    let intent = json!({
        "target": canonical_target,
        "reviewedSourceCommit": reviewed_source_commit,
        "reviewedMergeBaseCommit": reviewed_merge_base_commit,
        "approveMerge": approve_merge,
        "summaryBody": summary_body,
        "auditedIdentity": identity,
        "expectedEvidenceHash": expected_evidence_hash,
        "maxCommentsPerReview": (target["platform"] == "gitHub")
            .then_some(final_review_transaction::MAX_GITHUB_COMMENTS_PER_REVIEW),
        "plan": operations
    });
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&intent)?)
    ))
}

/// Removes only provider-verified self-contributions from resumed capture evidence.
fn filter_recovered_github_contributions(
    live: &mut Value,
    contributions: &Value,
    baseline_threads: Option<&[Value]>,
) -> Result<(), AppError> {
    let ids = |name: &str| -> HashSet<&str> {
        contributions[name]
            .as_array()
            .expect("Self-contribution sets are constructed")
            .iter()
            .filter_map(Value::as_str)
            .collect()
    };
    let review_ids = ids("ownReviewIds");
    let new_thread_ids = ids("ownNewThreadIds");
    let comment_ids = ids("ownCommentIds");
    let reopened_thread_ids = ids("ownReopenedThreadIds");
    let baseline_threads = baseline_threads
        .map(|threads| {
            threads
                .iter()
                .filter_map(|thread| thread["id"].as_str().map(|thread_id| (thread_id, thread)))
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    let threads = live["threads"].as_array_mut().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub capture has no thread collection",
        )
    })?;
    let mut retained = Vec::with_capacity(threads.len());
    for mut thread in std::mem::take(threads) {
        let thread_id = thread["id"].as_str().unwrap_or_default();
        if thread["kind"] == "reviewSummary" && review_ids.contains(thread_id) {
            continue;
        }
        if new_thread_ids.contains(thread_id) {
            let own_only = thread["comments"].as_array().is_some_and(|comments| {
                comments.iter().all(|comment| {
                    comment["id"]
                        .as_str()
                        .is_some_and(|id| comment_ids.contains(id))
                })
            });
            let externally_changed = thread["resolution"] != "active"
                || thread["isOutdated"] == true
                || thread
                    .pointer("/properties/minimizedComments")
                    .and_then(Value::as_array)
                    .is_none_or(|comments| !comments.is_empty());
            if own_only && !externally_changed {
                continue;
            }
        }
        if reopened_thread_ids.contains(thread_id)
            && thread["resolution"] == "active"
            && thread["rawStatus"] == "unresolved"
            && thread.pointer("/properties/resolvedBy") == Some(&Value::Null)
            && let Some(baseline) = baseline_threads.get(thread_id)
            && baseline["resolution"] == "resolved"
            && baseline["rawStatus"] == "resolved"
            && baseline.pointer("/properties/resolvedBy").is_some()
        {
            let remaining_ids = thread["comments"]
                .as_array()
                .and_then(|comments| {
                    comments
                        .iter()
                        .map(|comment| comment["id"].as_str())
                        .collect::<Option<Vec<_>>>()
                })
                .map(|ids| {
                    let mut ids = ids
                        .into_iter()
                        .filter(|id| !comment_ids.contains(id))
                        .collect::<Vec<_>>();
                    ids.sort_unstable();
                    ids
                });
            let baseline_ids = baseline["comments"].as_array().and_then(|comments| {
                let mut ids = comments
                    .iter()
                    .map(|comment| comment["id"].as_str())
                    .collect::<Option<Vec<_>>>()?;
                ids.sort_unstable();
                Some(ids)
            });
            if baseline_ids
                .is_some_and(|ids| remaining_ids.is_some_and(|remaining| ids == remaining))
            {
                thread["rawStatus"] = baseline["rawStatus"].clone();
                thread["resolution"] = baseline["resolution"].clone();
                thread["properties"]["resolvedBy"] = baseline["properties"]["resolvedBy"].clone();
                if let Some(is_collapsed) = baseline.pointer("/properties/isCollapsed") {
                    thread["properties"]["isCollapsed"] = is_collapsed.clone();
                }
            }
        }
        let comments = thread["comments"].as_array_mut().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub capture thread has no comments",
            )
        })?;
        comments.retain(|comment| {
            comment["id"]
                .as_str()
                .is_none_or(|id| !comment_ids.contains(id))
        });
        if !comments.is_empty() {
            let updated = comments
                .iter()
                .flat_map(|comment| ["publishedUtc", "lastEditedUtc"].map(|key| &comment[key]))
                .filter_map(Value::as_str)
                .max()
                .map(|value| Value::String(value.to_owned()));
            if let Some(updated) = updated {
                thread["lastUpdatedUtc"] = updated;
            }
        }
        retained.push(thread);
    }
    *threads = retained;
    Ok(())
}

/// Holds provider state for the lifetime of one journaled review.
struct ProviderEffects<'a> {
    transport: Transport<'a>,
    target: Target,
    state: Value,
    review: Option<Value>,
    approval: Option<Value>,
    /// Closed pull requests remain valid only after explicit command authorization.
    publish_closed: bool,
}

impl Effects for ProviderEffects<'_> {
    fn start(&mut self) -> Result<Value, AppError> {
        let review = match self.target.platform {
            Platform::GitHub => {
                final_review_github::start(&self.transport, &self.target, &self.state)
            }

            Platform::AzureDevOps => {
                final_review_ado::start(&mut self.transport, &self.target, &self.state)
            }
        }?;
        self.review = Some(review.clone());
        Ok(review)
    }

    fn add(&mut self, operation: &PublicationPlanItem) -> Result<Value, AppError> {
        let review = self.review.as_mut().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Review has not started",
            )
        })?;
        match self.target.platform {
            Platform::GitHub => {
                final_review_github::add(&self.transport, &self.target, review, operation)
            }
            Platform::AzureDevOps => {
                final_review_ado::add(&mut self.transport, &self.target, review, operation)
            }
        }
    }

    fn verify_findings(&mut self) -> Result<Value, AppError> {
        let review = self.review.as_ref().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Review has not started",
            )
        })?;
        match self.target.platform {
            Platform::GitHub => {
                final_review_github::verify_findings(&self.transport, &self.target, review)
            }
            Platform::AzureDevOps => {
                final_review_ado::verify_findings(&mut self.transport, &self.target, review)
            }
        }
    }

    fn approve(&mut self) -> Result<Value, AppError> {
        match self.target.platform {
            Platform::AzureDevOps => {
                let receipt = final_review_ado::approve(&mut self.transport, &self.target)?;
                self.approval = Some(receipt.clone());
                Ok(receipt)
            }
            Platform::GitHub => Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "GitHub approval is part of review submission",
            )),
        }
    }

    fn complete(&mut self, summary: &str, approve: bool) -> Result<Value, AppError> {
        let review = self.review.as_mut().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Review has not started",
            )
        })?;
        match self.target.platform {
            Platform::GitHub => final_review_github::complete(
                &self.transport,
                &self.target,
                review,
                summary,
                approve,
            ),
            Platform::AzureDevOps => final_review_ado::complete(
                &mut self.transport,
                &self.target,
                review,
                summary,
                approve,
            ),
        }
    }

    fn verify(&mut self) -> Result<Value, AppError> {
        let review = self.review.as_ref().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Review has not started",
            )
        })?;
        match self.target.platform {
            Platform::GitHub => final_review_github::verify(&self.transport, &self.target, review),
            Platform::AzureDevOps => {
                let mut verification =
                    final_review_ado::verify(&mut self.transport, &self.target, review)?;
                if let Some(receipt) = &self.approval {
                    let approval = final_review_ado::verify_approval(
                        &mut self.transport,
                        &self.target,
                        receipt,
                    )?;
                    verification
                        .as_object_mut()
                        .ok_or_else(|| {
                            fail(
                                ss_ai_runtime::ErrorKind::Service,
                                "Invalid review verification",
                            )
                        })?
                        .insert("approval".to_owned(), approval);
                }
                Ok(verification)
            }
        }
    }

    fn reopen(
        &mut self,
        thread_id: &str,
        own_comment_id: Option<&str>,
        all_own_comment_ids: &HashSet<String>,
    ) -> Result<bool, AppError> {
        match self.target.platform {
            Platform::GitHub => final_review_github::reopen(
                &self.transport,
                &self.target,
                thread_id,
                own_comment_id,
                all_own_comment_ids,
            ),
            Platform::AzureDevOps => {
                final_review_ado::reopen(&mut self.transport, &self.target, thread_id)
                    .map(|()| true)
            }
        }
    }

    fn discard(&mut self) -> Result<(), AppError> {
        let review = self.review.as_ref().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Review has not started",
            )
        })?;
        match self.target.platform {
            Platform::GitHub => final_review_github::discard(&self.transport, &self.target, review),
            Platform::AzureDevOps => {
                final_review_ado::discard(&mut self.transport, &self.target, review)
            }
        }
    }

    fn resume_review(&mut self, review: Value) {
        self.review = Some(review);
    }

    fn review_state(&mut self) -> Result<Value, AppError> {
        let review = self.review.as_ref().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Review has not started",
            )
        })?;
        match self.target.platform {
            Platform::GitHub => final_review_github::review_state(
                &self.transport,
                &self.target,
                &self.state,
                review,
            ),
            Platform::AzureDevOps => Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Azure DevOps does not use pending-review recovery",
            )),
        }
    }

    fn revalidate_authority(&mut self) -> Result<(), AppError> {
        if self.target.platform != Platform::GitHub {
            return Ok(());
        }
        let current = final_review_github::state(&mut self.transport, &self.target)?;
        let active = current["isActive"].as_bool().ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Publication state has no active status",
            )
        })?;
        let source_matches = current["sourceCommit"]
            .as_str()
            .zip(self.state["sourceCommit"].as_str())
            .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected));
        let merge_matches = !active
            || current["mergeBaseCommit"]
                .as_str()
                .zip(self.state["mergeBaseCommit"].as_str())
                .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected));
        let identity_matches = current["identity"]
            .as_str()
            .zip(self.state["identity"].as_str())
            .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected));
        if (!active && !self.publish_closed)
            || !source_matches
            || !merge_matches
            || !identity_matches
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Publication authority changed during the review",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::filter_recovered_github_contributions;
    use crate::{FinalReviewInput, PublicationPlanItem, ResolvedAnchor};
    use serde_json::{Value, json};

    #[test]
    fn final_review_input_debug_formats() {
        let target = json!({"platform": "gitHub"});
        let identity = json!({"id": "reviewer"});
        let plan = [PublicationPlanItem::new_thread(
            "finding",
            "finding",
            ResolvedAnchor::file("src/file", false, None),
        )];
        let input = FinalReviewInput {
            target: &target,
            plan: &plan,
            summary_body: "summary",
            expected_evidence_hash: "hash",
            baseline_threads: None,
            expected_identity: &identity,
            source_commit: "source",
            merge_base_commit: "base",
            discard_pending_review: false,
            resume_discarded_publication: false,
            resume_pending_publication: false,
            publish_closed: true,
            approve_merge: false,
            tenant: None,
        };
        _ = format!("{input:?}");
    }

    #[test]
    fn recovery_filter_preserves_external_thread_changes() {
        let mut capture = json!({"threads":[
            {"id":"review","kind":"reviewSummary","comments":[{"id":"review"}]},
            {"id":"new-clean","kind":"text","resolution":"active","isOutdated":false,
                "properties":{"minimizedComments":[]},"comments":[{"id":"new-comment"}],
                "lastUpdatedUtc":"2026-01-02T00:00:00Z"},
            {"id":"new-external","kind":"text","resolution":"active","isOutdated":false,
                "properties":{"minimizedComments":[]},"comments":[
                    {"id":"own-comment"},{"id":"external-comment"}]},
            {"id":"existing","kind":"text","resolution":"resolved","isOutdated":true,
                "properties":{"minimizedComments":[{"id":"external-comment"}]},
                "comments":[
                    {"id":"opening","publishedUtc":"2026-01-01T00:00:00Z","lastEditedUtc":null},
                    {"id":"reply","publishedUtc":"2026-01-03T00:00:00Z","lastEditedUtc":null}
                ],"lastUpdatedUtc":"2026-01-03T00:00:00Z"}
        ]});
        filter_recovered_github_contributions(
            &mut capture,
            &json!({
                "ownReviewIds":["review"],
                "ownNewThreadIds":["new-clean","new-external"],
                "ownCommentIds":["new-comment","own-comment","reply"],
                "ownReopenedThreadIds":[]
            }),
            None,
        )
        .unwrap();
        let threads = capture["threads"].as_array().unwrap();
        assert_eq!(
            threads
                .iter()
                .map(|thread| thread["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["new-external", "existing"]
        );
        assert_eq!(threads[1]["comments"].as_array().unwrap().len(), 1);
        assert_eq!(threads[1]["lastUpdatedUtc"], "2026-01-01T00:00:00Z");
        assert_eq!(threads[1]["resolution"], "resolved");
        assert!(
            !threads[1]["properties"]["minimizedComments"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn recovery_filter_restores_a_proven_self_reopen_with_reordered_comments() {
        let baseline = json!({"threads":[{
            "id":"existing","kind":"text","rawStatus":"resolved","resolution":"resolved",
            "isOutdated":false,
            "properties":{"isCollapsed":true,"resolvedBy":{"id":"resolver"}},
            "comments":[
                {"id":"opening","publishedUtc":"2026-01-01T00:00:00Z","lastEditedUtc":null},
                {"id":"existing-reply","publishedUtc":"2026-01-02T00:00:00Z","lastEditedUtc":null}
            ],
            "lastUpdatedUtc":"2026-01-02T00:00:00Z"
        }]});
        let mut live = json!({"threads":[{
            "id":"existing","kind":"text","rawStatus":"unresolved","resolution":"active",
            "isOutdated":false,"properties":{"isCollapsed":false,"resolvedBy":null},
            "comments":[
                {"id":"existing-reply","publishedUtc":"2026-01-02T00:00:00Z","lastEditedUtc":null},
                {"id":"own-reply","publishedUtc":"2026-01-03T00:00:00Z","lastEditedUtc":null},
                {"id":"opening","publishedUtc":"2026-01-01T00:00:00Z","lastEditedUtc":null}
            ],
            "lastUpdatedUtc":"2026-01-03T00:00:00Z"
        }]});

        filter_recovered_github_contributions(
            &mut live,
            &json!({
                "ownReviewIds":[],
                "ownNewThreadIds":[],
                "ownCommentIds":["own-reply"],
                "ownReopenedThreadIds":["existing"]
            }),
            baseline["threads"].as_array().map(Vec::as_slice),
        )
        .unwrap();

        assert_eq!(live["threads"][0]["rawStatus"], "resolved");
        assert_eq!(live["threads"][0]["resolution"], "resolved");
        assert_eq!(
            live["threads"][0]["properties"]["resolvedBy"],
            baseline["threads"][0]["properties"]["resolvedBy"]
        );
        assert_eq!(live["threads"][0]["properties"]["isCollapsed"], true);
        assert_eq!(
            live["threads"][0]["comments"]
                .as_array()
                .unwrap()
                .iter()
                .map(|comment| comment["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["existing-reply", "opening"]
        );
    }

    #[test]
    fn recovery_filter_does_not_mask_an_external_reopen_not_performed_by_publisher() {
        let baseline = json!({"threads":[{
            "id":"existing","kind":"text","rawStatus":"resolved","resolution":"resolved",
            "isOutdated":false,"properties":{"resolvedBy":{"id":"resolver"}},
            "comments":[{"id":"opening","publishedUtc":"2026-01-01T00:00:00Z",
                "lastEditedUtc":null}],
            "lastUpdatedUtc":"2026-01-01T00:00:00Z"
        }]});
        let mut live = json!({"threads":[{
            "id":"existing","kind":"text","rawStatus":"unresolved","resolution":"active",
            "isOutdated":false,"properties":{"resolvedBy":null},
            "comments":[
                {"id":"opening","publishedUtc":"2026-01-01T00:00:00Z","lastEditedUtc":null},
                {"id":"own-reply","publishedUtc":"2026-01-02T00:00:00Z","lastEditedUtc":null}
            ],
            "lastUpdatedUtc":"2026-01-02T00:00:00Z"
        }]});

        filter_recovered_github_contributions(
            &mut live,
            &json!({
                "ownReviewIds":[],
                "ownNewThreadIds":[],
                "ownCommentIds":["own-reply"],
                "ownReopenedThreadIds":[]
            }),
            baseline["threads"].as_array().map(Vec::as_slice),
        )
        .unwrap();

        assert_eq!(live["threads"][0]["rawStatus"], "unresolved");
        assert_eq!(live["threads"][0]["resolution"], "active");
        assert!(live["threads"][0]["properties"]["resolvedBy"].is_null());
    }

    #[test]
    fn recovery_filter_preserves_external_changes_after_a_reopen() {
        let baseline = json!({"threads":[{
            "id":"existing","kind":"text","rawStatus":"resolved","resolution":"resolved",
            "isOutdated":false,"properties":{"resolvedBy":{"id":"original"}},
            "comments":[{"id":"opening","publishedUtc":"2026-01-01T00:00:00Z",
                "lastEditedUtc":null}],
            "lastUpdatedUtc":"2026-01-01T00:00:00Z"
        }]});
        let cases = [
            json!([{
                "id":"opening","publishedUtc":"2026-01-01T00:00:00Z","lastEditedUtc":null
            }, {
                "id":"own-reply","publishedUtc":"2026-01-02T00:00:00Z","lastEditedUtc":null
            }, {
                "id":"external-reply","publishedUtc":"2026-01-03T00:00:00Z","lastEditedUtc":null
            }]),
            json!([{
                "id":"opening","publishedUtc":"2026-01-01T00:00:00Z","lastEditedUtc":null
            }, {
                "id":"own-reply","publishedUtc":"2026-01-02T00:00:00Z","lastEditedUtc":null
            }]),
        ];
        for (index, comments) in cases.into_iter().enumerate() {
            let external_comment = index == 0;
            let mut live = json!({"threads":[{
                "id":"existing","kind":"text",
                "rawStatus":if external_comment {"unresolved"} else {"resolved"},
                "resolution":if external_comment {"active"} else {"resolved"},
                "isOutdated":false,
                "properties":{"resolvedBy":if external_comment {Value::Null}
                    else {json!({"id":"external"})}},
                "comments":comments,
                "lastUpdatedUtc":"2026-01-03T00:00:00Z"
            }]});

            filter_recovered_github_contributions(
                &mut live,
                &json!({
                    "ownReviewIds":[],
                    "ownNewThreadIds":[],
                    "ownCommentIds":["own-reply"],
                    "ownReopenedThreadIds":["existing"]
                }),
                baseline["threads"].as_array().map(Vec::as_slice),
            )
            .unwrap();

            assert_ne!(live, baseline);
            assert_eq!(
                live["threads"][0]["comments"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|comment| comment["id"] == "external-reply"),
                external_comment
            );
        }
    }
}
