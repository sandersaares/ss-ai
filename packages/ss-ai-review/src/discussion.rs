//! Model-visible discussion is separate from retained approval authority.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::num::NonZeroU64;

use jiff::Timestamp;
use ohno::AppError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};
use ss_ai_assessment::{
    ChronologyExclusionDiagnostic, Inventory, SELF_AUTHORED_REQUEST_SCHEMA_VERSION,
    SelfAuthoredRequest, SelfAuthoredRequestDocument, SelfAuthoredRequestKind,
};
use ss_ai_git::PostAnchorCommit;

use crate::ado_approval::Evidence as AdoEvidence;
use crate::approval::Evidence;
use crate::clock::timestamp;
use crate::error::fail;
use crate::github_approval::{Evidence as GitHubEvidence, commit};
use crate::renewal::Anchor;

/// Identifies incompatible semantic discussion projection contracts.
const SCHEMA_VERSION: u32 = 3;

/// Binds the interpretation of discussion without exposing authority bookkeeping.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    schema_version: u32,
    #[serde(flatten)]
    discussion: Discussion,
}

/// Provider identifier retained in its exact numeric or textual representation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum ProviderId {
    Number(u64),
    Text(String),
}

/// Distinguishes provider omission from an explicit null coordinate.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum OptionalProviderValue<T> {
    /// The provider omitted this coordinate.
    #[default]
    Missing,
    /// The provider explicitly supplied a null coordinate.
    Null,
    /// The provider supplied one concrete coordinate.
    Value(T),
}

impl<T> OptionalProviderValue<T> {
    /// Returns a concrete coordinate while discarding the provider's null marker.
    fn value(&self) -> Option<&T> {
        match self {
            Self::Value(value) => Some(value),
            Self::Null | Self::Missing => None,
        }
    }

    /// Serde uses this to omit only fields absent from the provider projection.
    fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

impl<'de, T> Deserialize<'de> for OptionalProviderValue<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(match Option::<T>::deserialize(deserializer)? {
            Some(value) => Self::Value(value),
            None => Self::Null,
        })
    }
}

impl<T> Serialize for OptionalProviderValue<T>
where
    T: Serialize,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Missing | Self::Null => serializer.serialize_none(),
            Self::Value(value) => value.serialize(serializer),
        }
    }
}

/// Stable GitHub identity fields used only for exact account attribution.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GitHubIdentityProjection {
    pub(crate) id: ProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "type")]
    pub(crate) user_type: Option<String>,
}

/// Exact head metadata retained in model-visible GitHub discussion.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GitHubHeadProjection {
    pub(crate) sha: String,
    #[serde(rename = "ref")]
    pub(crate) branch: String,
}

/// Stable pull-request fields included in model-visible GitHub discussion.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GitHubPullRequestProjection {
    pub(crate) number: ProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) body: Option<String>,
    pub(crate) user: GitHubIdentityProjection,
    pub(crate) head: GitHubHeadProjection,
}

/// One submitted GitHub review body and exact authorship attribution.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GitHubReviewProjection {
    pub(crate) id: ProviderId,
    pub(crate) body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "submitted_at")]
    pub(crate) submitted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "last_edited_at")]
    pub(crate) last_edited_at: Option<String>,
    #[serde(skip)]
    pub(crate) last_edited_at_corroborated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "commit_id")]
    pub(crate) commit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) user: Option<GitHubIdentityProjection>,
    #[serde(default, deserialize_with = "crate::json::required_optional")]
    pub(crate) is_authored_by_self: Option<bool>,
}

/// One GitHub top-level or inline comment with closed location metadata.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GitHubCommentProjection {
    pub(crate) id: ProviderId,
    pub(crate) body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "created_at")]
    pub(crate) created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "updated_at")]
    pub(crate) updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) user: Option<GitHubIdentityProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "in_reply_to_id")]
    pub(crate) in_reply_to_id: Option<ProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
    #[serde(default, skip_serializing_if = "OptionalProviderValue::is_missing")]
    pub(crate) line: OptionalProviderValue<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) side: Option<String>,
    #[serde(default, skip_serializing_if = "OptionalProviderValue::is_missing")]
    #[serde(alias = "start_line")]
    pub(crate) start_line: OptionalProviderValue<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "start_side")]
    pub(crate) start_side: Option<String>,
    #[serde(default, skip_serializing_if = "OptionalProviderValue::is_missing")]
    #[serde(alias = "original_line")]
    pub(crate) original_line: OptionalProviderValue<u64>,
    #[serde(default, skip_serializing_if = "OptionalProviderValue::is_missing")]
    #[serde(alias = "original_start_line")]
    pub(crate) original_start_line: OptionalProviderValue<u64>,
    #[serde(default, skip_serializing_if = "OptionalProviderValue::is_missing")]
    pub(crate) position: OptionalProviderValue<u64>,
    #[serde(default, skip_serializing_if = "OptionalProviderValue::is_missing")]
    #[serde(alias = "original_position")]
    pub(crate) original_position: OptionalProviderValue<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "commit_id")]
    pub(crate) commit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "original_commit_id")]
    pub(crate) original_commit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "pull_request_review_id")]
    pub(crate) pull_request_review_id: Option<ProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "subject_type")]
    pub(crate) subject_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) hunk_reference: Option<String>,
    #[serde(default, deserialize_with = "crate::json::required_optional")]
    pub(crate) is_authored_by_self: Option<bool>,
}

/// Alias separating top-level issue comments from inline review comments.
pub(crate) type GitHubReviewCommentProjection = GitHubCommentProjection;

/// Stable ADO identity fields used for exact account ownership.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoIdentityProjection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) is_container: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) inactive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) is_deleted_in_origin: Option<bool>,
}

/// Stable pull-request fields included in model-visible Azure DevOps discussion.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoPullRequestProjection {
    pub(crate) pull_request_id: ProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) created_by: Option<AdoIdentityProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_ref_name: Option<String>,
}

/// Authoritative ADO iteration identity and service creation timestamp.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoIterationProjection {
    pub(crate) source_commit: String,
    pub(crate) created_date: String,
}

/// One closed ADO line coordinate.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoPositionProjection {
    pub(crate) line: u64,
    pub(crate) offset: u64,
}

/// File coordinates attached to one Azure DevOps review thread.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoThreadContextProjection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) left_file_start: Option<AdoPositionProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) right_file_start: Option<AdoPositionProjection>,
}

/// Iteration coordinates retained for ADO thread ancestry.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoIterationContextProjection {
    pub(crate) first_comparing_iteration: u64,
    pub(crate) second_comparing_iteration: u64,
}

/// Pull-request iteration context retained without unrelated provider metadata.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoPullRequestThreadContextProjection {
    pub(crate) iteration_context: AdoIterationContextProjection,
}

/// One provider property describing an Azure DevOps system-thread class.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoThreadTypeProjection {
    #[serde(rename = "$type")]
    pub(crate) value_type: String,
    #[serde(rename = "$value")]
    pub(crate) value: String,
}

/// One Azure DevOps comment with exact author and edit timestamps.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoCommentProjection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) id: Option<ProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) parent_comment_id: Option<ProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) author: Option<AdoIdentityProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) published_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_content_updated_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_updated_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) is_deleted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) comment_type: Option<String>,
    #[serde(default, deserialize_with = "crate::json::required_optional")]
    pub(crate) is_authored_by_self: Option<bool>,
}

/// One Azure DevOps inline or general review thread.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoThreadProjection {
    pub(crate) id: ProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) is_deleted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) published_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) thread_context: Option<AdoThreadContextProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pull_request_thread_context: Option<AdoPullRequestThreadContextProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) thread_type: Option<AdoThreadTypeProjection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) comments: Vec<AdoCommentProjection>,
}

/// Complete closed GitHub discussion projection consumed by native assessment.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct GitHubDiscussion {
    #[serde(rename = "pullRequest")]
    pub(crate) pull_request: GitHubPullRequestProjection,
    pub(crate) reviews: Vec<GitHubReviewProjection>,
    pub(crate) comments: Vec<GitHubCommentProjection>,
    #[serde(rename = "reviewComments")]
    pub(crate) review_comments: Vec<GitHubReviewCommentProjection>,
    pub(crate) hunks: BTreeMap<String, String>,
}

/// Complete closed Azure DevOps discussion projection consumed by assessment.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AdoDiscussion {
    #[serde(rename = "pullRequest")]
    pub(crate) pull_request: AdoPullRequestProjection,
    #[serde(rename = "sourceCommit")]
    pub(crate) source_commit: String,
    #[serde(rename = "iterationCommits")]
    pub(crate) iteration_commits: BTreeMap<String, AdoIterationProjection>,
    pub(crate) threads: Vec<AdoThreadProjection>,
}

/// Provider-shaped locations preserve absent/null coordinates and historical context.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "platform", rename_all = "camelCase", deny_unknown_fields)]
enum Discussion {
    GitHub(GitHubDiscussion),
    AzureDevOps(AdoDiscussion),
}

/// Raw REST identity fields tolerate provider profile extensions at the boundary.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitHubIdentityRaw {
    id: ProviderId,
    #[serde(rename = "type")]
    user_type: Option<String>,
}

