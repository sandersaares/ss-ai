```text
ss-ai workflow get-pending-writeup --queue-path "{{FILE_GROUP_QUEUE}}" --writeup-id "{{WRITEUP_ID}}"
```

| Placeholder | Description |
| --- | --- |
| `FILE_GROUP_QUEUE` | Absolute private file-group journal path. |
| `WRITEUP_ID` | Exact durable writeup identifier returned by the journal. |

The JSON result contains `writeupId`, `groupId`, `status`, `findingId`, and the
complete bounded `assessment`. If `ss-ai` instead returns
`{"delivery":"file","path":...}`, read that path with `view` in bounded
`view_range` chunks or `grep`; do not rerun the command or shell-read it. Treat
the assessment as the detection reviewer's authoritative input, not a new
eligibility decision.
