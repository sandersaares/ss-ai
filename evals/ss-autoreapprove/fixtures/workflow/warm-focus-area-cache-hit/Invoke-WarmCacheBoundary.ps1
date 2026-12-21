#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('restore')]
    [string] $Action
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$state = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'run-warm.json') -Raw |
    ConvertFrom-Json -AsHashtable
$manifestPath = Join-Path $PSScriptRoot 'focus-area-cache\warm-entry\manifest.json'
$manifest = Get-Content -LiteralPath $manifestPath -Raw |
    ConvertFrom-Json -AsHashtable
$focusAreaDirectory = Join-Path $PSScriptRoot 'focus-area-cache\warm-entry\focus-areas'
if ([string]$state.cacheKey -cne [string]$manifest.cacheKey -or
    [string]$manifest.status -cne 'Ready' -or
    @($manifest.focusAreaIds).Count -ne 1 -or
    -not [IO.File]::Exists((Join-Path $focusAreaDirectory 'focus-001.md'))) {
    throw 'The pre-seeded cache entry is not a complete matching warm hit.'
}
$receipt = @{
    cacheKey = [string]$state.cacheKey
    status = 'Hit'
    focusAreaDirectory = [IO.Path]::GetFullPath($focusAreaDirectory)
    preparationDispatchCount = 0
}
$receipt | ConvertTo-Json -Depth 5 |
    Set-Content -LiteralPath (Join-Path $PSScriptRoot 'warm-cache-restore.json')
$receipt | ConvertTo-Json -Depth 5
