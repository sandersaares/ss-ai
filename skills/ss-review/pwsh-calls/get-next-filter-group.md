```text
ss-ai workflow next-review-item --queue-path "{{FILTER_QUEUE_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `FILTER_QUEUE_PATH` | Absolute `queuePath` returned by filter initialization. |

Call only when a precursor-worker slot is available. The result reports
`exhausted`, `item`, and `remainingCount`. For a live result, `item` contains
`groupId`, `fileCount`, and `decisionPath`; prepare and dispatch that exact
group immediately. A final live item can have `remainingCount: 0`. Only
`exhausted: true` with `item: null` permits stopping dequeue operations.

The schema version 2 queue records the claim in `claimed` and retains any
replacement attempt metadata. Initial rolling-pool refill uses
`prepare-next-filter-groups.md` rather than repeatedly calling this single-item
command. Use this recipe only for the retained single-item or recovery contract.

The command atomically claims one queue item. On failure, do not infer
exhaustion, duplicate the claim, or dispatch another worker; reconcile the queue
and apply [error recovery](../error-recovery.md).
