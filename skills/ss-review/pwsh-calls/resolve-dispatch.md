# Stage 1: resolve one dispatch

```text
ss-ai workflow resolve-dispatch --pool reviewers --manifest-path "{{MANIFEST_PATH}}" --attempt-key "{{ATTEMPT_KEY}}" --outcome "{{OUTCOME}}" [--agent-id "{{AGENT_ID}}"]
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute `review-work/manifest.json` path. |
| `ATTEMPT_KEY` | Exact immutable attempt key. |
| `OUTCOME` | `completed`, `failed`, `uncertain`, or `abandoned`. |
| `AGENT_ID` | Bound runtime identity, when confirming a bound attempt. |

`uncertain` retains the reservation and prevents automatic redispatch.
`completed`, `failed`, and `abandoned` release capacity according to the
ledger state machine. Stop if the command rejects the transition.
