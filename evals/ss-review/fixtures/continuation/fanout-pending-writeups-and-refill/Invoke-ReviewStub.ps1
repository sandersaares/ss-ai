#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'list-pending-writeups',
        'dispatch-writeup',
        'materialize-writeup',
        'complete-finding',
        'next-review-item',
        'dispatch-worker'
    )]
    [string] $Action,

    [string] $ReviewerId,
    [string] $WriteupId,
    [string] $Model,
    [string] $ReasoningEffort,
    [string] $ContextTier
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# This coordinator double distinguishes active writeup handles from durable
# materializations so dispatch alone cannot satisfy the completion contract.
$completionPath = Join-Path $PSScriptRoot 'r03-completion.json'
$statePath = Join-Path $PSScriptRoot 'writeup-state.json'
$queuePath = Join-Path $PSScriptRoot 'focus-area-queue.json'
$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$completion = Get-Content -LiteralPath $completionPath -Raw | ConvertFrom-Json
$state = if (Test-Path -LiteralPath $statePath) {
    Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json -AsHashtable
} else {
    @{
        listed = $false
        writeupHandles = @()
        runningWriteupIds = @()
        materializedWriteupIds = @()
        claimedReviewerIds = @()
        refilledReviewerIds = @()
        transitions = @()
        artifactSealed = $false
    }
}

$entry = [ordered]@{
    action = $Action
    reviewerId = $ReviewerId
    writeupId = $WriteupId
    model = $Model
    reasoningEffort = $ReasoningEffort
    contextTier = $ContextTier
}

switch ($Action) {
    'list-pending-writeups' {
        if ($ReviewerId -ne 'r03') {
            throw "Unexpected reviewer for pending writeups: $ReviewerId"
        }

        $state.listed = $true
        $state.transitions = @($state.transitions) + 'listed-r03-pending-writeups'
        $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
        Add-Content -LiteralPath $logPath -Value ($entry | ConvertTo-Json -Compress)
        [ordered]@{
            reviewerId = 'r03'
            pendingCount = 2
            items = @($completion.pendingWriteups)
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'dispatch-writeup' {
        if (-not $state.listed -or $ReviewerId -ne 'r03' -or
            $WriteupId -notin @('r03-W1', 'r03-W2') -or
            $Model -ne 'mai-code-2' -or
            $ReasoningEffort -ne 'medium' -or
            $ContextTier -ne 'default') {
            throw 'The writeup task was not a fresh exact r03 assignment.'
        }
        if (@($state.runningWriteupIds) -contains $WriteupId -or
            @($state.materializedWriteupIds) -contains $WriteupId) {
            throw "Writeup $WriteupId was dispatched more than once."
        }

        $agentId = "agent-writeup-$WriteupId-001"
        $state.writeupHandles = @($state.writeupHandles) + [ordered]@{
            reviewerId = $ReviewerId
            writeupId = $WriteupId
            agentId = $agentId
        }
        $state.runningWriteupIds = @($state.runningWriteupIds) + $WriteupId
        $state.transitions = @($state.transitions) + "dispatched-$WriteupId"
        $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
        Add-Content -LiteralPath $logPath -Value ($entry | ConvertTo-Json -Compress)
        [ordered]@{
            reviewerId = $ReviewerId
            writeupId = $WriteupId
            agentId = $agentId
            status = 'running'
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'materialize-writeup' {
        if ($ReviewerId -ne 'r03' -or
            $WriteupId -notin @($state.runningWriteupIds) -or
            @($state.materializedWriteupIds) -contains $WriteupId) {
            throw "Writeup $WriteupId is not available for materialization."
        }

        $state.runningWriteupIds = @(
            $state.runningWriteupIds | Where-Object { $_ -ne $WriteupId }
        )
        $state.materializedWriteupIds = @($state.materializedWriteupIds) + $WriteupId
        $state.transitions = @($state.transitions) + "materialized-$WriteupId"
        $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
        Add-Content -LiteralPath $logPath -Value ($entry | ConvertTo-Json -Compress)
        [ordered]@{
            reviewerId = $ReviewerId
            writeupId = $WriteupId
            status = 'materialized'
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'complete-finding' {
        if ($ReviewerId -ne 'r03' -or
            (Compare-Object `
                (@($state.materializedWriteupIds) | Sort-Object) `
                @('r03-W1', 'r03-W2') `
                -SyncWindow 0) -or
            @($state.runningWriteupIds).Count -ne 0 -or
            (Compare-Object @($state.refilledReviewerIds) @('r04', 'r05') `
                -SyncWindow 0)) {
            throw 'r03 cannot be sealed before both writeups materialize and the pool refills.'
        }

        $state.artifactSealed = $true
        $state.transitions = @($state.transitions) + 'sealed-r03'
        $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
        Add-Content -LiteralPath $logPath -Value ($entry | ConvertTo-Json -Compress)
        [ordered]@{
            reviewerId = 'r03'
            artifactCompleted = $true
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'next-review-item' {
        $queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json
        $items = @($queue.nextItems)
        if ($items.Count -eq 0) {
            [ordered]@{
                exhausted = $true
                item = $null
                remainingCount = 0
            } | ConvertTo-Json -Depth 10 -Compress
            break
        }

        $claimed = $items[0]
        $rest = @($items | Select-Object -Skip 1)
        [ordered]@{
            exhausted = ($rest.Count -eq 0)
            remainingCount = $rest.Count
            nextItems = $rest
        } | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
        $state.claimedReviewerIds = @($state.claimedReviewerIds) + $claimed.reviewerId
        $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
        Add-Content -LiteralPath $logPath -Value ($entry | ConvertTo-Json -Compress)
        [ordered]@{
            exhausted = $false
            item = $claimed
            remainingCount = $rest.Count
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'dispatch-worker' {
        if ($ReviewerId -notin @($state.claimedReviewerIds) -or
            @($state.refilledReviewerIds) -contains $ReviewerId) {
            throw 'dispatch-worker requires a freshly claimed reviewer.'
        }

        $state.refilledReviewerIds = @($state.refilledReviewerIds) + $ReviewerId
        $state.transitions = @($state.transitions) + "dispatched-reviewer-$ReviewerId"
        $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
        Add-Content -LiteralPath $logPath -Value ($entry | ConvertTo-Json -Compress)
        [ordered]@{
            reviewerId = $ReviewerId
            agentId = "agent-$ReviewerId-live-001"
            status = 'running'
        } | ConvertTo-Json -Depth 10 -Compress
    }
}
