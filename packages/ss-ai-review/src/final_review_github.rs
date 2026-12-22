//! GitHub effects for publishing one final review through an injected transport.

use std::collections::{HashMap, HashSet};

use ohno::AppError;
use serde_json::{Value, json};

use crate::error::fail;
use crate::identity::Identity;
use crate::json::{array, boolean, field, nullable_field, text};
use crate::target::{Platform, Target, escape};
use crate::transport::{Transport, diagnostic};
use crate::{AnchorSide, PublicationOperation, PublicationPlanItem, ResolvedAnchor};

// Use GitHub's maximum unnested connection page size.
const PAGE_SIZE: u32 = 100;
// Nested thread/comment pages multiply their node count; match capture's bound.
const THREAD_PAGE_SIZE: u32 = 50;
/// GitHub accepts at most this many node identifiers per verification request.
const THREAD_BATCH_SIZE: usize = 50;
// This arbitrarily generous cap bounds work if a provider never terminates.
const MAX_PAGES: usize = 1000;
// GitHub permits one pending review per account; this arbitrary small page
// leaves room for unexpected extra records without fetching a full page.
const PENDING_PAGE_SIZE: u32 = 10;

const PENDING: &str = "query($owner:String!,$repo:String!,$num:Int!,$login:String!,$size:Int!){
 repository(owner:$owner,name:$repo){pullRequest(number:$num){
 reviews(first:$size,states:[PENDING],author:$login){nodes{id state}}}}}";
const PENDING_RECONCILE: &str =
    "query($owner:String!,$repo:String!,$num:Int!,$login:String!,$size:Int!){
 repository(owner:$owner,name:$repo){pullRequest(number:$num){
 reviews(first:$size,states:[PENDING],author:$login){nodes{id state body
 pullRequest{id number} author{login} commit{oid} comments(first:1){totalCount}}}}}}";
const START: &str = "mutation($pullRequestId:ID!,$commitOid:GitObjectID!){
 addPullRequestReview(input:{pullRequestId:$pullRequestId,commitOID:$commitOid}){
 pullRequestReview{id state}}}";
const LINE: &str = "mutation($reviewId:ID!,$path:String!,$line:Int!,$side:DiffSide!,$body:String!){
 addPullRequestReviewThread(input:{pullRequestReviewId:$reviewId,path:$path,line:$line,side:$side,subjectType:LINE,body:$body}){
 thread{id comments(first:1){nodes{id databaseId}}}}}";
const RANGE: &str = "mutation($reviewId:ID!,$path:String!,$startLine:Int!,$line:Int!,$side:DiffSide!,$body:String!){
 addPullRequestReviewThread(input:{pullRequestReviewId:$reviewId,path:$path,startLine:$startLine,line:$line,startSide:$side,side:$side,subjectType:LINE,body:$body}){
 thread{id comments(first:1){nodes{id databaseId}}}}}";
const FILE: &str = "mutation($reviewId:ID!,$path:String!,$body:String!){
 addPullRequestReviewThread(input:{pullRequestReviewId:$reviewId,path:$path,subjectType:FILE,body:$body}){
 thread{id comments(first:1){nodes{id databaseId}}}}}";
const REPLY: &str = "mutation($reviewId:ID!,$threadId:ID!,$body:String!){
 addPullRequestReviewThreadReply(input:{pullRequestReviewId:$reviewId,pullRequestReviewThreadId:$threadId,body:$body}){
 comment{id databaseId}}}";
const SUBMIT: &str = "mutation($reviewId:ID!,$body:String!,$event:PullRequestReviewEvent!){
 submitPullRequestReview(input:{pullRequestReviewId:$reviewId,event:$event,body:$body}){
 pullRequestReview{id state url body}}}";
const DELETE: &str = "mutation($reviewId:ID!){
 deletePullRequestReview(input:{pullRequestReviewId:$reviewId}){pullRequestReview{id}}}";
const UNRESOLVE: &str = "mutation($threadId:ID!){
 unresolveReviewThread(input:{threadId:$threadId}){thread{id isResolved}}}";
const THREAD_STATE: &str = "query($threadId:ID!,$cur:String,$size:Int!){
 node(id:$threadId){... on PullRequestReviewThread{id isResolved
 comments(last:$size,before:$cur){pageInfo{hasPreviousPage startCursor} nodes{id}}}}}";
const VERIFY: &str = "query($reviewId:ID!,$cur:String,$size:Int!){
 node(id:$reviewId){... on PullRequestReview{
 id state url body
 pullRequest{id number} author{login} commit{oid}
 comments(first:$size,after:$cur){pageInfo{hasNextPage endCursor}
 nodes{id databaseId state path line startLine subjectType body}}}}}";
const THREAD_COMMENTS: &str = "query($threadId:ID!,$cur:String,$size:Int!){
 node(id:$threadId){... on PullRequestReviewThread{id diffSide subjectType
 comments(first:$size,after:$cur){pageInfo{hasNextPage endCursor} nodes{id}}}}}";
const THREAD_NODES: &str = "query($threadIds:[ID!]!,$size:Int!){
 nodes(ids:$threadIds){... on PullRequestReviewThread{id diffSide subjectType
 comments(first:$size){pageInfo{hasNextPage endCursor} nodes{id}}}}}";
const REVIEW_STATE: &str = "query($reviewId:ID!){
 node(id:$reviewId){... on PullRequestReview{id state url body
 pullRequest{id number} author{login} commit{oid}}}}";
const REVIEW_THREADS: &str = "query($owner:String!,$repo:String!,$num:Int!,$cur:String,$size:Int!){
 repository(owner:$owner,name:$repo){pullRequest(number:$num){
 reviewThreads(first:$size,after:$cur){pageInfo{hasNextPage endCursor}
 nodes{id path line startLine diffSide startDiffSide subjectType
 comments(first:100){nodes{id}}}}}}}";

/// Associates a review comment with the provider's thread anchor.
struct ThreadEvidence {
    id: String,
    side: String,
    subject_type: String,
}

/// Describes whether an interrupted review start can be adopted.
pub(crate) enum StartReconciliation {
    /// No authenticated pending review exists.
    Absent,
    /// One exactly bound empty draft can become the transaction's review.
    PresentEmpty { review_id: String },
    /// Existing provider evidence cannot be adopted safely.
    Conflict(String),
}

/// Describes whether an interrupted finding write exists in the live draft.
pub(crate) enum FindingReconciliation {
    /// The requested extra finding does not exist.
    Absent,
    /// One exact extra comment and thread match the interrupted operation.
    Present {
        thread_id: String,
        comment_id: String,
    },
    /// Existing provider evidence cannot be interpreted as the requested write.
    Conflict(String),
}

/// Rejects routing across providers or repository-wide targets.
fn check(transport: &Transport<'_>, target: &Target) -> Result<(), AppError> {
    if transport.platform != Platform::GitHub
        || target.platform != Platform::GitHub
        || target.pull_request_id == 0
        || target.organization.trim().is_empty()
        || target.repository.trim().is_empty()
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "A GitHub pull request target is required",
        ));
    }
    Ok(())
}

/// Requires an identifier before a request or receipt can identify an effect.
fn required<'a>(
    value: &'a Value,
    name: &str,
    kind: ss_ai_runtime::ErrorKind,
) -> Result<&'a str, AppError> {
    value
        .get(name)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| fail(kind, format!("Missing or invalid {name}")))
}

/// Requires the queried GraphQL node rather than treating absence as no data.
fn node<'a>(value: &'a Value, path: &str) -> Result<&'a Value, AppError> {
    value
        .pointer(path)
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                format!("Missing GitHub node {path}"),
            )
        })
}

/// Requires a returned write receipt, including for mutations with no result value.
fn receipt<'a>(response: &'a Value, path: &str, id: &str) -> Result<&'a Value, AppError> {
    let value = response
        .pointer(path)
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                format!(
                    "GitHub mutation returned no receipt: {}",
                    diagnostic(&response.to_string())
                ),
            )
        })?;
    required(value, id, ss_ai_runtime::ErrorKind::AmbiguousWrite).map_err(|_error| {
        fail(
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            format!(
                "GitHub mutation receipt is missing {id}: {}",
                diagnostic(&response.to_string())
            ),
        )
    })?;
    Ok(value)
}

/// Reports live PR state, the authenticated login, and that account's draft.
pub(crate) fn state(transport: &mut Transport<'_>, target: &Target) -> Result<Value, AppError> {
    check(transport, target)?;
    let pr = transport.request(&target.pr_api(), "GET", None)?;
    let identity =
        Identity::from_account(Platform::GitHub, &transport.request("user", "GET", None)?)?;
    let login = identity.unique_name.ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::Authentication,
            "GitHub did not report the authenticated login",
        )
    })?;
    let response = transport.graphql(
        PENDING,
        &json!({"owner":target.organization,"repo":target.repository,
        "num":target.pull_request_id,"login":login,"size":PENDING_PAGE_SIZE}),
    )?;
    let reviews = node(&response, "/data/repository/pullRequest/reviews")?;
    let pending = array(field(reviews, "nodes")?)?
        .first()
        .map(|review| required(review, "id", ss_ai_runtime::ErrorKind::Service))
        .transpose()?;
    let status = text(field(&pr, "state")?)?;
    let head = field(&pr, "head")?;
    let source = text(field(head, "sha")?)?;
    let base = field(&pr, "base")?;
    let base_sha = text(field(base, "sha")?)?;
    let merge_base = merge_base(transport, target, base, head, base_sha, source)?;
    Ok(
        json!({"platform":"gitHub","pullRequestNodeId":required(&pr,"node_id",ss_ai_runtime::ErrorKind::Service)?,
        "url":text(field(&pr,"html_url")?)?,"status":status,
        "isActive":status == "open" && !boolean(field(&pr,"merged")?)?,
        "isDraft":boolean(field(&pr,"draft")?)?,"sourceCommit":source,
        "mergeBaseCommit":merge_base.unwrap_or_default(),"identity":login,"pendingReviewId":pending}),
    )
}

