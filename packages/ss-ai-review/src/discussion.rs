//! Model-visible discussion is separate from retained approval authority.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use ohno::AppError;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::ado_approval::Evidence as AdoEvidence;
use crate::approval::Evidence;
use crate::error::fail;
use crate::github_approval::{Evidence as GitHubEvidence, commit};
use crate::json::{array, field, identifier, nullable_field, text};

/// Identifies incompatible semantic discussion projection contracts.
const SCHEMA_VERSION: u32 = 2;

/// Binds the interpretation of discussion without exposing authority bookkeeping.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    schema_version: u32,
    #[serde(flatten)]
    discussion: Discussion,
}

/// Provider-shaped locations preserve absent/null coordinates and historical context.
///
/// Ordered record maps keep dynamic objects sorted while the typed envelope keeps
/// its declared serialization order, independently of context's JSON features.
#[derive(Serialize)]
#[serde(tag = "platform", rename_all = "camelCase")]
enum Discussion {
    GitHub {
        #[serde(rename = "pullRequest")]
        pull_request: BTreeMap<String, Value>,
        reviews: Vec<BTreeMap<String, Value>>,
        comments: Vec<BTreeMap<String, Value>>,
        #[serde(rename = "reviewComments")]
        review_comments: Vec<BTreeMap<String, Value>>,
        hunks: BTreeMap<String, String>,
    },
    AzureDevOps {
        #[serde(rename = "pullRequest")]
        pull_request: BTreeMap<String, Value>,
        #[serde(rename = "sourceCommit")]
        source_commit: String,
        #[serde(rename = "iterationCommits")]
        iteration_commits: BTreeMap<String, String>,
        threads: Vec<BTreeMap<String, Value>>,
    },
}

/// Selects complete semantic discussion from an immutable provider observation.
pub(crate) fn render(evidence: &Evidence, account: &str) -> Result<String, AppError> {
    let discussion = match evidence {
        Evidence::GitHub(GitHubEvidence::History {
            pull_request,
            reviews,
            comments,
            review_comments,
            ..
        }) => github(pull_request, reviews, comments, review_comments, account)?,
        Evidence::AzureDevOps(AdoEvidence::History {
            pull_request,
            source_commit,
            iterations,
            threads,
            ..
        }) => ado(pull_request, source_commit, iterations, threads, account)?,
        Evidence::GitHub(GitHubEvidence::State { .. })
        | Evidence::AzureDevOps(AdoEvidence::State { .. }) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Assessment discussion requires complete history evidence",
            ));
        }
    };
    // The version identifies the projection contract, independently of provider/run schemas.
    Ok(serde_json::to_string(&Document {
        schema_version: SCHEMA_VERSION,
        discussion,
    })?)
}

/// Removes authority reconstruction while retaining every review and comment body.
fn github(
    pr: &Value,
    reviews: &[Value],
    comments: &[Value],
    inline: &[Value],
    account: &str,
) -> Result<Discussion, AppError> {
    nullable_text(nullable_field(pr, "body")?)?;
    let mut pull_request = project(pr, &["number", "title", "body", "user", "head"])?;
    identity(&mut pull_request, "user", &["id", "type"])?;
    if let Some(head) = pull_request.get_mut("head") {
        *head = Value::Object(project(head, &["sha", "ref"])?.into_iter().collect());
    }
    let reviews = reviews
        .iter()
        .map(|review| {
            identifier(field(review, "id")?)?;
            text(field(review, "body")?)?;
            let mut review = project(
                review,
                &["id", "state", "submitted_at", "body", "commit_id", "user"],
            )?;
            identity(&mut review, "user", &["id", "type"])?;
            authorship(&mut review, "user", account)?;
            Ok(review)
        })
        .collect::<Result<_, AppError>>()?;
    let mut hunks = BTreeMap::new();
    let comments = github_comments(comments, &mut hunks, account)?;
    let review_comments = github_comments(inline, &mut hunks, account)?;
    Ok(Discussion::GitHub {
        pull_request,
        reviews,
        comments,
        review_comments,
        hunks,
    })
}

