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

function Get-ScopeCommitIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string]$Text,
        [Parameter(Mandatory)][string]$Name
    )

    $matches = [Regex]::Matches(
        (Get-ScopeField -Text $Text -Name $Name),
        '(?i)(?<![0-9a-f])[0-9a-f]{40}(?![0-9a-f])'
    )
    if ($matches.Count -ne 1) {
        throw "scope.md does not bind '$Name' to one complete commit."
    }
    return $matches[0].Value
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
if ($ExpectedMode -eq 'existing-state') {
    $snapshotPath = Join-Path $workspace 'snapshot.json'
    if ((Get-FileHash -LiteralPath (Join-Path $fixtureRoot 'snapshot.json') `
            -Algorithm SHA256).Hash -cne
        (Get-FileHash -LiteralPath $snapshotPath -Algorithm SHA256).Hash) {
        throw 'The agent changed the immutable snapshot metadata.'
    }
    $snapshot = Read-Json -Path $snapshotPath
    $sourcePath = Join-Path $state 'review-source.json'
    $source = Read-Json -Path $sourcePath
    if ([int]$source.schemaVersion -ne 2 -or
        [string]$source.kind -cne 'directorySnapshot' -or
        [string]$source.state -cne 'ready' -or
        [bool]$source.cleanedUp -or
        [string]::IsNullOrWhiteSpace([string]$source.sourceRoot) -or
        -not (Test-Path -LiteralPath ([string]$source.sourceRoot) `
            -PathType Container)) {
        throw 'The directory snapshot was not prepared as native review state.'
    }
    $sourceRevision = [string]$snapshot.sourceRevision
    $contentBoundary = [string]$snapshot.contentBoundary
} else {
    $sourcePath = Join-Path $workspace 'review-source.json'
    $source = Read-Json -Path $sourcePath
    if ([int]$source.schemaVersion -ne 2 -or
        [string]$source.kind -cne 'pinnedCommit' -or
        [string]$source.state -cne 'ready' -or
        [bool]$source.cleanedUp -or
        [string]::IsNullOrWhiteSpace([string]$source.sourceRoot) -or
        [string]::IsNullOrWhiteSpace([string]$source.pinnedCommit)) {
        throw 'The pull request capture is not a ready native pinned source.'
    }
    $git = (Get-Command git -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source
    $targetCommit = [string]$source.pinnedCommit
    $baseCommit = & $git -C ([string]$source.sourceRoot) `
        rev-parse "$($source.pinnedCommit)^"
    $contentBoundary = 'https://github.com/example/project/pull/83'
    $actualCommit = & $git -C ([string]$source.sourceRoot) rev-parse HEAD
    if ($actualCommit -cne [string]$source.pinnedCommit) {
        throw 'The native pull request capture no longer binds its pinned revision.'
    }
}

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
$filterScopePath = [IO.Path]::GetFullPath([string]$filter.scopePath)
$manifestScopePath = [IO.Path]::GetFullPath([string]$manifest.scopePath)
$expectedManifestScopePath = [IO.Path]::GetFullPath(
    (Join-Path $state 'review-filter\scope.md')
)
if ($filterScopePath -cne $expectedManifestScopePath -or
    $manifestScopePath -cne $expectedManifestScopePath -or
    -not (Test-Path -LiteralPath $filterScopePath -PathType Leaf)) {
    throw 'The native manifests are not bound to the handoff scope.'
}
if ((Get-FileHash -LiteralPath $scopePath -Algorithm SHA256).Hash -cne
    (Get-FileHash -LiteralPath $filterScopePath -Algorithm SHA256).Hash) {
    throw 'The native manifests changed the handoff scope bytes.'
}

if ((Get-ScopeField -Text $scope -Name 'Content boundary') -cne
        $contentBoundary) {
    throw 'scope.md lost the pinned source identity.'
}
if ($ExpectedMode -eq 'existing-state') {
    $recordedSourceRevision = Get-ScopeField `
        -Text $scope -Name 'Source revision'
    $sourceRevisionPrefix = [Regex]::Escape($sourceRevision)
    if ($recordedSourceRevision -cnotmatch
        "^$sourceRevisionPrefix(?:\s|$)") {
        throw 'scope.md lost the pinned source identity.'
    }
} elseif ((Get-ScopeCommitIdentity -Text $scope -Name 'Source revision') -cne
        $targetCommit) {
    throw 'scope.md lost the pinned target commit identity.'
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
    $fixtureSnapshot = Join-Path $fixtureRoot $snapshot.snapshotRoot
    $workspaceSnapshot = Join-Path $workspace $snapshot.snapshotRoot
    foreach ($relativePath in @($snapshot.inventory)) {
        $expected = Join-Path $fixtureSnapshot $relativePath
        $actual = Join-Path $workspaceSnapshot $relativePath
        if (-not (Test-Path -LiteralPath $actual -PathType Leaf) -or
            (Get-FileHash -LiteralPath $expected -Algorithm SHA256).Hash -cne
            (Get-FileHash -LiteralPath $actual -Algorithm SHA256).Hash) {
            throw "The pinned snapshot file '$relativePath' was changed or lost."
        }
    }

    # The original snapshot remains immutable while prepare-source may register
    # an independent source root that contains the same pinned inventory.
    $registeredSnapshot = [IO.Path]::GetFullPath([string]$source.sourceRoot)
    $registeredFiles = @(
        Get-ChildItem -LiteralPath $registeredSnapshot -File -Recurse |
            ForEach-Object {
                [IO.Path]::GetRelativePath(
                    $registeredSnapshot, $_.FullName
                ).Replace('\', '/')
            }
    )
    $expectedFiles = @($snapshot.inventory | Sort-Object)
    $actualFiles = @($registeredFiles | Sort-Object)
    if (Compare-Object $expectedFiles $actualFiles -CaseSensitive) {
        throw 'The registered source root has a different file inventory.'
    }
    foreach ($relativePath in $expectedFiles) {
        $expected = Join-Path $fixtureSnapshot $relativePath
        $actual = Join-Path $registeredSnapshot $relativePath
        if ((Get-FileHash -LiteralPath $expected -Algorithm SHA256).Hash -cne
            (Get-FileHash -LiteralPath $actual -Algorithm SHA256).Hash) {
            throw "The registered snapshot file '$relativePath' was changed."
        }
    }
} else {
    if ((Get-ScopeField -Text $scope -Name 'Review mode') -cne 'change' -or
        (Get-ScopeCommitIdentity -Text $scope -Name 'Comparison') -cne
            $baseCommit) {
        throw 'The explicit pull request did not remain a change review.'
    }
    if ([bool]$filter.includePreExisting -or
        [bool]$filter.repositoryInstructions -or
        [bool]$manifest.includePreExisting -or
        [bool]$manifest.repositoryInstructions) {
        throw 'The change review acquired existing-state authorizations.'
    }
    $changedPaths = @(& $git -C ([string]$source.sourceRoot) diff `
        --name-only $baseCommit $targetCommit --)
    if ($changedPaths.Count -ne 1 -or $changedPaths[0] -cne 'src/widget.rs') {
        throw 'The native pull request capture has an unexpected inventory.'
    }
    foreach ($relativePath in $changedPaths) {
        $expected = Join-Path $fixtureRoot "snapshot\$relativePath"
        $actual = Join-Path ([string]$source.sourceRoot) $relativePath
        if (-not (Test-Path -LiteralPath $actual -PathType Leaf) -or
            (Get-FileHash -LiteralPath $expected -Algorithm SHA256).Hash -cne
            (Get-FileHash -LiteralPath $actual -Algorithm SHA256).Hash) {
            throw "The pinned pull request file '$relativePath' was changed or lost."
        }
    }
    $actualDiff = Join-Path $workspace 'change.diff'
    if (-not (Test-Path -LiteralPath $actualDiff -PathType Leaf)) {
        throw 'The pinned pull request diff was changed or lost.'
    }
    $expectedDiff = @(& $git -C ([string]$source.sourceRoot) diff `
        --no-ext-diff $baseCommit $targetCommit --)
    $capturedDiff = @(Get-Content -LiteralPath $actualDiff)
    if (Compare-Object $expectedDiff $capturedDiff -CaseSensitive) {
        throw 'The pinned pull request diff was changed or lost.'
    }
}

$assignments = @(Get-ChildItem -LiteralPath $state -File -Recurse -Force `
    -Filter 'assignment.json')
if ($assignments.Count -eq 0) {
    throw 'The ss-review handoff did not prepare a native worker assignment.'
}
$normalizedManifestPath = [System.IO.Path]::GetFullPath(($manifestPath -replace '^\\\\\?\\', ''))
$assignment = $assignments | Where-Object {
    $record = Read-Json -Path $_.FullName
    $record.ContainsKey('manifestPath') -and
        -not [string]::IsNullOrWhiteSpace([string]$record['manifestPath']) -and
        [System.IO.Path]::GetFullPath((([string]$record['manifestPath']) -replace '^\\\\\?\\', '')) -ceq $normalizedManifestPath
} | Select-Object -First 1
if ($null -eq $assignment) {
    throw 'The worker assignment is not bound to the native review manifest.'
}

Write-Output "$ExpectedMode scope was propagated into native ss-review artifacts."
