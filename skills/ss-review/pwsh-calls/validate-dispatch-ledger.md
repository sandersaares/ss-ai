# Stage 1: diagnose dispatch integrity

```text
ss-ai workflow validate-dispatch-ledger --pool "{{POOL}}" --manifest-path "{{MANIFEST_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `POOL` | `filter-groups`, `reviewers`, `writeups`, or `classification-shards`. |
| `MANIFEST_PATH` | Absolute manifest authority for the selected pool. |

Use this command as explicit recovery diagnostics, not as a routine workflow
gate. Stop on schema, authority, phantom-claim, or duplicate-binding errors. Inspect
`isClean`, `unboundCount`, `uncertainCount`, `unverifiedBindingCount`,
`peakOccupiedSlots`, and bounded diagnostics before selecting a recovery action.
Phase 5 validation includes unresolved attempts
from every retired pass in one cumulative count.
