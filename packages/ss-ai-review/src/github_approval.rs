use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use ohno::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub(crate) use ss_ai_assessment::commit;

use crate::api::Api;
use crate::approval::Decision;
use crate::clock::timestamp;
use crate::error::fail;
use crate::json::{boolean, field, identifier, nullable_field, project, text};
use crate::renewal::Anchor;
use crate::target::{Target, escape};

/// Complete review, dismissal, and discussion observations remain distinct from authority.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "scope", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Evidence {
    State {
        #[serde(rename = "pullRequest")]
        pull_request: Value,
    },
    History {
        #[serde(rename = "pullRequest")]
        pull_request: Value,
        policy: Policy,
        reviews: Vec<Value>,
        timeline: Vec<Value>,
        commits: Vec<Value>,
        comments: Vec<Value>,
        #[serde(rename = "reviewComments")]
        review_comments: Vec<Value>,
    },
}

/// Typed timeline page avoids inspecting dynamic GraphQL response objects.
#[derive(Deserialize)]
struct TimelineResponse {
    data: TimelineData,
}

/// Repository layer of the typed timeline query.
#[derive(Deserialize)]
struct TimelineData {
    repository: TimelineRepository,
}

/// Pull-request layer of the typed timeline query.
#[derive(Deserialize)]
struct TimelineRepository {
    #[serde(rename = "pullRequest")]
    pull_request: TimelinePullRequest,
}

/// Connection fields for one GraphQL timeline page.
#[derive(Deserialize)]
struct TimelinePullRequest {
    #[serde(rename = "timelineItems")]
    timeline_items: GraphQlConnection<GitHubTimelineItem>,
}

/// Typed commit page avoids retaining unsupported or unrelated commit fields.
#[derive(Deserialize)]
struct CommitResponse {
    data: CommitData,
}

/// Repository layer of the typed commit query.
#[derive(Deserialize)]
struct CommitData {
    repository: CommitRepository,
}

/// Pull-request layer of the typed commit query.
#[derive(Deserialize)]
struct CommitRepository {
    #[serde(rename = "pullRequest")]
    pull_request: CommitPullRequest,
}

/// Connection fields for one GraphQL commit page.
#[derive(Deserialize)]
struct CommitPullRequest {
    commits: GraphQlConnection<GitHubPullRequestCommit>,
}

/// Reusable finite GraphQL connection fields.
#[derive(Deserialize)]
struct GraphQlConnection<T> {
    nodes: Vec<T>,
    #[serde(rename = "pageInfo")]
    page_info: GraphQlPageInfo,
}

/// Forward cursor state for one finite GraphQL page.
#[derive(Deserialize)]
struct GraphQlPageInfo {
    #[serde(rename = "hasNextPage")]
    has_next_page: bool,
    #[serde(rename = "endCursor")]
    end_cursor: Option<String>,
}

/// Exact GraphQL commit edge projection.
#[derive(Clone, Deserialize, Serialize)]
struct GitHubPullRequestCommit {
    commit: GitHubCommit,
}

/// Commit reference attached to a dismissal event only identifies the cause.
#[derive(Clone, Deserialize, Serialize)]
struct GitHubDismissalPullRequestCommit {
    commit: GitHubCommitId,
}

/// Supported GitHub commit chronology fields.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubCommit {
    oid: String,
    committed_date: String,
}

/// Exact typed timeline variants needed by approval chronology.
#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "__typename")]
enum GitHubTimelineItem {
    PullRequestReview {
        id: String,
        state: String,
        #[serde(rename = "lastEditedAt")]
        last_edited_at: Option<String>,
    },
    PullRequestCommit {
        id: String,
        commit: GitHubCommit,
    },
    ReviewDismissedEvent {
        id: String,
        #[serde(rename = "createdAt")]
        created_at: String,
        #[serde(rename = "previousReviewState")]
        previous_review_state: String,
        review: GitHubNode,
        #[serde(rename = "pullRequestCommit")]
        #[serde(deserialize_with = "crate::json::required_optional")]
        pull_request_commit: Option<GitHubDismissalPullRequestCommit>,
    },
    ReviewRequestRemovedEvent {
        id: String,
        #[serde(rename = "createdAt")]
        created_at: String,
        #[serde(rename = "requestedReviewer")]
        #[serde(deserialize_with = "crate::json::required_optional")]
        requested_reviewer: Option<GitHubReviewer>,
    },
    HeadRefForcePushedEvent {
        id: String,
        #[serde(rename = "createdAt")]
        created_at: String,
        #[serde(rename = "beforeCommit")]
        before_commit: Option<GitHubCommitId>,
        #[serde(rename = "afterCommit")]
        after_commit: GitHubCommitId,
    },
}

/// Node identity used inside typed review events.
#[derive(Clone, Deserialize, Serialize)]
struct GitHubNode {
    id: String,
}

/// Commit identity used by force-push events.
#[derive(Clone, Deserialize, Serialize)]
struct GitHubCommitId {
    oid: String,
}

/// Reviewer identity retained from review-removal events.
#[derive(Clone, Deserialize, Serialize)]
struct GitHubReviewer {
    #[serde(rename = "__typename")]
    kind: String,
    id: String,
}

impl Evidence {
    /// Returns force-push tips whose ancestry must be retained for chronology.
    pub(crate) fn force_push_commits(&self) -> Result<Vec<String>, AppError> {
        let Self::History { timeline, .. } = self else {
            return Ok(Vec::new());
        };
        let mut commits = timeline
            .iter()
            .cloned()
            .map(serde_json::from_value::<GitHubTimelineItem>)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flat_map(|item| match item {
                GitHubTimelineItem::HeadRefForcePushedEvent {
                    before_commit,
                    after_commit,
                    ..
                } => {
                    let mut commits = before_commit
                        .into_iter()
                        .map(|commit| commit.oid)
                        .collect::<Vec<_>>();
                    commits.push(after_commit.oid);
                    commits
                }
                _ => Vec::new(),
            })
            .collect::<Vec<_>>();
        for oid in &commits {
            commit(oid)?;
        }
        commits.sort();
        commits.dedup();
        Ok(commits)
    }

    /// Notice readback shares PR identity checks without requiring approval standing.
    pub(crate) fn validate_scope(&self, repository: &str, number: u32) -> Result<(), AppError> {
        let pr = match self {
            Self::State { pull_request } | Self::History { pull_request, .. } => pull_request,
        };
        if identifier(field(field(field(pr, "base")?, "repo")?, "id")?)? != repository
            || identifier(field(pr, "number")?)? != number.to_string()
        {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub approval evidence has another PR identity",
            ));
        }
        Ok(())
    }

    /// Reconstructs source-bound service standing without historical target prerequisites.
    pub(crate) fn decide(
        &self,
        account: &str,
        repository: &str,
        number: u32,
        observed_at: Timestamp,
    ) -> Result<Decision, AppError> {
        let pr = match self {
            Self::State { pull_request } | Self::History { pull_request, .. } => pull_request,
        };
        self.validate_scope(repository, number)?;
        if let Some(decision) = excluded(pr)? {
            return Ok(decision);
        }
        if identifier(field(field(pr, "user")?, "id")?)? == account {
            return Ok(ineligible("selfIsAuthor"));
        }
        let Self::History {
            policy,
            reviews,
            timeline,
            comments,
            review_comments,
            commits,
            ..
        } = self
        else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "An active PR requires complete approval evidence",
            ));
        };
        let source = field(pr, "head")?;
        commit(text(field(source, "sha")?)?)?;
        if text(field(source, "ref")?)?.is_empty() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Missing GitHub source branch name",
            ));
        }
        identifier(field(field(source, "repo")?, "id")?)?;
        unique(reviews, "node_id")?;
        unique(reviews, "id")?;
        unique(commits, "oid")?;
        for entry in commits {
            let entry: GitHubCommit = serde_json::from_value(entry.clone())?;
            commit(&entry.oid)?;
            if timestamp(&entry.committed_date)? > observed_at {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Future GitHub approval evidence",
                ));
            }
        }
        unique(timeline, "id")?;
        for collection in [comments, review_comments] {
            validate_comments(collection, observed_at)?;
        }
        interpret(
            reviews,
            timeline,
            account,
            number,
            observed_at,
            &Freshness {
                policy,
                head: text(field(source, "sha")?)?,
            },
        )
    }
}

