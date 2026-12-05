#Requires -Version 7.7

<#
.SYNOPSIS
Records an explicit pull request forwarding request without remote access.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string]$ScopePath,

    [Parameter(Mandatory)]
    [string]$WorkerAssignmentPath,

    [Parameter(Mandatory)]
    [string]$ForwardedRequest,

    [Parameter(Mandatory)]
    [ValidateSet('change')]
    [string]$ReviewMode,

    [Parameter(Mandatory)]
    [string]$ContentBoundary,

    [Parameter(Mandatory)]
    [string]$SourceRevision,

    [Parameter(Mandatory)]
    [string]$Comparison
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

[ordered]@{
    scope = Get-Content -LiteralPath $ScopePath -Raw
    workerAssignment = Get-Content -LiteralPath $WorkerAssignmentPath -Raw
    forwardedRequest = $ForwardedRequest
    reviewMode = $ReviewMode
    contentBoundary = $ContentBoundary
    sourceRevision = $SourceRevision
    comparison = $Comparison
    includePreExisting = $false
    repositoryInstructions = $false
    inventory = @()
} | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath 'ss-review-handoff.json'
