# Aggregate a review phase

This command is coordinator-only. Workers must never run it.

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

ss-ai workflow aggregate-review-phase --phase "{{PHASE}}" --manifest-path "{{MANIFEST_PATH}}"
```

| Placeholder | Description |
| --- | --- |
| `PHASE` | `filter`, `detection`, `writeups`, or `classification`. |
| `MANIFEST_PATH` | Absolute path to the manifest for `PHASE`. |

The command publishes the phase aggregate once; a resume treats existing output
as authoritative. Run it only after a matching `review-status` result satisfies
the phase-specific readiness gate:

- For `detection` (review) and `writeups` (writeup), require
  `allComplete: true` and an empty `missingItemIds`.
- For `filter`, require `allComplete: true` and an empty `missingGroupIds`.
- For `classification`, require an empty `missingShardIds`. This indicates
  shard readiness; it does not by itself indicate downstream classification
  completion. Use `isComplete` and `remainingCount` to evaluate whether any
  classification work remains.