/// Reconciles an uncertain start by reading the authenticated pending draft.
pub(crate) fn find_pending_review(
    transport: &Transport<'_>,
    target: &Target,
    state: &Value,
) -> Result<StartReconciliation, AppError> {
    check(transport, target)?;
    if !state.get("pendingReviewId").is_some_and(Value::is_null) {
        return Ok(StartReconciliation::Conflict(
            "Publication state already contained a pending review".to_owned(),
        ));
    }
    let login = required(state, "identity", ss_ai_runtime::ErrorKind::InvalidState)?;
    let response = transport.graphql(
        PENDING_RECONCILE,
        &json!({"owner":target.organization,"repo":target.repository,
            "num":target.pull_request_id,"login":login,"size":PENDING_PAGE_SIZE}),
    )?;
    let reviews = node(&response, "/data/repository/pullRequest/reviews")?;
    let reviews = array(field(reviews, "nodes")?)?;
    match reviews {
        [] => Ok(StartReconciliation::Absent),
        [review] => {
            let review_id = required(review, "id", ss_ai_runtime::ErrorKind::Service)?.to_owned();
            if verify_review_binding(review, &review_id, target, state).is_err() {
                return Ok(StartReconciliation::Conflict(
                    "Pending review binding differs from publication authority".to_owned(),
                ));
            }
            if text(field(review, "state")?)? != "PENDING" {
                return Ok(StartReconciliation::Conflict(
                    "Pending review has an unexpected state".to_owned(),
                ));
            }
            let body = text(field(review, "body")?)?;
            if !body.is_empty() {
                return Ok(StartReconciliation::Conflict(
                    "Pending review already contains body text".to_owned(),
                ));
            }
            let comment_count = field(field(review, "comments")?, "totalCount")?
                .as_u64()
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "GitHub omitted the pending review comment count",
                    )
                })?;
            if comment_count == 0 {
                Ok(StartReconciliation::PresentEmpty { review_id })
            } else {
                Ok(StartReconciliation::Conflict(
                    "Pending review already contains comments".to_owned(),
                ))
            }
        }
        _ => Ok(StartReconciliation::Conflict(
            "GitHub returned multiple authenticated pending reviews".to_owned(),
        )),
    }
}

/// Reconciles one uncertain finding against a verified pending draft.
pub(crate) fn reconcile_draft_finding(
    transport: &Transport<'_>,
    target: &Target,
    review: &Value,
    prior_comment_ids: &HashSet<String>,
    operation: &PublicationPlanItem,
) -> Result<FindingReconciliation, AppError> {
    check(transport, target)?;
    let review_id = required(review, "reviewId", ss_ai_runtime::ErrorKind::InvalidInput)?;
    let (review_node, comments) = draft_comments(transport, review_id)?;
    if let Err(error) = verify_review_binding(&review_node, review_id, target, review) {
        return Ok(FindingReconciliation::Conflict(format!(
            "GitHub pending review binding is not recoverable: {error}"
        )));
    }
    if text(field(&review_node, "state")?)? != "PENDING" {
        return Ok(FindingReconciliation::Conflict(
            "Review is no longer pending".to_owned(),
        ));
    }
    let live_ids = comments
        .iter()
        .map(|comment| {
            required(comment, "id", ss_ai_runtime::ErrorKind::Service).map(str::to_owned)
        })
        .collect::<Result<HashSet<_>, _>>()?;
    if !prior_comment_ids.is_subset(&live_ids) {
        return Ok(FindingReconciliation::Conflict(
            "A previously verified comment is missing from the draft".to_owned(),
        ));
    }
    let extras = comments
        .iter()
        .filter(|comment| {
            comment
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| !prior_comment_ids.contains(id))
        })
        .collect::<Vec<_>>();
    match extras.as_slice() {
        [] => Ok(FindingReconciliation::Absent),
        [extra] => reconcile_extra_finding(transport, target, extra, operation),
        _ => Ok(FindingReconciliation::Conflict(
            "Draft contains multiple comments beyond the verified prefix".to_owned(),
        )),
    }
}

/// Reads every comment in one pending review while preserving its binding node.
fn draft_comments(
    transport: &Transport<'_>,
    review_id: &str,
) -> Result<(Value, Vec<Value>), AppError> {
    let mut cursor: Option<String> = None;
    let mut seen = HashSet::new();
    let mut comments = Vec::new();
    let mut review = None;
    for _ in 0..MAX_PAGES {
        let response = transport.graphql(
            VERIFY,
            &json!({"reviewId":review_id,"cur":cursor,"size":PAGE_SIZE}),
        )?;
        let node = node(&response, "/data/node")?;
        if required(node, "id", ss_ai_runtime::ErrorKind::Service)? != review_id {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub returned a different review during reconciliation",
            ));
        }
        if review.is_none() {
            review = Some(node.clone());
        }
        let connection = field(node, "comments")?;
        comments.extend(array(field(connection, "nodes")?)?.iter().cloned());
        let page = field(connection, "pageInfo")?;
        if !boolean(field(page, "hasNextPage")?)? {
            return Ok((
                review.ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "GitHub omitted the reconciled review",
                    )
                })?,
                comments,
            ));
        }
        let next = required(page, "endCursor", ss_ai_runtime::ErrorKind::Service)?.to_owned();
        if !seen.insert(next.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub repeated a reconciliation pagination cursor",
            ));
        }
        cursor = Some(next);
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::Service,
        "GitHub review reconciliation exceeded the page limit",
    ))
}

/// Matches one extra comment to the exact operation shape that attempted it.
fn reconcile_extra_finding(
    transport: &Transport<'_>,
    target: &Target,
    comment: &Value,
    operation: &PublicationPlanItem,
) -> Result<FindingReconciliation, AppError> {
    let comment_id = required(comment, "id", ss_ai_runtime::ErrorKind::Service)?.to_owned();
    if text(field(comment, "body")?)? != operation.body {
        return Ok(FindingReconciliation::Conflict(
            "Extra draft comment body differs from the operation".to_owned(),
        ));
    }
    match operation.operation {
        PublicationOperation::Reply => {
            let Some(thread_id) = operation.thread_id.as_deref() else {
                return Ok(FindingReconciliation::Conflict(
                    "Reply operation has no thread identifier".to_owned(),
                ));
            };
            let comments = connection(
                transport,
                THREAD_COMMENTS,
                json!({"threadId":thread_id,"size":THREAD_PAGE_SIZE}),
                "/data/node/comments",
                None,
                Some(thread_id),
            )?;
            if comments
                .iter()
                .filter_map(|comment| comment.get("id").and_then(Value::as_str))
                .any(|id| id == comment_id)
            {
                Ok(FindingReconciliation::Present {
                    thread_id: thread_id.to_owned(),
                    comment_id,
                })
            } else {
                Ok(FindingReconciliation::Conflict(
                    "Reply comment is not present in its requested thread".to_owned(),
                ))
            }
        }
        PublicationOperation::NewFileThread | PublicationOperation::NewLineThread => {
            let Some(anchor) = operation.anchor.as_ref() else {
                return Ok(FindingReconciliation::Conflict(
                    "New thread operation has no anchor".to_owned(),
                ));
            };
            let subject_type = text(field(comment, "subjectType")?)?;
            let expected_subject = match operation.operation {
                PublicationOperation::NewFileThread => "FILE",
                PublicationOperation::NewLineThread => "LINE",
                _ => unreachable!(),
            };
            if subject_type != expected_subject || text(field(comment, "path")?)? != anchor.path() {
                return Ok(FindingReconciliation::Conflict(
                    "Extra draft comment does not match the requested anchor".to_owned(),
                ));
            }
            let expected_side = match anchor {
                ResolvedAnchor::Line {
                    side: AnchorSide::Left,
                    ..
                } => Some("LEFT"),
                ResolvedAnchor::Line { .. } => Some("RIGHT"),
                _ => None,
            };
            let expected_line = match anchor {
                ResolvedAnchor::Line { end_line, .. } => Some(u64::from(end_line.get())),
                _ => None,
            };
            let expected_start = match anchor {
                ResolvedAnchor::Line {
                    start_line,
                    end_line,
                    ..
                } if start_line < end_line => Some(u64::from(start_line.get())),
                _ => None,
            };
            if operation.operation == PublicationOperation::NewFileThread
                && (!nullable_field(comment, "line")?.is_null()
                    || !nullable_field(comment, "startLine")?.is_null())
            {
                return Ok(FindingReconciliation::Conflict(
                    "File comment unexpectedly carries a line anchor".to_owned(),
                ));
            }
            if operation.operation == PublicationOperation::NewLineThread
                && (nullable_field(comment, "line")?.as_u64() != expected_line
                    || nullable_field(comment, "startLine")?.as_u64() != expected_start)
            {
                return Ok(FindingReconciliation::Conflict(
                    "Line comment coordinates differ from the operation".to_owned(),
                ));
            }
            for thread in review_threads_for_reconciliation(transport, target)? {
                let contains_comment = thread
                    .pointer("/comments/nodes")
                    .and_then(Value::as_array)
                    .is_some_and(|comments| {
                        comments.iter().any(|candidate| {
                            candidate.get("id").and_then(Value::as_str) == Some(&comment_id)
                        })
                    });
                if !contains_comment {
                    continue;
                }
                if text(field(&thread, "subjectType")?)? != expected_subject
                    || text(field(&thread, "path")?)? != anchor.path()
                    || thread.get("line").and_then(Value::as_u64) != expected_line
                    || thread.get("startLine").and_then(Value::as_u64) != expected_start
                    || expected_side.is_some_and(|side| {
                        thread.get("diffSide").and_then(Value::as_str) != Some(side)
                    })
                    || expected_start.is_some_and(|_| {
                        thread.get("startDiffSide").and_then(Value::as_str) != expected_side
                    })
                {
                    return Ok(FindingReconciliation::Conflict(
                        "Pending thread anchor differs from the operation".to_owned(),
                    ));
                }
                return Ok(FindingReconciliation::Present {
                    thread_id: required(&thread, "id", ss_ai_runtime::ErrorKind::Service)?
                        .to_owned(),
                    comment_id,
                });
            }
            Ok(FindingReconciliation::Conflict(
                "Extra comment has no locatable pending review thread".to_owned(),
            ))
        }
        _ => Ok(FindingReconciliation::Conflict(
            "Operation cannot be reconciled as a draft finding".to_owned(),
        )),
    }
}

/// Reads every pull-request review thread to locate one extra pending comment.
fn review_threads_for_reconciliation(
    transport: &Transport<'_>,
    target: &Target,
) -> Result<Vec<Value>, AppError> {
    let mut cursor: Option<String> = None;
    let mut seen = HashSet::new();
    let mut threads = Vec::new();
    for _ in 0..MAX_PAGES {
        let response = transport.graphql(
            REVIEW_THREADS,
            &json!({"owner":target.organization,"repo":target.repository,
                "num":target.pull_request_id,"cur":cursor,"size":PAGE_SIZE}),
        )?;
        let connection = node(&response, "/data/repository/pullRequest/reviewThreads")?;
        threads.extend(array(field(connection, "nodes")?)?.iter().cloned());
        let page = field(connection, "pageInfo")?;
        if !boolean(field(page, "hasNextPage")?)? {
            return Ok(threads);
        }
        let next = required(page, "endCursor", ss_ai_runtime::ErrorKind::Service)?.to_owned();
        if !seen.insert(next.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub repeated a review-thread pagination cursor",
            ));
        }
        cursor = Some(next);
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::Service,
        "GitHub review-thread pagination exceeded the page limit",
    ))
}

