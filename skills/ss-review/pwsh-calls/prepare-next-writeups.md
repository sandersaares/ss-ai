# Stage 1: prepare bounded writeup assignments

```text
ss-ai workflow prepare-next-writeups --manifest-path "{{MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --output-directory "{{ATTEMPT_PARENT}}" --skill-root "{{SKILL_ROOT}}" --count "{{OPEN_SLOTS}}" [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}" --max-bytes "{{MAX_BYTES}}" [--cursor "{{CURSOR}}"] [--context-path "{{CONTEXT_PATH}}"]
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute review-work manifest v4 path. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `ATTEMPT_PARENT` | Absolute parent for fresh writeup attempt directories. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `OPEN_SLOTS` | Positive number of writeup slots available after active and uncertain attempts reserve their slots. |
| `PINNED_COMMIT` | Current full pinned commit, when the source record is commit-pinned. |
| `SOURCE_GENERATION` | Current source generation expected before the command can claim work. |
| `MAX_BYTES` | Response budget from 4096 through 65536. Omit for the native default. |
| `CURSOR` | Stable `nextCursor` from the preceding call. Omit on the first call. |
| `CONTEXT_PATH` | Optional absolute canonical pull-request capture path. |

The command validates the Phase 2B barrier and prepares immutable v4 `writeup`
assignments. Each item returns `reviewerId`, `writeupId`, `attemptName`,
`attemptDirectory`, `assignmentPath`, and a constant-size `dispatchPrompt`.
The batch also returns `claimBatchId`, `receiptSha256`, and reservation counts.
Pass each prompt verbatim to exactly one `ss-review-writeup` task, then bind the
batch with `bind-dispatch --pool writeups`. If `truncatedByBudget` is true,
call again only after the prior batch is bound or reconciled.

The command persists item-level claims in
`writeup-dispatch-claims.json` beside `MANIFEST_PATH`. Each claim binds the
reviewer and writeup IDs to the immutable attempt and assignment. Overlapping
calls and retries with the same cursor reconcile against this file and return
the original `attemptName`, `assignmentPath`, and `dispatchPrompt`; they do not
allocate another attempt. A corrupted or missing claimed attempt is an error
that requires reconciliation rather than speculative replacement.
