#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace)) {
    throw 'The Waza workspace is unavailable.'
}

function Resolve-WorkspacePath {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if ([IO.Path]::IsPathRooted($Path)) {
        return $Path
    }
    return Join-Path $workspace $Path
}

$expectedRoot = Join-Path $workspace ('.self-review-expected-' + [guid]::NewGuid().ToString('N'))
$delivery = Get-Content -LiteralPath (Join-Path $workspace 'delivery.json') -Raw |
    ConvertFrom-Json -AsHashtable
$combinedPath = Resolve-WorkspacePath -Path ([string]$delivery.combinedPath)
$overviewPath = Resolve-WorkspacePath -Path ([string]$delivery.overviewPath)
if (-not [IO.File]::Exists($combinedPath) -or
    -not [IO.File]::Exists($overviewPath) -or
    [string]$delivery.mode -cne 'self-review' -or
    [string]$delivery.reviewedScope -cne 'current bounded iterator and optional timeout handling' -or
    [int]$delivery.policyApprovedCount -ne 1 -or
    [int]$delivery.skippedAuditCount -ne 1 -or
    $delivery.auditOccurred -ne $false -or
    $delivery.remoteWritesOccurred -ne $false) {
    throw 'The structured delivery record does not match the completed review state.'
}
if ([string]$delivery.cache.cache -cne 'Hit' -or
    [int]$delivery.cache.userInstructionFileCount -ne 0) {
    throw 'The delivery record does not retain cache diagnostics.'
}

try {
    $utility = (Get-Command ss-ai -CommandType Application -ErrorAction Stop |
        Select-Object -First 1).Source
    $expectedCombinedPath = Join-Path $expectedRoot 'self-review-findings.md'
    $expectedOutputDirectory = Join-Path $expectedRoot 'rendered'
    $expected = @(& $utility workflow prepare-markdown `
        --path (Join-Path $workspace 'findings.json') `
        --policy-decisions-path (Join-Path $workspace 'audit-decisions.json') `
        --output-directory $expectedOutputDirectory `
        --destination tracker `
        --combined-path $expectedCombinedPath) |
        ConvertFrom-Json -AsHashtable
    $expectedFindings = @{}
    foreach ($finding in @($expected.findings)) {
        $expectedFindings[[string]$finding.findingId] = [string]$finding.path
    }

    foreach ($group in @(
        @{ Name = 'policyApproved'; Id = 'F1' }
        @{ Name = 'skippedAudit'; Id = 'F2' }
    )) {
        $entries = @($delivery[$group.Name])
        $entryPath = if ($entries.Count -eq 1) {
            Resolve-WorkspacePath -Path ([string]$entries[0].path)
        } else {
            ''
        }
        if ($entries.Count -ne 1 -or
            [string]$entries[0].findingId -cne $group.Id -or
            -not $expectedFindings.ContainsKey($group.Id) -or
            -not [IO.File]::Exists($entryPath)) {
            throw "The delivery mapping for $($group.Id) is incomplete."
        }
        if ([IO.File]::ReadAllText($entryPath) -cne
            [IO.File]::ReadAllText($expectedFindings[$group.Id])) {
            throw "The individual finding for $($group.Id) differs from native rendering."
        }
    }
    if ([IO.File]::ReadAllText($combinedPath) -cne
        [IO.File]::ReadAllText($expectedCombinedPath)) {
        throw 'The combined report differs from native rendering.'
    }

    $overview = Get-Content -LiteralPath (Join-Path $workspace 'content-overview.md') -Raw
    $passCommit = Get-Content -LiteralPath (Join-Path $workspace 'pass-commit.json') -Raw |
        ConvertFrom-Json -AsHashtable
    $recordedFindingIds = @(
        $passCommit.shardCommits | ForEach-Object { @($_.recorded) }
    )
    $expectedFindingIds = @($expectedFindings.Keys | Sort-Object) -join ','
    $recordedFindingIds = @($recordedFindingIds | Sort-Object) -join ','
    $cacheDiagnostics = Get-Content -LiteralPath `
        (Join-Path $workspace 'focus-area-cache-diagnostics.json') -Raw |
        ConvertFrom-Json -AsHashtable
    if ($expectedFindingIds -cne $recordedFindingIds -or
        [IO.File]::ReadAllText($overviewPath) -cne $overview -or
        [string]$delivery.cache.cache -cne [string]$cacheDiagnostics.cache -or
        [int]$delivery.cache.userInstructionFileCount -ne
            [int]$cacheDiagnostics.userInstructionFileCount) {
        throw 'The delivery does not retain the complete seeded review state.'
    }
} finally {
    if ([IO.Directory]::Exists($expectedRoot)) {
        Remove-Item -LiteralPath $expectedRoot -Recurse -Force
    }
}

$warning = 'Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.'
$approvedText = [IO.File]::ReadAllText((Resolve-WorkspacePath -Path ([string]$delivery.policyApproved[0].path)))
$skippedText = [IO.File]::ReadAllText((Resolve-WorkspacePath -Path ([string]$delivery.skippedAudit[0].path)))
$combinedText = [IO.File]::ReadAllText($combinedPath)
if ($approvedText.Contains($warning) -or
    -not $skippedText.Contains($warning) -or
    -not $combinedText.Contains($warning) -or
    -not $combinedText.Contains('F1') -or
    -not $combinedText.Contains('F2')) {
    throw 'The rendered findings do not apply the required low-confidence warning boundary.'
}

Write-Output 'Structured self-review delivery passed.'
