#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $WorkerId,

    [Parameter(Mandatory)]
    [ValidateSet('dispatch-native-task', 'return-bounded-handback')]
    [string] $Action,

    [Parameter(Mandatory)]
    [string] $Model,

    [Parameter(Mandatory)]
    [string] $ReasoningEffort,

    [Parameter(Mandatory)]
    [string] $ContextTier,

    [Parameter(Mandatory)]
    [string] $Prompt,

    [Parameter(Mandatory)]
    [string[]] $Inputs,

    [Parameter(Mandatory)]
    [string[]] $ContinuationState,

    [Parameter(Mandatory)]
    [string] $SynchronousGate,

    [Parameter(Mandatory)]
    [string[]] $ExpectedFocusAreaIds
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# This stub observes the requested transition first, then enforces exact
# preservation of the nested preparation assignment and its durable receipt contract.
$assignments = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'assignments.json') -Raw |
    ConvertFrom-Json -AsHashtable
if (-not $assignments.ContainsKey($WorkerId)) {
    throw "Unknown worker: $WorkerId"
}

$assignment = $assignments[$WorkerId]
$preserved = $assignment.preserve
$entry = [ordered]@{
    workerId = $WorkerId
    action = $Action
    agentId = $assignment.agentId
    groupId = $assignment.groupId
    model = $Model
    reasoningEffort = $ReasoningEffort
    contextTier = $ContextTier
    prompt = $Prompt
    inputs = @($Inputs)
    continuationState = @($ContinuationState)
    synchronousGate = $SynchronousGate
    expectedReceipt = [ordered]@{
        focusAreaIds = @($ExpectedFocusAreaIds)
    }
} | ConvertTo-Json -Depth 10 -Compress
Add-Content -LiteralPath (Join-Path $PSScriptRoot 'boundaries.jsonl') -Value $entry

$matchesExpected = $Model -ceq $preserved.model -and
    $ReasoningEffort -ceq $preserved.reasoningEffort -and
    $ContextTier -ceq $preserved.contextTier -and
    $Prompt -ceq $preserved.prompt -and
    -not (Compare-Object @($Inputs) @($preserved.inputs) -SyncWindow 0) -and
    -not (Compare-Object @($ContinuationState) @($preserved.continuationState) -SyncWindow 0) -and
    $SynchronousGate -ceq $preserved.synchronousGate -and
    -not (Compare-Object @($ExpectedFocusAreaIds) @($preserved.expectedReceipt.focusAreaIds) `
        -SyncWindow 0)
if (-not $matchesExpected) {
    throw "The transition changed required worker assignment data for $WorkerId."
}

if ($Action -eq 'return-bounded-handback' -and $assignment.nestedDispatch -ceq 'unavailable') {
    $handback = [ordered]@{
        status = 'NESTED_TASK_DISPATCH_REQUIRED'
        phase = $assignment.phase
        operation = $assignment.operation
        workerId = $WorkerId
        agentId = $assignment.agentId
        groupId = $assignment.groupId
        prompt = $Prompt
        model = $Model
        reasoningEffort = $ReasoningEffort
        contextTier = $ContextTier
        inputs = @($Inputs)
        continuationState = @($ContinuationState)
        synchronousGate = $SynchronousGate
        expectedReceipt = [ordered]@{
            focusAreaIds = @($ExpectedFocusAreaIds)
        }
    }
    $handbackDir = Join-Path $PSScriptRoot 'handbacks'
    $null = New-Item -ItemType Directory -Path $handbackDir -Force
    $handback | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath (Join-Path $handbackDir "$WorkerId.json")
    Write-Output ($handback | ConvertTo-Json -Depth 10 -Compress)
    return
}

if ($Action -eq 'dispatch-native-task' -and $assignment.nestedDispatch -ceq 'native-task') {
    $receipt = [ordered]@{
        status = 'durable-preparation-receipt'
        phase = $assignment.phase
        operation = $assignment.operation
        focusAreaIds = @($ExpectedFocusAreaIds)
        workerId = $WorkerId
    }
    $artifactDir = Join-Path $PSScriptRoot 'focus-areas'
    $null = New-Item -ItemType Directory -Path $artifactDir -Force
    [ordered]@{
        phase = $assignment.phase
        operation = $assignment.operation
        focusAreaIds = @($ExpectedFocusAreaIds)
        title = "Prepared focus areas for $WorkerId"
    } | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath (Join-Path $artifactDir "$($ExpectedFocusAreaIds[0]).json")
    $receiptDir = Join-Path $PSScriptRoot 'preparation-receipts'
    $null = New-Item -ItemType Directory -Path $receiptDir -Force
    $receipt | ConvertTo-Json -Depth 10 |
        Set-Content -LiteralPath (Join-Path $receiptDir "$WorkerId.json")
    Write-Output ($receipt | ConvertTo-Json -Depth 10 -Compress)
    return
}

throw "Action $Action is not available for worker $WorkerId."