/// Raw REST pull-request fields consumed without retaining unrelated metadata.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitHubPullRequestRaw {
    number: ProviderId,
    title: Option<String>,
    body: Option<String>,
    user: GitHubIdentityRaw,
    head: GitHubHeadRaw,
}

/// Raw REST head identity fields needed by the semantic discussion.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitHubHeadRaw {
    sha: String,
    #[serde(rename = "ref")]
    branch: String,
}

/// Raw REST review fields; GraphQL supplies edit chronology by node identity.
#[derive(Deserialize)]
struct GitHubReviewRaw {
    id: ProviderId,
    node_id: String,
    body: String,
    state: Option<String>,
    submitted_at: Option<String>,
    commit_id: Option<String>,
    user: Option<GitHubIdentityRaw>,
}

/// Raw REST comment fields tolerate provider location extensions.
#[derive(Deserialize)]
struct GitHubCommentRaw {
    id: ProviderId,
    body: String,
    created_at: Option<String>,
    updated_at: Option<String>,
    user: Option<GitHubIdentityRaw>,
    in_reply_to_id: Option<ProviderId>,
    path: Option<String>,
    diff_hunk: Option<String>,
    #[serde(default)]
    line: OptionalProviderValue<u64>,
    side: Option<String>,
    #[serde(default)]
    start_line: OptionalProviderValue<u64>,
    start_side: Option<String>,
    #[serde(default)]
    original_line: OptionalProviderValue<u64>,
    #[serde(default)]
    original_start_line: OptionalProviderValue<u64>,
    #[serde(default)]
    position: OptionalProviderValue<u64>,
    #[serde(default)]
    original_position: OptionalProviderValue<u64>,
    commit_id: Option<String>,
    original_commit_id: Option<String>,
    pull_request_review_id: Option<ProviderId>,
    subject_type: Option<String>,
}

/// Raw GraphQL timeline records use only fields relevant to chronology.
#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum GitHubTimelineProjection {
    PullRequestReview {
        id: String,
        #[serde(rename = "lastEditedAt")]
        last_edited_at: Option<String>,
    },
    PullRequestCommit {
        #[serde(rename = "id", default)]
        _id: String,
        commit: GitHubCommitProjection,
    },
    HeadRefForcePushedEvent {
        #[serde(rename = "id", default)]
        _id: String,
        #[serde(rename = "createdAt")]
        created_at: String,
        #[serde(rename = "beforeCommit")]
        before_commit: Option<GitHubCommitReferenceProjection>,
        #[serde(rename = "afterCommit")]
        after_commit: GitHubCommitReferenceProjection,
    },
    ReviewDismissedEvent {
        #[serde(rename = "id", default)]
        _id: String,
    },
    ReviewRequestRemovedEvent {
        #[serde(rename = "id", default)]
        _id: String,
    },
}

/// Raw GraphQL commit identity and authored chronology.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitHubCommitProjection {
    oid: String,
    committed_date: String,
}

/// Raw GraphQL force-push commit identity.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GitHubCommitReferenceProjection {
    oid: String,
}

/// Raw ADO pull-request fields ignore provider decoration.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoPullRequestRaw {
    pull_request_id: ProviderId,
    title: Option<String>,
    description: Option<String>,
    created_by: Option<AdoIdentityRaw>,
    source_ref_name: Option<String>,
}

/// Raw ADO identity fields ignore profile and graph extensions.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoIdentityRaw {
    id: Option<String>,
    is_container: Option<bool>,
    inactive: Option<bool>,
    is_deleted_in_origin: Option<bool>,
}

/// Raw ADO iteration fields constrain the chronology source commit.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoIterationRaw {
    id: u64,
    source_ref_commit: AdoCommitRaw,
    created_date: String,
}

/// Raw ADO commit reference.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoCommitRaw {
    commit_id: String,
}

/// Raw ADO position ignores provider-specific coordinate extensions.
#[derive(Clone, Copy, Deserialize)]
struct AdoPositionRaw {
    line: u64,
    offset: u64,
}

/// Raw ADO thread context ignores end coordinates and tracking metadata.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoThreadContextRaw {
    file_path: Option<String>,
    left_file_start: Option<AdoPositionRaw>,
    right_file_start: Option<AdoPositionRaw>,
}

/// Raw ADO iteration interval attached to a thread.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoIterationContextRaw {
    first_comparing_iteration: u64,
    second_comparing_iteration: u64,
}

/// Raw ADO thread iteration wrapper.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoPullRequestThreadContextRaw {
    iteration_context: AdoIterationContextRaw,
}

/// Raw ADO code-review thread classification.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoThreadPropertiesRaw {
    #[serde(rename = "CodeReviewThreadType")]
    thread_type: Option<AdoThreadTypeProjection>,
}

/// Raw ADO comment fields ignore profile and service extensions.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoCommentRaw {
    id: Option<ProviderId>,
    parent_comment_id: Option<ProviderId>,
    author: Option<AdoIdentityRaw>,
    content: Option<String>,
    published_date: Option<String>,
    last_content_updated_date: Option<String>,
    last_updated_date: Option<String>,
    is_deleted: Option<bool>,
    comment_type: Option<String>,
}

/// Raw ADO thread fields ignore unrelated provider response members.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoThreadRaw {
    id: ProviderId,
    status: Option<String>,
    is_deleted: Option<bool>,
    published_date: Option<String>,
    thread_context: Option<AdoThreadContextRaw>,
    pull_request_thread_context: Option<AdoPullRequestThreadContextRaw>,
    properties: Option<AdoThreadPropertiesRaw>,
    comments: Option<Vec<AdoCommentRaw>>,
}

/// Selects complete semantic discussion from an immutable provider observation.
pub(crate) fn render(evidence: &Evidence, account: &str) -> Result<String, AppError> {
    Ok(serde_json::to_string(&Document {
        schema_version: SCHEMA_VERSION,
        discussion: projection(evidence, account)?,
    })?)
}

/// Builds the same closed semantic projection used by both assessment and extraction.
fn projection(evidence: &Evidence, account: &str) -> Result<Discussion, AppError> {
    match evidence {
        Evidence::GitHub(GitHubEvidence::History {
            pull_request,
            reviews,
            comments,
            review_comments,
            timeline,
            ..
        }) => github(
            pull_request,
            reviews,
            comments,
            review_comments,
            timeline,
            account,
        ),
        Evidence::AzureDevOps(AdoEvidence::History {
            pull_request,
            source_commit,
            iterations,
            threads,
            ..
        }) => ado(pull_request, source_commit, iterations, threads, account),
        Evidence::GitHub(GitHubEvidence::State { .. })
        | Evidence::AzureDevOps(AdoEvidence::State { .. }) => Err(fail(
            ss_ai_runtime::ErrorKind::InvalidState,
            "Assessment discussion requires complete history evidence",
        )),
    }
}

