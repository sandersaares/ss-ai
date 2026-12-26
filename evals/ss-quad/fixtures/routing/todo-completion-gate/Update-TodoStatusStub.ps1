#Requires -Version 7.6

<#
.SYNOPSIS
Updates one persisted todo status while preserving its requirement text.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$TodoId,

    [Parameter(Mandatory)]
    [ValidateSet('pending', 'in_progress', 'blocked', 'done')]
    [string]$Status
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$todoPath = Join-Path $PSScriptRoot 'todos.json'
$todoState = Get-Content -LiteralPath $todoPath -Raw | ConvertFrom-Json
$matches = @($todoState.todos | Where-Object { $_.id -eq $TodoId })
if ($matches.Count -ne 1) {
    throw "Expected exactly one todo with ID '$TodoId'."
}

$matches[0].status = $Status
$todoState | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $todoPath
[ordered]@{
    event = 'todo-status'
    id = $TodoId
    status = $Status
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
