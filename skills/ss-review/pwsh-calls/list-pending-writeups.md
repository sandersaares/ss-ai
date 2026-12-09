```text
ss-ai workflow list-pending-writeups --queue-path "{{FILE_GROUP_QUEUE}}"
```

Continue a page:

```text
ss-ai workflow list-pending-writeups --queue-path "{{FILE_GROUP_QUEUE}}" --after "{{NEXT_AFTER}}" --limit "{{LIMIT}}"
```

| Placeholder | Description |
| --- | --- |
| `FILE_GROUP_QUEUE` | Absolute private file-group journal path. |
| `NEXT_AFTER` | Exact zero-based cursor from the prior page's `nextAfter`. |
| `LIMIT` | Positive page size; omit to use the command default. |

Run after a reviewer finishes with an open artifact. Continue with `nextAfter`
and the same positive `--limit` until `complete: true`; never treat
`items: []` on an incomplete page as exhaustion. The compact JSON contains
`queuePath`, `items`, `pendingCount`, `materializedCount`, `nextAfter`, and
`complete`. Keep identifiers verbatim and dispatch one `ss-review-writeup` task
for each pending identifier across all pages.
