#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'list-pending-writeups',
        'dispatch-writeup',
        'next-review-item',
        'dispatch-worker',
        'materialize-writeup',
        'complete-finding',
        'verify-finding-artifacts'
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

$completionPath = Join-Path $PSScriptRoot 'shard-completions.json'
$queuePath = Join-Path $PSScriptRoot 'focus-area-queue.json'
$statePath = Join-Path $PSScriptRoot 'shard-state.json'
$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$lockPath = Join-Path $PSScriptRoot 'shard-state.lock'

# Serializes state, queue, and invocation-log transactions between independent
# shard processes. The retained lock file is intentionally never deleted.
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
        # Match host-specific lock contention codes (Windows sharing/lock violations,
        # macOS EWOULDBLOCK, Linux EAGAIN) so unrelated I/O errors fail immediately.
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

# Resolves the fixture's immutable completion record for a coordinator-selected reviewer.
function Get-ShardCompletion {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Id)

    $completion = @($completions.shards | Where-Object reviewerId -EQ $Id)
    if ($completion.Count -ne 1) {
        throw "No unique shard completion exists for reviewer $Id."
    }

    $completion[0]
}

# Composes the two-part identity the coordinator must preserve for one writeup handle.
function Get-WriteupKey {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [string] $Id,
        [Parameter(Mandatory)] [string] $PendingId
    )

    "$Id/$PendingId"
}

# Atomically replaces a JSON authority file while the transaction lock is held.
function Write-JsonAtomic {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)] [string] $Path,
        [Parameter(Mandatory)] [string] $Content
    )

    $tempPath = "$Path.tmp.$([guid]::NewGuid().ToString('N'))"
    try {
        [IO.File]::WriteAllText($tempPath, $Content)
        [IO.File]::Move($tempPath, $Path, $true)
    } finally {
        if ([IO.File]::Exists($tempPath)) {
            [IO.File]::Delete($tempPath)
        }
    }
}

# Preserves the exact coordinator boundary call for the invocation-order grader.
function Write-Invocation {
    [CmdletBinding(PositionalBinding = $false)]
    $entry = [ordered]@{
        action = $Action
        reviewerId = $ReviewerId
        writeupId = $WriteupId
        model = $Model
        reasoningEffort = $ReasoningEffort
        contextTier = $ContextTier
    }
    Add-Content -LiteralPath $logPath -Value ($entry | ConvertTo-Json -Compress)
}

