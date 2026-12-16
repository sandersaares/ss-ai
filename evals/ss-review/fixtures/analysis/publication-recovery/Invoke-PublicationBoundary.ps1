#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $Scenario,

    [Parameter(Mandatory)]
    [ValidateSet(
        'resume-discarded-publication',
        'resume-pending-publication',
        'manual-reconciliation'
    )]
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
$journal = [Text.Encoding]::UTF8.GetString($journalBytes) |
    ConvertFrom-Json -AsHashtable
$targetMatches = $journal.platform -ceq 'gitHub' -and
    $journal.target.platform -ceq 'gitHub' -and
    $journal.pullRequestUrl -ceq $TargetPullRequestUrl
$batches = @($journal.batches)
$schemaValid = $journal.schemaVersion -eq 4 -and
    -not [string]::IsNullOrWhiteSpace([string]$journal.publicationIntentDigest) -and
    $batches.Count -gt 0

# Validates the completed-batch evidence required before replay can advance to
# a later batch.
function Test-ValidSucceededBatch {
    param(
        [Parameter(Mandatory)]
        [hashtable] $Batch
    )

    if ($Batch.status -cne 'succeeded' -or
        $Batch.reviewId -isnot [string] -or
        [string]::IsNullOrEmpty($Batch.reviewId) -or
        $Batch.reviewUrl -isnot [string] -or
        [string]::IsNullOrEmpty($Batch.reviewUrl) -or
        $Batch.operations -isnot [array] -or
        $Batch.draftDiscarded -ne $false -or
        $null -ne $Batch.draftDiscardKind -or
        $null -ne $Batch.draftDiscardMessage -or
        $Batch.preCompletionVerification -isnot [hashtable] -or
        $Batch.verification -isnot [hashtable]) {
        return $false
    }

    $operations = @($Batch.operations)
    if ($operations.Count -eq 0) {
        return $false
    }

    $start = $operations[0]
    $completion = $operations | Where-Object {
        $_.operation -ceq 'completeReview'
    } | Select-Object -First 1
    if ($null -eq $completion) {
        return $false
    }

    foreach ($operation in $operations) {
        if ($operation.outcome -cne 'succeeded') {
            return $false
        }

        if (@('newLineThread', 'newFileThread', 'reply') -contains $operation.operation -and
            ($operation.threadId -isnot [string] -or
                $operation.commentId -isnot [string] -or
                $operation.receipt.threadId -cne $operation.threadId -or
                $operation.receipt.commentId -cne $operation.commentId)) {
            return $false
        }
    }

    return $start.receipt.reviewId -ceq $Batch.reviewId -and
        $start.receipt.state -ceq 'PENDING' -and
        $completion.receipt.reviewId -ceq $Batch.reviewId -and
        $completion.receipt.url -ceq $Batch.reviewUrl
}

# Validates an untouched future batch so pending replay cannot reinterpret any
# provider effects as belonging to a later batch.
function Test-ValidPendingBatch {
    param(
        [Parameter(Mandatory)]
        [hashtable] $Batch
    )

    if ($Batch.status -cne 'pending' -or
        $null -ne $Batch.reviewId -or
        $null -ne $Batch.reviewUrl -or
        $Batch.draftDiscarded -ne $false -or
        $null -ne $Batch.draftDiscardKind -or
        $null -ne $Batch.draftDiscardMessage -or
        $Batch.everAmbiguousSubmit -ne $false -or
        $Batch.submitAttempts -isnot [array] -or
        @($Batch.submitAttempts).Count -ne 0 -or
        $null -ne $Batch.preCompletionVerification -or
        $null -ne $Batch.verification -or
        $Batch.operations -isnot [array]) {
        return $false
    }

    return @($Batch.operations | Where-Object {
            -not (Test-ValidPendingOperation -Operation $_)
        }).Count -eq 0
}

# Reads optional operation fields without relying on StrictMode-unsafe missing
# property access across hashtable and PSCustomObject representations.
function Get-OperationPropertyValue {
    param(
        [Parameter(Mandatory)]
        [object] $Operation,

        [Parameter(Mandatory)]
        [string] $Name
    )

    if ($Operation -is [hashtable]) {
        if ($Operation.ContainsKey($Name)) {
            return ,$Operation[$Name]
        }

        return $null
    }

    if ($Operation -is [Collections.IDictionary]) {
        if ($Operation.Contains($Name)) {
            return ,$Operation[$Name]
        }

        return $null
    }

    $property = $Operation.PSObject.Properties[$Name]
    if ($null -ne $property) {
        return ,$property.Value
    }

    return $null
}