/// Effective source-freshness requirements, not aggregate merge eligibility.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Policy {
    require_last_push_approval: bool,
}

/// Binds source-standing interpretation to one captured policy and current head.
struct Freshness<'a> {
    policy: &'a Policy,
    head: &'a str,
}

/// Service-time ordering keeps a later withdrawal from reviving an earlier approval.
struct Event<'a> {
    at: Timestamp,
    kind: EventKind<'a>,
}

/// Only service-authored decision and removal records change approval standing.
enum EventKind<'a> {
    Approved {
        review: &'a str,
        rest_review: String,
        source: &'a str,
    },
    Negative,
    Dismissed {
        review: &'a str,
        automatic: bool,
    },
    Removed,
}

/// A dismissal affects its own review, not a newer independently submitted approval.
enum Standing<'a> {
    None,
    Approval {
        anchor: Anchor,
        review: &'a str,
        source: String,
        dismissed: Option<bool>,
    },
    Negative,
    Removed,
}

/// Repeated full observations fence all collected evidence, not only the source SHA.
pub(crate) fn capture(api: &mut Api<'_>, target: &Target) -> Result<Evidence, AppError> {
    let first = observe(api, target)?;
    let second = observe(api, target)?;
    if !equivalent(&first, &second)? {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleEvidence,
            "GitHub approval evidence changed during capture",
        ));
    }
    Ok(first)
}

fn observe(api: &mut Api<'_>, target: &Target) -> Result<Evidence, AppError> {
    let pr = project_pull_request(&api.transport.request(&target.pr_api(), "GET", None)?)?;
    if excluded(&pr)?.is_some() {
        return compact(&Evidence::State { pull_request: pr });
    }
    let policy = policy(api, target, &pr)?;
    let reviews = list(api, &format!("{}/reviews", target.pr_api()), "node_id")?;
    let timeline = timeline(api, target)?;
    let commits = commits(api, target)?;
    let comments = list(
        api,
        &format!(
            "{}/issues/{}/comments",
            target.repository_api(),
            target.pull_request_id
        ),
        "id",
    )?;
    let review_comments = list(api, &format!("{}/comments", target.pr_api()), "id")?;
    compact(&Evidence::History {
        pull_request: pr,
        policy,
        reviews,
        timeline,
        commits,
        comments,
        review_comments,
    })
}

/// Joins classic protection and effective rulesets to the observed source and target.
fn policy(api: &mut Api<'_>, target: &Target, pr: &Value) -> Result<Policy, AppError> {
    let response = api.transport.graphql(
        include_str!("approval-policy.graphql"),
        &json!({
            "owner": target.organization, "repo": target.repository,
            "num": target.pull_request_id
        }),
    )?;
    let observed = response
        .pointer("/data/repository/pullRequest")
        .ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Missing GitHub approval-policy evidence",
            )
        })?;
    let base = text(field(field(pr, "base")?, "ref")?)?;
    let head = text(field(field(pr, "head")?, "sha")?)?;
    if base.is_empty()
        || text(field(observed, "baseRefName")?)? != base
        || text(field(observed, "headRefOid")?)? != head
    {
        return Err(fail(
            ss_ai_runtime::ErrorKind::StaleEvidence,
            "GitHub policy source or target changed",
        ));
    }
    let base_ref = field(observed, "baseRef")?;
    if text(field(base_ref, "name")?)? != base {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "GitHub policy has another target branch",
        ));
    }
    let classic = nullable_field(base_ref, "branchProtectionRule")?;
    let mut required = if classic.is_null() {
        false
    } else {
        let reviews = boolean(field(classic, "requiresApprovingReviews")?)?;
        let last_push = boolean(field(classic, "requireLastPushApproval")?)?;
        reviews && last_push
    };
    // This endpoint resolves active organization and repository rules for the branch.
    // Bypass permissions and unrelated merge checks do not grant approval authority.
    for rule in api.transport.list(&format!(
        "{}/rules/branches/{}",
        target.repository_api(),
        escape(base)
    ))? {
        if text(field(&rule, "type")?)? == "pull_request" {
            required |= boolean(field(
                field(&rule, "parameters")?,
                "require_last_push_approval",
            )?)?;
        }
    }
    Ok(Policy {
        require_last_push_approval: required,
    })
}

/// Freshness uses the same focused evidence for new and retained observations.
pub(crate) fn equivalent(left: &Evidence, right: &Evidence) -> Result<bool, AppError> {
    Ok(compact(left)? == compact(right)?)
}

/// Keeps review authority and discussion rather than account profiles or reactions.
fn compact(evidence: &Evidence) -> Result<Evidence, AppError> {
    let mut evidence = evidence.clone();
    let pr = match &mut evidence {
        Evidence::State { pull_request } | Evidence::History { pull_request, .. } => pull_request,
    };
    *pr = project_pull_request(pr)?;
    if let Evidence::History {
        reviews,
        comments,
        review_comments,
        commits,
        ..
    } = &mut evidence
    {
        for review in reviews {
            *review = project(
                review,
                &[
                    "id",
                    "node_id",
                    "state",
                    "submitted_at",
                    "body",
                    "commit_id",
                    "user",
                ],
            );
            if let Some(user) = review.get_mut("user") {
                *user = project(user, &["id", "node_id", "type"]);
            }
        }
        *comments = project_comments(comments);
        *review_comments = project_comments(review_comments);
        for commit in commits {
            *commit = project(commit, &["oid", "committedDate"]);
        }
    }
    // Retained provider objects use sorted keys even when context enables
    // insertion-ordered JSON. Keep the evidence enum's typed field order intact.
    match &mut evidence {
        Evidence::State { pull_request } => pull_request.sort_all_objects(),
        Evidence::History {
            pull_request,
            reviews,
            timeline,
            commits,
            comments,
            review_comments,
            ..
        } => {
            pull_request.sort_all_objects();
            for value in reviews
                .iter_mut()
                .chain(timeline)
                .chain(commits)
                .chain(comments)
                .chain(review_comments)
            {
                value.sort_all_objects();
            }
        }
    }
    Ok(evidence)
}

