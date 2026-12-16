# Stage 1: list one private review journal

```text
ss-ai workflow list-pending-writeups --queue-path "{{FILE_GROUP_QUEUE}}"
```

Continue a page:

```text
ss-ai workflow list-pending-writeups --queue-path "{{FILE_GROUP_QUEUE}}" --after "{{NEXT_AFTER}}" --limit "{{LIMIT}}"
```

| Placeholder | Description |
|-------------|-------------|
| `FILE_GROUP_QUEUE` | Absolute private file-group journal path. |
| `NEXT_AFTER` | Exact zero-based cursor from the prior page's `nextAfter`. |
| `LIMIT` | Positive page size; omit to use the command default. |

Use shard mode only for selected inspection after that shard has detection
signoff. Continue with `nextAfter` until `complete: true`; never treat an
incomplete empty page as exhaustion. The response reports `queuePath`, pending
items, counts, and the selected journal's materialization state.

# Stage 2: list the complete Phase 2C manifest

List the whole manifest:

```text
ss-ai workflow list-pending-writeups --manifest-path "{{MANIFEST_PATH}}" --limit "{{LIMIT}}" [--cursor "{{NEXT_CURSOR}}"]
```

List selected reviewers:

```text
ss-ai workflow list-pending-writeups --manifest-path "{{MANIFEST_PATH}}" --reviewer-id "{{REVIEWER_ID}}" --reviewer-id "{{REVIEWER_ID_2}}" --limit "{{LIMIT}}" [--cursor "{{NEXT_CURSOR}}"]
```

| Placeholder | Description |
|-------------|-------------|
| `MANIFEST_PATH` | Absolute `review-work/manifest.json` path. |
| `REVIEWER_ID` | Exact reviewer identifier; repeat for a selected set. |
| `REVIEWER_ID_2` | Another exact reviewer identifier, when selecting multiple reviewers. |
| `LIMIT` | Positive page size; omit to use the command default. |
| `NEXT_CURSOR` | Exact `nextCursor` returned by the preceding call. Omit on the first page. |

Without `--reviewer-id`, manifest mode is the Phase 2B entry gate for Phase
2C. It verifies the whole dispatch queue, every expected shard's
`detectionStatus: "complete"`, coverage, failure state, and sealed-filter
ownership before returning any work. If verification fails, recover the named
shards in Phase 2B and do not enumerate writeups. Selected mode performs the
equivalent detection check only for the named shards.

The cursor stream contains only
`writeup:<reviewerId>:<writeupId>` entries. Follow `nextCursor` until
`complete: true`, collect all pending work, and dispatch Phase 2C writeups
under the 24-slot rolling-pool rules. Reviewer detection signoff is already durable in its
journal, while each writeup signs itself off independently.