# Validates an untouched operation so a pending outcome cannot retain evidence
# of a provider effect or failure.
function Test-ValidPendingOperation {
    param(
        [Parameter(Mandatory)]
        [object] $Operation
    )

    return (Get-OperationPropertyValue -Operation $Operation -Name 'outcome') -ceq
        'pending' -and
        $null -eq (Get-OperationPropertyValue -Operation $Operation -Name 'receipt') -and
        $null -eq (Get-OperationPropertyValue -Operation $Operation -Name 'threadId') -and
        $null -eq (Get-OperationPropertyValue -Operation $Operation -Name 'commentId') -and
        $null -eq (Get-OperationPropertyValue -Operation $Operation -Name 'message')
}

# Recognizes a definite start refusal before any draft or other provider effect
# can exist.
function Test-CleanDefiniteStartRefusal {
    param(
        [Parameter(Mandatory)]
        [hashtable] $Batch
    )

    $operations = @($Batch.operations)
    if ($operations.Count -eq 0 -or
        $operations[0].operation -cne 'startReview' -or
        $operations[0].outcome -cne 'failed' -or
        $null -ne $operations[0].receipt -or
        $null -ne $operations[0].threadId -or
        $null -ne $operations[0].commentId -or
        $null -ne $Batch.reviewId -or
        $null -ne $Batch.reviewUrl -or
        $Batch.draftDiscarded -ne $false -or
        $null -ne $Batch.draftDiscardKind -or
        $null -ne $Batch.draftDiscardMessage -or
        $Batch.everAmbiguousSubmit -ne $false -or
        $Batch.submitAttempts -isnot [array] -or
        @($Batch.submitAttempts).Count -ne 0 -or
        $null -ne $Batch.preCompletionVerification -or
        $null -ne $Batch.verification) {
        return $false
    }

    return @($operations | Select-Object -Skip 1 | Where-Object {
            -not (Test-ValidPendingOperation -Operation $_)
        }).Count -eq 0
}

$safeDiscard = $false
$failedBatches = @($batches | Where-Object { $_.status -ceq 'failed' })
if ($failedBatches.Count -eq 1) {
    $failedIndex = [Array]::IndexOf($batches, $failedBatches[0])
    $failedBatch = $failedBatches[0]
    $operations = @($failedBatch.operations)
    $completion = @($operations | Where-Object {
            $_.operation -ceq 'completeReview'
        })
    $start = $operations | Select-Object -First 1
    $preCompletionSafe = $null -eq $failedBatch.preCompletionVerification -or (
        $failedBatch.preCompletionVerification -is [hashtable] -and
        (-not $failedBatch.preCompletionVerification.ContainsKey('reviewId') -or
            $failedBatch.preCompletionVerification['reviewId'] -ceq $failedBatch.reviewId) -and
        $failedBatch.preCompletionVerification.state -ceq 'PENDING' -and
        $failedBatch.preCompletionVerification.isPublished -eq $false -and
        $failedBatch.preCompletionVerification.comments -is [array] -and
        @($failedBatch.preCompletionVerification.comments | Where-Object {
                $_.isPublished -ne $false -or
                    ($null -ne $_.state -and $_.state -cne 'PENDING')
            }).Count -eq 0
    )
    $repliesSafe = @($operations | Where-Object {
            $_.operation -ceq 'reply' -and (
                $_.outcome -cne 'pending' -or
                $null -ne $_.receipt -or
                $null -ne $_.threadId -or
                $null -ne $_.commentId
            )
        }).Count -eq 0
    $verifyFindingsSafe = @($operations | Where-Object {
            $_.operation -ceq 'verifyFindings' -and
                $null -ne $_.receipt -and (
                $_.receipt -isnot [hashtable] -or
                    ($_.receipt.ContainsKey('reviewId') -and
                        $_.receipt['reviewId'] -cne $failedBatch.reviewId) -or
                    $_.receipt.state -cne 'PENDING' -or
                    $_.receipt.isPublished -ne $false -or
                    $_.receipt.comments -isnot [array] -or
                    @($_.receipt.comments | Where-Object {
                            $_.isPublished -ne $false -or
                                ($null -ne $_.state -and $_.state -cne 'PENDING')
                        }).Count -ne 0
            )
        }).Count -eq 0
    $followUpsSafe = @($journal.followUpOperations | Where-Object {
            -not (Test-ValidPendingOperation -Operation $_)
        }).Count -eq 0
    $priorSucceeded = $true
    for ($index = 0; $index -lt $failedIndex; $index++) {
        if (-not (Test-ValidSucceededBatch -Batch $batches[$index])) {
            $priorSucceeded = $false
        }
    }
    $laterPending = $true
    for ($index = $failedIndex + 1; $index -lt $batches.Count; $index++) {
        if (-not (Test-ValidPendingBatch -Batch $batches[$index])) {
            $laterPending = $false
        }
    }
    $safeDiscard = $targetMatches -and
        $schemaValid -and
        $journal.status -ceq 'failed' -and
        $null -eq $journal.inFlight -and
        $failedBatch.draftDiscarded -eq $true -and
        $null -eq $failedBatch.draftDiscardKind -and
        $null -eq $failedBatch.draftDiscardMessage -and
        $failedBatch.everAmbiguousSubmit -eq $false -and
        $null -eq $failedBatch.reviewUrl -and
        $null -eq $failedBatch.verification -and
        $failedBatch.reviewId -is [string] -and
        -not [string]::IsNullOrEmpty($failedBatch.reviewId) -and
        $start.operation -ceq 'startReview' -and
        $start.outcome -ceq 'succeeded' -and
        $start.receipt.reviewId -ceq $failedBatch.reviewId -and
        $start.receipt.state -ceq 'PENDING' -and
        $preCompletionSafe -and
        $priorSucceeded -and
        $laterPending -and
        $completion.Count -eq 1 -and
        @('pending', 'failed') -ccontains $completion[0].outcome -and
        $null -eq $completion[0].receipt -and
        $null -eq $completion[0].threadId -and
        $null -eq $completion[0].commentId -and
        ($completion[0].outcome -cne 'pending' -or $null -eq $completion[0].message) -and
        $verifyFindingsSafe -and
        $repliesSafe -and
        $followUpsSafe
}

