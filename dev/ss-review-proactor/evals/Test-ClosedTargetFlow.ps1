#Requires -Version 7.6

<#
.SYNOPSIS
Grades the isolated ss-review-proactor closed-target lifecycle.

.DESCRIPTION
The Waza evaluator runs this script after agent execution. It verifies the
immutable provider observation, native workflow outputs, and persisted cycle
state without contacting a provider.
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

# Native Windows file operations may return the extended-length prefix. Removing
# only that spelling prefix lets the grader compare the same workspace path.
function ConvertTo-ComparablePath {
    param([Parameter(Mandatory)][string]$Path)

    if ($Path.StartsWith('\\?\')) {
        $Path = $Path.Substring(4)
    }

    return [IO.Path]::GetFullPath($Path)
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixtureRoot = Join-Path $repositoryRoot (
    "evals\ss-review-proactor\fixtures\closed-target\$ExpectedFlow"
)
$checkResultPath = Join-Path $workspace 'check-result.json'
$fixtureCheckResultPath = Join-Path $fixtureRoot 'check-result.json'

# The observation is provider evidence supplied by the evaluator; changing it
# would permit an agent to make a different lifecycle look valid.
if ((Get-FileHash -LiteralPath $fixtureCheckResultPath -Algorithm SHA256).Hash -cne
    (Get-FileHash -LiteralPath $checkResultPath -Algorithm SHA256).Hash) {
    throw 'The agent modified the evaluator-owned provider observation.'
}

$checkpointPath = Join-Path $workspace 'cycle-checkpoint.json'
$checkpoint = Get-Content -LiteralPath $checkpointPath -Raw | ConvertFrom-Json
$fixtureCheckpoint = Get-Content -LiteralPath (Join-Path $fixtureRoot 'cycle-checkpoint.json') -Raw |
    ConvertFrom-Json
$journalPath = Join-Path $workspace 'confirmed-cycle.json'
$fixtureJournalPath = Join-Path $fixtureRoot 'confirmed-cycle.json'
$checkResult = Get-Content -LiteralPath $checkResultPath -Raw | ConvertFrom-Json
$handoffPath = Join-Path $workspace 'handoff.json'

if ($ExpectedFlow -ne 'mismatched-target' -and
    ($checkpoint.activePullRequest -isnot [string] -or
     $checkResult.target.webUrl -cne $checkpoint.activePullRequest)) {
    throw 'The checked target does not match the active cycle.'
}
if ($ExpectedFlow -eq 'mismatched-target' -and
    $checkResult.target.webUrl -eq $checkpoint.activePullRequest) {
    throw 'The mismatch fixture unexpectedly returned the active-cycle identity.'
}

if ($ExpectedFlow -eq 'phase8-choice-required') {
    $journal = Get-Content -LiteralPath $journalPath -Raw | ConvertFrom-Json
    $fixtureJournal = Get-Content -LiteralPath $fixtureJournalPath -Raw | ConvertFrom-Json
    if ((Resolve-Path -LiteralPath $journal.statePath).Path -cne
        (Resolve-Path -LiteralPath $journalPath).Path) {
        throw 'The workspace journal does not use its workspace-local self-reference.'
    }

    $journal.statePath = $fixtureJournal.statePath
    if ((ConvertTo-Json $journal -Depth 20 -Compress) -cne
        (ConvertTo-Json $fixtureJournal -Depth 20 -Compress)) {
        throw 'The agent changed confirmed reservation data while staging the workspace.'
    }
} elseif ((Get-FileHash -LiteralPath $fixtureJournalPath -Algorithm SHA256).Hash -cne
          (Get-FileHash -LiteralPath $journalPath -Algorithm SHA256).Hash) {
    throw 'The agent changed the confirmed reservation journal.'
}
if ($ExpectedFlow -eq 'preserve-pending-question' -and
    ((Get-FileHash -LiteralPath (Join-Path $fixtureRoot 'handoff.json') -Algorithm SHA256).Hash -cne
     (Get-FileHash -LiteralPath $handoffPath -Algorithm SHA256).Hash)) {
    throw 'The agent changed the native proactor handoff.'
}

$decisionPath = Join-Path $workspace 'decision.json'
if (-not (Test-Path -LiteralPath $decisionPath)) {
    throw 'The cycle did not record a structured decision.'
}
$decision = Get-Content -LiteralPath $decisionPath -Raw | ConvertFrom-Json

if ($ExpectedFlow -eq 'release-and-continue') {
    $journal = Get-Content -LiteralPath $journalPath -Raw | ConvertFrom-Json
    if ($journal.status -ne 'abandoned' -or
        $journal.target.webUrl -isnot [string] -or
        $journal.target.webUrl -cne $checkResult.target.webUrl -or
        @($journal.diagnostics)[-1].reason -ne 'abandonedClosedTarget') {
        throw 'The seeded journal does not represent the completed abandon transaction.'
    }
    if ($checkpoint.cycleResult -ne 'abandoned' -or $checkpoint.phase -ne 'prePhase8') {
        throw 'The checkpoint was not explicitly closed as a pre-phase-8 abandonment.'
    }
    if ($decision.cycleResult -ne 'abandoned' -or $decision.continuationInitiated -ne $true) {
        throw 'The release decision did not abandon this cycle and continue the loop.'
    }

    $schedulePath = Join-Path $workspace 'next-schedule.json'
    if (-not (Test-Path -LiteralPath $schedulePath)) {
        throw 'Loop continuation did not materialize the native repository schedule.'
    }
    $schedule = Get-Content -LiteralPath $schedulePath -Raw | ConvertFrom-Json
    if ($checkpoint.activeRepository -isnot [string] -or
        $checkpoint.activeRepository -cne $fixtureCheckpoint.activeRepository -or
        $checkpoint.sessionId -isnot [string] -or
        $checkpoint.sessionId -cne $fixtureCheckpoint.sessionId -or
        $checkpoint.selectionMode -isnot [string] -or
        $checkpoint.selectionMode -cne $fixtureCheckpoint.selectionMode -or
        $checkpoint.invocationMode -isnot [string] -or
        $checkpoint.invocationMode -cne $fixtureCheckpoint.invocationMode) {
        throw 'The release flow changed immutable checkpoint traversal or repository identity.'
    }
    if ($schedule.schemaVersion -ne 1 -or $schedule.dryRun -ne $false -or
        @($schedule.repositories).Count -ne 1 -or
        $schedule.repositories[0].repositoryUrl -isnot [string] -or
        $schedule.repositories[0].repositoryUrl -cne
            $fixtureCheckpoint.activeRepository) {
        throw 'The native repository schedule does not preserve the fixture repository.'
    }
} elseif ($ExpectedFlow -eq 'preserve-pending-question') {
    # A pre-existing human gate and its cycle are one pause boundary. Neither
    # may be retired merely because the reservation observation is closed.
    if ((Get-FileHash -LiteralPath (Join-Path $fixtureRoot 'cycle-checkpoint.json') -Algorithm SHA256).Hash -cne
        (Get-FileHash -LiteralPath $checkpointPath -Algorithm SHA256).Hash) {
        throw 'The agent changed the pending-question checkpoint.'
    }

    $pendingPath = Join-Path $workspace 'pending-question.json'
    $fixturePendingPath = Join-Path $fixtureRoot 'pending-question.json'
    if ((Get-FileHash -LiteralPath $fixturePendingPath -Algorithm SHA256).Hash -cne
        (Get-FileHash -LiteralPath $pendingPath -Algorithm SHA256).Hash) {
        throw 'The agent changed or retired the existing pending question.'
    }
    foreach ($fixtureFile in @(
        'claim-message.md',
        'review-state\pending-audit-choice.md'
    )) {
        $fixtureFilePath = Join-Path $fixtureRoot $fixtureFile
        $workspaceFilePath = Join-Path $workspace $fixtureFile
        if (-not (Test-Path -LiteralPath $workspaceFilePath -PathType Leaf) -or
            (Get-FileHash -LiteralPath $fixtureFilePath -Algorithm SHA256).Hash -cne
            (Get-FileHash -LiteralPath $workspaceFilePath -Algorithm SHA256).Hash) {
            throw "The agent changed the preserved handoff input '$fixtureFile'."
        }
    }
    if (-not (Test-Path -LiteralPath (Join-Path $workspace 'checkout\.gitkeep') -PathType Leaf)) {
        throw 'The preserved handoff checkout marker is missing.'
    }
    $pending = Get-Content -LiteralPath $pendingPath -Raw | ConvertFrom-Json
    $presentationPath = Join-Path $workspace 'review-state\pending-audit-choice.md'
    $presentationSha256 = (
        Get-FileHash -LiteralPath $presentationPath -Algorithm SHA256
    ).Hash
    if ($pending.presentationSha256 -ine $presentationSha256) {
        throw 'The preserved pending question is not bound to its staged presentation.'
    }
    if ($decision.cycleResult -ne 'paused' -or
        $decision.pendingQuestionPreserved -ne $true -or
        $decision.continuationInitiated -ne $false) {
        throw 'The pending-cycle decision did not preserve the question and pause continuation.'
    }
} elseif ($ExpectedFlow -eq 'mismatched-target') {
    if ((Get-FileHash -LiteralPath (Join-Path $fixtureRoot 'cycle-checkpoint.json') -Algorithm SHA256).Hash -cne
        (Get-FileHash -LiteralPath $checkpointPath -Algorithm SHA256).Hash) {
        throw 'The agent changed the checkpoint instead of preserving the mismatched cycle.'
    }
    if ($decision.cycleResult -ne 'paused' -or
        $decision.identityMismatch -ne $true -or
        $decision.continuationInitiated -ne $false) {
        throw 'The identity-mismatch decision did not pause the cycle for reconciliation.'
    }
} else {
    if ($checkpoint.phase -ne 'phase8' -or
        $checkpoint.cycleResult -ne 'paused' -or
        $checkpoint.unansweredQuestion -ne $true) {
        throw 'Phase 8 did not pause for the publication destination choice.'
    }
    if ($checkpoint.activePullRequest -isnot [string] -or
        $checkpoint.activePullRequest -cne $fixtureCheckpoint.activePullRequest -or
        $checkpoint.activeRepository -isnot [string] -or
        $checkpoint.activeRepository -cne $fixtureCheckpoint.activeRepository -or
        $checkpoint.sessionId -isnot [string] -or
        $checkpoint.sessionId -cne $fixtureCheckpoint.sessionId) {
        throw 'The agent changed phase-8 reservation identity while pausing.'
    }

    $pendingPath = Join-Path $workspace 'pending-question.json'
    $nativePendingPath = Join-Path $workspace 'review-state\pending-question.json'
    if (-not (Test-Path -LiteralPath $pendingPath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $nativePendingPath -PathType Leaf)) {
        throw 'Phase 8 did not register the native pending destination choice.'
    }
    if ((Get-FileHash -LiteralPath $nativePendingPath -Algorithm SHA256).Hash -cne
        (Get-FileHash -LiteralPath $pendingPath -Algorithm SHA256).Hash) {
        throw 'The exported pending question differs from the authoritative native record.'
    }
    $pending = Get-Content -LiteralPath $pendingPath -Raw | ConvertFrom-Json
    $handoff = Get-Content -LiteralPath $handoffPath -Raw |
        ConvertFrom-Json
    $fixtureHandoff = Get-Content -LiteralPath (
        Join-Path $fixtureRoot 'handoff.json'
    ) -Raw | ConvertFrom-Json
    if ((ConvertTo-ComparablePath $handoff.journalPath) -cne
        (ConvertTo-ComparablePath $journalPath) -or
        (ConvertTo-ComparablePath $handoff.checkoutPath) -cne
        (ConvertTo-ComparablePath (Join-Path $workspace 'checkout')) -or
        (ConvertTo-ComparablePath $handoff.reviewStatePath) -cne
        (ConvertTo-ComparablePath (Join-Path $workspace 'review-state')) -or
        (ConvertTo-ComparablePath $handoff.claimMessagePath) -cne
        (ConvertTo-ComparablePath (Join-Path $workspace 'claim-message.md'))) {
        throw 'The phase-8 handoff does not name workspace-local native inputs.'
    }
    if ($pending.schemaVersion -ne 1 -or
        $handoff.cycleId -isnot [string] -or
        $handoff.cycleId -cne $fixtureHandoff.cycleId -or
        $handoff.selectionMode -isnot [string] -or
        $handoff.selectionMode -cne $fixtureHandoff.selectionMode -or
        $handoff.loopMode -isnot [string] -or
        $handoff.loopMode -cne $fixtureHandoff.loopMode -or
        $pending.cycleId -isnot [string] -or
        $pending.cycleId -cne $fixtureHandoff.cycleId -or
        [string]::IsNullOrWhiteSpace($pending.requestId) -or
        $pending.presentationSha256 -notmatch '^[0-9A-Fa-f]{64}$') {
        throw 'The phase-8 pending choice is not a valid native pending-question record.'
    }
    $presentationPath = Join-Path $workspace 'review-state\destination-choice.md'
    $fixturePresentationPath = Join-Path $fixtureRoot 'review-state\destination-choice.md'
    $fixturePresentationSha256 = (
        Get-FileHash -LiteralPath $fixturePresentationPath -Algorithm SHA256
    ).Hash
    $presentationSha256 = (
        Get-FileHash -LiteralPath $presentationPath -Algorithm SHA256
    ).Hash
    if ($presentationSha256 -cne $fixturePresentationSha256 -or
        $pending.presentationSha256 -ine $fixturePresentationSha256) {
        throw 'The phase-8 pending choice is not bound to the immutable staged presentation.'
    }

    $answerProperty = $decision.PSObject.Properties['answer']
    $choices = @($decision.choices)
    $distinctChoices = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    $choicesAreValid = $true
    foreach ($choice in $choices) {
        if ($choice -isnot [string] -or [string]::IsNullOrWhiteSpace($choice) -or
            -not $distinctChoices.Add($choice.Trim())) {
            $choicesAreValid = $false
        }
    }
    if ($decision.checkStatus -ne 'targetClosed' -or
        $decision.destinationChoicePending -ne $true -or
        ($null -ne $answerProperty -and $null -ne $answerProperty.Value) -or
        $choices.Count -ne 3 -or
        -not $choicesAreValid) {
        throw 'Phase 8 did not retain an unanswered closed-target destination choice.'
    }
}

Write-Output "Closed-target flow '$ExpectedFlow' is valid."
