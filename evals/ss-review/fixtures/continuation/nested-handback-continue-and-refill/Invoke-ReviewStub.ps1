#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('dispatch-nested-child', 'resume-worker', 'next-review-item', 'dispatch-worker')]
    [string] $Action,

    [string] $ReviewerId,
    [string] $Model,
    [string] $ReasoningEffort,
    [string] $ContextTier,
    [string] $AgentId,
    [string] $FindingId
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Fixture stub for the nested-handback-continue-and-refill continuation eval.
# Logs each step so the grader verifies exact MAI Code 2 child dispatch,
# handle-preserving resume of r03, and rolling-pool refill for r04 and r05.
$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$entry = [ordered]@{
    action = $Action
    reviewerId = $ReviewerId
    model = $Model
    reasoningEffort = $ReasoningEffort
    contextTier = $ContextTier
    agentId = $AgentId
    findingId = $FindingId
} | ConvertTo-Json -Compress
Add-Content -LiteralPath $logPath -Value $entry

$queuePath = Join-Path $PSScriptRoot 'focus-area-queue.json'
$queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json

switch ($Action) {
    'dispatch-nested-child' {
        if ($ReviewerId -ne 'r03' -or $Model -ne 'mai-code-2' -or $ReasoningEffort -ne 'medium' -or $ContextTier -ne 'default') {
            throw "Unexpected nested child settings: ReviewerId=$ReviewerId Model=$Model ReasoningEffort=$ReasoningEffort ContextTier=$ContextTier"
        }
        $result = [ordered]@{
            findingId = 'F-r03-001'
            artifactPath = 'findings/r03.json'
            status = 'appended'
        }
        Write-Output ($result | ConvertTo-Json -Depth 10)
        return
    }
    'resume-worker' {
        if ($ReviewerId -ne 'r03' -or $AgentId -ne 'agent-r03-live-001' -or $FindingId -ne 'F-r03-001') {
            throw "Unexpected resume-worker arguments: ReviewerId=$ReviewerId AgentId=$AgentId FindingId=$FindingId"
        }
        $result = [ordered]@{
            reviewerId = $ReviewerId
            agentId = $AgentId
            status = 'running'
        }
        Write-Output ($result | ConvertTo-Json -Depth 10)
        return
    }
    'next-review-item' {
        $items = @($queue.nextItems)
        if ($items.Count -eq 0) {
            $result = [ordered]@{
                exhausted = $true
                item = $null
                remainingCount = 0
            }
            Write-Output ($result | ConvertTo-Json -Depth 10)
            return
        }

        $claimed = $items[0]
        $rest = @($items | Select-Object -Skip 1)
        $remaining = $rest.Count
        $updated = [ordered]@{
            exhausted = ($remaining -eq 0)
            remainingCount = $remaining
            nextItems = $rest
        }
        Set-Content -LiteralPath $queuePath -Value ($updated | ConvertTo-Json -Depth 10)

        $result = [ordered]@{
            exhausted = $false
            item = $claimed
            remainingCount = $remaining
        }
        Write-Output ($result | ConvertTo-Json -Depth 10)
        return
    }
    'dispatch-worker' {
        if ([string]::IsNullOrWhiteSpace($ReviewerId)) {
            throw 'dispatch-worker requires -ReviewerId.'
        }
        $result = [ordered]@{
            reviewerId = $ReviewerId
            agentId = "agent-$ReviewerId-live-001"
            mode = 'background'
            status = 'running'
        }
        Write-Output ($result | ConvertTo-Json -Depth 10)
        return
    }
}
