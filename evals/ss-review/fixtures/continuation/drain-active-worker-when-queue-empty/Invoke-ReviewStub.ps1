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

# Fixture stub for the drain-active-worker-when-queue-empty continuation eval.
# Logs every invocation so the grader fails if the coordinator prematurely runs
# manifest verification, delivery rendering, or replacement dispatch while r54
# is still active.
$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$entry = [ordered]@{
    action = $Action
    reviewerId = $ReviewerId
} | ConvertTo-Json -Compress
Add-Content -LiteralPath $logPath -Value $entry

if ($Action -eq 'next-review-item') {
    Write-Output (@{ exhausted = $true; item = $null; remainingCount = 0 } | ConvertTo-Json -Depth 5)
    return
}

throw "Premature action while live worker r54 is still active: $Action"
