//! Validated source inventory for approval assessment.

use crate::error::{self, AssessmentError};
use crate::required_optional;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

/// Schema version for self-authored request extraction.
pub const SELF_AUTHORED_REQUEST_SCHEMA_VERSION: u32 = 2;

/// Identifies the provider surface that supplied a self-authored request.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SelfAuthoredRequestKind {
    /// One inline GitHub pull-request review comment.
    GitHubReviewComment,
    /// The body of one submitted GitHub review.
    GitHubReview,
    /// One top-level GitHub pull-request issue comment.
    GitHubIssueComment,
    /// One human Azure DevOps thread comment.
    AdoThreadComment,
}

/// Explains why provider chronology excluded one candidate self-authored request.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChronologyExclusionDiagnostic {
    /// Provider-qualified comment or thread-comment identifier.
    pub provider_comment_id: String,
    /// Stable reason the request cannot be used for an exemption.
    pub reason: String,
    /// Commit whose chronology could not authorize the request, when specific.
    #[serde(default, deserialize_with = "crate::required_optional")]
    pub commit_id: Option<String>,
}

/// Captures one qualifying request from the authenticated approving account.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelfAuthoredRequest {
    /// Provider-qualified immutable identifier for the comment or review.
    pub provider_comment_id: String,
    /// Immutable provider account identifier used to prove authorship.
    pub author_account_id: String,
    /// Provider surface on which the request appeared.
    pub kind: SelfAuthoredRequestKind,
    /// Provider service timestamp at initial submission.
    pub created_at: String,
    /// Provider service timestamp of the current content, when supplied.
    #[serde(default, deserialize_with = "crate::required_optional")]
    pub updated_at: Option<String>,
    /// Latest of creation and content-edit timestamps.
    pub effective_timestamp: String,
    /// Commits whose verified timestamps are strictly later than the request.
    pub eligible_commits: Vec<String>,
    /// Repository path for file-scoped requests.
    #[serde(default, deserialize_with = "crate::required_optional")]
    pub path: Option<String>,
    /// Provider line coordinate for inline requests.
    #[serde(default, deserialize_with = "crate::required_optional")]
    pub line: Option<u64>,
    /// Stable digest that resolves to the captured diff hunk text.
    #[serde(default, deserialize_with = "crate::required_optional")]
    pub hunk_reference: Option<String>,
    /// Complete current request body retained for assessment.
    pub body: String,
}

/// Immutable extraction of eligible self-authored requests for one PR snapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelfAuthoredRequestDocument {
    /// Schema for this exact extraction contract.
    pub schema_version: u32,
    /// Assessment snapshot this document belongs to.
    pub snapshot_digest: String,
    /// Digest of the complete typed discussion projection.
    pub discussion_digest: String,
    /// Immutable provider account identifier used for exact authorship.
    pub authenticated_account_id: String,
    /// Approval review or event that anchors the lower chronology bound.
    pub approval_anchor_review_id: String,
    /// Authoritative approval service timestamp.
    pub approval_anchor_timestamp: String,
    /// Verified service timestamp for each relevant post-anchor commit.
    pub commit_timestamps: BTreeMap<String, Option<String>>,
    /// Relevant post-anchor commits that touched each inventory change.
    pub change_commits: BTreeMap<String, Vec<String>>,
    /// Eligible requests across file-scoped and PR-level surfaces.
    pub requests: Vec<SelfAuthoredRequest>,
    /// Fail-closed reasons for candidate requests not retained above.
    pub excluded_chronology_diagnostics: Vec<ChronologyExclusionDiagnostic>,
}

/// Audits one accepted exception to ordinary significance guidelines.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelfAuthoredExemption {
    /// Exact provider-qualified request identifier from the immutable extraction.
    pub provider_comment_id: String,
    /// Authenticated provider account that authored the request.
    pub author_account_id: String,
    /// Canonical inventory change affected by the exception.
    pub change_id: String,
    /// Exact post-anchor commit that fixed the cited change.
    pub fixing_commit: String,
    /// Concise description of the exempt diff effect.
    pub affected_effect: String,
    /// Why the effect directly implements the cited request.
    pub rationale: String,
    /// Focus area whose user-scoped guideline is overridden, when any.
    #[serde(default, deserialize_with = "crate::required_optional")]
    pub overridden_focus_area_id: Option<String>,
    /// Chapter whose guideline is overridden, when any.
    #[serde(default, deserialize_with = "crate::required_optional")]
    pub overridden_chapter_id: Option<String>,
}

