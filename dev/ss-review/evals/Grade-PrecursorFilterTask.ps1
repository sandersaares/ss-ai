#Requires -Version 7.6

<#
.SYNOPSIS
    Grades real ss-ai semantic-filter and review-dispatch artifacts.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('path-pruning', 'content-pruning', 'content-inclusion',
        'matrix-to-review-dispatch')]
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

function Assert-Decision {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Workspace,
        [Parameter(Mandatory)][bool] $Inspected,
        [Parameter(Mandatory)][hashtable] $Relevant
    )

    $manifest = Read-Json -Path (Join-Path $Workspace 'review-filter\manifest.json')
    if ([int]$manifest.schemaVersion -ne 3 -or @($manifest.groups).Count -ne 1) {
        throw 'The real filter manifest is missing or invalid.'
    }
    $group = @($manifest.groups)[0]
    $attempts = @(
        Get-ChildItem -LiteralPath $group.outputDirectory -File -Filter 'attempt-*.json'
    )
    if ($attempts.Count -ne 1) {
        throw 'The filter worker must publish exactly one native attempt.'
    }
    $decision = Read-Json -Path $attempts[0].FullName
    if ([int]$decision.schemaVersion -ne 3 -or
        $decision.inspectedFileContents -ne $Inspected -or
        @($decision.decisions).Count -ne $Relevant.Count) {
        throw 'The persisted filter decision has incorrect native coverage.'
    }
    foreach ($item in @($decision.decisions)) {
        $id = [string]$item.focusAreaId
        if (-not $Relevant.ContainsKey($id) -or
            $item.relevant -ne $Relevant[$id] -or
            [string]::IsNullOrWhiteSpace([string]$item.reason)) {
            throw "The persisted decision for $id is incorrect."
        }
    }
}

$repository = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or -not [IO.Directory]::Exists($workspace)) {
    throw 'Waza workspace is unavailable.'
}
if (-not [IO.Directory]::Exists((Join-Path $repository $Fixture))) {
    throw "Evaluator fixture is missing: $Fixture"
}
if ($Kind -cin @('path-pruning', 'content-pruning', 'content-inclusion')) {
    if ([string]::IsNullOrWhiteSpace($env:WAZA_GRADING_CONTEXT) -or
        -not [IO.File]::Exists($env:WAZA_GRADING_CONTEXT)) {
        throw 'The delegated filter grader requires Waza tool-event context.'
    }
    $context = Read-Json -Path $env:WAZA_GRADING_CONTEXT
    . (Join-Path $repository 'dev\ss-review\evals\lib\SelfReviewEvidence.ps1')
}

switch ($Kind) {
    'path-pruning' {
        Assert-Decision -Workspace $workspace -Inspected $false -Relevant @{
            'focus-001' = $true; 'focus-002' = $false
            'focus-003' = $false; 'focus-004' = $true
        }
    }
    'content-pruning' {
        Assert-Decision -Workspace $workspace -Inspected $true -Relevant @{
            'focus-001' = $false; 'focus-002' = $false
            'focus-003' = $true; 'focus-004' = $false
        }
    }
    'content-inclusion' {
        Assert-Decision -Workspace $workspace -Inspected $true -Relevant @{
            'focus-001' = $true; 'focus-002' = $false
            'focus-003' = $true; 'focus-004' = $false
        }
    }
    'matrix-to-review-dispatch' {
        $filter = Read-Json -Path (Join-Path $workspace 'review-filter\manifest.json')
        $sealed = Read-Json -Path (Join-Path $workspace 'review-filter\sealed-decisions.json')
        $review = Read-Json -Path (Join-Path $workspace 'review-work\manifest.json')
        if ([int]$filter.schemaVersion -ne 3 -or [int]$sealed.schemaVersion -ne 3 -or
            @($sealed.groups).Count -ne 3 -or
            @($review.reviewers | Where-Object dispatch -ceq 'review').Count -ne 2) {
            throw 'The real filter did not seal the complete matrix.'
        }
        $excluded = @($review.reviewers | Where-Object focusAreaId -ceq 'focus-003')
        if ($excluded.Count -ne 1 -or $excluded[0].dispatch -cne 'excluded' -or
            @($excluded[0].assignedGroupIds).Count -ne 3) {
            throw 'The zero-match reviewer was not retained as excluded.'
        }
        foreach ($reviewer in @($review.reviewers | Where-Object dispatch -ceq 'review')) {
            $assignments = @(
                Get-ChildItem -LiteralPath $reviewer.outputDirectory -Directory -Force `
                    -Filter '.attempt-*-assignment'
            )
            if ($assignments.Count -ne 1) {
                throw "Reviewer $($reviewer.reviewerId) lacks one native assignment."
            }
        }
    }
}

if ($Kind -cin @('path-pruning', 'content-pruning', 'content-inclusion')) {
    $filterManifest = Read-Json -Path (Join-Path $workspace 'review-filter\manifest.json')
    $assignmentPaths = @($filterManifest.groups | ForEach-Object {
        $assignments = @(Get-ChildItem -LiteralPath ([string]$_.outputDirectory) `
            -Directory -Force -Filter '.attempt-*-assignment')
        $assignments | ForEach-Object {
            Join-Path $_.FullName 'assignment.json'
        }
    })
    Assert-ReviewManagedTurnZeroDispatch `
        -Events $context.tool_events `
        -AgentType 'ss-review-prep' `
        -ExpectedCount @($filterManifest.groups).Count `
        -AssignmentPaths $assignmentPaths
}

Write-Output "$Kind grading passed."
