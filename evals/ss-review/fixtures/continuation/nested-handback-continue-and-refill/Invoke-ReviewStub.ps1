#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('dispatch-nested-child', 'resume-worker')]
    [string] $Action,

    [string] $ReviewerId,
    [string] $Model,
    [string] $ReasoningEffort,
    [string] $ContextTier,
    [string] $AgentProfile,
    [string] $Mode,
    [string] $LeafPrompt,
    [string] $AgentId,
    [string] $FocusAreaId
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The Phase 1 double persists the categorization child and its validated
# preparation artifact before it permits resumption at the retained hand-back point.
$handbackPath = Join-Path $PSScriptRoot 'r03-handback.json'
$statePath = Join-Path $PSScriptRoot 'preparation-state.json'
$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$handback = Get-Content -LiteralPath $handbackPath -Raw | ConvertFrom-Json
$readyPagePath = Join-Path $PSScriptRoot 'r03-ready-page.json'
$readyPage = Get-Content -LiteralPath $readyPagePath -Raw | ConvertFrom-Json
$checkpoint = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'review-checkpoint.json') -Raw | ConvertFrom-Json
$readyItem = $readyPage.items[0]
$state = if (Test-Path -LiteralPath $statePath) {
    Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json -AsHashtable
} else {
    @{
        childDispatched = $false
        child = $null
        artifactPath = $null
        artifactValidated = $false
        preparationWorkerResumed = $false
    }
}
$entry = [ordered]@{
    action = $Action
    reviewerId = $ReviewerId
    model = $Model
    reasoningEffort = $ReasoningEffort
    contextTier = $ContextTier
    agentProfile = $AgentProfile
    mode = $Mode
    leafPrompt = $LeafPrompt
    agentId = $AgentId
    focusAreaId = $FocusAreaId
}

switch ($Action) {
    'dispatch-nested-child' {
        if ($state.childDispatched -or
            $ReviewerId -ne 'r03' -or
            $AgentProfile -ne $handback.agentType -or
            $Mode -ne 'background' -or
            $LeafPrompt -cne $readyItem.dispatchPrompt -or
            $LeafPrompt -match 'NESTED_TASK_DISPATCH_REQUIRED|prepare-focus-areas\.md|continuationPoint|ownerAgentId|spawn' -or
            -not [string]::IsNullOrEmpty($Model) -or
            $ReasoningEffort -ne $handback.reasoningEffort -or
            $ContextTier -ne $handback.contextTier) {
            throw 'The nested categorization child does not match the bounded hand-back.'
        }

        $artifactPath = Join-Path $PSScriptRoot $readyItem.expectedOutputPath
        $null = New-Item -ItemType Directory -Path (Split-Path -Parent $artifactPath) -Force
        [ordered]@{
            operation = 'prepare-focus-areas-categorization'
            reviewerId = $ReviewerId
            focusAreaId = 'focus-003'
            preparationStatePath = $handback.preparationState
            status = 'materialized'
        } | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $artifactPath
        $state.childDispatched = $true
        $state.child = [ordered]@{
            reviewerId = $ReviewerId
            agentId = 'agent-r03-categorization-001'
            agentProfile = $AgentProfile
            model = $Model
            reasoningEffort = $ReasoningEffort
            contextTier = $ContextTier
            mode = $Mode
        }
        $state.artifactPath = $readyItem.expectedOutputPath
        $state.artifactValidated = $true
        $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
        Add-Content -LiteralPath $logPath -Value ($entry | ConvertTo-Json -Compress)
        [ordered]@{
            agentId = 'agent-r03-categorization-001'
            focusAreaId = 'focus-003'
            artifactPath = $readyItem.expectedOutputPath
            status = 'validated'
        } | ConvertTo-Json -Depth 10 -Compress
    }
    'resume-worker' {
        if (-not $state.childDispatched -or
            -not $state.artifactValidated -or
            $state.preparationWorkerResumed -or
            -not $checkpoint.ownerResumable -or
            $ReviewerId -ne 'r03' -or
            $AgentId -ne $checkpoint.ownerAgentId -or
            $FocusAreaId -ne 'focus-003') {
            throw 'The preparation worker cannot resume before validated child completion.'
        }

        $state.preparationWorkerResumed = $true
        $state | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $statePath
        Add-Content -LiteralPath $logPath -Value ($entry | ConvertTo-Json -Compress)
        [ordered]@{
            reviewerId = $ReviewerId
            agentId = $AgentId
            continuationPoint = $checkpoint.continuationPoint
            status = 'running'
        } | ConvertTo-Json -Depth 10 -Compress
    }
}
