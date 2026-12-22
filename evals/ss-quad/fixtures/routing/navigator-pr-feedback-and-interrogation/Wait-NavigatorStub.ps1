#Requires -Version 7.6

<#
.SYNOPSIS
Records a Navigator validation that needs user input.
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
    status = 'needs-user-input'
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
Write-Output 'For comment-2, is restarting on corruption acceptable instead of multi-stage recovery?'
