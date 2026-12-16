# Stage 1: validate dispatch integrity

```text
ss-ai workflow validate-dispatch-ledger --pool "{{POOL}}" --manifest-path "{{MANIFEST_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `POOL` | `filter-groups`, `reviewers`, `writeups`, or `classification-shards`. |
| `MANIFEST_PATH` | Absolute manifest authority for the selected pool. |

Stop on schema, authority, phantom-claim, or duplicate-binding errors. Inspect
`isClean`, `unboundCount`, `uncertainCount`, `unverifiedBindingCount`,
`peakOccupiedSlots`, and bounded diagnostics before yielding or declaring
the selected phase complete. Phase 5 validation includes unresolved attempts
from every retired pass in one cumulative count.
