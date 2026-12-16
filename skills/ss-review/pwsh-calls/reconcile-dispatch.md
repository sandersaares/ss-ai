# Stage 1: reconcile dispatch evidence

```text
ss-ai workflow reconcile-dispatch --pool "{{POOL}}" --manifest-path "{{MANIFEST_PATH}}" [--runtime-agents-path "{{RUNTIME_AGENTS_PATH}}"] [--after "{{AFTER}}"] [--apply]
```

| Placeholder | Description |
| --- | --- |
| `POOL` | `reviewers` or `classification-shards`. |
| `MANIFEST_PATH` | Absolute review-work manifest or current active Phase 5 pass manifest. |
| `RUNTIME_AGENTS_PATH` | Optional scoped runtime-agent snapshot. |
| `AFTER` | Opaque `nextAfter` cursor from the prior bounded page. |

Inspection is read-only. Review each bounded diagnostic, then rerun with
`--apply` only when the scoped evidence is current. Durable reviewer completion can become `completed` or
`recovered_completed`. Phase 5 reconciliation never ingests a staged file;
only confirmed `resolve-dispatch` termination can do that. An unmatched
unproven launch becomes `uncertain` and remains reserved.