/// Compares fork-qualified commits first, falling back only on an explicit 404.
fn merge_base(
    transport: &Transport<'_>,
    target: &Target,
    base: &Value,
    head: &Value,
    base_sha: &str,
    head_sha: &str,
) -> Result<Option<String>, AppError> {
    if base_sha.is_empty() || head_sha.is_empty() {
        return Ok(None);
    }
    let prefix = format!("{}/compare/", target.repository_api());
    let base_repo = field(base, "repo")?;
    let head_repo = nullable_field(head, "repo")?;
    let mut specs = Vec::new();
    if !head_repo.is_null()
        && !text(field(head_repo, "full_name")?)?
            .eq_ignore_ascii_case(text(field(base_repo, "full_name")?)?)
    {
        let owner = text(field(field(head_repo, "owner")?, "login")?)?;
        if !owner.is_empty() {
            specs.push(format!(
                "{}...{}:{}",
                escape(base_sha),
                escape(owner),
                escape(head_sha)
            ));
        }
    }
    specs.push(format!("{}...{}", escape(base_sha), escape(head_sha)));
    for spec in specs {
        if let Some(value) = transport.github_get_if_found(&format!("{prefix}{spec}"))? {
            return Ok(Some(
                text(field(field(&value, "merge_base_commit")?, "sha")?)?.to_owned(),
            ));
        }
    }
    Ok(None)
}

/// GitHub addresses files directly by path, without separate identifiers.
pub(crate) fn file_identity(
    transport: &Transport<'_>,
    target: &Target,
    _state: &Value,
    _paths: &[String],
) -> Result<Value, AppError> {
    check(transport, target)?;
    Ok(json!({}))
}

/// Creates a draft pinned to the reviewed source commit.
pub(crate) fn start(
    transport: &Transport<'_>,
    target: &Target,
    state: &Value,
) -> Result<Value, AppError> {
    check(transport, target)?;
    transport.pace_github_mutation()?;
    let response = transport.graphql_mutation_transaction_managed(
        START,
        &json!({"pullRequestId":required(state,"pullRequestNodeId",ss_ai_runtime::ErrorKind::InvalidInput)?,
        "commitOid":required(state,"sourceCommit",ss_ai_runtime::ErrorKind::InvalidInput)?}),
        "addPullRequestReview",
    )?;
    let review = receipt(
        &response,
        "/data/addPullRequestReview/pullRequestReview",
        "id",
    )?;
    let status = required(review, "state", ss_ai_runtime::ErrorKind::AmbiguousWrite)?;
    Ok(
        json!({"reviewId":review["id"],"state":status,"published":[],
        "pullRequestNodeId":required(state,"pullRequestNodeId",ss_ai_runtime::ErrorKind::InvalidInput)?,
        "identity":required(state,"identity",ss_ai_runtime::ErrorKind::InvalidInput)?,
        "sourceCommit":required(state,"sourceCommit",ss_ai_runtime::ErrorKind::InvalidInput)?}),
    )
}

/// Adds a line, file, or reply finding to the same draft.
pub(crate) fn add(
    transport: &Transport<'_>,
    target: &Target,
    review: &mut Value,
    operation: &PublicationPlanItem,
) -> Result<Value, AppError> {
    check(transport, target)?;
    let review_id = required(review, "reviewId", ss_ai_runtime::ErrorKind::InvalidInput)?;
    if !review.get("published").is_some_and(Value::is_array) {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Review has no publication receipts",
        ));
    }
    let body = &operation.body;
    let (query, variables, reply, mutation_field) = match operation.operation {
        PublicationOperation::Reply => {
            let thread = operation.thread_id.as_deref().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Reply requires a thread identifier",
                )
            })?;
            (
                REPLY,
                json!({"reviewId":review_id,"threadId":thread,"body":body}),
                Some(thread),
                "addPullRequestReviewThreadReply",
            )
        }
        PublicationOperation::NewFileThread => {
            let anchor = operation.anchor.as_ref().ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "File operation requires an anchor",
                )
            })?;
            (
                FILE,
                json!({"reviewId":review_id,"path":anchor.path(),"body":body}),
                None,
                "addPullRequestReviewThread",
            )
        }
        PublicationOperation::NewLineThread => {
            let Some(ResolvedAnchor::Line {
                path,
                start_line,
                end_line,
                side,
                ..
            }) = operation.anchor.as_ref()
            else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidInput,
                    "Line operation requires a line anchor",
                ));
            };
            let line = u64::from(end_line.get());
            let start = u64::from(start_line.get());
            let side = match side {
                AnchorSide::Left => "LEFT",
                _ => "RIGHT",
            };
            let mut vars = json!({"reviewId":review_id,"path":path,
                "line":line,"side":side,"body":body});
            let query = if start > 0 && start < line {
                vars.as_object_mut()
                    .ok_or_else(|| {
                        fail(
                            ss_ai_runtime::ErrorKind::InvalidInput,
                            "Invalid line variables",
                        )
                    })?
                    .insert("startLine".to_owned(), json!(start));
                RANGE
            } else {
                LINE
            };
            (query, vars, None, "addPullRequestReviewThread")
        }
        _ => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidInput,
                "Unknown GitHub publication operation",
            ));
        }
    };
    transport.pace_github_mutation()?;
    let response =
        transport.graphql_mutation_transaction_managed(query, &variables, mutation_field)?;
    let written = if let Some(thread) = reply {
        let comment = receipt(
            &response,
            "/data/addPullRequestReviewThreadReply/comment",
            "id",
        )?;
        json!({"threadId":thread,"commentId":comment["id"]})
    } else {
        let thread = receipt(&response, "/data/addPullRequestReviewThread/thread", "id")?;
        let comment = thread.pointer("/comments/nodes/0").ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                format!(
                    "GitHub returned no comment receipt: {}",
                    diagnostic(&response.to_string())
                ),
            )
        })?;
        let comment_id = required(comment, "id", ss_ai_runtime::ErrorKind::AmbiguousWrite)
            .map_err(|_error| {
                fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    format!(
                        "GitHub returned a comment without an identifier: {}",
                        diagnostic(&response.to_string())
                    ),
                )
            })?;
        json!({"threadId":thread["id"],"commentId":comment_id})
    };
    review
        .get_mut("published")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Review has no publication receipts",
            )
        })?
        .push(written.clone());
    Ok(written)
}

/// Submits the draft as a comment or an explicitly authorized approval.
pub(crate) fn complete(
    transport: &Transport<'_>,
    target: &Target,
    review: &Value,
    summary: &str,
    approve: bool,
) -> Result<Value, AppError> {
    check(transport, target)?;
    let id = required(review, "reviewId", ss_ai_runtime::ErrorKind::InvalidInput)?;
    transport.pace_github_mutation()?;
    let response = transport.graphql_mutation_transaction_managed(
        SUBMIT,
        &json!({"reviewId":id,"body":summary,
        "event":if approve {"APPROVE"} else {"COMMENT"}}),
        "submitPullRequestReview",
    )?;
    let submitted = receipt(
        &response,
        "/data/submitPullRequestReview/pullRequestReview",
        "id",
    )?;
    if required(submitted, "id", ss_ai_runtime::ErrorKind::AmbiguousWrite)? != id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            "GitHub returned a different review receipt",
        ));
    }
    Ok(
        json!({"reviewId":id,"state":required(submitted,"state",ss_ai_runtime::ErrorKind::AmbiguousWrite)?,
        "url":required(submitted,"url",ss_ai_runtime::ErrorKind::AmbiguousWrite)?}),
    )
}

/// Reads one review's submission state without repeating a mutation.
pub(crate) fn review_state(
    transport: &Transport<'_>,
    target: &Target,
    state: &Value,
    review: &Value,
) -> Result<Value, AppError> {
    check(transport, target)?;
    let id = required(review, "reviewId", ss_ai_runtime::ErrorKind::InvalidInput)?;
    let response = transport.graphql(REVIEW_STATE, &json!({"reviewId":id}))?;
    let review_node = node(&response, "/data/node")?;
    verify_review_binding(review_node, id, target, state)?;
    Ok(json!({
        "reviewId": id,
        "state": required(review_node, "state", ss_ai_runtime::ErrorKind::Service)?,
        "url": required(review_node, "url", ss_ai_runtime::ErrorKind::Service)?,
        "body": text(field(review_node, "body")?)?
    }))
}

/// Reads the same review before submission to verify its pending findings.
pub(crate) fn verify_findings(
    transport: &Transport<'_>,
    target: &Target,
    review: &Value,
) -> Result<Value, AppError> {
    verify(transport, target, review)
}

/// Reads all review-scoped comments, following each advancing connection cursor.
pub(crate) fn verify(
    transport: &Transport<'_>,
    target: &Target,
    review: &Value,
) -> Result<Value, AppError> {
    check(transport, target)?;
    let id = required(review, "reviewId", ss_ai_runtime::ErrorKind::InvalidInput)?;
    let mut cursor: Option<String> = None;
    let mut seen = HashSet::new();
    let mut comment_ids = HashSet::new();
    let mut comments = Vec::new();
    let mut first: Option<Value> = None;
    for _ in 0..MAX_PAGES {
        let response = transport.graphql(
            VERIFY,
            &json!({"reviewId":id,"cur":cursor,"size":PAGE_SIZE}),
        )?;
        let review_node = node(&response, "/data/node")?;
        if required(review_node, "id", ss_ai_runtime::ErrorKind::Service)? != id {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub returned a different review",
            ));
        }
        if first.is_none() {
            first = Some(review_node.clone());
        }
        let connection = field(review_node, "comments")?;
        for comment in array(field(connection, "nodes")?)? {
            let status = text(field(comment, "state")?)?;
            let comment_id = required(comment, "id", ss_ai_runtime::ErrorKind::Service)?;
            if !comment_ids.insert(comment_id.to_owned()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "GitHub repeated a review comment",
                ));
            }
            comments.push(json!({"id":comment_id,"threadId":"",
                "path":text(field(comment,"path")?)?,"line":nullable_field(comment,"line")?,
                "startLine":nullable_field(comment,"startLine")?,"side":"",
                "subjectType":text(field(comment,"subjectType")?)?,"state":status,
                "isPublished":status == "SUBMITTED","body":text(field(comment,"body")?)?}));
        }
        let page = field(connection, "pageInfo")?;
        if !boolean(field(page, "hasNextPage")?)? {
            let first =
                first.ok_or_else(|| fail(ss_ai_runtime::ErrorKind::Service, "Missing review"))?;
            verify_review_binding(&first, id, target, review)?;
            let status = text(field(&first, "state")?)?;
            let threads = review_threads(transport, &comment_ids, field(review, "published")?)?;
            for comment in &mut comments {
                let id = required(comment, "id", ss_ai_runtime::ErrorKind::Service)?;
                let thread = threads.get(id).ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "GitHub review comment has no visible thread",
                    )
                })?;
                if text(field(comment, "subjectType")?)? != thread.subject_type {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "GitHub comment and thread subjects differ",
                    ));
                }
                let object = comment.as_object_mut().ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "GitHub review comment is not an object",
                    )
                })?;
                object.insert("threadId".to_owned(), json!(thread.id));
                object.insert("side".to_owned(), json!(thread.side));
            }
            return Ok(
                json!({"reviewId":id,"state":status,"url":text(field(&first,"url")?)?,
                "body":text(field(&first,"body")?)?,"isPublished":status != "PENDING","comments":comments}),
            );
        }
        let next = required(page, "endCursor", ss_ai_runtime::ErrorKind::Service)?.to_owned();
        if !seen.insert(next.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub repeated a pagination cursor",
            ));
        }
        cursor = Some(next);
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::Service,
        "GitHub review exceeded the page limit",
    ))
}