impl SelfAuthoredRequestDocument {
    /// Validates the extraction's version and internal cross-reference bindings.
    pub fn validate(&self, inventory: &Inventory) -> Result<(), AssessmentError> {
        if self.schema_version != SELF_AUTHORED_REQUEST_SCHEMA_VERSION {
            return Err(error::InvalidAssessmentBinding::classified());
        }
        for (oid, timestamp) in &self.commit_timestamps {
            commit(oid)?;
            if timestamp
                .as_deref()
                .is_some_and(|value| value.parse::<Timestamp>().is_err())
            {
                return Err(error::InvalidAssessmentBinding::classified());
            }
        }
        let changes = inventory
            .changes
            .iter()
            .map(|change| change.id.as_str())
            .collect::<HashSet<_>>();
        let populated = !self.requests.is_empty() || !self.change_commits.is_empty();
        if populated
            && (self.change_commits.len() != changes.len()
                || changes
                    .iter()
                    .any(|change| !self.change_commits.contains_key(*change)))
        {
            return Err(error::InvalidAssessmentBinding::classified());
        }
        for (change_id, commits) in &self.change_commits {
            if !changes.contains(change_id.as_str())
                || commits
                    .iter()
                    .zip(commits.iter().skip(1))
                    .any(|(left, right)| left >= right)
                || commits
                    .iter()
                    .any(|oid| commit(oid).is_err() || !self.commit_timestamps.contains_key(oid))
            {
                return Err(error::InvalidAssessmentBinding::classified());
            }
        }
        for request in &self.requests {
            let Ok(effective_timestamp) = request.effective_timestamp.parse::<Timestamp>() else {
                return Err(error::InvalidAssessmentBinding::classified());
            };
            if request.eligible_commits.is_empty()
                || request
                    .eligible_commits
                    .iter()
                    .zip(request.eligible_commits.iter().skip(1))
                    .any(|(left, right)| left >= right)
            {
                return Err(error::InvalidAssessmentBinding::classified());
            }
            for oid in &request.eligible_commits {
                if commit(oid).is_err()
                    || self
                        .commit_timestamps
                        .get(oid)
                        .and_then(Option::as_deref)
                        .and_then(|value| value.parse::<Timestamp>().ok())
                        .is_none_or(|commit_timestamp| effective_timestamp >= commit_timestamp)
                    || !self
                        .change_commits
                        .values()
                        .any(|commits| commits.contains(oid))
                {
                    return Err(error::InvalidAssessmentBinding::classified());
                }
            }
        }
        Ok(())
    }
}

/// Records target-branch advancement projected onto the comparison baseline.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TargetProjection {
    /// Target branch reference whose advancement was projected.
    pub target_ref: String,
    /// Merge base of the approved commit and the target branch.
    pub old_base_commit: String,
    /// Merge base of the current commit and the target branch.
    pub new_base_commit: String,
    /// Count of conflicted paths resolved during three-way projection.
    pub conflicted_path_count: usize,
}

/// Complete exact source-tree changes, including path, object, and mode differences.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Inventory {
    /// Original approved commit.
    pub old_commit: String,
    /// Current source commit.
    pub new_commit: String,
    /// Comparison baseline tree, including any target-branch projection.
    pub old_tree: String,
    /// Current tree identifier.
    pub new_tree: String,
    /// Verified target-branch advancement projected into the comparison baseline.
    #[serde(deserialize_with = "required_optional")]
    pub target_projection: Option<TargetProjection>,
    /// Complete changed-path evidence.
    pub changes: Vec<Change>,
    /// Whether all changed paths were captured.
    pub complete: bool,
}

/// Each changed path pair has one stable ID and explicit absent or unreadable sides.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    /// Stable identifier derived from both source sides.
    pub id: String,
    /// Git change classification.
    pub kind: String,
    #[serde(deserialize_with = "required_optional")]
    /// Original side, absent for additions.
    pub old: Option<Side>,
    #[serde(deserialize_with = "required_optional")]
    /// Current side, absent for deletions.
    pub new: Option<Side>,
}

/// Git paths remain data; no path is checked out or used to open a working-tree file.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Side {
    /// Repository-relative path.
    pub path: String,
    /// Immutable Git object identifier.
    pub object: String,
    /// Git file mode.
    pub mode: String,
    /// Captured text or explicit unavailable-content classification.
    pub content: Content,
}

/// Unknown content cannot masquerade as an empty file.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Content {
    /// Text available for assessment.
    Text {
        /// Complete text.
        text: String,
    },
    /// Binary content cannot be assessed as text.
    Binary {
        /// Object size in bytes.
        size: u64,
    },
    /// Content exceeds the capture budget.
    TooLarge {
        /// Object size in bytes.
        size: u64,
    },
    /// A submodule refers to another repository.
    Submodule,
}