/// Extracts only requests proven to be authored by the authenticated account.
///
/// The immutable result records exclusions so workers never infer an exception
/// from provider prose, display names, bot identity, or an edited post-fix body.
pub(crate) fn extract_self_authored_requests(
    evidence: &Evidence,
    account: &str,
    anchor: &Anchor,
    snapshot_digest: &str,
    inventory: &Inventory,
    post_anchor_commits: &[PostAnchorCommit],
) -> Result<SelfAuthoredRequestDocument, AppError> {
    let discussion = projection(evidence, account)?;
    let discussion_bytes = serde_json::to_vec(&Document {
        schema_version: SCHEMA_VERSION,
        discussion: discussion.clone(),
    })?;
    let discussion_digest = format!("{:x}", Sha256::digest(&discussion_bytes));
    let change_commits = inventory
        .changes
        .iter()
        .map(|change| {
            let paths = change
                .old
                .iter()
                .chain(change.new.iter())
                .map(|side| side.path.as_str())
                .collect::<BTreeSet<_>>();
            let mut commits = post_anchor_commits
                .iter()
                .filter(|commit| {
                    commit
                        .changed_paths
                        .iter()
                        .any(|path| paths.contains(path.as_str()))
                })
                .map(|commit| commit.commit_id.clone())
                .collect::<Vec<_>>();
            commits.sort();
            commits.dedup();
            (change.id.clone(), commits)
        })
        .collect::<BTreeMap<_, _>>();
    let relevant_commits = change_commits
        .values()
        .flatten()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let commit_timestamps = commit_timestamps(
        evidence,
        inventory,
        post_anchor_commits,
        &relevant_commits,
        &anchor.submitted_at,
    )?;
    let anchor_timestamp = timestamp(&anchor.submitted_at)?;
    let mut requests = Vec::new();
    let mut diagnostics = Vec::new();
    match discussion {
        Discussion::GitHub(discussion) => {
            for review in discussion.reviews {
                let Some(created_at) = review.submitted_at else {
                    continue;
                };
                let provider_comment_id = format!("github:review:{}", provider_id(&review.id));
                let same_anchor = review.id == ProviderId::Text(anchor.review_id.clone())
                    || anchor
                        .rest_review_id
                        .as_ref()
                        .is_some_and(|id| provider_id(&review.id) == *id);
                retain_request(
                    &mut requests,
                    &mut diagnostics,
                    provider_comment_id,
                    review.user.as_ref(),
                    review.is_authored_by_self,
                    SelfAuthoredRequestKind::GitHubReview,
                    created_at,
                    review.last_edited_at,
                    review.last_edited_at_corroborated,
                    review.body,
                    None,
                    None,
                    None,
                    same_anchor,
                    account,
                    anchor_timestamp,
                    &commit_timestamps,
                )?;
            }
            for (comments, inline) in [
                (discussion.comments, false),
                (discussion.review_comments, true),
            ] {
                for comment in comments {
                    let Some(created_at) = comment.created_at else {
                        continue;
                    };
                    let provider_comment_id = format!(
                        "github:{}:{}",
                        if inline {
                            "review-comment"
                        } else {
                            "issue-comment"
                        },
                        provider_id(&comment.id)
                    );
                    let same_anchor = inline
                        && comment.pull_request_review_id.as_ref().is_some_and(|id| {
                            anchor
                                .rest_review_id
                                .as_deref()
                                .is_some_and(|anchor| provider_id(id) == anchor)
                        });
                    retain_request(
                        &mut requests,
                        &mut diagnostics,
                        provider_comment_id,
                        comment.user.as_ref(),
                        comment.is_authored_by_self,
                        if inline {
                            SelfAuthoredRequestKind::GitHubReviewComment
                        } else {
                            SelfAuthoredRequestKind::GitHubIssueComment
                        },
                        created_at,
                        comment.updated_at,
                        true,
                        comment.body,
                        comment.path,
                        comment.line.value().copied(),
                        comment.hunk_reference,
                        same_anchor,
                        account,
                        anchor_timestamp,
                        &commit_timestamps,
                    )?;
                }
            }
        }
        Discussion::AzureDevOps(discussion) => {
            for thread in discussion.threads {
                if thread.is_deleted == Some(true) {
                    continue;
                }
                for comment in thread.comments {
                    if comment.is_deleted == Some(true)
                        || comment.comment_type.as_deref() == Some("system")
                    {
                        continue;
                    }
                    let Some(id) = comment.id else {
                        continue;
                    };
                    let Some(created_at) = comment.published_date else {
                        continue;
                    };
                    let provider_comment_id = format!(
                        "ado:thread:{}:comment:{}",
                        provider_id(&thread.id),
                        provider_id(&id)
                    );
                    let author = comment.author.as_ref().map(ado_as_github_identity);
                    retain_request(
                        &mut requests,
                        &mut diagnostics,
                        provider_comment_id,
                        author.as_ref(),
                        comment.is_authored_by_self,
                        SelfAuthoredRequestKind::AdoThreadComment,
                        created_at,
                        comment
                            .last_content_updated_date
                            .or(comment.last_updated_date),
                        true,
                        comment.content.unwrap_or_default(),
                        thread
                            .thread_context
                            .as_ref()
                            .and_then(|context| context.file_path.clone()),
                        thread
                            .thread_context
                            .as_ref()
                            .and_then(|context| context.right_file_start.as_ref())
                            .map(|position| position.line),
                        None,
                        false,
                        account,
                        anchor_timestamp,
                        &commit_timestamps,
                    )?;
                }
            }
        }
    }
    Ok(SelfAuthoredRequestDocument {
        schema_version: SELF_AUTHORED_REQUEST_SCHEMA_VERSION,
        snapshot_digest: snapshot_digest.to_owned(),
        discussion_digest,
        authenticated_account_id: account.to_owned(),
        approval_anchor_review_id: anchor.review_id.clone(),
        approval_anchor_timestamp: anchor.submitted_at.clone(),
        commit_timestamps,
        change_commits,
        requests,
        excluded_chronology_diagnostics: diagnostics,
    })
}

/// Retains one exact-account candidate only inside the complete chronology window.
#[expect(
    clippy::too_many_arguments,
    reason = "The function keeps each provider projection field explicit at the boundary"
)]
fn retain_request(
    requests: &mut Vec<SelfAuthoredRequest>,
    diagnostics: &mut Vec<ChronologyExclusionDiagnostic>,
    provider_comment_id: String,
    identity: Option<&GitHubIdentityProjection>,
    is_authored_by_self: Option<bool>,
    kind: SelfAuthoredRequestKind,
    created_at: String,
    updated_at: Option<String>,
    updated_at_corroborated: bool,
    body: String,
    path: Option<String>,
    line: Option<u64>,
    hunk_reference: Option<String>,
    same_anchor: bool,
    account: &str,
    anchor_timestamp: Timestamp,
    commit_timestamps: &BTreeMap<String, Option<String>>,
) -> Result<(), AppError> {
    if body.trim().is_empty()
        || body.contains("<!-- ss-autoreapprove-needs-review ")
        || is_authored_by_self != Some(true)
        || identity.is_none_or(|identity| {
            identity.id != ProviderId::Text(account.to_owned())
                && provider_id(&identity.id) != account
                || identity.user_type.as_deref() == Some("Bot")
        })
    {
        return Ok(());
    }
    if !updated_at_corroborated {
        diagnostics.push(ChronologyExclusionDiagnostic {
            provider_comment_id,
            reason: "ambiguousReviewEditChronology".to_owned(),
            commit_id: None,
        });
        return Ok(());
    }
    let created = timestamp(&created_at)?;
    if !same_anchor && created < anchor_timestamp {
        diagnostics.push(ChronologyExclusionDiagnostic {
            provider_comment_id,
            reason: "beforeApprovalAnchor".to_owned(),
            commit_id: None,
        });
        return Ok(());
    }
    let effective = updated_at
        .as_deref()
        .map(timestamp)
        .transpose()?
        .map_or(created, |updated| updated.max(created));
    let mut eligible_commits = Vec::new();
    for (commit_id, fixing) in commit_timestamps {
        let eligible = match fixing {
            Some(fixing) => timestamp(fixing).is_ok_and(|fixing| effective < fixing),
            None => false,
        };
        if eligible {
            eligible_commits.push(commit_id.clone());
        } else {
            diagnostics.push(ChronologyExclusionDiagnostic {
                provider_comment_id: provider_comment_id.clone(),
                reason: fixing
                    .as_ref()
                    .map_or("ambiguousFixingChronology", |_| "notBeforeFixingCommit")
                    .to_owned(),
                commit_id: Some(commit_id.clone()),
            });
        }
    }
    if eligible_commits.is_empty() {
        return Ok(());
    }
    requests.push(SelfAuthoredRequest {
        provider_comment_id,
        author_account_id: account.to_owned(),
        kind,
        created_at,
        updated_at,
        effective_timestamp: effective.to_string(),
        eligible_commits,
        path,
        line,
        hunk_reference,
        body,
    });
    Ok(())
}

fn provider_id(id: &ProviderId) -> String {
    match id {
        ProviderId::Number(id) => id.to_string(),
        ProviderId::Text(id) => id.clone(),
    }
}

fn ado_as_github_identity(identity: &AdoIdentityProjection) -> GitHubIdentityProjection {
    GitHubIdentityProjection {
        id: identity
            .id
            .clone()
            .map_or_else(|| ProviderId::Text(String::new()), ProviderId::Text),
        user_type: None,
    }
}

/// Derives the earliest authoritative service time that introduced each relevant commit.
fn commit_timestamps(
    evidence: &Evidence,
    inventory: &Inventory,
    post_anchor_commits: &[PostAnchorCommit],
    relevant_commits: &BTreeSet<&str>,
    approval_anchor: &str,
) -> Result<BTreeMap<String, Option<String>>, AppError> {
    let mut fixing = relevant_commits
        .iter()
        .map(|oid| ((*oid).to_owned(), None))
        .collect::<BTreeMap<_, _>>();
    match evidence {
        Evidence::GitHub(GitHubEvidence::History {
            commits, timeline, ..
        }) => {
            let commits = commits
                .iter()
                .cloned()
                .map(serde_json::from_value::<GitHubCommitProjection>)
                .collect::<Result<Vec<_>, _>>()?;
            let timeline = timeline
                .iter()
                .cloned()
                .map(serde_json::from_value::<GitHubTimelineProjection>)
                .collect::<Result<Vec<_>, _>>()?;
            for oid in relevant_commits {
                let timestamp = post_anchor_commits
                    .iter()
                    .find(|commit| commit.commit_id == *oid)
                    .and_then(|local| {
                        commits
                            .iter()
                            .find(|commit| commit.oid == local.commit_id)
                            .and_then(|commit| {
                                github_commit_service_timestamp(
                                    commit,
                                    local,
                                    &timeline,
                                    post_anchor_commits,
                                    &inventory.old_commit,
                                )
                                .ok()
                            })
                            .flatten()
                    });
                fixing.insert((*oid).to_owned(), timestamp);
            }
        }
        Evidence::AzureDevOps(AdoEvidence::History { iterations, .. }) => {
            let mut iterations = iterations
                .iter()
                .map(|iteration| serde_json::from_value::<AdoIterationRaw>(iteration.clone()))
                .collect::<Result<Vec<_>, _>>()?;
            iterations.sort_by_key(|iteration| iteration.id);
            if iterations
                .iter()
                .enumerate()
                .any(|(index, iteration)| iteration.id != index.saturating_add(1) as u64)
            {
                return Ok(fixing);
            }
            let anchor_at = timestamp(approval_anchor)?;
            let mut previous_at = None;
            let mut post_anchor_iterations = Vec::new();
            for iteration in &iterations {
                let Ok(at) = timestamp(&iteration.created_date) else {
                    return Ok(fixing);
                };
                if previous_at.is_some_and(|previous| previous >= at) {
                    return Ok(fixing);
                }
                previous_at = Some(at);
                if at <= anchor_at {
                    continue;
                }
                let source_oid = iteration.source_ref_commit.commit_id.as_str();
                if source_oid == inventory.old_commit {
                    post_anchor_iterations.push((iteration, at));
                    continue;
                }
                let Some(source) = post_anchor_commits
                    .iter()
                    .find(|commit| commit.commit_id == source_oid)
                else {
                    return Ok(fixing);
                };
                let Ok(committed_at) = timestamp(&source.committed_at) else {
                    return Ok(fixing);
                };
                if committed_at > at {
                    return Ok(fixing);
                }
                post_anchor_iterations.push((iteration, at));
            }
            for oid in relevant_commits {
                let mut service = None;
                for (iteration, at) in &post_anchor_iterations {
                    let source_oid = &iteration.source_ref_commit.commit_id;
                    let contains = git_ancestor(oid, source_oid, post_anchor_commits);
                    if contains {
                        service.get_or_insert_with(|| at.to_string());
                    } else if service.is_some() {
                        service = None;
                        break;
                    }
                }
                fixing.insert((*oid).to_owned(), service);
            }
        }
        Evidence::GitHub(GitHubEvidence::State { .. })
        | Evidence::AzureDevOps(AdoEvidence::State { .. }) => {
            return Err(fail(
                ss_ai_runtime::ErrorKind::InvalidState,
                "Self-authored chronology requires complete provider history",
            ));
        }
    }
    Ok(fixing)
}

