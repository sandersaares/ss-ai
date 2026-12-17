# Stage 1: claim and prepare review shards

```text
ss-ai workflow prepare-next-reviewers --manifest-path "{{MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --output-directory "{{ATTEMPT_PARENT}}" --skill-root "{{SKILL_ROOT}}" [--count "{{OPEN_SLOTS}}"] [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}" --max-bytes "{{MAX_BYTES}}" [--context-path "{{CONTEXT_PATH}}"]
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute `review-work/manifest.json` path. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `ATTEMPT_PARENT` | Absolute parent directory for fresh reviewer attempts. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `OPEN_SLOTS` | Optional positive count. Omit to claim the native `availableSlots` value. |
| `PINNED_COMMIT` | Current full pinned commit, when the source record is commit-pinned. |
| `SOURCE_GENERATION` | Current source generation expected before the batch can claim work. |
| `MAX_BYTES` | Batch-response budget from 4096 through 65536; omit for the native default. |
| `CONTEXT_PATH` | Optional absolute canonical pull-request capture path. Omit outside pull-request reviews. |

The command claims and prepares one batch under the coordinator queue lock. A
successful result contains `source`, `items`, `claimedCount`, `remainingCount`,
`exhausted`, `claimBatchId`, `receiptSha256`, `occupiedSlots`,
`availableSlots`, `maxConcurrency`, and `truncatedByBudget`. Each item supplies `reviewerId`,
`attemptName`, `attemptDirectory`, `assignmentPath`, and the complete
`dispatchPrompt`. Bind every returned runtime `agent_id` through
`bind-dispatch.md` using the exact batch identity. Pass the `attemptName`
verbatim as the runtime `task` `name`. Forward each compact opaque `dispatchPrompt`
verbatim and separately; never summarize it, alter its paths, or truncate it.

When the command returns a file-delivery envelope, verify its `claimBatchId`
and `receiptSha256` before reading the spill path
with `view`/`view_range` or bounded `read-spill`; never rerun the claim. When
`truncatedByBudget` is `true`, repeat this command for the remaining open slots.
Unreturned queue items remain unclaimed.

If a batch reply is lost after commit, use `reconcile-dispatch.md`; do not
rerun this command while an unbound batch remains. A launch with an uncertain
outcome reserves its slot and must not be duplicated. A
replacement for a confirmed-stopped reviewer uses
`prepare-worker-assignment.md` with `--resume`; native replacement preparation
updates the existing `claimed` entry in place with the fresh attempt identity.
