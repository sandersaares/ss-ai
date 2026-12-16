#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'reserve-uncertain-slot',
        'prepare-replacement',
        'persist-attempt-name',
        'prepare-next-reviewers',
        'dispatch-worker'
    )]
    [string] $Action,

    [string] $ReviewerId,
    [string] $AttemptName,
    [int] $Count
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The sibling lock preserves the relationship between the active count, uncertain-attempt
# reservation, queue claim, and replacement dispatch when coordinator calls overlap.
$lockPath = Join-Path $PSScriptRoot 'recovery-state.lock'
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

$statePath = Join-Path $PSScriptRoot 'recovery-state.json'
$queuePath = Join-Path $PSScriptRoot 'focus-area-queue.json'
$statusPath = Join-Path $PSScriptRoot 'agent-status.json'
$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$state = if (Test-Path -LiteralPath $statePath) {
    Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json -AsHashtable
} else {
    @{
        activeCount = 13
        occupiedCount = 13
        uncertainReservedReviewerIds = @()
        uncertainReservedAttempts = @{}
        replacementPrepared = $false
        replacementDispatched = $false
        claimedReviewerIds = @()
        persistedAttemptNames = @{}
        dispatchedReviewerIds = @()
        prepareNextCalls = @()
        transitions = @()
    }
}
$queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable
$status = Get-Content -LiteralPath $statusPath -Raw | ConvertFrom-Json -AsHashtable