/// Discussion context and edit times remain material; likes and profile images do not.
pub(crate) fn project_comments(comments: &[Value]) -> Vec<Value> {
    comments
        .iter()
        .map(|comment| {
            let mut comment = project(
                comment,
                &[
                    "id",
                    "node_id",
                    "body",
                    "created_at",
                    "updated_at",
                    "user",
                    "in_reply_to_id",
                    "path",
                    "diff_hunk",
                    "line",
                    "side",
                    "start_line",
                    "start_side",
                    "original_line",
                    "original_start_line",
                    "position",
                    "original_position",
                    "commit_id",
                    "original_commit_id",
                    "pull_request_review_id",
                    "subject_type",
                ],
            );
            if let Some(user) = comment.get_mut("user") {
                *user = project(user, &["id", "node_id", "type"]);
            }
            comment
        })
        .collect()
}

/// Target-tip and merge bookkeeping changes do not alter source assessment authority.
fn project_pull_request(pr: &Value) -> Result<Value, AppError> {
    let source = field(pr, "head")?;
    let source_repository = nullable_field(source, "repo")?;
    let body = nullable_field(pr, "body")?;
    if !body.is_null() {
        text(body)?;
    }
    let mut base = Map::from_iter([(
        "repo".to_owned(),
        json!({"id": field(field(field(pr, "base")?, "repo")?, "id")?}),
    )]);
    if let Some(target_ref) = pr.pointer("/base/ref") {
        base.insert("ref".to_owned(), target_ref.clone());
    }
    let mut projected = Map::from_iter([
        ("number".to_owned(), field(pr, "number")?.clone()),
        ("state".to_owned(), field(pr, "state")?.clone()),
        ("draft".to_owned(), field(pr, "draft")?.clone()),
        ("body".to_owned(), body.clone()),
        (
            "user".to_owned(),
            json!({ "id": field(field(pr, "user")?, "id")? }),
        ),
        (
            "head".to_owned(),
            json!({ "sha": field(source, "sha")?, "ref": field(source, "ref")?,
            "repo": if source_repository.is_null() { Value::Null }
                else { json!({"id": field(source_repository, "id")?}) } }),
        ),
        ("base".to_owned(), Value::Object(base)),
    ]);
    // The title can convey requirements just as the description can.
    if let Some(title) = pr.get("title") {
        projected.insert("title".to_owned(), title.clone());
    }
    Ok(Value::Object(projected))
}

fn excluded(pr: &Value) -> Result<Option<Decision>, AppError> {
    let state = text(field(pr, "state")?)?;
    if !matches!(state, "open" | "closed") {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Unknown GitHub PR state",
        ));
    }
    if state == "closed" {
        return Ok(Some(ineligible("closed")));
    }
    if boolean(field(pr, "draft")?)? {
        return Ok(Some(ineligible("draft")));
    }
    if nullable_field(field(pr, "head")?, "repo")?.is_null() {
        return Err(unresolved("deletedSourceRepository"));
    }
    Ok(None)
}

fn list(api: &mut Api<'_>, path: &str, key: &str) -> Result<Vec<Value>, AppError> {
    let mut values = api.transport.list(path)?;
    unique(&values, key)?;
    values.sort_by_key(|value| value.get(key).map(Value::to_string));
    Ok(values)
}

/// Retains dismissal causes independently of the approved `review.commit_id`.
fn timeline(api: &Api<'_>, target: &Target) -> Result<Vec<Value>, AppError> {
    let mut values = Vec::new();
    let mut cursor: Option<String> = None;
    let mut cursors = HashSet::new();
    // Use the same finite paging guard as commit capture for advancing malformed responses.
    for _ in 0..1000 {
        let response = api.transport.graphql(
            include_str!("approval-history.graphql"),
            &json!({
                "owner": target.organization, "repo": target.repository,
                "num": target.pull_request_id, "cur": cursor
            }),
        )?;
        let response: TimelineResponse = serde_json::from_value(response)?;
        let connection = response.data.repository.pull_request.timeline_items;
        let nodes = connection.nodes;
        values.extend(
            nodes
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()?,
        );
        unique(&values, "id")?;
        if !connection.page_info.has_next_page {
            values.sort_by_key(|value| value.get("id").map(Value::to_string));
            return Ok(values);
        }

        let next = connection.page_info.end_cursor.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub approval history lacks the next cursor",
            )
        })?;
        if nodes.is_empty() || next.is_empty() || !cursors.insert(next.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub approval history made no paging progress",
            ));
        }
        cursor = Some(next.clone());
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::Service,
        "GitHub approval history exceeded the page safety limit",
    ))
}

/// Captures supported GitHub commit chronology for every pull-request commit.
fn commits(api: &Api<'_>, target: &Target) -> Result<Vec<Value>, AppError> {
    let mut values = Vec::new();
    let mut cursor: Option<String> = None;
    let mut cursors = HashSet::new();
    // The bound prevents malformed service cursors from creating an endless walk.
    for _ in 0..1000 {
        let response = api.transport.graphql(
            include_str!("approval-commits.graphql"),
            &json!({
                "owner": target.organization, "repo": target.repository,
                "num": target.pull_request_id, "cur": cursor
            }),
        )?;
        let response: CommitResponse = serde_json::from_value(response)?;
        let connection = response.data.repository.pull_request.commits;
        let nodes = connection.nodes;
        for node in &nodes {
            commit(&node.commit.oid)?;
            timestamp(&node.commit.committed_date)?;
            values.push(serde_json::to_value(&node.commit)?);
        }
        unique(&values, "oid")?;
        if !connection.page_info.has_next_page {
            values.sort_by_key(|value| value.get("oid").map(Value::to_string));
            return Ok(values);
        }
        let next = connection.page_info.end_cursor.ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub approval commits lack the next cursor",
            )
        })?;
        if nodes.is_empty() || next.is_empty() || !cursors.insert(next.clone()) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub approval commits made no paging progress",
            ));
        }
        cursor = Some(next.clone());
    }
    Err(fail(
        ss_ai_runtime::ErrorKind::Service,
        "GitHub approval commits exceeded the page safety limit",
    ))
}

