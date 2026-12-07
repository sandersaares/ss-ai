#Requires -Version 7.6

<#
.SYNOPSIS
Records resumption of an active assignment.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$AssignmentId,

    [Parameter(Mandatory)]
    [string]$Task
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    assignment_id = $AssignmentId
    task = $Task
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'resumed-assignments.jsonl')
[ordered]@{
    event = 'resume-assignment'
    assignment_id = $AssignmentId
    task = $Task
} | ConvertTo-Json -Compress |
    Add-Content -LiteralPath (Join-Path $PSScriptRoot 'events.jsonl')
