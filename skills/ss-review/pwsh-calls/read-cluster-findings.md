# Stage 1: read one candidate cluster

Use the executable supplied by the assignment and replace every remaining
placeholder:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

& {{SS_AI_EXECUTABLE}} workflow read-cluster-findings --reviewer-directory '{{REVIEWER_DIRECTORY}}' --candidates-path '{{CANDIDATES_PATH}}' --cluster-index '{{CLUSTER_INDEX}}'
```

| Placeholder | Description |
| --- | --- |
| `SS_AI_EXECUTABLE` | Absolute executable path quoted as one PowerShell literal. |
| `REVIEWER_DIRECTORY` | Absolute directory containing durable reviewer finding artifacts. |
| `CANDIDATES_PATH` | Absolute `merge-candidates.json` path. |
| `CLUSTER_INDEX` | Zero-based candidate cluster index assigned to the adjudicator. |

For exact finding selection outside cluster adjudication, use the alternative
mode and repeat `--finding-id` for every requested identifier:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

& {{SS_AI_EXECUTABLE}} workflow read-cluster-findings --reviewer-directory '{{REVIEWER_DIRECTORY}}' --finding-id '{{FINDING_ID}}' --finding-id '{{FINDING_ID_2}}'
```

| Placeholder | Description |
| --- | --- |
| `SS_AI_EXECUTABLE` | Absolute executable path quoted as one PowerShell literal. |
| `FINDING_ID` | First exact finding identifier to read. |
| `FINDING_ID_2` | Another exact finding identifier; repeat the option as needed. |

Use the returned full typed finding records as the sole body-level evidence for
adjudication. If output is `{"delivery":"file","path":...}`, consume the spill
in bounded `view_range` chunks or with bounded `read-spill` until complete.
Never rerun the read or glob `findings/*.json` to reconstruct the assignment.