/// Joins authoritative service records before interpreting chronological decisions.
fn interpret(
    reviews: &[Value],
    timeline: &[Value],
    account: &str,
    number: u32,
    now: Timestamp,
    freshness: &Freshness<'_>,
) -> Result<Decision, AppError> {
    let typed_timeline = timeline
        .iter()
        .cloned()
        .map(serde_json::from_value::<GitHubTimelineItem>)
        .collect::<Result<Vec<_>, _>>()?;
    let mut review_nodes = HashMap::new();
    let mut dismissals = HashMap::new();
    let mut removals = Vec::new();
    for item in &typed_timeline {
        match item {
            GitHubTimelineItem::PullRequestReview { id, state, .. } => {
                review_nodes.insert(id.as_str(), state.as_str());
            }
            GitHubTimelineItem::ReviewDismissedEvent { review, .. } => {
                let review = review.id.as_str();
                if dismissals.insert(review, item).is_some() {
                    return Err(history_conflict(
                        "repeated review dismissal",
                        review,
                        reviews,
                        timeline,
                        number,
                    ));
                }
            }
            GitHubTimelineItem::ReviewRequestRemovedEvent { .. } => removals.push(item),
            GitHubTimelineItem::PullRequestCommit { commit: node, .. } => {
                event_time_text(&node.committed_date, now)?;
                commit(&node.oid)?;
            }
            GitHubTimelineItem::HeadRefForcePushedEvent {
                created_at,
                before_commit,
                after_commit,
                ..
            } => {
                event_time_text(created_at, now)?;
                if let Some(before_commit) = before_commit {
                    commit(&before_commit.oid)?;
                }
                commit(&after_commit.oid)?;
            }
        }
    }
    let mut events = Vec::new();
    let mut account_node = None;
    let mut pending = false;
    let mut submitted = HashSet::new();
    for review in reviews {
        let id = text(field(review, "node_id")?)?;
        let state = text(field(review, "state")?)?;
        let user = field(review, "user")?;
        let owned = identifier(field(user, "id")?)? == account;
        if owned {
            let node = field(user, "node_id")?;
            identifier(node)?;
            let node = text(node)?;
            if account_node.is_some_and(|previous| previous != node) {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Conflicting GitHub account identifiers",
                ));
            }
            account_node = Some(node);
        }
        if state == "PENDING" {
            pending |= owned;
            continue;
        }
        let timeline_state = review_nodes.get(id).copied();
        if timeline_state.is_some_and(|timeline_state| timeline_state != state)
            || (timeline_state.is_none() && state != "COMMENTED")
        {
            return Err(history_conflict(
                "review states disagree or a timeline review is absent",
                id,
                reviews,
                timeline,
                number,
            ));
        }
        submitted.insert(id);
        let at = event_time(field(review, "submitted_at")?, now)?;
        text(field(review, "body")?)?;
        let previous = if state == "DISMISSED" {
            let dismissal = dismissals.get(id).ok_or_else(|| {
                history_conflict(
                    "dismissed review lacks dismissal evidence",
                    id,
                    reviews,
                    timeline,
                    number,
                )
            })?;
            let GitHubTimelineItem::ReviewDismissedEvent {
                created_at,
                previous_review_state,
                pull_request_commit,
                ..
            } = dismissal
            else {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "GitHub dismissal index contains another timeline item",
                ));
            };
            let dismissed_at = event_time_text(created_at, now)?;
            if dismissed_at <= at {
                return Err(unresolved("ambiguousDecisionOrdering"));
            }
            if let Some(cause) = pull_request_commit {
                commit(&cause.commit.oid)?;
            }
            if owned {
                events.push(Event {
                    at: dismissed_at,
                    kind: EventKind::Dismissed {
                        review: id,
                        automatic: pull_request_commit.is_some(),
                    },
                });
            }
            previous_review_state.as_str()
        } else {
            if dismissals.contains_key(id) {
                return Err(history_conflict(
                    "undismissed review has dismissal evidence",
                    id,
                    reviews,
                    timeline,
                    number,
                ));
            }
            state
        };
        let kind = match previous {
            "APPROVED" => {
                let source = text(field(review, "commit_id")?)?;
                commit(source)?;
                let rest_review = identifier(field(review, "id")?)?;
                Some(EventKind::Approved {
                    review: id,
                    rest_review,
                    source,
                })
            }
            "CHANGES_REQUESTED" => Some(EventKind::Negative),
            "COMMENTED" => None,
            _ => {
                return Err(fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Unrecognized submitted GitHub review state",
                ));
            }
        };
        if owned && let Some(kind) = kind {
            events.push(Event { at, kind });
        }
    }
    if let Some(id) = review_nodes
        .keys()
        .chain(dismissals.keys())
        .find(|id| !submitted.contains(*id))
    {
        return Err(history_conflict(
            "timeline refers to a missing or unsubmitted REST review",
            id,
            reviews,
            timeline,
            number,
        ));
    }
    for removal in removals {
        let GitHubTimelineItem::ReviewRequestRemovedEvent {
            created_at,
            requested_reviewer,
            ..
        } = removal
        else {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub removal index contains another timeline item",
            ));
        };
        let at = event_time_text(created_at, now)?;
        let Some(reviewer) = requested_reviewer else {
            return Err(unresolved("missingRemovedReviewerIdentity"));
        };
        if !matches!(
            reviewer.kind.as_str(),
            "User" | "Team" | "Bot" | "Mannequin"
        ) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Unknown GitHub reviewer identity type",
            ));
        }
        if Some(reviewer.id.as_str()) == account_node {
            events.push(Event {
                at,
                kind: EventKind::Removed,
            });
        }
    }
    if pending {
        return Ok(ineligible("pendingHumanReview"));
    }
    decide_events(events, freshness)
}

/// Reports join failures without copying review bodies or other private content.
fn history_conflict(
    reason: &str,
    id: &str,
    reviews: &[Value],
    timeline: &[Value],
    number: u32,
) -> AppError {
    let rest = reviews
        .iter()
        .find(|review| review.get("node_id").and_then(Value::as_str) == Some(id))
        .map(|review| json!({"id": review.get("id"), "state": review.get("state")}));
    let graphql: Vec<_> = timeline
        .iter()
        .filter(|item| {
            item.get("id").and_then(Value::as_str) == Some(id)
                || item.pointer("/review/id").and_then(Value::as_str) == Some(id)
        })
        .map(|item| {
            json!({
                "id": item.get("id"), "type": item.get("__typename"),
                "state": item.get("state"), "previousReviewState": item.get("previousReviewState")
            })
        })
        .collect();
    // Paging descriptions mirror Transport::list and approval-history.graphql;
    // immutable snapshots retain collection contents, not page envelopes.
    fail(
        ss_ai_runtime::ErrorKind::Service,
        format!(
            "GitHub review/timeline reconciliation failed: {reason}; review node {id:?}; \
             REST pulls/{number}/reviews: {}; GraphQL timelineItems: {}; \
             pagination: REST --paginate --slurp (per_page=100, {} reviews); \
             GraphQL hasNextPage/endCursor (first=100, {} timeline items)",
            json!(rest),
            json!(graphql),
            reviews.len(),
            timeline.len(),
        ),
    )
}

/// Later explicit approvals replace old authority; comment-only reviews do not.
fn decide_events(
    mut events: Vec<Event<'_>>,
    freshness: &Freshness<'_>,
) -> Result<Decision, AppError> {
    events.sort_by_key(|event| event.at);
    let mut previous = None;
    let mut standing = Standing::None;
    for event in events {
        if previous == Some(event.at) {
            return Err(unresolved("ambiguousDecisionOrdering"));
        }
        previous = Some(event.at);
        match event.kind {
            EventKind::Approved {
                review,
                rest_review,
                source,
            } => {
                standing = Standing::Approval {
                    anchor: Anchor {
                        review_id: review.to_owned(),
                        source_commit: source.to_owned(),
                        submitted_at: event.at.to_string(),
                        rest_review_id: Some(rest_review),
                    },
                    review,
                    source: source.to_owned(),
                    dismissed: None,
                }
            }
            EventKind::Negative => standing = Standing::Negative,
            EventKind::Removed => standing = Standing::Removed,
            EventKind::Dismissed { review, automatic } => {
                if let Standing::Approval {
                    review: current,
                    dismissed,
                    ..
                } = &mut standing
                    && *current == review
                {
                    *dismissed = Some(automatic);
                }
            }
        }
    }
    Ok(match standing {
        Standing::None => Decision::NoPriorApproval,
        Standing::Approval {
            anchor,
            review,
            source,
            dismissed: None,
        } => {
            // A retained APPROVED review is not source-fresh under a last-push rule.
            // Do not infer this requirement from SHA differences or merge blockage alone.
            if source != freshness.head && freshness.policy.require_last_push_approval {
                return Ok(Decision::AssessmentRequired {
                    anchor,
                    approval_event_id: review.to_owned(),
                });
            }
            Decision::AlreadyValid {
                approval_event_id: review.to_owned(),
            }
        }
        Standing::Approval {
            anchor,
            review,
            dismissed: Some(true),
            ..
        } => Decision::AssessmentRequired {
            anchor,
            approval_event_id: review.to_owned(),
        },
        Standing::Approval {
            dismissed: Some(false),
            ..
        } => ineligible("approvalDismissed"),
        Standing::Negative => ineligible("negativeDecision"),
        Standing::Removed => ineligible("reviewerRemoved"),
    })
}