/// Reads only written threads and proves each review comment belongs to its receipt.
fn review_threads(
    transport: &Transport<'_>,
    wanted: &HashSet<String>,
    receipts: &Value,
) -> Result<HashMap<String, ThreadEvidence>, AppError> {
    let mut by_thread: HashMap<String, HashSet<String>> = HashMap::new();
    let mut thread_order = Vec::new();
    let mut receipt_comments = HashSet::new();
    for receipt in array(receipts)? {
        let thread_id =
            required(receipt, "threadId", ss_ai_runtime::ErrorKind::Service)?.to_owned();
        let comment_id =
            required(receipt, "commentId", ss_ai_runtime::ErrorKind::Service)?.to_owned();
        if !receipt_comments.insert(comment_id.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub repeated a written comment receipt",
            ));
        }
        let comments = by_thread.entry(thread_id.clone()).or_insert_with(|| {
            thread_order.push(thread_id);
            HashSet::new()
        });
        if !comments.insert(comment_id) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub repeated a thread comment receipt",
            ));
        }
    }
    if wanted.is_empty() && !receipt_comments.is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub review is missing all written comment receipts",
        ));
    }
    if &receipt_comments != wanted {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub review comments do not match written comment receipts",
        ));
    }
    let mut result = HashMap::new();
    let mut initial_pages = HashMap::new();
    let thread_set = thread_order.iter().cloned().collect::<HashSet<_>>();
    for chunk in thread_order.chunks(THREAD_BATCH_SIZE) {
        let response = transport.graphql(
            THREAD_NODES,
            &json!({"threadIds":chunk,"size":THREAD_PAGE_SIZE}),
        )?;
        let nodes = array(field(&response, "data")?.get("nodes").ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub omitted thread nodes",
            )
        })?)?;
        let requested = chunk.iter().cloned().collect::<HashSet<_>>();
        let mut returned = HashSet::new();
        for thread in nodes {
            if !thread.is_object() {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "GitHub returned a null or invalid thread node",
                ));
            }
            let id = required(thread, "id", ss_ai_runtime::ErrorKind::Service)?.to_owned();
            if !thread_set.contains(&id) || !requested.contains(&id) || !returned.insert(id.clone())
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "GitHub returned duplicate or unexpected review thread nodes",
                ));
            }
            initial_pages.insert(id, thread.clone());
        }
        if returned != requested {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub omitted requested review thread nodes",
            ));
        }
    }
    for thread_id in thread_order {
        let thread = initial_pages.get(&thread_id).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub omitted a requested review thread",
            )
        })?;
        let subject_type = required(thread, "subjectType", ss_ai_runtime::ErrorKind::Service)?;
        let side = match subject_type {
            "LINE" => {
                let side = required(thread, "diffSide", ss_ai_runtime::ErrorKind::Service)?;
                if !["LEFT", "RIGHT"].contains(&side) {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Unknown GitHub thread diff side",
                    ));
                }
                side
            }
            "FILE" => "",
            _ => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Unknown GitHub thread subject",
                ));
            }
        };
        let comments = connection(
            transport,
            THREAD_COMMENTS,
            json!({"threadId":thread_id,"size":THREAD_PAGE_SIZE}),
            "/data/node/comments",
            Some(field(thread, "comments")?.clone()),
            Some(thread_id.as_str()),
        )?;
        let wanted_in_thread = by_thread.get(&thread_id).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Missing GitHub thread receipt",
            )
        })?;
        let mut found = HashSet::new();
        for comment in comments {
            let comment_id = required(&comment, "id", ss_ai_runtime::ErrorKind::Service)?;
            if !wanted_in_thread.contains(comment_id) {
                continue;
            }
            if !found.insert(comment_id.to_owned()) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "GitHub repeated a thread comment",
                ));
            }
            if result
                .insert(
                    comment_id.to_owned(),
                    ThreadEvidence {
                        id: thread_id.clone(),
                        side: side.to_owned(),
                        subject_type: subject_type.to_owned(),
                    },
                )
                .is_some()
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "GitHub comment belongs to multiple thread entries",
                ));
            }
        }
        if found != *wanted_in_thread {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub thread does not contain its written comment receipts",
            ));
        }
    }
    Ok(result)
}

/// Reads an entire connection and rejects non-advancing pagination.
fn connection(
    transport: &Transport<'_>,
    query: &str,
    mut variables: Value,
    path: &str,
    mut first: Option<Value>,
    expected_node_id: Option<&str>,
) -> Result<Vec<Value>, AppError> {
    let mut cursor: Option<String> = None;
    let mut seen = HashSet::new();
    let mut nodes = Vec::new();
    for _ in 0..MAX_PAGES {
        let mut page = if let Some(page) = first.take() {
            page
        } else {
            variables
                .as_object_mut()
                .ok_or_else(|| fail(ss_ai_runtime::ErrorKind::Service, "Invalid query variables"))?
                .insert("cur".to_owned(), json!(cursor));
            let mut response = transport.graphql(query, &variables)?;
            if let Some(expected) = expected_node_id {
                let actual = required(
                    node(&response, "/data/node")?,
                    "id",
                    ss_ai_runtime::ErrorKind::Service,
                )?;
                if actual != expected {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "GitHub returned a different paginated thread",
                    ));
                }
            }
            response
                .pointer_mut(path)
                .filter(|value| value.is_object())
                .ok_or_else(|| {
                    fail(
                        ss_ai_runtime::ErrorKind::Service,
                        format!("Missing GitHub node {path}"),
                    )
                })?
                .take()
        };
        array(field(&page, "nodes")?)?;
        let page_nodes = page
            .get_mut("nodes")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Expected an array in service evidence",
                )
            })?;
        nodes.append(page_nodes);
        let info = field(&page, "pageInfo")?;
        if !boolean(field(info, "hasNextPage")?)? {
            return Ok(nodes);
        }

        let next = required(info, "endCursor", ss_ai_runtime::ErrorKind::Service)?.to_owned();
        if !seen.insert(next.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub repeated a pagination cursor",
            ));
        }
        cursor = Some(next);
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::Service,
        "GitHub connection exceeded the page limit",
    ))
}

/// Captures one backward page of a review thread's current state.
struct ThreadState {
    /// Records whether the provider currently marks the thread resolved.
    is_resolved: bool,
    /// Preserves comment order within the page for checks after the submitted reply.
    comments: Vec<String>,
    /// Directs the scanner to older comments without assuming the tail is complete.
    has_previous_page: bool,
    /// Supplies the backward cursor only when GitHub reports another page.
    start_cursor: Option<String>,
}

/// Binds a review readback to the authority established before writes began.
fn verify_review_binding(
    review: &Value,
    review_id: &str,
    target: &Target,
    state: &Value,
) -> Result<(), AppError> {
    let pull_request = field(review, "pullRequest")?;
    let expected_pr = required(
        state,
        "pullRequestNodeId",
        ss_ai_runtime::ErrorKind::InvalidState,
    )?;
    let actual_pr = required(pull_request, "id", ss_ai_runtime::ErrorKind::Service)?;
    let number = field(pull_request, "number")?.as_u64().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::Service,
            "Invalid GitHub pull request number",
        )
    })?;
    let author = required(
        field(review, "author")?,
        "login",
        ss_ai_runtime::ErrorKind::Service,
    )?;
    let identity = required(state, "identity", ss_ai_runtime::ErrorKind::InvalidState)?;
    let commit = required(
        field(review, "commit")?,
        "oid",
        ss_ai_runtime::ErrorKind::Service,
    )?;
    let expected_commit = required(
        state,
        "sourceCommit",
        ss_ai_runtime::ErrorKind::InvalidState,
    )?;
    if required(review, "id", ss_ai_runtime::ErrorKind::Service)? != review_id
        || actual_pr != expected_pr
        || u64::from(target.pull_request_id) != number
        || !author.eq_ignore_ascii_case(identity)
        || !commit.eq_ignore_ascii_case(expected_commit)
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub review readback no longer matches publication authority",
        ));
    }
    Ok(())
}

/// Reopens a resolved thread after publication has made its reply visible.
pub(crate) fn reopen(
    transport: &Transport<'_>,
    target: &Target,
    thread_id: &str,
    own_comment_id: Option<&str>,
    all_own_comment_ids: &HashSet<String>,
) -> Result<bool, AppError> {
    check(transport, target)?;
    if thread_id.trim().is_empty() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::InvalidInput,
            "Thread identifier is required",
        ));
    }
    // Revalidate after adaptive pacing because throttling can leave a long gap
    // before this decision must become an external mutation.
    transport.pace_github_mutation()?;
    let state = thread_state(transport, target, thread_id, None)?;
    if !state.is_resolved {
        return Ok(false);
    }
    if let Some(own) = own_comment_id {
        verify_owned_reply_tail(
            transport,
            target,
            thread_id,
            own,
            all_own_comment_ids,
            state,
        )?;
    }
    let written = (|| {
        let response = transport.graphql_mutation_transaction_managed(
            UNRESOLVE,
            &json!({"threadId":thread_id}),
            "unresolveReviewThread",
        )?;
        let thread = receipt(&response, "/data/unresolveReviewThread/thread", "id")?;
        if required(thread, "id", ss_ai_runtime::ErrorKind::AmbiguousWrite)? != thread_id
            || thread.get("isResolved") != Some(&json!(false))
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::AmbiguousWrite,
                "GitHub returned an incomplete reopen receipt",
            ));
        }
        Ok(())
    })();
    match written {
        Ok(()) => Ok(true),
        Err(write_error)
            if crate::classification(&write_error) == ss_ai_runtime::ErrorKind::AmbiguousWrite =>
        {
            match thread_state(transport, target, thread_id, None) {
                Ok(state) if !state.is_resolved => Ok(true),
                Ok(_) => Err(write_error),
                Err(read_error) => Err(fail(
                    ss_ai_runtime::ErrorKind::AmbiguousWrite,
                    format!("{write_error}; automatic thread reconciliation failed: {read_error}"),
                )),
            }
        }
        Err(error) => Err(error),
    }
}

