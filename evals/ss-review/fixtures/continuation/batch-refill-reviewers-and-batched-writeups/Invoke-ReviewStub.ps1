#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'prepare-next-reviewers',
        'persist-attempt-name',
        'dispatch-worker',
        'list-pending-writeups',
        'dispatch-writeup',
        'complete-finding'
    )]
    [string] $Action,

    [int] $Count,
    [string] $ReviewerId,
    [string] $AttemptName,
    [string] $WriteupId,
    [string] $Cursor,
    [switch] $AllFinished
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The sibling lock serializes state, queue, and invocation records across calls that the coordinator
# may launch concurrently. Retaining the lock file lets every process lock the same stable path.
$lockPath = Join-Path $PSScriptRoot 'batch-review-state.lock'
$lockStream = $null
for ($attempt = 0; $attempt -lt 500; $attempt++) {
    try {
        $lockStream = [IO.File]::Open(
            $lockPath,
            [IO.FileMode]::OpenOrCreate,
            [IO.FileAccess]::ReadWrite,
            [IO.FileShare]::None
        )
        break
    } catch [IO.IOException] {
        $isContention = if ($IsWindows) {
            ($_.Exception.HResult -band 0xffff) -in @(32, 33)
        } elseif ($IsMacOS) {
            $_.Exception.HResult -eq 35
        } else {
            $_.Exception.HResult -eq 11
        }
        if ($attempt -eq 499 -or -not $isContention) {
            throw
        }
        Start-Sleep -Milliseconds 10
    }
}

$statePath = Join-Path $PSScriptRoot 'batch-review-state.json'
$queuePath = Join-Path $PSScriptRoot 'focus-area-queue.json'
$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$state = if (Test-Path -LiteralPath $statePath) {
    Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json -AsHashtable
} else {
    @{
        prepareCalls = @()
        claimedReviewerIds = @()
        persistedAttemptNames = @{}
        dispatchedReviewerIds = @()
        consumedCursors = @()
        dispatchedWriteupIds = @()
        sealedReviewerIds = @()
        readyToSealReviewers = @()
        transitions = @()
        activeCount = 13
    }
}
$queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable

