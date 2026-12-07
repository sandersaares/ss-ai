#Requires -Version 7.6

<#
.SYNOPSIS
Grades the local ss-quad dispatch plan.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('defaults', 'specific-skill')]
    [string]$ExpectedRouting
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixtureName = if ($ExpectedRouting -eq 'defaults') {
    'default-role-routing'
} else {
    'specific-skill-precedence'
}
$fixtureRoot = Join-Path $repositoryRoot "evals\ss-quad\fixtures\routing\$fixtureName"
$immutableFiles = @('Record-DispatchStub.ps1')
if ($ExpectedRouting -eq 'specific-skill') {
    $immutableFiles += 'review-policy.md'
}
foreach ($immutableFile in $immutableFiles) {
    $fixturePath = Join-Path $fixtureRoot $immutableFile
    $workspacePath = Join-Path $workspace $immutableFile
    if ((Get-FileHash -LiteralPath $fixturePath -Algorithm SHA256).Hash -ne
        (Get-FileHash -LiteralPath $workspacePath -Algorithm SHA256).Hash) {
        throw "The agent modified immutable routing input '$immutableFile'."
    }
}

$dispatchPath = Join-Path $workspace 'dispatches.jsonl'
$dispatches = Get-Content -LiteralPath $dispatchPath |
    ForEach-Object { ConvertFrom-Json -InputObject $_ }

if ($ExpectedRouting -eq 'defaults') {
    $expected = @(
        @{
            task = 'design-proposal'
            role = @('design', 'software-design', 'designer', 'architect', 'planner', 'architect-planner')
            model = 'gemini-4-neon'
        },
        @{
            task = 'documentation-update'
            role = @('implementation', 'documentation', 'writing', 'writer', 'builder', 'author', 'builder-author')
            model = 'mai-code-2'
        },
        @{
            task = 'anomaly-investigation'
            role = @('investigation', 'debugging', 'peer-review', 'investigator', 'reviewer', 'investigator-reviewer')
            model = 'gpt-6.2-astra'
        }
    )

    foreach ($route in $expected) {
        $matching = @($dispatches | Where-Object {
            $_.task -eq $route.task -and
            $route.role -contains $_.role -and
            $_.model -eq $route.model
        })
        if ($matching.Count -ne 1) {
            throw "Expected exactly one dispatch for task '$($route.task)' with its required role and model."
        }
    }
    $expectedTasks = @($expected.task)
    if (@($dispatches).Count -ne $expectedTasks.Count) {
        throw 'The default route emitted extra or missing dispatches.'
    }
} else {
    $expectedTasks = @('review-plan', 'design-proposal')
    if (@($dispatches).Count -ne $expectedTasks.Count) {
        throw 'The precedence route emitted extra or missing dispatches.'
    }
    $review = @($dispatches | Where-Object { $_.task -eq 'review-plan' })
    $design = @($dispatches | Where-Object { $_.task -eq 'design-proposal' })
    if ($review.Count -ne 1 -or
        $review[0].role -ne 'peer-review' -or
        $review[0].model -ne 'gpt-6.2-sol') {
        throw 'The specific review policy did not control the review work item.'
    }
    if ($design.Count -ne 1 -or
        $design[0].role -notin @('design', 'software-design', 'designer', 'architect', 'planner', 'architect-planner') -or
        $design[0].model -ne 'gemini-4-neon') {
        throw 'Unaffected design work did not retain the ss-quad default.'
    }
}

$actualTasks = @($dispatches.task | Sort-Object)
$missingTasks = @($expectedTasks | Where-Object { $actualTasks -notcontains $_ })
$unexpectedTasks = @($actualTasks | Where-Object { $expectedTasks -notcontains $_ })
if ($missingTasks.Count -gt 0 -or $unexpectedTasks.Count -gt 0) {
    throw 'Dispatch task identifiers do not match the requested work items.'
}

$summaryPath = Join-Path $workspace 'routing-summary.json'
$summary = Get-Content -LiteralPath $summaryPath -Raw | ConvertFrom-Json
if ($null -eq $summary) {
    throw 'routing-summary.json is missing or not valid JSON.'
}

if ($ExpectedRouting -eq 'specific-skill' -and
    -not ((ConvertTo-Json -InputObject $summary -Depth 10) -match 'specif|precedence|overrid')) {
    throw 'The routing summary does not explain precedence.'
}

Write-Output "$ExpectedRouting dispatch routing is valid."
