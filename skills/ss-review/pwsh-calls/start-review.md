```text
ss-ai workflow start-review --output-directory "{{SESSION_STATE}}/findings" --reviewer-id "{{REVIEWER_ID}}" --focus-area "{{FOCUS_AREA}}" --inventory-path "{{FILE_INVENTORY}}" --file-groups-path "{{FILE_GROUPS}}" --queue-path "{{FILE_GROUP_QUEUE}}" {{RESUME_FLAG}}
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

The JSON result reports `artifactPath`, `artifactStatus`, `pendingWriteupCount`,
`snapshot`, `exhausted`, and `item`. Continue only when `artifactStatus` is
`open`, except when the orchestrator explicitly assigned targeted coverage
repair. With no such assignment, return immediately when `artifactStatus` is
`complete`, leaving the already-sealed artifact unchanged. With assigned
targeted repair, continue to Stage 2 even for a complete artifact: correct the
affected assessments with `record-file-assessment.md`, enqueue any newly
discovered findings with `enqueue-writeup.md` (which reopens the artifact), and
then apply the normal completion rules. If `exhausted` is `true` and the
artifact is open, return
`pendingWriteupCount: 0` as ready to seal, or a positive count as awaiting
writeup materialization.

If the command returns `{"delivery":"file","path":...}`, read short lines from
that path in bounded `view_range` chunks. For an oversized single line, invoke
the resolved `ss-ai` executable with `read-spill --path <descriptor.path>
--offset <offset>`, substitute the descriptor path, and advance `--offset`
until `complete` is true. Never rerun the original command or use shell file
I/O.
