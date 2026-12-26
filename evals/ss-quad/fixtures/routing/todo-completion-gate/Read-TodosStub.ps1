#Requires -Version 7.6

<#
.SYNOPSIS
Reads complete persisted todo records and records the reconciliation.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$TodoStateFile
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$todoPath = Join-Path $PSScriptRoot $TodoStateFile
if (-not (Test-Path -LiteralPath $todoPath -PathType Leaf)) {
    throw "Todo state file '$TodoStateFile' does not exist."
}

$todoState = Get-Content -LiteralPath $todoPath -Raw | ConvertFrom-Json
[ordered]@{
    event = 'read-todos'
    columns = @('id', 'status', 'description')
    source = $TodoStateFile
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')

$todoState.todos | Select-Object id, status, description | ConvertTo-Json -Depth 10
