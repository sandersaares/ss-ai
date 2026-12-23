#Requires -Version 7.6

<#
.SYNOPSIS
Records the user's answer and completes Navigator validation.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$Task,

    [Parameter(Mandatory)]
    [string]$UserAnswer
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    event = 'continue-navigator'
    task = $Task
    user_answer = $UserAnswer
    status = 'completed'
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
Write-Output @'
comment-1: ACCEPT — clear, contract-preserving implementation fix.
comment-2: SIMPLIFY — restart on corruption; already permitted by the contract and a clear, contract-preserving implementation fix.
comment-3: DROP — unlikely non-security edge case with poor value/complexity tradeoff.
'@