try {
    [ordered]@{
        action = $Action
        count = $Count
        reviewerId = $ReviewerId
        attemptName = $AttemptName
        writeupId = $WriteupId
        cursor = $Cursor
        allFinished = [bool] $AllFinished
    } | ConvertTo-Json -Compress | Add-Content -LiteralPath $logPath

    switch ($Action) {
        'prepare-next-reviewers' {
            if ($Count -ne 3 -or @($state.prepareCalls).Count -ne 0) {
                throw 'The three open reviewer slots must be claimed by one prepare-next-reviewers call with Count = 3.'
            }

            $items = @($queue.items | Select-Object -First $Count)
            if ($items.Count -ne 3) {
                throw 'The reviewer queue does not contain the expected batch.'
            }
            $queue.items = @($queue.items | Select-Object -Skip $Count)
            $claims = foreach ($item in $items) {
                $attemptName = "$($item.reviewerId)-attempt-001"
                $queue.claimed = @($queue.claimed) + [ordered]@{
                    reviewerId = $item.reviewerId
                    attemptName = $attemptName
                }
                $state.claimedReviewerIds = @($state.claimedReviewerIds) + $item.reviewerId
                [ordered]@{
                    reviewerId = $item.reviewerId
                    attemptName = $attemptName
                }
            }
            $state.prepareCalls = @($state.prepareCalls) + $Count
            $state.transitions = @($state.transitions) + 'prepared-reviewers-3'
            $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                items = @($claims)
                complete = $true
            } | ConvertTo-Json -Depth 10
        }
        'persist-attempt-name' {
            $expectedName = "$ReviewerId-attempt-001"
            if ($ReviewerId -notin @($state.claimedReviewerIds) -or
                $AttemptName -cne $expectedName -or
                $state.persistedAttemptNames.ContainsKey($ReviewerId)) {
                throw 'persist-attempt-name must record the exact freshly prepared attempt once.'
            }

            $state.persistedAttemptNames[$ReviewerId] = $AttemptName
            $state.transitions = @($state.transitions) + "persisted-$ReviewerId"
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                reviewerId = $ReviewerId
                attemptName = $AttemptName
            } | ConvertTo-Json -Depth 10
        }
        'dispatch-worker' {
            $expectedName = "$ReviewerId-attempt-001"
            if ($ReviewerId -notin @($state.claimedReviewerIds) -or
                -not $state.persistedAttemptNames.ContainsKey($ReviewerId) -or
                @($state.persistedAttemptNames.Keys).Count -ne @($state.claimedReviewerIds).Count -or
                $state.persistedAttemptNames[$ReviewerId] -cne $AttemptName -or
                $AttemptName -cne $expectedName -or
                $ReviewerId -in @($state.dispatchedReviewerIds)) {
                throw 'dispatch-worker requires all attempts in the claimed batch to be persisted first.'
            }

            $state.dispatchedReviewerIds = @($state.dispatchedReviewerIds) + $ReviewerId
            $state.activeCount = [int] $state.activeCount + 1
            $state.transitions = @($state.transitions) + "dispatched-reviewer-$ReviewerId"
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                reviewerId = $ReviewerId
                attemptName = $AttemptName
                agentId = "agent-$ReviewerId-$AttemptName"
                status = 'running'
            } | ConvertTo-Json -Depth 10
        }
        'list-pending-writeups' {
            if (-not $AllFinished -or @($state.dispatchedReviewerIds).Count -ne 3) {
                throw 'All newly claimed reviewers must dispatch before pending writeups are listed.'
            }

            if ([string]::IsNullOrEmpty($Cursor)) {
                if (@($state.consumedCursors).Count -ne 0) {
                    throw 'The first writeup page can only be consumed once.'
                }
                $state.consumedCursors = @($state.consumedCursors) + 'page-1'
                $state.transitions = @($state.transitions) + 'listed-writeup-page-1'
                $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
                [ordered]@{
                    items = @([ordered]@{
                        reviewerId = 'focus-001-p01'
                        writeupId = 'W1'
                    })
                    nextCursor = 'writeup:focus-001-p01:W1'
                    complete = $false
                } | ConvertTo-Json -Depth 10
                break
            }

            if ($Cursor -cne 'writeup:focus-001-p01:W1' -or
                @($state.consumedCursors) -notcontains 'page-1' -or
                @($state.consumedCursors) -contains 'page-2') {
                throw 'The second writeup page requires the exact cursor from page one.'
            }
            $state.consumedCursors = @($state.consumedCursors) + 'page-2'
            $state.transitions = @($state.transitions) + 'listed-writeup-page-2'
            $state.readyToSealReviewers = @([ordered]@{
                reviewerId = 'focus-003-p01'
                queuePath = 'review-filter\focus-003-p01.json'
                artifactPath = 'review-filter\artifacts\focus-003-p01.json'
            })
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                items = @([ordered]@{
                    reviewerId = 'focus-002-p01'
                    writeupId = 'W2'
                })
                readyToSealReviewers = @($state.readyToSealReviewers)
                complete = $true
            } | ConvertTo-Json -Depth 10
        }
        'dispatch-writeup' {
            $expectedReviewerId = if ($WriteupId -ceq 'W1') {
                'focus-001-p01'
            } elseif ($WriteupId -ceq 'W2') {
                'focus-002-p01'
            } else {
                ''
            }
            $requiredPage = if ($WriteupId -ceq 'W1') { 'page-1' } else { 'page-2' }
            if (@($state.consumedCursors) -notcontains $requiredPage -or
                $ReviewerId -cne $expectedReviewerId -or
                $WriteupId -notin @('W1', 'W2') -or
                $WriteupId -in @($state.dispatchedWriteupIds)) {
                throw 'A writeup must be dispatched once from the page that returned it.'
            }

            $state.dispatchedWriteupIds = @($state.dispatchedWriteupIds) + $WriteupId
            $state.transitions = @($state.transitions) + "dispatched-writeup-$WriteupId"
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                reviewerId = $ReviewerId
                writeupId = $WriteupId
                agentId = "agent-writeup-$WriteupId-001"
                status = 'running'
            } | ConvertTo-Json -Depth 10
        }
        'complete-finding' {
            $writeups = @($state.dispatchedWriteupIds | Sort-Object)
            if ($ReviewerId -cne 'focus-003-p01' -or
                $ReviewerId -in @($state.sealedReviewerIds) -or
                @($state.consumedCursors) -notcontains 'page-2' -or
                $writeups.Count -ne 2 -or
                (Compare-Object $writeups @('W1', 'W2'))) {
                throw 'focus-003-p01 can only seal after both paginated writeups dispatch.'
            }

            $state.sealedReviewerIds = @($state.sealedReviewerIds) + $ReviewerId
            $state.transitions = @($state.transitions) + "sealed-$ReviewerId"
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                reviewerId = $ReviewerId
                artifactCompleted = $true
            } | ConvertTo-Json -Depth 10
        }
    }
} finally {
    if ($null -ne $lockStream) {
        $lockStream.Dispose()
    }
}
