```text
ss-ai workflow next-review-item --queue-path "{{FOCUS_AREA_QUEUE}}"
```

Placeholders to replace:

| Placeholder | Description |
|-------------|-------------|
| `FOCUS_AREA_QUEUE` | Absolute `focusAreaQueuePath` returned by work initialization. |

Call only during Phase 2B when a review-worker slot is available. This queue
contains only `dispatch: "review"` assignments from `reviewWork` schema version
3; precursor filtering uses `get-next-filter-group.md` against the separate
filter-group queue. The JSON result has `exhausted`, `item`, and
`remainingCount`. When `exhausted` is false, `item` is the claimed manifest
entry; immediately dispatch that focus area. Even when `remainingCount` is
zero, the returned item still requires processing. Only `exhausted: true` with
`item: null` means no more focus areas remain to dispatch.

The schema version 2 coordinator queue records the reviewer in `claimed`.
Initial rolling-pool refill uses `prepare-next-reviewers.md` to prepare
multiple items atomically; this single-item recipe remains available for
retained recovery and compatibility.

The command exclusively locks and atomically updates the queue. On an error, do not infer exhaustion or dispatch an item. Report the error; lock contention can be retried after the competing command returns. An interrupted or uncertain claim requires manifest reconciliation, not a blind second dequeue.
