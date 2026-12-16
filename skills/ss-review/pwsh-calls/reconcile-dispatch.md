# Stage 1: reconcile dispatch evidence

```text
ss-ai workflow reconcile-dispatch --pool reviewers --manifest-path "{{MANIFEST_PATH}}" [--runtime-agents-path "{{RUNTIME_AGENTS_PATH}}"] [--after "{{AFTER}}"] [--apply]
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute `review-work/manifest.json` path. |
| `RUNTIME_AGENTS_PATH` | Optional scoped runtime-agent snapshot. |
| `AFTER` | Opaque `nextAfter` cursor from the prior bounded page. |

Inspection is read-only. Review each bounded diagnostic, then rerun with
`--apply` only when the scoped evidence is current. Durable reviewer completion
can become `completed` or `recovered_completed`; an unmatched unproven launch
becomes `uncertain` and remains reserved.