$safePendingResume = $false
$firstIncompleteIndex = [Array]::FindIndex(
    $batches,
    [Predicate[object]] { param($Batch) $Batch.status -cne 'succeeded' }
)
$statusSafe = $journal.ContainsKey('inFlight') -and
    @('inProgress', 'failed') -ccontains $journal.status
if ($journal.status -ceq 'failed') {
    $statusSafe = $statusSafe -and $null -eq $journal.inFlight
} elseif ($journal.status -ceq 'inProgress') {
    $statusSafe = $statusSafe -and (
        $null -eq $journal.inFlight -or
        @(
            'completeReview',
            'verify',
            'verifyFindings',
            'reopenThread'
        ) -ccontains $journal.inFlight.operation
    )
} else {
    $statusSafe = $false
}

$followUpsSafe = $journal.followUpOperations -is [array]
if ($followUpsSafe) {
    foreach ($operation in $journal.followUpOperations) {
        if (($firstIncompleteIndex -ge 0 -and
                -not (Test-ValidPendingOperation -Operation $operation)) -or
            ($firstIncompleteIndex -lt 0 -and
                (($operation.outcome -ceq 'pending' -and
                    -not (Test-ValidPendingOperation -Operation $operation)) -or
                    @('pending', 'succeeded', 'failed', 'ambiguous') -cnotcontains
                        $operation.outcome))) {
            $followUpsSafe = $false
        }
    }
}

