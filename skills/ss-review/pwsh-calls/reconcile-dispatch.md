# Stage 1: reconcile dispatch evidence

```text
ss-ai workflow reconcile-dispatch --pool "{{POOL}}" --manifest-path "{{MANIFEST_PATH}}" [--runtime-agents-path "{{RUNTIME_AGENTS_PATH}}"] [--after "{{AFTER}}"] [--apply]
```

| Placeholder | Description |
| --- | --- |
| `POOL` | `filter-groups`, `reviewers`, `writeups`, or `classification-shards`. |
| `MANIFEST_PATH` | Absolute manifest authority for the selected pool. |
| `RUNTIME_AGENTS_PATH` | Optional scoped runtime-agent snapshot. |
| `AFTER` | Opaque `nextAfter` cursor from the prior bounded page. |

Inspection is read-only. Review each bounded diagnostic, then rerun with
`--apply` only when the scoped evidence is current. Durable work completion can become `completed` or
`recovered_completed`. Phase 5 reconciliation never ingests a staged file;
only confirmed `resolve-dispatch` termination can do that. An unmatched
unproven launch becomes `uncertain` and remains reserved.
