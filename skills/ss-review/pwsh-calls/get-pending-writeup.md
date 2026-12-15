```text
ss-ai workflow get-pending-writeup --queue-path "{{FILE_GROUP_QUEUE}}" --writeup-id "{{WRITEUP_ID}}" --staging-path "{{SESSION_STATE}}/staging/{{REVIEWER_ID}}/{{WRITEUP_ID}}.json"
```

| Placeholder | Description |
| --- | --- |
| `FILE_GROUP_QUEUE` | Absolute private file-group journal path. |
| `WRITEUP_ID` | Exact durable writeup identifier returned by the journal. |
| `SESSION_STATE` | Absolute review session-state directory. |
| `REVIEWER_ID` | Exact reviewer identifier that owns the pending writeup. |

The JSON result contains `writeupId`, `groupId`, `status`, `findingId`, the
complete bounded `assessment`, `stagingPath`, `stagingExists`, and
`stagingValidJson`. These status fields are observational; prefer this latest
result over the initial assignment's `worker-document --all` status. Do not
probe `STAGING_PATH` when `stagingExists` is false. Replay only when both
`stagingExists` and `stagingValidJson` are true; preserve receipt-conflict
handling instead of overwriting the staged file.

If `ss-ai` instead returns
`{"delivery":"file","path":...}`, read that path with `view` in bounded
`view_range` chunks or `grep`; do not rerun the command or shell-read it. Treat
the assessment as the detection reviewer's authoritative input, not a new
eligibility decision.