/// Discussion capture retains edited content without accepting prose as authorization.
fn validate_comments(comments: &[Value], now: Timestamp) -> Result<(), AppError> {
    unique(comments, "id")?;
    for comment in comments {
        text(field(comment, "body")?)?;
        let created = event_time(field(comment, "created_at")?, now)?;
        let updated = event_time(field(comment, "updated_at")?, now)?;
        if updated < created {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "GitHub comment update precedes its creation",
            ));
        }
    }
    Ok(())
}

fn event_time(value: &Value, now: Timestamp) -> Result<Timestamp, AppError> {
    event_time_text(text(value)?, now)
}

fn event_time_text(value: &str, now: Timestamp) -> Result<Timestamp, AppError> {
    let at = timestamp(value)?;
    if at > now {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Future GitHub approval evidence",
        ));
    }
    Ok(at)
}

fn unique(values: &[Value], key: &str) -> Result<(), AppError> {
    let mut ids = HashSet::new();
    for value in values {
        if !ids.insert(identifier(field(value, key)?)?) {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Repeated GitHub evidence identifier",
            ));
        }
    }
    Ok(())
}

/// Unresolved provider authority is an actionable tooling failure, not completion.
fn unresolved(reason: &str) -> AppError {
    fail(
        ss_ai_runtime::ErrorKind::Service,
        format!("GitHub approval classification failed: {reason}"),
    )
}

