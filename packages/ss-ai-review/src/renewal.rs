use serde::{Deserialize, Serialize};

/// Identifies the provider approval and source used for the current comparison.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Anchor {
    /// Provider review node or event identifier.
    pub(crate) review_id: String,
    /// Exact source commit owned by the approval.
    pub(crate) source_commit: String,
    /// Authoritative provider service timestamp of approval submission.
    pub(crate) submitted_at: String,
    /// GitHub REST review identifier used to join inline comments.
    #[serde(deserialize_with = "crate::json::required_optional")]
    pub(crate) rest_review_id: Option<String>,
}
