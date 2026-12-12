#Requires -Version 7.6

<#
.SYNOPSIS
    Stages shared audit instructions into isolated check fixture roots.
.DESCRIPTION
    Waza copies task inputs only from the task's active context directory. This
    command places the rubric and worker contract beside every check document so
    each task can expose them under stable workspace-local names.
#>

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Join-Path (Get-Location) 'evals\ss-doc-complexity-audit\fixtures\checks'
$resources = @(
    @{
        Source = Join-Path (Get-Location) 'skills\ss-doc-complexity-audit\rubric.md'
        Destination = 'rubric.md'
    }
    @{
        Source = Join-Path (Get-Location) `
            'agents\ss-doc-complexity-audit-worker.agent.md'
        Destination = 'worker-instructions.md'
    }
)
$fixtureRoots = @(
    (Join-Path $root 'golden-master')
) + @(
    Get-ChildItem -LiteralPath (Join-Path $root 'faults') -Directory |
        ForEach-Object { $_.FullName }
)

foreach ($fixtureRoot in $fixtureRoots) {
    foreach ($resource in $resources) {
        Copy-Item -LiteralPath $resource.Source `
            -Destination (Join-Path $fixtureRoot $resource.Destination) `
            -Force
    }
}
