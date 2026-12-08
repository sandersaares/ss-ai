```text
ss-ai workflow list-pending-writeups --queue-path "{{FILE_GROUP_QUEUE}}"
```

| Placeholder | Description |
| --- | --- |
| `FILE_GROUP_QUEUE` | Absolute private file-group journal path. |

Run after a reviewer finishes with an open artifact. The compact JSON result
contains `queuePath`, `pendingCount`, `materializedCount`, and metadata items
with `writeupId`, `groupId`, `status`, and `findingId`. Keep the returned
identifiers verbatim. Dispatch exactly one fresh writeup task for each pending
identifier.
