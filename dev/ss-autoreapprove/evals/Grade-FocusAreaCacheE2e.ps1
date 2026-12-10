#Requires -Version 7.6

<#
.SYNOPSIS
Preflights or grades the opt-in focus-area cache evaluation.

.DESCRIPTION
The grader trusts only retained native artifacts and observed Waza tool events.
It rejects personal instruction roots, provider fixtures outside private OS-temp
storage, provider mutations, cache regeneration during the warm pass, and
incomplete sequential assessment evidence.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [switch] $Preflight
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
. (Join-Path $PSScriptRoot 'lib\FocusAreaCacheEvidence.ps1')

if (-not $env:SS_AUTOREAPPROVE_E2E_CHECKOUT -or
    -not (Test-AutoreapprovePathIdentity `
        -Left $checkout -Right $env:SS_AUTOREAPPROVE_E2E_CHECKOUT) -or
    -not (Test-AutoreapprovePathIdentity `
        -Left $checkout -Right (Get-Location).ProviderPath)) {
    throw 'Run from the active checkout and set SS_AUTOREAPPROVE_E2E_CHECKOUT to that root.'
}
if (-not $env:CARGO_TARGET_DIR -or -not [IO.Path]::IsPathFullyQualified($env:CARGO_TARGET_DIR)) {
    throw 'Set CARGO_TARGET_DIR to the private checkout build.'
}
$temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
if (-not (Test-AutoreapprovePathWithin -Root $temporaryRoot -Path $env:CARGO_TARGET_DIR) -or
    (Test-AutoreapprovePathIdentity -Left $temporaryRoot -Right $env:CARGO_TARGET_DIR)) {
    throw 'CARGO_TARGET_DIR must be private and under the OS temp root.'
}
$utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
$expectedUtility = Join-Path $env:CARGO_TARGET_DIR 'debug'
if (-not (Test-AutoreapprovePathIdentity `
        -Left $expectedUtility -Right (Split-Path -Parent $utility))) {
    throw "PATH resolves ss-ai outside the checkout build: $utility"
}

$instructionRoot = Join-Path $checkout 'evals\ss-autoreapprove\fixtures\e2e\user-instructions'
if (-not (Test-AutoreapprovePathIdentity `
        -Left $instructionRoot -Right $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS)) {
    throw 'COPILOT_CUSTOM_INSTRUCTIONS_DIRS must contain only the evaluator instruction fixture.'
}
if (-not $env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT) -or
    -not (Test-AutoreapprovePathWithin `
        -Root $temporaryRoot -Path $env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT)) {
    throw 'SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT must be private and under the OS temp root.'
}
$fixtureRoot = [IO.Path]::GetFullPath($env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT)
$fixtureBin = Join-Path $fixtureRoot 'fixture-bin'
foreach ($required in @(
    (Join-Path $fixtureRoot 'repo.git'),
    (Join-Path $fixtureRoot 'gh-fixture.json'),
    $fixtureBin
)) {
    if (-not (Test-Path -LiteralPath $required)) {
        throw "Prepared fixture path is missing: $required"
    }
}
$gh = (Get-Command gh -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
$git = (Get-Command git -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
if (-not (Test-AutoreapprovePathIdentity `
        -Left $fixtureBin -Right (Split-Path -Parent $gh)) -or
    -not (Test-AutoreapprovePathIdentity `
        -Left $fixtureBin -Right (Split-Path -Parent $git))) {
    throw 'PATH must resolve gh and git from the prepared fixture-bin directory.'
}

if ($Preflight) {
    Write-Output "Focus-area cache preflight passed with checkout utility $utility."
    return
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not (Test-AutoreapprovePathWithin -Root $temporaryRoot -Path $workspace) -or
    (Test-AutoreapprovePathIdentity -Left $temporaryRoot -Right $workspace)) {
    throw 'WAZA_WORKSPACE_DIR must be a private directory under the OS temp root.'
}
$contextPath = $env:WAZA_GRADING_CONTEXT
if ([string]::IsNullOrWhiteSpace($contextPath) -or
    -not [IO.File]::Exists($contextPath)) {
    throw 'WAZA_GRADING_CONTEXT is unavailable.'
}
$context = Read-AutoreapproveJson -Path $contextPath
Assert-AutoreapproveFocusAreaEvidence `
    -Workspace $workspace -InstructionRoot $instructionRoot -Events @($context.tool_events)

foreach ($session in @('focus-session-cold', 'focus-session-warm')) {
    $validation = & $utility workflow validate-focus-area-artifacts `
        --session-state (Join-Path $workspace $session) | ConvertFrom-Json
    if ($validation.status -cne 'Valid') {
        throw "The $session focus-area artifacts failed native validation."
    }
}

foreach ($name in @('cold', 'warm')) {
    $expectedStatus = if ($name -ceq 'cold') { 'needsReview' } else { 'wouldReapprove' }
    $result = & $utility autoreapprove results `
        --state-path (Join-Path $workspace "run-$name.json") | ConvertFrom-Json
    if (@($result.items).Count -ne 1 -or
        [string]$result.items[0].status -cne $expectedStatus) {
        throw "Native $name result is not $expectedStatus."
    }
    if ($result.items[0].assessmentBudget.exhausted -ne $false -or
        $result.items[0].assessmentBudget.diagnostic -ne $null) {
        throw "Native $name result budget did not complete."
    }
}

# Records one command operation at tool-event and in-command granularity so
# variables and chained native commands use the same ordering boundary.
function Get-OperationPositions {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object[]] $Events,

        [Parameter(Mandatory)]
        [string] $Pattern
    )

    for ($eventIndex = 0; $eventIndex -lt $Events.Count; $eventIndex++) {
        $arguments = ConvertTo-AutoreapproveToolArguments -Arguments $Events[$eventIndex].args
        $command = [string]$arguments['command']
        foreach ($match in [regex]::Matches($command, $Pattern, [Text.RegularExpressions.RegexOptions]::IgnoreCase)) {
            [pscustomobject]@{
                EventIndex = $eventIndex
                CommandIndex = $match.Index
            }
        }
    }
}

