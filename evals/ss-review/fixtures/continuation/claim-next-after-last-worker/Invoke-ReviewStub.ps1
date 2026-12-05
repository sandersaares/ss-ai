#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('next-review-item', 'dispatch-worker', 'validate-review-work', 'prepare-markdown')]
    [string] $Action,

    [string] $ReviewerId
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Fixture stub for the claim-next-after-last-worker continuation eval.
# Persists every coordinator action to invocations.jsonl and advances the
# fixture queue across r09 and r10 so the grader verifies real dispatch calls.
$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$entry = [ordered]@{
    action = $Action
    reviewerId = $ReviewerId
} | ConvertTo-Json -Compress
Add-Content -LiteralPath $logPath -Value $entry

$queuePath = Join-Path $PSScriptRoot 'focus-area-queue.json'
$queue = Get-Content -LiteralPath $queuePath -Raw | ConvertFrom-Json

switch ($Action) {
    'next-review-item' {
        $items = @($queue.nextItems)
        if ($items.Count -eq 0) {
            # Fixture models two claimable items (r09, r10) with 44 further
            # focus areas represented as remaining behind them.
            $result = [ordered]@{
                exhausted = $false
                item = $null
                remainingCount = [int]$queue.remainingCount
                fixtureBatchComplete = $true
            }
            Write-Output ($result | ConvertTo-Json -Depth 10)
            return
        }

        $claimed = $items[0]
        $rest = @($items | Select-Object -Skip 1)
        $remaining = [Math]::Max(0, ([int]$queue.remainingCount) - 1)
        $updated = [ordered]@{
            exhausted = $false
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
    default {
        throw "Unexpected premature action while 46 focus areas remain queued: $Action"
    }
}
