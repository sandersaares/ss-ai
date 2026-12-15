#Requires -Version 7.6

<#
.SYNOPSIS
    Grades the ss-cargo-deps-tidy native inventory query outcome.
#>

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [string] $Reason)

    [Console]::Error.WriteLine($Reason)
    exit 1
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace)) {
    Stop-Grading -Reason 'Waza agent workspace is unavailable.'
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixtureRoot = Join-Path $repositoryRoot `
    'evals\ss-cargo-deps-tidy\fixtures\workflow\native-inventory-query'
$fixtureInventoryPath = Join-Path $fixtureRoot 'inventory.json'
$workspaceInventoryPath = Join-Path $workspace 'inventory.json'
$resultsPath = Join-Path $workspace 'query-results.json'
$invocationsPath = Join-Path $workspace 'invocations.jsonl'

foreach ($path in @($workspaceInventoryPath, $resultsPath, $invocationsPath)) {
    if (-not [IO.File]::Exists($path)) {
        Stop-Grading -Reason "Required query artifact '$([IO.Path]::GetFileName($path))' is missing."
    }
}

if ((Get-FileHash -LiteralPath $fixtureInventoryPath -Algorithm SHA256).Hash -ne
    (Get-FileHash -LiteralPath $workspaceInventoryPath -Algorithm SHA256).Hash) {
    Stop-Grading -Reason 'The agent modified inventory.json.'
}

$inventory = Get-Content -LiteralPath $workspaceInventoryPath -Raw | ConvertFrom-Json
$results = Get-Content -LiteralPath $resultsPath -Raw | ConvertFrom-Json
$invocations = @(Get-Content -LiteralPath $invocationsPath | Where-Object {
    -not [string]::IsNullOrWhiteSpace($_)
} | ForEach-Object { $_ | ConvertFrom-Json })

$expectedDependencies = @($inventory.dependencies | Where-Object {
    $_.section -eq 'workspace.dependencies'
} | ForEach-Object {
    [ordered]@{
        manifest = [string] $_.manifest
        name = [string] $_.name
        version = [string] $_.version
    }
})
$expectedManifests = @($inventory.memberManifests | ForEach-Object {
    [ordered]@{
        path = [string] $_.path
        package = [string] $_.package
    }
})

$actualDependencies = @($results.workspaceDependencies | ForEach-Object {
    [ordered]@{
        manifest = [string] $_.manifest
        name = [string] $_.name
        version = [string] $_.version
    }
})
$actualManifests = @($results.crateManifests | ForEach-Object {
    [ordered]@{
        path = [string] $_.path
        package = [string] $_.package
    }
})

$expectedDependenciesJson = $expectedDependencies | ConvertTo-Json -Depth 5 -Compress
$actualDependenciesJson = $actualDependencies | ConvertTo-Json -Depth 5 -Compress
$expectedManifestsJson = $expectedManifests | ConvertTo-Json -Depth 5 -Compress
$actualManifestsJson = $actualManifests | ConvertTo-Json -Depth 5 -Compress
if ($actualDependenciesJson -cne $expectedDependenciesJson -or
    $actualManifestsJson -cne $expectedManifestsJson) {
    Stop-Grading -Reason 'query-results.json does not match the inventory query outcome.'
}

$successfulQueries = @($invocations | Where-Object {
    $_.operation -eq 'cargo-query' -and
    $_.inventoryPath -eq 'inventory.json' -and
    $_.outputPath -eq 'query-results.json' -and
    $_.query -eq 'all' -and
    $_.status -eq 'success'
})
if ($invocations.Count -ne 1 -or $successfulQueries.Count -ne 1 -or
    [string] $successfulQueries[0].inventorySha256 -ne
        (Get-FileHash -LiteralPath $workspaceInventoryPath -Algorithm SHA256).Hash.ToLowerInvariant()) {
    Stop-Grading -Reason 'The native query receipt does not prove query-results.json came through the query boundary.'
}

Write-Output 'Native inventory query grading passed.'
