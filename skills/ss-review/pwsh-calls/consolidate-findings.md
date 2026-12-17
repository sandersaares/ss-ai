```text
ss-ai workflow consolidate-findings --reviewer-directory "{{SESSION_STATE}}/findings" --candidates-path "{{SESSION_STATE}}/merge-candidates.json" --plan-path "{{SESSION_STATE}}/merge-plan.json" --output-path "{{SESSION_STATE}}/findings.json" --manifest-path "{{MANIFEST_PATH}}" [--context-path "{{CONTEXT_PATH}}"]
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `SESSION_STATE` | Session state directory for this review. |
| `MANIFEST_PATH` | Absolute review-work manifest path used for the Phase 2C writeup gate. |
| `CONTEXT_PATH` | Absolute capture path. Supply `--context-path` for a PR review; omit it when the review has no pull request. |

The command validates the Phase 2C writeup gate, then validates candidate IDs
and every plan outcome before writing `findings.json`. With `--context-path`, it
also validates every final finding's `followUp`, including a destination
inherited by a merge, against the capture. It requires an outcome for every candidate cluster. If
adjudication is incomplete, the error reports the unadjudicated cluster indices
and finding IDs. Append an independent outcome with
`ss-ai workflow plan-append --kind mergePlan`, including a compatible
`keep-separate` outcome whose cluster shares a finding with an existing merge.
Use `--replace-index` only when a new merge extends one existing merge. When a
new merge combines multiple existing merges, initialize a fresh merge plan at a
new path with `ss-ai workflow plan-initialize --kind mergePlan`, append the
reconciled outcomes to that new plan, and run this command with the new plan
path. Run this command again after repairing every reported cluster.

On success, the command writes `findings.json` and emits `outputPath`,
`findingCount`, `mergedCount`, `carriedOverCount`, `candidateClusterCount`, and
`keptSeparateCount`. Do not continue with incomplete adjudication.
