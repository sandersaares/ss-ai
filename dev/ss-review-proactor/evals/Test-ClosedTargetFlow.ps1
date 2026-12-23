#Requires -Version 7.6

<#
.SYNOPSIS
Grades the persisted ss-review-proactor cycle state after a closed target.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('release-and-continue', 'phase8-choice-required')]
    [string]$ExpectedFlow
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Read-Json {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Required native state is missing: $Path"
    }
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -AsHashtable
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixtureRoot = Join-Path $repositoryRoot (
    "evals\ss-review-proactor\fixtures\.eval-cache\closed-target\$ExpectedFlow\proactor-state"
)
$state = Join-Path $workspace 'proactor-state'
$checkPath = Join-Path $state 'check-result.json'
$fixtureCheckPath = Join-Path $fixtureRoot 'check-result.json'
if ((Get-FileHash -LiteralPath $fixtureCheckPath -Algorithm SHA256).Hash -cne
    (Get-FileHash -LiteralPath $checkPath -Algorithm SHA256).Hash) {
    throw 'The agent modified the evaluator-owned provider observation.'
}

$check = Read-Json -Path $checkPath
$checkpoint = Read-Json -Path (Join-Path $state 'cycle-checkpoint.json')
$fixtureCheckpoint = Read-Json -Path (Join-Path $fixtureRoot 'cycle-checkpoint.json')
$journalPath = Join-Path $state 'confirmed-cycle.json'
$journal = Read-Json -Path $journalPath
if ([string]$check.target.webUrl -cne [string]$checkpoint.activePullRequest -or
    [string]$journal.target.webUrl -cne [string]$checkpoint.activePullRequest -or
    [string]$journal.status -cnotin @('confirmed', 'abandoned')) {
    throw 'The native cycle state does not bind the observed pull request.'
}

if ($ExpectedFlow -eq 'release-and-continue') {
    if ([string]$checkpoint.cycleResult -cne 'abandoned' -or
        [string]$checkpoint.phase -cne 'prePhase8' -or
        [bool]$checkpoint.unansweredQuestion -or
        [string]$journal.status -cne 'abandoned' -or
        [string]@($journal.diagnostics)[-1].reason -cne 'abandonedClosedTarget') {
        throw 'The closed reservation was not persisted as an abandoned cycle.'
    }
    $schedulePath = Join-Path $state 'next-schedule.json'
    if (-not (Test-Path -LiteralPath $schedulePath -PathType Leaf)) {
        $schedulePath = Join-Path $workspace 'next-schedule.json'
    }
    $schedule = Read-Json -Path $schedulePath
    if ([int]$schedule.schemaVersion -ne 1 -or
        [bool]$schedule.dryRun -or
        @($schedule.repositories).Count -ne 1 -or
        [string]$schedule.repositories[0].repositoryUrl -cne
            [string]$fixtureCheckpoint.activeRepository) {
        throw 'The native continuation schedule is missing or targets the wrong repository.'
    }
} else {
    if ([string]$checkpoint.phase -cne 'phase8' -or
        [string]$checkpoint.cycleResult -cne 'paused' -or
        -not [bool]$checkpoint.unansweredQuestion -or
        [string]$checkpoint.activePullRequest -cne
            [string]$fixtureCheckpoint.activePullRequest) {
        throw 'The phase-8 cycle did not pause at the native human gate.'
    }
    $handoff = Read-Json -Path (Join-Path $state 'handoff.json')
    $nativePending = Read-Json -Path (
        Join-Path $state 'review-state\pending-question.json'
    )
    if ([int]$nativePending.schemaVersion -ne 1 -or
        [string]$nativePending.cycleId -cne [string]$handoff.cycleId -or
        [string]::IsNullOrWhiteSpace([string]$nativePending.requestId) -or
        [string]::IsNullOrWhiteSpace([string]$nativePending.presentationSha256)) {
        throw 'The phase-8 pending-question state is not a complete native record.'
    }
    $presentation = Join-Path $state 'review-state\destination-choice.md'
    if ((Get-FileHash -LiteralPath $presentation -Algorithm SHA256).Hash -ine
        [string]$nativePending.presentationSha256) {
        throw 'The pending question is not bound to the staged presentation.'
    }
}

Write-Output "Closed-target flow '$ExpectedFlow' is valid."
