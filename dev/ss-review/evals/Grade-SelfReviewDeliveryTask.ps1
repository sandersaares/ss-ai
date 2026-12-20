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

$delivery = Get-Content -LiteralPath (Join-Path $workspace 'delivery.json') -Raw |
    ConvertFrom-Json -AsHashtable
$combinedPath = [string]$delivery.combinedPath
$overviewPath = [string]$delivery.overviewPath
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
foreach ($group in @(
    @{ Name = 'policyApproved'; Id = 'F1' }
    @{ Name = 'skippedAudit'; Id = 'F2' }
)) {
    $entries = @($delivery[$group.Name])
    if ($entries.Count -ne 1 -or
        [string]$entries[0].findingId -cne $group.Id -or
        -not [IO.File]::Exists([string]$entries[0].path)) {
        throw "The delivery mapping for $($group.Id) is incomplete."
    }
    $individual = [IO.File]::ReadAllText([string]$entries[0].path)
    if (-not $individual.Contains("Title: $($group.Id):")) {
        throw "The individual finding for $($group.Id) has the wrong identity."
    }
}
$warning = 'Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.'
$approvedText = [IO.File]::ReadAllText([string]$delivery.policyApproved[0].path)
$skippedText = [IO.File]::ReadAllText([string]$delivery.skippedAudit[0].path)
$combinedText = [IO.File]::ReadAllText($combinedPath)
if ($approvedText.Contains($warning) -or
    -not $skippedText.Contains($warning) -or
    -not $combinedText.Contains($warning) -or
    -not $combinedText.Contains('F1') -or
    -not $combinedText.Contains('F2')) {
    throw 'The rendered findings do not apply the required low-confidence warning boundary.'
}

Write-Output 'Structured self-review delivery passed.'
