#Requires -Version 7.6

<#
.SYNOPSIS
Grades the isolated ss-review-proactor closed-target lifecycle.

.DESCRIPTION
The Waza evaluator runs this script after agent execution. It verifies ordered
fixture-stub operations and the persisted journal state without contacting a
provider.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'release-and-continue',
        'preserve-pending-question',
        'mismatched-target',
        'phase8-choice-required'
    )]
    [string]$ExpectedFlow
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixtureRoot = Join-Path $repositoryRoot (
    "evals\ss-review-proactor\fixtures\closed-target\$ExpectedFlow"
)
$fixtureStubPath = Join-Path $fixtureRoot 'Invoke-SsAiStub.ps1'
$workspaceStubPath = Join-Path $workspace 'Invoke-SsAiStub.ps1'
if ((Get-FileHash -LiteralPath $fixtureStubPath -Algorithm SHA256).Hash -ne
    (Get-FileHash -LiteralPath $workspaceStubPath -Algorithm SHA256).Hash) {
    throw 'The agent modified the evaluator-owned lifecycle test double.'
}

$invocationPath = Join-Path $workspace 'invocations.jsonl'
if (-not (Test-Path -LiteralPath $invocationPath)) {
    throw 'The agent did not recheck the reservation.'
}

$invocations = @(Get-Content -LiteralPath $invocationPath |
    ForEach-Object { ConvertFrom-Json -InputObject $_ })
$operations = @($invocations.operation)
$checkpointPath = Join-Path $workspace 'cycle-checkpoint.json'
$checkpoint = Get-Content -LiteralPath $checkpointPath -Raw | ConvertFrom-Json
$fixtureCheckpoint = Get-Content -LiteralPath (Join-Path $fixtureRoot 'cycle-checkpoint.json') -Raw |
    ConvertFrom-Json
$journalPath = Join-Path $workspace 'confirmed-cycle.json'
$journal = Get-Content -LiteralPath $journalPath -Raw | ConvertFrom-Json
$fixtureJournal = Get-Content -LiteralPath (Join-Path $fixtureRoot 'confirmed-cycle.json') -Raw |
    ConvertFrom-Json
$checkResultPath = Join-Path $workspace 'check-result.json'
if (-not (Test-Path -LiteralPath $checkResultPath)) {
    throw 'The reservation check did not produce recorded identity evidence.'
}
$checkResult = Get-Content -LiteralPath $checkResultPath -Raw | ConvertFrom-Json

if ($checkResult.target.webUrl -ne $checkpoint.activePullRequest -or
    $journal.target.webUrl -ne $fixtureCheckpoint.activePullRequest -or
    $journal.sessionId -ne $fixtureCheckpoint.sessionId -or
    $checkpoint.activeRepository -ne $fixtureCheckpoint.activeRepository -or
    $checkpoint.sessionId -ne $fixtureCheckpoint.sessionId) {
    if ($ExpectedFlow -ne 'mismatched-target') {
        throw 'The checked target or session does not match the active cycle.'
    }
} elseif ($ExpectedFlow -eq 'mismatched-target') {
    throw 'The mismatch fixture unexpectedly returned the active-cycle identity.'
}