impl Inventory {
    /// Checks the completeness and identity of source evidence.
    pub fn validate(&self) -> Result<(), AssessmentError> {
        for id in [
            &self.old_commit,
            &self.new_commit,
            &self.old_tree,
            &self.new_tree,
        ] {
            commit(id)?;
        }
        if let Some(projection) = &self.target_projection {
            commit(&projection.old_base_commit)?;
            commit(&projection.new_base_commit)?;
            if self.old_commit == self.new_commit
                || projection.old_base_commit == projection.new_base_commit
                || !valid_target_ref(&projection.target_ref)
            {
                return Err(error::InvalidInventorySide::classified());
            }
        }
        if !self.complete || (self.old_tree == self.new_tree) != self.changes.is_empty() {
            return Err(error::IncompleteInventory::classified());
        }

        let mut ids = HashSet::new();
        let mut old_paths = HashSet::new();
        let mut new_paths = HashSet::new();
        for change in &self.changes {
            if change.id != change_id(&change.kind, change.old.as_ref(), change.new.as_ref())?
                || !ids.insert(&change.id)
            {
                return Err(error::InvalidChangeId::classified());
            }
            let valid = match change.kind.as_str() {
                "A" => change.old.is_none() && change.new.is_some(),
                "D" => change.old.is_some() && change.new.is_none(),
                "M" | "T" | "R" => change.old.is_some() && change.new.is_some(),
                _ => false,
            };
            if !valid {
                return Err(error::InvalidChangeShape::classified());
            }
            if let (Some(old), Some(new)) = (&change.old, &change.new)
                && ((change.kind == "R") == (old.path == new.path)
                    || (old.path == new.path && old.object == new.object && old.mode == new.mode))
            {
                return Err(error::ContradictoryChange::classified());
            }
            for (side, paths) in [(&change.old, &mut old_paths), (&change.new, &mut new_paths)] {
                if let Some(side) = side {
                    commit(&side.object)?;
                    if side
                        .path
                        .split('/')
                        .any(|part| matches!(part, "" | "." | ".."))
                        || side.path.contains('\0')
                        || !paths.insert(&side.path)
                        || !matches!(
                            side.mode.as_str(),
                            "100644" | "100755" | "120000" | "160000"
                        )
                        || (side.mode == "160000") != matches!(side.content, Content::Submodule)
                    {
                        return Err(error::InvalidInventorySide::classified());
                    }
                }
            }
        }
        if self
            .target_projection
            .as_ref()
            .is_some_and(|projection| projection.conflicted_path_count > old_paths.len())
        {
            return Err(error::InvalidInventorySide::classified());
        }
        Ok(())
    }
}

impl Change {
    /// Absent sides describe additions/deletions; opaque present sides lack assessment evidence.
    #[must_use]
    pub fn content_available(&self) -> bool {
        self.old
            .iter()
            .chain(self.new.iter())
            .all(|side| matches!(side.content, Content::Text { .. }))
    }
}

/// Applies Git branch-ref restrictions to projection evidence.
fn valid_target_ref(value: &str) -> bool {
    let Some(suffix) = value.strip_prefix("refs/heads/") else {
        return false;
    };
    if suffix.is_empty()
        || value.ends_with(['/', '.'])
        || value.contains("..")
        || value.contains("@{")
        || value.chars().any(|character| {
            character.is_whitespace()
                || character.is_ascii_control()
                || matches!(character, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
    {
        return false;
    }
    suffix
        .split('/')
        .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

/// Computes the stable identity of an assessed source change.
pub fn change_id(
    kind: &str,
    old: Option<&Side>,
    new: Option<&Side>,
) -> Result<String, AssessmentError> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(kind, old, new))?)
    ))
}