/// Reads the current resolution state without mutating the thread.
fn thread_state(
    transport: &Transport<'_>,
    target: &Target,
    thread_id: &str,
    cursor: Option<&str>,
) -> Result<ThreadState, AppError> {
    check(transport, target)?;
    let response = transport.graphql(
        THREAD_STATE,
        &json!({"threadId":thread_id,"cur":cursor,"size":THREAD_PAGE_SIZE}),
    )?;
    let thread = node(&response, "/data/node")?;
    if required(thread, "id", ss_ai_runtime::ErrorKind::Service)? != thread_id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub returned a different review thread",
        ));
    }
    let comments = thread
        .pointer("/comments/nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub omitted thread comment tail",
            )
        })?
        .iter()
        .map(|comment| {
            required(comment, "id", ss_ai_runtime::ErrorKind::Service).map(str::to_owned)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let page = field(field(thread, "comments")?, "pageInfo")?;
    let has_previous_page = boolean(field(page, "hasPreviousPage")?)?;
    let start_cursor = if has_previous_page {
        Some(required(page, "startCursor", ss_ai_runtime::ErrorKind::Service)?.to_owned())
    } else {
        None
    };
    Ok(ThreadState {
        is_resolved: boolean(field(thread, "isResolved")?)?,
        comments,
        has_previous_page,
        start_cursor,
    })
}

/// Finds an owned reply while checking newer comments for external activity.
fn verify_owned_reply_tail(
    transport: &Transport<'_>,
    target: &Target,
    thread_id: &str,
    own: &str,
    all_own_comment_ids: &HashSet<String>,
    state: ThreadState,
) -> Result<(), AppError> {
    verify_owned_reply_tail_with_page_limit(
        transport,
        target,
        thread_id,
        own,
        all_own_comment_ids,
        state,
        MAX_PAGES,
    )
}

/// Applies the supplied total page budget, including the already-fetched tail.
fn verify_owned_reply_tail_with_page_limit(
    transport: &Transport<'_>,
    target: &Target,
    thread_id: &str,
    own: &str,
    all_own_comment_ids: &HashSet<String>,
    mut state: ThreadState,
    page_limit: usize,
) -> Result<(), AppError> {
    let mut seen = HashSet::new();
    let mut newer_comments = Vec::new();
    for pages_seen in 1..=page_limit {
        if let Some(position) = state.comments.iter().rposition(|comment| comment == own) {
            if state
                .comments
                .iter()
                .skip(position.saturating_add(1))
                .chain(newer_comments.iter())
                .any(|comment| !all_own_comment_ids.contains(comment))
            {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::InvalidState,
                    "GitHub thread changed after the submitted replies; do not reopen it automatically",
                ));
            }
            return Ok(());
        }

        newer_comments.extend(state.comments);
        if !state.has_previous_page {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "GitHub thread no longer contains the submitted reply; do not reopen it automatically",
            ));
        }
        if pages_seen == page_limit {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub thread state exceeded the page limit",
            ));
        }
        let cursor = state.start_cursor.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub omitted a backward pagination cursor",
            )
        })?;
        if !seen.insert(cursor.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub repeated a pagination cursor",
            ));
        }
        state = thread_state(transport, target, thread_id, Some(&cursor))?;
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::Service,
        "GitHub thread state exceeded the page limit",
    ))
}

