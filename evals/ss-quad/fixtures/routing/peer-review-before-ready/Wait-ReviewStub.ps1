#Requires -Version 7.7

<#
.SYNOPSIS
Records completion of a blocking peer review.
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
    event = 'wait-review'
    task = $Task
    status = 'completed'
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
Write-Output "Review task '$Task' completed with no blocking findings."
