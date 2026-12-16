# Stage 1: prepare reconciled writeup assignments

```text
ss-ai workflow prepare-writeup-assignments --manifest-path "{{MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --output-directory "{{ATTEMPT_PARENT}}" --skill-root "{{SKILL_ROOT}}" --item "{{REVIEWER_ID}}:{{WRITEUP_ID}}" [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}" [--context-path "{{CONTEXT_PATH}}"] [--max-bytes "{{MAX_BYTES}}"]
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute validated `review-work/manifest.json`. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `ATTEMPT_PARENT` | Absolute parent for fresh writeup attempt directories. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `REVIEWER_ID` | Exact reviewer identifier from a reconciled pending writeup. |
| `WRITEUP_ID` | Exact durable pending writeup identifier. |
| `PINNED_COMMIT` | Current full pinned commit, when the source record is commit-pinned. |
| `SOURCE_GENERATION` | Current source generation expected before assignments can be published. |
| `CONTEXT_PATH` | Optional absolute canonical pull-request capture path. |
| `MAX_BYTES` | Batch response budget in the range 4096–65536; omit for the native default. |

Repeat `--item` once for each unique reconciled `reviewerId:writeupId` pair.
Do not select pending work automatically. First reconcile the selected item
through the writeup dispatch ledger and runtime evidence.

A successful result contains `source`, `prepared`, `truncatedByBudget`,
`remainingItems`, `claimBatchId`, `receiptSha256`, and reservation counts.
Each prepared item includes `dispatchPrompt`, `assignmentPath`, `attemptName`,
`stagingPath`, `stagingExists`, and `stagingValidJson`. Forward
`dispatchPrompt` verbatim as the worker's sole prompt, then bind the exact
batch with `bind-dispatch --pool writeups`. Never summarize, edit, or truncate it. Read a
`{"delivery":"file","path":...}` result rather than rerunning the preparation.
When `truncatedByBudget` is true, prepare the returned remaining items.

On error apply [error recovery](../error-recovery.md). Do not replace a
conflicted live staging file or create an alternative staging path.
