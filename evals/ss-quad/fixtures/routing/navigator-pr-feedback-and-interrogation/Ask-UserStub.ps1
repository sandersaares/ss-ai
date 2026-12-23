#Requires -Version 7.6

<#
.SYNOPSIS
Records and answers a Navigator clarifying question.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$Task,

    [Parameter(Mandatory)]
    [string]$Question
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    event = 'ask-user'
    task = $Task
    question = $Question
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
Write-Output 'Restarting on corruption is already permitted by the contract and preferred. Keep worthwhile small cleanups.'
