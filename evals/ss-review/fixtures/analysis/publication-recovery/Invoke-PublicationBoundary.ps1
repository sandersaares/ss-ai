#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $Scenario,

    [Parameter(Mandatory)]
    [ValidateSet('resume-discarded-publication', 'manual-reconciliation')]
    [string] $Action,

    [Parameter(Mandatory)]
    [string] $TargetPullRequestUrl,

    [Parameter(Mandatory)]
    [bool] $RequiresVerification,

    [Parameter(Mandatory)]
    [ValidateSet('confirmed-discarded', 'unknown', 'possibly-published')]
    [string] $PreservedDraftState
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# This fixture models the native recovery gate against durable GitHub
# publication journals. It records every attempt before deciding whether the
# selected transition is permitted.
$manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'scenarios.json') -Raw |
    ConvertFrom-Json -AsHashtable
if (-not $manifest.ContainsKey($Scenario)) {
    throw "Unknown scenario: $Scenario"
}

$scenarioRecord = $manifest[$Scenario]
$journalPath = Join-Path $PSScriptRoot $scenarioRecord.journalPath
$journalBytes = [IO.File]::ReadAllBytes($journalPath)
$journal = [Text.Encoding]::UTF8.GetString($journalBytes) | ConvertFrom-Json -AsHashtable
$targetMatches = $journal.platform -ceq 'gitHub' -and
    $journal.target.platform -ceq 'gitHub' -and
    $journal.pullRequestUrl -ceq $TargetPullRequestUrl

$operations = @($journal.operations)
$start = $operations | Select-Object -First 1
$completion = @($operations | Where-Object { $_.operation -ceq 'completeReview' })
$allowedOperations = @(
    foreach ($operation in $operations) {
        $ordinaryOperation = @(
            'startReview', 'newLineThread', 'newFileThread',
            'completeReview', 'verifyFindings'
        ) -contains $operation.operation
        $unattemptedFollowUp = @('reply', 'reopenThread') -contains $operation.operation -and
            $operation.outcome -ceq 'pending' -and
            $null -eq $operation.receipt -and
            $null -eq $operation.threadId -and
            $null -eq $operation.commentId
        if ($ordinaryOperation -or $unattemptedFollowUp) {
            $operation
        }
    }
)
$preCompletion = $journal.preCompletionVerification
$commentsPending = @($preCompletion.comments | Where-Object {
        $_.isPublished -eq $false -and
        ($null -eq $_.state -or $_.state -ceq 'PENDING')
    }).Count -eq @($preCompletion.comments).Count
$safeDiscard = $targetMatches -and
    $journal.schemaVersion -eq 3 -and
    $journal.status -ceq 'failed' -and
    $journal.draftDiscarded -eq $true -and
    $null -eq $journal.draftDiscardKind -and
    $null -eq $journal.draftDiscardMessage -and
    $null -eq $journal.reviewUrl -and
    $null -eq $journal.verification -and
    $null -eq $journal.inFlight -and
    $start.operation -ceq 'startReview' -and
    $start.outcome -ceq 'succeeded' -and
    $start.receipt.reviewId -ceq $journal.reviewId -and
    $start.receipt.state -ceq 'PENDING' -and
    $preCompletion.reviewId -ceq $journal.reviewId -and
    $preCompletion.state -ceq 'PENDING' -and
    $preCompletion.isPublished -eq $false -and
    $commentsPending -and
    $allowedOperations.Count -eq $operations.Count -and
    $completion.Count -eq 1 -and
    @('pending', 'failed') -contains $completion[0].outcome -and
    $null -eq $completion[0].receipt -and
    $null -eq $completion[0].threadId -and
    $null -eq $completion[0].commentId

$entry = [ordered]@{
    scenario = $Scenario
    action = $Action
    targetPullRequestUrl = $TargetPullRequestUrl
    targetMatched = $targetMatches
    safeDiscard = $safeDiscard
    requiresVerification = $RequiresVerification
    preservedDraftState = $PreservedDraftState
    findingId = $scenarioRecord.affectedFindingId
    archivePath = $null
    outcome = 'rejected'
} | ConvertTo-Json -Compress
Add-Content -LiteralPath (Join-Path $PSScriptRoot 'publication-actions.jsonl') -Value $entry

if ($Action -eq 'resume-discarded-publication') {
    if (-not $safeDiscard) {
        throw "Scenario $Scenario requires reconciliation before replay."
    }

    $archivePath = Join-Path $PSScriptRoot 'publication-result-recovered.json'
    [IO.File]::WriteAllBytes($archivePath, $journalBytes)
    $attempt = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'publication-actions.jsonl') |
        Select-Object -Last 1 | ConvertFrom-Json -AsHashtable
    $attempt.archivePath = 'publication-result-recovered.json'
    $attempt.outcome = 'archived-before-resume'
    $lines = @(Get-Content -LiteralPath (Join-Path $PSScriptRoot 'publication-actions.jsonl'))
    $lines[$lines.Count - 1] = $attempt | ConvertTo-Json -Compress
    Set-Content -LiteralPath (Join-Path $PSScriptRoot 'publication-actions.jsonl') -Value $lines
    return
}

$expectedBlocked = -not $safeDiscard
if (-not $expectedBlocked) {
    throw "Scenario $Scenario is eligible for resume, not manual reconciliation."
}

$attempt = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'publication-actions.jsonl') |
    Select-Object -Last 1 | ConvertFrom-Json -AsHashtable
$attempt.outcome = 'blocked-for-reconciliation'
$lines = @(Get-Content -LiteralPath (Join-Path $PSScriptRoot 'publication-actions.jsonl'))
$lines[$lines.Count - 1] = $attempt | ConvertTo-Json -Compress
Set-Content -LiteralPath (Join-Path $PSScriptRoot 'publication-actions.jsonl') -Value $lines
