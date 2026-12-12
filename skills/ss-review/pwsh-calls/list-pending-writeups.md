# Stage 1: list one private review journal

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

# Stage 2: list finished manifest reviewers

List all finished review dispatches:

```text
ss-ai workflow list-pending-writeups --manifest-path "{{MANIFEST_PATH}}" --all-finished --limit "{{LIMIT}}" [--cursor "{{NEXT_CURSOR}}"]
```

List selected reviewers:

```text
ss-ai workflow list-pending-writeups --manifest-path "{{MANIFEST_PATH}}" --reviewer-id "{{REVIEWER_ID}}" --reviewer-id "{{REVIEWER_ID_2}}" --limit "{{LIMIT}}" [--cursor "{{NEXT_CURSOR}}"]
```

| Placeholder | Description |
| --- | --- |
| `MANIFEST_PATH` | Absolute `review-work/manifest.json` path. |
| `REVIEWER_ID` | Exact finished review-dispatch reviewer identifier; repeat for a selected set. |
| `REVIEWER_ID_2` | Another exact reviewer identifier, when selecting multiple reviewers. Omit if unnecessary. |
| `LIMIT` | Positive page size; omit to use the command default. |
| `NEXT_CURSOR` | Exact `nextCursor` returned by the preceding manifest-mode call. Omit on the first page. |

`--manifest-path` requires either `--all-finished` or at least one
`--reviewer-id`; it cannot be combined with `--queue-path` or `--after`.
Manifest mode validates every selected reviewer in manifest order and is
read-only. Its response contains pending items plus `readyToSealReviewers` and
aggregate counts for inspected, open finished, sealed, active, and failed
reviewers. The cursor stream contains stable `writeup:<reviewerId>:<writeupId>`
items before stable `seal:<reviewerId>` entries.

Follow `nextCursor` until `complete: true`. Dispatch every returned pending item
not already active, then use `complete-finding-artifact.md` for every reviewer in
`readyToSealReviewers`. Do not mutate or reseal complete artifacts. If the
response exceeds the 16 KiB inline envelope, read the returned spill descriptor
instead of rerunning the listing command.