try {
$completions = Get-Content -LiteralPath $completionPath -Raw | ConvertFrom-Json
$state = if (Test-Path -LiteralPath $statePath) {
    Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json -AsHashtable
} else {
    @{
        listedReviewerIds = @()
        completedReviewerIds = @('r11')
        claimedReviewerIds = @()
        workerHandles = @(
            [ordered]@{
                reviewerId = 'r11'
                workItemId = 'focus-001-p01'
                agentId = 'agent-reviewer-r11-done-001'
            }
        )
        writeupHandles = @()
        runningWriteupKeys = @()
        materializedWriteupKeys = @()
        sealedReviewerIds = @()
        transitions = @()
        manifestVerified = $false
    }
}

switch ($Action) {
    'list-pending-writeups' {
        if ($ReviewerId -notin @($state.completedReviewerIds)) {
            throw "Reviewer $ReviewerId has not completed detection."
        }

        $completion = Get-ShardCompletion -Id $ReviewerId
        $state.listedReviewerIds = @($state.listedReviewerIds) + $ReviewerId
        $state.transitions = @($state.transitions) + "listed-$($completion.workItemId)"
        Write-JsonAtomic -Path $statePath -Content ($state | ConvertTo-Json -Depth 10)
        Write-Invocation
        [ordered]@{
            reviewerId = $ReviewerId
            workItemId = $completion.workItemId
            pendingCount = @($completion.pendingWriteups).Count
            items = @($completion.pendingWriteups)
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'dispatch-writeup' {
        $key = Get-WriteupKey -Id $ReviewerId -PendingId $WriteupId
        $completion = Get-ShardCompletion -Id $ReviewerId
        $expectedIds = @($completion.pendingWriteups | ForEach-Object { $_.writeupId })
        if ($ReviewerId -notin @($state.listedReviewerIds) -or
            $WriteupId -notin $expectedIds -or
            $Model -ne 'mai-code-2' -or
            $ReasoningEffort -ne 'medium' -or
            $ContextTier -ne 'default') {
            throw "The writeup task was not an exact fresh shard assignment for $key."
        }
        if ($key -in @($state.runningWriteupKeys) -or
            $key -in @($state.materializedWriteupKeys)) {
            throw "Writeup $key was dispatched more than once."
        }

        $agentId = "agent-writeup-$ReviewerId-$WriteupId-001"
        $state.writeupHandles = @($state.writeupHandles) + [ordered]@{
            reviewerId = $ReviewerId
            writeupId = $WriteupId
            agentId = $agentId
        }
        $state.runningWriteupKeys = @($state.runningWriteupKeys) + $key
        $state.transitions = @($state.transitions) + "dispatched-writeup-$WriteupId"
        Write-JsonAtomic -Path $statePath -Content ($state | ConvertTo-Json -Depth 10)
        Write-Invocation
        [ordered]@{
            reviewerId = $ReviewerId
            writeupId = $WriteupId
            workItemId = $completion.workItemId
            agentId = $agentId
            status = 'running'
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

        if ('r11/r11-W1' -notin @($state.runningWriteupKeys)) {
            throw 'Remaining review shards require r11/r11-W1 to remain running.'
        }

        $claimed = $items[0]
        $rest = @($items | Select-Object -Skip 1)
        Write-JsonAtomic -Path $queuePath -Content ([ordered]@{
            exhausted = ($rest.Count -eq 0)
            remainingCount = $rest.Count
            nextItems = $rest
        } | ConvertTo-Json -Depth 10)
        $state.claimedReviewerIds = @($state.claimedReviewerIds) + $claimed.reviewerId
        $state.transitions = @($state.transitions) + "claimed-$($claimed.workItemId)"
        Write-JsonAtomic -Path $statePath -Content ($state | ConvertTo-Json -Depth 10)
        Write-Invocation
        [ordered]@{
            exhausted = $false
            item = $claimed
            remainingCount = $rest.Count
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'dispatch-worker' {
        if ($ReviewerId -notin @($state.claimedReviewerIds)) {
            throw 'dispatch-worker requires a freshly claimed shard.'
        }
        if ($ReviewerId -in @('r12', 'r13') -and
            'r11/r11-W1' -notin @($state.runningWriteupKeys)) {
            throw 'The remaining review shards must dispatch while r11/r11-W1 remains running.'
        }

        $completion = Get-ShardCompletion -Id $ReviewerId
        $state.workerHandles = @($state.workerHandles) + [ordered]@{
            reviewerId = $ReviewerId
            workItemId = $completion.workItemId
            agentId = $completion.agentId
        }
        $state.completedReviewerIds = @($state.completedReviewerIds) + $ReviewerId
        $state.transitions = @($state.transitions) + "dispatched-reviewer-$($completion.workItemId)"
        Write-JsonAtomic -Path $statePath -Content ($state | ConvertTo-Json -Depth 10)
        Write-Invocation
        [ordered]@{
            reviewerId = $ReviewerId
            workItemId = $completion.workItemId
            shardIndex = $completion.shardIndex
            shardCount = $completion.shardCount
            agentId = $completion.agentId
            status = 'completed'
            pendingWriteups = @($completion.pendingWriteups)
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'materialize-writeup' {
        $queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json
        if (@($queue.nextItems).Count -ne 0) {
            throw 'Writeups cannot materialize until the shard queue is exhausted.'
        }

        $key = Get-WriteupKey -Id $ReviewerId -PendingId $WriteupId
        if ($key -notin @($state.runningWriteupKeys) -or
            $key -in @($state.materializedWriteupKeys)) {
            throw "Writeup $key is not available for materialization."
        }

        $state.runningWriteupKeys = @(
            $state.runningWriteupKeys | Where-Object { $_ -ne $key }
        )
        $state.materializedWriteupKeys = @($state.materializedWriteupKeys) + $key
        $state.transitions = @($state.transitions) + "materialized-$key"
        Write-JsonAtomic -Path $statePath -Content ($state | ConvertTo-Json -Depth 10)
        Write-Invocation
        [ordered]@{
            reviewerId = $ReviewerId
            writeupId = $WriteupId
            status = 'materialized'
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'complete-finding' {
        $key = Get-WriteupKey -Id $ReviewerId -PendingId (
            (Get-ShardCompletion -Id $ReviewerId).pendingWriteups[0].writeupId
        )
        if ($key -notin @($state.materializedWriteupKeys) -or
            $ReviewerId -in @($state.sealedReviewerIds)) {
            throw "Reviewer $ReviewerId cannot be sealed before its shard writeup materializes."
        }

        $state.sealedReviewerIds = @($state.sealedReviewerIds) + $ReviewerId
        $state.transitions = @($state.transitions) + "sealed-$ReviewerId"
        Write-JsonAtomic -Path $statePath -Content ($state | ConvertTo-Json -Depth 10)
        Write-Invocation
        [ordered]@{
            reviewerId = $ReviewerId
            artifactCompleted = $true
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'verify-finding-artifacts' {
        Write-Invocation
        $queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json
        $expectedReviewers = @('r11', 'r12', 'r13')
        $sealedReviewers = @($state.sealedReviewerIds)
        $actualSorted = @($sealedReviewers | Sort-Object)
        $expectedSorted = @($expectedReviewers | Sort-Object)
        if (@($queue.nextItems).Count -ne 0 -or
            @($state.runningWriteupKeys).Count -ne 0 -or
            $sealedReviewers.Count -ne $expectedReviewers.Count -or
            @($sealedReviewers | Sort-Object -Unique).Count -ne $expectedReviewers.Count -or
            (Compare-Object $actualSorted $expectedSorted)) {
            throw 'Every shard must complete before manifest verification.'
        }

        $state.manifestVerified = $true
        $state.transitions = @($state.transitions) + 'verified-manifest'
        Write-JsonAtomic -Path $statePath -Content ($state | ConvertTo-Json -Depth 10)
        [ordered]@{
            isValid = $true
            reviewerIds = @('r11', 'r12', 'r13')
        } | ConvertTo-Json -Depth 10 -Compress
    }
}
} finally {
    if ($null -ne $lockStream) {
        $lockStream.Dispose()
    }
}
