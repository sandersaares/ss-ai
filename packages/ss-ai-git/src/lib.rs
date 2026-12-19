//! Immutable Git comparison and diff interpretation for skills.
#![cfg_attr(docsrs, feature(doc_cfg))]

mod git;
mod git_diff;

pub use git::{
    Comparison, DiffNameStatusEntry, GitFileChangeStatus, PostAnchorCommit, WorktreeInfo,
    commit_has_gitlinks, compare, diff_name_status_with_sizes, is_partial_clone,
    is_working_tree_clean, is_working_tree_clean_for_removal, list_worktrees,
    post_anchor_commit_paths, prefetch_diff_blobs, rev_parse_head, verify_commit_exists,
    verify_linked_worktree_belongs_to_origin, worktree_add_detached, worktree_checkout_detached,
    worktree_remove, worktree_remove_stale_registration,
};
pub use git_diff::{
    ExactPatchError, FileDiff, Hunk, PatchMap, blob_patch, normalize_path, parse, split_patches,
    validate_patch,
};
use ss_ai_runtime::Process;
#[cfg(test)]
use ss_ai_runtime::ProcessOutput;
