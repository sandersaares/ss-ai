# Semantic filter assignment

The coordinator supplies a verified `SOURCE_ROOT`, with `PINNED_COMMIT` and
`SOURCE_GENERATION` for a pinned source. Read reviewed content exclusively
there. If the root is missing or disagrees with the task's active scope
snapshot (`scope.md` or `scope-refresh-*.md`), stop and report the blocker. A
`scope-refresh-*.md` supersedes the retained historical `scope.md` during PR
freshness transitions. The worker never creates a worktree, runs `git
checkout`, or mutates checkout state.

Execute only the assigned filter group. Read `prompt`, `scope`, `workflowData`,
`focusAreaCatalog`, and `overview` through the prepared assignment reader to
completion. Apply the exact review mode, source identity, comparison, and
authorization switches from the immutable scope. `Comparison: none` means the
assigned existing-state content is eligible and no diff exists.

Compare the assigned group against every focus area in the full catalog. Every
chapter and every alternative applicability context matters, including
`effectiveScope`, `necessaryPathScope`, `origins`, and `uncertainties`. Read the full
snapshotted focus-area Markdown when the catalog is inconclusive or lacks an
embedded applicability map. Retain plausible matches; exclude a focus area only
when it is clearly unlikely to apply to every member of the group across every
section and alternative.

Use paths, grouping, and the overview first. When they decide relevance, do not
read reviewed file bodies and set `inspectedFileContents` to `false`. Do not
blanket-exclude Markdown: it can contain code examples, contracts, or
documentation guidance. When paths or grouping are ambiguous, inspect bounded
reviewed contents or the pinned diff authorized by the scope. Set
`inspectedFileContents` to `true` if any reviewed body or diff is read. Keep the
inspection read-only; do not build, test, execute, or modify reviewed code.

Write one complete `filterDecision` draft with a concrete nonblank reason for
every focus area. Persist it through [`pwsh-calls/record-filter-decision.md`](pwsh-calls/record-filter-decision.md)
using the assignment path. Apply [`error-recovery.md`](error-recovery.md) to command failures and
stop with the durable draft path if persistence cannot complete.