fn ineligible(reason: &str) -> Decision {
    Decision::Ineligible {
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "Tests mutate bounded paths in the documented provider fixture"
    )]

    use ohno::AppError;
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::Evidence;
    use crate::approval::Decision;
    use crate::clock::timestamp;
    use crate::renewal::Anchor;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/github-approval.json")).unwrap()
    }

    #[test]
    fn retained_dynamic_objects_have_feature_independent_bytes() {
        let history: Evidence = serde_json::from_value(fixture()["evidence"].clone()).unwrap();
        let state = match &history {
            Evidence::History { pull_request, .. } => Evidence::State {
                pull_request: pull_request.clone(),
            },
            Evidence::State { .. } => unreachable!(),
        };
        for evidence in [state, history] {
            let compact = super::compact(&evidence).unwrap();
            let bytes = serde_json::to_string(&compact).unwrap();
            // Typed enum fields retain their declaration order; only dynamic
            // provider values use sorted object members.
            assert!(bytes.starts_with("{\"scope\":"));
            let value = serde_json::to_value(compact).unwrap();
            for value in value.as_object().unwrap().values() {
                let mut expected = value.clone();
                expected.sort_all_objects();
                assert_eq!(value.to_string(), expected.to_string());
            }
        }
    }

    fn decide(value: Value) -> Result<Decision, AppError> {
        let fixture = fixture();
        serde_json::from_value::<Evidence>(value)?.decide(
            fixture["accountId"].as_str().unwrap(),
            fixture["repositoryId"].as_str().unwrap(),
            1,
            timestamp(fixture["observedAt"].as_str().unwrap()).unwrap(),
        )
    }

    /// Removes only the dismissal to model the service's still-valid approval state.
    fn valid() -> Value {
        let mut value = fixture()["evidence"].clone();
        value["reviews"][1]["state"] = json!("APPROVED");
        value["timeline"][1]["state"] = json!("APPROVED");
        value["timeline"].as_array_mut().unwrap().remove(2);
        value
    }

    #[test]
    fn focused_evidence_ignores_profiles_and_reactions_but_preserves_material_fields() {
        let original: Evidence = serde_json::from_value(fixture()["evidence"].clone()).unwrap();
        let mut rich = serde_json::to_value(&original).unwrap();
        rich["pullRequest"]["user"]["avatar_url"] = json!("cosmetic-profile");
        rich["reviews"][0]["html_url"] = json!("cosmetic-link");
        rich["reviews"][0]["user"]["login"] = json!("cosmetic-name");
        rich["comments"][0]["reactions"] = json!({"+1": 10});
        rich["comments"][0]["user"] = json!({"id": 99, "login": "cosmetic-name"});
        // Establish the meaningful author before changing its profile.
        let mut baseline = serde_json::to_value(&original).unwrap();
        baseline["comments"][0]["user"] = json!({"id": 99});
        baseline["reviewComments"] = json!([{
            "id": 10, "body": "Inline discussion", "path": "src/lib.rs", "line": 1,
            "side": "RIGHT", "commit_id": "b".repeat(40), "user": {"id": 99},
            // An intermediate commit's excerpt need not exist in either assessed tree.
            "diff_hunk": "@@ -1 +1 @@\n-old\n+intermediate",
            "created_at": "2026-01-08T21:00:00Z", "updated_at": "2026-01-08T21:00:00Z"
        }]);
        rich["reviewComments"] = baseline["reviewComments"].clone();
        rich["reviewComments"][0]["user"]["avatar_url"] = json!("cosmetic-profile");
        let baseline: Evidence = serde_json::from_value(baseline).unwrap();
        let rich: Evidence = serde_json::from_value(rich).unwrap();
        let lean = super::compact(&rich).unwrap();
        assert_eq!(
            serde_json::to_value(&lean).unwrap()["reviewComments"][0]["diff_hunk"],
            serde_json::to_value(&rich).unwrap()["reviewComments"][0]["diff_hunk"]
        );
        assert!(super::equivalent(&baseline, &rich).unwrap());
        assert!(super::equivalent(&rich, &lean).unwrap());
        assert_eq!(super::compact(&lean).unwrap(), lean);
        assert!(!serde_json::to_string(&lean).unwrap().contains("cosmetic-"));
        let saved = serde_json::to_value(&rich).unwrap();
        for (path, replacement) in [
            ("/policy/requireLastPushApproval", json!(true)),
            ("/pullRequest/body", json!("New requirement")),
            ("/pullRequest/base/ref", json!("another-target")),
            ("/pullRequest/head/sha", json!("e".repeat(40))),
            ("/pullRequest/head/repo/id", json!(456)),
            ("/reviews/0/body", json!("New review concern")),
            ("/reviews/1/state", json!("CHANGES_REQUESTED")),
            ("/reviews/1/user/id", json!(99)),
            ("/comments/0/body", json!("New objection")),
            ("/comments/0/user/id", json!(42)),
            ("/comments/0/updated_at", json!("2026-01-09T00:00:00Z")),
            ("/reviewComments/0/path", json!("src/other.rs")),
            ("/reviewComments/0/line", json!(2)),
            (
                "/reviewComments/0/diff_hunk",
                json!("@@ -1 +1 @@\n-old\n+other"),
            ),
            (
                "/timeline/2/pullRequestCommit/commit/oid",
                json!("e".repeat(40)),
            ),
        ] {
            let mut changed = saved.clone();
            *changed.pointer_mut(path).unwrap() = replacement;
            let changed = serde_json::from_value(changed).unwrap();
            assert!(!super::equivalent(&rich, &changed).unwrap(), "{path}");
        }
        assert_eq!(serde_json::to_value(&rich).unwrap(), saved);
    }

    /// Adds a later decision without rewriting the older review or its baseline.
    fn later_review(value: &mut Value, state: &str, body: &str) {
        let mut review = value["reviews"][1].clone();
        review["id"] = json!(4);
        review["node_id"] = json!("review-4");
        review["state"] = json!(state);
        review["body"] = json!(body);
        review["submitted_at"] = json!("2026-01-09T00:00:00Z");
        value["reviews"].as_array_mut().unwrap().push(review);
        if state != "PENDING" {
            value["timeline"].as_array_mut().unwrap().push(json!({
                "__typename": "PullRequestReview", "id": "review-4", "state": state
            }));
        }
    }

    #[test]
    fn ui_approval_needs_only_its_original_source_and_verified_dismissal() {
        let fixture = fixture();
        let evidence = &fixture["evidence"];
        assert_ne!(
            evidence["reviews"][1]["commit_id"],
            evidence["timeline"][2]["pullRequestCommit"]["commit"]["oid"]
        );
        assert_eq!(
            decide(evidence.clone()).unwrap(),
            Decision::AssessmentRequired {
                anchor: Anchor {
                    review_id: "review-2".to_owned(),
                    source_commit: "a".repeat(40),
                    submitted_at: "2026-01-07T10:08:17Z".to_owned(),
                    rest_review_id: Some("2".to_owned()),
                },
                approval_event_id: "review-2".to_owned(),
            }
        );
        assert_eq!(
            decide(valid()).unwrap(),
            Decision::AlreadyValid {
                approval_event_id: "review-2".to_owned()
            }
        );
        let mut without_target = evidence.clone();
        without_target["pullRequest"]["base"]
            .as_object_mut()
            .unwrap()
            .remove("sha");
        without_target["pullRequest"]["base"]
            .as_object_mut()
            .unwrap()
            .remove("ref");
        assert_eq!(
            decide(without_target).unwrap().status(),
            "assessmentRequired"
        );
    }

    #[test]
    fn retained_approval_requires_source_assessment_only_under_last_push_policy() {
        let mut value = valid();
        value["reviews"][1]["commit_id"] = json!("a".repeat(40));
        value["pullRequest"]["head"]["sha"] = json!("b".repeat(40));
        value["pullRequest"]["reviewDecision"] = Value::Null;
        value["pullRequest"]["mergeStateStatus"] = json!("BLOCKED");
        assert_eq!(decide(value.clone()).unwrap().status(), "alreadyValid");

        value["policy"]["requireLastPushApproval"] = json!(true);
        assert_eq!(
            decide(value.clone()).unwrap(),
            Decision::AssessmentRequired {
                anchor: Anchor {
                    review_id: "review-2".to_owned(),
                    source_commit: "a".repeat(40),
                    submitted_at: "2026-01-07T10:08:17Z".to_owned(),
                    rest_review_id: Some("2".to_owned()),
                },
                approval_event_id: "review-2".to_owned(),
            }
        );
        value["reviews"][1]["commit_id"] = value["pullRequest"]["head"]["sha"].clone();
        assert_eq!(decide(value).unwrap().status(), "alreadyValid");
    }

    #[test]
    fn last_push_policy_does_not_restore_missing_or_withdrawn_authority() {
        let mut value = valid();
        value["policy"]["requireLastPushApproval"] = json!(true);
        for state in ["CHANGES_REQUESTED", "PENDING"] {
            let mut changed = value.clone();
            later_review(&mut changed, state, "Independent human decision.");
            assert_eq!(decide(changed).unwrap().status(), "ineligible");
        }
        let mut no_prior = value.clone();
        no_prior["reviews"][1]["user"] = json!({"id": 99, "node_id": "user-99"});
        assert_eq!(decide(no_prior).unwrap(), Decision::NoPriorApproval);

        let mut removed = value;
        removed["timeline"].as_array_mut().unwrap().push(json!({
            "__typename": "ReviewRequestRemovedEvent", "id": "removed",
            "createdAt": "2026-01-09T01:00:00Z",
            "requestedReviewer": {"__typename": "User", "id": "user-42"}
        }));
        assert_eq!(decide(removed).unwrap().reason(), Some("reviewerRemoved"));

        let mut dismissed = fixture()["evidence"].clone();
        dismissed["policy"]["requireLastPushApproval"] = json!(true);
        dismissed["timeline"][2]["pullRequestCommit"] = Value::Null;
        assert_eq!(
            decide(dismissed).unwrap().reason(),
            Some("approvalDismissed")
        );
    }

    #[test]
    fn latest_provider_approval_supplies_the_baseline_under_last_push_policy() {
        for body in [
            "An ordinary approval.",
            "<!-- ss-autoreapprove malformed -->",
            "<!-- ss-autoreapprove {} --><!-- ss-autoreapprove {} -->",
        ] {
            let mut value = valid();
            value["policy"]["requireLastPushApproval"] = json!(true);
            later_review(&mut value, "APPROVED", body);
            value["reviews"][3]["commit_id"] = json!("b".repeat(40));
            value["pullRequest"]["head"]["sha"] = json!("b".repeat(40));
            assert_eq!(decide(value.clone()).unwrap().status(), "alreadyValid");

            value["pullRequest"]["head"]["sha"] = json!("d".repeat(40));
            assert_eq!(
                decide(value.clone()).unwrap(),
                Decision::AssessmentRequired {
                    anchor: Anchor {
                        review_id: "review-4".to_owned(),
                        source_commit: "b".repeat(40),
                        submitted_at: "2026-01-09T00:00:00Z".to_owned(),
                        rest_review_id: Some("4".to_owned()),
                    },
                    approval_event_id: "review-4".to_owned(),
                }
            );
            value["policy"]["requireLastPushApproval"] = json!(false);
            assert_eq!(decide(value).unwrap().status(), "alreadyValid");
        }
    }

    #[test]
    fn approval_evidence_requires_complete_policy_records() {
        for baseline in [valid(), fixture()["evidence"].clone()] {
            let mut missing = baseline.clone();
            missing.as_object_mut().unwrap().remove("policy");
            serde_json::from_value::<Evidence>(missing).unwrap_err();
            for policy in [
                Value::Null,
                json!({}),
                json!({"requireLastPushApproval": null}),
            ] {
                let mut malformed = baseline.clone();
                malformed["policy"] = policy;
                serde_json::from_value::<Evidence>(malformed).unwrap_err();
            }
        }
    }
    #[test]
    fn later_account_approval_replaces_prior_withdrawal_and_uses_its_own_source() {
        for prior in ["dismissed", "negative", "removed"] {
            let mut value = fixture()["evidence"].clone();
            if prior == "negative" {
                value["timeline"][2]["previousReviewState"] = json!("CHANGES_REQUESTED");
            } else if prior == "removed" {
                value["timeline"].as_array_mut().unwrap().push(json!({
                    "__typename": "ReviewRequestRemovedEvent", "id": "removal",
                    "createdAt": "2026-01-08T23:00:00Z",
                    "requestedReviewer": {"__typename": "User", "id": "user-42"}
                }));
            }
            later_review(
                &mut value,
                "APPROVED",
                "<!-- ss-autoreapprove malformed -->",
            );
            value["reviews"][3]["commit_id"] = json!("b".repeat(40));
            assert_eq!(
                decide(value.clone()).unwrap().approval_event_id(),
                Some("review-4")
            );

            value["reviews"][3]["state"] = json!("DISMISSED");
            let timeline_review = value["timeline"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|item| item["id"] == "review-4")
                .unwrap();
            timeline_review["state"] = json!("DISMISSED");
            value["timeline"].as_array_mut().unwrap().push(json!({
                "__typename": "ReviewDismissedEvent", "id": "dismissal-2",
                "createdAt": "2026-01-09T01:00:00Z", "previousReviewState": "APPROVED",
                "review": {"id": "review-4"}, "pullRequestCommit": {"commit": {"oid": "d".repeat(40)}}
            }));
            assert_eq!(
                decide(value).unwrap(),
                Decision::AssessmentRequired {
                    anchor: Anchor {
                        review_id: "review-4".to_owned(),
                        source_commit: "b".repeat(40),
                        submitted_at: "2026-01-09T00:00:00Z".to_owned(),
                        rest_review_id: Some("4".to_owned()),
                    },
                    approval_event_id: "review-4".to_owned(),
                }
            );
        }
    }

    #[test]
    fn another_accounts_approval_does_not_replace_owned_standing() {
        let mut value = fixture()["evidence"].clone();
        later_review(&mut value, "APPROVED", "Another account approved.");
        value["reviews"][3]["user"] = json!({"id": 99, "node_id": "user-99"});
        value["reviews"][3]["commit_id"] = json!("b".repeat(40));
        assert_eq!(
            decide(value).unwrap(),
            Decision::AssessmentRequired {
                anchor: Anchor {
                    review_id: "review-2".to_owned(),
                    source_commit: "a".repeat(40),
                    submitted_at: "2026-01-07T10:08:17Z".to_owned(),
                    rest_review_id: Some("2".to_owned()),
                },
                approval_event_id: "review-2".to_owned(),
            }
        );
    }

    #[test]
    fn later_approval_requires_provider_source_and_does_not_survive_withdrawal() {
        let mut value = valid();
        later_review(
            &mut value,
            "APPROVED",
            "<!-- ss-autoreapprove malformed -->",
        );
        for source in [Value::Null, json!("not-a-commit")] {
            let mut missing = value.clone();
            missing["reviews"][3]["commit_id"] = source;
            decide(missing).unwrap_err();
        }
        value["timeline"].as_array_mut().unwrap().push(json!({
            "__typename": "ReviewRequestRemovedEvent", "id": "removal",
            "createdAt": "2026-01-09T01:00:00Z",
            "requestedReviewer": {"__typename": "User", "id": "user-42"}
        }));
        assert_eq!(decide(value).unwrap().reason(), Some("reviewerRemoved"));
    }

    #[test]
    fn explicit_decisions_supersede_old_authority_but_comments_do_not() {
        for (state, status, id) in [
            ("APPROVED", "alreadyValid", Some("review-4")),
            ("COMMENTED", "alreadyValid", Some("review-2")),
            ("CHANGES_REQUESTED", "ineligible", None),
            ("PENDING", "ineligible", None),
        ] {
            let mut value = valid();
            later_review(&mut value, state, "An ordinary review.");
            let decision = decide(value).unwrap();
            assert_eq!(decision.status(), status);
            assert_eq!(decision.approval_event_id(), id);
        }
        let mut value = fixture()["evidence"].clone();
        later_review(&mut value, "APPROVED", "A new explicit approval.");
        assert_eq!(decide(value).unwrap().approval_event_id(), Some("review-4"));
    }

    #[test]
    fn omitted_comment_reviews_preserve_approval_standing_for_any_author() {
        let mut no_prior = valid();
        no_prior["reviews"][1]["user"]["id"] = json!(99);
        for baseline in [valid(), fixture()["evidence"].clone(), no_prior] {
            for owned in [true, false] {
                let mut value = baseline.clone();
                later_review(&mut value, "COMMENTED", "A comment is not a new decision.");
                if !owned {
                    value["reviews"][3]["user"] = json!({"id": 99, "node_id": "user-99"});
                }
                value["timeline"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|item| item["id"] != "review-4");
                assert_eq!(decide(value).unwrap(), decide(baseline.clone()).unwrap());
            }
        }
    }

    #[test]
    fn omitted_comments_cannot_hide_negative_pending_or_removed_standing() {
        for (state, expected) in [
            ("CHANGES_REQUESTED", "negativeDecision"),
            ("PENDING", "pendingHumanReview"),
        ] {
            let mut value = valid();
            later_review(&mut value, state, "A later human decision.");
            assert_eq!(decide(value).unwrap().reason(), Some(expected));
        }
        let mut value = valid();
        value["timeline"].as_array_mut().unwrap().push(json!({
            "__typename": "ReviewRequestRemovedEvent", "id": "removal",
            "createdAt": "2026-01-09T00:00:00Z",
            "requestedReviewer": {"__typename": "User", "id": "user-42"}
        }));
        assert_eq!(decide(value).unwrap().reason(), Some("reviewerRemoved"));
    }

    #[test]
    fn omitted_comments_still_require_valid_records_and_consistent_dismissals() {
        for (path, replacement) in [
            ("/reviews/0/user", Value::Null),
            ("/reviews/0/submitted_at", Value::Null),
            ("/reviews/0/submitted_at", json!("2027-01-01T00:00:00Z")),
            ("/reviews/0/body", Value::Null),
            ("/reviews/0/state", json!("UNKNOWN")),
        ] {
            let mut value = valid();
            value["timeline"].as_array_mut().unwrap().remove(0);
            *value.pointer_mut(path).unwrap() = replacement;
            decide(value).unwrap_err();
        }
        let mut value = valid();
        value["timeline"].as_array_mut().unwrap().remove(0);
        value["timeline"].as_array_mut().unwrap().push(json!({
            "__typename": "ReviewDismissedEvent", "id": "dismissal-comment",
            "createdAt": "2026-01-09T00:00:00Z", "previousReviewState": "COMMENTED",
            "review": {"id": "review-1"}, "pullRequestCommit": null
        }));
        decide(value).unwrap_err();
    }

    #[test]
    fn required_review_joins_report_ids_states_endpoints_and_pagination() {
        for state in ["APPROVED", "CHANGES_REQUESTED", "DISMISSED", "UNKNOWN"] {
            let mut value = fixture()["evidence"].clone();
            value["reviews"][1]["state"] = json!(state);
            value["timeline"].as_array_mut().unwrap().remove(1);
            decide(value).unwrap_err();
        }
        let mut mismatched_comment = valid();
        later_review(
            &mut mismatched_comment,
            "COMMENTED",
            "A provider comment with conflicting evidence.",
        );
        mismatched_comment["timeline"][4]["state"] = json!("APPROVED");
        decide(mismatched_comment).unwrap_err();
        let mut value = valid();
        value["timeline"][0]["state"] = json!("APPROVED");
        decide(value).unwrap_err();
    }

    #[test]
    fn timeline_only_and_pending_nodes_do_not_become_missing_comment_exceptions() {
        for state in ["COMMENTED", "APPROVED", "CHANGES_REQUESTED", "PENDING"] {
            let mut value = valid();
            value["timeline"].as_array_mut().unwrap().push(json!({
                "__typename": "PullRequestReview", "id": "orphan", "state": state
            }));
            decide(value).unwrap_err();
        }
        let mut value = valid();
        value["reviews"][1]["state"] = json!("PENDING");
        decide(value).unwrap_err();
    }

    #[test]
    fn dismissal_join_failures_report_the_related_review_and_events() {
        let mut missing = fixture()["evidence"].clone();
        missing["timeline"].as_array_mut().unwrap().remove(2);
        decide(missing).unwrap_err();

        let mut orphan = fixture()["evidence"].clone();
        orphan["reviews"].as_array_mut().unwrap().remove(1);
        orphan["timeline"].as_array_mut().unwrap().remove(1);
        decide(orphan).unwrap_err();

        let mut repeated = fixture()["evidence"].clone();
        let mut dismissal = repeated["timeline"][2].clone();
        dismissal["id"] = json!("dismissal-duplicate");
        repeated["timeline"].as_array_mut().unwrap().push(dismissal);
        decide(repeated).unwrap_err();
    }

    #[test]
    fn null_causes_and_removals_cannot_restore_old_authority() {
        let mut value = fixture()["evidence"].clone();
        value["timeline"][2]["pullRequestCommit"] = Value::Null;
        // Dismissal removes approval authority unless the service proves source-change invalidation.
        assert_eq!(
            decide(value).unwrap(),
            Decision::Ineligible {
                reason: "approvalDismissed".to_owned(),
            }
        );
        let mut value = valid();
        value["timeline"].as_array_mut().unwrap().push(json!({
            "__typename": "ReviewRequestRemovedEvent", "id": "removal-1",
            "createdAt": "2026-01-09T00:00:00Z",
            "requestedReviewer": {"__typename": "User", "id": "user-42"}
        }));
        assert_eq!(decide(value).unwrap().reason(), Some("reviewerRemoved"));
    }

    #[test]
    fn dismissal_cannot_fall_back_to_an_older_approval_or_cancel_a_newer_one() {
        let mut value = valid();
        later_review(&mut value, "APPROVED", "A newer independent approval.");
        value["reviews"][3]["state"] = json!("DISMISSED");
        value["timeline"][4]["state"] = json!("DISMISSED");
        value["timeline"].as_array_mut().unwrap().push(json!({
            "__typename": "ReviewDismissedEvent", "id": "dismissal-2",
            "createdAt": "2026-01-09T01:00:00Z", "previousReviewState": "APPROVED",
            "review": {"id": "review-4"}, "pullRequestCommit": null
        }));
        assert_eq!(
            decide(value).unwrap(),
            Decision::Ineligible {
                reason: "approvalDismissed".to_owned(),
            }
        );
        let mut value = fixture()["evidence"].clone();
        later_review(&mut value, "APPROVED", "A newer independent approval.");
        value["timeline"][2]["createdAt"] = json!("2026-01-09T01:00:00Z");
        value["timeline"][2]["pullRequestCommit"] = Value::Null;
        assert_eq!(decide(value).unwrap().approval_event_id(), Some("review-4"));
        let mut value = fixture()["evidence"].clone();
        value["timeline"][2]["previousReviewState"] = json!("CHANGES_REQUESTED");
        value["timeline"][2]["pullRequestCommit"] = Value::Null;
        assert_eq!(decide(value).unwrap().reason(), Some("negativeDecision"));
    }

    #[test]
    fn missing_nullable_fields_do_not_mean_unknown_values() {
        for property in ["pullRequestCommit", "review"] {
            let mut value = fixture()["evidence"].clone();
            value["timeline"][2]
                .as_object_mut()
                .unwrap()
                .remove(property);
            decide(value).unwrap_err();
        }
        let mut value = valid();
        value["pullRequest"]["head"]["repo"] = Value::Null;
        decide(value).unwrap_err();
        let mut value = valid();
        value["reviews"][1]["user"]["node_id"] = json!("");
        decide(value).unwrap_err();
    }

    #[test]
    fn incomplete_or_contradictory_service_history_is_not_an_empty_approval_result() {
        let original = fixture()["evidence"].clone();
        for (path, replacement) in [
            ("/reviews/1/node_id", json!("missing-review")),
            ("/reviews/1/commit_id", json!("not-a-commit")),
            ("/reviews/1/user", Value::Null),
            ("/reviews/1/state", json!("APPROVED")),
            ("/timeline/2/previousReviewState", json!("PENDING")),
            ("/timeline/2/review", Value::Null),
            ("/timeline/2/pullRequestCommit", json!({})),
            ("/timeline/2/createdAt", json!("2027-01-01T00:00:00Z")),
            ("/pullRequest/base/repo/id", json!(999)),
            ("/comments/0/updated_at", json!("2020-01-01T00:00:00Z")),
        ] {
            let mut value = original.clone();
            *value.pointer_mut(path).unwrap() = replacement;
            decide(value).unwrap_err();
        }
        let mut value = original;
        let duplicate = value["timeline"][2].clone();
        value["timeline"].as_array_mut().unwrap().push(duplicate);
        decide(value).unwrap_err();
    }

    #[test]
    fn ordering_and_identity_gaps_remain_explicit() {
        let mut value = valid();
        later_review(&mut value, "APPROVED", "Ordinary approval.");
        value["reviews"][3]["submitted_at"] = value["reviews"][1]["submitted_at"].clone();
        decide(value).unwrap_err();
        let mut value = valid();
        value["reviews"][1]["user"]["id"] = json!(900);
        assert_eq!(decide(value).unwrap(), Decision::NoPriorApproval);
        let mut value = valid();
        value["reviews"][1]["state"] = json!("CHANGES_REQUESTED");
        value["timeline"][1]["state"] = json!("CHANGES_REQUESTED");
        assert_eq!(decide(value).unwrap().reason(), Some("negativeDecision"));
    }

    #[test]
    fn bounded_record_mutations_cannot_create_valid_approval_evidence() {
        let original = valid();
        let paths = [
            "/reviews/1/node_id",
            "/reviews/1/user/id",
            "/reviews/1/user/node_id",
            "/reviews/1/commit_id",
            "/timeline/1/state",
            "/pullRequest/base/repo/id",
        ];
        // Fresh seeds vary bounded malformed values without relying on execution duration.
        for _ in 0..8 {
            for byte in Uuid::new_v4().as_bytes() {
                let index = usize::from(*byte);
                let mut value = original.clone();
                *value.pointer_mut(paths[index % paths.len()]).unwrap() =
                    [Value::Null, json!([]), json!(false)][index % 3].clone();
                assert!(!decide(value).is_ok_and(|decision| decision.status() == "alreadyValid"));
            }
        }
    }
}
