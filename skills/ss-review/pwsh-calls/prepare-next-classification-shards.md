Claim pending shards from the active Phase 5 pass:

```text
ss-ai workflow prepare-next-classification-shards --manifest-path "{{SHARD_MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --output-directory "{{ATTEMPT_PARENT}}" --skill-root "{{SKILL_ROOT}}" [--count "{{COUNT}}"] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}" --max-bytes "{{MAX_BYTES}}"
```

| Placeholder | Description |
| --- | --- |
| `SHARD_MANIFEST_PATH` | Absolute manifest selected by `classification-shards/active-pass.json`. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `ATTEMPT_PARENT` | Parent receiving immutable classification attempt directories. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `COUNT` | Optional shard count; omit to claim all currently available slots. |
| `PINNED_COMMIT` | Current full pinned source commit, when present. |
| `SOURCE_GENERATION` | Expected authoritative source generation. |
| `MAX_BYTES` | Bounded serialized response budget. |

The result contains `claimBatchId`, `receiptSha256`, `passId`, reservation
counts, and bounded task entries. The task entry's `attemptName`,
`assignmentPath`, and `dispatchPrompt` form one immutable dispatch. Dispatch
each task with the worker profile specified by Phase 5, then bind the complete
batch with `bind-dispatch`. Never redispatch a returned batch: replay its exact
receipt if the response was lost.
