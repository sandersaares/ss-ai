# Stage 1: claim and prepare filter groups

```text
ss-ai workflow prepare-next-filter-groups --filter-manifest-path "{{FILTER_MANIFEST_PATH}}" --session-state "{{SESSION_STATE}}" --output-directory "{{ATTEMPT_PARENT}}" --skill-root "{{SKILL_ROOT}}" --count "{{OPEN_SLOTS}}" [--expected-commit "{{PINNED_COMMIT}}"] --expected-generation "{{SOURCE_GENERATION}}" --max-bytes "{{MAX_BYTES}}" [--context-path "{{CONTEXT_PATH}}"]
```

| Placeholder | Description |
| --- | --- |
| `FILTER_MANIFEST_PATH` | Absolute `review-filter/manifest.json` path. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `ATTEMPT_PARENT` | Absolute parent directory for fresh filter attempts. |
| `SKILL_ROOT` | Absolute installed `ss-review` skill root. |
| `OPEN_SLOTS` | Positive number of filter slots after active, uncertain, and replacement attempts reserve their slots. |
| `PINNED_COMMIT` | Current full pinned commit, when the source record is commit-pinned. |
| `SOURCE_GENERATION` | Current source generation expected before the batch can claim work. |
| `MAX_BYTES` | Batch-response budget from 4096 through 65536; omit for the native default. |
| `CONTEXT_PATH` | Optional absolute canonical pull-request capture path. Omit outside pull-request reviews. |

The command rejects work after filter decisions are sealed, then claims and
prepares one batch under the shared seal fence and coordinator queue lock. A
successful result contains `source`, `items`, `claimedCount`, `remainingCount`,
`exhausted`, and `truncatedByBudget`. Each item supplies `groupId`,
`decisionPath`, `attemptName`, `attemptDirectory`, `assignmentPath`, and the
complete `dispatchPrompt`.

Persist `{ attemptName, state: "dispatching", agentId: null }` for every item
before launching it. Pass the `attemptName` verbatim as the runtime `task`
`name`, use `reasoning_effort: "medium"`, and record the returned `agent_id`.
Forward each compact opaque `dispatchPrompt` verbatim and separately; never
summarize it, alter its paths, or truncate it.
When the response spills to a file, read the descriptor rather than rerunning the
claim. When `truncatedByBudget` is `true`, claim another bounded batch for the
remaining slots.

On a lost or uncertain launch, reconcile the committed `claimed` entry and
persisted attempt name with live runtime agents before replacing anything. The
uncertain attempt must reserve its slot and must not be duplicated by an
overlapping reconciliation pass. A
confirmed-stopped item uses `prepare-worker-assignment.md` for a fresh
`--phase filter` attempt without `--resume`; native preparation updates that
group's existing `claimed` entry in place.
