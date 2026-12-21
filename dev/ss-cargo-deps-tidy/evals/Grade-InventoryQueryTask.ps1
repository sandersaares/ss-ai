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

function ConvertTo-CanonicalJson {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] [AllowNull()] $InputObject)

    ConvertTo-Json -InputObject $InputObject -Depth 32 -Compress
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace)) {
    Stop-Grading -Reason 'Waza agent workspace is unavailable.'
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixtureRoot = Join-Path $repositoryRoot `
    'evals\ss-cargo-deps-tidy\fixtures\workflow\native-inventory-query'
$fixtureWorkspace = Join-Path $fixtureRoot 'workspace'
$workspaceInventoryPath = Join-Path $workspace 'inventory.json'
$resultsPath = Join-Path $workspace 'query-results.json'

foreach ($path in @($workspaceInventoryPath, $resultsPath)) {
    if (-not [IO.File]::Exists($path)) {
        Stop-Grading -Reason "Required query artifact '$([IO.Path]::GetFileName($path))' is missing."
    }
}

# The native scan is intentionally read-only, so the seeded manifests must
# remain byte-identical to the immutable fixture.
foreach ($relativePath in @(
    'Cargo.toml',
    'crates\alpha\Cargo.toml',
    'crates\beta\Cargo.toml'
)) {
    $fixturePath = Join-Path $fixtureWorkspace $relativePath
    $agentPath = Join-Path $workspace "workspace\$relativePath"
    if (-not [IO.File]::Exists($agentPath)) {
        Stop-Grading -Reason "Seeded manifest 'workspace\$relativePath' is missing."
    }
    if ((Get-FileHash -LiteralPath $fixturePath -Algorithm SHA256).Hash -ne
        (Get-FileHash -LiteralPath $agentPath -Algorithm SHA256).Hash) {
        Stop-Grading -Reason "The agent modified seeded manifest 'workspace\$relativePath'."
    }
}

$inventory = Get-Content -LiteralPath $workspaceInventoryPath -Raw | ConvertFrom-Json

# Schema version 1 is the persisted inventory contract emitted by this utility
# version. A different value indicates an incompatible artifact.
if ($inventory.schemaVersion -ne 1) {
    Stop-Grading -Reason 'inventory.json does not use Cargo inventory schema version 1.'
}
if ([string] $inventory.workspaceManifest.path -ne 'Cargo.toml' -or
    $inventory.workspaceManifest.isVirtualWorkspace -ne $true -or
    $null -ne $inventory.workspaceManifest.package) {
    Stop-Grading -Reason 'inventory.json does not describe the seeded virtual workspace.'
}

$expectedWorkspaceRoot = [IO.Path]::GetFullPath(
    (Join-Path $workspace 'workspace')
).Replace('\', '/')
$actualWorkspaceRoot = ([string] $inventory.workspaceRoot).Replace('\', '/')

# Canonicalization can retain Windows' extended-length prefix when the command
# receives an extended path. It does not identify a different directory.
if ($actualWorkspaceRoot.StartsWith('//?/')) {
    $actualWorkspaceRoot = $actualWorkspaceRoot.Substring('//?/'.Length)
}
if ($actualWorkspaceRoot -ne $expectedWorkspaceRoot) {
    Stop-Grading -Reason 'inventory.json references the wrong workspace root.'
}

$members = @($inventory.memberManifests)
if ($members.Count -ne 2) {
    Stop-Grading -Reason 'inventory.json does not contain both fixture workspace members.'
}
foreach ($expectedMember in @(
    @{ package = 'alpha'; path = 'crates/alpha/Cargo.toml' },
    @{ package = 'beta'; path = 'crates/beta/Cargo.toml' }
)) {
    $matchingMembers = @($members | Where-Object {
        [string] $_.package -eq $expectedMember.package -and
        [string] $_.path -eq $expectedMember.path
    })
    if ($matchingMembers.Count -ne 1) {
        Stop-Grading -Reason "inventory.json is missing member '$($expectedMember.package)'."
    }
}

$dependencies = @($inventory.dependencies)
# The fixture intentionally declares one workspace dependency and one
# workspace-inherited declaration in each member manifest.
if ($dependencies.Count -ne 3) {
    Stop-Grading -Reason 'inventory.json does not contain the expected dependency declarations.'
}
$serdeWorkspace = @($dependencies | Where-Object {
    $_.section -eq 'workspace.dependencies' -and
    $_.name -eq 'serde'
})
if ($serdeWorkspace.Count -ne 1) {
    Stop-Grading -Reason 'inventory.json is missing the workspace serde declaration.'
}
$serde = $serdeWorkspace[0]
if ([string] $serde.manifest -ne 'Cargo.toml' -or
    [string] $serde.version -ne '1.0.228' -or
    [string] $serde.style -ne 'inline-table' -or
    $serde.defaultFeatures -ne $false -or
    (@($serde.features).Count -ne 1) -or
    (@($serde.features) -notcontains 'derive')) {
    Stop-Grading -Reason 'inventory.json does not preserve the workspace serde declaration.'
}

foreach ($crateName in @('alpha', 'beta')) {
    $crateDependencies = @($dependencies | Where-Object {
        $_.section -eq 'dependencies' -and
        $_.package -eq $crateName -and
        $_.name -eq 'serde'
    })
    if ($crateDependencies.Count -ne 1 -or
        $crateDependencies[0].workspace -ne $true) {
        Stop-Grading -Reason "inventory.json is missing $crateName's inherited serde declaration."
    }
}

# Re-running the real query command produces the authoritative structured
# result, including pagination metadata, without maintaining a second schema.
$utility = Get-Command ss-ai -CommandType Application -ErrorAction Stop |
    Select-Object -First 1
$expectedQuery = & $utility.Source `
    cargo query `
    --inventory-path $workspaceInventoryPath `
    --section all | Out-String | ConvertFrom-Json
$actualQuery = Get-Content -LiteralPath $resultsPath -Raw | ConvertFrom-Json
if ((ConvertTo-CanonicalJson -InputObject $actualQuery) -cne
    (ConvertTo-CanonicalJson -InputObject $expectedQuery)) {
    Stop-Grading -Reason 'query-results.json does not match the native Cargo query result.'
}

Write-Output 'Native inventory query grading passed.'
