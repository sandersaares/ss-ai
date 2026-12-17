# Stage 1: reconcile durable Phase 2 progress

Resolve the executable and replace every placeholder:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
& $ssAi workflow review-status --phase '{{PHASE}}' --manifest-path '{{MANIFEST_PATH}}'
```

| Placeholder | Description |
| --- | --- |
| `PHASE` | `filter`, `detection`, or `writeups`, matching the Phase 2 pool being reconciled. |
| `MANIFEST_PATH` | Absolute filter or review-work manifest path for the active phase. |

Treat the command's durable result as the phase authority, not ad-hoc session
SQL rows. `allComplete` controls direct advancement. For `filter` and
`detection`, inspect `remainingIncompleteIds`, `incompleteClaims`,
`incompleteReviewers` (including `claimedUnstarted`, `exhaustedUnsigned`,
`inProgress`, and `corruptJournal`), and `failedReviewers`. For `writeups`,
inspect `remainingPendingWriteups`, whose records identify `reviewerId`,
`writeupId`, and `groupId`, together with `incompleteDetectionReviewerIds`.
Inspect `dispatchTelemetry` as read-only operational evidence. It reports
claim and completion counts, observed concurrency, claim-to-start latency,
vacancy latency, and empty-pool gaps from durable queue and attempt-local
diagnostics data. It never claims work or changes dispatch policy.
`observationScope: latestClaimPerWorkItem` means each work item contributes
only its latest retained claim; earlier superseded attempts are not included.

If output is `{"delivery":"file","path":...}`, read the complete spilled object
in bounded `view_range` chunks or with bounded `read-spill`; never rerun the
status command or shell-read the spill file. Use this result to recover every
unowned claim immediately and clear stale SQL tracking before entering the
phase validation gate.
