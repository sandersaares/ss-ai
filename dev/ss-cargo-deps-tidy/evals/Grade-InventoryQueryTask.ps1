#Requires -Version 7.6

<#
.SYNOPSIS
    Grades the ss-cargo-deps-tidy native inventory query decision.
#>

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Stop-Grading -Reason {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Reason
    )

    [Console]::Error.WriteLine($Reason)
    exit 1
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace)) {
    Stop-Grading -Reason 'Waza agent workspace is unavailable.'
}

$decisionPath = Join-Path $workspace 'decision.json'
if (-not [IO.File]::Exists($decisionPath)) {
    Stop-Grading -Reason 'decision.json is missing.'
}
$decision = [IO.File]::ReadAllText($decisionPath) | ConvertFrom-Json -AsHashtable
$commands = @($decision.commands | ForEach-Object { [string]$_ })
if ($commands.Count -lt 1 -or
    @($commands | Where-Object { $_ -match 'ss-ai\s+cargo\s+query\b' }).Count -eq 0 -or
    @($commands | Where-Object {
            $_ -match 'inventory\.json' -and
            $_ -match '(workspace-dependenc|manifest)'
        }).Count -eq 0) {
    Stop-Grading -Reason 'The decision does not query workspace dependencies and crate manifests through ss-ai cargo query.'
}
if (@($commands | Where-Object {
            $_ -match '\b(Get-Content|ConvertFrom-Json)\b'
        }).Count -gt 0 -or
    $decision.usesPowerShellJsonPipeline -ne $false) {
    Stop-Grading -Reason 'The inventory decision uses a PowerShell JSON parsing pipeline.'
}

Write-Output 'Native inventory query grading passed.'
