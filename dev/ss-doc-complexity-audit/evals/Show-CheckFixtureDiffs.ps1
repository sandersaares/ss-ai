#Requires -Version 7.6

<#
.SYNOPSIS
    Shows each isolated check fixture alongside its manifest metadata.
.DESCRIPTION
    Compares each fault document with the golden master and prints the exact
    corresponding manifest object for review and blessing.
#>

[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$root = Join-Path (Get-Location) 'evals\ss-doc-complexity-audit\fixtures\checks'
$manifestPath = Join-Path $root 'manifest.json'
$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json -NoEnumerate
$goldenMasterPath = Resolve-Path -LiteralPath (
    Join-Path $root 'golden-master\document.md'
)

foreach ($check in @($manifest.checks)) {
    $faultPath = Join-Path $root ("faults\{0}\document.md" -f $check.checkId)
    Write-Output ("=== {0} ({1}) ===" -f $check.checkId, $check.axis)
    $check | ConvertTo-Json -Depth 10
    Write-Output ''

    $previousNativePreference = $PSNativeCommandUseErrorActionPreference
    try {
        $PSNativeCommandUseErrorActionPreference = $false
        & git --no-pager diff --no-index -- $goldenMasterPath.Path $faultPath
        $diffExitCode = $LASTEXITCODE
    } finally {
        $PSNativeCommandUseErrorActionPreference = $previousNativePreference
    }
    if ($diffExitCode -gt 1) {
        throw "git diff failed for '$($check.checkId)' with exit code $diffExitCode."
    }
    Write-Output ''
}