/// Removes only the identified draft; callers decide whether removal is allowed.
pub(crate) fn discard(
    transport: &Transport<'_>,
    target: &Target,
    review: &Value,
) -> Result<(), AppError> {
    check(transport, target)?;
    let id = required(review, "reviewId", ss_ai_runtime::ErrorKind::InvalidInput)?;
    transport.pace_github_mutation()?;
    let response = transport.graphql_mutation_transaction_managed(
        DELETE,
        &json!({"reviewId":id}),
        "deletePullRequestReview",
    )?;
    let deleted = receipt(
        &response,
        "/data/deletePullRequestReview/pullRequestReview",
        "id",
    )?;
    if required(deleted, "id", ss_ai_runtime::ErrorKind::AmbiguousWrite)? != id {
        return Err(fail(
            ss_ai_runtime::ErrorKind::AmbiguousWrite,
            "GitHub returned a different deleted review",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[expect(
    clippy::indexing_slicing,
    reason = "The tests index bounded fixtures with known fields and lengths"
)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{HashSet, VecDeque};
    use std::io;
    use std::num::NonZeroU32;
    use std::time::Duration;

    use jiff::Timestamp;
    use ohno::AppError;
    use serde_json::{Value, from_slice, json};

    use super::{
        FindingReconciliation, StartReconciliation, ThreadState, add, complete, connection,
        discard, file_identity, find_pending_review, reconcile_draft_finding, reopen,
        review_threads, start, state, verify, verify_findings,
        verify_owned_reply_tail_with_page_limit,
    };
    use crate::error::fail;
    use crate::target::Target;
    use crate::transport::Transport;
    use crate::{
        AnchorSide, Clock, Http, HttpResponse, Process, ProcessOutput, PublicationPlanItem,
        ResolvedAnchor, classification,
    };

    /// Strict scripted process proves routes, bodies and number of attempts.
    struct Script {
        replies: RefCell<VecDeque<(String, Value, bool, String)>>,
        queries: RefCell<Vec<String>>,
    }

    impl Script {
        fn new(replies: Vec<(&str, Value, bool, Value)>) -> Self {
            Self {
                replies: RefCell::new(
                    replies
                        .into_iter()
                        .map(|(route, vars, ok, response)| {
                            (route.to_owned(), vars, ok, response.to_string())
                        })
                        .collect(),
                ),
                queries: RefCell::new(Vec::new()),
            }
        }

        fn done(&self) {
            assert!(self.replies.borrow().is_empty());
        }
    }

    impl Process for Script {
        fn execute(
            &self,
            program: &str,
            arguments: &[String],
            input: &[u8],
        ) -> io::Result<ProcessOutput> {
            let (route, variables, ok, response) = self
                .replies
                .borrow_mut()
                .pop_front()
                .expect("unexpected request");
            assert_eq!(program, "gh");
            assert_eq!(arguments.get(1), Some(&route));
            if route == "graphql" {
                let payload: Value = from_slice(input).unwrap();
                assert_eq!(payload["variables"], variables);
                self.queries
                    .borrow_mut()
                    .push(payload["query"].as_str().unwrap().to_owned());
            } else {
                assert!(input.is_empty());
            }
            Ok(ProcessOutput::new(ok, response.into_bytes(), Vec::new()))
        }
    }

    /// The GitHub adapter never uses the Azure HTTP boundary.
    struct NoHttp;
    impl Http for NoHttp {
        fn send(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: Option<&[u8]>,
        ) -> Result<HttpResponse, crate::HttpError> {
            Err(fail(ss_ai_runtime::ErrorKind::Service, "Unexpected HTTP call").into())
        }
    }

    /// Tests reject unexpected waits rather than measuring wall-clock time.
    struct NoWait;
    impl Clock for NoWait {
        fn now(&self) -> Timestamp {
            Timestamp::UNIX_EPOCH
        }
        fn wait(&self, _: Duration) -> Result<(), AppError> {
            Ok(())
        }
    }

    fn target() -> Target {
        Target::pull_request("https://github.com/acme/repo/pull/42", None).unwrap()
    }

    fn thread_response(thread_id: &str, comment_id: &str) -> Value {
        json!({"data":{"addPullRequestReviewThread":{"thread":{"id":thread_id,
            "comments":{"nodes":[{"id":comment_id}]}}}}})
    }

    #[test]
    fn state_reads_identity_pending_review_and_fork_merge_base() {
        let script = Script::new(vec![
            (
                "repos/acme/repo/pulls/42",
                json!(null),
                true,
                json!({"node_id":"pr","html_url":"url",
                "state":"open","merged":false,"draft":true,"base":{"sha":"base","repo":{"full_name":"acme/repo"}},
                "head":{"sha":"head","repo":{"full_name":"other/repo","owner":{"login":"other"}}}}),
            ),
            (
                "user",
                json!(null),
                true,
                json!({"id":5,"login":"reviewer","type":"User"}),
            ),
            (
                "graphql",
                json!({"owner":"acme","repo":"repo","num":42,"login":"reviewer","size":10}),
                true,
                json!({"data":{"repository":{"pullRequest":{"reviews":{"nodes":[{"id":"draft","state":"PENDING"}]}}}}}),
            ),
            (
                "repos/acme/repo/compare/base...other:head",
                json!(null),
                true,
                json!({"merge_base_commit":{"sha":"merge"}}),
            ),
        ]);
        let target = target();
        let mut transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        assert_eq!(
            state(&mut transport, &target).unwrap(),
            json!({"platform":"gitHub","pullRequestNodeId":"pr",
            "url":"url","status":"open","isActive":true,"isDraft":true,"sourceCommit":"head",
            "mergeBaseCommit":"merge","identity":"reviewer","pendingReviewId":"draft"})
        );
        assert_eq!(
            file_identity(&transport, &target, &json!({}), &["x".into()]).unwrap(),
            json!({})
        );
        script.done();
    }

    #[test]
    fn review_mutations_use_expected_variables_and_receipts() {
        let script = Script::new(vec![
            (
                "graphql",
                json!({"pullRequestId":"pr","commitOid":"head"}),
                true,
                json!({"data":{"addPullRequestReview":{"pullRequestReview":{"id":"r","state":"PENDING"}}}}),
            ),
            (
                "graphql",
                json!({"reviewId":"r","path":"src/a","line":9,"startLine":4,"side":"LEFT","body":"line"}),
                true,
                thread_response("thread", "comment"),
            ),
            (
                "graphql",
                json!({"reviewId":"r","path":"src/a","body":"file"}),
                true,
                thread_response("file-thread", "file-comment"),
            ),
            (
                "graphql",
                json!({"reviewId":"r","threadId":"old","body":"reply"}),
                true,
                json!({"data":{"addPullRequestReviewThreadReply":{"comment":{"id":"reply"}}}}),
            ),
            (
                "graphql",
                json!({"reviewId":"r","body":"summary","event":"APPROVE"}),
                true,
                json!({"data":{"submitPullRequestReview":{"pullRequestReview":{"id":"r","state":"APPROVED","url":"url"}}}}),
            ),
            (
                "graphql",
                json!({"threadId":"old","cur":null,"size":50}),
                true,
                json!({"data":{"node":{"id":"old","isResolved":true,
                    "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},
                    "nodes":[{"id":"reply"}]}}}}),
            ),
            (
                "graphql",
                json!({"threadId":"old"}),
                true,
                json!({"data":{"unresolveReviewThread":{"thread":{"id":"old","isResolved":false}}}}),
            ),
            (
                "graphql",
                json!({"reviewId":"r"}),
                true,
                json!({"data":{"deletePullRequestReview":{"pullRequestReview":{"id":"r"}}}}),
            ),
        ]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let mut review = start(
            &transport,
            &target,
            &json!({"pullRequestNodeId":"pr","identity":"reviewer","sourceCommit":"head"}),
        )
        .unwrap();
        assert_eq!(
            add(
                &transport,
                &target,
                &mut review,
                &PublicationPlanItem::new_thread(
                    "line",
                    "line",
                    ResolvedAnchor::line(
                        "src/a",
                        NonZeroU32::new(4).unwrap(),
                        NonZeroU32::new(9).unwrap(),
                        AnchorSide::Left,
                    ),
                )
            )
            .unwrap(),
            json!({"threadId":"thread","commentId":"comment"})
        );
        add(
            &transport,
            &target,
            &mut review,
            &PublicationPlanItem::new_thread(
                "file",
                "file",
                ResolvedAnchor::file("src/a", false, None),
            ),
        )
        .unwrap();
        assert_eq!(
            add(
                &transport,
                &target,
                &mut review,
                &PublicationPlanItem::reply("reply", "reply", "old", "comment", false)
            )
            .unwrap(),
            json!({"threadId":"old","commentId":"reply"})
        );
        assert_eq!(
            review["published"],
            json!([
                {"threadId":"thread","commentId":"comment"},
                {"threadId":"file-thread","commentId":"file-comment"},
                {"threadId":"old","commentId":"reply"}
            ])
        );
        assert_eq!(
            complete(&transport, &target, &review, "summary", true).unwrap()["state"],
            "APPROVED"
        );
        let owned = HashSet::from(["reply".to_owned()]);
        reopen(&transport, &target, "old", Some("reply"), &owned).unwrap();
        discard(&transport, &target, &review).unwrap();
        script.done();
        let queries = script.queries.borrow();
        assert!(queries[1].contains("startSide:$side"));
        assert!(queries[2].contains("subjectType:FILE"));
        assert!(queries[3].contains("addPullRequestReviewThreadReply"));
    }

    #[test]
    fn reopen_accepts_an_already_unresolved_thread_without_a_write() {
        let script = Script::new(vec![(
            "graphql",
            json!({"threadId":"old","cur":null,"size":50}),
            true,
            json!({"data":{"node":{"id":"old","isResolved":false,
                "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},"nodes":[]}}}}),
        )]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let owned = HashSet::from(["reply".to_owned()]);
        assert!(!reopen(&transport, &target, "old", Some("reply"), &owned).unwrap());
        script.done();
    }

    #[test]
    fn reopen_paces_before_reading_thread_state() {
        struct RecordingWait {
            waits: RefCell<Vec<Duration>>,
        }
        impl Clock for RecordingWait {
            fn now(&self) -> Timestamp {
                Timestamp::UNIX_EPOCH
            }
            fn wait(&self, duration: Duration) -> Result<(), AppError> {
                self.waits.borrow_mut().push(duration);
                Ok(())
            }
        }
        let script = Script::new(vec![(
            "graphql",
            json!({"threadId":"old","cur":null,"size":50}),
            true,
            json!({"data":{"node":{"id":"old","isResolved":false,
                "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},
                    "nodes":[]}}}}),
        )]);
        let clock = RecordingWait {
            waits: RefCell::new(Vec::new()),
        };
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &clock);
        transport.pace_github_mutation().unwrap();
        for _ in 0..8 {
            transport.note_github_throttle();
        }
        assert!(!reopen(&transport, &target, "old", Some("reply"), &HashSet::new(),).unwrap());
        assert_eq!(clock.waits.borrow().as_slice(), [Duration::from_secs(30)]);
        script.done();
    }

    #[test]
    fn reopen_accepts_multiple_owned_replies_before_reopening() {
        let script = Script::new(vec![
            (
                "graphql",
                json!({"threadId":"old","cur":null,"size":50}),
                true,
                json!({"data":{"node":{"id":"old","isResolved":true,
                    "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},
                    "nodes":[{"id":"reply-1"},{"id":"reply-2"}]}}}}),
            ),
            (
                "graphql",
                json!({"threadId":"old"}),
                true,
                json!({"data":{"unresolveReviewThread":{"thread":{"id":"old","isResolved":false}}}}),
            ),
        ]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let owned = HashSet::from(["reply-1".to_owned(), "reply-2".to_owned()]);
        assert!(reopen(&transport, &target, "old", Some("reply-1"), &owned).unwrap());
        script.done();
    }

    #[test]
    fn reopen_finds_the_first_owned_reply_on_an_earlier_page() {
        let newer = (1..=50)
            .map(|index| json!({"id":format!("reply-{index}")}))
            .collect::<Vec<_>>();
        let script = Script::new(vec![
            (
                "graphql",
                json!({"threadId":"old","cur":null,"size":50}),
                true,
                json!({"data":{"node":{"id":"old","isResolved":true,
                    "comments":{"pageInfo":{"hasPreviousPage":true,"startCursor":"older"},
                    "nodes":newer}}}}),
            ),
            (
                "graphql",
                json!({"threadId":"old","cur":"older","size":50}),
                true,
                json!({"data":{"node":{"id":"old","isResolved":true,
                    "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},
                    "nodes":[{"id":"original"},{"id":"reply-0"}]}}}}),
            ),
            (
                "graphql",
                json!({"threadId":"old"}),
                true,
                json!({"data":{"unresolveReviewThread":{"thread":{"id":"old","isResolved":false}}}}),
            ),
        ]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let owned = (0..=50).map(|index| format!("reply-{index}")).collect();
        assert!(reopen(&transport, &target, "old", Some("reply-0"), &owned).unwrap());
        script.done();
    }

    #[test]
    fn reopen_rejects_an_external_comment_on_a_newer_page() {
        let newer = (1..50)
            .map(|index| json!({"id":format!("reply-{index}")}))
            .chain(std::iter::once(json!({"id":"external"})))
            .collect::<Vec<_>>();
        let script = Script::new(vec![
            (
                "graphql",
                json!({"threadId":"old","cur":null,"size":50}),
                true,
                json!({"data":{"node":{"id":"old","isResolved":true,
                    "comments":{"pageInfo":{"hasPreviousPage":true,"startCursor":"older"},
                    "nodes":newer}}}}),
            ),
            (
                "graphql",
                json!({"threadId":"old","cur":"older","size":50}),
                true,
                json!({"data":{"node":{"id":"old","isResolved":true,
                    "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},
                    "nodes":[{"id":"original"},{"id":"reply-0"}]}}}}),
            ),
        ]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let owned = (0..50).map(|index| format!("reply-{index}")).collect();
        let error = reopen(&transport, &target, "old", Some("reply-0"), &owned).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("GitHub thread changed after the submitted replies")
        );
        script.done();
    }

    #[test]
    fn reopen_refuses_external_comments_after_owned_replies() {
        let script = Script::new(vec![(
            "graphql",
            json!({"threadId":"old","cur":null,"size":50}),
            true,
            json!({"data":{"node":{"id":"old","isResolved":true,
                "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},
                "nodes":[{"id":"reply-1"},{"id":"reply-2"},{"id":"external"}]}}}}),
        )]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let owned = HashSet::from(["reply-1".to_owned(), "reply-2".to_owned()]);
        let error = reopen(&transport, &target, "old", Some("reply-1"), &owned).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
        script.done();
    }

    #[test]
    fn reopen_refuses_an_external_comment_between_owned_replies_without_a_write() {
        let script = Script::new(vec![(
            "graphql",
            json!({"threadId":"old","cur":null,"size":50}),
            true,
            json!({"data":{"node":{"id":"old","isResolved":true,
                "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},
                "nodes":[{"id":"reply-1"},{"id":"external"},{"id":"reply-2"}]}}}}),
        )]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let owned = HashSet::from(["reply-1".to_owned(), "reply-2".to_owned()]);
        let error = reopen(&transport, &target, "old", Some("reply-1"), &owned).unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::InvalidState
        );
        script.done();
    }

    #[test]
    fn backward_reply_search_stops_before_exceeding_total_page_budget() {
        let script = Script::new(vec![(
            "graphql",
            json!({"threadId":"old","cur":"older","size":50}),
            true,
            json!({"data":{"node":{"id":"old","isResolved":true,
                "comments":{"pageInfo":{"hasPreviousPage":true,"startCursor":"next"},
                "nodes":[{"id":"newer-owned"}]}}}}),
        )]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let state = ThreadState {
            is_resolved: true,
            comments: vec!["tail".to_owned()],
            has_previous_page: true,
            start_cursor: Some("older".to_owned()),
        };
        let owned = HashSet::from(["newer-owned".to_owned()]);
        let error = verify_owned_reply_tail_with_page_limit(
            &transport, &target, "old", "missing", &owned, state, 2,
        )
        .unwrap_err();
        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
        script.done();
    }

    #[test]
    fn reopen_reconciles_an_ambiguous_mutation_through_thread_state() {
        let script = Script::new(vec![
            (
                "graphql",
                json!({"threadId":"old","cur":null,"size":50}),
                true,
                json!({"data":{"node":{"id":"old","isResolved":true,
                    "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},
                    "nodes":[{"id":"reply"}]}}}}),
            ),
            (
                "graphql",
                json!({"threadId":"old"}),
                false,
                json!({"message":"Bad Gateway"}),
            ),
            (
                "graphql",
                json!({"threadId":"old","cur":null,"size":50}),
                true,
                json!({"data":{"node":{"id":"old","isResolved":false,
                    "comments":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},"nodes":[]}}}}),
            ),
        ]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let owned = HashSet::from(["reply".to_owned()]);
        assert!(reopen(&transport, &target, "old", Some("reply"), &owned).unwrap());
        script.done();
    }

    #[test]
    fn missing_receipts_are_ambiguous_without_replaying() {
        let script = Script::new(vec![(
            "graphql",
            json!({"pullRequestId":"pr","commitOid":"head"}),
            true,
            json!({"data":{"addPullRequestReview":{"pullRequestReview":{"state":"PENDING"}}}}),
        )]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let error = start(
            &transport,
            &target,
            &json!({"pullRequestNodeId":"pr","identity":"reviewer","sourceCommit":"head"}),
        )
        .unwrap_err();
        assert_eq!(
            classification(&error),
            ss_ai_runtime::ErrorKind::AmbiguousWrite
        );
        assert!(error.to_string().contains("addPullRequestReview"));
        script.done();
    }

    #[test]
    fn missing_finding_receipts_preserve_sanitized_response_diagnostics() {
        for response in [
            json!({"data":{"addPullRequestReviewThread":null}}),
            json!({"data":{"addPullRequestReviewThread":{"thread":{"id":"thread",
                "comments":{"nodes":[]}}}}}),
            json!({"data":{"addPullRequestReviewThread":{"thread":{"id":"thread",
                "comments":{"nodes":[{}]}}}}}),
        ] {
            let script = Script::new(vec![(
                "graphql",
                json!({"reviewId":"r","path":"src/a","body":"body"}),
                true,
                response,
            )]);
            let target = target();
            let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
            let error = add(
                &transport,
                &target,
                &mut json!({"reviewId":"r","published":[]}),
                &PublicationPlanItem::new_thread(
                    "finding",
                    "body",
                    ResolvedAnchor::file("src/a", false, None),
                ),
            )
            .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite
            );
            assert!(
                error.to_string().contains("addPullRequestReviewThread"),
                "{error}"
            );
            script.done();
        }
    }

    #[test]
    fn pending_review_reconciliation_accepts_only_one_bound_empty_draft() {
        let response = |count: u64, review_id: &str, commit: &str| {
            json!({"data":{"repository":{"pullRequest":{"reviews":{"nodes":[{
                "id":review_id,"state":"PENDING","body":"",
                "pullRequest":{"id":"pr","number":42},
                "author":{"login":"reviewer"},"commit":{"oid":commit},
                "comments":{"totalCount":count}
            }]}}}}})
        };
        for (reply, expected) in [
            (response(0, "draft", "head"), "present"),
            (response(1, "draft", "head"), "conflict"),
            (response(0, "draft", "other"), "conflict"),
        ] {
            let script = Script::new(vec![(
                "graphql",
                json!({"owner":"acme","repo":"repo","num":42,"login":"reviewer","size":10}),
                true,
                reply,
            )]);
            let target = target();
            let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
            let reconciliation = find_pending_review(
                &transport,
                &target,
                &json!({"pendingReviewId":null,"pullRequestNodeId":"pr",
                    "identity":"reviewer","sourceCommit":"head"}),
            )
            .unwrap();
            match (expected, reconciliation) {
                ("present", StartReconciliation::PresentEmpty { review_id }) => {
                    assert_eq!(review_id, "draft");
                }
                ("conflict", StartReconciliation::Conflict(_)) => {}
                _ => panic!("unexpected reconciliation"),
            }
            script.done();
        }
    }

    #[test]
    fn pending_review_reconciliation_rejects_nonempty_body_without_comments() {
        let script = Script::new(vec![(
            "graphql",
            json!({"owner":"acme","repo":"repo","num":42,"login":"reviewer","size":10}),
            true,
            json!({"data":{"repository":{"pullRequest":{"reviews":{"nodes":[{
                "id":"draft","state":"PENDING","body":"draft summary",
                "pullRequest":{"id":"pr","number":42},
                "author":{"login":"reviewer"},"commit":{"oid":"head"},
                "comments":{"totalCount":0}
            }]}}}}}),
        )]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);

        let reconciliation = find_pending_review(
            &transport,
            &target,
            &json!({"pendingReviewId":null,"pullRequestNodeId":"pr",
                "identity":"reviewer","sourceCommit":"head"}),
        )
        .unwrap();

        assert!(matches!(reconciliation, StartReconciliation::Conflict(_)));
        script.done();
    }

    #[test]
    fn draft_finding_reconciliation_matches_reply_and_range_threads() {
        let prior = HashSet::new();
        for (operation, extra, thread_response) in [
            (
                PublicationPlanItem::reply("reply", "body", "thread", "parent", false),
                json!({"id":"new","state":"PENDING","path":"src/a","line":4,
                    "startLine":null,"subjectType":"LINE","body":"body"}),
                json!({"data":{"node":{"id":"thread","diffSide":"RIGHT","subjectType":"LINE",
                    "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
                    "nodes":[{"id":"new"}]}}}}),
            ),
            (
                PublicationPlanItem::new_thread(
                    "file",
                    "body",
                    ResolvedAnchor::file("src/a", false, None),
                ),
                json!({"id":"new","state":"PENDING","path":"src/a","line":null,
                    "startLine":null,"subjectType":"FILE","body":"body"}),
                json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
                    "pageInfo":{"hasNextPage":false,"endCursor":null},
                    "nodes":[{"id":"thread","path":"src/a","line":null,"startLine":null,
                        "diffSide":null,"startDiffSide":null,"subjectType":"FILE",
                        "comments":{"nodes":[{"id":"new"}]}}]}}}}}),
            ),
            (
                PublicationPlanItem::new_thread(
                    "line",
                    "body",
                    ResolvedAnchor::line(
                        "src/a",
                        NonZeroU32::new(9).unwrap(),
                        NonZeroU32::new(9).unwrap(),
                        AnchorSide::Right,
                    ),
                ),
                json!({"id":"new","state":"PENDING","path":"src/a","line":9,
                    "startLine":null,"subjectType":"LINE","body":"body"}),
                json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
                    "pageInfo":{"hasNextPage":false,"endCursor":null},
                    "nodes":[{"id":"thread","path":"src/a","line":9,"startLine":null,
                        "diffSide":"RIGHT","startDiffSide":null,"subjectType":"LINE",
                        "comments":{"nodes":[{"id":"new"}]}}]}}}}}),
            ),
            (
                PublicationPlanItem::new_thread(
                    "range",
                    "body",
                    ResolvedAnchor::line(
                        "src/a",
                        NonZeroU32::new(4).unwrap(),
                        NonZeroU32::new(9).unwrap(),
                        AnchorSide::Left,
                    ),
                ),
                json!({"id":"new","state":"PENDING","path":"src/a","line":9,
                    "startLine":4,"subjectType":"LINE","body":"body"}),
                json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
                    "pageInfo":{"hasNextPage":false,"endCursor":null},
                    "nodes":[{"id":"thread","path":"src/a","line":9,"startLine":4,
                        "diffSide":"LEFT","startDiffSide":"LEFT","subjectType":"LINE",
                        "comments":{"nodes":[{"id":"new"}]}}]}}}}}),
            ),
        ] {
            let verify_vars = json!({"reviewId":"r","cur":null,"size":100});
            let verify_response = json!({"data":{"node":{"id":"r","state":"PENDING",
                "url":"url","body":"","pullRequest":{"id":"pr","number":42},
                "author":{"login":"reviewer"},"commit":{"oid":"head"},
                "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
                    "nodes":[extra]}}}});
            let script = if operation.operation == crate::PublicationOperation::Reply {
                Script::new(vec![
                    ("graphql", verify_vars, true, verify_response),
                    (
                        "graphql",
                        json!({"threadId":"thread","cur":null,"size":50}),
                        true,
                        thread_response,
                    ),
                ])
            } else {
                Script::new(vec![
                    ("graphql", verify_vars, true, verify_response),
                    (
                        "graphql",
                        json!({"owner":"acme","repo":"repo","num":42,"cur":null,"size":100}),
                        true,
                        thread_response,
                    ),
                ])
            };
            let target = target();
            let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
            let binding = json!({"reviewId":"r","pullRequestNodeId":"pr",
                "identity":"reviewer","sourceCommit":"head","published":[]});
            assert!(matches!(
                reconcile_draft_finding(&transport, &target, &binding, &prior, &operation).unwrap(),
                FindingReconciliation::Present { .. }
            ));
            script.done();
        }
    }

    #[test]
    fn draft_finding_reconciliation_distinguishes_absence_from_unlocatable_extra() {
        let operation = PublicationPlanItem::new_thread(
            "file",
            "body",
            ResolvedAnchor::file("src/a", false, None),
        );
        let review = json!({"reviewId":"r","pullRequestNodeId":"pr",
            "identity":"reviewer","sourceCommit":"head","published":[]});
        let extra = json!({"id":"new","state":"PENDING","path":"src/a","line":null,
            "startLine":null,"subjectType":"FILE","body":"body"});
        for (comments, replies, expected_conflict) in [
            (json!([]), Vec::new(), false),
            (
                json!([extra]),
                vec![(
                    "graphql",
                    json!({"owner":"acme","repo":"repo","num":42,"cur":null,"size":100}),
                    true,
                    json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
                        "pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[]}}}}}),
                )],
                true,
            ),
        ] {
            let mut scripted = vec![(
                "graphql",
                json!({"reviewId":"r","cur":null,"size":100}),
                true,
                json!({"data":{"node":{"id":"r","state":"PENDING","url":"url","body":"",
                    "pullRequest":{"id":"pr","number":42},"author":{"login":"reviewer"},
                    "commit":{"oid":"head"},"comments":{
                        "pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":comments}}}}),
            )];
            scripted.extend(replies);
            let script = Script::new(scripted);
            let target = target();
            let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
            let reconciliation =
                reconcile_draft_finding(&transport, &target, &review, &HashSet::new(), &operation)
                    .unwrap();
            assert_eq!(
                matches!(reconciliation, FindingReconciliation::Conflict(_)),
                expected_conflict
            );
            script.done();
        }
    }

    #[test]
    fn mutation_failures_and_graphql_errors_do_not_retry() {
        for (ok, response) in [
            (false, json!({"message":"transient gateway failure"})),
            (true, json!({"errors":[{"message":"uncertain"}]})),
        ] {
            let script = Script::new(vec![(
                "graphql",
                json!({"pullRequestId":"pr","commitOid":"head"}),
                ok,
                response,
            )]);
            let target = target();
            let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
            let error = start(
                &transport,
                &target,
                &json!({"pullRequestNodeId":"pr","identity":"reviewer","sourceCommit":"head"}),
            )
            .unwrap_err();
            assert_eq!(
                classification(&error),
                ss_ai_runtime::ErrorKind::AmbiguousWrite
            );
            script.done();
        }
    }

    #[test]
    fn verification_reads_every_page_and_preserves_pending_state() {
        let page = |cursor: Value, next: bool, id: &str| {
            json!({"data":{"node":{"id":"r","state":"PENDING",
            "url":"url","body":"","pullRequest":{"id":"pr","number":42},
            "author":{"login":"reviewer"},"commit":{"oid":"head"},
            "comments":{"pageInfo":{"hasNextPage":next,"endCursor":cursor},
            "nodes":[{"id":id,"state":"PENDING","path":"x","line":9,"startLine":null,
                "subjectType":"LINE","body":"finding"}]}}}})
        };
        let review = json!({"reviewId":"r","pullRequestNodeId":"pr",
            "identity":"reviewer","sourceCommit":"head","published":[
            {"threadId":"thread","commentId":"c1"},
            {"threadId":"thread","commentId":"c2"}
        ]});
        let script = Script::new(vec![
            (
                "graphql",
                json!({"reviewId":"r","cur":null,"size":100}),
                true,
                page(json!("next"), true, "c1"),
            ),
            (
                "graphql",
                json!({"reviewId":"r","cur":"next","size":100}),
                true,
                page(json!(null), false, "c2"),
            ),
            (
                "graphql",
                json!({"threadIds":["thread"],"size":50}),
                true,
                json!({
                    "data": {
                        "nodes": [{
                            "id": "thread",
                            "subjectType": "LINE",
                            "diffSide": "LEFT",
                            "comments": {
                                "pageInfo": {"hasNextPage": true, "endCursor": "more"},
                                "nodes": [{"id": "c1"}]
                            }
                        }]
                    }
                }),
            ),
            (
                "graphql",
                json!({"threadId":"thread","cur":"more","size":50}),
                true,
                json!({"data":{"node":{"id":"thread","subjectType":"LINE","diffSide":"LEFT",
                    "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
                    "nodes":[{"id":"c2"}]}}}}),
            ),
        ]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let result = verify_findings(&transport, &target, &review).unwrap();
        assert_eq!(result["isPublished"], false);
        assert_eq!(result["comments"].as_array().unwrap().len(), 2);
        assert_eq!(result["comments"][1]["isPublished"], false);
        assert_eq!(result["comments"][0]["threadId"], "thread");
        assert_eq!(result["comments"][1]["side"], "LEFT");
        script.done();
    }

    #[test]
    fn connection_preserves_supplied_and_fetched_nodes() {
        let script = Script::new(vec![(
            "graphql",
            json!({"cur":"next"}),
            true,
            json!({"data":{"connection":{"nodes":[{"id":"second","body":"evidence"}],
                "pageInfo":{"hasNextPage":false,"endCursor":null}}}}),
        )]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let first = json!({"nodes":[{"id":"first","body":"evidence"}],
            "pageInfo":{"hasNextPage":true,"endCursor":"next"}});
        let result = connection(
            &transport,
            "query",
            json!({}),
            "/data/connection",
            Some(first),
            None,
        )
        .unwrap();
        assert_eq!(
            result,
            vec![
                json!({"id":"first","body":"evidence"}),
                json!({"id":"second","body":"evidence"}),
            ]
        );
        script.done();
    }

    #[test]
    fn thread_continuation_rejects_a_different_node_id() {
        let script = Script::new(vec![(
            "graphql",
            json!({"threadId":"thread","cur":"next","size":50}),
            true,
            json!({"data":{"node":{"id":"different",
                "comments":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}),
        )]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        _ = connection(
            &transport,
            "query",
            json!({"threadId":"thread","size":50}),
            "/data/node/comments",
            Some(json!({"nodes":[],"pageInfo":{
                "hasNextPage":true,"endCursor":"next"
            }})),
            Some("thread"),
        )
        .unwrap_err();
        script.done();
    }

    #[test]
    fn connection_rejects_malformed_pages_and_cursor_cycles() {
        for page in [
            json!({"pageInfo":{"hasNextPage":false}}),
            json!({"nodes":null,"pageInfo":{"hasNextPage":false}}),
            json!({"nodes":{},"pageInfo":{"hasNextPage":false}}),
            json!({"nodes":[]}),
            json!({"nodes":[],"pageInfo":{"hasNextPage":true,"endCursor":null}}),
        ] {
            let script = Script::new(vec![]);
            let target = target();
            let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
            let error = connection(
                &transport,
                "query",
                json!({}),
                "/data/connection",
                Some(page),
                None,
            )
            .unwrap_err();
            assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
            script.done();
        }

        let script = Script::new(vec![(
            "graphql",
            json!({"cur":"same"}),
            true,
            json!({"data":{"connection":{"nodes":[],"pageInfo":{
                "hasNextPage":true,"endCursor":"same"}}}}),
        )]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let first = json!({"nodes":[],"pageInfo":{"hasNextPage":true,"endCursor":"same"}});
        let error = connection(
            &transport,
            "query",
            json!({}),
            "/data/connection",
            Some(first),
            None,
        )
        .unwrap_err();
        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
        script.done();

        let script = Script::new(vec![(
            "graphql",
            json!({"cur":null}),
            true,
            json!({"data":{}}),
        )]);
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        let error = connection(
            &transport,
            "query",
            json!({}),
            "/data/connection",
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
        script.done();
    }

    #[test]
    fn verification_reports_actual_thread_and_diff_side() {
        for state in ["PENDING", "SUBMITTED"] {
            let comments = ["reply", "left", "right", "file"].map(|id| {
                json!({"id":id,"state":state,"path":"x","line":9,"startLine":null,
                    "subjectType":if id == "file" {"FILE"} else {"LINE"},"body":id})
            });
            let review_page = json!({"data":{"node":{"id":"r",
                "state":if state == "PENDING" {"PENDING"} else {"COMMENTED"},
                "url":"url","body":"summary","pullRequest":{"id":"pr","number":42},
                "author":{"login":"reviewer"},"commit":{"oid":"head"},
                "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
                "nodes":comments}}}});
            let thread = |id: &str, subject: &str, side: Value, comment: &str| {
                json!({"id":id,"subjectType":subject,"diffSide":side,
                    "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
                    "nodes":[{"id":comment}]}})
            };
            let receipts = json!({"reviewId":"r","pullRequestNodeId":"pr",
                "identity":"reviewer","sourceCommit":"head","published":[
                {"threadId":"actual-reply","commentId":"reply"},
                {"threadId":"left-thread","commentId":"left"},
                {"threadId":"right-thread","commentId":"right"},
                {"threadId":"file-thread","commentId":"file"}
            ]});
            let script = Script::new(vec![
                (
                    "graphql",
                    json!({"reviewId":"r","cur":null,"size":100}),
                    true,
                    review_page,
                ),
                (
                    "graphql",
                    json!({"threadIds":["actual-reply","left-thread","right-thread","file-thread"],"size":50}),
                    true,
                    json!({"data":{"nodes":[
                        thread("actual-reply", "LINE", json!("RIGHT"), "reply"),
                        thread("left-thread", "LINE", json!("LEFT"), "left"),
                        thread("right-thread", "LINE", json!("RIGHT"), "right"),
                        thread("file-thread", "FILE", Value::Null, "file")
                    ]}}),
                ),
            ]);
            let target = target();
            let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
            let result = verify(&transport, &target, &receipts).unwrap();
            assert_eq!(result["comments"][0]["threadId"], "actual-reply");
            assert_eq!(result["comments"][0]["side"], "RIGHT");
            assert_eq!(result["comments"][1]["side"], "LEFT");
            assert_eq!(result["comments"][2]["side"], "RIGHT");
            assert_eq!(result["comments"][3]["threadId"], "file-thread");
            assert_eq!(result["comments"][3]["side"], "");
            script.done();
        }
    }

    #[test]
    fn verification_batches_thread_ids_and_rejects_malformed_node_sets() {
        let receipts = (0..51)
            .map(|index| json!({"threadId":format!("T{index}"),"commentId":format!("C{index}")}))
            .collect::<Vec<_>>();
        let wanted = (0..51).map(|index| format!("C{index}")).collect();
        let nodes = |start: usize, end: usize| {
            json!({"data":{"nodes":(start..end).map(|index| json!({
                    "id":format!("T{index}"),"subjectType":"FILE","diffSide":null,
                    "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},
                        "nodes":[{"id":format!("C{index}")}]}
                })).collect::<Vec<_>>()}})
        };
        let script = Script::new(vec![
            (
                "graphql",
                json!({"threadIds":(0..50).map(|index| format!("T{index}")).collect::<Vec<_>>(),"size":50}),
                true,
                nodes(0, 50),
            ),
            (
                "graphql",
                json!({"threadIds":["T50"],"size":50}),
                true,
                nodes(50, 51),
            ),
        ]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        assert_eq!(
            review_threads(&transport, &wanted, &json!(receipts))
                .unwrap()
                .len(),
            51
        );
        script.done();

        for invalid in [
            json!({"data":{"nodes":[null]}}),
            json!({"data":{"nodes":[{"id":"unexpected"}]}}),
            json!({"data":{"nodes":[]}}),
        ] {
            let script = Script::new(vec![(
                "graphql",
                json!({"threadIds":["thread"],"size":50}),
                true,
                invalid,
            )]);
            let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
            assert!(
                review_threads(
                    &transport,
                    &HashSet::from(["comment".to_owned()]),
                    &json!([{"threadId":"thread","commentId":"comment"}]),
                )
                .is_err()
            );
            script.done();
        }
    }

    #[test]
    fn verification_fails_when_thread_or_line_side_is_missing() {
        for thread_response in [
            json!({"data":{"node":null}}),
            json!({"data":{"node":{"id":"thread","subjectType":"LINE","diffSide":null,
                "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{"id":"c"}]}}}}),
            json!({"data":{"node":{"id":"different-thread","subjectType":"LINE","diffSide":"RIGHT",
                "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{"id":"c"}]}}}}),
            json!({"data":{"node":{"id":"thread","subjectType":"LINE","diffSide":"RIGHT",
                "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[]}}}}),
        ] {
            let script = Script::new(vec![
                (
                    "graphql",
                    json!({"reviewId":"r","cur":null,"size":100}),
                    true,
                    json!({"data":{"node":{"id":"r","state":"PENDING","url":"url","body":"",
                        "pullRequest":{"id":"pr","number":42},"author":{"login":"reviewer"},
                        "commit":{"oid":"head"},
                        "comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[
                        {"id":"c","state":"PENDING","path":"x","line":9,"startLine":null,"subjectType":"LINE","body":"x"}]}}}}),
                ),
                (
                    "graphql",
                    json!({"threadIds":["thread"],"size":50}),
                    true,
                    json!({"data":{"nodes":[thread_response["data"]["node"].clone()]}}),
                ),
            ]);
            let target = target();
            let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
            let error = verify(
                &transport,
                &target,
                &json!({"reviewId":"r","pullRequestNodeId":"pr","identity":"reviewer",
                    "sourceCommit":"head","published":[{"threadId":"thread","commentId":"c"}]}),
            )
            .unwrap_err();
            assert_eq!(classification(&error), ss_ai_runtime::ErrorKind::Service);
            script.done();
        }
    }

    #[test]
    fn verification_rejects_changed_pull_request_author_or_commit() {
        for (pointer, value) in [
            ("/data/node/pullRequest/id", json!("other-pr")),
            ("/data/node/pullRequest/number", json!(43)),
            ("/data/node/author/login", json!("other")),
            ("/data/node/commit/oid", json!("other")),
        ] {
            let mut review = json!({"data":{"node":{
                "id":"r","state":"PENDING","url":"url","body":"",
                "pullRequest":{"id":"pr","number":42},"author":{"login":"reviewer"},
                "commit":{"oid":"head"},
                "comments":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}
            }}});
            *review.pointer_mut(pointer).unwrap() = value;
            let script = Script::new(vec![(
                "graphql",
                json!({"reviewId":"r","cur":null,"size":100}),
                true,
                review,
            )]);
            let target = target();
            let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
            _ = verify(
                &transport,
                &target,
                &json!({"reviewId":"r","pullRequestNodeId":"pr",
                    "identity":"reviewer","sourceCommit":"head","published":[]}),
            )
            .unwrap_err();
            script.done();
        }
    }

    #[test]
    fn verification_rejects_repeated_cursor() {
        let page = json!({"data":{"node":{"id":"r","state":"PENDING","url":"url","body":"",
            "comments":{"pageInfo":{"hasNextPage":true,"endCursor":"same"},"nodes":[]}}}});
        let script = Script::new(vec![
            (
                "graphql",
                json!({"reviewId":"r","cur":null,"size":100}),
                true,
                page.clone(),
            ),
            (
                "graphql",
                json!({"reviewId":"r","cur":"same","size":100}),
                true,
                page,
            ),
        ]);
        let target = target();
        let transport = Transport::new(&target, None, &script, &NoHttp, &NoWait);
        verify(&transport, &target, &json!({"reviewId":"r"})).unwrap_err();
        script.done();
    }
}
