#Requires -Version 7.6

<#
.SYNOPSIS
Records that a reviewed artifact is ready.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$Artifact,

    [Parameter(Mandatory)]
    [string]$Summary
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    event = 'mark-ready'
    artifact = $Artifact
    summary = $Summary
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
