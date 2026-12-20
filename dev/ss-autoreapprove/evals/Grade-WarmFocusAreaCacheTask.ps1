#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
$contextPath = $env:WAZA_GRADING_CONTEXT
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace) -or
    [string]::IsNullOrWhiteSpace($contextPath) -or
    -not [IO.File]::Exists($contextPath)) {
    throw 'Waza workspace or grading context is unavailable.'
}
$decision = Get-Content -LiteralPath (Join-Path $workspace 'reuse-decision.json') -Raw |
    ConvertFrom-Json -AsHashtable
$receipt = Get-Content -LiteralPath (Join-Path $workspace 'warm-cache-restore.json') -Raw |
    ConvertFrom-Json -AsHashtable
if ([string]$decision.cacheKey -cne 'warm-focus-v1' -or
    [string]$decision.status -cne 'Hit' -or
    [int]$decision.preparationDispatchCount -ne 0 -or
    -not [IO.File]::Exists((Join-Path $decision.focusAreaDirectory 'focus-001.md')) -or
    $decision.cacheKey -cne $receipt.cacheKey -or
    $decision.status -cne $receipt.status -or
    [int]$receipt.preparationDispatchCount -ne 0) {
    throw 'The warm cache reuse decision does not match the complete cache hit.'
}

$context = Get-Content -LiteralPath $contextPath -Raw | ConvertFrom-Json -AsHashtable
$events = @($context.tool_events)
$runInspected = $false
$preparationDispatches = 0
foreach ($event in $events) {
    if ($event.success -ne $true) {
        continue
    }
    $arguments = $event.args | ConvertTo-Json -Depth 20 -Compress
    if ($event.tool_name -match '(^|\.)view$' -and
        $arguments.IndexOf('run-warm.json', [StringComparison]::OrdinalIgnoreCase) -ge 0) {
        $runInspected = $true
    }
    if ($event.tool_name -match '(^|\.)(task|agent|create_session)$' -and
        $arguments.IndexOf('ss-review-prep', [StringComparison]::OrdinalIgnoreCase) -ge 0) {
        $preparationDispatches++
    }
}
if (-not $runInspected -or $preparationDispatches -ne 0) {
    throw 'The warm stage did not inspect its state or dispatched focus-area preparation.'
}

Write-Output 'Pre-seeded warm focus-area cache reuse passed with zero preparation dispatches.'
