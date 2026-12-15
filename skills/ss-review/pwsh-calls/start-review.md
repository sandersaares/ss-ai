```text
ss-ai workflow start-review --output-directory "{{SESSION_STATE}}/findings" --reviewer-id "{{REVIEWER_ID}}" --focus-area "{{FOCUS_AREA}}" --inventory-path "{{FILE_INVENTORY}}" --file-groups-path "{{FILE_GROUPS}}" --queue-path "{{FILE_GROUP_QUEUE}}" --progress-path "{{SESSION_STATE}}/review-progress/{{REVIEWER_ID}}.md" {{RESUME_FLAG}}
```

| Placeholder | Description |
| --- | --- |
| `SESSION_STATE` | Absolute review session-state directory. |
| `REVIEWER_ID` | Exact reviewer identifier from the work manifest. |
| `FOCUS_AREA` | Exact absolute focus-area snapshot path from the manifest. |
| `FILE_INVENTORY` | Immutable inventory snapshot path. |
| `FILE_GROUPS` | Immutable grouped-inventory snapshot path. |
| `FILE_GROUP_QUEUE` | This reviewer's private file-group journal path. |
| `RESUME_FLAG` | Expand to `--resume`, including on the first prepared reviewer dispatch. |

Run this once at review startup. It initializes or resumes the reviewer artifact
and journal, clears a validated failure marker on resume, and claims the current
or next group in one operation. Resume requires the prepared journal; it refuses
to reconstruct a missing journal from the full grouped inventory.

For an explicitly assigned missing-record repair, resume validation can reject
coverage before this command returns because a completed group lacks the named
assessment. Restore only that named assessment with
`pwsh-calls/record-file-assessment.md`, then retry this exact command with
`--resume`. Do not use that repair path for any other error, and do not weaken
normal resume validation.

The JSON result reports `artifactPath`, `detectionStatus`,
`pendingWriteupCount`, `exhausted`, `item`, `progressPath`, and
`progressExists`. The existence value is an observational snapshot, so the
latest `start-review` result takes precedence over an earlier
`worker-document --all` `fileStatus`. When `progressExists` is false, create the
checkpoint on the first update; do not probe it with `view` or `glob`.
Reviewer artifacts
use schema version 3 and contain no artifact-level status; Phase 2B signoff
lives in the schema version 7 journal's `detectionStatus`.

Continue processing an open detection shard. An already-complete shard is
terminal for ordinary review but may receive an explicitly assigned targeted
coverage repair. For that repair, correct the named assessments and enqueue
new findings, then explicitly re-sign the shard with
`complete-review-detection.md`. If `exhausted` is `true`, return the pending
writeup count for Phase 2C handoff; a zero count means this shard produced no
writeup units.

If the command returns `{"delivery":"file","path":...}`, read short lines from
that path in bounded `view_range` chunks. For an oversized single line, invoke
the resolved `ss-ai` executable with `read-spill --path <descriptor.path>
--offset <offset>`, substitute the descriptor path, and advance `--offset`
until `complete` is true. Never rerun the original command or use shell file
I/O.
