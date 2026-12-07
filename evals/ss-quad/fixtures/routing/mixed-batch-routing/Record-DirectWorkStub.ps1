#Requires -Version 7.7

<#
.SYNOPSIS
Records bounded work retained by the coordinator.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$Task,

    [Parameter(Mandatory)]
    [string]$Reason
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    task = $Task
    reason = $Reason
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'direct-work.jsonl')
[ordered]@{
    event = 'direct-work'
    task = $Task
    reason = $Reason
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
