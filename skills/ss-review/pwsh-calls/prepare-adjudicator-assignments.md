# Stage 1: prepare cluster adjudication assignments

```text
ss-ai workflow prepare-adjudicator-assignments --candidates-path "{{CANDIDATES_PATH}}" --reviewer-directory "{{REVIEWER_DIRECTORY}}" --session-state "{{SESSION_STATE}}" --scope-path "{{SCOPE_PATH}}" --output-directory "{{ATTEMPT_PARENT}}" --skill-root "{{SKILL_ROOT}}" [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}" [--manifest-path "{{MANIFEST_PATH}}"] [--context-path "{{CONTEXT_PATH}}"] [--cluster-index "{{CLUSTER_INDEX}}"] [--repository-instructions] [--include-pre-existing] [--max-bytes "{{MAX_BYTES}}"]
```

| Placeholder | Description |
| --- | --- |
| `CANDIDATES_PATH` | Absolute validated `merge-candidates.json`. |
| `REVIEWER_DIRECTORY` | Absolute directory containing reviewer finding artifacts. Omit only when the CLI's manifest-bound session default is authoritative. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `SCOPE_PATH` | Absolute immutable scope. Omit when `MANIFEST_PATH` supplies it. |
| `ATTEMPT_PARENT` | Absolute parent for fresh adjudicator attempts. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `MANIFEST_PATH` | Optional validated `review-work/manifest.json`; when present it supplies the scope. |
| `CONTEXT_PATH` | Optional absolute canonical pull-request capture path. |
| `CLUSTER_INDEX` | Zero-based candidate cluster index. Repeat to select a subset; omit to prepare every cluster. |
| `PINNED_COMMIT` | Current full pinned commit, when the source record is commit-pinned. |
| `SOURCE_GENERATION` | Current source generation expected before assignments can be published. |
| `MAX_BYTES` | Batch response budget in the range 4096–65536; omit for the native default. |

The native preparer computes overlapping connected components directly from
the candidate plan. A component with at most six clusters and twelve unique
findings becomes one grouped assignment whose `clusterIndices` cover the
complete component. Larger components fall back to one bounded assignment per
cluster. Each fallback carries the same scalar `componentId` and
`requiresCoordinatorReconciliation: true`; no worker receives an unbounded
adjacency list. Any individual candidate cluster with more than twelve unique
findings is invalid and must be partitioned before adjudication.

Prepare and dispatch no more than 16 active adjudicators in each sequential
batch. A result contains `source`, `prepared`, `truncatedByBudget`, and
`nextClusterIndices`. Each item supplies the exact authorized `clusterIndices`,
the scalar component metadata, and an opaque `dispatchPrompt`. Forward each
prompt verbatim and separately as the sole task prompt. A retry must repeat the
full grouped component selection; partial and out-of-scope selections fail.
Workers write only their private `outcome.json`; the orchestrator appends
bounded grouped outcomes and reconciles fallback drafts by `componentId` before
appending them to the shared merge plan.

When passing `--manifest-path`, preserve its `includePreExisting` and
`repositoryInstructions` authorizations through the matching
`--include-pre-existing` and `--repository-instructions` switches.

Read a `{"delivery":"file","path":...}` response rather than rerunning a
batch. When `truncatedByBudget` is true, continue with the remaining cluster
indices. Apply [error recovery](../error-recovery.md) on failure and never
substitute a stale skill-root snapshot.