/// Shares only exact excerpt text; each comment keeps its own location and revision.
fn github_comments(
    comments: &[Value],
    hunks: &mut BTreeMap<String, String>,
    account: &str,
) -> Result<Vec<BTreeMap<String, Value>>, AppError> {
    comments
        .iter()
        .map(|comment| {
            identifier(field(comment, "id")?)?;
            text(field(comment, "body")?)?;
            let mut comment = project(
                comment,
                &[
                    "id",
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
            )?;
            identity(&mut comment, "user", &["id", "type"])?;
            authorship(&mut comment, "user", account)?;
            if let Some(hunk) = comment.remove("diff_hunk") {
                let reference = match hunk {
                    Value::Null => Value::Null,
                    Value::String(hunk) => {
                        let digest = format!("{:x}", Sha256::digest(hunk.as_bytes()));
                        if let Some(existing) = hunks.get(&digest) {
                            if existing != &hunk {
                                return Err(fail(
                                    ss_ai_runtime::ErrorKind::InvalidState,
                                    "Discussion hunk digest collision",
                                ));
                            }
                        } else {
                            hunks.insert(digest.clone(), hunk);
                        }
                        Value::String(digest)
                    }
                    _ => {
                        return Err(fail(
                            ss_ai_runtime::ErrorKind::Service,
                            "Discussion hunk must be text or null",
                        ));
                    }
                };
                comment.insert("hunkReference".to_owned(), reference);
            }
            Ok(comment)
        })
        .collect()
}

/// Thread context remains semantic evidence; vote/policy reconstruction does not.
fn ado(
    pr: &Value,
    source: &str,
    iterations: &[Value],
    threads: &[Value],
    account: &str,
) -> Result<Discussion, AppError> {
    let mut pull_request = project(
        pr,
        &[
            "pullRequestId",
            "title",
            "description",
            "createdBy",
            "sourceRefName",
        ],
    )?;
    identity(
        &mut pull_request,
        "createdBy",
        &["id", "isContainer", "inactive", "isDeletedInOrigin"],
    )?;
    let threads = threads
        .iter()
        .map(|thread| {
            identifier(field(thread, "id")?)?;
            let mut projected = project(
                thread,
                &[
                    "id",
                    "status",
                    "isDeleted",
                    "publishedDate",
                    "threadContext",
                    "pullRequestThreadContext",
                ],
            )?;
            // Deleted tombstones may omit comments; surviving threads require the collection.
            if thread.get("comments").is_some()
                || thread.get("isDeleted") != Some(&Value::Bool(true))
            {
                let comments = array(field(thread, "comments")?)?
                    .iter()
                    .map(|comment| {
                        ado_comment(
                            comment,
                            thread.get("isDeleted") == Some(&Value::Bool(true)),
                            account,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                projected.insert("comments".to_owned(), serde_json::to_value(comments)?);
            }
            if let Some(kind) = thread.pointer("/properties/CodeReviewThreadType") {
                let mut kind = kind.clone();
                kind.sort_all_objects();
                projected.insert("threadType".to_owned(), kind);
            }
            Ok(projected)
        })
        .collect::<Result<_, AppError>>()?;
    Ok(Discussion::AzureDevOps {
        pull_request,
        source_commit: source.to_owned(),
        iteration_commits: ado_iterations(iterations)?,
        threads,
    })
}

/// Resolves historical inline coordinates without exposing iteration bookkeeping.
fn ado_iterations(iterations: &[Value]) -> Result<BTreeMap<String, String>, AppError> {
    let mut commits = BTreeMap::new();
    for iteration in iterations {
        let id = field(iteration, "id")?
            .as_u64()
            .and_then(NonZeroU64::new)
            .ok_or_else(|| {
                fail(
                    ss_ai_runtime::ErrorKind::Service,
                    "Invalid discussion iteration identifier",
                )
            })?;
        let source = text(field(field(iteration, "sourceRefCommit")?, "commitId")?)?;
        commit(source)?;
        if commits.insert(id.to_string(), source.to_owned()).is_some() {
            return Err(fail(
                ss_ai_runtime::ErrorKind::Service,
                "Repeated discussion iteration identifier",
            ));
        }
    }
    Ok(commits)
}

/// Preserves human replies even when they share a thread with a service event.
fn ado_comment(
    comment: &Value,
    deleted_thread: bool,
    account: &str,
) -> Result<BTreeMap<String, Value>, AppError> {
    let deleted = deleted_thread || comment.get("isDeleted") == Some(&Value::Bool(true));
    // Provider tombstones can omit removed identifiers as well as their bodies.
    if !deleted {
        identifier(field(comment, "id")?)?;
    }
    let requires_content =
        !deleted && comment.get("commentType").and_then(Value::as_str) != Some("system");
    if requires_content {
        text(field(comment, "content")?)?;
    } else if let Some(content) = comment.get("content") {
        nullable_text(content)?;
    }
    let mut comment = project(
        comment,
        &[
            "id",
            "parentCommentId",
            "author",
            "content",
            "publishedDate",
            "lastContentUpdatedDate",
            "lastUpdatedDate",
            "isDeleted",
            "commentType",
        ],
    )?;
    identity(
        &mut comment,
        "author",
        &["id", "isContainer", "inactive", "isDeletedInOrigin"],
    )?;
    authorship(&mut comment, "author", account)?;
    Ok(comment)
}

/// Distinguishes reviewer-owned records from unknown deleted-actor attribution.
fn authorship(
    record: &mut BTreeMap<String, Value>,
    name: &str,
    account: &str,
) -> Result<(), AppError> {
    let authored = match record.get(name).filter(|author| !author.is_null()) {
        Some(author) => match author.get("id") {
            Some(id) => {
                let id = identifier(id)?;
                Value::Bool(id.eq_ignore_ascii_case(account))
            }
            None => Value::Null,
        },
        None => Value::Null,
    };
    record.insert("isAuthoredBySelf".to_owned(), authored);
    Ok(())
}

/// Keeps provider-shaped optional fields without inventing missing text or records.
fn project(value: &Value, fields: &[&str]) -> Result<BTreeMap<String, Value>, AppError> {
    let object = value.as_object().ok_or_else(|| {
        fail(
            ss_ai_runtime::ErrorKind::Service,
            "Discussion record must be an object",
        )
    })?;
    for name in ["title", "description"] {
        if let Some(value) = object.get(name) {
            nullable_text(value)?;
        }
    }
    Ok(object
        .iter()
        .filter(|(name, _)| fields.contains(&name.as_str()))
        .map(|(name, value)| {
            // Copied nested locations are dynamic objects too, not opaque text.
            let mut value = value.clone();
            value.sort_all_objects();
            (name.clone(), value)
        })
        .collect())
}

/// Stable identity and provider type retain attribution without profile decoration.
fn identity(
    record: &mut BTreeMap<String, Value>,
    name: &str,
    fields: &[&str],
) -> Result<(), AppError> {
    if let Some(value) = record.get_mut(name)
        && !value.is_null()
    {
        *value = Value::Object(project(value, fields)?.into_iter().collect());
    }
    Ok(())
}

/// Explicit null text stays distinct from a missing provider field.
fn nullable_text(value: &Value) -> Result<(), AppError> {
    if !value.is_null() {
        text(value)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        reason = "Tests use bounded synthetic records and volume counters"
    )]

    use serde_json::{Value, json};

    use super::render;
    use crate::approval::Evidence;

    /// Fixture history remains complete while each test varies only discussion.
    fn github() -> Value {
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/fixtures/github-approval.json")).unwrap();
        json!({"platform": "gitHub", "observation": fixture["evidence"]})
    }

    /// A mixed service/human thread exercises semantic content independently of vote authority.
    fn ado() -> Value {
        json!({
            "platform": "azureDevOps",
            "observation": {
                "scope": "history", "sourceCommit": "b".repeat(40),
                "pullRequest": {"pullRequestId": 1, "title": "Requirements", "description": "Full description",
                    "createdBy": {"id": "author", "displayName": "profile"},
                    "sourceRefName": "refs/heads/topic", "repository": {"id": "authority-only"}},
                "reviewers": [], "policies": [], "evaluations": [],
                "iterations": [
                    {"id": 1, "sourceRefCommit": {"commitId": "a".repeat(40)}, "createdDate": "earlier"},
                    {"id": 2, "sourceRefCommit": {"commitId": "b".repeat(40)}, "createdDate": "later"}
                ],
                "threads": [{
                    "id": 1, "status": "pending", "isDeleted": false, "publishedDate": "captured-time",
                    "threadContext": {"filePath": "/src/file.rs", "rightFileStart": {"line": 8, "offset": 1}},
                    "pullRequestThreadContext": {"iterationContext": {"firstComparingIteration": 1, "secondComparingIteration": 2}},
                    "properties": {"CodeReviewThreadType": {"$type": "System.String", "$value": "VoteUpdate"},
                        "CodeReviewVoteResult": {"$type": "System.String", "$value": "10"}},
                    "identities": {"1": {"id": "authority-only"}},
                    "comments": [
                        {"id": 1, "commentType": "system", "author": {"displayName": "service"}},
                        {"id": 2, "parentCommentId": 1, "commentType": "text", "content": "Human objection remains.",
                            "author": {"id": "human", "isContainer": false, "displayName": "profile"},
                            "publishedDate": "created", "lastContentUpdatedDate": "edited"},
                        {"id": 3, "parentCommentId": 2, "commentType": "text", "isDeleted": true, "content": null}
                    ]
                }, {"id": 2, "isDeleted": true}]
            }
        })
    }

    fn project(value: &Value) -> Value {
        let evidence: Evidence = serde_json::from_value(value.clone()).unwrap();
        serde_json::from_str(&render(&evidence, "42").unwrap()).unwrap()
    }

    /// Keeps ownership assertions separate from the discussion-shape coverage.
    fn assert_github_authorship(result: &Value) {
        assert_eq!(result["reviews"][0]["isAuthoredBySelf"], false);
        assert_eq!(result["reviews"][1]["isAuthoredBySelf"], true);
        assert_eq!(result["reviews"][2]["isAuthoredBySelf"], false);
        assert_eq!(result["comments"][0]["isAuthoredBySelf"], Value::Null);
        assert_eq!(result["reviewComments"][0]["isAuthoredBySelf"], true);
        assert_eq!(result["reviewComments"][1]["isAuthoredBySelf"], false);
        assert_eq!(result["reviewComments"][2]["isAuthoredBySelf"], Value::Null);
    }

    #[test]
    fn discussion_bytes_keep_typed_envelopes_and_sorted_dynamic_records() {
        let mut github = github();
        github["observation"]["pullRequest"] = serde_json::from_str(
            r#"{"user":{"type":"User","id":9},"number":1,"title":"Title","head":{"sha":"source","ref":"topic"},"body":"Body"}"#,
        )
        .unwrap();
        github["observation"]["reviews"] = json!([]);
        github["observation"]["comments"] = json!([]);
        github["observation"]["reviewComments"] = serde_json::from_str(
            r#"[{"user":{"type":"User","id":9},"id":1,"diff_hunk":"","body":"Comment"}]"#,
        )
        .unwrap();
        let mut ado = ado();
        ado["observation"]["pullRequest"] = serde_json::from_str(
            r#"{"title":"Title","pullRequestId":1,"createdBy":{"isContainer":false,"id":"author"},"description":"Body"}"#,
        )
        .unwrap();
        ado["observation"]["sourceCommit"] = json!("source");
        ado["observation"]["iterations"] = json!([]);
        ado["observation"]["threads"] = serde_json::from_str(
            r#"[{"threadContext":{"rightFileStart":{"offset":1,"line":2},"filePath":"/a"},"properties":{"CodeReviewThreadType":{"$value":"VoteUpdate","$type":"System.String"}},"id":1,"comments":[{"parentCommentId":0,"id":1,"content":"Comment","author":{"isContainer":false,"id":"author"}}]}]"#,
        )
        .unwrap();
        for (original, expected) in [
            (
                github,
                concat!(
                    "{\"schemaVersion\":2,\"platform\":\"gitHub\",",
                    "\"pullRequest\":{\"body\":\"Body\",\"head\":{\"ref\":\"topic\",\"sha\":\"source\"},",
                    "\"number\":1,\"title\":\"Title\",\"user\":{\"id\":9,\"type\":\"User\"}},",
                    "\"reviews\":[],\"comments\":[],\"reviewComments\":[{\"body\":\"Comment\",",
                    "\"hunkReference\":\"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\",",
                    "\"id\":1,\"isAuthoredBySelf\":false,\"user\":{\"id\":9,\"type\":\"User\"}}],",
                    "\"hunks\":{\"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\":\"\"}}"
                ),
            ),
            (
                ado,
                concat!(
                    "{\"schemaVersion\":2,\"platform\":\"azureDevOps\",",
                    "\"pullRequest\":{\"createdBy\":{\"id\":\"author\",\"isContainer\":false},",
                    "\"description\":\"Body\",\"pullRequestId\":1,\"title\":\"Title\"},",
                    "\"sourceCommit\":\"source\",\"iterationCommits\":{},\"threads\":[{",
                    "\"comments\":[{\"author\":{\"id\":\"author\",\"isContainer\":false},",
                    "\"content\":\"Comment\",\"id\":1,\"isAuthoredBySelf\":false,",
                    "\"parentCommentId\":0}],\"id\":1,",
                    "\"threadContext\":{\"filePath\":\"/a\",\"rightFileStart\":{\"line\":2,\"offset\":1}},",
                    "\"threadType\":{\"$type\":\"System.String\",\"$value\":\"VoteUpdate\"}}]}"
                ),
            ),
        ] {
            let evidence: Evidence = serde_json::from_value(original).unwrap();
            let before = serde_json::to_string(&evidence).unwrap();
            assert_eq!(render(&evidence, "42").unwrap(), expected);
            assert_eq!(serde_json::to_string(&evidence).unwrap(), before);
        }
    }

    #[test]
    fn github_projection_keeps_bodies_authors_locations_and_exact_shared_hunks() {
        let mut original = github();
        original["observation"]["pullRequest"]["title"] = json!("Requirement in title");
        let hunk = "@@ -1 +1 @@\n-old\n+intermediate";
        original["observation"]["reviewComments"] = json!([
            {"id": 10, "body": "Human objection", "user": {"id": 42, "type": "User", "login": "profile"},
                "path": "old.rs", "diff_hunk": hunk, "commit_id": "b".repeat(40), "original_commit_id": "a".repeat(40),
                "line": null, "original_line": 1, "side": "RIGHT", "pull_request_review_id": 1},
            {"id": 11, "body": "[Copilot speaking] Reply", "in_reply_to_id": 10, "user": {"id": 99, "type": "User"},
                "path": "other.rs", "diff_hunk": hunk, "commit_id": "c".repeat(40), "line": 2, "side": "LEFT"},
            {"id": 12, "body": "Another concern", "diff_hunk": hunk.replace("old", "Old")}
        ]);
        let before = original.clone();
        let result = project(&original);
        assert_eq!(original, before);
        assert_eq!(result["schemaVersion"], 2);
        assert_eq!(result["platform"], "gitHub");
        assert_eq!(
            result["pullRequest"]["body"],
            original["observation"]["pullRequest"]["body"]
        );
        assert_eq!(result["pullRequest"]["title"], "Requirement in title");
        assert_eq!(result["reviews"].as_array().unwrap().len(), 3);
        for (review, original) in result["reviews"]
            .as_array()
            .unwrap()
            .iter()
            .zip(original["observation"]["reviews"].as_array().unwrap())
        {
            for field in ["id", "state", "body", "submitted_at", "commit_id"] {
                assert_eq!(review[field], original[field]);
            }
            assert_eq!(review["user"]["id"], original["user"]["id"]);
            assert!(review.get("node_id").is_none());
        }
        assert_eq!(
            result["comments"][0]["body"],
            original["observation"]["comments"][0]["body"]
        );
        assert_eq!(result["hunks"].as_object().unwrap().len(), 2);
        assert_eq!(
            result["reviewComments"][0]["hunkReference"],
            result["reviewComments"][1]["hunkReference"]
        );
        assert_ne!(
            result["reviewComments"][0]["hunkReference"],
            result["reviewComments"][2]["hunkReference"]
        );
        for (comment, original) in result["reviewComments"].as_array().unwrap().iter().zip(
            original["observation"]["reviewComments"]
                .as_array()
                .unwrap(),
        ) {
            for field in [
                "id",
                "body",
                "path",
                "line",
                "original_line",
                "side",
                "in_reply_to_id",
                "commit_id",
                "original_commit_id",
                "pull_request_review_id",
            ] {
                assert_eq!(comment.get(field), original.get(field));
            }
            assert_eq!(
                result["hunks"][comment["hunkReference"].as_str().unwrap()],
                original["diff_hunk"]
            );
            assert_eq!(comment["user"]["id"], original["user"]["id"]);
            assert_eq!(comment["user"]["type"], original["user"]["type"]);
        }
        assert_github_authorship(&result);
        assert!(result.get("timeline").is_none());
        assert!(result.get("policy").is_none());
        assert!(!result.to_string().contains("profile"));
    }

    #[test]
    fn ado_projection_keeps_human_replies_pending_context_and_tombstones() {
        let original = ado();
        let result = project(&original);
        assert_eq!(result["platform"], "azureDevOps");
        assert_eq!(result["sourceCommit"], "b".repeat(40));
        assert_eq!(
            result["iterationCommits"],
            json!({"1": "a".repeat(40), "2": "b".repeat(40)})
        );
        assert_eq!(result["pullRequest"]["description"], "Full description");
        for (thread, original) in result["threads"]
            .as_array()
            .unwrap()
            .iter()
            .zip(original["observation"]["threads"].as_array().unwrap())
        {
            for field in [
                "id",
                "status",
                "isDeleted",
                "publishedDate",
                "threadContext",
                "pullRequestThreadContext",
            ] {
                assert_eq!(thread.get(field), original.get(field));
            }
        }
        let comments = &result["threads"][0]["comments"];
        assert_eq!(
            comments[0],
            json!({"id": 1, "commentType": "system", "author": {}, "isAuthoredBySelf": null})
        );
        assert_eq!(comments[1]["content"], "Human objection remains.");
        assert_eq!(comments[1]["parentCommentId"], 1);
        assert_eq!(
            comments[1]["author"],
            json!({"id": "human", "isContainer": false})
        );
        assert_eq!(comments[1]["lastContentUpdatedDate"], "edited");
        assert_eq!(comments[1]["isAuthoredBySelf"], false);
        assert_eq!(comments[2]["isDeleted"], true);
        assert_eq!(comments[2]["content"], Value::Null);
        assert_eq!(comments[2]["isAuthoredBySelf"], Value::Null);
        assert!(result["threads"][1].get("comments").is_none());
        assert_eq!(result["threads"][0]["threadType"]["$value"], "VoteUpdate");
        assert!(!result.to_string().contains("authority-only"));
        assert!(!result.to_string().contains("profile"));
        assert!(result.get("policies").is_none());
        assert!(result.get("reviewers").is_none());

        let mut owned = original;
        owned["observation"]["threads"][0]["comments"][1]["author"]["id"] = json!("42");
        let owned = project(&owned);
        assert_eq!(owned["threads"][0]["comments"][1]["isAuthoredBySelf"], true);
    }

    #[test]
    fn deleted_comment_tombstones_preserve_absent_identifiers() {
        for deleted in [
            json!({"id": "deleted-thread", "isDeleted": true,
                "comments": [{"commentType": "system", "author": {"id": "author"}}]}),
            json!({"id": "live-thread", "status": "pending",
                "comments": [{"isDeleted": true, "commentType": "text"}]}),
        ] {
            let mut original = ado();
            original["observation"]["threads"] = json!([deleted.clone()]);
            let result = project(&original);
            let comment = &result["threads"][0]["comments"][0];
            for (field, expected) in deleted["comments"][0].as_object().unwrap() {
                assert_eq!(comment.get(field), Some(expected));
            }
            assert!(comment.get("id").is_none());
            let expected_authorship = if deleted["comments"][0].get("author").is_some() {
                json!(false)
            } else {
                Value::Null
            };
            assert_eq!(comment["isAuthoredBySelf"], expected_authorship);
        }
        let mut original = ado();
        original["observation"]["threads"][0]["comments"][1]
            .as_object_mut()
            .unwrap()
            .remove("id");
        render(&serde_json::from_value(original).unwrap(), "42").unwrap_err();
    }

    #[test]
    fn malformed_or_incomplete_discussion_never_becomes_empty_evidence() {
        let mut missing = github();
        missing["observation"]
            .as_object_mut()
            .unwrap()
            .remove("reviewComments");
        serde_json::from_value::<Evidence>(missing).unwrap_err();
        for (mut value, path, replacement) in [
            (github(), "/observation/comments/0/body", json!(null)),
            (github(), "/observation/reviews/0/body", json!(42)),
            (ado(), "/observation/threads/0/comments", json!(null)),
            (
                ado(),
                "/observation/iterations/0/sourceRefCommit/commitId",
                json!(null),
            ),
            (ado(), "/observation/iterations/1/id", json!(1)),
            (
                ado(),
                "/observation/threads/0/comments/1/content",
                json!(null),
            ),
            (
                ado(),
                "/observation/threads/0/comments/1/author/id",
                json!(false),
            ),
        ] {
            *value.pointer_mut(path).unwrap() = replacement;
            let evidence: Evidence = serde_json::from_value(value).unwrap();
            render(&evidence, "42").unwrap_err();
        }
        let mut invalid_hunk = github();
        invalid_hunk["observation"]["reviewComments"] =
            json!([{"id": 10, "body": "Objection", "diff_hunk": false}]);
        render(&serde_json::from_value(invalid_hunk).unwrap(), "42").unwrap_err();
        for platform in ["gitHub", "azureDevOps"] {
            let evidence: Evidence = serde_json::from_value(json!({
                "platform": platform, "observation": {"scope": "state", "pullRequest": {}}
            }))
            .unwrap();
            render(&evidence, "42").unwrap_err();
        }
    }

    #[test]
    fn repeated_hunks_reduce_total_document_volume_without_filtering_comments() {
        // Repeated excerpts dominate short comments so the assertion detects accidental expansion.
        let hunk = "@@ -1 +1 @@\n-old\n+new\n".repeat(512);
        let mut original = github();
        original["observation"]["reviewComments"] =
            json!((1..=64).map(|id| json!({
            "id": id, "body": format!("Objection {id}"), "path": format!("file-{id}.rs"),
            "diff_hunk": hunk, "line": id
        })).collect::<Vec<_>>());
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let compact = render(&evidence, "42").unwrap();
        let result: Value = serde_json::from_str(&compact).unwrap();
        assert_eq!(result["reviewComments"].as_array().unwrap().len(), 64);
        assert_eq!(result["hunks"].as_object().unwrap().len(), 1);
        assert_eq!(
            result["hunks"]
                .as_object()
                .unwrap()
                .values()
                .next()
                .unwrap(),
            &hunk
        );
        assert!(compact.len() * 10 < serde_json::to_string_pretty(&evidence).unwrap().len());
        assert_eq!(render(&evidence, "42").unwrap(), compact);
    }
}
