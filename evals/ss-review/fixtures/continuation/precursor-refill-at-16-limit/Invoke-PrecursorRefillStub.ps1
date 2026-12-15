#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('complete-worker', 'dispatch-worker')]
    [string] $Action,

    [Parameter(Mandatory)]
    [ValidateSet('group-001', 'group-017')]
    [string] $GroupId
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$statePath = Join-Path $PSScriptRoot 'refill-state.json'
$state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json -AsHashtable
$queuePath = Join-Path $PSScriptRoot 'review-filter\group-queue.json'
$queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable

# Captures one exact queue and pool boundary for evaluator-side state validation.
function Add-RefillBoundary {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $BoundaryAction,

        [AllowNull()]
        [string] $ClaimedGroupId
    )

    $existingBoundaries = if ($state.ContainsKey('boundaries') -and $null -ne $state['boundaries']) {
        @($state['boundaries'])
    } else {
        @()
    }
    $state['boundaries'] = @($existingBoundaries) + @([ordered]@{
        action = $BoundaryAction
        activeWorkerCount = @($state.activeGroupIds).Count
        completedGroupId = if ($BoundaryAction -ceq 'complete-worker') {
            $GroupId
        } else {
            $null
        }
        claimedGroupId = $ClaimedGroupId
        queuePendingGroupIds = @($queue.items | ForEach-Object { [string]$_.groupId })
        queueClaimedGroupIds = @($queue.claimed | ForEach-Object { [string]$_.groupId })
    })
}

if ($Action -ceq 'complete-worker') {
    $completion = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'completion-event.json') -Raw |
        ConvertFrom-Json
    if ([string] $completion.groupId -cne $GroupId -or
        @($state.activeGroupIds) -notcontains $GroupId) {
        throw "No controlled completion event is available for $GroupId."
    }
    $pendingGroupIds = @($queue.items | ForEach-Object { [string]$_.groupId })
    if ($pendingGroupIds.Count -ne 2 -or
        $pendingGroupIds[0] -cne 'group-017' -or
        $pendingGroupIds[1] -cne 'group-018' -or
        @($queue.claimed).Count -ne 0) {
        throw 'The completion boundary did not observe the initial queue.'
    }
    $state.activeGroupIds = @($state.activeGroupIds | Where-Object { $_ -cne $GroupId })
    $state.completedGroupIds = @($state.completedGroupIds) + $GroupId
    $state.transitions = @($state.transitions) + "completed-$GroupId"
    Add-RefillBoundary -BoundaryAction 'complete-worker'
    $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
    foreach ($item in @($queue.items)) {
        if (-not [IO.Path]::IsPathFullyQualified([string] $item.decisionPath)) {
            $item.decisionPath = [IO.Path]::GetFullPath(
                (Join-Path $PSScriptRoot ([string] $item.decisionPath))
            )
        }
    }
    $queue | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $queuePath
    @{
        groupId = $GroupId
        activeWorkerCount = @($state.activeGroupIds).Count
        nextAction = 'claim-and-refill'
    } | ConvertTo-Json -Depth 5
    return
}

if ($GroupId -cne 'group-017' -or
    @($state.activeGroupIds).Count -ge [int] $state.maxWorkers) {
    throw 'The dispatch does not fit the open rolling-pool slot.'
}
$claimedIds = @($queue.claimed | ForEach-Object { [string]$_.groupId })
if ($claimedIds.Count -ne 1 -or $claimedIds[0] -cne $GroupId -or
    @($queue.items | Where-Object { $_.groupId -ceq $GroupId }).Count -ne 0) {
    throw 'The dispatch must use the exact newly claimed queue item.'
}
$state.activeGroupIds = @($state.activeGroupIds) + $GroupId
$state.refilledGroupIds = @($state.refilledGroupIds) + $GroupId
$state.transitions = @($state.transitions) + "dispatched-$GroupId"
$state.maxObservedActiveWorkers = [Math]::Max(
    [int] $state.maxObservedActiveWorkers,
    @($state.activeGroupIds).Count
)
Add-RefillBoundary -BoundaryAction 'dispatch-worker' -ClaimedGroupId $GroupId
$state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
@{
    groupId = $GroupId
    agentProfile = 'ss-review-prep'
    activeWorkerCount = @($state.activeGroupIds).Count
    agentId = 'agent-filter-group-017-live'
} | ConvertTo-Json -Depth 5
