```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

& {{SS_AI_EXECUTABLE}} workflow get-pending-writeup --queue-path {{FILE_GROUP_QUEUE}} --writeup-id {{WRITEUP_ID}} --staging-path {{STAGING_PATH}}
```

| Placeholder | Description |
| --- | --- |
| `SS_AI_EXECUTABLE` | Absolute executable path quoted as one PowerShell literal. |
| `FILE_GROUP_QUEUE` | Absolute private file-group journal path. |
| `WRITEUP_ID` | Exact durable writeup identifier returned by the journal. |
| `STAGING_PATH` | Exact absolute path for the finding payload. |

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
