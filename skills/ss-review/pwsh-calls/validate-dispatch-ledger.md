# Stage 1: validate dispatch integrity

```text
ss-ai workflow validate-dispatch-ledger --pool reviewers --manifest-path "{{MANIFEST_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute `review-work/manifest.json` path. |

Stop on schema, authority, phantom-claim, or duplicate-binding errors. Inspect
`isClean`, `unboundCount`, `uncertainCount`, `unverifiedBindingCount`,
`peakOccupiedSlots`, and bounded diagnostics before yielding or declaring
Phase 2B complete.
