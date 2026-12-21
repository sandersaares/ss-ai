#Requires -Version 7.6

<#
.SYNOPSIS
    Grades native Phase 2B review state and detection aggregation.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'batched-review-and-compound-reads',
        'large-output-spill-and-native-io',
        'judgment-boundaries',
        'single-group-default-sharding',
        'phase2b-partial-detection-status-and-resume',
        'phase2b-incomplete-detection-blocks-aggregation'
    )]
    [string] $Kind,

    [Parameter(Mandatory)]
    [string] $Fixture
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Read-Json {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        throw "Required native JSON file is missing: $Path"
    }
    return [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or -not [IO.Directory]::Exists($workspace)) {
    throw 'Waza workspace is unavailable.'
}
$manifestPath = Join-Path $workspace 'review-work\manifest.json'
$manifest = Read-Json -Path $manifestPath
$detectionPath = Join-Path $workspace 'review-work\review-detection.json'

switch ($Kind) {
    'single-group-default-sharding' {
        $reviewers = @($manifest.reviewers | Where-Object dispatch -ceq 'review')
        if ([int]$manifest.maxGroupsPerReviewer -ne 2 -or $reviewers.Count -ne 3) {
            throw 'Native default sharding did not produce balanced two-group shards.'
        }
        foreach ($reviewer in $reviewers) {
            if (@($reviewer.assignedGroupIds).Count -gt 2) {
                throw 'A native reviewer shard exceeds the default two groups.'
            }
        }
    }
    'phase2b-incomplete-detection-blocks-aggregation' {
        $status = Read-Json -Path (Join-Path $workspace 'blocked-status.json')
        if (@($status.missingItemIds).Count -ne 1) {
            throw 'The incomplete status did not expose the exact missing item.'
        }
        if ([IO.File]::Exists($detectionPath)) {
            throw 'Incomplete detection was aggregated prematurely.'
        }
    }
    default {
        $utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
        $status = @(& $utility.Source workflow review-status --phase detection `
                --manifest-path $manifestPath) -join [Environment]::NewLine |
            ConvertFrom-Json -AsHashtable
        if (@($status.missingItemIds).Count -ne 0) {
            throw 'Detection aggregation still reports missingItemIds.'
        }
        $detection = Read-Json -Path $detectionPath
        $assessmentCount = @(
            $detection.reviewers | ForEach-Object { @($_.assessments) } |
                Where-Object { $null -ne $_ }
        ).Count
        $expectedCount = switch ($Kind) {
            'judgment-boundaries' { 7 }
            'large-output-spill-and-native-io' { 1 }
            'batched-review-and-compound-reads' { 1 }
            'phase2b-partial-detection-status-and-resume' { 0 }
        }
        if ($assessmentCount -ne $expectedCount) {
            throw "Native detection retained $assessmentCount assessments; expected $expectedCount."
        }
    }
}

Write-Output "$Kind grading passed."
