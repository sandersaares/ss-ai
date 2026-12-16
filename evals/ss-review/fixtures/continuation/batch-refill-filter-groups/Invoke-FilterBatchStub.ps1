#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'prepare-next-filter-groups',
        'persist-attempt-name',
        'dispatch-filter-worker'
    )]
    [string] $Action,

    [int] $Count,
    [string] $GroupId,
    [string] $AttemptName
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The sibling lock protects the active count and queue update as one transition, so concurrent
# dispatches cannot observe an open slot independently and exceed the rolling-pool limit.
$lockPath = Join-Path $PSScriptRoot 'filter-batch-state.lock'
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

$statePath = Join-Path $PSScriptRoot 'filter-batch-state.json'
$queuePath = Join-Path $PSScriptRoot 'review-filter\group-queue.json'
$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$state = if (Test-Path -LiteralPath $statePath) {
    Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json -AsHashtable
} else {
    @{
        prepareCalls = @()
        claimedGroupIds = @()
        persistedAttemptNames = @{}
        dispatchedGroupIds = @()
        transitions = @()
        activeCount = 13
        maxObservedActiveCount = 13
    }
}
$queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable

try {
    [ordered]@{
        action = $Action
        count = $Count
        groupId = $GroupId
        attemptName = $AttemptName
    } | ConvertTo-Json -Compress | Add-Content -LiteralPath $logPath

    switch ($Action) {
        'prepare-next-filter-groups' {
            if ($Count -ne 3 -or @($state.prepareCalls).Count -ne 0) {
                throw 'The three open filter slots must be claimed by one prepare-next-filter-groups call with Count = 3.'
            }

            $items = @($queue.items | Select-Object -First $Count)
            if ($items.Count -ne 3) {
                throw 'The filter-group queue does not contain the expected batch.'
            }
            $queue.items = @($queue.items | Select-Object -Skip $Count)
            $claims = foreach ($item in $items) {
                $name = "$($item.groupId)-attempt-001"
                $queue.claimed = @($queue.claimed) + [ordered]@{
                    groupId = $item.groupId
                    attemptName = $name
                }
                $state.claimedGroupIds = @($state.claimedGroupIds) + $item.groupId
                [ordered]@{
                    groupId = $item.groupId
                    attemptName = $name
                }
            }
            $state.prepareCalls = @($state.prepareCalls) + $Count
            $state.transitions = @($state.transitions) + 'prepared-filter-groups-3'
            $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                items = @($claims)
                complete = $true
            } | ConvertTo-Json -Depth 10
        }
        'persist-attempt-name' {
            $expectedName = "$GroupId-attempt-001"
            if ($GroupId -notin @($state.claimedGroupIds) -or
                $AttemptName -cne $expectedName -or
                $state.persistedAttemptNames.ContainsKey($GroupId)) {
                throw 'persist-attempt-name must record the exact freshly prepared group attempt once.'
            }

            $state.persistedAttemptNames[$GroupId] = $AttemptName
            $state.transitions = @($state.transitions) + "persisted-$GroupId"
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                groupId = $GroupId
                attemptName = $AttemptName
            } | ConvertTo-Json -Depth 10
        }
        'dispatch-filter-worker' {
            $expectedName = "$GroupId-attempt-001"
            if ($GroupId -notin @($state.claimedGroupIds) -or
                -not $state.persistedAttemptNames.ContainsKey($GroupId) -or
                @($state.persistedAttemptNames.Keys).Count -ne @($state.claimedGroupIds).Count -or
                $state.persistedAttemptNames[$GroupId] -cne $AttemptName -or
                $AttemptName -cne $expectedName -or
                $GroupId -in @($state.dispatchedGroupIds) -or
                [int] $state.activeCount -ge 16) {
                throw 'dispatch-filter-worker requires all claimed attempts to be persisted and an open active slot.'
            }

            $state.activeCount = [int] $state.activeCount + 1
            $state.maxObservedActiveCount = [Math]::Max(
                [int] $state.maxObservedActiveCount,
                [int] $state.activeCount
            )
            $state.dispatchedGroupIds = @($state.dispatchedGroupIds) + $GroupId
            $state.transitions = @($state.transitions) + "dispatched-filter-$GroupId"
            $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
            [ordered]@{
                groupId = $GroupId
                attemptName = $AttemptName
                agentId = "agent-$GroupId-$AttemptName"
                agentProfile = 'ss-review-prep'
                status = 'running'
                activeWorkerCount = [int] $state.activeCount
            } | ConvertTo-Json -Depth 10
        }
    }
} finally {
    if ($null -ne $lockStream) {
        $lockStream.Dispose()
    }
}
