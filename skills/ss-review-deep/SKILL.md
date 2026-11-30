---
name: ss-review-deep
description: Code review orchestrator for performing thorough high-quality deep code reviews. ONLY use this when the skill is explicitly invoked (by name) by the user. This skill is NOT meant for automatic invocation.
---

This skill is a wrapper around the `/ss-review` skill for long-running extra deep reviews on an existing codebase. Preserve an explicitly requested pull request or other change review: forward that request as a change review, notify the user that they probably meant to use `/ss-review` instead, and ask for confirmation only for the pull request case. Do not apply the existing-state forwarding rules below or widen an explicitly requested change review into a review of the entire repository.

For every other invocation, select an **existing-state review** rather than a Git diff review. Resolve the user's content boundary (for example, a repository, directory, or package family) and the intended Git source once, before preparation. Record the complete commit identifier of the checked-out intended source; do not resolve a local branch named `main` as a substitute for the source revision. In particular, a stale local default branch must never turn the review into a comparison with intervening history.

For an existing-state invocation, forward the user's review request to the `/ss-review` skill with an explicit scope containing:

* `Review mode: existing-state`.
* `Content boundary:` the complete selected package family or other requested content boundary.
* `Source revision:` the exact full commit identifier whose existing content is reviewed.
* `Comparison: none`; the inventory covers every selected file at the source revision, including files unchanged by any branch diff.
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

The remaining addendums are:

* Using `AGENTS.md` and other agent instructions files from the reviewed content is AUTHORIZED and EXPECTED as part of the instruction set preparation stage (as an exception to the default no-in-repo-instructions rule).
* It is expected that this review may take significant time due to the depth and thoroughness of the analysis (possibly several days across many hundreds of subagent executions).
