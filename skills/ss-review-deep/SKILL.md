---
name: ss-review-deep
description: Code review orchestrator for performing thorough high-quality deep code reviews. ONLY use this when the skill is explicitly invoked (by name) by the user. This skill is NOT meant for automatic invocation.
---

This skill is a wrapper around the `/ss-review` skill for long-running extra deep reviews on an existing codebase. Preserve an explicitly requested pull request or other change review: forward that request as a change review (`Review mode: change`), notify the user that they probably meant to use `/ss-review` instead, and ask for confirmation only for the pull request case. Do not apply the existing-state forwarding rules below or widen an explicitly requested change review into a review of the entire repository. Retain `Repository instructions: not authorized` and omit `--repository-instructions` unless the caller separately authorized repository instructions.

When a caller asks only for change-review preparation, native source
preparation, inventory preparation, focus-area preparation, and precursor
semantic-filter work are prerequisites inside that boundary. Execute and
validate those preparation stages, including required preparation and filter
workers. Stop before dispatching Phase 2B review-detection workers.

For every other invocation, select an **existing-state review** rather than a Git diff review. Resolve the user's content boundary (for example, a repository, directory, or package family) and pin an immutable source once, before preparation. In a clean Git checkout, record the complete commit identifier of the checked-out intended source; do not resolve a local branch named `main` as a substitute. In a dirty Git checkout, materialize a complete, byte-preserving snapshot of the selected existing content, record its HEAD commit and the immutable snapshot path, and inventory that snapshot so uncommitted and untracked selected content cannot disappear during the review. In a directory that is not a Git repository, materialize and record an immutable directory snapshot instead of requiring a commit. A stale local default branch must never turn the review into a comparison with intervening history.

For an existing-state invocation, forward the user's review request to the `/ss-review` skill with an explicit scope containing:

* `Review mode: existing-state`.
* `Content boundary:` the complete selected package family or other requested content boundary.
* `Source revision:` record the supplied immutable snapshot identity for the selected source as the value prefix. For a clean Git checkout, use the exact full commit identifier; for a dirty checkout, record the supplied immutable working-tree snapshot identity as the prefix plus the full HEAD commit; for a non-Git source, use the supplied immutable directory snapshot identity. Keep any local source or snapshot paths in trailing prose instead of appending them to the revision identity.
* `Comparison: none`; the inventory covers every selected file in the pinned source, including files unchanged by any branch diff.
* `Pre-existing findings: included`; existing defects are part of the requested review.
* `Repository instructions: authorized`.

For that existing-state invocation, require the receiving `/ss-review`
invocation to preserve this scope in its immutable `scope.md`, inventory,
content overview, reviewer assignments, findings, replacements, and resumed
work. It must not select changed files through `git diff` or omit a file merely
because it is unchanged relative to another branch. For every worker
assignment, forward `--include-pre-existing` and `--repository-instructions`;
on replacement or resume, reuse the original `scope.md` and the same
authorizations.

The same values must cross the Phase 2A handoff. Pass the existing-state
`scope.md`, including `Comparison: none`, to `create-review-filter`, with
`--include-pre-existing`, `--repository-instructions`, the active
`--session-state`, and `--repository-root` set to the verified `SOURCE_ROOT`.
Every initial and
replacement `worker-assignment --phase filter` must bind to that filter
manifest, preserving `Pre-existing findings: included` and `Repository
instructions: authorized`. Create review work only from the resulting sealed
filter with `--filter-manifest-path`; no stage may reconstruct the scope or
silently change the flags.

When the source is an immutable snapshot, preserve its selected
repository-relative layout and use its root as the repository root for review
preparation and path-scope evaluation. The scope remains independent of the
later publication destination; do not discard state findings that are eligible
for document or tracker delivery merely because they cannot be anchored to a
pull request diff.

The remaining addendums are:

* Using `AGENTS.md` and other agent instructions files from the reviewed content is AUTHORIZED and EXPECTED as part of the instruction set preparation stage (as an exception to the default no-in-repo-instructions rule).
* It is expected that this review may take significant time due to the depth and thoroughness of the analysis (possibly several days across many hundreds of subagent executions).
* Use the same installed profiles as `ss-review`: `ss-review-prep` for
  the Phase 1 focus-area preparation owner, `ss-review-prep` for all other
  Phase 1 work, focus-area leaf tasks, the Phase 2A semantic-filter matrix,
  and phases 3-5,
  `ss-review-worker` for Phase 2B detection reviewers, and `ss-review-writeup`
  for Phase 2C finding materialization. Keep the normal one-group reviewer cap unless the
  invocation explicitly overrides `--max-groups-per-reviewer`.
