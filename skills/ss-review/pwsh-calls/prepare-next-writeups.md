# Stage 1: prepare bounded writeup assignments

```text
ss-ai workflow prepare-next-writeups --manifest-path "{{MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --output-directory "{{ATTEMPT_PARENT}}" --skill-root "{{SKILL_ROOT}}" --count "{{OPEN_SLOTS}}" --max-bytes "{{MAX_BYTES}}" [--cursor "{{CURSOR}}"] [--context-path "{{CONTEXT_PATH}}"]
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute review-work manifest v4 path. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `ATTEMPT_PARENT` | Absolute parent for fresh writeup attempt directories. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `OPEN_SLOTS` | Positive number of writeup slots available after active and uncertain attempts reserve their slots. |
| `MAX_BYTES` | Response budget from 4096 through 65536. Omit for the native default. |
| `CURSOR` | Stable `nextCursor` from the preceding call. Omit on the first call. |
| `CONTEXT_PATH` | Optional absolute canonical pull-request capture path. |

The command validates the Phase 2B barrier and prepares immutable v3 `writeup`
assignments. Each item returns `reviewerId`, `writeupId`, `attemptName`,
`attemptDirectory`, `assignmentPath`, and a constant-size `dispatchPrompt`.
Persist the dispatch handle before launching and pass the returned prompt
verbatim to exactly one `ss-review-writeup` task. If `truncatedByBudget` is
true, call again with the returned `nextCursor`; continue the same operation
until `complete: true`. A lost reply requires reconciliation by attempt name,
assignment, and durable journal state; never guess that a prepared item was
not committed.
