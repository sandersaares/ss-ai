#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [string] $OutputRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Reads a native checkpoint document as a strict mutable object.
function Read-StageJson {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

# Publishes one complete evaluator-owned native checkpoint document.
function Write-StageJson {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Path,
        [Parameter(Mandatory)][object] $Value
    )

    $Value | ConvertTo-Json -Depth 50 -Compress |
        Set-Content -LiteralPath $Path -NoNewline
}

# Resolves the private draft path authorized by a native worker assignment.
function Get-AssignmentDraftPath {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $AssignmentPath)

    $assignment = Read-StageJson -Path $AssignmentPath
    return [string]$assignment.outputPath
}

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
$fixture = Join-Path $checkout `
    'evals\ss-review\fixtures\stages\phase3-deduplication-and-adjudication'
$skillRoot = Join-Path $checkout 'skills\ss-review'
if ([string]::IsNullOrWhiteSpace($OutputRoot)) {
    $OutputRoot = Join-Path $checkout `
        'evals\ss-review\fixtures\.eval-cache\stages\phase3-deduplication-and-adjudication'
}
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1).Source

$null = [IO.Directory]::CreateDirectory((Split-Path -Parent $OutputRoot))
$lock = [IO.File]::Open(
    "$OutputRoot.lock",
    [IO.FileMode]::OpenOrCreate,
    [IO.FileAccess]::ReadWrite,
    [IO.FileShare]::None
)
try {
    Remove-Item -LiteralPath $OutputRoot -Recurse -Force `
        -ErrorAction SilentlyContinue
    Copy-Item -LiteralPath $fixture -Destination $OutputRoot -Recurse

    $state = Join-Path $OutputRoot 'review-state'
    [IO.Path]::GetFullPath($state) |
        Set-Content -LiteralPath (Join-Path $OutputRoot 'review-state-path.txt') `
            -NoNewline
    $sourceRoot = [IO.Path]::GetFullPath((Join-Path $OutputRoot 'subject'))
    foreach ($generated in @(
        'review-source.json',
        'file-inventory.json',
        'file-groups.json',
        'review-filter',
        'review-work',
        'findings'
    )) {
        Remove-Item -LiteralPath (Join-Path $state $generated) -Recurse -Force `
            -ErrorAction SilentlyContinue
    }
    $null = [IO.Directory]::CreateDirectory((Join-Path $state 'findings'))

    $source = @(
        & $utility workflow prepare-source --session-state $state `
            --kind directorySnapshot --source-root $sourceRoot
    ) -join [Environment]::NewLine |
        ConvertFrom-Json -AsHashtable
    $scopePath = Join-Path $state 'scope.md'
    @(
        'Review mode: existing-state'
        'Content boundary: subject'
        "Source revision: directory snapshot $($source.sourceRoot)"
        'Comparison: none'
        'Pre-existing findings: excluded'
        'Repository instructions: not authorized'
        'Review cache lookup behavior in the existing subject.'
    ) -join "`n" | Set-Content -LiteralPath $scopePath -NoNewline
    'No additional reference material applies.' |
        Set-Content -LiteralPath (Join-Path $state 'references.md') -NoNewline

    $inventoryPath = Join-Path $state 'file-inventory.json'
    $groupsPath = Join-Path $state 'file-groups.json'
    & $utility workflow build-file-inventory --session-state $state `
        --mode existing-state --output-path $inventoryPath --replace | Out-Null
    & $utility workflow group-file-inventory --inventory-path $inventoryPath `
        --output-path $groupsPath --replace | Out-Null

    $filterReceipt = @(& $utility workflow create-review-filter `
        --scope-path $scopePath `
        --overview-path (Join-Path $state 'content-overview.md') `
        --inventory-path $inventoryPath `
        --file-groups-path $groupsPath `
        --focus-area-directory (Join-Path $state 'focus-areas') `
        --repository-root $sourceRoot `
        --output-directory (Join-Path $state 'review-filter') `
        --session-state $state) -join [Environment]::NewLine |
            ConvertFrom-Json -AsHashtable
    $filterManifestPath = [string]$filterReceipt.manifestPath
    $filterManifest = Read-StageJson -Path $filterManifestPath
    $filterWorkers = @(& $utility workflow prepare-filter-workers `
        --manifest-path $filterManifestPath --session-state $state `
        --skill-root $skillRoot --count 10) -join [Environment]::NewLine |
            ConvertFrom-Json -AsHashtable
    foreach ($worker in @($filterWorkers.items)) {
        $decisions = foreach ($focusArea in @($filterManifest.focusAreas)) {
            @{
                focusAreaId = [string]$focusArea.focusAreaId
                relevant = [string]$focusArea.focusAreaId -ceq 'focus-001'
                reason = if ([string]$focusArea.focusAreaId -ceq 'focus-001') {
                    'The cache replacement and read behavior are in scope.'
                } else {
                    'The selected cache behavior is covered by the primary focus area.'
                }
            }
        }
        $draftPath = Get-AssignmentDraftPath -AssignmentPath $worker.assignmentPath
        Write-StageJson -Path $draftPath -Value @{
            schemaVersion = 3
            groupId = [string]$worker.groupId
            inspectedFileContents = $true
            decisions = @($decisions)
        }
        & $utility workflow record-filter-decision `
            --manifest-path $filterManifestPath `
            --decision-path $draftPath `
            --assignment-path $worker.assignmentPath | Out-Null
    }
    $sealed = @(& $utility workflow validate-review-filter `
        --manifest-path $filterManifestPath --seal) -join [Environment]::NewLine |
            ConvertFrom-Json -AsHashtable
    if (-not $sealed.isValid -or -not $sealed.sealed) {
        throw 'Native review filter preparation did not produce a valid sealed checkpoint.'
    }

    $workReceipt = @(& $utility workflow create-review-work `
        --filter-manifest-path $filterManifestPath `
        --output-directory (Join-Path $state 'review-work') `
        --artifact-directory (Join-Path $state 'findings') `
        --max-groups-per-reviewer 2) -join [Environment]::NewLine |
            ConvertFrom-Json -AsHashtable
    $manifestPath = [string]$workReceipt.manifestPath
    $reviewers = @(& $utility workflow prepare-review-workers `
        --manifest-path $manifestPath --session-state $state `
        --skill-root $skillRoot) -join [Environment]::NewLine |
            ConvertFrom-Json -AsHashtable
    foreach ($reviewer in @($reviewers.items)) {
        $draftPath = Get-AssignmentDraftPath -AssignmentPath $reviewer.assignmentPath
        Write-StageJson -Path $draftPath -Value @{
            schemaVersion = 1
            reviewerId = [string]$reviewer.reviewerId
            excludedFiles = @()
            assessments = @(
                @{
                    findingId = 'R01-001'
                    path = 'src/cache.rs'
                    title = 'Record replaced'
                    evidence = @(@{ path = 'src/cache.rs'; line = 2 })
                    prose = 'Replacement lacks durable provenance.'
                }
                @{
                    findingId = 'R01-002'
                    path = 'src/cache.rs'
                    title = 'Distinguish miss'
                    evidence = @(@{ path = 'src/cache.rs'; line = 5 })
                    prose = 'Missing values need a distinct result.'
                }
                @{
                    findingId = 'R02-001'
                    path = 'src/cache.rs'
                    title = 'Preserve provenance'
                    evidence = @(@{ path = 'src/cache.rs'; line = 2 })
                    prose = 'The overwrite loses replacement history.'
                }
            )
        }
    }
    & $utility workflow aggregate-review-phase --phase detection `
        --manifest-path $manifestPath | Out-Null
    $detection = @(& $utility workflow validate-review-work `
        --manifest-path $manifestPath `
        --artifact-directory (Join-Path $state 'findings') `
        --phase detection) -join [Environment]::NewLine |
            ConvertFrom-Json -AsHashtable
    if (-not $detection.isValid) {
        throw 'Native review detection preparation did not produce a valid checkpoint.'
    }

    $details = @(
        @{
            title = 'Record the replaced cache entry'
            description = 'The replacement is not recorded.'
            reasoning = 'The cache overwrites an entry without recording its prior value.'
            consequence = 'The previous entry cannot be audited.'
            recommendedAction = 'Record the previous value before replacement.'
            line = 2
        }
        @{
            title = 'Distinguish a cache miss'
            description = 'Missing entries collapse into the value domain.'
            reasoning = 'No explicit miss state is returned.'
            consequence = 'Callers cannot distinguish absence from absence-sensitive values.'
            recommendedAction = 'Return a typed miss result.'
            line = 5
        }
        @{
            title = 'Preserve replacement provenance'
            description = 'The previous cache value is overwritten without a record.'
            reasoning = 'The operation duplicates the missing provenance observation.'
            consequence = 'Operators lose replacement history.'
            recommendedAction = 'Persist replacement provenance.'
            line = 2
        }
    )
    $writeups = @(& $utility workflow prepare-writeup-workers `
        --manifest-path $manifestPath --session-state $state `
        --skill-root $skillRoot --count $details.Count) -join [Environment]::NewLine |
            ConvertFrom-Json -AsHashtable
    $writeupItems = @($writeups.items)
    if ($writeupItems.Count -ne $details.Count) {
        throw 'Native writeup preparation produced an unexpected item count.'
    }
    for ($index = 0; $index -lt $writeupItems.Count; $index++) {
        $item = $writeupItems[$index]
        $detail = $details[$index]
        $draftPath = Get-AssignmentDraftPath -AssignmentPath $item.assignmentPath
        Write-StageJson -Path $draftPath -Value @{
            schemaVersion = 1
            finding = @{
                title = $detail.title
                description = $detail.description
                reasoning = $detail.reasoning
                consequence = $detail.consequence
                recommendedAction = $detail.recommendedAction
                references = @()
                impactedLocations = @()
                anchor = @{
                    kind = 'line'
                    path = 'src/cache.rs'
                    startLine = $detail.line
                    endLine = $detail.line
                    side = 'right'
                }
            }
        }
    }
    & $utility workflow aggregate-review-phase --phase writeups `
        --manifest-path $manifestPath | Out-Null
    $verified = @(& $utility workflow validate-review-work `
        --manifest-path $manifestPath `
        --artifact-directory (Join-Path $state 'findings') `
        --phase writeups) -join [Environment]::NewLine |
            ConvertFrom-Json -AsHashtable
    if (-not $verified.isValid) {
        throw 'Native Phase 2 fixture verification failed.'
    }
} finally {
    $lock.Dispose()
}

Write-Output "Prepared review stage fixture at $OutputRoot."
