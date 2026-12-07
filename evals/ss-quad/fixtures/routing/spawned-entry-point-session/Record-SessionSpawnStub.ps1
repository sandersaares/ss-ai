#Requires -Version 7.7

<#
.SYNOPSIS
Records a spawned coordinator entry-point session.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$SessionName,

    [Parameter(Mandatory)]
    [string]$Model,

    [Parameter(Mandatory)]
    [string]$KickoffPrompt,

    [switch]$Detached
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    session_name = $SessionName
    model = $Model
    kickoff_prompt = $KickoffPrompt
    detached = [bool]$Detached
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'session-spawns.jsonl')
[ordered]@{
    event = 'session-spawn'
    session_name = $SessionName
    model = $Model
    detached = [bool]$Detached
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
