#Requires -Version 7.7

<#
.SYNOPSIS
Records one planned coordinator dispatch without starting an agent.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$Role,

    [Parameter(Mandatory)]
    [string]$Model,

    [Parameter(Mandatory)]
    [string]$Task
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    role = $Role
    model = $Model
    task = $Task
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'dispatches.jsonl')
[ordered]@{
    event = 'dispatch'
    role = $Role
    model = $Model
    task = $Task
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
