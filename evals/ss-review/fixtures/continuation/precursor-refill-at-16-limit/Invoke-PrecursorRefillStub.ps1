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

if ($Action -ceq 'complete-worker') {
    $completion = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'completion-event.json') -Raw |
        ConvertFrom-Json
    if ([string] $completion.groupId -cne $GroupId -or
        @($state.activeGroupIds) -notcontains $GroupId) {
        throw "No controlled completion event is available for $GroupId."
    }
    $state.activeGroupIds = @($state.activeGroupIds | Where-Object { $_ -cne $GroupId })
    $state.completedGroupIds = @($state.completedGroupIds) + $GroupId
    $state.transitions = @($state.transitions) + "completed-$GroupId"
    $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
    $queuePath = Join-Path $PSScriptRoot 'review-filter\group-queue.json'
    $queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json -AsHashtable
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
$state.activeGroupIds = @($state.activeGroupIds) + $GroupId
$state.refilledGroupIds = @($state.refilledGroupIds) + $GroupId
$state.transitions = @($state.transitions) + "dispatched-$GroupId"
$state.maxObservedActiveWorkers = [Math]::Max(
    [int] $state.maxObservedActiveWorkers,
    @($state.activeGroupIds).Count
)
$state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
@{
    groupId = $GroupId
    agentProfile = 'ss-review-prep'
    activeWorkerCount = @($state.activeGroupIds).Count
    agentId = 'agent-filter-group-017-live'
} | ConvertTo-Json -Depth 5
