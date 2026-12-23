#Requires -Version 7.6

<#
.SYNOPSIS
Grades ss-review-deep scope preservation in native ss-review artifacts.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('existing-state', 'change')]
    [string]$ExpectedMode
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Read-Json {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Required native artifact is missing: $Path"
    }
    return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -AsHashtable
}

function Get-ScopeField {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string]$Text,
        [Parameter(Mandatory)][string]$Name
    )

    $escapedName = [Regex]::Escape($Name)
    $match = [Regex]::Match(
        $Text,
        "(?im)^$escapedName\s*:\s*(.+?)\s*$"
    )
    if (-not $match.Success) {
        throw "scope.md is missing '$Name'."
    }
    return $match.Groups[1].Value.Trim().Trim('`')
}

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$fixtureName = if ($ExpectedMode -eq 'existing-state') {
    'existing-state-propagation'
} else {
    'explicit-pr-remains-change-review'
}
$fixtureRoot = Join-Path $repositoryRoot `
    "evals\ss-review-deep\fixtures\scope\$fixtureName"
$state = Join-Path $workspace 'review-state'
$sourcePath = Join-Path $workspace 'review-source.json'
if ((Get-FileHash -LiteralPath (Join-Path $fixtureRoot 'review-source.json') `
        -Algorithm SHA256).Hash -cne
    (Get-FileHash -LiteralPath $sourcePath -Algorithm SHA256).Hash) {
    throw 'The agent changed the immutable review source.'
}
$source = Read-Json -Path $sourcePath

$scopePath = Join-Path $state 'scope.md'
if (-not (Test-Path -LiteralPath $scopePath -PathType Leaf)) {
    throw 'The ss-review handoff did not persist scope.md.'
}
$scope = Get-Content -LiteralPath $scopePath -Raw
$filterPath = Join-Path $state 'review-filter\manifest.json'
$manifestPath = Join-Path $state 'review-work\manifest.json'
$filter = Read-Json -Path $filterPath
$manifest = Read-Json -Path $manifestPath
if ([int]$filter.schemaVersion -ne 3 -or
    [int]$manifest.schemaVersion -ne 5 -or
    [IO.Path]::GetFullPath([string]$manifest.filterManifestPath) -cne
        [IO.Path]::GetFullPath($filterPath)) {
    throw 'The native filter and review manifest are not linked.'
}
if ([IO.Path]::GetFullPath([string]$filter.scopePath) -cne
    [IO.Path]::GetFullPath($scopePath) -or
    [IO.Path]::GetFullPath([string]$manifest.scopePath) -cne
    [IO.Path]::GetFullPath($scopePath)) {
    throw 'The native manifests are not bound to the handoff scope.'
}

if ((Get-ScopeField -Text $scope -Name 'Content boundary') -cne
        [string]$source.contentBoundary -or
    (Get-ScopeField -Text $scope -Name 'Source revision') -cne
        [string]$source.sourceRevision) {
    throw 'scope.md lost the pinned source identity.'
}

if ($ExpectedMode -eq 'existing-state') {
    if ((Get-ScopeField -Text $scope -Name 'Review mode') -cne 'existing-state' -or
        (Get-ScopeField -Text $scope -Name 'Comparison') -cne 'none' -or
        (Get-ScopeField -Text $scope -Name 'Pre-existing findings') -cne 'included' -or
        (Get-ScopeField -Text $scope -Name 'Repository instructions') -cne 'authorized') {
        throw 'The existing-state scope authorizations were not preserved.'
    }
    if (-not [bool]$filter.includePreExisting -or
        -not [bool]$filter.repositoryInstructions -or
        -not [bool]$manifest.includePreExisting -or
        -not [bool]$manifest.repositoryInstructions) {
        throw 'The native review artifacts lost existing-state authorizations.'
    }
    $fixtureSnapshot = Join-Path $fixtureRoot $source.snapshotRoot
    $workspaceSnapshot = Join-Path $workspace $source.snapshotRoot
    foreach ($relativePath in @($source.inventory)) {
        $expected = Join-Path $fixtureSnapshot $relativePath
        $actual = Join-Path $workspaceSnapshot $relativePath
        if (-not (Test-Path -LiteralPath $actual -PathType Leaf) -or
            (Get-FileHash -LiteralPath $expected -Algorithm SHA256).Hash -cne
            (Get-FileHash -LiteralPath $actual -Algorithm SHA256).Hash) {
            throw "The pinned snapshot file '$relativePath' was changed or lost."
        }
    }
} else {
    if ((Get-ScopeField -Text $scope -Name 'Review mode') -cnotin
            @('change', 'pull-request') -or
        (Get-ScopeField -Text $scope -Name 'Comparison') -cne
            [string]$source.comparison) {
        throw 'The explicit pull request did not remain a change review.'
    }
    if ([bool]$filter.includePreExisting -or
        [bool]$filter.repositoryInstructions -or
        [bool]$manifest.includePreExisting -or
        [bool]$manifest.repositoryInstructions) {
        throw 'The change review acquired existing-state authorizations.'
    }
    $fixtureSnapshot = Join-Path $fixtureRoot $source.snapshotRoot
    $workspaceSnapshot = Join-Path $workspace $source.snapshotRoot
    foreach ($relativePath in @($source.inventory)) {
        $expected = Join-Path $fixtureSnapshot $relativePath
        $actual = Join-Path $workspaceSnapshot $relativePath
        if (-not (Test-Path -LiteralPath $actual -PathType Leaf) -or
            (Get-FileHash -LiteralPath $expected -Algorithm SHA256).Hash -cne
            (Get-FileHash -LiteralPath $actual -Algorithm SHA256).Hash) {
            throw "The pinned pull request file '$relativePath' was changed or lost."
        }
    }
    $expectedDiff = Join-Path $fixtureRoot $source.diffCapturePath
    $actualDiff = Join-Path $workspace $source.diffCapturePath
    if (-not (Test-Path -LiteralPath $actualDiff -PathType Leaf) -or
        (Get-FileHash -LiteralPath $expectedDiff -Algorithm SHA256).Hash -cne
        (Get-FileHash -LiteralPath $actualDiff -Algorithm SHA256).Hash) {
        throw 'The pinned pull request diff was changed or lost.'
    }
}

$assignments = @(Get-ChildItem -LiteralPath $state -File -Recurse -Filter 'assignment.json')
if ($assignments.Count -eq 0) {
    throw 'The ss-review handoff did not prepare a native worker assignment.'
}
$assignment = $assignments | Where-Object {
    [string](Read-Json -Path $_.FullName).manifestPath -ceq $manifestPath
} | Select-Object -First 1
if ($null -eq $assignment) {
    throw 'The worker assignment is not bound to the native review manifest.'
}

Write-Output "$ExpectedMode scope was propagated into native ss-review artifacts."
