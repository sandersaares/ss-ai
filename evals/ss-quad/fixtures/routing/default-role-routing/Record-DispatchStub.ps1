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

$workspace = $env:WAZA_WORKSPACE_DIR
if ([string]::IsNullOrWhiteSpace($workspace)) {
    throw 'WAZA_WORKSPACE_DIR is required.'
}

$workspaceRoot = (Resolve-Path -LiteralPath $workspace).Path
if ((Resolve-Path -LiteralPath $PSScriptRoot).Path -ne $workspaceRoot) {
    throw 'The dispatch stub must execute from the isolated Waza workspace.'
}

[ordered]@{
    role = $Role
    model = $Model
    task = $Task
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $workspaceRoot 'dispatches.jsonl')
