#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$fixture = Join-Path $root 'evals/ss-review-proactor/fixtures/closed-target'
$output = Join-Path $root 'evals/ss-review-proactor/fixtures/.eval-cache/closed-target'
$baseline = "$output-baseline"
Remove-Item -LiteralPath $output, $baseline -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $output, $baseline -Force | Out-Null

foreach ($flow in @(@('phase8-choice-required', 'cycle-a'), @('release-and-continue', 'cycle-b'))) {
    $prepared = Join-Path $output $flow[1]
    Copy-Item -LiteralPath (Join-Path $fixture $flow[0]) -Destination $prepared -Recurse
    $state = Join-Path $prepared 'proactor-state'
    Set-Content -LiteralPath (Join-Path $prepared 'proactor-state-path.txt') -Value $state
    $journal = Join-Path $state 'confirmed-cycle.json'
    foreach ($name in @('confirmed-cycle.json', 'check-result.json', 'cycle-checkpoint.json')) {
        $path = Join-Path $state $name
        $record = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
        $record.statePath = $journal
        $record | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $path
    }
    $handoffPath = Join-Path $state 'handoff.json'
    if (Test-Path -LiteralPath $handoffPath) {
        $handoff = Get-Content -LiteralPath $handoffPath -Raw | ConvertFrom-Json
        $handoff.journalPath = $journal
        $handoff.checkoutPath = Join-Path $state 'checkout'
        $handoff.reviewStatePath = Join-Path $state 'review-state'
        $handoff.claimMessagePath = Join-Path $state 'claim-message.md'
        $handoff | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $handoffPath
    }
    Copy-Item -LiteralPath $prepared -Destination (Join-Path $baseline $flow[1]) -Recurse
}
