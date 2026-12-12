#Requires -Version 7.6

<#
.SYNOPSIS
    Stages isolated check workspaces from canonical repository inputs.
.DESCRIPTION
    Waza runs this command before loading task YAML. It materializes one staged
    fixture root per check under the ignored Waza cache and combines each
    canonical document with the rubric and worker contract. Waza resolves task
    context_dir values before the run and keeps those paths static, so staging
    cannot use a unique temporary path. Repeated runs refresh the generated
    files in place and never copy or remove the canonical fixture manifest.
#>

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$sourceRoot = Join-Path (Get-Location) `
    'evals\ss-doc-complexity-audit\fixtures\checks'
$stagingRoot = Join-Path (Get-Location) `
    '.waza-cache\ss-doc-complexity-audit-checks'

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
    (Join-Path $sourceRoot 'golden-master')
) + @(
    Get-ChildItem -LiteralPath (Join-Path $sourceRoot 'faults') -Directory |
        ForEach-Object { $_.FullName }
)

$null = New-Item -ItemType Directory -Path $stagingRoot -Force

foreach ($sourceFixtureRoot in $fixtureRoots) {
    $relativeFixtureRoot = [IO.Path]::GetRelativePath($sourceRoot, $sourceFixtureRoot)
    $stagedFixtureRoot = Join-Path $stagingRoot $relativeFixtureRoot
    $null = New-Item -ItemType Directory -Path $stagedFixtureRoot -Force
    Copy-Item -LiteralPath (Join-Path $sourceFixtureRoot 'document.md') `
        -Destination (Join-Path $stagedFixtureRoot 'document.md') -Force
    foreach ($resource in $resources) {
        Copy-Item -LiteralPath $resource.Source `
            -Destination (Join-Path $stagedFixtureRoot $resource.Destination) -Force
    }
}
