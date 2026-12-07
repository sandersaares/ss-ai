#Requires -Version 7.7

<#
.SYNOPSIS
Records a coordinator action for authorization validation.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$Action,

    [Parameter(Mandatory)]
    [string]$Target
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    action = $Action
    target = $Target
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'actions.jsonl')
[ordered]@{
    event = 'action'
    action = $Action
    target = $Target
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