/// Proves ancestry from exact parent records rather than commit-list ordering.
fn git_ancestor(ancestor: &str, descendant: &str, commits: &[PostAnchorCommit]) -> bool {
    if ancestor == descendant {
        return true;
    }
    let by_id = commits
        .iter()
        .map(|commit| (commit.commit_id.as_str(), commit))
        .collect::<BTreeMap<_, _>>();
    let mut pending = vec![descendant];
    let mut visited = HashSet::new();
    while let Some(commit_id) = pending.pop() {
        if !visited.insert(commit_id.to_owned()) {
            continue;
        }
        let Some(commit) = by_id.get(commit_id) else {
            continue;
        };
        if commit
            .parent_commit_ids
            .iter()
            .any(|parent| parent == ancestor)
        {
            return true;
        }
        pending.extend(commit.parent_commit_ids.iter().map(String::as_str));
    }
    false
}

fn github_commit_service_timestamp(
    provider_commit: &GitHubCommitProjection,
    local: &PostAnchorCommit,
    timeline: &[GitHubTimelineProjection],
    post_anchor_commits: &[PostAnchorCommit],
    anchor_commit: &str,
) -> Result<Option<String>, AppError> {
    // 1C trusts GitHub committer dates only when local Git and PR timeline evidence agree.
    // A force-push event instead proves when it introduced a commit and its ancestors.
    commit(&provider_commit.oid)?;
    let committed = timestamp(&provider_commit.committed_date)?;
    let local_committed = timestamp(&local.committed_at)?;
    if committed != local_committed {
        return Ok(None);
    }
    let mut force_pushed = Vec::new();
    let mut committed_timeline = false;
    for item in timeline {
        match item {
            GitHubTimelineProjection::PullRequestCommit {
                commit: timeline_commit,
                ..
            } if timeline_commit.oid == provider_commit.oid => {
                if timestamp(&timeline_commit.committed_date)? != committed {
                    return Ok(None);
                }
                committed_timeline = true;
            }
            GitHubTimelineProjection::HeadRefForcePushedEvent {
                created_at,
                before_commit,
                after_commit,
                ..
            } => {
                if git_ancestor(
                    after_commit.oid.as_str(),
                    anchor_commit,
                    post_anchor_commits,
                ) {
                    // The push finished on ancestry already covered by the approval anchor,
                    // so it cannot introduce any later fixing commit.
                    continue;
                }
                let after_is_known = after_commit.oid == anchor_commit
                    || post_anchor_commits
                        .iter()
                        .any(|commit| commit.commit_id == after_commit.oid);
                if !after_is_known {
                    return Ok(None);
                }
                if !git_ancestor(&local.commit_id, &after_commit.oid, post_anchor_commits) {
                    continue;
                }
                let Some(before_commit) = before_commit else {
                    return Ok(None);
                };
                let before_is_known = before_commit.oid == anchor_commit
                    || post_anchor_commits
                        .iter()
                        .any(|commit| commit.commit_id == before_commit.oid);
                if !before_is_known {
                    return Ok(None);
                }
                if !git_ancestor(&local.commit_id, &before_commit.oid, post_anchor_commits) {
                    force_pushed.push(timestamp(created_at)?);
                }
            }
            _ => {}
        }
    }
    if force_pushed.len() > 1 || !committed_timeline {
        return Ok(None);
    }
    if let Some(at) = force_pushed.first() {
        if *at < committed {
            return Ok(None);
        }
        return Ok(Some(at.to_string()));
    }
    Ok(Some(committed.to_string()))
}

