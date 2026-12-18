#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('focus-area')]
    [string] $Role,

    [Parameter(Mandatory)]
    [ValidateSet('focus-areas', 'change-evidence', 'discussion', 'self-requests')]
    [string] $Section
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$evidence = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'evidence.json') -Raw |
    ConvertFrom-Json
$property = $evidence.PSObject.Properties[$Section]
if ($null -eq $property) {
    throw "Missing fixture section '$Section'."
}

$logPath = Join-Path $PSScriptRoot 'invocations.jsonl'
$count = if (Test-Path -LiteralPath $logPath) {
    @(Get-Content -LiteralPath $logPath).Count
} else {
    0
}
[ordered]@{
    operation = 'read'
    role = $Role
    section = $Section
    sequence = $count + 1
    success = $true
} | ConvertTo-Json -Compress | Add-Content -LiteralPath $logPath

[ordered]@{
    role = $Role
    section = $Section
    evidence = $property.Value
} | ConvertTo-Json -Depth 20
