# Stage 1: read the assigned candidate clusters

Use the executable supplied by the assignment and replace every remaining
placeholder:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

& {{SS_AI_EXECUTABLE}} workflow read-cluster-findings --reviewer-directory '{{REVIEWER_DIRECTORY}}' --candidates-path '{{CANDIDATES_PATH}}' --cluster-indices '{{CLUSTER_INDICES}}'
```

| Placeholder | Description |
| --- | --- |
| `SS_AI_EXECUTABLE` | Absolute executable path quoted as one PowerShell literal. |
| `REVIEWER_DIRECTORY` | Absolute directory containing durable reviewer finding artifacts. |
| `CANDIDATES_PATH` | Absolute `merge-candidates.json` path. |
| `CLUSTER_INDICES` | Comma-separated zero-based candidate cluster indices assigned to the adjudicator. The singular `--cluster-index` option may be repeated instead. |

The version 2 response contains a deduplicated, deterministic `requestedFindingIds`
and `findings` collection plus `clusterMembership`, which records the exact
finding IDs contributed by each requested cluster.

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
