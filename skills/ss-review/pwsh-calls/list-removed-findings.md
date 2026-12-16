# Stage 1: list removed findings

Resolve the executable and replace every placeholder:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$ssAi = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
& $ssAi workflow list-removed-findings --artifact-path '{{ARTIFACT_PATH}}'
```

| Placeholder | Description |
| --- | --- |
| `ARTIFACT_PATH` | Absolute `findings.json` artifact path. |
| `INDEX_PATH` | Optional absolute `finding-index.json` path. Pass it when available to include source resolution. |
| `AFTER` | Exact cursor from the prior page's `nextAfter`. Omit for the first page. |
| `LIMIT` | Positive page size. Omit to use the native default. |

Add `--index-path '{{INDEX_PATH}}'` when an index is available. Continue a page
with `--after '{{AFTER}}'`, and set `--limit '{{LIMIT}}'` when the default page
size is unsuitable.

Each page contains flattened typed records with `findingId`, `origin`, `title`,
`anchorPath`, `reason`, `removedUtc`, and `sourceFindingIds`. Supplying
`--index-path` also adds available `sources` and `unresolvedSourceIds`.

Continue from each `nextAfter` until `complete` is `true`; never infer exhaustion
from an empty page. If output spills as
`{"delivery":"file","path":...}`, read the complete page in bounded
`view_range` chunks or with bounded `read-spill` and do not rerun the command.
