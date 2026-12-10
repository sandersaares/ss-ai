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

$events = @($context.tool_events | Where-Object success -EQ $true)
$commands = @($events | ForEach-Object {
    $arguments = ConvertTo-AutoreapproveToolArguments -Arguments $_.args
    [pscustomobject]@{ Command = [string]$arguments['command']; Index = [array]::IndexOf([object[]]$events, $_) }
} | Where-Object Command -notlike '')
foreach ($pair in @(
    @{ First = 'save-focus-area-cache.+focus-session-cold'; Second = 'autoreapprove prepare.+run-cold\.json' }
    @{ First = 'restore-focus-area-cache.+focus-session-warm'; Second = 'autoreapprove prepare.+run-warm\.json' }
)) {
    $first = @($commands | Where-Object Command -match $pair.First)
    $second = @($commands | Where-Object Command -match $pair.Second)
    if ($first.Count -eq 0 -or $second.Count -eq 0 -or $first[0].Index -ge $second[0].Index) {
        throw "Required native command ordering is missing: $($pair.First) before $($pair.Second)."
    }
}

Write-Output 'Focus-area cache cold preparation, warm reuse, and sequential examination evidence passed.'
