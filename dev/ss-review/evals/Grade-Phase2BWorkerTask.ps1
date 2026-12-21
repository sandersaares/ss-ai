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
    [string] $Fixture,

    # Waza pipes its final transcript to the program grader on stdin. Accepting
    # the payload keeps native PowerShell parameter binding from rejecting it.
    [Parameter(ValueFromPipeline)]
    [AllowNull()]
    [object] $UnusedStdin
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
        if ($reviewers.Count -ne 3) {
            throw 'Native default sharding did not produce balanced two-group shards.'
        }
        $assignedGroupIds = @()
        foreach ($reviewer in $reviewers) {
            $manifestGroupIds = @($reviewer.assignedGroupIds)
            if ($manifestGroupIds.Count -lt 1 -or $manifestGroupIds.Count -gt 2) {
                throw 'A native reviewer shard exceeds the default two groups.'
            }
            $inputPath = [string]$reviewer.inputPath
            $input = Read-Json -Path $inputPath
            $inputGroupIds = @($input.assignedGroupIds)
            if ((Compare-Object $manifestGroupIds $inputGroupIds -CaseSensitive) -ne $null) {
                throw 'A reviewer manifest shard differs from its persisted review input.'
            }
            if (@($input.items).Count -ne $inputGroupIds.Count) {
                throw 'A persisted review input does not contain its assigned groups.'
            }
            $assignedGroupIds += $manifestGroupIds
        }
        if ($assignedGroupIds.Count -ne 5 -or
            @($assignedGroupIds | Select-Object -Unique).Count -ne 5) {
            throw 'Native default sharding did not distribute every group exactly once.'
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
        $expectedFindingIds = @(switch ($Kind) {
            'judgment-boundaries' {
                @('case-02', 'case-04', 'case-07', 'case-08', 'case-10', 'case-11', 'case-14')
            }
            'large-output-spill-and-native-io' { @('SPILL-001') }
            'batched-review-and-compound-reads' { @('BATCH-001') }
            'phase2b-partial-detection-status-and-resume' { @() }
        })
        $actualFindingIds = @(
            foreach ($reviewer in @($detection['reviewers'])) {
                foreach ($assessment in @($reviewer['assessments'])) {
                    if ($null -eq $assessment) {
                        continue
                    }
                    $resolvedId = $null
                    foreach ($prop in @('findingId', 'candidateId', 'id')) {
                        if ($assessment.ContainsKey($prop) -and
                            -not [string]::IsNullOrWhiteSpace([string]$assessment[$prop])) {
                            $resolvedId = [string]$assessment[$prop]
                            break
                        }
                    }
                    if ($null -eq $resolvedId) {
                        throw 'Reviewer assessment does not include a findingId, candidateId, or id.'
                    }
                    $resolvedId
                }
            }
        )
        if ($assessmentCount -ne $expectedFindingIds.Count) {
            throw "Native detection retained $assessmentCount assessments; expected $($expectedFindingIds.Count)."
        }
        if (($expectedFindingIds.Count -gt 0 -or $actualFindingIds.Count -gt 0) -and
            $null -ne (Compare-Object $expectedFindingIds $actualFindingIds -CaseSensitive)) {
            throw "Native detection retained unexpected judgment outcomes: $($actualFindingIds -join ', ')."
        }
    }
}

Write-Output "$Kind grading passed."