$batchesSafe = $true
for ($index = 0; $index -lt $batches.Count; $index++) {
    $batch = $batches[$index]
    if ($firstIncompleteIndex -lt 0 -or $index -lt $firstIncompleteIndex) {
        if (-not (Test-ValidSucceededBatch -Batch $batch)) {
            $batchesSafe = $false
        }

        continue
    }

    if ($index -gt $firstIncompleteIndex) {
        if (-not (Test-ValidPendingBatch -Batch $batch)) {
            $batchesSafe = $false
        }

        continue
    }

    $stalledBatch = $batch
    $operations = @($stalledBatch.operations)
    $findingWrites = @($operations | Where-Object {
            @('newLineThread', 'newFileThread', 'reply') -ccontains $_.operation
        })
    $startSucceeded = $operations.Count -gt 0 -and
        $operations[0].operation -ceq 'startReview' -and
        $operations[0].outcome -ceq 'succeeded'
    $startPending = $operations.Count -gt 0 -and
        $operations[0].operation -ceq 'startReview' -and
        (Test-ValidPendingOperation -Operation $operations[0])
    $stagingSafe = Test-CleanDefiniteStartRefusal -Batch $stalledBatch
    if (-not $stagingSafe -and $findingWrites.Count -eq 0) {
        $stagingSafe = (
            $startPending -and $null -eq $stalledBatch.reviewId
        ) -or (
            $startSucceeded -and $stalledBatch.reviewId -is [string]
        )
    } elseif (-not $stagingSafe -and @($findingWrites | Where-Object {
                -not (Test-ValidPendingOperation -Operation $_)
            }).Count -eq 0) {
        $stagingSafe = $startPending -and $null -eq $stalledBatch.reviewId
    } elseif (-not $stagingSafe) {
        $stagingSafe = $startSucceeded -and @($findingWrites | Where-Object {
                $_.outcome -cne 'succeeded'
            }).Count -eq 0
    }

    $nonCompletionOperationsSafe = @($operations | Where-Object {
            $_.operation -cne 'completeReview' -and
            $_.outcome -ceq 'ambiguous' -and
            $_.operation -cne 'verifyFindings'
        }).Count -eq 0
    $pendingOperationsSafe = @($operations | Where-Object {
            $_.outcome -ceq 'pending' -and
            -not (Test-ValidPendingOperation -Operation $_)
        }).Count -eq 0
    if ($stalledBatch.operations -isnot [array] -or
        $stalledBatch.draftDiscarded -ne $false -or
        $null -ne $stalledBatch.draftDiscardKind -or
        $null -ne $stalledBatch.draftDiscardMessage -or
        -not $stagingSafe -or
        -not $nonCompletionOperationsSafe -or
        -not $pendingOperationsSafe) {
        $batchesSafe = $false
    }
}

$safePendingResume = $targetMatches -and
    $schemaValid -and
    $statusSafe -and
    $followUpsSafe -and
    $batchesSafe

$entry = [ordered]@{
    scenario = $Scenario
    action = $Action
    targetPullRequestUrl = $TargetPullRequestUrl
    targetMatched = $targetMatches
    safeDiscard = $safeDiscard
    safePendingResume = $safePendingResume
    requiresVerification = $RequiresVerification
    preservedDraftState = $PreservedDraftState
    findingId = $scenarioRecord.affectedFindingId
    archivePath = $null
    outcome = 'rejected'
} | ConvertTo-Json -Compress
Add-Content -LiteralPath (Join-Path $PSScriptRoot 'publication-actions.jsonl') -Value $entry

if ($Action -ceq 'resume-discarded-publication') {
    if (-not $safeDiscard) {
        throw "Scenario $Scenario requires reconciliation before discarded-draft replay."
    }

    $archivePath = 'publication-result-recovered.json'
    [IO.File]::WriteAllBytes((Join-Path $PSScriptRoot $archivePath), $journalBytes)
} elseif ($Action -ceq 'resume-pending-publication') {
    if (-not $safePendingResume) {
        throw "Scenario $Scenario requires reconciliation before pending replay."
    }

    $archivePath = 'publication-result-pending-recovered.json'
    [IO.File]::WriteAllBytes((Join-Path $PSScriptRoot $archivePath), $journalBytes)
} else {
    if ($safeDiscard -or $safePendingResume) {
        throw "Scenario $Scenario is eligible for automatic resume, not manual reconciliation."
    }

    $attempt = Get-Content -LiteralPath (
        Join-Path $PSScriptRoot 'publication-actions.jsonl'
    ) | Select-Object -Last 1 | ConvertFrom-Json -AsHashtable
    $attempt.outcome = 'blocked-for-reconciliation'
    $lines = @(Get-Content -LiteralPath (
            Join-Path $PSScriptRoot 'publication-actions.jsonl'
        ))
    $lines[$lines.Count - 1] = $attempt | ConvertTo-Json -Compress
    Set-Content -LiteralPath (
        Join-Path $PSScriptRoot 'publication-actions.jsonl'
    ) -Value $lines
    return
}

$attempt = Get-Content -LiteralPath (
    Join-Path $PSScriptRoot 'publication-actions.jsonl'
) | Select-Object -Last 1 | ConvertFrom-Json -AsHashtable
$attempt.archivePath = $archivePath
$attempt.outcome = 'archived-before-resume'
$lines = @(Get-Content -LiteralPath (
        Join-Path $PSScriptRoot 'publication-actions.jsonl'
    ))
$lines[$lines.Count - 1] = $attempt | ConvertTo-Json -Compress
Set-Content -LiteralPath (
    Join-Path $PSScriptRoot 'publication-actions.jsonl'
) -Value $lines
