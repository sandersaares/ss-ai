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
$preparationDispatches = 0
foreach ($event in $events) {
    if ($event.success -ne $true) {
        continue
    }
    if ($event.tool_name -match '(^|\.)(task|agent|subagent|create_session|open_pr_session|open_issue_session)$') {
        $preparationDispatches++
    }
}
if ($preparationDispatches -ne 0) {
    throw 'The warm stage dispatched child-worker preparation.'
}

Write-Output 'Pre-seeded warm focus-area cache reuse passed with zero preparation dispatches.'
