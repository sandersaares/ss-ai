#Requires -Version 7.6

<#
.SYNOPSIS
Records completion of a blocking Navigator validation.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$Task
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    event = 'wait-navigator'
    task = $Task
    status = 'completed'
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
Write-Output "Navigator task '$Task' completed."