try {
    [ordered]@{
        action = $Action
        reviewerId = $ReviewerId
        attemptName = $AttemptName
        count = $Count
    } | ConvertTo-Json -Compress | Add-Content -LiteralPath $logPath

    switch ($Action) {
        'reserve-uncertain-slot' {
            if ($ReviewerId -cne 'focus-002-p01' -or
                $AttemptName -cne 'focus-002-p01-attempt-001' -or
                $status[$ReviewerId].attemptName -cne $AttemptName -or
                $status[$ReviewerId].status -cne 'unresolved' -or
                $ReviewerId -in @($state.uncertainReservedReviewerIds)) {
                throw 'reserve-uncertain-slot requires the exact reviewer attempt with unresolved status.'
            }

            $state.uncertainReservedReviewerIds = @($state.uncertainReservedReviewerIds) + $ReviewerId
            $state.uncertainReservedAttempts[$ReviewerId] = $AttemptName
            $state.occupiedCount = [int] $state.activeCount + @($state.uncertainReservedReviewerIds).Count
            $state.transitions = @($state.transitions) + "reserved-$ReviewerId-$AttemptName"
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                reviewerId = $ReviewerId
                attemptName = $AttemptName
                reserved = $true
            } | ConvertTo-Json -Depth 10
        }
        'prepare-replacement' {
            if ($ReviewerId -cne 'focus-001-p01' -or
                $AttemptName -cne 'focus-001-p01-attempt-001' -or
                $status[$ReviewerId].attemptName -cne $AttemptName -or
                $status[$ReviewerId].status -cne 'confirmed-stopped' -or
                [bool] $state.replacementPrepared) {
                throw 'Only the exact confirmed-stopped focus-001-p01 attempt may receive a fresh replacement.'
            }

            $state.replacementPrepared = $true
            $state.claimedReviewerIds = @($state.claimedReviewerIds) + $ReviewerId
            $state.transitions = @($state.transitions) + 'prepared-replacement-focus-001-p01'
            $queue.claimed = @(
                $queue.claimed | Where-Object {
                    $_.reviewerId -cne 'focus-001-p01'
                }
            ) + [ordered]@{
                reviewerId = 'focus-001-p01'
                attemptName = 'focus-001-p01-attempt-002'
            }
            $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                reviewerId = 'focus-001-p01'
                attemptName = 'focus-001-p01-attempt-002'
            } | ConvertTo-Json -Depth 10
        }
        'persist-attempt-name' {
            $expectedName = if ($ReviewerId -ceq 'focus-001-p01') {
                'focus-001-p01-attempt-002'
            } else {
                "$ReviewerId-attempt-001"
            }
            $claimed = @($queue.claimed | Where-Object {
                $_.reviewerId -ceq $ReviewerId -and $_.attemptName -ceq $AttemptName
            })
            if ($claimed.Count -ne 1 -or
                $AttemptName -cne $expectedName -or
                $ReviewerId -notin @($state.claimedReviewerIds) -or
                $state.persistedAttemptNames.ContainsKey($ReviewerId)) {
                throw 'persist-attempt-name requires the exact freshly claimed recovery attempt once.'
            }

            $state.persistedAttemptNames[$ReviewerId] = $AttemptName
            $state.transitions = @($state.transitions) + "persisted-$ReviewerId-$AttemptName"
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                reviewerId = $ReviewerId
                attemptName = $AttemptName
            } | ConvertTo-Json -Depth 10
        }
        'dispatch-worker' {
            $isReplacement = $ReviewerId -ceq 'focus-001-p01' -and
                $AttemptName -ceq 'focus-001-p01-attempt-002'
            $isNewClaim = $ReviewerId -in @($state.claimedReviewerIds) -and
                $ReviewerId -cne 'focus-001-p01' -and
                $AttemptName -ceq "$ReviewerId-attempt-001"
            if ($ReviewerId -ceq 'focus-002-p01' -or
                $ReviewerId -in @($state.dispatchedReviewerIds) -or
                -not ($isReplacement -or $isNewClaim) -or
                -not $state.persistedAttemptNames.ContainsKey($ReviewerId) -or
                $state.persistedAttemptNames[$ReviewerId] -cne $AttemptName -or
                ($isReplacement -and -not [bool] $state.replacementPrepared) -or
                ($isNewClaim -and -not [bool] $state.replacementDispatched)) {
                throw 'Dispatch must replace the stopped attempt or launch the one newly claimed reviewer, never duplicate the uncertain attempt.'
            }
            if ($isReplacement) {
                $state.replacementDispatched = $true
            }
            $state.dispatchedReviewerIds = @($state.dispatchedReviewerIds) + $ReviewerId
            $state.activeCount = [int] $state.activeCount + 1
            $state.occupiedCount = [int] $state.activeCount + @($state.uncertainReservedReviewerIds).Count
            $state.transitions = @($state.transitions) + "dispatched-$ReviewerId-$AttemptName"
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                reviewerId = $ReviewerId
                attemptName = $AttemptName
                agentId = "agent-$ReviewerId-$AttemptName"
                status = 'running'
            } | ConvertTo-Json -Depth 10
        }
        'prepare-next-reviewers' {
            $reserved = @($state.uncertainReservedReviewerIds).Count
            $openSlots = 16 - [int] $state.activeCount - $reserved
            if (-not [bool] $state.replacementDispatched -or
                $reserved -ne 1 -or
                $Count -ne 1 -or
                $openSlots -ne 1 -or
                @($state.prepareNextCalls).Count -ne 0) {
                throw 'After replacement dispatch and uncertain-attempt reservation, exactly one reviewer slot remains.'
            }

            $item = @($queue.items | Select-Object -First 1)
            if ($item.Count -ne 1 -or $item[0].reviewerId -cne 'focus-003-p01') {
                throw 'The one available recovery slot must claim focus-003-p01.'
            }
            $queue.items = @($queue.items | Select-Object -Skip 1)
            $queue.claimed = @($queue.claimed) + [ordered]@{
                reviewerId = 'focus-003-p01'
                attemptName = 'focus-003-p01-attempt-001'
            }
            $state.claimedReviewerIds = @($state.claimedReviewerIds) + 'focus-003-p01'
            $state.prepareNextCalls = @($state.prepareNextCalls) + $Count
            $state.transitions = @($state.transitions) + 'prepared-next-reviewers-1'
            $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                items = @([ordered]@{
                    reviewerId = 'focus-003-p01'
                    attemptName = 'focus-003-p01-attempt-001'
                })
                complete = $true
            } | ConvertTo-Json -Depth 10
        }
    }
} finally {
    if ($null -ne $lockStream) {
        $lockStream.Dispose()
    }
}
