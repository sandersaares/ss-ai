# Stage 1: resolve one dispatch

```text
ss-ai workflow resolve-dispatch --pool "{{POOL}}" --manifest-path "{{MANIFEST_PATH}}" --attempt-key "{{ATTEMPT_KEY}}" --outcome "{{OUTCOME}}" [--agent-id "{{AGENT_ID}}"]
```

| Placeholder | Description |
| --- | --- |
| `POOL` | `filter-groups`, `reviewers`, `writeups`, or `classification-shards`. |
| `MANIFEST_PATH` | Absolute manifest authority for the selected pool. |
| `ATTEMPT_KEY` | Exact immutable attempt key. |
| `OUTCOME` | `completed`, `failed`, `uncertain`, or `abandoned`. |
| `AGENT_ID` | Bound runtime identity, when confirming a bound attempt. |

`uncertain` retains the reservation and prevents automatic redispatch.
`completed`, `failed`, and `abandoned` release capacity according to the
ledger state machine. For Phase 5, confirmed `completed` or `failed`
resolution idempotently commits the declared staging plan when present; do
not resolve a still-running or uncertain worker as terminated. Stop if the
command rejects the transition.