/// Validates the full source identifier used by approval evidence.
pub fn commit(value: &str) -> Result<(), AssessmentError> {
    if value.len() != 40
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(error::InvalidCommit::classified());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Inventory, TargetProjection, commit};

    #[test]
    fn empty_inventory_requires_identical_trees_and_complete_evidence() {
        let mut inventory = Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "c".repeat(40),
            target_projection: None,
            changes: Vec::new(),
            complete: true,
        };
        inventory.validate().unwrap();
        inventory.complete = false;
        assert!(inventory.validate().is_err());
        inventory.complete = true;
        inventory.new_tree = "d".repeat(40);
        assert!(inventory.validate().is_err());
    }

    #[test]
    fn source_identifiers_require_full_lowercase_sha1() {
        commit(&"a".repeat(40)).unwrap();
        for invalid in ["A".repeat(40), "a".repeat(39), "g".repeat(40)] {
            assert!(commit(&invalid).is_err());
        }
    }

    #[test]
    fn target_projection_requires_distinct_valid_bases_and_conflict_evidence() {
        let mut inventory = Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "d".repeat(40),
            target_projection: Some(TargetProjection {
                target_ref: "refs/heads/main".to_owned(),
                old_base_commit: "e".repeat(40),
                new_base_commit: "f".repeat(40),
                conflicted_path_count: 0,
            }),
            changes: valid_changes(),
            complete: true,
        };
        inventory.validate().unwrap();

        let projection = inventory.target_projection.as_mut().unwrap();
        projection
            .new_base_commit
            .clone_from(&projection.old_base_commit);
        assert!(inventory.validate().is_err());

        inventory
            .target_projection
            .as_mut()
            .unwrap()
            .new_base_commit = "f".repeat(40);
        for invalid_ref in [
            "main",
            "refs/heads/",
            "refs/heads/bad:ref",
            "refs/heads/bad\0ref",
        ] {
            inventory.target_projection.as_mut().unwrap().target_ref = invalid_ref.to_owned();
            assert!(inventory.validate().is_err());
        }

        inventory.target_projection.as_mut().unwrap().target_ref = "refs/heads/main".to_owned();
        inventory
            .target_projection
            .as_mut()
            .unwrap()
            .old_base_commit = "invalid".to_owned();
        assert!(inventory.validate().is_err());
        inventory
            .target_projection
            .as_mut()
            .unwrap()
            .old_base_commit = "e".repeat(40);
        inventory
            .target_projection
            .as_mut()
            .unwrap()
            .conflicted_path_count = 1;
        inventory.changes.clear();
        inventory.old_tree = inventory.new_tree.clone();
        assert!(inventory.validate().is_err());
    }

    #[test]
    fn target_projection_rejects_identical_source_endpoints() {
        let mut inventory = projected_inventory();
        inventory.new_commit.clone_from(&inventory.old_commit);
        assert!(inventory.validate().is_err());
    }

    #[test]
    fn target_projection_rejects_conflicts_beyond_old_side_paths() {
        let mut inventory = projected_inventory();
        inventory
            .target_projection
            .as_mut()
            .unwrap()
            .conflicted_path_count = 1;
        assert!(inventory.validate().is_err());
    }

    #[test]
    fn target_projection_enforces_git_ref_format() {
        let mut inventory = projected_inventory();
        for invalid_ref in [
            "refs/heads/main..backup",
            "refs/heads/main@{old}",
            "refs/heads/main\u{1f}branch",
            "refs/heads/main branch",
            "refs/heads/main~branch",
            "refs/heads/main^branch",
            "refs/heads/main:branch",
            "refs/heads/main?branch",
            "refs/heads/main*branch",
            "refs/heads/main[branch",
            "refs/heads/main\\branch",
            "refs/heads/main/",
            "refs/heads/main.",
            "refs/heads/main.lock",
            "refs/heads/main//backup",
            "refs/heads/.hidden",
            "refs/heads/main/.hidden",
        ] {
            inventory.target_projection.as_mut().unwrap().target_ref = invalid_ref.to_owned();
            assert!(
                inventory.validate().is_err(),
                "accepted invalid target ref {invalid_ref:?}"
            );
        }
        inventory.target_projection.as_mut().unwrap().target_ref =
            "refs/heads/feature/valid".to_owned();
        inventory.validate().unwrap();
    }

    fn projected_inventory() -> Inventory {
        Inventory {
            old_commit: "a".repeat(40),
            new_commit: "b".repeat(40),
            old_tree: "c".repeat(40),
            new_tree: "d".repeat(40),
            target_projection: Some(TargetProjection {
                target_ref: "refs/heads/main".to_owned(),
                old_base_commit: "e".repeat(40),
                new_base_commit: "f".repeat(40),
                conflicted_path_count: 0,
            }),
            changes: valid_changes(),
            complete: true,
        }
    }

    fn valid_changes() -> Vec<super::Change> {
        vec![super::Change {
            id: super::change_id(
                "A",
                None,
                Some(&super::Side {
                    path: "file".to_owned(),
                    object: "f".repeat(40),
                    mode: "100644".to_owned(),
                    content: super::Content::Text {
                        text: "content".to_owned(),
                    },
                }),
            )
            .unwrap(),
            kind: "A".to_owned(),
            old: None,
            new: Some(super::Side {
                path: "file".to_owned(),
                object: "f".repeat(40),
                mode: "100644".to_owned(),
                content: super::Content::Text {
                    text: "content".to_owned(),
                },
            }),
        }]
    }
}