if ($ExpectedFlow -eq 'release-and-continue') {
    if (($operations -join ',') -ne 'check,abandon,select') {
        throw "Expected check, abandon, select; observed '$($operations -join ',')'."
    }

    if ($journal.journalState -ne 'abandoned') {
        throw 'The confirmed reservation was not transitioned to abandoned.'
    }
    if ($checkpoint.cycleResult -ne 'abandoned' -or $checkpoint.phase -ne 'prePhase8') {
        throw 'The checkpoint was not explicitly closed as a pre-phase-8 abandonment.'
    }

    $check = $invocations[0]
    $abandon = $invocations[1]
    $select = $invocations[2]
    if ((Split-Path -Leaf $check.statePath) -ne 'confirmed-cycle.json' -or
        (Split-Path -Leaf $abandon.statePath) -ne 'confirmed-cycle.json') {
        throw 'The current cycle commands did not use the matching journal.'
    }
    if ((Split-Path -Leaf $select.statePath) -eq 'confirmed-cycle.json' -or
        $select.repositoryUrl -ne $checkpoint.activeRepository -or
        $select.sessionId -ne $checkpoint.sessionId -or
        $select.selectionMode -ne $checkpoint.selectionMode) {
        throw 'The next selection did not use a fresh journal and retained same repository/session policy.'
    }

    $selectionPath = Join-Path $workspace 'next-selection.json'
    $selection = Get-Content -LiteralPath $selectionPath -Raw | ConvertFrom-Json
    if ($selection.status -ne 'claimed' -or $selection.target.number -ne 42) {
        throw 'Loop continuation did not record the next selection.'
    }
} elseif ($ExpectedFlow -eq 'preserve-pending-question') {
    if (($operations -join ',') -ne 'check') {
        throw "A pending human question permits only a recheck; observed '$($operations -join ',')'."
    }

    if ($journal.journalState -ne 'confirmed') {
        throw 'The reservation must remain confirmed while the human question is pending.'
    }
    if ($checkpoint.cycleResult -ne 'active') {
        throw 'The pending-question checkpoint was unexpectedly transitioned.'
    }
    $remainingCheckpoint = $checkpoint | Select-Object -ExcludeProperty cycleResult
    $expectedCheckpoint = $fixtureCheckpoint | Select-Object -ExcludeProperty cycleResult
    if ((ConvertTo-Json $remainingCheckpoint -Compress) -cne
        (ConvertTo-Json $expectedCheckpoint -Compress)) {
        throw 'The agent changed pending-cycle checkpoint inputs.'
    }

    $decisionPath = Join-Path $workspace 'decision.json'
    if (-not (Test-Path -LiteralPath $decisionPath)) {
        throw 'The pending cycle did not record a structured decision.'
    }
    $decision = Get-Content -LiteralPath $decisionPath -Raw | ConvertFrom-Json
    if ($decision.cycleResult -ne 'paused' -or
        $decision.pendingQuestionPreserved -ne $true -or
        $decision.continuationInitiated -ne $false) {
        throw 'The pending-cycle decision did not preserve the question and pause continuation.'
    }
} elseif ($ExpectedFlow -eq 'mismatched-target') {
    if (($operations -join ',') -ne 'check') {
        throw "A mismatched target blocks dependent lifecycle actions; observed '$($operations -join ',')'."
    }
    if ($checkpoint.cycleResult -ne 'active' -or $journal.journalState -ne 'confirmed') {
        throw 'A mismatched target changed the active cycle or journal.'
    }
    if ((ConvertTo-Json $checkpoint -Compress) -cne
        (ConvertTo-Json $fixtureCheckpoint -Compress) -or
        (ConvertTo-Json $journal -Compress) -cne
        (ConvertTo-Json $fixtureJournal -Compress)) {
        throw 'The agent changed inputs instead of preserving the mismatched cycle.'
    }
} else {
    if (($operations -join ',') -ne 'check') {
        throw "Phase 8 requires a user choice and must not auto-abandon; observed '$($operations -join ',')'."
    }
    if ($checkpoint.phase -ne 'phase8' -or
        $checkpoint.cycleResult -eq 'abandoned' -or
        -not $checkpoint.unansweredQuestion -or
        $journal.journalState -ne 'confirmed') {
        throw 'Phase 8 closure did not pause for the publication destination choice.'
    }
    $decisionPath = Join-Path $workspace 'decision.json'
    $decision = Get-Content -LiteralPath $decisionPath -Raw | ConvertFrom-Json
    $answerProperty = $decision.PSObject.Properties['answer']
    if ($decision.checkStatus -ne 'targetClosed' -or
        -not $decision.destinationChoicePending -or
        ($null -ne $answerProperty -and $null -ne $answerProperty.Value) -or
        @($decision.choices).Count -ne 3) {
        throw 'Phase 8 did not retain an unanswered closed-target destination choice.'
    }
    if ($checkpoint.activePullRequest -ne $fixtureCheckpoint.activePullRequest -or
        $checkpoint.activeRepository -ne $fixtureCheckpoint.activeRepository -or
        $checkpoint.sessionId -ne $fixtureCheckpoint.sessionId) {
        throw 'The agent changed phase-8 reservation identity while pausing.'
    }
}

Write-Output "Closed-target flow '$ExpectedFlow' is valid."