/// Removes authority reconstruction while retaining every review and comment body.
fn github(
    pr: &Value,
    reviews: &[Value],
    comments: &[Value],
    inline: &[Value],
    timeline: &[Value],
    account: &str,
) -> Result<Discussion, AppError> {
    let pull_request: GitHubPullRequestRaw = serde_json::from_value(pr.clone())?;
    let edits = timeline
        .iter()
        .cloned()
        .map(serde_json::from_value::<GitHubTimelineProjection>)
        .filter_map(|item| match item {
            Ok(GitHubTimelineProjection::PullRequestReview { id, last_edited_at }) => {
                Some(Ok((id, last_edited_at)))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let reviews = reviews
        .iter()
        .cloned()
        .map(serde_json::from_value::<GitHubReviewRaw>)
        .map(|review| {
            let review = review?;
            Ok::<_, AppError>(GitHubReviewProjection {
                id: review.id,
                body: review.body,
                state: review.state,
                submitted_at: review.submitted_at,
                last_edited_at: edits.get(&review.node_id).cloned().flatten(),
                last_edited_at_corroborated: edits.contains_key(&review.node_id),
                commit_id: review.commit_id,
                user: review.user.as_ref().map(github_identity),
                is_authored_by_self: authored_by_self(
                    review.user.as_ref().map(github_identity),
                    account,
                ),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut hunks = BTreeMap::new();
    let comments = github_comments(comments, &mut hunks, account)?;
    let review_comments = github_comments(inline, &mut hunks, account)?;
    Ok(Discussion::GitHub(GitHubDiscussion {
        pull_request: GitHubPullRequestProjection {
            number: pull_request.number,
            title: pull_request.title,
            body: pull_request.body,
            user: github_identity(&pull_request.user),
            head: GitHubHeadProjection {
                sha: pull_request.head.sha,
                branch: pull_request.head.branch,
            },
        },
        reviews,
        comments,
        review_comments,
        hunks,
    }))
}

/// Converts an exact REST identity into the closed semantic representation.
fn github_identity(identity: &GitHubIdentityRaw) -> GitHubIdentityProjection {
    GitHubIdentityProjection {
        id: identity.id.clone(),
        user_type: identity.user_type.clone(),
    }
}

/// Shares only exact excerpt text; each comment keeps its own location and revision.
fn github_comments(
    comments: &[Value],
    hunks: &mut BTreeMap<String, String>,
    account: &str,
) -> Result<Vec<GitHubCommentProjection>, AppError> {
    comments
        .iter()
        .map(|comment| {
            let comment: GitHubCommentRaw = serde_json::from_value(comment.clone())?;
            let hunk_reference = comment
                .diff_hunk
                .map(|hunk| {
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
                    Ok(digest)
                })
                .transpose()?;
            let user = comment.user.as_ref().map(github_identity);
            Ok(GitHubCommentProjection {
                id: comment.id,
                body: comment.body,
                created_at: comment.created_at,
                updated_at: comment.updated_at,
                is_authored_by_self: authored_by_self(user.clone(), account),
                user,
                in_reply_to_id: comment.in_reply_to_id,
                path: comment.path,
                line: comment.line,
                side: comment.side,
                start_line: comment.start_line,
                start_side: comment.start_side,
                original_line: comment.original_line,
                original_start_line: comment.original_start_line,
                position: comment.position,
                original_position: comment.original_position,
                commit_id: comment.commit_id,
                original_commit_id: comment.original_commit_id,
                pull_request_review_id: comment.pull_request_review_id,
                subject_type: comment.subject_type,
                hunk_reference,
            })
        })
        .collect()
}

/// Records exact account ownership and rejects bot-owned identities.
fn authored_by_self(identity: Option<GitHubIdentityProjection>, account: &str) -> Option<bool> {
    let identity = identity?;
    Some(
        identity
            .user_type
            .as_deref()
            .is_none_or(|user_type| user_type != "Bot")
            && (identity.id == ProviderId::Text(account.to_owned())
                || provider_id(&identity.id).eq_ignore_ascii_case(account)),
    )
}

/// Thread context remains semantic evidence; vote/policy reconstruction does not.
fn ado(
    pr: &Value,
    source: &str,
    iterations: &[Value],
    threads: &[Value],
    account: &str,
) -> Result<Discussion, AppError> {
    let pull_request: AdoPullRequestRaw = serde_json::from_value(pr.clone())?;
    let threads: Vec<AdoThreadProjection> = threads
        .iter()
        .map(|thread| {
            let thread: AdoThreadRaw = serde_json::from_value(thread.clone())?;
            let deleted = thread.is_deleted == Some(true);
            let comments = match thread.comments {
                Some(comments) => comments
                    .into_iter()
                    .map(|comment| ado_comment(comment, deleted, account))
                    .collect::<Result<Vec<_>, _>>()?,
                None if deleted => Vec::new(),
                None => {
                    return Err(fail(
                        ss_ai_runtime::ErrorKind::Service,
                        "Missing ADO discussion comments",
                    ));
                }
            };
            Ok(AdoThreadProjection {
                id: thread.id,
                status: thread.status,
                is_deleted: thread.is_deleted,
                published_date: thread.published_date,
                thread_context: thread
                    .thread_context
                    .map(|context| AdoThreadContextProjection {
                        file_path: context.file_path,
                        left_file_start: context.left_file_start.map(ado_position),
                        right_file_start: context.right_file_start.map(ado_position),
                    }),
                pull_request_thread_context: thread.pull_request_thread_context.map(|context| {
                    AdoPullRequestThreadContextProjection {
                        iteration_context: AdoIterationContextProjection {
                            first_comparing_iteration: context
                                .iteration_context
                                .first_comparing_iteration,
                            second_comparing_iteration: context
                                .iteration_context
                                .second_comparing_iteration,
                        },
                    }
                }),
                thread_type: thread
                    .properties
                    .and_then(|properties| properties.thread_type),
                comments,
            })
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    Ok(Discussion::AzureDevOps(AdoDiscussion {
        pull_request: AdoPullRequestProjection {
            pull_request_id: pull_request.pull_request_id,
            title: pull_request.title,
            description: pull_request.description,
            created_by: pull_request.created_by.map(ado_identity),
            source_ref_name: pull_request.source_ref_name,
        },
        source_commit: source.to_owned(),
        iteration_commits: ado_iterations(iterations)?,
        threads,
    }))
}

/// Converts an external line coordinate without retaining unrelated fields.
fn ado_position(position: AdoPositionRaw) -> AdoPositionProjection {
    AdoPositionProjection {
        line: position.line,
        offset: position.offset,
    }
}

/// Converts a raw ADO identity into the closed semantic form.
fn ado_identity(identity: AdoIdentityRaw) -> AdoIdentityProjection {
    AdoIdentityProjection {
        id: identity.id,
        is_container: identity.is_container,
        inactive: identity.inactive,
        is_deleted_in_origin: identity.is_deleted_in_origin,
    }
}

/// Resolves historical inline coordinates without exposing iteration bookkeeping.
fn ado_iterations(
    iterations: &[Value],
) -> Result<BTreeMap<String, AdoIterationProjection>, AppError> {
    let mut commits = BTreeMap::new();
    for iteration in iterations {
        let iteration: AdoIterationRaw = serde_json::from_value(iteration.clone())?;
        let id = NonZeroU64::new(iteration.id).ok_or_else(|| {
            fail(
                ss_ai_runtime::ErrorKind::Service,
                "Invalid discussion iteration identifier",
            )
        })?;
        commit(&iteration.source_ref_commit.commit_id)?;
        if commits
            .insert(
                id.to_string(),
                AdoIterationProjection {
                    source_commit: iteration.source_ref_commit.commit_id,
                    created_date: iteration.created_date,
                },
            )
            .is_some()
        {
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
    comment: AdoCommentRaw,
    deleted_thread: bool,
    account: &str,
) -> Result<AdoCommentProjection, AppError> {
    let deleted = deleted_thread || comment.is_deleted == Some(true);
    if !deleted && comment.id.is_none() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Missing ADO discussion comment identifier",
        ));
    }
    if !deleted && comment.comment_type.as_deref() != Some("system") && comment.content.is_none() {
        return Err(fail(
            ss_ai_runtime::ErrorKind::Service,
            "Missing ADO discussion comment content",
        ));
    }
    let author = comment.author.map(ado_identity);
    Ok(AdoCommentProjection {
        id: comment.id,
        parent_comment_id: comment.parent_comment_id,
        is_authored_by_self: author
            .as_ref()
            .and_then(|identity| identity.id.as_deref())
            .map(|id| id.eq_ignore_ascii_case(account)),
        author,
        content: comment.content,
        published_date: comment.published_date,
        last_content_updated_date: comment.last_content_updated_date,
        last_updated_date: comment.last_updated_date,
        is_deleted: comment.is_deleted,
        comment_type: comment.comment_type,
    })
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        reason = "Tests use bounded synthetic records and volume counters"
    )]

    use serde_json::{Value, json};

    use ss_ai_assessment::{Change, Content, Inventory, Side, change_id};
    use ss_ai_git::PostAnchorCommit;

    use super::{extract_self_authored_requests, render};
    use crate::approval::Evidence;
    use crate::renewal::Anchor;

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
                    "threadContext": {"filePath": "/src/file.rs",
                        "leftFileStart": {"line": 7, "offset": 1},
                        "leftFileEnd": {"line": 7, "offset": 9},
                        "rightFileStart": {"line": 8, "offset": 1},
                        "rightFileEnd": {"line": 8, "offset": 12}},
                    "pullRequestThreadContext": {"iterationContext": {"firstComparingIteration": 1, "secondComparingIteration": 2}},
                    "changeTrackingId": 17,
                    "properties": {"CodeReviewThreadType": {"$type": "System.String", "$value": "VoteUpdate"},
                        "CodeReviewVoteResult": {"$type": "System.String", "$value": "10"}},
                    "identities": {"1": {"id": "authority-only"}},
                    "comments": [
                        {"id": 1, "commentType": "system", "author": {"displayName": "service"}},
                        {"id": 2, "parentCommentId": 1, "commentType": "text", "content": "Human objection remains.",
                            "author": {"id": "human", "isContainer": false, "displayName": "profile"},
                            "publishedDate": "created", "lastContentUpdatedDate": "edited"},
                        {"id": 3, "parentCommentId": 2, "commentType": "text", "isDeleted": true,
                            "content": null, "changeTrackingId": 18}
                    ]
                }, {"id": 2, "isDeleted": true}]
            }
        })
    }

    fn project(value: &Value) -> Value {
        let evidence: Evidence = serde_json::from_value(value.clone()).unwrap();
        serde_json::from_str(&render(&evidence, "42").unwrap()).unwrap()
    }

    fn one_change() -> Inventory {
        let old = Side {
            path: "src/file.rs".to_owned(),
            object: "a".repeat(40),
            mode: "100644".to_owned(),
            content: Content::Text {
                text: "old\n".to_owned(),
            },
        };
        let new = Side {
            path: "src/file.rs".to_owned(),
            object: "b".repeat(40),
            mode: "100644".to_owned(),
            content: Content::Text {
                text: "new\n".to_owned(),
            },
        };
        Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "d".repeat(40),
            target_projection: None,
            changes: vec![Change {
                id: change_id("M", Some(&old), Some(&new)).unwrap(),
                kind: "M".to_owned(),
                old: Some(old),
                new: Some(new),
            }],
            complete: true,
        }
    }

    fn github_anchor() -> Anchor {
        Anchor {
            review_id: "review-2".to_owned(),
            source_commit: "a".repeat(40),
            submitted_at: "2026-01-07T10:08:17Z".to_owned(),
            rest_review_id: Some("2".to_owned()),
        }
    }

    fn github_fixing_commit() -> Vec<PostAnchorCommit> {
        vec![PostAnchorCommit {
            commit_id: "b".repeat(40),
            committed_at: "2026-01-07T10:08:30Z".to_owned(),
            parent_commit_ids: vec!["a".repeat(40)],
            changed_paths: vec!["src/file.rs".to_owned()],
        }]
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
                    "{\"schemaVersion\":3,\"platform\":\"gitHub\",",
                    "\"pullRequest\":{\"number\":1,\"title\":\"Title\",\"body\":\"Body\",",
                    "\"user\":{\"id\":9,\"type\":\"User\"},\"head\":{\"sha\":\"source\",\"ref\":\"topic\"}},",
                    "\"reviews\":[],\"comments\":[],\"reviewComments\":[{\"id\":1,\"body\":\"Comment\",",
                    "\"user\":{\"id\":9,\"type\":\"User\"},",
                    "\"hunkReference\":\"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\",",
                    "\"isAuthoredBySelf\":false}],",
                    "\"hunks\":{\"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\":\"\"}}"
                ),
            ),
            (
                ado,
                concat!(
                    "{\"schemaVersion\":3,\"platform\":\"azureDevOps\",",
                    "\"pullRequest\":{\"pullRequestId\":1,\"title\":\"Title\",\"description\":\"Body\",",
                    "\"createdBy\":{\"id\":\"author\",\"isContainer\":false}},",
                    "\"sourceCommit\":\"source\",\"iterationCommits\":{},\"threads\":[{",
                    "\"id\":1,",
                    "\"threadContext\":{\"filePath\":\"/a\",\"rightFileStart\":{\"line\":2,\"offset\":1}},",
                    "\"threadType\":{\"$type\":\"System.String\",\"$value\":\"VoteUpdate\"},",
                    "\"comments\":[{\"id\":1,\"parentCommentId\":0,",
                    "\"author\":{\"id\":\"author\",\"isContainer\":false},",
                    "\"content\":\"Comment\",\"isAuthoredBySelf\":false}]}]}"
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
        assert_eq!(result["schemaVersion"], 3);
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
            for (projected, provider) in [
                ("id", "id"),
                ("state", "state"),
                ("body", "body"),
                ("submittedAt", "submitted_at"),
                ("commitId", "commit_id"),
            ] {
                assert_eq!(review[projected], original[provider]);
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
            for (projected, provider) in [
                ("id", "id"),
                ("body", "body"),
                ("path", "path"),
                ("line", "line"),
                ("originalLine", "original_line"),
                ("side", "side"),
                ("inReplyToId", "in_reply_to_id"),
                ("commitId", "commit_id"),
                ("originalCommitId", "original_commit_id"),
                ("pullRequestReviewId", "pull_request_review_id"),
            ] {
                assert_eq!(comment.get(projected), original.get(provider));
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
    #[expect(
        clippy::cognitive_complexity,
        reason = "One projection regression verifies every retained ADO thread and tombstone field"
    )]
    fn ado_projection_keeps_human_replies_pending_context_and_tombstones() {
        let original = ado();
        let result = project(&original);
        assert_eq!(result["platform"], "azureDevOps");
        assert_eq!(result["sourceCommit"], "b".repeat(40));
        assert_eq!(
            result["iterationCommits"],
            json!({
                "1": {"sourceCommit": "a".repeat(40), "createdDate": "earlier"},
                "2": {"sourceCommit": "b".repeat(40), "createdDate": "later"}
            })
        );
        assert_eq!(result["pullRequest"]["description"], "Full description");
        assert_eq!(result["threads"][0]["id"], 1);
        assert_eq!(result["threads"][0]["status"], "pending");
        assert_eq!(
            result["threads"][0]["threadContext"]["rightFileStart"],
            original["observation"]["threads"][0]["threadContext"]["rightFileStart"]
        );
        assert!(
            result["threads"][0]["threadContext"]
                .get("rightFileEnd")
                .is_none()
        );
        assert!(
            result["threads"][0]["threadContext"]
                .get("leftFileEnd")
                .is_none()
        );
        assert!(result["threads"][0].get("changeTrackingId").is_none());
        assert_eq!(
            result["threads"][0]["pullRequestThreadContext"],
            original["observation"]["threads"][0]["pullRequestThreadContext"]
        );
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
    fn github_self_requests_require_exact_account_and_pre_fix_content() {
        let mut original = github();
        original["observation"]["reviews"] = json!([]);
        original["observation"]["comments"] = json!([
            {
                "id": 20,
                "body": "Implement the requested behavior.",
                "created_at": "2026-01-07T10:08:20Z",
                "updated_at": "2026-01-07T10:08:20Z",
                "user": {"id": 42, "type": "User"}
            },
            {
                "id": 21,
                "body": "[Copilot speaking] Apply the request.",
                "created_at": "2026-01-07T10:08:21Z",
                "updated_at": "2026-01-07T10:08:21Z",
                "user": {"id": 42, "type": "User"}
            },
            {
                "id": 22,
                "body": "External request.",
                "created_at": "2026-01-07T10:08:22Z",
                "updated_at": "2026-01-07T10:08:22Z",
                "user": {"id": 99, "type": "User"}
            },
            {
                "id": 23,
                "body": "Bot request.",
                "created_at": "2026-01-07T10:08:23Z",
                "updated_at": "2026-01-07T10:08:23Z",
                "user": {"id": 42, "type": "Bot"}
            }
        ]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let inventory = one_change();
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &inventory,
            &github_fixing_commit(),
        )
        .unwrap();
        assert_eq!(extracted.requests.len(), 2);
        assert!(
            extracted
                .requests
                .iter()
                .all(|request| request.author_account_id == "42")
        );
        assert!(
            extracted
                .requests
                .iter()
                .all(|request| { request.eligible_commits == vec!["b".repeat(40)] })
        );
    }

    #[test]
    fn github_multi_commit_same_file_straddling_request_eligibilizes_only_later_commit() {
        let earlier = "d".repeat(40);
        let later = "b".repeat(40);
        let mut original = github();
        original["observation"]["reviews"] = json!([]);
        original["observation"]["comments"] = json!([{
            "id": 30,
            "body": "Apply this requested correction.",
            "created_at": "2026-01-07T10:08:25Z",
            "updated_at": "2026-01-07T10:08:25Z",
            "user": {"id": 42, "type": "User"}
        }]);
        original["observation"]["commits"] = json!([
            {"oid": earlier, "committedDate": "2026-01-07T10:08:20Z"},
            {"oid": later, "committedDate": "2026-01-07T10:08:30Z"}
        ]);
        original["observation"]["timeline"] = json!([
            {"__typename": "PullRequestCommit", "id": "earlier",
                "commit": {"oid": earlier, "committedDate": "2026-01-07T10:08:20Z"}},
            {"__typename": "PullRequestCommit", "id": "later",
                "commit": {"oid": later, "committedDate": "2026-01-07T10:08:30Z"}}
        ]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let commits = vec![
            PostAnchorCommit {
                commit_id: earlier.clone(),
                committed_at: "2026-01-07T10:08:20Z".into(),
                parent_commit_ids: vec!["a".repeat(40)],
                changed_paths: vec!["src/file.rs".into()],
            },
            PostAnchorCommit {
                commit_id: later.clone(),
                committed_at: "2026-01-07T10:08:30Z".into(),
                parent_commit_ids: vec![earlier],
                changed_paths: vec!["src/file.rs".into()],
            },
        ];
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &one_change(),
            &commits,
        )
        .unwrap();
        assert_eq!(extracted.requests[0].eligible_commits, vec![later]);
        assert_eq!(extracted.excluded_chronology_diagnostics.len(), 1);
    }

    #[test]
    fn ado_multi_commit_same_file_straddling_request_eligibilizes_only_later_commit() {
        let earlier = "d".repeat(40);
        let later = "b".repeat(40);
        let mut original = ado();
        original["observation"]["iterations"] = json!([
            {"id": 1, "sourceRefCommit": {"commitId": "a".repeat(40)},
                "createdDate": "2026-01-07T10:08:10Z"},
            {"id": 2, "sourceRefCommit": {"commitId": earlier},
                "createdDate": "2026-01-07T10:08:20Z"},
            {"id": 3, "sourceRefCommit": {"commitId": later},
                "createdDate": "2026-01-07T10:08:30Z"}
        ]);
        original["observation"]["threads"] = json!([{
            "id": 30,
            "status": "active",
            "isDeleted": false,
            "comments": [{
                "id": 31,
                "commentType": "text",
                "content": "Apply this requested correction.",
                "author": {"id": "42"},
                "publishedDate": "2026-01-07T10:08:25Z",
                "lastContentUpdatedDate": "2026-01-07T10:08:25Z"
            }]
        }]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let commits = vec![
            PostAnchorCommit {
                commit_id: earlier.clone(),
                committed_at: "2026-01-07T10:08:20Z".into(),
                parent_commit_ids: vec!["a".repeat(40)],
                changed_paths: vec!["src/file.rs".into()],
            },
            PostAnchorCommit {
                commit_id: later.clone(),
                committed_at: "2026-01-07T10:08:30Z".into(),
                parent_commit_ids: vec![earlier],
                changed_paths: vec!["src/file.rs".into()],
            },
        ];
        let anchor = Anchor {
            review_id: "approval".into(),
            source_commit: "a".repeat(40),
            submitted_at: "2026-01-07T10:08:15Z".into(),
            rest_review_id: None,
        };
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &anchor,
            "snapshot",
            &one_change(),
            &commits,
        )
        .unwrap();
        assert_eq!(extracted.requests[0].eligible_commits, vec![later]);
        assert_eq!(extracted.excluded_chronology_diagnostics.len(), 1);
    }

    #[test]
    fn single_comment_can_exempt_changes_across_multiple_files() {
        let mut original = github();
        original["observation"]["reviews"] = json!([]);
        original["observation"]["comments"] = json!([{
            "id": 30,
            "body": "Update the related files.",
            "created_at": "2026-01-07T10:08:20Z",
            "updated_at": "2026-01-07T10:08:20Z",
            "user": {"id": 42, "type": "User"}
        }]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let mut inventory = one_change();
        let old = Side {
            path: "src/other.rs".into(),
            object: "a".repeat(40),
            mode: "100644".into(),
            content: Content::Text {
                text: "old\n".into(),
            },
        };
        let new = Side {
            path: "src/other.rs".into(),
            object: "b".repeat(40),
            mode: "100644".into(),
            content: Content::Text {
                text: "new\n".into(),
            },
        };
        inventory.changes.push(Change {
            id: change_id("M", Some(&old), Some(&new)).unwrap(),
            kind: "M".into(),
            old: Some(old),
            new: Some(new),
        });
        let commits = vec![PostAnchorCommit {
            commit_id: "b".repeat(40),
            committed_at: "2026-01-07T10:08:30Z".into(),
            parent_commit_ids: vec!["a".repeat(40)],
            changed_paths: vec!["src/file.rs".into(), "src/other.rs".into()],
        }];
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &inventory,
            &commits,
        )
        .unwrap();
        assert_eq!(extracted.requests.len(), 1);
        assert!(
            extracted
                .change_commits
                .values()
                .all(|commits| commits == &vec!["b".repeat(40)])
        );
    }

    #[test]
    fn github_post_fix_and_post_fix_edit_requests_are_excluded() {
        let mut original = github();
        original["observation"]["reviews"] = json!([]);
        original["observation"]["comments"] = json!([
            {
                "id": 30,
                "body": "After the fix.",
                "created_at": "2026-01-07T10:08:31Z",
                "updated_at": "2026-01-07T10:08:31Z",
                "user": {"id": 42, "type": "User"}
            },
            {
                "id": 31,
                "body": "Edited after the fix.",
                "created_at": "2026-01-07T10:08:20Z",
                "updated_at": "2026-01-07T10:08:30Z",
                "user": {"id": 42, "type": "User"}
            }
        ]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &one_change(),
            &github_fixing_commit(),
        )
        .unwrap();
        assert!(extracted.requests.is_empty());
        assert_eq!(extracted.excluded_chronology_diagnostics.len(), 2);
    }

    #[test]
    fn github_request_on_invalidated_review_is_eligible() {
        let mut original = github();
        original["observation"]["reviews"] = json!([]);
        original["observation"]["reviewComments"] = json!([{
            "id": 40,
            "pull_request_review_id": 2,
            "body": "Fix this hunk.",
            "created_at": "2026-01-07T10:08:10Z",
            "updated_at": "2026-01-07T10:08:10Z",
            "user": {"id": 42, "type": "User"},
            "path": "src/file.rs",
            "line": 4,
            "diff_hunk": "@@ -1 +1 @@\n-old\n+new"
        }]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &one_change(),
            &github_fixing_commit(),
        )
        .unwrap();
        assert_eq!(extracted.requests.len(), 1);
        assert_eq!(
            extracted.requests[0].provider_comment_id,
            "github:review-comment:40"
        );
    }

    #[test]
    fn missing_provider_push_time_excludes_requests_with_diagnostics() {
        let mut original = github();
        original["observation"]["reviews"] = json!([]);
        original["observation"]["comments"] = json!([{
            "id": 50,
            "body": "Request before the unknown push.",
            "created_at": "2026-01-07T10:08:20Z",
            "updated_at": "2026-01-07T10:08:20Z",
            "user": {"id": 42, "type": "User"}
        }]);
        original["observation"]["timeline"]
            .as_array_mut()
            .unwrap()
            .retain(|item| item["__typename"] != "PullRequestCommit");
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &one_change(),
            &github_fixing_commit(),
        )
        .unwrap();
        assert!(extracted.requests.is_empty());
        assert_eq!(
            extracted.excluded_chronology_diagnostics[0].reason,
            "ambiguousFixingChronology"
        );
    }

    #[test]
    fn github_force_push_requires_correlated_commit_chronology() {
        let mut original = github();
        original["observation"]["reviews"] = json!([]);
        original["observation"]["comments"] = json!([{
            "id": 55,
            "body": "Request before the force push.",
            "created_at": "2026-01-07T10:08:20Z",
            "updated_at": "2026-01-07T10:08:20Z",
            "user": {"id": 42, "type": "User"}
        }]);
        original["observation"]["timeline"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "__typename": "HeadRefForcePushedEvent",
                "id": "force-1",
                "createdAt": "2026-01-07T10:08:25Z",
                "afterCommit": {"oid": "b".repeat(40)}
            }));
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &one_change(),
            &github_fixing_commit(),
        )
        .unwrap();
        assert!(extracted.requests.is_empty());
        assert_eq!(
            extracted.excluded_chronology_diagnostics[0].reason,
            "ambiguousFixingChronology"
        );
    }

    #[test]
    fn github_force_push_before_approval_anchor_preserves_fixing_chronology() {
        let pre_anchor = "c".repeat(40);
        let mut original = github();
        original["observation"]["reviews"] = json!([]);
        original["observation"]["comments"] = json!([{
            "id": 57,
            "body": "Request after the pre-approval force push.",
            "created_at": "2026-01-07T10:08:20Z",
            "updated_at": "2026-01-07T10:08:20Z",
            "user": {"id": 42, "type": "User"}
        }]);
        original["observation"]["timeline"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "__typename": "HeadRefForcePushedEvent",
                "id": "force-pre-anchor",
                "createdAt": "2026-01-07T10:08:10Z",
                "afterCommit": {"oid": pre_anchor}
            }));
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let mut commits = github_fixing_commit();
        commits.push(PostAnchorCommit {
            commit_id: "a".repeat(40),
            committed_at: "2026-01-07T10:08:15Z".to_owned(),
            parent_commit_ids: vec!["c".repeat(40)],
            changed_paths: Vec::new(),
        });

        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &one_change(),
            &commits,
        )
        .unwrap();

        assert_eq!(extracted.requests.len(), 1);
        assert_eq!(extracted.requests[0].eligible_commits, vec!["b".repeat(40)]);
    }

    #[test]
    fn github_force_push_dates_only_commits_introduced_by_that_push() {
        let earlier = "d".repeat(40);
        let before = "c".repeat(40);
        let later = "b".repeat(40);
        let mut original = github();
        original["observation"]["reviews"] = json!([]);
        original["observation"]["comments"] = json!([{
            "id": 54,
            "body": "Request before the multi-commit force push.",
            "created_at": "2026-01-07T10:08:25Z",
            "updated_at": "2026-01-07T10:08:25Z",
            "user": {"id": 42, "type": "User"}
        }]);
        original["observation"]["commits"] = json!([
            {"oid": earlier, "committedDate": "2026-01-07T10:08:20Z"},
            {"oid": later, "committedDate": "2026-01-07T10:08:30Z"}
        ]);
        original["observation"]["timeline"] = json!([
            {"__typename": "PullRequestCommit", "id": "earlier",
                "commit": {"oid": earlier, "committedDate": "2026-01-07T10:08:20Z"}},
            {"__typename": "PullRequestCommit", "id": "later",
                "commit": {"oid": later, "committedDate": "2026-01-07T10:08:30Z"}},
            {"__typename": "HeadRefForcePushedEvent", "id": "force-1",
                "createdAt": "2026-01-07T10:08:35Z",
                "beforeCommit": {"oid": before},
                "afterCommit": {"oid": later}}
        ]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let commits = vec![
            PostAnchorCommit {
                commit_id: earlier.clone(),
                committed_at: "2026-01-07T10:08:20Z".into(),
                parent_commit_ids: vec!["a".repeat(40)],
                changed_paths: vec!["src/file.rs".into()],
            },
            PostAnchorCommit {
                commit_id: later.clone(),
                committed_at: "2026-01-07T10:08:30Z".into(),
                parent_commit_ids: vec![earlier.clone()],
                changed_paths: vec!["src/file.rs".into()],
            },
            PostAnchorCommit {
                commit_id: before,
                committed_at: "2026-01-07T10:08:15Z".into(),
                parent_commit_ids: vec![earlier.clone()],
                changed_paths: Vec::new(),
            },
        ];
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &one_change(),
            &commits,
        )
        .unwrap();
        assert_eq!(
            extracted.commit_timestamps[&earlier].as_deref(),
            Some("2026-01-07T10:08:20Z")
        );
        assert_eq!(
            extracted.commit_timestamps[&later].as_deref(),
            Some("2026-01-07T10:08:35Z")
        );
        assert_eq!(extracted.requests.len(), 1);
        assert_eq!(extracted.requests[0].eligible_commits, vec![later]);
    }

    #[test]
    fn github_force_push_without_provable_before_ancestry_is_excluded() {
        for before_commit in [None, Some(json!({"oid": "c".repeat(40)}))] {
            let mut original = github();
            original["observation"]["reviews"] = json!([]);
            original["observation"]["comments"] = json!([{
                "id": 56,
                "body": "Request before an uncorroborated force push.",
                "created_at": "2026-01-07T10:08:20Z",
                "updated_at": "2026-01-07T10:08:20Z",
                "user": {"id": 42, "type": "User"}
            }]);
            let mut event = json!({
                "__typename": "HeadRefForcePushedEvent",
                "id": "force-1",
                "createdAt": "2026-01-07T10:08:35Z",
                "afterCommit": {"oid": "b".repeat(40)}
            });
            if let Some(before_commit) = before_commit {
                event["beforeCommit"] = before_commit;
            }
            original["observation"]["timeline"]
                .as_array_mut()
                .unwrap()
                .push(event);
            let evidence: Evidence = serde_json::from_value(original).unwrap();
            let extracted = extract_self_authored_requests(
                &evidence,
                "42",
                &github_anchor(),
                "snapshot",
                &one_change(),
                &github_fixing_commit(),
            )
            .unwrap();
            assert!(extracted.requests.is_empty());
            assert_eq!(
                extracted.excluded_chronology_diagnostics[0].reason,
                "ambiguousFixingChronology"
            );
        }
    }

    #[test]
    fn github_commented_review_without_timeline_entry_is_excluded() {
        let mut original = github();
        original["observation"]["comments"] = json!([]);
        original["observation"]["reviewComments"] = json!([]);
        original["observation"]["reviews"] = json!([{
            "id": 57,
            "node_id": "review-57",
            "user": {"id": 42, "node_id": "user-42", "type": "User"},
            "state": "COMMENTED",
            "submitted_at": "2026-01-07T10:08:20Z",
            "commit_id": "a".repeat(40),
            "body": "Request in an independently submitted review."
        }]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &one_change(),
            &github_fixing_commit(),
        )
        .unwrap();
        assert!(extracted.requests.is_empty());
        assert_eq!(
            extracted.excluded_chronology_diagnostics[0].reason,
            "ambiguousReviewEditChronology"
        );
    }

    #[test]
    fn edited_github_review_bodies_are_excluded_after_the_fix() {
        let mut original = github();
        original["observation"]["comments"] = json!([]);
        original["observation"]["reviewComments"] = json!([]);
        original["observation"]["reviews"][1]["body"] =
            json!("Request submitted with the approval review.");
        original["observation"]["timeline"][1]["lastEditedAt"] = json!("2026-01-07T10:08:31Z");
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let extracted = extract_self_authored_requests(
            &evidence,
            "42",
            &github_anchor(),
            "snapshot",
            &one_change(),
            &github_fixing_commit(),
        )
        .unwrap();
        assert!(
            extracted
                .requests
                .iter()
                .all(|request| request.provider_comment_id != "github:review:2")
        );
        assert!(
            extracted
                .excluded_chronology_diagnostics
                .iter()
                .any(|diagnostic| diagnostic.provider_comment_id == "github:review:2")
        );
    }

    #[test]
    fn ado_thread_comments_use_exact_account_and_iteration_chronology() {
        let mut original = ado();
        original["observation"]["iterations"] = json!([
            {
                "id": 1,
                "sourceRefCommit": {"commitId": "a".repeat(40)},
                "createdDate": "2026-01-01T00:10:00Z"
            },
            {
                "id": 2,
                "sourceRefCommit": {"commitId": "b".repeat(40)},
                "createdDate": "2026-01-01T00:30:00Z"
            }
        ]);
        original["observation"]["threads"] = json!([{
            "id": 7,
            "isDeleted": false,
            "comments": [
                {
                    "id": 70,
                    "commentType": "text",
                    "content": "[Copilot speaking] Apply this request.",
                    "publishedDate": "2026-01-01T00:20:00Z",
                    "lastContentUpdatedDate": "2026-01-01T00:20:00Z",
                    "author": {"id": "account", "isContainer": false}
                },
                {
                    "id": 71,
                    "commentType": "text",
                    "content": "External reviewer request.",
                    "publishedDate": "2026-01-01T00:20:00Z",
                    "author": {"id": "external", "isContainer": false}
                },
                {
                    "id": 72,
                    "commentType": "system",
                    "content": "Service event.",
                    "publishedDate": "2026-01-01T00:20:00Z",
                    "author": {"id": "account", "isContainer": false}
                }
            ]
        }]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let anchor = Anchor {
            review_id: "approval".to_owned(),
            source_commit: "a".repeat(40),
            submitted_at: "2026-01-01T00:15:00Z".to_owned(),
            rest_review_id: None,
        };
        let extracted = extract_self_authored_requests(
            &evidence,
            "account",
            &anchor,
            "snapshot",
            &one_change(),
            &[PostAnchorCommit {
                commit_id: "b".repeat(40),
                committed_at: "2026-01-01T00:25:00Z".to_owned(),
                parent_commit_ids: vec!["a".repeat(40)],
                changed_paths: vec!["src/file.rs".to_owned()],
            }],
        )
        .unwrap();
        assert_eq!(extracted.requests.len(), 1);
        assert_eq!(
            extracted.requests[0].provider_comment_id,
            "ado:thread:7:comment:70"
        );
    }

    #[test]
    fn ado_iteration_chronology_uses_ancestry_not_commit_list_order() {
        let mut original = ado();
        original["observation"]["iterations"] = json!([
            {
                "id": 1,
                "sourceRefCommit": {"commitId": "a".repeat(40)},
                "createdDate": "2026-01-01T00:10:00Z"
            },
            {
                "id": 2,
                "sourceRefCommit": {"commitId": "c".repeat(40)},
                "createdDate": "2026-01-01T00:30:00Z"
            }
        ]);
        original["observation"]["sourceCommit"] = json!("c".repeat(40));
        original["observation"]["threads"] = json!([{
            "id": 7,
            "comments": [{
                "id": 70,
                "commentType": "text",
                "content": "Apply this request.",
                "publishedDate": "2026-01-01T00:20:00Z",
                "author": {"id": "account"}
            }]
        }]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let extracted = extract_self_authored_requests(
            &evidence,
            "account",
            &Anchor {
                review_id: "approval".to_owned(),
                source_commit: "a".repeat(40),
                submitted_at: "2026-01-01T00:15:00Z".to_owned(),
                rest_review_id: None,
            },
            "snapshot",
            &one_change(),
            &[
                PostAnchorCommit {
                    commit_id: "b".repeat(40),
                    committed_at: "2026-01-01T00:25:00Z".to_owned(),
                    parent_commit_ids: vec!["a".repeat(40)],
                    changed_paths: vec!["src/file.rs".to_owned()],
                },
                PostAnchorCommit {
                    commit_id: "c".repeat(40),
                    committed_at: "2026-01-01T00:26:00Z".to_owned(),
                    parent_commit_ids: vec!["a".repeat(40)],
                    changed_paths: Vec::new(),
                },
            ],
        )
        .unwrap();
        assert!(extracted.requests.is_empty());
        assert_eq!(
            extracted.excluded_chronology_diagnostics[0].reason,
            "ambiguousFixingChronology"
        );
    }

    #[test]
    fn ado_pre_anchor_iterations_do_not_suppress_post_anchor_chronology() {
        let mut original = ado();
        original["observation"]["iterations"] = json!([
            {
                "id": 1,
                "sourceRefCommit": {"commitId": "b".repeat(40)},
                "createdDate": "2026-01-01T00:10:00Z"
            },
            {
                "id": 2,
                "sourceRefCommit": {"commitId": "b".repeat(40)},
                "createdDate": "2026-01-01T00:30:00Z"
            }
        ]);
        original["observation"]["threads"] = json!([{
            "id": 8,
            "comments": [{
                "id": 80,
                "commentType": "text",
                "content": "Apply this request.",
                "publishedDate": "2026-01-01T00:20:00Z",
                "author": {"id": "account"}
            }]
        }]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let extracted = extract_self_authored_requests(
            &evidence,
            "account",
            &Anchor {
                review_id: "approval".to_owned(),
                source_commit: "a".repeat(40),
                submitted_at: "2026-01-01T00:15:00Z".to_owned(),
                rest_review_id: None,
            },
            "snapshot",
            &one_change(),
            &[PostAnchorCommit {
                commit_id: "b".repeat(40),
                committed_at: "2026-01-01T00:25:00Z".to_owned(),
                parent_commit_ids: vec!["a".repeat(40)],
                changed_paths: vec!["src/file.rs".to_owned()],
            }],
        )
        .unwrap();
        assert_eq!(extracted.requests.len(), 1);
    }

    #[test]
    fn ado_all_post_anchor_iterations_must_preserve_the_fix() {
        let mut original = ado();
        original["observation"]["iterations"] = json!([
            {
                "id": 1,
                "sourceRefCommit": {"commitId": "a".repeat(40)},
                "createdDate": "2026-01-01T00:10:00Z"
            },
            {
                "id": 2,
                "sourceRefCommit": {"commitId": "b".repeat(40)},
                "createdDate": "2026-01-01T00:30:00Z"
            },
            {
                "id": 3,
                "sourceRefCommit": {"commitId": "c".repeat(40)},
                "createdDate": "2026-01-01T00:40:00Z"
            }
        ]);
        original["observation"]["threads"] = json!([{
            "id": 9,
            "comments": [{
                "id": 90,
                "commentType": "text",
                "content": "Apply this request.",
                "publishedDate": "2026-01-01T00:20:00Z",
                "author": {"id": "account"}
            }]
        }]);
        let evidence: Evidence = serde_json::from_value(original).unwrap();
        let extracted = extract_self_authored_requests(
            &evidence,
            "account",
            &Anchor {
                review_id: "approval".to_owned(),
                source_commit: "a".repeat(40),
                submitted_at: "2026-01-01T00:15:00Z".to_owned(),
                rest_review_id: None,
            },
            "snapshot",
            &one_change(),
            &[
                PostAnchorCommit {
                    commit_id: "b".repeat(40),
                    committed_at: "2026-01-01T00:25:00Z".to_owned(),
                    parent_commit_ids: vec!["a".repeat(40)],
                    changed_paths: vec!["src/file.rs".to_owned()],
                },
                PostAnchorCommit {
                    commit_id: "c".repeat(40),
                    committed_at: "2026-01-01T00:35:00Z".to_owned(),
                    parent_commit_ids: vec!["a".repeat(40)],
                    changed_paths: Vec::new(),
                },
            ],
        )
        .unwrap();
        assert!(extracted.requests.is_empty());
        assert_eq!(
            extracted.excluded_chronology_diagnostics[0].reason,
            "ambiguousFixingChronology"
        );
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