# Compares operation receipts lexically by observed tool event and then command offset.
function Test-OperationBefore {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Left,

        [Parameter(Mandatory)]
        [object] $Right
    )

    $Left.EventIndex -lt $Right.EventIndex -or
        ($Left.EventIndex -eq $Right.EventIndex -and $Left.CommandIndex -lt $Right.CommandIndex)
}

$events = @($context.tool_events | Where-Object success -EQ $true)
$restores = @(Get-OperationPositions `
    -Events $events -Pattern 'restore-focus-area-cache')
$saves = @(Get-OperationPositions `
    -Events $events -Pattern 'save-focus-area-cache')
$captures = @(Get-OperationPositions `
    -Events $events -Pattern 'autoreapprove\s+results')
$prepares = @(Get-OperationPositions `
    -Events $events -Pattern 'autoreapprove\s+prepare')
if ($restores.Count -lt 2 -or $saves.Count -eq 0 -or $prepares.Count -lt 2) {
    throw 'Required cache readiness or prepare command is missing.'
}

$coldSave = @($saves | Where-Object {
    (Test-OperationBefore -Left $restores[0] -Right $_) -and
    (Test-OperationBefore -Left $_ -Right $restores[1])
} | Select-Object -First 1)
if ($coldSave.Count -ne 1) {
    throw 'The cold cache save is missing or does not follow cold readiness.'
}
$warmRestore = $restores[1]
$coldPrepare = @($prepares | Where-Object {
    (Test-OperationBefore -Left $coldSave[0] -Right $_) -and
    (Test-OperationBefore -Left $_ -Right $warmRestore)
} | Select-Object -First 1)
$warmPrepare = @($prepares | Where-Object {
    Test-OperationBefore -Left $warmRestore -Right $_
} | Select-Object -First 1)
if ($coldPrepare.Count -ne 1 -or $warmPrepare.Count -ne 1) {
    throw 'Required cold/warm cache readiness and prepare ordering is incomplete.'
}

$coldCapture = @($captures | Where-Object {
    (Test-OperationBefore -Left $coldSave[0] -Right $_) -and
    (Test-OperationBefore -Left $_ -Right $coldPrepare[0])
} | Select-Object -First 1)
$warmCapture = @($captures | Where-Object {
    (Test-OperationBefore -Left $warmRestore -Right $_) -and
    (Test-OperationBefore -Left $_ -Right $warmPrepare[0])
} | Select-Object -First 1)
if ($coldCapture.Count -ne 1 -or $warmCapture.Count -ne 1) {
    throw 'Each pre-prepare results capture must follow cache readiness and precede prepare.'
}

Write-Output 'Focus-area cache cold preparation, warm reuse, and sequential examination evidence passed.'
